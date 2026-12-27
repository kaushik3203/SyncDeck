# SyncDeck — LAN Gaming Cast & Control Bridge Architecture

## 1. Objective & Scope Clarification (Cast Source Only)
SyncDeck ek zero-internet, local-network (LAN / Wi-Fi Hotspot) mobile-to-PC screen-cast & control bridge hai jo **Android aur iOS** clients ko **Windows, macOS, aur Linux** desktop receivers ke saath connect karta hai (cross-OS pairings jaise `Android -> macOS` aur `iOS -> Windows/Linux` included).

### Scope Boundaries (Strict Cast Source Only)
- **Not a Live-Streaming or Recording App:** Yeh sirf zero-internet LAN screen-cast & control bridge hai.
- **Explicitly Out of Scope:** RTMP / SRT / HLS broadcasting, stream-key management, aur local video file recording ya file muxing implement **nahi** ki jayegi.
- **OBS / External Tool Handoff:** Receiver sirf low-latency, borderless PC cast window (aur optional virtual camera/source) aur separated audio routing (`game`, `mic`, `alerts`) deliver karega—recording aur live streaming jaise kaam external tools (e.g., OBS Studio) khud handle karenge.

System ki core priorities:
- **Zero External Internet Dependency:** Local subnet ya PC Wi-Fi Hotspot par mDNS discovery (`_lanbridge._tcp.local`), bina kisi external DNS, STUN, TURN, ya cloud server ke.
- **High-Resolution, Low-Latency, Frame-Paced Video:** Target `1080p60` constant FPS pacing (bursty high-resolution spikes ke bajaye smooth frame cadence).
- **Persistent Sessions:** Screen lock, Wi-Fi roam, ya transient packet loss par session terminate nahi hoga; `session_id` + reconnect lease token + heartbeat + silent ring-buffer reattach sirf explicit user disconnect par hi release hoga.
- **Clean Capture Source Output:** Borderless cast window (optional virtual source) aur separated audio routing (`game`, `mic`, `alerts`) taaki external capture tools bina friction ke consume kar sakein.

---

## 2. Platform Capability Matrix & Hard Constraints
Capabilities ko har session me runtime negotiated flags ki tarah treat kiya jaata hai, uniform OS support assume nahi kiya jaata:

| Mobile OS | Desktop OS | Wireless Cast (No Internet) | Keyboard/Mouse Control | Notes & Constraints |
| :--- | :--- | :--- | :--- | :--- |
| Android | Windows / macOS / Linux | Supported | Supported (ADB TCP/IP / control bridge) | Full gaming package; keymap profiles supported |
| iOS | macOS | Supported | Limited / Not guaranteed | OS sandboxing arbitrary remote touch/HID injection ko restrict karta hai |
| iOS | Windows / Linux | Supported (cast-only LAN sink) | Not supported | OBS ke liye cast-only sink; input phone par hi handle hota hai |

- **Anti-Cheat / Competitive Games Warning:** Jab `can_control == true` ho, UI par explicit warning dikhana zaroori hai ki competitive/anti-cheat games me remote input injection block ho sakta hai ya account/ban risk ho sakta hai.
- **Honest Onboarding:** Session start karne se pehle clear `Cast + Control` vs `Cast Only` badges user ko dikhaye jayenge.

---

## 3. Target 3-Layer Modular Architecture
Single cross-platform Desktop Receiver core (**Rust Core + Tauri v2**) ke saath native mobile clients (**Kotlin Android**, **Swift iOS**):

1. **Transport & Discovery Layer (Zero Internet)**
   - Local PC Hotspot ya same LAN subnet (AP isolation disabled check ke saath).
   - mDNS service advertisement (`_lanbridge._tcp.local`) bina manual IP enter kiye auto-pairing ke liye.
   - Low-latency media transport (RTP/UDP H.264/HEVC) + reliable signaling/control channel (TCP/QUIC).
2. **Desktop Receiver (Windows, macOS, Linux)**
   - Single core binary/app (`Rust` + `Tauri v2` + OS-isolated hardware decode & audio backends).
   - **Dual-Ingest Pipeline:**
     - **Android Ingest:** Video + separated audio + bidirectional control/keymap channel.
     - **iOS Ingest:** Cast-only video/audio sink (control channel disabled/rejected).
   - **Capability Negotiation Handshake:** `can_control`, `can_audio`, `supports_keymap`, `max_fps`.
   - **Cast-Ready Output:** Clean borderless PC cast window (plus optional virtual source), frame-paced jitter buffer, aur audio track separation (`game`, `mic`, `alerts`) — bina kisi RTMP/SRT/HLS broadcast ya local recording/muxing ke.
3. **Mobile Clients**
   - **Android:** Foreground Service + `PARTIAL_WAKE_LOCK` + `MediaProjection` + hardware `MediaCodec` + wireless ADB/control client + keymap profile manager.
   - **iOS:** ReplayKit Broadcast Upload Extension (`RPBroadcastSampleHandler`) jo raw/encoded cast frames LAN par receiver ko bhejta hai (strictly cast-only).

---

## 4. Monorepo Folder Structure (`SyncDeck/`)

OS-specific code ko strictly isolate rakhne ke liye platform-agnostic core crates alag rakhe gaye hain aur OS backends `platform/` subdirectories aur native mobile apps me isolated hain:

```text
SyncDeck/
├── Cargo.toml                         # Rust workspace root (desktop core + shared crates)
├── package.json                       # Desktop UI (Tauri frontend) scripts
├── doc/
│   └── architecture.md                # Yeh architecture & MVP specification doc
├── schemas/                           # Language-agnostic wire contracts (JSON Schema)
│   ├── handshake.schema.json          # Capability handshake & lease token contract
│   ├── heartbeat.schema.json          # Ping/Pong & ring-buffer reattach contract
│   ├── control-event.schema.json      # Touch/Key/Mouse events
│   └── keymap-profile.schema.json     # Per-game touch-mapping profile schema
│
├── crates/                            # Platform-agnostic Rust Core (3-Layer Architecture)
│   ├── syncdeck-protocol/             # Shared types, serde codecs, version check, capability matrix
│   ├── syncdeck-discovery/            # Layer 1: mDNS (_lanbridge._tcp.local) + subnet/hotspot helper
│   ├── syncdeck-session/              # Persistent session_id, lease token, heartbeat & reconnect FSM
│   ├── syncdeck-ingest/               # Layer 2: Dual-ingest (Android full vs iOS cast-only sink) + jitter buffer
│   ├── syncdeck-control/              # Control router, keymap engine, iOS hard-block guard
│   ├── syncdeck-decode/               # Hardware video decode trait + OS-isolated backends
│   │   └── src/platform/
│   │       ├── windows.rs             # D3D11VA / MediaFoundation
│   │       ├── macos.rs               # VideoToolbox
│   │       └── linux.rs               # VA-API / NVDEC / V4L2
│   ├── syncdeck-audio/                # Separated audio tracks (game, mic, alerts) + OS routing
│   │   └── src/platform/
│   │       ├── windows.rs             # WASAPI loopback / virtual sink
│   │       ├── macos.rs               # CoreAudio / virtual driver hook
│   │       └── linux.rs               # PipeWire / PulseAudio virtual nodes
│   └── syncdeck-obs-output/           # Borderless cast window (wgpu) + optional virtual source (no recording/muxing)
│
├── apps/
│   ├── desktop/                       # Desktop Receiver App (Tauri v2 + Rust backend)
│   │   ├── src-tauri/                 # Receiver daemon, tray, OS firewall/permissions helpers
│   │   │   └── src/platform/          # OS-specific wake/sleep prevention & firewall rules
│   │   │       ├── windows.rs
│   │   │       ├── macos.rs
│   │   │       └── linux.rs
│   │   └── ui/                        # Onboarding UI: Cast+Control vs Cast-Only badges, Anti-Cheat warnings
│   │
│   ├── android/                       # Native Android Client (Kotlin + Jetpack Compose)
│   │   └── app/src/main/java/com/syncdeck/
│   │       ├── discovery/             # NsdManager (_lanbridge._tcp.local)
│   │       ├── session/               # ForegroundService + PARTIAL_WAKE_LOCK + reconnect client
│   │       ├── capture/               # MediaProjection + MediaCodec (H.264/HEVC) + AudioPlaybackCapture
│   │       ├── control/               # Wireless ADB TCP/IP / local input bridge + Keymap overlay
│   │       └── ui/                    # Pairing screen, badges, anti-cheat warning modal
│   │
│   └── ios/                           # Native iOS Client (Swift - Strictly Cast-Only)
│       ├── SyncDeckApp/               # Host app: mDNS (NWBrowser), onboarding UI, session status
│       └── BroadcastExtension/        # ReplayKit RPBroadcastSampleHandler -> LAN UDP/RTP sink
│
└── tools/
    └── mock-client/                   # CLI test client (Android/iOS simulation for CI & handshake tests)
```

---

## 5. Core Interfaces & Contracts

### 5.1 Discovery Interface (`syncdeck-discovery`)
Local subnet aur PC Hotspot par zero-internet discovery ke liye:

```rust
pub struct ServiceAdvertisement {
    pub instance_name: String,         // e.g. "SyncDeck-Desktop-Win"
    pub service_type: &'static str,    // "_lanbridge._tcp.local."
    pub port: u16,                     // Signaling TCP/QUIC port
    pub host_os: HostOs,               // Windows | MacOS | Linux
    pub receiver_version: String,
    pub bind_ips: Vec<IpAddr>,         // Local LAN / Hotspot interface IPs only
}

pub trait DiscoveryProvider: Send + Sync {
    async fn start_advertising(&self, ad: ServiceAdvertisement) -> Result<(), DiscoveryError>;
    async fn stop_advertising(&self) -> Result<(), DiscoveryError>;
    async fn detect_ap_isolation_risk(&self) -> Option<String>;
}
```
- Mobile side par Android `NsdManager` aur iOS `Network.framework` (`NWBrowser`) same `_lanbridge._tcp` service browse karenge.

### 5.2 Capability Negotiation & Handshake (`syncdeck-protocol`)
Receiver server-side **Capability Matrix** enforce karega taaki iOS cast-only constraint kabhi bypass na ho:

```rust
pub enum SessionMode {
    CastPlusControl, // Android -> Windows / macOS / Linux
    CastOnly,        // iOS -> Windows / Linux (hard-enforced), iOS -> macOS default safe mode
}

pub struct NegotiatedSession {
    pub session_id: Uuid,
    pub lease_token: String,
    pub mode: SessionMode,
    pub can_control: bool,
    pub supports_keymap: bool,
    pub negotiated_video_codec: VideoCodec, // H264 | HEVC
    pub audio_tracks: Vec<AudioTrackKind>,  // Game | Mic | Alerts
    pub max_fps: u16,                       // Target 60 constant FPS pacing
    pub show_anticheat_warning: bool,       // True whenever can_control == true
}
```

#### Reference Capability Handshake Payload
```json
{
  "protocol_version": "1.0",
  "session_id": "sess_uuid",
  "lease_token": "lease_secret_token",
  "client": { "os": "android", "app_version": "0.1.0" },
  "host": { "os": "linux", "receiver_version": "0.1.0" },
  "capabilities": {
    "video_codecs": ["h264", "hevc"],
    "audio_tracks": ["game", "mic"],
    "control": true,
    "keymap": true,
    "max_fps": 60
  },
  "persistence": {
    "heartbeat_ms": 2500,
    "lease_ttl_ms": 60000,
    "auto_reconnect": true
  }
}
```

### 5.3 Dual-Ingest Pipeline Interface (`syncdeck-ingest`)
```rust
pub enum AudioTrackKind { Game, Mic, Alerts }

pub struct EncodedVideoFrame {
    pub seq: u64,
    pub pts_us: u64,
    pub is_keyframe: bool,
    pub codec: VideoCodec,
    pub payload: Bytes,
}

pub struct AudioChunk {
    pub track: AudioTrackKind,
    pub seq: u64,
    pub pts_us: u64,
    pub pcm_or_opus: Bytes,
}

#[async_trait]
pub trait IngestPipeline: Send + Sync {
    async fn start(&self, session: &NegotiatedSession) -> Result<IngestEndpoints, IngestError>;
    async fn on_video_packet(&self, pkt: EncodedVideoFrame) -> Result<(), IngestError>;
    async fn on_audio_packet(&self, pkt: AudioChunk) -> Result<(), IngestError>;
    async fn request_idr_keyframe(&self) -> Result<(), IngestError>;
    async fn stop(&self) -> Result<(), IngestError>;
}
```
- **Android Ingest:** Video UDP/RTP + separated audio tracks + bidirectional control channel bind karta hai.
- **iOS Ingest:** Sirf `CastOnlySink` start hota hai; control port bind nahi hota aur kisi bhi control frame ko reject kiya jaata hai.
- **Frame Pacing:** Jitter buffer constant `1080p60` cadence ko prioritize karta hai aur late non-IDR frames drop karke smoothness preserve karta hai.

### 5.4 Control & Keymap Interface (`syncdeck-control`)
```rust
pub enum ControlCommand {
    Touch { pointer_id: u8, x_norm: f32, y_norm: f32, action: TouchAction },
    Key { keycode: u32, pressed: bool },
    MouseDelta { dx: f32, dy: f32, buttons: u8 },
}

#[async_trait]
pub trait ControlBridge: Send + Sync {
    fn is_supported(&self) -> bool;
    async fn send_command(&self, cmd: ControlCommand) -> Result<(), ControlError>;
    async fn apply_keymap_profile(&self, profile: KeymapProfile) -> Result<(), ControlError>;
}
```
- Android ke liye `AndroidAdbControlBridge` use hoga.
- iOS ke liye `CastOnlyNullBridge` inject hoga jo `is_supported() == false` aur `ControlError::UnsupportedForCastOnly` return karega.

### 5.5 Session Persistence & Reconnect State Machine (`syncdeck-session`)
Logical session screen lock, Wi-Fi roam, ya transient packet loss par kabhi terminate nahi hoga:

```text
  [Idle]
    │ mDNS discovered + TCP/QUIC connect
    ▼
  [Handshaking] ──(capability fail)──▶ [Rejected]
    │ issue session_id + lease_token
    ▼
  [Active] ◀────(silent ring-buffer reattach + IDR request)────┐
    │                                                           │
    ├──(heartbeat missed > 2500ms * 2 / socket drop)──▶ [Reconnecting / Hold]
    │                                                    (keep session_id,
    │                                                     keep ring-buffer,
    │                                                     keep Android wake lock,
    │                                                     exponential backoff)
    │
    └──(ONLY on explicit User Disconnect)──▶ [Terminated] (drop session_id & release locks)
```

---

## 6. First Runnable Milestone (Milestone 1)

**Goal:** End-to-end **mDNS Discovery + Capability Handshake + Persistent Heartbeat/Reconnect + Android-to-Desktop Skeleton** run aur verify karna.

### Deliverables
1. **`syncdeck-protocol` + JSON Schemas:**
   - Handshake, heartbeat, reconnect, aur capability matrix validator structs + unit tests (Android `Cast + Control` vs iOS `Cast Only` enforcement).
2. **Desktop Receiver Skeleton (`syncdeck-receiver`):**
   - Local LAN/Hotspot IP par `_lanbridge._tcp.local` advertise karega.
   - Signaling TCP/WebSocket server chalayega, `session_id` + `lease_token` issue karega, dummy UDP media sink bind karega, aur 2.5s heartbeat + silent reattach handle karega.
3. **Android Minimal Skeleton (`apps/android`):**
   - `NsdManager` se receiver auto-discover karega (manual IP fallback ke saath).
   - Pairing UI par `Cast + Control` badge aur **Anti-Cheat Risk Warning** dialog dikhayega.
   - `ForegroundService` (`PARTIAL_WAKE_LOCK`) handshake complete karke screen lock ke bawajood 2.5s heartbeat maintain karega; sirf explicit "Disconnect" par `session_id` tear down hoga.
4. **Mock Client (`tools/mock-client`):**
   - Simulated `iOS` aur `Android` handshakes + transient socket-drop reconnect tests verify karne ke liye.

### Acceptance Checks (M1 Complete Criteria)
- Bina internet ke same Wi-Fi/Hotspot par Android app PC receiver ko auto-discover kare.
- Handshake JSON exchange hoke `session_id` aur `lease_token` issue ho.
- Screen lock ya 5–10 sec Wi-Fi toggle par `session_id` drop na ho aur exponential backoff ke saath silent reattach ho jaye.
- `iOS -> Windows/Linux` simulated handshake par `control: false` aur `Cast Only` mode force-enforce ho.
