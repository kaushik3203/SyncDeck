import SwiftUI

struct ContentView: View {
    @StateObject private var browser = MdnsBrowser()
    @State private var selectedTarget: String = "Not Selected"
    @State private var manualHost: String = "192.168.137.1"
    @State private var manualPort: String = "55100"
    @State private var extStatus: String = "Idle"
    @State private var extSessionId: String?

    private let statusTimer = Timer.publish(every: 1.0, on: .main, in: .common).autoconnect()

    var body: some View {
        NavigationView {
            VStack(alignment: .leading, spacing: 14) {
                HStack {
                    Text("SyncDeck iOS")
                        .font(.title2.bold())
                    Spacer()
                    Text("Cast Only")
                        .font(.caption.bold())
                        .padding(.horizontal, 10)
                        .padding(.vertical, 5)
                        .background(Color.blue.opacity(0.2))
                        .foregroundColor(.blue)
                        .clipShape(Capsule())
                }

                Text("iOS streams low-latency LAN video & audio to OBS/PC. Touch & game controls remain on your iPhone/iPad.")
                    .font(.footnote)
                    .foregroundColor(.secondary)

                GroupBox("Active Broadcast Status") {
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Target: \(selectedTarget)")
                            .font(.subheadline)
                        Text("Extension: \(extStatus)")
                            .font(.subheadline)
                        if let sid = extSessionId {
                            Text("Session ID: \(sid)")
                                .font(.caption)
                                .foregroundColor(.secondary)
                        }
                        HStack {
                            Text("Tap to start/stop ReplayKit Cast:")
                                .font(.caption)
                            Spacer()
                            BroadcastPickerView(
                                preferredExtensionBundleId: "com.syncdeck.app.BroadcastExtension"
                            )
                            .frame(width: 48, height: 48)
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                }

                Text("Discovered Desktop Receivers (_lanbridge._tcp)")
                    .font(.headline)

                List(browser.receivers) { rx in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(rx.name).font(.subheadline.bold())
                            Text("\(rx.hostIp):\(rx.port) (\(rx.hostOs))")
                                .font(.caption)
                                .foregroundColor(.secondary)
                        }
                        Spacer()
                        Button("Select") {
                            SharedSessionConfig.saveTargetEndpoint(hostIp: rx.hostIp, tcpPort: rx.port)
                            selectedTarget = "\(rx.hostIp):\(rx.port) (\(rx.badge))"
                        }
                        .buttonStyle(.borderedProminent)
                    }
                }
                .listStyle(.plain)

                GroupBox("Manual LAN / Hotspot IP") {
                    HStack {
                        TextField("PC IP", text: $manualHost)
                            .textFieldStyle(.roundedBorder)
                            .keyboardType(.decimalPad)
                        TextField("Port", text: $manualPort)
                            .textFieldStyle(.roundedBorder)
                            .frame(width: 80)
                            .keyboardType(.numberPad)
                        Button("Use") {
                            let port = UInt16(manualPort) ?? 55100
                            let ip = manualHost.trimmingCharacters(in: .whitespacesAndNewlines)
                            SharedSessionConfig.saveTargetEndpoint(hostIp: ip, tcpPort: port)
                            selectedTarget = "\(ip):\(port) (Cast Only)"
                        }
                        .buttonStyle(.bordered)
                    }
                }
            }
            .padding()
            .navigationBarHidden(true)
        }
        .onAppear {
            browser.start()
            if let saved = SharedSessionConfig.loadTargetEndpoint() {
                selectedTarget = "\(saved.hostIp):\(saved.tcpPort) (Cast Only)"
            }
        }
        .onDisappear { browser.stop() }
        .onReceive(statusTimer) { _ in
            let s = SharedSessionConfig.readExtensionStatus()
            extStatus = s.status
            extSessionId = s.sessionId
        }
    }
}
