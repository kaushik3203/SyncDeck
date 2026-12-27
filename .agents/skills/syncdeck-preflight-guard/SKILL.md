---
name: syncdeck-preflight-guard
description: >-
  Pre-flight error prediction and build/runtime verification guard for SyncDeck
  (Rust/wgpu/MediaFoundation/WASAPI desktop receiver, Android 10-17+ Kotlin/Compose,
  iOS ReplayKit, and Windows/Gradle toolchain). Use before planning, editing, or
  building any SyncDeck component to predict and prevent known regressions.
---

# SyncDeck Pre-Flight Error Guard

Run this pre-flight check **before** making edits, adding dependencies, or running builds in SyncDeck. For detailed past incidents and fixes, read [error-catalog.md](./references/error-catalog.md).

## 1. Pre-Edit Risk Prediction (Check Before Coding)

1. **Scope & Platform Boundaries:**
   - **Cast Source Only:** Reject any RTMP/SRT/HLS broadcasting, stream-key management, or local video recording/muxing.
   - **iOS Cast-Only:** Keep `apps/ios` free of control/HID injection and verify server-side `CastOnly` clamp remains enforced.
   - **OS Isolation:** Keep Windows/macOS/Linux FFI strictly inside `platform/{windows,macos,linux}.rs` and keep `unsafe_code = "deny"` on all pure-Rust crates.

2. **Media & Real-Time Performance:**
   - Never convert decoded video frames (`NV12 -> RGBA8`) on CPU when `wgpu` shader can sample Y+UV directly.
   - Never drain an unbounded video channel frame-by-frame in render; use `sync_channel(2)` and upload ONLY the latest frame.
   - Keep `MF_LOW_LATENCY = 1` on Windows MFT, `4 MB` `SO_RCVBUF` on UDP ingest, `2ms` jitter tolerance on 60 FPS pacing, and clock-epoch baseline calibration in `AudioSyncController`.

3. **Android (API 29 / Android 10 to API 37+ / Android 17+):**
   - Never call `startForeground` with `MEDIA_PROJECTION` type before `MediaProjection` consent (`RESULT_OK`); start with `DATA_SYNC` (with `onTimeout` override) and upgrade only in `ACTION_START_VIDEO_CAST`.
   - Always apply `safeDrawingPadding()` on Compose roots for Android 15+ edge-to-edge.
   - Align `MediaCodec` capture dimensions to 16px (`and 15.inv()`), keep the 3-tier codec fallback (`60fps CBR` -> `60fps VBR` -> `30fps baseline`), and keep `runCatching` inside child coroutine readers so transient Wi-Fi drops never kill the reconnect loop.
   - Prefer `Inet4Address` in `MdnsDiscoveryClient` and keep `Semaphore(1)` sequential resolving for API 29–33.

## 2. Pre-Build & Verification Checklist

1. **Windows Rust Build/Test:**
   - Initialize `vcvars64.bat` inside sandbox (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`).
   - Before `cargo build --release -p syncdeck-desktop`, check `Get-Process syncdeck-desktop` so a running `.exe` does not fail with `Access is denied (os error 5)`.
   - Only use `BypassSandbox: true` for network/external-installer steps (`cargo fetch`, `winget --source winget`, `gradlew.bat`).

2. **Android Gradle Build:**
   - Always use the pinned `apps/android/gradlew.bat` (Gradle `8.11.1` for AGP `8.7.3`) and verify `apps/android/local.properties` points to the Android SDK.
   - Run `apps\android\gradlew.bat -p apps\android assembleDebug --no-daemon` (`BypassSandbox: true`) after Kotlin/Manifest edits.

3. **Report Risks Upfront:**
   - Whenever a user prompt touches builds, permissions, FGS, codecs, networking, or UI, explicitly surface any predicted risks and the mitigation applied before/during execution.
