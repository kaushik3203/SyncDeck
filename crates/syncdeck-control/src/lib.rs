//! Control command router, keymap engine, ADB TCP/IP helper, and iOS cast-only guard.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::process::Command;
use syncdeck_protocol::{ControlEventKind, HandshakeResponse, SessionMode, TouchAction};

const DPAD_POINTER_ID: u8 = 0;
const AIM_POINTER_ID: u8 = 1;
const MIN_TAP_POINTER_ID: u8 = 2;
const MAX_POINTER_ID: u8 = 9;

/// Errors raised by control routing or keymap profile application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    UnsupportedForCastOnly,
    AntiCheatAckRequired,
    InvalidProfile(String),
    AdbUnavailable(String),
}

impl fmt::Display for ControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedForCastOnly => {
                write!(
                    f,
                    "control injection is disabled for iOS Cast-Only sessions"
                )
            }
            Self::AntiCheatAckRequired => {
                write!(
                    f,
                    "anti-cheat risk warning must be acknowledged before sending control input"
                )
            }
            Self::InvalidProfile(msg) => write!(f, "invalid keymap profile: {msg}"),
            Self::AdbUnavailable(msg) => write!(f, "ADB TCP/IP helper failed: {msg}"),
        }
    }
}

impl std::error::Error for ControlError {}

/// Single key/mouse-to-touch binding inside a `KeymapProfile`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum KeymapBinding {
    Tap {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        key: String,
        x_norm: f32,
        y_norm: f32,
    },
    Dpad {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        up: String,
        down: String,
        left: String,
        right: String,
        center_x: f32,
        center_y: f32,
        radius_norm: f32,
    },
    AimPan {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        toggle_key: Option<String>,
        center_x: f32,
        center_y: f32,
        sensitivity: f32,
    },
}

/// Per-game 1-to-1 keymap profile matching `schemas/keymap-profile.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeymapProfile {
    pub schema_version: String,
    pub profile_id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub android_package: Option<String>,
    pub reference_width: u32,
    pub reference_height: u32,
    pub bindings: Vec<KeymapBinding>,
}

impl KeymapProfile {
    /// Built-in default preset for standard mobile shooter/action HUDs.
    pub fn default_mobile_preset() -> Self {
        Self {
            schema_version: "1.0".to_string(),
            profile_id: "default-mobile-fps".to_string(),
            name: "Standard Mobile FPS (WASD + Aim)".to_string(),
            android_package: None,
            reference_width: 1920,
            reference_height: 1080,
            bindings: vec![
                KeymapBinding::Dpad {
                    label: Some("Move".to_string()),
                    up: "KeyW".to_string(),
                    down: "KeyS".to_string(),
                    left: "KeyA".to_string(),
                    right: "KeyD".to_string(),
                    center_x: 0.18,
                    center_y: 0.72,
                    radius_norm: 0.10,
                },
                KeymapBinding::AimPan {
                    label: Some("Camera Aim".to_string()),
                    toggle_key: Some("AltLeft".to_string()),
                    center_x: 0.68,
                    center_y: 0.50,
                    sensitivity: 0.0015,
                },
                KeymapBinding::Tap {
                    label: Some("Fire".to_string()),
                    key: "MouseLeft".to_string(),
                    x_norm: 0.86,
                    y_norm: 0.74,
                },
                KeymapBinding::Tap {
                    label: Some("Jump".to_string()),
                    key: "Space".to_string(),
                    x_norm: 0.90,
                    y_norm: 0.58,
                },
                KeymapBinding::Tap {
                    label: Some("Reload".to_string()),
                    key: "KeyR".to_string(),
                    x_norm: 0.78,
                    y_norm: 0.82,
                },
            ],
        }
    }

    /// Validates normalized coordinates and schema version.
    pub fn validate(&self) -> Result<(), ControlError> {
        if self.schema_version != "1.0" || self.profile_id.trim().is_empty() {
            return Err(ControlError::InvalidProfile(
                "schema_version must be 1.0 and profile_id non-empty".to_string(),
            ));
        }
        if self.reference_width < 320 || self.reference_height < 320 {
            return Err(ControlError::InvalidProfile(
                "reference dimensions must be >= 320".to_string(),
            ));
        }
        for b in &self.bindings {
            match b {
                KeymapBinding::Tap { x_norm, y_norm, .. } => {
                    if !(0.0..=1.0).contains(x_norm) || !(0.0..=1.0).contains(y_norm) {
                        return Err(ControlError::InvalidProfile(
                            "tap coordinates must be within [0.0, 1.0]".to_string(),
                        ));
                    }
                }
                KeymapBinding::Dpad {
                    center_x,
                    center_y,
                    radius_norm,
                    ..
                } => {
                    if !(0.0..=1.0).contains(center_x)
                        || !(0.0..=1.0).contains(center_y)
                        || *radius_norm <= 0.0
                        || *radius_norm > 0.5
                    {
                        return Err(ControlError::InvalidProfile(
                            "dpad center/radius out of bounds".to_string(),
                        ));
                    }
                }
                KeymapBinding::AimPan {
                    center_x,
                    center_y,
                    sensitivity,
                    ..
                } => {
                    if !(0.0..=1.0).contains(center_x)
                        || !(0.0..=1.0).contains(center_y)
                        || *sensitivity <= 0.0
                    {
                        return Err(ControlError::InvalidProfile(
                            "aim_pan center/sensitivity out of bounds".to_string(),
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Translates desktop keyboard/mouse events into normalized multi-touch gestures without pointer collisions.
#[derive(Debug)]
pub struct KeymapEngine {
    profile: KeymapProfile,
    pressed_keys: HashSet<String>,
    dpad_active: bool,
    aim_enabled: bool,
    aim_active: bool,
    aim_pos: (f32, f32),
    active_taps: HashMap<String, (u8, f32, f32)>,
}

impl KeymapEngine {
    /// Creates a keymap engine initialized with a validated `KeymapProfile`.
    pub fn new(profile: KeymapProfile) -> Result<Self, ControlError> {
        profile.validate()?;
        Ok(Self {
            profile,
            pressed_keys: HashSet::new(),
            dpad_active: false,
            aim_enabled: true,
            aim_active: false,
            aim_pos: (0.68, 0.50),
            active_taps: HashMap::new(),
        })
    }

    /// Returns the active profile metadata.
    pub fn profile(&self) -> &KeymapProfile {
        &self.profile
    }

    /// Replaces the active profile after safely releasing any held touches.
    pub fn set_profile(
        &mut self,
        profile: KeymapProfile,
    ) -> Result<Vec<ControlEventKind>, ControlError> {
        profile.validate()?;
        let released = self.release_all();
        self.profile = profile;
        Ok(released)
    }

    /// Handles a key/mouse-button press or release and returns normalized touch events.
    pub fn on_key(&mut self, key: &str, pressed: bool) -> Vec<ControlEventKind> {
        if pressed {
            if !self.pressed_keys.insert(key.to_string()) {
                return Vec::new();
            }
        } else if !self.pressed_keys.remove(key) {
            return Vec::new();
        }

        let mut events = Vec::new();

        // Check AimPan toggle key
        for binding in &self.profile.bindings {
            if let KeymapBinding::AimPan {
                toggle_key: Some(tk),
                ..
            } = binding
            {
                if pressed && tk == key {
                    self.aim_enabled = !self.aim_enabled;
                    if !self.aim_enabled && self.aim_active {
                        self.aim_active = false;
                        events.push(ControlEventKind::Touch {
                            pointer_id: AIM_POINTER_ID,
                            x_norm: self.aim_pos.0,
                            y_norm: self.aim_pos.1,
                            action: TouchAction::Up,
                        });
                    }
                }
            }
        }

        // Update D-Pad vector if key belongs to a D-pad binding
        if let Some(dpad_evt) = self.recompute_dpad(key) {
            events.push(dpad_evt);
        }

        // Handle 1-to-1 Tap bindings
        for binding in &self.profile.bindings {
            if let KeymapBinding::Tap {
                key: b_key,
                x_norm,
                y_norm,
                ..
            } = binding
            {
                if b_key == key {
                    if pressed {
                        if let Some(pid) = self.allocate_tap_pointer() {
                            self.active_taps
                                .insert(key.to_string(), (pid, *x_norm, *y_norm));
                            events.push(ControlEventKind::Touch {
                                pointer_id: pid,
                                x_norm: *x_norm,
                                y_norm: *y_norm,
                                action: TouchAction::Down,
                            });
                        }
                    } else if let Some((pid, x, y)) = self.active_taps.remove(key) {
                        events.push(ControlEventKind::Touch {
                            pointer_id: pid,
                            x_norm: x,
                            y_norm: y,
                            action: TouchAction::Up,
                        });
                    }
                }
            }
        }

        events
    }

    /// Translates mouse delta into normalized camera-aim touch pan events.
    pub fn on_mouse_delta(&mut self, dx: f32, dy: f32) -> Vec<ControlEventKind> {
        if !self.aim_enabled || (dx.abs() < f32::EPSILON && dy.abs() < f32::EPSILON) {
            return Vec::new();
        }
        let Some((center_x, center_y, sensitivity)) = self.profile.bindings.iter().find_map(|b| {
            if let KeymapBinding::AimPan {
                center_x,
                center_y,
                sensitivity,
                ..
            } = b
            {
                Some((*center_x, *center_y, *sensitivity))
            } else {
                None
            }
        }) else {
            return Vec::new();
        };

        let mut events = Vec::new();
        if !self.aim_active {
            self.aim_active = true;
            self.aim_pos = (center_x, center_y);
            events.push(ControlEventKind::Touch {
                pointer_id: AIM_POINTER_ID,
                x_norm: center_x,
                y_norm: center_y,
                action: TouchAction::Down,
            });
        }

        let mut next_x = self.aim_pos.0 + dx * sensitivity;
        let mut next_y = self.aim_pos.1 + dy * sensitivity;

        // Auto-recenter aim finger if reaching screen edges so continuous 360-degree turn never stalls.
        if !(0.10..=0.95).contains(&next_x) || !(0.10..=0.90).contains(&next_y) {
            events.push(ControlEventKind::Touch {
                pointer_id: AIM_POINTER_ID,
                x_norm: self.aim_pos.0.clamp(0.0, 1.0),
                y_norm: self.aim_pos.1.clamp(0.0, 1.0),
                action: TouchAction::Up,
            });
            events.push(ControlEventKind::Touch {
                pointer_id: AIM_POINTER_ID,
                x_norm: center_x,
                y_norm: center_y,
                action: TouchAction::Down,
            });
            next_x = (center_x + dx * sensitivity).clamp(0.0, 1.0);
            next_y = (center_y + dy * sensitivity).clamp(0.0, 1.0);
        }

        self.aim_pos = (next_x, next_y);
        events.push(ControlEventKind::Touch {
            pointer_id: AIM_POINTER_ID,
            x_norm: next_x,
            y_norm: next_y,
            action: TouchAction::Move,
        });
        events
    }

    /// Releases every active pointer cleanly (used on window blur, reconnect, or disconnect).
    pub fn release_all(&mut self) -> Vec<ControlEventKind> {
        let mut events = Vec::new();
        self.pressed_keys.clear();

        if self.dpad_active {
            self.dpad_active = false;
            if let Some((cx, cy)) = self.profile.bindings.iter().find_map(|b| {
                if let KeymapBinding::Dpad {
                    center_x, center_y, ..
                } = b
                {
                    Some((*center_x, *center_y))
                } else {
                    None
                }
            }) {
                events.push(ControlEventKind::Touch {
                    pointer_id: DPAD_POINTER_ID,
                    x_norm: cx,
                    y_norm: cy,
                    action: TouchAction::Up,
                });
            }
        }

        if self.aim_active {
            self.aim_active = false;
            events.push(ControlEventKind::Touch {
                pointer_id: AIM_POINTER_ID,
                x_norm: self.aim_pos.0,
                y_norm: self.aim_pos.1,
                action: TouchAction::Up,
            });
        }

        for (_, (pid, x, y)) in self.active_taps.drain() {
            events.push(ControlEventKind::Touch {
                pointer_id: pid,
                x_norm: x,
                y_norm: y,
                action: TouchAction::Up,
            });
        }
        events
    }

    fn recompute_dpad(&mut self, changed_key: &str) -> Option<ControlEventKind> {
        let dpad = self.profile.bindings.iter().find_map(|b| {
            if let KeymapBinding::Dpad {
                up,
                down,
                left,
                right,
                center_x,
                center_y,
                radius_norm,
                ..
            } = b
            {
                Some((up, down, left, right, *center_x, *center_y, *radius_norm))
            } else {
                None
            }
        })?;

        let (up, down, left, right, cx, cy, radius) = dpad;
        if changed_key != up && changed_key != down && changed_key != left && changed_key != right {
            return None;
        }

        let mut vx = 0.0f32;
        let mut vy = 0.0f32;
        if self.pressed_keys.contains(left) {
            vx -= 1.0;
        }
        if self.pressed_keys.contains(right) {
            vx += 1.0;
        }
        if self.pressed_keys.contains(up) {
            vy -= 1.0;
        }
        if self.pressed_keys.contains(down) {
            vy += 1.0;
        }

        let mag = (vx * vx + vy * vy).sqrt();
        if mag < f32::EPSILON {
            if self.dpad_active {
                self.dpad_active = false;
                return Some(ControlEventKind::Touch {
                    pointer_id: DPAD_POINTER_ID,
                    x_norm: cx,
                    y_norm: cy,
                    action: TouchAction::Up,
                });
            }
            return None;
        }

        let nx = (cx + (vx / mag) * radius).clamp(0.0, 1.0);
        let ny = (cy + (vy / mag) * radius).clamp(0.0, 1.0);
        let action = if self.dpad_active {
            TouchAction::Move
        } else {
            self.dpad_active = true;
            TouchAction::Down
        };
        Some(ControlEventKind::Touch {
            pointer_id: DPAD_POINTER_ID,
            x_norm: nx,
            y_norm: ny,
            action,
        })
    }

    fn allocate_tap_pointer(&self) -> Option<u8> {
        (MIN_TAP_POINTER_ID..=MAX_POINTER_ID)
            .find(|pid| !self.active_taps.values().any(|(used, _, _)| *used == *pid))
    }
}

/// Control transport abstraction implemented separately for Android vs iOS Cast-Only sessions.
pub trait ControlBridge: Send {
    fn is_supported(&self) -> bool;
    fn is_anticheat_acknowledged(&self) -> bool;
    fn acknowledge_anticheat(&mut self);
    fn send_command(&mut self, event: ControlEventKind) -> Result<ControlEventKind, ControlError>;
    fn apply_keymap_profile(&mut self, profile: KeymapProfile) -> Result<(), ControlError>;
    fn queued_count(&self) -> usize;
}

/// Null control bridge injected for iOS Cast-Only sessions (rejects all input injection).
#[derive(Debug, Default)]
pub struct CastOnlyNullBridge;

impl ControlBridge for CastOnlyNullBridge {
    fn is_supported(&self) -> bool {
        false
    }

    fn is_anticheat_acknowledged(&self) -> bool {
        false
    }

    fn acknowledge_anticheat(&mut self) {}

    fn send_command(&mut self, _event: ControlEventKind) -> Result<ControlEventKind, ControlError> {
        Err(ControlError::UnsupportedForCastOnly)
    }

    fn apply_keymap_profile(&mut self, _profile: KeymapProfile) -> Result<(), ControlError> {
        Err(ControlError::UnsupportedForCastOnly)
    }

    fn queued_count(&self) -> usize {
        0
    }
}

/// Android control bridge combining fast LAN signaling dispatch with optional ADB TCP/IP helper.
#[derive(Debug)]
pub struct AndroidAdbControlBridge {
    anticheat_acknowledged: bool,
    pub keymap: KeymapEngine,
    pub adb_target: Option<String>,
    pub dispatched_count: usize,
}

impl AndroidAdbControlBridge {
    /// Initializes an Android control bridge with the default mobile FPS keymap preset.
    pub fn new() -> Result<Self, ControlError> {
        Ok(Self {
            anticheat_acknowledged: false,
            keymap: KeymapEngine::new(KeymapProfile::default_mobile_preset())?,
            adb_target: None,
            dispatched_count: 0,
        })
    }

    /// Invokes `adb connect <phone_ip>:<port>` for wireless ADB TCP/IP fallback.
    pub fn connect_adb_tcpip(&mut self, phone_ip: &str, port: u16) -> Result<String, ControlError> {
        let endpoint = format!("{phone_ip}:{port}");
        let output = Command::new("adb")
            .args(["connect", &endpoint])
            .output()
            .map_err(|e| ControlError::AdbUnavailable(e.to_string()))?;

        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            return Err(ControlError::AdbUnavailable(format!("{stdout} {stderr}")));
        }
        self.adb_target = Some(endpoint);
        Ok(stdout)
    }
}

impl ControlBridge for AndroidAdbControlBridge {
    fn is_supported(&self) -> bool {
        true
    }

    fn is_anticheat_acknowledged(&self) -> bool {
        self.anticheat_acknowledged
    }

    fn acknowledge_anticheat(&mut self) {
        self.anticheat_acknowledged = true;
    }

    fn send_command(&mut self, event: ControlEventKind) -> Result<ControlEventKind, ControlError> {
        if !self.anticheat_acknowledged {
            return Err(ControlError::AntiCheatAckRequired);
        }
        self.dispatched_count += 1;
        Ok(event.sanitized())
    }

    fn apply_keymap_profile(&mut self, profile: KeymapProfile) -> Result<(), ControlError> {
        let _ = self.keymap.set_profile(profile)?;
        Ok(())
    }

    fn queued_count(&self) -> usize {
        self.dispatched_count
    }
}

/// Instantiates the matching `ControlBridge` from the negotiated session handshake.
pub fn create_control_bridge(
    session: &HandshakeResponse,
) -> Result<Box<dyn ControlBridge>, ControlError> {
    match session.negotiated_mode {
        SessionMode::CastPlusControl if session.capabilities.control => {
            Ok(Box::new(AndroidAdbControlBridge::new()?))
        }
        _ => Ok(Box::new(CastOnlyNullBridge)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use syncdeck_protocol::{
        AudioTrackKind, ClientInfo, ClientOs, HostInfo, HostOs, PersistenceConfig,
        SessionCapabilities, VideoCodec, PROTOCOL_VERSION,
    };

    fn handshake(mode: SessionMode) -> HandshakeResponse {
        let ctrl = mode == SessionMode::CastPlusControl;
        HandshakeResponse {
            protocol_version: PROTOCOL_VERSION.to_string(),
            session_id: "sess-1".to_string(),
            lease_token: "lease-1234567890abcdef".to_string(),
            negotiated_mode: mode,
            show_anticheat_warning: ctrl,
            client: ClientInfo {
                os: if ctrl {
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
                control: ctrl,
                keymap: ctrl,
                max_fps: 60,
            },
            persistence: PersistenceConfig::default(),
            media_udp_port: 55_101,
        }
    }

    #[test]
    fn ios_session_injects_cast_only_null_bridge() {
        let mut bridge = create_control_bridge(&handshake(SessionMode::CastOnly)).unwrap();
        assert!(!bridge.is_supported());
        assert_eq!(
            bridge.send_command(ControlEventKind::Key {
                keycode: 65,
                pressed: true
            }),
            Err(ControlError::UnsupportedForCastOnly)
        );
        assert_eq!(
            bridge.apply_keymap_profile(KeymapProfile::default_mobile_preset()),
            Err(ControlError::UnsupportedForCastOnly)
        );
    }

    #[test]
    fn android_bridge_requires_anticheat_acknowledgment() {
        let mut bridge = create_control_bridge(&handshake(SessionMode::CastPlusControl)).unwrap();
        assert!(bridge.is_supported());
        assert!(!bridge.is_anticheat_acknowledged());

        let cmd = ControlEventKind::Touch {
            pointer_id: 0,
            x_norm: 0.5,
            y_norm: 0.5,
            action: TouchAction::Down,
        };
        assert_eq!(
            bridge.send_command(cmd.clone()),
            Err(ControlError::AntiCheatAckRequired)
        );

        bridge.acknowledge_anticheat();
        assert!(bridge.send_command(cmd).is_ok());
        assert_eq!(bridge.queued_count(), 1);
    }

    #[test]
    fn keymap_engine_normalizes_wasd_diagonals_and_isolates_multitouch_pointers() {
        let mut engine = KeymapEngine::new(KeymapProfile::default_mobile_preset()).unwrap();

        let w = engine.on_key("KeyW", true);
        assert!(matches!(
            w.as_slice(),
            [ControlEventKind::Touch {
                pointer_id: 0,
                action: TouchAction::Down,
                ..
            }]
        ));

        let wd = engine.on_key("KeyD", true);
        if let [ControlEventKind::Touch {
            pointer_id: 0,
            x_norm,
            y_norm,
            action: TouchAction::Move,
        }] = wd.as_slice()
        {
            let dx = *x_norm - 0.18;
            let dy = *y_norm - 0.72;
            let dist = (dx * dx + dy * dy).sqrt();
            assert!((dist - 0.10).abs() < 1e-4);
        } else {
            panic!("expected diagonal Move on pointer_id=0");
        }

        let aim = engine.on_mouse_delta(10.0, -5.0);
        assert!(aim.iter().any(|e| matches!(
            e,
            ControlEventKind::Touch {
                pointer_id: 1,
                action: TouchAction::Move,
                ..
            }
        )));

        let fire = engine.on_key("MouseLeft", true);
        assert!(matches!(
            fire.as_slice(),
            [ControlEventKind::Touch {
                pointer_id: 2,
                action: TouchAction::Down,
                ..
            }]
        ));

        let released = engine.release_all();
        assert_eq!(released.len(), 3);
        assert!(released.iter().all(|e| matches!(
            e,
            ControlEventKind::Touch {
                action: TouchAction::Up,
                ..
            }
        )));
    }

    #[test]
    fn keymap_profile_json_roundtrip_and_validation() {
        let preset = KeymapProfile::default_mobile_preset();
        let json = serde_json::to_string(&preset).expect("serialize preset");
        let decoded: KeymapProfile = serde_json::from_str(&json).expect("deserialize preset");
        assert!(decoded.validate().is_ok());
        assert_eq!(decoded, preset);
    }
}
