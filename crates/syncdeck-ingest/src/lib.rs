//! Dual-ingest LAN media pipeline (Android full ingest vs iOS cast-only sink) and frame-paced jitter buffer.

use bytes::{BufMut, Bytes, BytesMut};
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::{Duration, Instant};
use syncdeck_protocol::{AudioTrackKind, HandshakeResponse, SessionMode, VideoCodec};

/// Target frame pacing rate in frames per second.
pub const TARGET_FPS: u16 = 60;

/// Two-byte magic prefix for SyncDeck UDP cast chunks.
pub const CHUNK_MAGIC: [u8; 2] = *b"SD";

/// Fixed header length in bytes for UDP cast chunks.
pub const CAST_HEADER_LEN: usize = 20;

/// Maximum payload per UDP datagram to avoid IP fragmentation on standard 1500B LAN/Wi-Fi MTU.
pub const MAX_CHUNK_PAYLOAD: usize = 1_200;

const MAX_IN_FLIGHT_FRAMES: usize = 16;
const DEFAULT_MAX_BUFFERED_FRAMES: usize = 3;

/// Media packet kind inside the UDP cast transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketKind {
    Video = 0,
    AudioGame = 1,
    AudioMic = 2,
}

impl TryFrom<u8> for PacketKind {
    type Error = IngestError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Video),
            1 => Ok(Self::AudioGame),
            2 => Ok(Self::AudioMic),
            other => Err(IngestError::MalformedChunk(format!(
                "unknown packet kind {other}"
            ))),
        }
    }
}

/// Reassembled encoded video frame ready for hardware decoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EncodedVideoFrame {
    pub frame_id: u32,
    pub pts_us: u64,
    pub is_keyframe: bool,
    pub is_codec_config: bool,
    pub codec: VideoCodec,
    pub payload: Bytes,
}

/// Decoded/PCM audio packet tagged with its separated `AudioTrackKind` (`Game` or `Mic`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioPacket {
    pub track: AudioTrackKind,
    pub seq: u32,
    pub pts_us: u64,
    pub sample_rate_hz: u32,
    pub channels: u8,
    pub pcm_i16_le: Bytes,
}

/// Result of feeding one UDP datagram into `DualIngestPipeline`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestOutput {
    Incomplete,
    VideoFrame(u32),
    AudioFrame(AudioPacket),
}

/// Parsed single UDP cast chunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CastPacketChunk {
    pub kind: PacketKind,
    pub codec: VideoCodec,
    pub is_keyframe: bool,
    pub is_codec_config: bool,
    pub frame_id: u32,
    pub chunk_idx: u16,
    pub total_chunks: u16,
    pub pts_us: u64,
    pub payload: Bytes,
}

/// Ingest pipeline errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IngestError {
    MalformedChunk(String),
    ControlDisabledForCastOnly,
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedChunk(msg) => write!(f, "malformed cast chunk: {msg}"),
            Self::ControlDisabledForCastOnly => {
                write!(
                    f,
                    "control channel cannot be bound on iOS cast-only ingest sink"
                )
            }
        }
    }
}

impl std::error::Error for IngestError {}

/// Dual-ingest mode derived strictly from the negotiated session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IngestRole {
    AndroidFullIngest,
    IosCastOnlySink,
}

/// Dual-ingest pipeline coordinator isolating Android full ingest from iOS cast-only sink.
#[derive(Debug)]
pub struct DualIngestPipeline {
    pub session_id: String,
    pub role: IngestRole,
    pub reassembler: FrameReassembler,
    pub jitter_buffer: FramePacedJitterBuffer,
    pub frames_received: u64,
    pub audio_game_packets: u64,
    pub audio_mic_packets: u64,
}

impl DualIngestPipeline {
    /// Creates an ingest pipeline matching the negotiated session capabilities.
    pub fn for_session(session: &HandshakeResponse) -> Self {
        let role = match session.negotiated_mode {
            SessionMode::CastPlusControl => IngestRole::AndroidFullIngest,
            SessionMode::CastOnly => IngestRole::IosCastOnlySink,
        };
        Self {
            session_id: session.session_id.clone(),
            role,
            reassembler: FrameReassembler::new(),
            jitter_buffer: FramePacedJitterBuffer::new(session.capabilities.max_fps),
            frames_received: 0,
            audio_game_packets: 0,
            audio_mic_packets: 0,
        }
    }

    /// Returns `true` only if bidirectional control is allowed by this ingest role.
    pub fn control_channel_allowed(&self) -> bool {
        self.role == IngestRole::AndroidFullIngest
    }

    /// Guard called before attaching any control socket handler.
    pub fn ensure_control_allowed(&self) -> Result<(), IngestError> {
        if self.control_channel_allowed() {
            Ok(())
        } else {
            Err(IngestError::ControlDisabledForCastOnly)
        }
    }

    /// Feeds one raw UDP datagram into video reassembly or separated audio track routing.
    pub fn push_datagram(&mut self, raw: &[u8]) -> Result<IngestOutput, IngestError> {
        let chunk = decode_chunk(raw)?;
        match chunk.kind {
            PacketKind::Video => {
                if let Some(frame) = self.reassembler.push_chunk(chunk)? {
                    let fid = frame.frame_id;
                    self.frames_received += 1;
                    self.jitter_buffer.push(frame);
                    return Ok(IngestOutput::VideoFrame(fid));
                }
                Ok(IngestOutput::Incomplete)
            }
            PacketKind::AudioGame | PacketKind::AudioMic => {
                let pkt = parse_audio_chunk(chunk)?;
                match pkt.track {
                    AudioTrackKind::Game => self.audio_game_packets += 1,
                    AudioTrackKind::Mic => self.audio_mic_packets += 1,
                    AudioTrackKind::Alerts => {}
                }
                Ok(IngestOutput::AudioFrame(pkt))
            }
        }
    }
}

/// Encodes a single low-latency PCM16 audio frame (`<= 1196` bytes PCM) into an MTU-safe `"SD"` UDP datagram.
pub fn encode_audio_packet(pkt: &AudioPacket) -> Result<Bytes, IngestError> {
    let kind = match pkt.track {
        AudioTrackKind::Game => PacketKind::AudioGame,
        AudioTrackKind::Mic => PacketKind::AudioMic,
        AudioTrackKind::Alerts => {
            return Err(IngestError::MalformedChunk(
                "alerts track is desktop-local only".to_string(),
            ));
        }
    };
    if pkt.pcm_i16_le.len() + 4 > MAX_CHUNK_PAYLOAD {
        return Err(IngestError::MalformedChunk(
            "audio frame exceeds single-datagram MTU budget".to_string(),
        ));
    }
    let sr_khz = u8::try_from(pkt.sample_rate_hz / 1_000).unwrap_or(48);

    let mut buf = BytesMut::with_capacity(CAST_HEADER_LEN + 4 + pkt.pcm_i16_le.len());
    buf.put_slice(&CHUNK_MAGIC);
    buf.put_u8(0);
    buf.put_u8(kind as u8);
    buf.put_u32(pkt.seq);
    buf.put_u16(0);
    buf.put_u16(1);
    buf.put_u64(pkt.pts_us);
    buf.put_u8(sr_khz);
    buf.put_u8(pkt.channels.max(1));
    buf.put_u16(0);
    buf.put_slice(&pkt.pcm_i16_le);
    Ok(buf.freeze())
}

fn parse_audio_chunk(chunk: CastPacketChunk) -> Result<AudioPacket, IngestError> {
    if chunk.payload.len() < 4 {
        return Err(IngestError::MalformedChunk(
            "audio chunk missing 4-byte PCM metadata header".to_string(),
        ));
    }
    let track = match chunk.kind {
        PacketKind::AudioGame => AudioTrackKind::Game,
        PacketKind::AudioMic => AudioTrackKind::Mic,
        PacketKind::Video => unreachable!(),
    };
    let sr_khz = u32::from(chunk.payload[0]).max(8);
    let channels = chunk.payload[1].max(1);
    Ok(AudioPacket {
        track,
        seq: chunk.frame_id,
        pts_us: chunk.pts_us,
        sample_rate_hz: sr_khz * 1_000,
        channels,
        pcm_i16_le: chunk.payload.slice(4..),
    })
}

/// Splits an encoded video frame into MTU-safe UDP datagrams.
pub fn encode_video_frame_chunks(frame: &EncodedVideoFrame) -> Vec<Bytes> {
    let payload = &frame.payload;
    let total_chunks = payload.len().div_ceil(MAX_CHUNK_PAYLOAD).max(1);
    let total_u16 = u16::try_from(total_chunks).unwrap_or(u16::MAX);

    let mut flags = 0u8;
    if frame.is_keyframe {
        flags |= 0b001;
    }
    if frame.codec == VideoCodec::Hevc {
        flags |= 0b010;
    }
    if frame.is_codec_config {
        flags |= 0b100;
    }

    let mut out = Vec::with_capacity(total_chunks);
    for idx in 0..total_chunks {
        let start = idx * MAX_CHUNK_PAYLOAD;
        let end = (start + MAX_CHUNK_PAYLOAD).min(payload.len());
        let slice = if payload.is_empty() {
            &[][..]
        } else {
            &payload[start..end]
        };

        let mut buf = BytesMut::with_capacity(CAST_HEADER_LEN + slice.len());
        buf.put_slice(&CHUNK_MAGIC);
        buf.put_u8(flags);
        buf.put_u8(PacketKind::Video as u8);
        buf.put_u32(frame.frame_id);
        buf.put_u16(idx as u16);
        buf.put_u16(total_u16);
        buf.put_u64(frame.pts_us);
        buf.put_slice(slice);
        out.push(buf.freeze());
    }
    out
}

/// Parses a single UDP cast datagram into a `CastPacketChunk`.
pub fn decode_chunk(raw: &[u8]) -> Result<CastPacketChunk, IngestError> {
    if raw.len() < CAST_HEADER_LEN {
        return Err(IngestError::MalformedChunk(
            "datagram shorter than 20B header".to_string(),
        ));
    }
    if raw[0..2] != CHUNK_MAGIC {
        return Err(IngestError::MalformedChunk(
            "invalid magic bytes".to_string(),
        ));
    }

    let flags = raw[2];
    let kind = PacketKind::try_from(raw[3])?;
    let frame_id = u32::from_be_bytes([raw[4], raw[5], raw[6], raw[7]]);
    let chunk_idx = u16::from_be_bytes([raw[8], raw[9]]);
    let total_chunks = u16::from_be_bytes([raw[10], raw[11]]);
    let pts_us = u64::from_be_bytes([
        raw[12], raw[13], raw[14], raw[15], raw[16], raw[17], raw[18], raw[19],
    ]);

    if total_chunks == 0 || chunk_idx >= total_chunks {
        return Err(IngestError::MalformedChunk(format!(
            "invalid chunk index {chunk_idx}/{total_chunks}"
        )));
    }

    Ok(CastPacketChunk {
        kind,
        codec: if (flags & 0b010) != 0 {
            VideoCodec::Hevc
        } else {
            VideoCodec::H264
        },
        is_keyframe: (flags & 0b001) != 0,
        is_codec_config: (flags & 0b100) != 0,
        frame_id,
        chunk_idx,
        total_chunks,
        pts_us,
        payload: Bytes::copy_from_slice(&raw[CAST_HEADER_LEN..]),
    })
}

#[derive(Debug)]
struct InFlightFrame {
    codec: VideoCodec,
    is_keyframe: bool,
    is_codec_config: bool,
    pts_us: u64,
    total_chunks: u16,
    chunks: Vec<Option<Bytes>>,
    received: u16,
}

/// Reassembles fragmented UDP video chunks and caches SPS/PPS codec config for fast recovery.
#[derive(Debug, Default)]
pub struct FrameReassembler {
    in_flight: BTreeMap<u32, InFlightFrame>,
    cached_codec_config: Option<Bytes>,
    idr_requested: bool,
}

impl FrameReassembler {
    /// Creates an empty reassembler.
    pub fn new() -> Self {
        Self::default()
    }

    /// Consumes a chunk and returns a completed `EncodedVideoFrame` once all chunks arrive.
    pub fn push_chunk(
        &mut self,
        chunk: CastPacketChunk,
    ) -> Result<Option<EncodedVideoFrame>, IngestError> {
        if !self.in_flight.contains_key(&chunk.frame_id)
            && self.in_flight.len() >= MAX_IN_FLIGHT_FRAMES
        {
            if let Some((&oldest_id, _)) = self.in_flight.iter().next() {
                if oldest_id < chunk.frame_id {
                    self.in_flight.remove(&oldest_id);
                    self.idr_requested = true;
                }
            }
        }

        let entry = self
            .in_flight
            .entry(chunk.frame_id)
            .or_insert_with(|| InFlightFrame {
                codec: chunk.codec,
                is_keyframe: chunk.is_keyframe,
                is_codec_config: chunk.is_codec_config,
                pts_us: chunk.pts_us,
                total_chunks: chunk.total_chunks,
                chunks: vec![None; chunk.total_chunks as usize],
                received: 0,
            });

        if entry.total_chunks != chunk.total_chunks {
            return Err(IngestError::MalformedChunk(
                "mismatched total_chunks for frame_id".to_string(),
            ));
        }

        let idx = chunk.chunk_idx as usize;
        if entry.chunks[idx].is_none() {
            entry.chunks[idx] = Some(chunk.payload);
            entry.received += 1;
        }

        if entry.received < entry.total_chunks {
            return Ok(None);
        }

        let completed = self
            .in_flight
            .remove(&chunk.frame_id)
            .expect("entry just checked");
        let total_len: usize = completed
            .chunks
            .iter()
            .filter_map(|c| c.as_ref().map(Bytes::len))
            .sum();

        let mut assembled = BytesMut::with_capacity(total_len);
        for part in completed.chunks.into_iter().flatten() {
            assembled.put_slice(&part);
        }
        let mut payload = assembled.freeze();

        if completed.is_codec_config {
            self.cached_codec_config = Some(payload.clone());
        } else if completed.is_keyframe {
            if let Some(cfg) = &self.cached_codec_config {
                let mut with_cfg = BytesMut::with_capacity(cfg.len() + payload.len());
                with_cfg.put_slice(cfg);
                with_cfg.put_slice(&payload);
                payload = with_cfg.freeze();
            }
        }

        Ok(Some(EncodedVideoFrame {
            frame_id: chunk.frame_id,
            pts_us: completed.pts_us,
            is_keyframe: completed.is_keyframe,
            is_codec_config: completed.is_codec_config,
            codec: completed.codec,
            payload,
        }))
    }

    /// Returns cached SPS/PPS/VPS codec config NAL units if seen.
    pub fn cached_codec_config(&self) -> Option<&Bytes> {
        self.cached_codec_config.as_ref()
    }

    /// Returns and clears whether an IDR keyframe should be requested from the sender.
    pub fn take_idr_request(&mut self) -> bool {
        let was = self.idr_requested;
        self.idr_requested = false;
        was
    }
}

/// Constant-FPS jitter buffer prioritizing steady frame pacing over bursty queue depth.
#[derive(Debug)]
pub struct FramePacedJitterBuffer {
    queue: VecDeque<EncodedVideoFrame>,
    frame_interval: Duration,
    max_buffered: usize,
    last_emit: Option<Instant>,
    pub dropped_non_idr: u64,
}

impl FramePacedJitterBuffer {
    /// Creates a jitter buffer paced at `target_fps` (clamped 30..=120).
    pub fn new(target_fps: u16) -> Self {
        let fps = u64::from(target_fps.clamp(30, 120));
        Self {
            queue: VecDeque::with_capacity(DEFAULT_MAX_BUFFERED_FRAMES + 1),
            frame_interval: Duration::from_nanos(1_000_000_000 / fps),
            max_buffered: DEFAULT_MAX_BUFFERED_FRAMES,
            last_emit: None,
            dropped_non_idr: 0,
        }
    }

    /// Pushes a reassembled frame, dropping oldest non-IDR frames when latency cap is exceeded.
    pub fn push(&mut self, frame: EncodedVideoFrame) {
        self.queue.push_back(frame);
        while self.queue.len() > self.max_buffered {
            if let Some(pos) = self
                .queue
                .iter()
                .position(|f| !f.is_keyframe && !f.is_codec_config)
            {
                self.queue.remove(pos);
                self.dropped_non_idr += 1;
            } else {
                // Only keyframes/config left; drop oldest to keep bounded latency.
                self.queue.pop_front();
                break;
            }
        }
    }

    /// Pops the next frame when the constant-FPS pacing schedule is due (2ms jitter tolerance).
    pub fn pop_if_due(&mut self, now: Instant) -> Option<EncodedVideoFrame> {
        if self.queue.is_empty() {
            return None;
        }
        let tolerance = Duration::from_millis(2);
        if let Some(prev) = self.last_emit {
            let min_wait = self.frame_interval.saturating_sub(tolerance);
            if now.duration_since(prev) < min_wait {
                return None;
            }
            let next_target = prev + self.frame_interval;
            self.last_emit = Some(if now > next_target + self.frame_interval {
                now
            } else {
                next_target
            });
        } else {
            self.last_emit = Some(now);
        }
        self.queue.pop_front()
    }

    /// Current queued frame count.
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Returns `true` if no frames are queued.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syncdeck_protocol::{
        AudioTrackKind, ClientInfo, ClientOs, HostInfo, HostOs, PersistenceConfig,
        SessionCapabilities, PROTOCOL_VERSION,
    };

    fn dummy_handshake(mode: SessionMode) -> HandshakeResponse {
        let is_android = mode == SessionMode::CastPlusControl;
        HandshakeResponse {
            protocol_version: PROTOCOL_VERSION.to_string(),
            session_id: "sess-1".to_string(),
            lease_token: "lease-1234567890abcdef".to_string(),
            negotiated_mode: mode,
            show_anticheat_warning: is_android,
            client: ClientInfo {
                os: if is_android {
                    ClientOs::Android
                } else {
                    ClientOs::Ios
                },
                app_version: "0.1.0".to_string(),
                device_name: None,
            },
            host: HostInfo {
                os: HostOs::Windows,
                receiver_version: "0.1.0".to_string(),
                device_name: None,
            },
            capabilities: SessionCapabilities {
                video_codecs: vec![VideoCodec::H264],
                audio_tracks: vec![AudioTrackKind::Game],
                control: is_android,
                keymap: is_android,
                max_fps: 60,
            },
            persistence: PersistenceConfig::default(),
            media_udp_port: 55_101,
        }
    }

    #[test]
    fn reassembles_multi_chunk_video_frame_out_of_order() {
        let payload = Bytes::from(vec![0xAB; 3_100]);
        let frame = EncodedVideoFrame {
            frame_id: 42,
            pts_us: 16_667,
            is_keyframe: true,
            is_codec_config: false,
            codec: VideoCodec::H264,
            payload: payload.clone(),
        };

        let chunks = encode_video_frame_chunks(&frame);
        assert_eq!(chunks.len(), 3);

        let mut reassembler = FrameReassembler::new();
        assert!(reassembler
            .push_chunk(decode_chunk(&chunks[2]).unwrap())
            .unwrap()
            .is_none());
        assert!(reassembler
            .push_chunk(decode_chunk(&chunks[0]).unwrap())
            .unwrap()
            .is_none());
        let out = reassembler
            .push_chunk(decode_chunk(&chunks[1]).unwrap())
            .unwrap()
            .expect("3rd chunk completes frame");
        assert_eq!(out, frame);
    }

    #[test]
    fn evicting_incomplete_frame_triggers_idr_request() {
        let mut reassembler = FrameReassembler::new();
        for fid in 1..=20 {
            let chunk = CastPacketChunk {
                kind: PacketKind::Video,
                codec: VideoCodec::H264,
                is_keyframe: false,
                is_codec_config: false,
                frame_id: fid,
                chunk_idx: 0,
                total_chunks: 2,
                pts_us: u64::from(fid) * 16_667,
                payload: Bytes::from_static(b"partial"),
            };
            assert!(reassembler.push_chunk(chunk).unwrap().is_none());
        }
        assert!(reassembler.take_idr_request());
        assert!(!reassembler.take_idr_request());
    }

    #[test]
    fn jitter_buffer_drops_stale_non_idr_preserving_keyframe() {
        let mut jb = FramePacedJitterBuffer::new(60);
        for fid in 1..=5 {
            jb.push(EncodedVideoFrame {
                frame_id: fid,
                pts_us: u64::from(fid) * 16_667,
                is_keyframe: fid == 2,
                is_codec_config: false,
                codec: VideoCodec::H264,
                payload: Bytes::from_static(b"nal"),
            });
        }
        assert_eq!(jb.len(), 3);
        assert_eq!(jb.dropped_non_idr, 2);

        let t0 = Instant::now();
        let first = jb.pop_if_due(t0).expect("first frame due immediately");
        assert_eq!(first.frame_id, 2); // Keyframe preserved!
        assert!(jb.pop_if_due(t0 + Duration::from_millis(5)).is_none());
        assert!(jb.pop_if_due(t0 + Duration::from_millis(17)).is_some());
    }

    #[test]
    fn ios_ingest_sink_forbids_control_channel() {
        let ios_pipe = DualIngestPipeline::for_session(&dummy_handshake(SessionMode::CastOnly));
        assert!(!ios_pipe.control_channel_allowed());
        assert_eq!(
            ios_pipe.ensure_control_allowed(),
            Err(IngestError::ControlDisabledForCastOnly)
        );

        let android_pipe =
            DualIngestPipeline::for_session(&dummy_handshake(SessionMode::CastPlusControl));
        assert!(android_pipe.ensure_control_allowed().is_ok());
    }

    #[test]
    fn routes_separated_game_and_mic_audio_tracks() {
        let mut pipe =
            DualIngestPipeline::for_session(&dummy_handshake(SessionMode::CastPlusControl));

        let game = AudioPacket {
            track: AudioTrackKind::Game,
            seq: 1,
            pts_us: 10_000,
            sample_rate_hz: 48_000,
            channels: 2,
            pcm_i16_le: Bytes::from(vec![0x11; 960]),
        };
        let mic = AudioPacket {
            track: AudioTrackKind::Mic,
            seq: 1,
            pts_us: 10_000,
            sample_rate_hz: 48_000,
            channels: 1,
            pcm_i16_le: Bytes::from(vec![0x22; 480]),
        };

        let d1 = encode_audio_packet(&game).expect("encode game");
        let d2 = encode_audio_packet(&mic).expect("encode mic");

        assert_eq!(
            pipe.push_datagram(&d1).unwrap(),
            IngestOutput::AudioFrame(game)
        );
        assert_eq!(
            pipe.push_datagram(&d2).unwrap(),
            IngestOutput::AudioFrame(mic)
        );
        assert_eq!(pipe.audio_game_packets, 1);
        assert_eq!(pipe.audio_mic_packets, 1);
    }

    #[test]
    fn reassembler_prepends_cached_sps_pps_and_pacer_tolerates_timer_jitter() {
        let mut reassembler = FrameReassembler::new();
        let cfg = CastPacketChunk {
            kind: PacketKind::Video,
            codec: VideoCodec::H264,
            is_keyframe: false,
            is_codec_config: true,
            frame_id: 1,
            chunk_idx: 0,
            total_chunks: 1,
            pts_us: 0,
            payload: Bytes::from_static(b"SPS_PPS_"),
        };
        assert!(reassembler.push_chunk(cfg).unwrap().is_some());

        let idr = CastPacketChunk {
            kind: PacketKind::Video,
            codec: VideoCodec::H264,
            is_keyframe: true,
            is_codec_config: false,
            frame_id: 2,
            chunk_idx: 0,
            total_chunks: 1,
            pts_us: 16_667,
            payload: Bytes::from_static(b"IDR_DATA"),
        };
        let out = reassembler.push_chunk(idr).unwrap().unwrap();
        assert_eq!(out.payload, Bytes::from_static(b"SPS_PPS_IDR_DATA"));

        let mut jb = FramePacedJitterBuffer::new(60);
        jb.push(out.clone());
        jb.push(out);
        let t0 = Instant::now();
        assert!(jb.pop_if_due(t0).is_some());
        assert!(jb.pop_if_due(t0 + Duration::from_micros(15_500)).is_some());
    }

    #[test]
    fn soak_30_minutes_108k_frames_bounded_memory() {
        let mut reassembler = FrameReassembler::new();
        let mut jb = FramePacedJitterBuffer::new(60);
        let mut t = Instant::now();
        let mut completed = 0u64;

        for fid in 1..=108_000u32 {
            // Simulate 2% incomplete-frame packet loss to stress eviction bounds.
            if fid.is_multiple_of(50) {
                let partial = CastPacketChunk {
                    kind: PacketKind::Video,
                    codec: VideoCodec::H264,
                    is_keyframe: false,
                    is_codec_config: false,
                    frame_id: fid,
                    chunk_idx: 0,
                    total_chunks: 2,
                    pts_us: u64::from(fid) * 16_667,
                    payload: Bytes::from_static(b"partial"),
                };
                assert!(reassembler.push_chunk(partial).unwrap().is_none());
            } else {
                let full = CastPacketChunk {
                    kind: PacketKind::Video,
                    codec: VideoCodec::H264,
                    is_keyframe: fid.is_multiple_of(120),
                    is_codec_config: false,
                    frame_id: fid,
                    chunk_idx: 0,
                    total_chunks: 1,
                    pts_us: u64::from(fid) * 16_667,
                    payload: Bytes::from_static(b"frame"),
                };
                if let Some(frame) = reassembler.push_chunk(full).unwrap() {
                    completed += 1;
                    jb.push(frame);
                }
            }
            t += Duration::from_micros(16_667);
            let _ = jb.pop_if_due(t);
            assert!(reassembler.in_flight.len() <= MAX_IN_FLIGHT_FRAMES);
            assert!(jb.len() <= DEFAULT_MAX_BUFFERED_FRAMES);
        }
        assert!(completed > 105_000);
    }
}
