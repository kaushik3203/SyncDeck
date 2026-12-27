# SyncDeck — Step-by-Step Detailed Development Plan

> **Scope Reminder (Cast Source Only):** SyncDeck ek **zero-internet LAN screen-cast & control bridge** hai. Is poore development plan me RTMP/SRT/HLS broadcasting, stream-key management, ya local video recording/muxing bilkul implement nahi kiya jayega. Receiver sirf low-latency borderless PC cast window (plus optional virtual source) aur separated audio routing deliver karega taaki OBS Studio jaise external tools recording aur streaming handle karein.

---

## Overview & Milestone Roadmap

| Phase | Milestone | Primary Goal | Target OS Scope |
| :--- | :--- | :--- | :--- |
| **Phase 0** | Workspace & Schemas | Monorepo skeleton, JSON schemas, lint & CI setup | Cross-platform |
| **Phase 1** | **M1 (First Runnable)** | mDNS handshake, capability matrix, persistent session/reconnect, Android-to-Desktop skeleton | Windows/Linux/macOS + Android |
| **Phase 2** | **M2 (Video Cast)** | Low-latency 1080p60 video ingest, OS-native hardware decode, borderless `wgpu` cast window | Windows/Linux/macOS + Android |
| **Phase 3** | **M3 (Audio Separation)** | `game`, `mic`, aur `alerts` separated audio tracks + OS audio routing | Windows/Linux/macOS + Android |
| **Phase 4** | **M4 (Control & UI)** | ADB/control bridge, keymap engine, Tauri honest onboarding UI & anti-cheat warnings | Windows/Linux/macOS + Android |
| **Phase 5** | **M5 (iOS Cast-Only)** | ReplayKit Broadcast Extension + `NWBrowser` LAN cast-only client (requires macOS + Xcode) | iOS -> Win/Linux/macOS |
| **Phase 6** | **M6 (Hardening & Release)** | Stress tests (Wi-Fi roam, sleep/wake), firewall scripts, installers | All Supported Platforms |

---

## Phase 0: Workspace & Wire Schemas Setup
**Objective:** Poori team/codebase ke liye consistent monorepo layout, shared wire contracts, aur automated test foundation taiyaar karna.

1. **Root Workspace Initialize Karein:**
   - `Cargo.toml` (workspace members: `crates/*`, `apps/desktop/src-tauri`, `tools/mock-client`).
   - `package.json` (`apps/desktop/ui` Tauri frontend tooling ke liye).
   - `.gitignore`, `.editorconfig`, aur `rustfmt.toml` / `clippy.toml` setup karein.
2. **Shared Wire Schemas (`schemas/`) Banayein:**
   - `schemas/handshake.schema.json`: `protocol_version`, `session_id`, `lease_token`, `client`, `host`, `capabilities`, `persistence`, aur `negotiated_mode` (`cast_plus_control` | `cast_only`).
   - `schemas/heartbeat.schema.json`: `session_id`, `seq`, `timestamp_ms`, `rx_stats` (packet loss / jitter feedback).
   - `schemas/control-event.schema.json`: `Touch`, `Key`, `MouseDelta` binary/JSON frame contract.
   - `schemas/keymap-profile.schema.json`: Game ID, screen reference resolution, touch zones, virtual D-pad/joystick, key bindings.
3. **Verification Gate (Phase 0):**
   - `cargo check --workspace` clean pass hona chahiye aur JSON schemas valid hone chahiye.

---

## Phase 1 (Milestone 1): mDNS Handshake, Capability Matrix & Persistent Skeleton
**Objective:** Video/audio pipeline add karne se pehle end-to-end zero-internet discovery, capability negotiation, aur unbreakable session persistence verify karna.

### Step 1.1 — `crates/syncdeck-protocol`
- Core enums aur structs implement karein: `ClientOs`, `HostOs`, `SessionMode`, `VideoCodec`, `AudioTrackKind`, `HandshakeRequest`, `HandshakeResponse`, `ReconnectRequest`, `DisconnectRequest`.
- **Capability Matrix Validator (`negotiate_capabilities`):**
  - `Android -> Windows/macOS/Linux` => `CastPlusControl` (`can_control = true`, `supports_keymap = true`, `show_anticheat_warning = true`).
  - `iOS -> Windows/Linux` => **Hard-enforced** `CastOnly` (`can_control = false`, `supports_keymap = false` — chahe client request me `control: true` bheje, server reject/clamp karega).
  - `iOS -> macOS` => Default `CastOnly` / `Limited` mode with explicit capability flag.
- **Unit Tests:** Har OS combination (`3 x 2 = 6` pairs) aur malformed/tampered capability payloads ke liye tests likhein.

### Step 1.2 — `crates/syncdeck-discovery`
- Local LAN / PC Wi-Fi Hotspot interfaces enumerate karein (loopback aur external WAN adapters skip karein).
- `_lanbridge._tcp.local.` mDNS advertisement implement karein with TXT records (`proto=1.0`, `os=<host_os>`, `ver=<ver>`, `port=<tcp_port>`).
- AP Isolation / Subnet reachability check utility add karein jo unreachable interfaces par actionable warning return kare.

### Step 1.3 — `crates/syncdeck-session`
- **Session Lifecycle State Machine:** `Idle -> Handshaking -> Active <-> Reconnecting (Hold) -> Terminated`.
- `session_id` (UUIDv4) + cryptographic `lease_token` generation.
- **2.5s Heartbeat Monitor:** Missed heartbeats par session destroy karne ke bajaye `Reconnecting` state me move kare, media ring-buffer aur lock state hold rakhe.
- **Silent Reattach Handler:** Client jab `ReconnectRequest { session_id, lease_token, last_acked_seq }` bheje, toh bina naya pairing maange same `session_id` resume kare aur IDR keyframe flag trigger kare.
- **Teardown Rule:** Sirf explicit `DisconnectRequest { reason: UserInitiated }` par `session_id` destroy ho.

### Step 1.4 — Desktop Receiver Skeleton (`apps/desktop/src-tauri`) + `tools/mock-client`
- Minimal headless/CLI receiver mode jo mDNS advertise kare, TCP/WebSocket signaling listener chalaye, aur dummy UDP media sink port bind kare.
- `tools/mock-client`:
  - Simulated Android handshake -> 10s heartbeat -> forced socket drop -> exponential backoff silent reconnect test.
  - Simulated iOS handshake -> verify server forcefully `control = false` (`Cast Only`) return karta hai.

### Step 1.5 — Android Minimal Skeleton (`apps/android`)
- Gradle Kotlin + Jetpack Compose project (`minSdk = 29` recommended for `AudioPlaybackCapture`, `targetSdk = 35`).
- `discovery/`: `NsdManager` se `_lanbridge._tcp` scan + manual LAN IP fallback input.
- `ui/`: Receiver list with `Cast + Control` badge + mandatory **Anti-Cheat Risk Warning** confirmation dialog before connect.
- `session/`: `ForegroundService` (`connectedDevice` / `mediaProjection` type) + `PARTIAL_WAKE_LOCK` + persistent TCP signaling client jo screen lock aur transient Wi-Fi toggle ke bawajood 2.5s heartbeat aur exponential-backoff reconnect chalaye.

### M1 Exit Gate (Verification Checklist)
- [ ] Same Wi-Fi / PC Hotspot par bina internet ke Android app desktop receiver auto-discover kare.
- [ ] Handshake complete hoke `session_id` aur `lease_token` dono sides par print/persist ho.
- [ ] Phone screen lock karne aur 5–10 sec Wi-Fi off/on karne par `session_id` preserve rahe aur silent reattach ho.
- [ ] User ke explicit "Disconnect" dabane par hi `session_id` terminate aur wake lock release ho.
- [ ] `mock-client --os ios` par `can_control == false` strictly enforce ho.

---

## Phase 2 (Milestone 2): Low-Latency Video Cast Pipeline & Borderless PC Window
**Objective:** Constant-FPS `1080p60` hardware-accelerated video cast aur OBS-ready borderless capture window deliver karna.

### Step 2.1 — `crates/syncdeck-ingest` (Dual-Ingest + Frame Pacing)
- RTP/UDP NAL receiver implement karein (H.264 Annex-B / HEVC packet reassembly, sequence gap detection, NACK/PLI IDR request trigger).
- **Dual-Ingest Isolation:**
  - `AndroidIngest`: Media UDP + Control channel bind kare.
  - `IosCastOnlySink`: Sirf Media UDP bind kare; koi control socket/handler attach na ho.
- **Frame-Paced Jitter Buffer:** Constant `16.67ms` (`60 FPS`) pacing loop; queue build-up hone par stale non-IDR frames drop karke low glass-to-glass latency maintain kare.

### Step 2.2 — `crates/syncdeck-decode` (OS-Isolated Hardware Decode)
- Common `HardwareVideoDecoder` trait (`decode(EncodedVideoFrame) -> GpuTexture / DecodedFrame`) define karein.
- OS backends strictly `src/platform/` ke andar isolate karein:
  - `windows.rs`: MediaFoundation / D3D11VA zero-copy texture decode.
  - `macos.rs`: VideoToolbox (`VTDecompressionSession`) -> IOSurface/Metal texture.
  - `linux.rs`: VA-API / NVDEC hardware decode -> DMA-BUF / Vulkan texture.

### Step 2.3 — `crates/syncdeck-obs-output` (Borderless Cast Window)
- `wgpu` + `winit` borderless window (`decorations = false`, aspect-ratio lock, clean title e.g. `SyncDeck Cast Output — [Device]`) taaki OBS Studio **Window Capture / Game Capture** seedha clean feed utha sake.
- Optional Virtual Camera/Source abstraction hook (e.g., Windows Virtual Camera / Linux v4l2loopback) interface define karein.
- **Strict Constraint Check:** Koi file writer, `.mp4`/`.mkv` muxer, ya RTMP/SRT/HLS output code add na ho.

### Step 2.4 — Android Video Capture (`apps/android/.../capture/`)
- `MediaProjection` + `VirtualDisplay` feeding `MediaCodec` surface encoder (`H.264` baseline/high low-latency profile, fallback `HEVC`).
- Constant frame-rate hints (`KEY_OPERATING_RATE = 60`, `KEY_I_FRAME_INTERVAL = 1` ya IDR on demand) aur RTP/UDP packetizer over LAN socket.
- Network congestion / receiver PLI feedback par dynamic bitrate scaling (FPS sacrifice kiye bina).

### M2 Exit Gate
- [ ] Android gameplay `1080p60` par desktop borderless window me smooth, constant-FPS display ho.
- [ ] OBS Studio me Window Capture add karne par zero UI chrome/borders ke clean game video dikhe.
- [ ] Transient packet loss ya reconnect ke baad `request_idr_keyframe()` se 1 second ke andar video recover ho.

---

## Phase 3 (Milestone 3): Separated Audio Routing (`game`, `mic`, `alerts`)
**Objective:** Game audio, microphone voice, aur system alerts ko alag-alag tracks par route karna taaki external mixers (OBS Studio) me independent volume/mute control mile.

### Step 3.1 — Android Audio Capture (`apps/android/.../capture/`)
- **Game Track:** `AudioPlaybackCaptureConfiguration` (Android 10+ / API 29+) se internal game audio capture karein (Opus 48kHz stereo low-latency frames).
- **Mic Track:** `AudioRecord` (`VOICE_COMMUNICATION` / `MIC`) se separate `Mic` track stream karein with user toggle.
- Dono tracks ko `AudioTrackKind` tag (`Game` | `Mic`) ke saath UDP par bhejein.

### Step 3.2 — `crates/syncdeck-audio` (OS-Isolated Audio Routing)
- Common `AudioTrackRouter` trait (`push_pcm(track: AudioTrackKind, samples)`).
- OS backends (`src/platform/`):
  - `windows.rs`: WASAPI output endpoints / configurable virtual audio device routing (`SyncDeck Game`, `SyncDeck Mic`, `SyncDeck Alerts`).
  - `macos.rs`: CoreAudio aggregate/virtual device routing hook.
  - `linux.rs`: PipeWire / PulseAudio separate virtual sink nodes (`syncdeck-game`, `syncdeck-mic`, `syncdeck-alerts`).
- Lip-sync drift correction: Video `pts_us` ke saath audio jitter buffer align rakhein.

### M3 Exit Gate
- [ ] OBS Studio Audio Mixer me `Game Audio` aur `Mic` independent sources ki tarah capture aur mute/adjust ho sakein.
- [ ] Audio-video sync drift `< 40ms` rahe prolonged session me.

---

## Phase 4 (Milestone 4): Android Control Bridge, Keymaps & Honest Onboarding UI
**Objective:** Android ke liye full keyboard/mouse/keymap control implement karna aur Desktop/Mobile UI par honest capability badges & warnings surface karna.

### Step 4.1 — `crates/syncdeck-control`
- `ControlBridge` trait implementations:
  - `AndroidAdbControlBridge`: ADB TCP/IP (`adb connect <phone_ip>:5555`) + fast local control socket / accessibility-or-uhid input injector.
  - `CastOnlyNullBridge`: iOS sessions ke liye injected; koi bhi control/keymap command reject karega.
- **Keymap Engine:** `keymap-profile.schema.json` load karke Desktop keyboard/mouse events ko normalized Android touch gestures (`TouchAction::Down/Move/Up` + `pointer_id` multi-touch) aur virtual joystick vectors me translate kare.

### Step 4.2 — Android Control & Keymap Manager (`apps/android/.../control/`)
- Wireless ADB pairing / local control daemon handshake helper.
- On-device keymap profile storage (per-game JSON profiles) + optional debug touch-point preview toggle.

### Step 4.3 — Desktop Tauri UI (`apps/desktop/ui`)
- **Pre-Session Honest Onboarding:**
  - `Cast + Control` badge (Android pairings) vs `Cast Only` badge (iOS -> Windows/Linux, ya `Limited` for iOS -> macOS).
  - **Anti-Cheat Warning Banner/Modal:** Clear notice ki competitive/anti-cheat games remote input injection block kar sakte hain ya ban risk ho sakta hai.
- **Live Session Control Panel:**
  - Connection status (`Active`, `Reconnecting...`), real-time FPS / latency / packet-loss telemetry.
  - Audio routing dropdowns (`Game`, `Mic`, `Alerts` device selector).
  - Keymap profile selector + **Explicit "End Session" Button** (jo `DisconnectRequest` bhejega).
  - Separate borderless **Cast Window** launch/toggle button (taaki main UI aur OBS capture window alag rahein).

### M4 Exit Gate
- [ ] Keyboard (WASD/hotkeys) + Mouse aim se Android game smoothly control ho.
- [ ] `iOS` mock/real session me control panel aur keymap UI disabled/locked rahe with `Cast Only` badge.
- [ ] Anti-cheat warning user acknowledgment ke bina control session start na ho.

---

## Phase 5 (Milestone 5): iOS Cast-Only Client (macOS + Xcode Build Phase)
**Objective:** iOS devices se ReplayKit ke through zero-internet LAN screen-cast (`Cast Only`) enable karna. *(Note: Yeh phase macOS + Xcode environment par build/test hoga.)*

### Step 5.1 — `apps/ios/SyncDeckApp` (SwiftUI Host App)
- `NWBrowser` (`Network.framework`) se `_lanbridge._tcp` receivers discover karein.
- `Cast Only` onboarding badge dikhayein (explicitly batayein ki game input phone par hi rahega).
- `RPSystemBroadcastPickerView` trigger aur App Group shared container ke through Broadcast Extension ke saath `session_id` / target endpoint share karein.

### Step 5.2 — `apps/ios/BroadcastExtension` (`RPBroadcastSampleHandler`)
- `processSampleBuffer` (`video`, `audioApp`, `audioMic`) hooks:
  - `VTCompressionSession` (Hardware H.264, real-time low-latency, zero B-frames) -> LAN UDP/RTP sink.
  - `audioApp` -> `Game` track, `audioMic` -> `Mic` track.
- Background/memory limit (`50MB` ReplayKit extension cap) ke andar zero-allocation ring buffer use karein taaki OS extension crash na ho.
- Persistent heartbeat aur reconnect request signaling connection maintain kare.

### M5 Exit Gate
- [ ] `iOS -> Windows` aur `iOS -> Linux` par ReplayKit broadcast bina internet ke Desktop cast window me `1080p60` (ya device-supported 60fps) par display ho.
- [ ] Control channel strictly absent rahe aur UI `Cast Only` show kare.

---

## Phase 6: Hardening, Network Diagnostics & Packaging
**Objective:** Real-world LAN/Hotspot failures handle karna aur end-user installers taiyaar karna.

1. **OS-Isolated Platform Helpers (`apps/desktop/src-tauri/src/platform/`):**
   - **Windows:** Windows Defender Firewall inbound rule helper (mDNS UDP 5353 + dynamic receiver ports) aur `SetThreadExecutionState` sleep prevention during active cast.
   - **macOS:** `IOPMAssertionCreateWithName` sleep prevention + Local Network permission prompt handling.
   - **Linux:** `systemd-inhibit` / D-Bus screensaver inhibit + `ufw`/`firewalld` guidance.
2. **Stress & Resilience Tests:**
   - 30+ minute continuous 1080p60 cast session (no memory leak, no audio drift).
   - Repeated Wi-Fi roam / AP switch / phone screen-lock cycles (`session_id` continuity check).
   - PC Hotspot mode (no router, no internet) across Windows, macOS, aur Linux.
3. **Packaging:**
   - Desktop: `cargo tauri build` (`.msi`/`.exe` on Windows, `.dmg` on macOS, `.AppImage`/`.deb` on Linux).
   - Android: Signed release `.apk` / `.aab`.
   - iOS: TestFlight / signed `.ipa` with Broadcast Upload Extension entitlement.
