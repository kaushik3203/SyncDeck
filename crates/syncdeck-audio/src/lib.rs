//! Separated audio track routing (`game`, `mic`, `alerts`) with lip-sync drift control and OS-isolated sinks.

pub mod platform;

use std::collections::{HashMap, VecDeque};
use std::fmt;
use syncdeck_protocol::AudioTrackKind;

/// Maximum tolerated A/V lip-sync drift in microseconds (`< 40ms` contract).
pub const MAX_AV_DRIFT_US: i64 = 40_000;

/// Represents an OS audio playback endpoint (speakers, headset, or virtual cable for OBS).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioEndpoint {
    pub id: String,
    pub label: String,
    pub is_default: bool,
}

/// Lip-sync drift evaluation outcome for an incoming audio frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioSyncDecision {
    Play,
    TrimLate,
    HoldAhead,
}

/// Tracks video/audio PTS alignment across independent device clocks so A/V drift stays `< 40ms`.
#[derive(Debug, Default)]
pub struct AudioSyncController {
    latest_video_pts_us: Option<u64>,
    baseline_offset_us: Option<i64>,
    pub trimmed_frames: u64,
    pub held_frames: u64,
}

impl AudioSyncController {
    /// Updates the reference video presentation timestamp.
    pub fn update_video_pts(&mut self, video_pts_us: u64) {
        self.latest_video_pts_us = Some(video_pts_us);
    }

    /// Evaluates whether an audio packet at `audio_pts_us` should play, trim, or hold,
    /// calibrating the initial clock epoch offset automatically on the first aligned sample.
    pub fn evaluate(&mut self, audio_pts_us: u64) -> AudioSyncDecision {
        let Some(video_pts) = self.latest_video_pts_us else {
            return AudioSyncDecision::Play;
        };
        let raw_offset = audio_pts_us as i64 - video_pts as i64;
        let baseline = *self.baseline_offset_us.get_or_insert(raw_offset);
        let drift_us = raw_offset - baseline;

        if drift_us < -MAX_AV_DRIFT_US {
            self.trimmed_frames += 1;
            AudioSyncDecision::TrimLate
        } else if drift_us > MAX_AV_DRIFT_US {
            self.held_frames += 1;
            AudioSyncDecision::HoldAhead
        } else {
            AudioSyncDecision::Play
        }
    }
}

/// Errors produced by audio endpoint enumeration or routing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioError {
    InitFailed(String),
    RouteFailed(String),
}

impl fmt::Display for AudioError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InitFailed(msg) => write!(f, "audio backend init failed: {msg}"),
            Self::RouteFailed(msg) => write!(f, "audio routing failed: {msg}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// OS-isolated audio track routing trait (`windows`, `macos`, `linux`).
pub trait AudioTrackRouter: Send {
    fn backend_name(&self) -> &'static str;
    fn enumerate_output_devices(&self) -> Result<Vec<AudioEndpoint>, AudioError>;
    fn assign_track_device(&mut self, track: AudioTrackKind, device_id: Option<String>);
    fn push_pcm_i16(
        &mut self,
        track: AudioTrackKind,
        sample_rate_hz: u32,
        channels: u8,
        pcm_i16_le: &[u8],
    ) -> Result<(), AudioError>;
}

/// Per-track ring buffer and mute/routing state.
#[derive(Debug, Default)]
pub struct TrackState {
    pub muted: bool,
    pub assigned_device_id: Option<String>,
    pub packets_routed: u64,
    pub queued_chunks: VecDeque<Vec<u8>>,
}

/// Coordinates separated `Game`, `Mic`, and `Alerts` tracks with lip-sync drift control.
pub struct MultiTrackAudioEngine {
    pub sync: AudioSyncController,
    tracks: HashMap<AudioTrackKind, TrackState>,
    router: Box<dyn AudioTrackRouter>,
}

impl MultiTrackAudioEngine {
    /// Initializes the engine with the active OS audio routing backend.
    pub fn new() -> Result<Self, AudioError> {
        let router = platform::create_router()?;
        let mut tracks = HashMap::new();
        tracks.insert(AudioTrackKind::Game, TrackState::default());
        tracks.insert(AudioTrackKind::Mic, TrackState::default());
        tracks.insert(AudioTrackKind::Alerts, TrackState::default());
        Ok(Self {
            sync: AudioSyncController::default(),
            tracks,
            router,
        })
    }

    /// Lists available OS output endpoints for routing `Game`, `Mic`, and `Alerts`.
    pub fn output_devices(&self) -> Result<Vec<AudioEndpoint>, AudioError> {
        self.router.enumerate_output_devices()
    }

    /// Assigns an independent OS playback/virtual-cable device to a single track.
    pub fn assign_track_device(&mut self, track: AudioTrackKind, device_id: Option<String>) {
        if let Some(st) = self.tracks.get_mut(&track) {
            st.assigned_device_id = device_id.clone();
        }
        self.router.assign_track_device(track, device_id);
    }

    /// Mutes or unmutes an individual track without affecting other tracks.
    pub fn set_track_muted(&mut self, track: AudioTrackKind, muted: bool) {
        if let Some(st) = self.tracks.get_mut(&track) {
            st.muted = muted;
        }
    }

    /// Updates reference video PTS for lip-sync drift alignment.
    pub fn update_video_pts(&mut self, video_pts_us: u64) {
        self.sync.update_video_pts(video_pts_us);
    }

    /// Routes an incoming `Game` or `Mic` PCM16 chunk while enforcing `< 40ms` lip-sync drift.
    pub fn push_track_pcm(
        &mut self,
        track: AudioTrackKind,
        pts_us: u64,
        sample_rate_hz: u32,
        channels: u8,
        pcm_i16_le: &[u8],
    ) -> Result<AudioSyncDecision, AudioError> {
        let decision = if track == AudioTrackKind::Alerts {
            AudioSyncDecision::Play
        } else {
            self.sync.evaluate(pts_us)
        };

        if decision == AudioSyncDecision::TrimLate {
            return Ok(decision);
        }

        let muted = self.tracks.get(&track).is_some_and(|s| s.muted);
        if muted {
            return Ok(decision);
        }

        if let Some(st) = self.tracks.get_mut(&track) {
            st.packets_routed += 1;
            if st.queued_chunks.len() >= 16 {
                st.queued_chunks.pop_front();
            }
            st.queued_chunks.push_back(pcm_i16_le.to_vec());
        }

        self.router
            .push_pcm_i16(track, sample_rate_hz, channels, pcm_i16_le)?;
        Ok(decision)
    }

    /// Emits a desktop-local alert tone strictly onto `AudioTrackKind::Alerts` (isolated from `Game`/`Mic`).
    pub fn push_alert_chime(&mut self) -> Result<(), AudioError> {
        // 5ms of soft 48kHz mono PCM16 silence/ping marker isolated to Alerts.
        let alert_pcm = vec![0u8; 480 * 2];
        self.push_track_pcm(AudioTrackKind::Alerts, 0, 48_000, 1, &alert_pcm)?;
        Ok(())
    }

    /// Returns routed packet count for a given track.
    pub fn track_packet_count(&self, track: AudioTrackKind) -> u64 {
        self.tracks.get(&track).map_or(0, |t| t.packets_routed)
    }
}

/// Returns the active audio routing backend name for the current OS.
pub fn active_backend_name() -> &'static str {
    platform::backend_name()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_40ms_lip_sync_drift_window_across_independent_clock_epochs() {
        let mut sync = AudioSyncController::default();
        // Video clock starts at 16.6ms while Audio clock uses monotonic uptime 5,000,000,000us.
        sync.update_video_pts(16_667);
        assert_eq!(sync.evaluate(5_000_000_000), AudioSyncDecision::Play);

        // Advance both clocks evenly by 100ms -> stays within 40ms window.
        sync.update_video_pts(116_667);
        assert_eq!(sync.evaluate(5_000_110_000), AudioSyncDecision::Play);
        assert_eq!(sync.evaluate(5_000_080_000), AudioSyncDecision::Play);

        // Audio falls > 40ms behind video -> TrimLate.
        assert_eq!(sync.evaluate(5_000_050_000), AudioSyncDecision::TrimLate);
        // Audio jumps > 40ms ahead of video -> HoldAhead.
        assert_eq!(sync.evaluate(5_000_155_000), AudioSyncDecision::HoldAhead);
        assert_eq!(sync.trimmed_frames, 1);
        assert_eq!(sync.held_frames, 1);
    }

    #[test]
    fn isolates_game_mic_and_alerts_tracks_independently() {
        let mut engine = MultiTrackAudioEngine::new().expect("audio engine init");
        engine.set_track_muted(AudioTrackKind::Mic, true);

        let pcm = vec![0x01; 960];
        engine
            .push_track_pcm(AudioTrackKind::Game, 10_000, 48_000, 2, &pcm)
            .expect("route game");
        engine
            .push_track_pcm(AudioTrackKind::Mic, 10_000, 48_000, 1, &pcm[..480])
            .expect("muted mic ignored");
        engine.push_alert_chime().expect("route alert");

        assert_eq!(engine.track_packet_count(AudioTrackKind::Game), 1);
        assert_eq!(engine.track_packet_count(AudioTrackKind::Mic), 0);
        assert_eq!(engine.track_packet_count(AudioTrackKind::Alerts), 1);
    }
}
