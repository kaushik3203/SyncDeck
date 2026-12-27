# SyncDeck — Build, Hardening & Packaging Guide

> **Cast Source Only:** SyncDeck delivers a zero-internet LAN cast window (plus optional virtual source) and separated audio routing (`game`, `mic`, `alerts`) for external tools like OBS Studio. No RTMP/SRT/HLS streaming or local recording/muxing is bundled.

## 1. Desktop Receiver Release Build

### Windows (`x86_64-pc-windows-msvc`)
1. Open **x64 Native Tools Command Prompt for VS 2022** (or initialize `vcvars64.bat`).
2. Build optimized release binary:
   ```powershell
   cargo build --release -p syncdeck-desktop
   ```
   Output: `target/release/syncdeck-desktop.exe` (statically linked CRT via `.cargo/config.toml` — no external VC++ Redistributable required on target Windows 10/11 PCs).
3. Launch options:
   - Single/double-click OBS Cast Window + Local UI (default): `syncdeck-desktop.exe`
   - Headless receiver only + Local Honest Onboarding UI (`http://127.0.0.1:55102`): `syncdeck-desktop.exe --headless`
4. Firewall rule (Admin PowerShell, required if Windows Mobile Hotspot sets `Public` profile):
   ```powershell
   netsh advfirewall firewall add rule name="SyncDeck LAN Receiver" dir=in action=allow protocol=TCP localport=55100
   netsh advfirewall firewall add rule name="SyncDeck LAN Receiver UDP" dir=in action=allow protocol=UDP localport=55101,5353
   ```

### macOS & Linux
- Build: `cargo build --release -p syncdeck-desktop`
- **macOS:** Allow incoming connections + Local Network permission when prompted; `caffeinate` automatically inhibits sleep during active sessions.
- **Linux:** Allow LAN ports (`sudo ufw allow 55100/tcp && sudo ufw allow 55101/udp && sudo ufw allow 5353/udp`); `systemd-inhibit` prevents sleep during active sessions.

---

## 2. Android Client Build (`apps/android`)
1. Ensure `JAVA_HOME` (JDK 17), `ANDROID_HOME` (`platforms/android-35`), aur `apps/android/local.properties` (`sdk.dir`) configured hain.
2. Debug APK build (testing ke liye; Gradle `8.11.1` wrapper already included hai):
   ```powershell
   apps\android\gradlew.bat -p apps\android assembleDebug
   ```
   Output: `apps/android/app/build/outputs/apk/debug/app-debug.apk`
3. Release APK build (keystore configured hone par):
   ```powershell
   apps\android\gradlew.bat -p apps\android assembleRelease
   ```
4. Phone par USB se install karein (USB Debugging ON):
   ```powershell
   adb install -r apps\android\app\build\outputs\apk\debug\app-debug.apk
   ```
5. Before starting `Cast + Control` on Android:
   - Grant Notification, `RECORD_AUDIO`, and Screen Capture (`MediaProjection`) permissions.
   - Optionally enable **SyncDeck Control Bridge** in Android Accessibility Settings (or use `adb connect <phone_ip>:5555`).

---

## 3. iOS Cast-Only Client Build (`apps/ios`, macOS + Xcode or GitHub Actions)
1. **Cloud build without a Mac (`.github/workflows/ios-build.yml`):** Push changes or trigger **Actions -> Build iOS Cast-Only IPA (macOS) -> Run workflow** on GitHub to download `SyncDeck-iOS-unsigned.ipa` (sideload with Sideloadly/AltStore).
2. **Local macOS build:** Install XcodeGen (`brew install xcodegen`), then generate the Xcode project from `apps/ios/project.yml`:
   ```bash
   cd apps/ios && xcodegen generate
   ```
3. Configure your Apple Team signing for both `com.syncdeck.app` and `com.syncdeck.app.BroadcastExtension` sharing App Group `group.com.syncdeck.shared`.
4. Archive & distribute via TestFlight or signed `.ipa`. Note: iOS is strictly `Cast Only`.
