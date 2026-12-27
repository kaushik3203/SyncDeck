import Foundation
import Network

struct DiscoveredDesktopReceiver: Identifiable, Equatable {
    let id: String
    let name: String
    let hostIp: String
    let port: UInt16
    let hostOs: String
    let badge: String = "Cast Only"
}

/// Zero-internet LAN mDNS browser for `_lanbridge._tcp` receivers.
final class MdnsBrowser: ObservableObject {
    @Published var receivers: [DiscoveredDesktopReceiver] = []

    private var browser: NWBrowser?
    private let queue = DispatchQueue(label: "com.syncdeck.mdns.browser")

    func start() {
        guard browser == nil else { return }

        let params = NWParameters.tcp
        params.includePeerToPeer = true
        let descriptor = NWBrowser.Descriptor.bonjourWithTXTRecord(
            type: "_lanbridge._tcp",
            domain: "local."
        )
        let nwBrowser = NWBrowser(for: descriptor, using: params)

        nwBrowser.browseResultsChangedHandler = { [weak self] results, _ in
            for result in results {
                self?.resolve(result: result)
            }
        }
        nwBrowser.start(queue: queue)
        browser = nwBrowser
    }

    func stop() {
        browser?.cancel()
        browser = nil
    }

    private func resolve(result: NWBrowser.Result) {
        guard case let .service(name, _, _, _) = result.endpoint else { return }

        var hostOs = "desktop"
        if case let .bonjour(txt) = result.metadata,
           let osVal = txt.dictionary["os"] {
            hostOs = osVal
        }

        // Brief NWConnection resolution to extract concrete LAN IPv4 address & port.
        let conn = NWConnection(to: result.endpoint, using: .tcp)
        conn.stateUpdateHandler = { [weak self] state in
            if case .ready = state {
                if let innerEndpoint = conn.currentPath?.remoteEndpoint,
                   case let .hostPort(host, port) = innerEndpoint {
                    let ipString = Self.formatHost(host)
                    let item = DiscoveredDesktopReceiver(
                        id: name,
                        name: name,
                        hostIp: ipString,
                        port: port.rawValue,
                        hostOs: hostOs
                    )
                    DispatchQueue.main.async {
                        guard let self else { return }
                        self.receivers.removeAll { $0.id == item.id }
                        self.receivers.append(item)
                    }
                }
                conn.cancel()
            } else if case .failed = state {
                conn.cancel()
            }
        }
        conn.start(queue: queue)
    }

    private static func formatHost(_ host: NWEndpoint.Host) -> String {
        switch host {
        case let .ipv4(addr):
            return addr.debugDescription.split(separator: "%").first.map(String.init) ?? addr.debugDescription
        case let .ipv6(addr):
            return addr.debugDescription
        case let .name(name, _):
            return name
        @unknown default:
            return "127.0.0.1"
        }
    }
}
