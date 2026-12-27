# SyncDeck Workspace Agent Guidelines

1. **Mandatory Pre-Flight Error Prediction:**
   - On every prompt involving SyncDeck architecture, code edits, builds, or device testing, first evaluate potential build, OS-compatibility, concurrency, and performance risks **before** writing code or running builds.
   - Activate and follow `.agents/skills/syncdeck-preflight-guard/SKILL.md` (and its `references/error-catalog.md`) whenever working on Rust crates, Windows Receiver, Android (10–17+), iOS ReplayKit, or Gradle/Cargo builds.
   - If a running `syncdeck-desktop.exe` process could lock `target/release/syncdeck-desktop.exe`, check `Get-Process syncdeck-desktop` before attempting a release rebuild.

2. **Hard Scope Rules:**
   - **Cast Source Only:** Never add RTMP/SRT/HLS streaming, stream-key management, or local video recording/muxing.
   - **iOS Cast-Only:** Always enforce `CastOnly` (`control = false`, `keymap = false`) for iOS sessions.
   - **OS Isolation:** Keep OS-specific APIs strictly inside `platform/` modules or native `apps/android` / `apps/ios`.
