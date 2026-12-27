//! CLI mock client for simulating Android and iOS handshakes, chunked UDP video cast, and reconnect cycles.

use bytes::Bytes;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use syncdeck_ingest::{
    encode_audio_packet, encode_video_frame_chunks, AudioPacket, EncodedVideoFrame,
};
use syncdeck_protocol::{
    AudioTrackKind, ClientInfo, ClientOs, ControlEventKind, DisconnectReason, HandshakeRequest,
    HandshakeResponse, PersistenceConfig, SessionCapabilities, SessionMode, SignalingMessage,
    VideoCodec, PROTOCOL_VERSION,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpStream, UdpSocket};

#[derive(Clone, Copy)]
enum TestScenario {
    AndroidReconnect,
    IosCastOnly,
    Stress,
    All,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut addr = "127.0.0.1:55100".to_string();
    let mut ui_addr: Option<String> = None;
    let mut scenario = TestScenario::All;
    let mut args = std::env::args().skip(1);

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--addr" => {
                if let Some(v) = args.next() {
                    addr = v;
                }
            }
            "--ui-addr" => {
                if let Some(v) = args.next() {
                    ui_addr = Some(v);
                }
            }
            "--stress" => scenario = TestScenario::Stress,
            "--os" => {
                if let Some(v) = args.next() {
                    scenario = match v.as_str() {
                        "android" => TestScenario::AndroidReconnect,
                        "ios" => TestScenario::IosCastOnly,
                        _ => TestScenario::All,
                    };
                }
            }
            _ => {}
        }
    }

    match scenario {
        TestScenario::AndroidReconnect => {
            run_android_reconnect_flow(&addr, ui_addr.as_deref()).await?
        }
        TestScenario::IosCastOnly => run_ios_cast_only_flow(&addr, ui_addr.as_deref()).await?,
        TestScenario::Stress => run_stress_soak_flow(&addr).await?,
        TestScenario::All => {
            run_android_reconnect_flow(&addr, ui_addr.as_deref()).await?;
            run_ios_cast_only_flow(&addr, ui_addr.as_deref()).await?;
        }
    }

    println!("[mock-client] ALL SCENARIOS PASSED");
    Ok(())
}

async fn run_android_reconnect_flow(
    addr: &str,
    ui_addr: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("[mock-client][android] connecting to {addr}...");
    let stream = TcpStream::connect(addr).await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let req = HandshakeRequest {
        protocol_version: PROTOCOL_VERSION.to_string(),
        client: ClientInfo {
            os: ClientOs::Android,
            app_version: "0.1.0".to_string(),
            device_name: Some("Mock-Pixel-8".to_string()),
        },
        capabilities: SessionCapabilities {
            video_codecs: vec![VideoCodec::H264, VideoCodec::Hevc],
            audio_tracks: vec![AudioTrackKind::Game, AudioTrackKind::Mic],
            control: true,
            keymap: true,
            max_fps: 60,
        },
        persistence: PersistenceConfig::default(),
    };

    write_json_line(&mut write_half, &req).await?;
    let resp: HandshakeResponse = read_json_line(&mut reader).await?;
    assert_eq!(resp.negotiated_mode, SessionMode::CastPlusControl);
    assert!(resp.capabilities.control);
    assert!(resp.capabilities.keymap);
    assert!(resp.show_anticheat_warning);
    println!(
        "[mock-client][android] handshake ok: session={} mode={}",
        resp.session_id,
        resp.negotiated_mode.badge_label()
    );

    // Send a multi-chunk H.264 Annex-B IDR frame (SPS + PPS + IDR) over UDP.
    let udp = UdpSocket::bind("0.0.0.0:0").await?;
    let host_ip = addr.split(':').next().unwrap_or("127.0.0.1");
    let udp_target = format!("{host_ip}:{}", resp.media_udp_port);

    let mut h264_idr = vec![
        0x00, 0x00, 0x00, 0x01, 0x67, 0x42, 0xC0, 0x1F, // SPS
        0x00, 0x00, 0x00, 0x01, 0x68, 0xCE, 0x3C, 0x80, // PPS
        0x00, 0x00, 0x00, 0x01, 0x65, 0x88, // IDR start
    ];
    h264_idr.resize(2_600, 0xAA); // Forces 3 UDP chunks across 1200B MTU boundary.

    let video_frame = EncodedVideoFrame {
        frame_id: 1,
        pts_us: 16_667,
        is_keyframe: true,
        is_codec_config: true,
        codec: VideoCodec::H264,
        payload: Bytes::from(h264_idr),
    };
    let chunks = encode_video_frame_chunks(&video_frame);
    for chunk in &chunks {
        udp.send_to(chunk, &udp_target).await?;
    }
    println!(
        "[mock-client][android] sent multi-chunk H.264 IDR frame ({} UDP chunks) to {udp_target}",
        chunks.len()
    );

    // Send separated Game (48kHz stereo 5ms) and Mic (48kHz mono 10ms) PCM16 audio frames.
    let game_audio = encode_audio_packet(&AudioPacket {
        track: AudioTrackKind::Game,
        seq: 1,
        pts_us: 16_667,
        sample_rate_hz: 48_000,
        channels: 2,
        pcm_i16_le: Bytes::from(vec![0x10; 960]),
    })?;
    let mic_audio = encode_audio_packet(&AudioPacket {
        track: AudioTrackKind::Mic,
        seq: 1,
        pts_us: 16_667,
        sample_rate_hz: 48_000,
        channels: 1,
        pcm_i16_le: Bytes::from(vec![0x20; 960]),
    })?;
    udp.send_to(&game_audio, &udp_target).await?;
    udp.send_to(&mic_audio, &udp_target).await?;
    println!("[mock-client][android] sent separated Game + Mic audio packets to {udp_target}");

    // Exchange 2 heartbeats before simulating transient drop.
    for seq in 1..=2 {
        let ping = SignalingMessage::Ping {
            session_id: resp.session_id.clone(),
            seq,
            timestamp_ms: now_ms(),
        };
        write_json_line(&mut write_half, &ping).await?;
        let pong: SignalingMessage = read_json_line(&mut reader).await?;
        assert!(matches!(pong, SignalingMessage::Pong { .. }));
    }

    // Simulate transient Wi-Fi drop: close TCP WITHOUT sending Disconnect.
    drop(write_half);
    drop(reader);
    println!("[mock-client][android] simulated transient drop; backing off 200ms...");
    tokio::time::sleep(Duration::from_millis(200)).await;

    // Silent reattach using preserved session_id + lease_token.
    let stream2 = TcpStream::connect(addr).await?;
    let (r2, mut w2) = stream2.into_split();
    let mut reader2 = BufReader::new(r2);

    let reattach = SignalingMessage::ReconnectRequest {
        session_id: resp.session_id.clone(),
        lease_token: resp.lease_token.clone(),
        seq: 3,
        last_acked_media_seq: 1,
        timestamp_ms: now_ms(),
    };
    write_json_line(&mut w2, &reattach).await?;
    let ack: SignalingMessage = read_json_line(&mut reader2).await?;
    match ack {
        SignalingMessage::ReconnectAck {
            session_id,
            idr_requested,
            ..
        } => {
            assert_eq!(session_id, resp.session_id);
            assert!(idr_requested);
            println!("[mock-client][android] silent reattach verified for {session_id}");
        }
        other => return Err(format!("expected ReconnectAck, got {other:?}").into()),
    }

    if let Some(ui) = ui_addr {
        let (code_before, _) = http_post(ui, "/api/control/test-tap").await?;
        assert_eq!(
            code_before, 403,
            "control must be blocked before Anti-Cheat ack"
        );

        let (code_ack, _) = http_post(ui, "/api/anticheat/ack").await?;
        assert_eq!(code_ack, 200);

        let (code_after, _) = http_post(ui, "/api/control/test-tap").await?;
        assert_eq!(code_after, 200);

        let pushed: SignalingMessage = read_json_line(&mut reader2).await?;
        assert!(matches!(
            pushed,
            SignalingMessage::Control {
                event: ControlEventKind::Touch { pointer_id: 2, .. },
                ..
            }
        ));
        println!("[mock-client][android] Anti-Cheat gate + live Control dispatch verified");
    }

    // Explicit user disconnect.
    let disc = SignalingMessage::Disconnect {
        session_id: resp.session_id,
        lease_token: resp.lease_token,
        seq: 4,
        timestamp_ms: now_ms(),
        disconnect_reason: DisconnectReason::UserInitiated,
    };
    write_json_line(&mut w2, &disc).await?;
    Ok(())
}

async fn run_ios_cast_only_flow(
    addr: &str,
    ui_addr: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    println!("[mock-client][ios] connecting to {addr} (verifying Cast Only clamp)...");
    let stream = TcpStream::connect(addr).await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let req = HandshakeRequest {
        protocol_version: PROTOCOL_VERSION.to_string(),
        client: ClientInfo {
            os: ClientOs::Ios,
            app_version: "0.1.0".to_string(),
            device_name: Some("Mock-iPhone-15".to_string()),
        },
        capabilities: SessionCapabilities {
            video_codecs: vec![VideoCodec::H264],
            audio_tracks: vec![AudioTrackKind::Game],
            control: true,
            keymap: true,
            max_fps: 60,
        },
        persistence: PersistenceConfig::default(),
    };

    write_json_line(&mut write_half, &req).await?;
    let resp: HandshakeResponse = read_json_line(&mut reader).await?;
    assert_eq!(resp.negotiated_mode, SessionMode::CastOnly);
    assert!(!resp.capabilities.control);
    assert!(!resp.capabilities.keymap);
    assert!(!resp.show_anticheat_warning);
    println!(
        "[mock-client][ios] cast-only clamp verified: session={} mode={}",
        resp.session_id,
        resp.negotiated_mode.badge_label()
    );

    if let Some(ui) = ui_addr {
        let (code_ios, _) = http_post(ui, "/api/control/test-tap").await?;
        assert_eq!(code_ios, 403, "iOS Cast-Only must block control endpoint");
        println!("[mock-client][ios] UI API control rejection (403) verified");
    }

    let disc = SignalingMessage::Disconnect {
        session_id: resp.session_id,
        lease_token: resp.lease_token,
        seq: 1,
        timestamp_ms: now_ms(),
        disconnect_reason: DisconnectReason::UserInitiated,
    };
    write_json_line(&mut write_half, &disc).await?;
    Ok(())
}

async fn write_json_line<W: AsyncWriteExt + Unpin, T: serde::Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    writer.write_all(line.as_bytes()).await?;
    writer.flush().await?;
    Ok(())
}

async fn read_json_line<R: AsyncBufReadExt + Unpin, T: serde::de::DeserializeOwned>(
    reader: &mut R,
) -> Result<T, Box<dyn std::error::Error>> {
    let mut line = String::new();
    let n = reader.read_line(&mut line).await?;
    if n == 0 {
        return Err("unexpected EOF while reading signaling line".into());
    }
    Ok(serde_json::from_str(line.trim())?)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

async fn http_post(ui_addr: &str, path: &str) -> Result<(u16, String), Box<dyn std::error::Error>> {
    let mut stream = TcpStream::connect(ui_addr).await?;
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {ui_addr}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await?;
    stream.flush().await?;
    let mut resp = String::new();
    stream.read_to_string(&mut resp).await?;
    let status = resp
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    Ok((status, resp))
}

async fn run_stress_soak_flow(addr: &str) -> Result<(), Box<dyn std::error::Error>> {
    println!("[mock-client][stress] starting 600-frame + 1200-audio + 5-roam resilience run...");
    let stream = TcpStream::connect(addr).await?;
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let req = HandshakeRequest {
        protocol_version: PROTOCOL_VERSION.to_string(),
        client: ClientInfo {
            os: ClientOs::Android,
            app_version: "0.1.0".to_string(),
            device_name: Some("Stress-Android".to_string()),
        },
        capabilities: SessionCapabilities {
            video_codecs: vec![VideoCodec::H264],
            audio_tracks: vec![AudioTrackKind::Game, AudioTrackKind::Mic],
            control: true,
            keymap: true,
            max_fps: 60,
        },
        persistence: PersistenceConfig::default(),
    };
    write_json_line(&mut write_half, &req).await?;
    let resp: HandshakeResponse = read_json_line(&mut reader).await?;

    let udp = UdpSocket::bind("0.0.0.0:0").await?;
    let host_ip = addr.split(':').next().unwrap_or("127.0.0.1");
    let udp_target = format!("{host_ip}:{}", resp.media_udp_port);

    for fid in 1..=600u32 {
        let mut nal = vec![
            0x00,
            0x00,
            0x00,
            0x01,
            if fid.is_multiple_of(60) { 0x65 } else { 0x41 },
        ];
        nal.resize(1_500, 0x55);
        let frame = EncodedVideoFrame {
            frame_id: fid,
            pts_us: u64::from(fid) * 16_667,
            is_keyframe: fid.is_multiple_of(60),
            is_codec_config: false,
            codec: VideoCodec::H264,
            payload: Bytes::from(nal),
        };
        for chunk in encode_video_frame_chunks(&frame) {
            udp.send_to(&chunk, &udp_target).await?;
        }
        let game = encode_audio_packet(&AudioPacket {
            track: AudioTrackKind::Game,
            seq: fid,
            pts_us: u64::from(fid) * 16_667,
            sample_rate_hz: 48_000,
            channels: 2,
            pcm_i16_le: Bytes::from(vec![0x11; 960]),
        })?;
        let mic = encode_audio_packet(&AudioPacket {
            track: AudioTrackKind::Mic,
            seq: fid,
            pts_us: u64::from(fid) * 16_667,
            sample_rate_hz: 48_000,
            channels: 1,
            pcm_i16_le: Bytes::from(vec![0x22; 960]),
        })?;
        udp.send_to(&game, &udp_target).await?;
        udp.send_to(&mic, &udp_target).await?;
    }

    drop(write_half);
    drop(reader);

    let mut last_write = None;
    for cycle in 1..=5u64 {
        let s = TcpStream::connect(addr).await?;
        let (r, mut w) = s.into_split();
        let mut rd = BufReader::new(r);
        let reattach = SignalingMessage::ReconnectRequest {
            session_id: resp.session_id.clone(),
            lease_token: resp.lease_token.clone(),
            seq: cycle,
            last_acked_media_seq: 600,
            timestamp_ms: now_ms(),
        };
        write_json_line(&mut w, &reattach).await?;
        let ack: SignalingMessage = read_json_line(&mut rd).await?;
        assert!(matches!(ack, SignalingMessage::ReconnectAck { .. }));
        last_write = Some(w);
    }

    if let Some(mut w) = last_write {
        let disc = SignalingMessage::Disconnect {
            session_id: resp.session_id,
            lease_token: resp.lease_token,
            seq: 99,
            timestamp_ms: now_ms(),
            disconnect_reason: DisconnectReason::UserInitiated,
        };
        write_json_line(&mut w, &disc).await?;
    }
    println!("[mock-client][stress] 600 video + 1200 audio + 5 roam cycles PASSED");
    Ok(())
}
