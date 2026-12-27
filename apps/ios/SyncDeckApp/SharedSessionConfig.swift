import Foundation

enum SharedSessionConfig {
    static let appGroupId = "group.com.syncdeck.shared"
    private static let keyHostIp = "syncdeck.target_host_ip"
    private static let keyTcpPort = "syncdeck.target_tcp_port"
    private static let keyStatus = "syncdeck.session_status"
    private static let keySessionId = "syncdeck.session_id"

    static func saveTargetEndpoint(hostIp: String, tcpPort: UInt16) {
        let defaults = UserDefaults(suiteName: appGroupId)
        defaults?.set(hostIp, forKey: keyHostIp)
        defaults?.set(Int(tcpPort), forKey: keyTcpPort)
        defaults?.synchronize()
    }

    static func loadTargetEndpoint() -> (hostIp: String, tcpPort: UInt16)? {
        let defaults = UserDefaults(suiteName: appGroupId)
        guard let ip = defaults?.string(forKey: keyHostIp), !ip.isEmpty else {
            return nil
        }
        let portVal = defaults?.integer(forKey: keyTcpPort) ?? 55100
        let port = UInt16(clamping: portVal > 0 ? portVal : 55100)
        return (ip, port)
    }

    static func writeExtensionStatus(status: String, sessionId: String?) {
        let defaults = UserDefaults(suiteName: appGroupId)
        defaults?.set(status, forKey: keyStatus)
        defaults?.set(sessionId, forKey: keySessionId)
    }

    static func readExtensionStatus() -> (status: String, sessionId: String?) {
        let defaults = UserDefaults(suiteName: appGroupId)
        let status = defaults?.string(forKey: keyStatus) ?? "Idle"
        let sid = defaults?.string(forKey: keySessionId)
        return (status, sid)
    }
}
