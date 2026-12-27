//! Shared wire types, capability negotiation contracts, and protocol constants.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Current SyncDeck LAN bridge protocol version.
pub const PROTOCOL_VERSION: &str = "1.0";

/// Maximum signaling NDJSON line size (64 KiB) to prevent unbounded memory allocation.
pub const MAX_SIGNALING_FRAME_BYTES: usize = 64 * 1024;

/// Default target frames per second for constant-FPS cast pacing.
pub const DEFAULT_TARGET_FPS: u16 = 60;

/// Supported mobile client operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientOs {
    Android,
    Ios,
}

/// Supported desktop receiver operating systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HostOs {
    Windows,
    Macos,
    Linux,
}

impl HostOs {
    /// Returns the compile-time target desktop OS.
    pub fn current() -> Self {
        #[cfg(target_os = "windows")]
        {
            Self::Windows
        }
        #[cfg(target_os = "macos")]
        {
            Self::Macos
        }
        #[cfg(target_os = "linux")]
        {
            Self::Linux
        }
    }

    /// Lowercase wire/TXT identifier for mDNS records.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
        }
    }
}

/// Negotiated session capability mode surfaced in onboarding UI badges.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionMode {
    CastPlusControl,
    CastOnly,
}

impl SessionMode {
    /// Human-readable onboarding badge label.
    pub fn badge_label(self) -> &'static str {
        match self {
            Self::CastPlusControl => "Cast + Control",
            Self::CastOnly => "Cast Only",
        }
    }
}

/// Supported hardware video codecs for LAN RTP/UDP cast ingest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VideoCodec {
    H264,
    Hevc,
}

/// Separated audio track kinds routed to OBS / external mixers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AudioTrackKind {
    Game,
    Mic,
    Alerts,
}

/// Mobile client identity sent during handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClientInfo {
    pub os: ClientOs,
    pub app_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

/// Desktop receiver identity returned during handshake.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostInfo {
    pub os: HostOs,
    pub receiver_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
}

/// Requested or negotiated session capabilities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionCapabilities {
    pub video_codecs: Vec<VideoCodec>,
    pub audio_tracks: Vec<AudioTrackKind>,
    pub control: bool,
    pub keymap: bool,
    #[serde(default = "default_max_fps")]
    pub max_fps: u16,
}

fn default_max_fps() -> u16 {
    DEFAULT_TARGET_FPS
}

/// Session persistence and reconnect lease parameters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PersistenceConfig {
    pub heartbeat_ms: u64,
    pub lease_ttl_ms: u64,
    pub auto_reconnect: bool,
}

impl Default for PersistenceConfig {
    fn default() -> Self {
        Self {
            heartbeat_ms: 2_500,
            lease_ttl_ms: 60_000,
            auto_reconnect: true,
        }
    }
}

/// Initial capability handshake request sent by a mobile client over LAN TCP.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandshakeRequest {
    pub protocol_version: String,
    pub client: ClientInfo,
    pub capabilities: SessionCapabilities,
    #[serde(default)]
    pub persistence: PersistenceConfig,
}

/// Capability handshake response returned by the desktop receiver.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HandshakeResponse {
    pub protocol_version: String,
    pub session_id: String,
    pub lease_token: String,
    pub negotiated_mode: SessionMode,
    pub show_anticheat_warning: bool,
    pub client: ClientInfo,
    pub host: HostInfo,
    pub capabilities: SessionCapabilities,
    pub persistence: PersistenceConfig,
    pub media_udp_port: u16,
}

/// Receiver-side stream health metrics carried in heartbeat acks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RxStats {
    pub fps_actual: f32,
    pub packet_loss_ppm: u32,
    pub jitter_us: u64,
    pub idr_requested: bool,
}

/// Reason a logical session was explicitly terminated.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DisconnectReason {
    UserInitiated,
}

/// Touch gesture phase for normalized multi-touch control events.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TouchAction {
    Down,
    Move,
    Up,
    Cancel,
}

/// Input event dispatched from Desktop Receiver to Android when `control == true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ControlEventKind {
    Touch {
        pointer_id: u8,
        x_norm: f32,
        y_norm: f32,
        action: TouchAction,
    },
    Key {
        keycode: u32,
        pressed: bool,
    },
    MouseDelta {
        dx: f32,
        dy: f32,
        buttons: u8,
    },
}

impl ControlEventKind {
    /// Clamps normalized touch coordinates to `[0.0, 1.0]` and pointer IDs to `0..=9`.
    pub fn sanitized(self) -> Self {
        match self {
            Self::Touch {
                pointer_id,
                x_norm,
                y_norm,
                action,
            } => Self::Touch {
                pointer_id: pointer_id.min(9),
                x_norm: x_norm.clamp(0.0, 1.0),
                y_norm: y_norm.clamp(0.0, 1.0),
                action,
            },
            other => other,
        }
    }
}

/// Signaling control messages exchanged as newline-delimited JSON over LAN TCP.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "message_type", rename_all = "snake_case", deny_unknown_fields)]
pub enum SignalingMessage {
    Ping {
        session_id: String,
        seq: u64,
        timestamp_ms: u64,
    },
    Pong {
        session_id: String,
        seq: u64,
        timestamp_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rx_stats: Option<RxStats>,
    },
    ReconnectRequest {
        session_id: String,
        lease_token: String,
        seq: u64,
        last_acked_media_seq: u64,
        timestamp_ms: u64,
    },
    ReconnectAck {
        session_id: String,
        seq: u64,
        timestamp_ms: u64,
        idr_requested: bool,
    },
    Disconnect {
        session_id: String,
        lease_token: String,
        seq: u64,
        timestamp_ms: u64,
        disconnect_reason: DisconnectReason,
    },
    Control {
        session_id: String,
        seq: u64,
        timestamp_us: u64,
        event: ControlEventKind,
    },
}

/// Errors produced during protocol parsing or capability negotiation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    UnsupportedVersion { expected: &'static str, got: String },
    EmptyVideoCodecs,
    InvalidAppVersion,
    FrameTooLarge(usize),
    Serialization(String),
}

impl fmt::Display for ProtocolError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion { expected, got } => {
                write!(
                    f,
                    "unsupported protocol version {got} (expected {expected})"
                )
            }
            Self::EmptyVideoCodecs => write!(f, "at least one video codec must be offered"),
            Self::InvalidAppVersion => write!(f, "client app_version must not be empty"),
            Self::FrameTooLarge(size) => {
                write!(
                    f,
                    "signaling frame size {size} exceeds max {MAX_SIGNALING_FRAME_BYTES}"
                )
            }
            Self::Serialization(err) => write!(f, "protocol JSON error: {err}"),
        }
    }
}

impl std::error::Error for ProtocolError {}

/// Negotiates runtime session capabilities while strictly enforcing OS hard constraints.
pub fn negotiate_capabilities(
    req: &HandshakeRequest,
    host: HostInfo,
    session_id: String,
    lease_token: String,
    media_udp_port: u16,
) -> Result<HandshakeResponse, ProtocolError> {
    if req.protocol_version != PROTOCOL_VERSION {
        return Err(ProtocolError::UnsupportedVersion {
            expected: PROTOCOL_VERSION,
            got: req.protocol_version.clone(),
        });
    }
    if req.client.app_version.trim().is_empty() {
        return Err(ProtocolError::InvalidAppVersion);
    }
    if req.capabilities.video_codecs.is_empty() {
        return Err(ProtocolError::EmptyVideoCodecs);
    }

    let mut codecs = Vec::new();
    for codec in &req.capabilities.video_codecs {
        if !codecs.contains(codec) {
            codecs.push(*codec);
        }
    }

    let mut tracks = Vec::new();
    for track in &req.capabilities.audio_tracks {
        if !tracks.contains(track) {
            tracks.push(*track);
        }
    }

    let (negotiated_mode, can_control, supports_keymap, show_anticheat_warning) =
        match (req.client.os, host.os) {
            (ClientOs::Android, HostOs::Windows | HostOs::Macos | HostOs::Linux) => {
                let control = req.capabilities.control;
                let keymap = control && req.capabilities.keymap;
                let mode = if control {
                    SessionMode::CastPlusControl
                } else {
                    SessionMode::CastOnly
                };
                (mode, control, keymap, control)
            }
            // iOS -> Windows/Linux is strictly a cast-only LAN sink; iOS -> macOS defaults safe cast-only.
            (ClientOs::Ios, HostOs::Windows | HostOs::Macos | HostOs::Linux) => {
                (SessionMode::CastOnly, false, false, false)
            }
        };

    let max_fps = req.capabilities.max_fps.clamp(30, 120);
    let persistence = PersistenceConfig {
        heartbeat_ms: req.persistence.heartbeat_ms.clamp(1_000, 10_000),
        lease_ttl_ms: req.persistence.lease_ttl_ms.clamp(10_000, 600_000),
        auto_reconnect: true,
    };

    Ok(HandshakeResponse {
        protocol_version: PROTOCOL_VERSION.to_string(),
        session_id,
        lease_token,
        negotiated_mode,
        show_anticheat_warning,
        client: req.client.clone(),
        host,
        capabilities: SessionCapabilities {
            video_codecs: codecs,
            audio_tracks: tracks,
            control: can_control,
            keymap: supports_keymap,
            max_fps,
        },
        persistence,
        media_udp_port,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_request(os: ClientOs, control: bool, keymap: bool) -> HandshakeRequest {
        HandshakeRequest {
            protocol_version: PROTOCOL_VERSION.to_string(),
            client: ClientInfo {
                os,
                app_version: "0.1.0".to_string(),
                device_name: Some("TestPhone".to_string()),
            },
            capabilities: SessionCapabilities {
                video_codecs: vec![VideoCodec::H264, VideoCodec::Hevc],
                audio_tracks: vec![AudioTrackKind::Game, AudioTrackKind::Mic],
                control,
                keymap,
                max_fps: 60,
            },
            persistence: PersistenceConfig::default(),
        }
    }

    fn sample_host(os: HostOs) -> HostInfo {
        HostInfo {
            os,
            receiver_version: "0.1.0".to_string(),
            device_name: Some("TestPC".to_string()),
        }
    }

    #[test]
    fn android_supports_cast_plus_control_across_all_desktop_oses() {
        for host_os in [HostOs::Windows, HostOs::Macos, HostOs::Linux] {
            let req = sample_request(ClientOs::Android, true, true);
            let resp = negotiate_capabilities(
                &req,
                sample_host(host_os),
                "sess-1".to_string(),
                "lease-1234567890abcdef".to_string(),
                55_100,
            )
            .expect("android negotiation must succeed");

            assert_eq!(resp.negotiated_mode, SessionMode::CastPlusControl);
            assert!(resp.capabilities.control);
            assert!(resp.capabilities.keymap);
            assert!(resp.show_anticheat_warning);
        }
    }

    #[test]
    fn ios_force_clamps_to_cast_only_even_if_control_requested() {
        for host_os in [HostOs::Windows, HostOs::Macos, HostOs::Linux] {
            let req = sample_request(ClientOs::Ios, true, true);
            let resp = negotiate_capabilities(
                &req,
                sample_host(host_os),
                "sess-2".to_string(),
                "lease-1234567890abcdef".to_string(),
                55_100,
            )
            .expect("ios negotiation must succeed as cast-only");

            assert_eq!(resp.negotiated_mode, SessionMode::CastOnly);
            assert!(!resp.capabilities.control);
            assert!(!resp.capabilities.keymap);
            assert!(!resp.show_anticheat_warning);
        }
    }

    #[test]
    fn rejects_unsupported_protocol_version_and_empty_codecs() {
        let mut bad_ver = sample_request(ClientOs::Android, true, true);
        bad_ver.protocol_version = "9.9".to_string();
        assert_eq!(
            negotiate_capabilities(
                &bad_ver,
                sample_host(HostOs::Windows),
                "s".to_string(),
                "lease-1234567890abcdef".to_string(),
                55_100
            ),
            Err(ProtocolError::UnsupportedVersion {
                expected: PROTOCOL_VERSION,
                got: "9.9".to_string(),
            })
        );

        let mut no_codecs = sample_request(ClientOs::Android, true, true);
        no_codecs.capabilities.video_codecs.clear();
        assert_eq!(
            negotiate_capabilities(
                &no_codecs,
                sample_host(HostOs::Linux),
                "s".to_string(),
                "lease-1234567890abcdef".to_string(),
                55_100
            ),
            Err(ProtocolError::EmptyVideoCodecs)
        );
    }

    #[test]
    fn rejects_forbidden_live_stream_fields_via_deny_unknown_fields() {
        let tampered_json = r#"{
            "protocol_version": "1.0",
            "client": { "os": "android", "app_version": "0.1.0" },
            "capabilities": {
                "video_codecs": ["h264"],
                "audio_tracks": ["game"],
                "control": true,
                "keymap": true,
                "rtmp_url": "rtmp://example.com/live"
            }
        }"#;
        let parsed: Result<HandshakeRequest, _> = serde_json::from_str(tampered_json);
        assert!(parsed.is_err());
    }

    #[test]
    fn signaling_message_roundtrip() {
        let msg = SignalingMessage::ReconnectRequest {
            session_id: "sess-42".to_string(),
            lease_token: "lease-1234567890abcdef".to_string(),
            seq: 7,
            last_acked_media_seq: 991,
            timestamp_ms: 123_456,
        };
        let wire = serde_json::to_string(&msg).expect("serialize");
        let decoded: SignalingMessage = serde_json::from_str(&wire).expect("deserialize");
        assert_eq!(decoded, msg);
    }

    #[test]
    fn control_event_sanitizes_coordinates_and_roundtrips() {
        let raw = ControlEventKind::Touch {
            pointer_id: 25,
            x_norm: 1.4,
            y_norm: -0.2,
            action: TouchAction::Move,
        }
        .sanitized();
        assert_eq!(
            raw,
            ControlEventKind::Touch {
                pointer_id: 9,
                x_norm: 1.0,
                y_norm: 0.0,
                action: TouchAction::Move,
            }
        );

        let msg = SignalingMessage::Control {
            session_id: "sess-42".to_string(),
            seq: 12,
            timestamp_us: 99_000,
            event: raw,
        };
        let wire = serde_json::to_string(&msg).expect("serialize control");
        let decoded: SignalingMessage = serde_json::from_str(&wire).expect("deserialize control");
        assert_eq!(decoded, msg);
    }
}
