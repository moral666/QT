import Foundation
import Network

/// Avisa quando o iPhone passa a usar outra rede (Wi-Fi <-> dados moveis) ou volta a ter rede
/// (1.1.2). A ligacao ao relay fica presa a rede anterior. Igual ao NetworkWatch.kt do Android.
final class NetworkWatch: @unchecked Sendable {
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "sealer-net")
    // As duas abaixo so sao mexidas na `queue`.
    private var current: String?
    private var started = false

    /// A interface por onde sai o trafego (en0, pdp_ip0...); nil sem rede.
    private static func interfaceName(_ p: NWPath) -> String? {
        guard p.status == .satisfied else { return nil }
        return p.availableInterfaces.first?.name
    }

    func start(_ onNewNetwork: @escaping @Sendable () -> Void) {
        monitor.pathUpdateHandler = { [weak self] path in
            guard let self else { return }
            let now = Self.interfaceName(path)
            // O primeiro aviso e a rede que ja havia: nao conta como mudanca.
            let changed = self.started && now != nil && now != self.current
            self.started = true
            self.current = now
            if changed { onNewNetwork() }
        }
        monitor.start(queue: queue)
    }
}
