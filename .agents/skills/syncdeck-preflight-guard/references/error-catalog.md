# SyncDeck Observed Build, Runtime & Platform Error Catalog

This reference documents every real error and bottleneck encountered while building SyncDeck across Windows, Rust, Android (10–17+), and iOS, along with the verified root cause and fix.

## 1. Windows Toolchain, Sandbox & Build Errors
| Error Observed | Root Cause | Verified Prevention / Fix |
| :--- | :--- | :--- |
| `error: linker 'link.exe' not found` during `cargo test` in sandbox | `rustc` COM/registry lookup for VS BuildTools is blocked in sandbox | Always wrap `cargo test`/`build` with `cmd /c "...vcvars64.bat && cargo ..."` |
| `ResourceUnavailable` on `winget.exe` / `python.exe` in sandbox | WindowsApps execution aliases & network are restricted in sandbox | Use `node` inside sandbox for JSON checks; run `winget`/`cargo fetch`/`gradlew` with `BypassSandbox: true` |
| `WinHttpSendRequest: 12007` (`msstore` DNS error) in `winget` | `winget` searches `msstore` unless source is pinned | Always pass `--source winget` |
| `os error 5: Access is denied` overwriting `syncdeck-desktop.exe` | Running receiver `.exe` locks the binary on Windows | Check `Get-Process syncdeck-desktop` and ask/stop running instance before `cargo build --release` |

## 2. Rust Workspace, Lints & Windows COM FFI
| Error Observed | Root Cause | Verified Prevention / Fix |
| :--- | :--- | :--- |
| `unused_workspace_package_fields` / `unused_dependencies` | `rustc 1.100.1` warns on unused manifest fields (`authors`) and unused crates | Keep `[workspace.package]` minimal; move test-only crates (`serde_json`) to `[dev-dependencies]` |
| `clippy::byte_char_slices` | `[b'S', b'D']` flagged under `-D warnings` | Use `*b"SD"` |
| `unsafe_code = "deny"` blocks Win32/COM FFI | Workspace lint forbids `#[allow(unsafe_code)]` inside crates | Override `[lints.rust] unsafe_code = "allow"` ONLY in `syncdeck-decode`, `syncdeck-audio`, and `apps/desktop/src-tauri` |
| `unresolved import CLSID_CMSH264DecoderMFT` | `windows` v0.59 exports `CLSID_MSH264DecoderMFT` | Use `CLSID_MSH264DecoderMFT` and wrap `CoInitializeEx`/`MFStartup` in RAII `ComMfGuard` |

## 3. Real-Time Media, Pacing & Network Lag
| Issue / Symptom | Root Cause | Verified Prevention / Fix |
| :--- | :--- | :--- |
| Heavy cast lag & frame drops on live test | 1) CPU `nv12_to_rgba8` float loop + `while try_recv()` draining all frames; 2) Pre-decode `FramePacedJitterBuffer` dropping P-frames breaks H.264 GOP until next IDR; 3) Async `WaitUntil(8ms)` polling + `audio_engine` mutex contention + noisy `println!` every 200 packets; 4) Multi-chunk UDP loss of 1080p60 keyframes over Wi-Fi/Hotspot | 1) GPU WGSL NV12 Y/UV shader (non-sRGB UNORM) + 1-slot `FrameMailbox` + `EventLoopProxy::send_event(())` (`ControlFlow::Wait`); 2) Dedicated `"SDMEDIA1\n"` framed TCP video stream (`tcpNoDelay = true`, bounded 2-frame send queue with `requestSyncFrame()` backpressure recovery) -> dedicated OS `WindowsMediaFoundationDecoder` thread; 3) Lock-free `AtomicU64` video PTS sync + throttled logs; 4) `1080p60 @ 10 Mbps` (`KEY_PRIORITY = 0`) + `MF_LOW_LATENCY = 1` |
| Audio dropped by `AudioSyncController` | `MediaCodec` PTS starts near `0` while `AudioRecord` uses `System.nanoTime()` | Calibrate `baseline_offset_us` on first aligned sample and measure relative drift (`< 40ms`) |
| 60 FPS halving to 30 FPS | `tokio::time::interval` waking `0.5ms` early failed `< 16.66ms` check | Add `2ms` jitter tolerance + phase-locked target schedule in `FramePacedJitterBuffer` |
| Split TCP HTTP body / unescaped error JSON | Single `stream.read()` missed chunked HTTP body; raw `format!` broke JSON | Use `Content-Length`-aware `read_http_request` + `serde_json` `ErrorResp` |

## 4. Android (10–17+ / Samsung One UI) & Gradle
| Error Observed | Root Cause | Verified Prevention / Fix |
| :--- | :--- | :--- |
| Gradle `9.2.0`/`9.7.1` incompatible with AGP `8.7.3` + missing `local.properties` | Cached Gradle 9+ runs without pinned wrapper | Generate `gradlew.bat` pinned to `--gradle-version 8.11.1` in a temp dir with empty `settings.gradle.kts`, and write `local.properties` |
| `Failed to load native library 'native-platform.dll'` | Sandbox blocks Gradle cache/native unpack outside workspace | Run `gradlew.bat` with `BypassSandbox: true` |
| App crashed clicking **"I Understand, Connect"** (Android 17 / targetSdk 35) | Manifest had `mediaProjection` FGS type, started at `ACTION_CONNECT` before Screen Capture consent (`SecurityException`) | Start `ACTION_CONNECT` with `FOREGROUND_SERVICE_TYPE_DATA_SYNC` (+ `onTimeout` override); upgrade to `DATA_SYNC \| MEDIA_PROJECTION` ONLY in `ACTION_START_VIDEO_CAST` after `RESULT_OK` |
| Top title overlapped status bar clock (`3:39`) | Android 15+ edge-to-edge enabled by default | Apply `.safeDrawingPadding()` on Compose root + request `POST_NOTIFICATIONS` on API 33+ |
| Coroutine `readerJob` kill on transient drop | Uncaught exception in child `launch` cancels parent `sessionJob` bypassing `try/catch` | Wrap `readerJob` in `runCatching { ... }.onFailure { ... }` |
| mDNS IPv6 `fe80::` / callback leaks / older encoder crashes | API 34+ dual-stack returns IPv6 first; API 29-33 concurrent `resolveService` fails; older encoders reject non-16px dims or `CBR`/`LOW_LATENCY` | Prefer `Inet4Address`, track `CopyOnWriteArrayList` callbacks, `Semaphore(1)` on API 29–33, `16px` macroblock alignment + 3-tier `MediaCodec` fallback, `AudioRecord` partial reads + `MIC` fallback |
| Phone rotation stuck vertical in landscape video | `maximumWindowMetrics` from Service context stays portrait; recreating `VirtualDisplay` on Android 14+ fails on some OEMs; MediaFoundation keeps old dimensions across `SPS` change | Compute orientation from `Display.rotation` + `Display.getRealMetrics` (plus 250ms poller), reuse `VirtualDisplay.resize()` + `surface`, and recreate MFT in `WindowsMediaFoundationDecoder` when `SPS` NAL changes |
| Phone blocks sideloaded APK / `"App was denied access"` on Control Accessibility | Play Protect / Samsung Auto Blocker OR Android 13–17+ **Restricted Settings** on sideloaded APKs (`Settings -> Accessibility` greyed out) | Install via `adb install -r` (bypasses Restricted Settings), OR on phone: **App Info -> Top-right `⋮` -> Allow restricted settings** -> then enable **SyncDeck Control Bridge** in Accessibility; also ensure PC Cast Window forwards real mouse/key `CastInputEvent` -> `SignalingMessage::Control` + `getRealMetrics` in `ControlAccessibilityService` |

## 5. iOS & Scope Constraints
- **VideoToolbox `AVCC -> Annex-B`:** Convert 4-byte length prefixes to `0x00000001` start codes and prepend `SPS/PPS` on keyframes; serialize `LanCastTransport` UDP sends on `self.queue`; wrap `processSampleBuffer` in `autoreleasepool` (`50 MB` ReplayKit limit); include `SharedSessionConfig.swift` in `BroadcastExtension` target in `project.yml`.
- **Cast Source Only & iOS Cast-Only:** Never add RTMP/SRT/HLS, recording/muxing, or iOS control injection; enforce `deny_unknown_fields` and server-side `CastOnly` clamp.
