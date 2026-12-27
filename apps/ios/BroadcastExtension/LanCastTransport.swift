import Foundation
import Network
import UIKit

/// Persistent LAN Cast-Only transport owned by BroadcastExtension so heartbeats survive
/// while the host app is backgrounded during gameplay.
final class LanCastTransport {
    private static let chunkMagic: [UInt8] = [0x53, 0x44] // "SD"
    private static let headerLen = 20
    private static let maxChunkPayload = 1200

    private let hostIp: String
    private let tcpPort: UInt16
    private let queue = DispatchQueue(label: "com.syncdeck.ios.transport")

    private var tcpConn: NWConnection?
    private var udpConn: NWConnection?
    private var receiveBuffer = Data()

    private var sessionId: String?
    private var leaseToken: String?
    private var mediaUdpPort: UInt16 = 55101
    private var heartbeatMs: UInt64 = 2500

    private var seqCounter: UInt64 = 1
    private var videoFrameId: UInt32 = 1
    private var audioGameSeq: UInt32 = 1
    private var audioMicSeq: UInt32 = 1

    private var explicitStop = false
    private var heartbeatTimer: DispatchSourceTimer?
    private var backoffMs: UInt64 = 500

    var onRequestKeyframe: (() -> Void)?

    init(hostIp: String, tcpPort: UInt16) {
        self.hostIp = hostIp
        self.tcpPort = tcpPort
    }

    func start() {
        explicitStop = false
        connectTcp()
    }

    func sendVideoFrame(annexB: Data, ptsUs: UInt64, isKeyframe: Bool, hasConfig: Bool) {
        queue.async {
            guard let udp = self.udpConn else { return }
            let fid = self.videoFrameId
            self.videoFrameId &+= 1

            let totalChunks = max(1, (annexB.count + Self.maxChunkPayload - 1) / Self.maxChunkPayload)
            var flags: UInt8 = 0
            if isKeyframe { flags |= 0b001 }
            if hasConfig { flags |= 0b100 }

            for idx in 0..<totalChunks {
                let start = idx * Self.maxChunkPayload
                let end = min(start + Self.maxChunkPayload, annexB.count)
                let chunkLen = end - start

                var packet = Data(capacity: Self.headerLen + chunkLen)
                packet.append(contentsOf: Self.chunkMagic)
                packet.append(flags)
                packet.append(0) // PacketKind::Video
                self.appendUInt32BE(&packet, fid)
                self.appendUInt16BE(&packet, UInt16(idx))
                self.appendUInt16BE(&packet, UInt16(totalChunks))
                self.appendUInt64BE(&packet, ptsUs)
                packet.append(annexB.subdata(in: start..<end))

                udp.send(content: packet, completion: .idempotent)
            }
        }
    }

    func sendAudioPcm(kind: UInt8, sampleRateHz: UInt32, channels: UInt8, ptsUs: UInt64, pcm16: Data) {
        queue.async {
            guard let udp = self.udpConn, pcm16.count + 4 <= Self.maxChunkPayload else { return }
            let seq: UInt32
            if kind == 1 {
                seq = self.audioGameSeq
                self.audioGameSeq &+= 1
            } else {
                seq = self.audioMicSeq
                self.audioMicSeq &+= 1
            }

            var packet = Data(capacity: Self.headerLen + 4 + pcm16.count)
            packet.append(contentsOf: Self.chunkMagic)
            packet.append(0)
            packet.append(kind)
            self.appendUInt32BE(&packet, seq)
            self.appendUInt16BE(&packet, 0)
            self.appendUInt16BE(&packet, 1)
            self.appendUInt64BE(&packet, ptsUs)
            packet.append(UInt8(clamping: max(8, sampleRateHz / 1000)))
            packet.append(max(1, channels))
            self.appendUInt16BE(&packet, 0)
            packet.append(pcm16)

            udp.send(content: packet, completion: .idempotent)
        }
    }

    func stopExplicitly() {
        queue.async {
            self.explicitStop = true
            self.heartbeatTimer?.cancel()
            self.heartbeatTimer = nil

            if let sid = self.sessionId, let token = self.leaseToken, let tcp = self.tcpConn {
                let seq = self.seqCounter
                self.seqCounter += 1
                let disc: [String: Any] = [
                    "message_type": "disconnect",
                    "session_id": sid,
                    "lease_token": token,
                    "seq": seq,
                    "timestamp_ms": Self.nowMs(),
                    "disconnect_reason": "user_initiated"
                ]
                self.sendJsonLine(tcp, dict: disc)
            }

            self.tcpConn?.cancel()
            self.udpConn?.cancel()
            self.tcpConn = nil
            self.udpConn = nil
            SharedSessionConfig.writeExtensionStatus(status: "Disconnected", sessionId: nil)
        }
    }

    private func connectTcp() {
        guard !explicitStop else { return }
        let endpoint = NWEndpoint.hostPort(
            host: NWEndpoint.Host(hostIp),
            port: NWEndpoint.Port(rawValue: tcpPort)!
        )
        let conn = NWConnection(to: endpoint, using: .tcp)
        tcpConn = conn

        conn.stateUpdateHandler = { [weak self] state in
            guard let self else { return }
            switch state {
            case .ready:
                self.backoffMs = 500
                self.receiveLoop(conn)
                if self.sessionId == nil {
                    self.sendHandshake(conn)
                } else {
                    self.sendReconnect(conn)
                }
            case .failed, .cancelled:
                if !self.explicitStop {
                    self.scheduleReconnect()
                }
            default:
                break
            }
        }
        conn.start(queue: queue)
    }

    private func scheduleReconnect() {
        heartbeatTimer?.cancel()
        heartbeatTimer = nil
        SharedSessionConfig.writeExtensionStatus(status: "Reconnecting (Session Held)", sessionId: sessionId)
        let delayMs = backoffMs
        backoffMs = min(backoffMs * 2, 8000)
        queue.asyncAfter(deadline: .now() + .milliseconds(Int(delayMs))) { [weak self] in
            self?.connectTcp()
        }
    }

    private func sendHandshake(_ conn: NWConnection) {
        let req: [String: Any] = [
            "protocol_version": "1.0",
            "client": [
                "os": "ios",
                "app_version": "0.1.0",
                "device_name": UIDevice.current.name
            ],
            "capabilities": [
                "video_codecs": ["h264"],
                "audio_tracks": ["game", "mic"],
                "control": false,
                "keymap": false,
                "max_fps": 60
            ],
            "persistence": [
                "heartbeat_ms": 2500,
                "lease_ttl_ms": 60000,
                "auto_reconnect": true
            ]
        ]
        sendJsonLine(conn, dict: req)
    }

    private func sendReconnect(_ conn: NWConnection) {
        guard let sid = sessionId, let token = leaseToken else { return }
        let seq = seqCounter
        seqCounter += 1
        let req: [String: Any] = [
            "message_type": "reconnect_request",
            "session_id": sid,
            "lease_token": token,
            "seq": seq,
            "last_acked_media_seq": Int(videoFrameId),
            "timestamp_ms": Self.nowMs()
        ]
        sendJsonLine(conn, dict: req)
    }

    private func receiveLoop(_ conn: NWConnection) {
        conn.receive(minimumIncompleteLength: 1, maximumLength: 16_384) { [weak self] data, _, isComplete, error in
            guard let self else { return }
            if let data, !data.isEmpty {
                self.receiveBuffer.append(data)
                self.drainLines(conn)
            }
            if isComplete || error != nil {
                if !self.explicitStop {
                    conn.cancel()
                }
            } else {
                self.receiveLoop(conn)
            }
        }
    }

    private func drainLines(_ conn: NWConnection) {
        while let newlineIdx = receiveBuffer.firstIndex(of: 0x0A) {
            let lineData = receiveBuffer.subdata(in: 0..<newlineIdx)
            receiveBuffer.removeSubrange(0...newlineIdx)
            guard let json = try? JSONSerialization.jsonObject(with: lineData) as? [String: Any] else {
                continue
            }
            if let sid = json["session_id"] as? String,
               let token = json["lease_token"] as? String,
               let udpPort = json["media_udp_port"] as? Int {
                sessionId = sid
                leaseToken = token
                mediaUdpPort = UInt16(clamping: udpPort)
                if let pers = json["persistence"] as? [String: Any],
                   let hb = pers["heartbeat_ms"] as? Int {
                    heartbeatMs = UInt64(max(1000, hb))
                }
                openUdpSink()
                startHeartbeatTimer(conn)
                SharedSessionConfig.writeExtensionStatus(status: "Active (Cast Only)", sessionId: sid)
                onRequestKeyframe?()
            } else if (json["message_type"] as? String) == "reconnect_ack" {
                SharedSessionConfig.writeExtensionStatus(status: "Active (Cast Only)", sessionId: sessionId)
                startHeartbeatTimer(conn)
                if (json["idr_requested"] as? Bool) == true {
                    onRequestKeyframe?()
                }
            }
        }
    }

    private func openUdpSink() {
        udpConn?.cancel()
        let endpoint = NWEndpoint.hostPort(
            host: NWEndpoint.Host(hostIp),
            port: NWEndpoint.Port(rawValue: mediaUdpPort)!
        )
        let udp = NWConnection(to: endpoint, using: .udp)
        udp.start(queue: queue)
        udpConn = udp
    }

    private func startHeartbeatTimer(_ conn: NWConnection) {
        heartbeatTimer?.cancel()
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(deadline: .now() + .milliseconds(Int(heartbeatMs)), repeating: .milliseconds(Int(heartbeatMs)))
        timer.setEventHandler { [weak self] in
            guard let self, let sid = self.sessionId else { return }
            let seq = self.seqCounter
            self.seqCounter += 1
            let ping: [String: Any] = [
                "message_type": "ping",
                "session_id": sid,
                "seq": seq,
                "timestamp_ms": Self.nowMs()
            ]
            self.sendJsonLine(conn, dict: ping)
        }
        timer.resume()
        heartbeatTimer = timer
    }

    private func sendJsonLine(_ conn: NWConnection, dict: [String: Any]) {
        guard var data = try? JSONSerialization.data(withJSONObject: dict) else { return }
        data.append(0x0A)
        conn.send(content: data, completion: .idempotent)
    }

    private func appendUInt16BE(_ data: inout Data, _ val: UInt16) {
        var be = val.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private func appendUInt32BE(_ data: inout Data, _ val: UInt32) {
        var be = val.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private func appendUInt64BE(_ data: inout Data, _ val: UInt64) {
        var be = val.bigEndian
        withUnsafeBytes(of: &be) { data.append(contentsOf: $0) }
    }

    private static func nowMs() -> UInt64 {
        UInt64(Date().timeIntervalSince1970 * 1000.0)
    }
}
