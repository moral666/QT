import Foundation
import Network

/// Por onde sai o trafego: a interface (en0, pdp_ip0...) e os gateways da rede. Entre duas redes
/// Wi-Fi a interface e a mesma e so mudam os gateways (1.2.0).
struct NetworkPlace: Equatable {
    let interface: String
    /// Gateways IPv4 e IPv6 (chegam aos poucos; vazio = ainda nao se sabe).
    var v4: Set<String> = []
    var v6: Set<String> = []

    /// Outra rede? Os gateways so contam quando se conhecem os dois lados e nao ha nenhum em comum.
    func isOther(than old: NetworkPlace) -> Bool {
        interface != old.interface || Self.differ(v4, old.v4) || Self.differ(v6, old.v6)
    }

    private static func differ(_ a: Set<String>, _ b: Set<String>) -> Bool {
        !a.isEmpty && !b.isEmpty && a.isDisjoint(with: b)
    }
}

/// O que se sabe da rede, de aviso em aviso.
struct NetworkTracker {
    private var current: NetworkPlace?
    private var started = false

    /// Novo estado (`nil` sem rede). `true` se for preciso religar.
    mutating func update(_ now: NetworkPlace?) -> Bool {
        // O primeiro aviso e a rede que ja havia: nao conta como mudanca.
        let first = !started
        started = true
        guard var now else {
            current = nil
            return false
        }
        guard let old = current else {
            current = now
            return !first
        }
        let changed = now.isOther(than: old)
        if !changed {
            // A mesma rede: um aviso incompleto nao apaga os gateways que ja se conheciam.
            if now.v4.isEmpty { now.v4 = old.v4 }
            if now.v6.isEmpty { now.v6 = old.v6 }
        }
        current = now
        return changed
    }
}

/// Avisa quando o iPhone passa a usar outra rede (Wi-Fi <-> dados moveis, ou outra rede Wi-Fi) ou
/// volta a ter rede (1.1.2). A ligacao ao relay fica presa a rede anterior. Igual ao NetworkWatch.kt
/// do Android.
final class NetworkWatch: @unchecked Sendable {
    private let monitor = NWPathMonitor()
    private let queue = DispatchQueue(label: "sealer-net")
    /// So mexido na `queue`.
    private var tracker = NetworkTracker()

    private static func place(_ p: NWPath) -> NetworkPlace? {
        guard p.status == .satisfied, let i = p.availableInterfaces.first else { return nil }
        var place = NetworkPlace(interface: i.name)
        for g in p.gateways {
            guard case .hostPort(let host, _) = g else { continue }
            switch host {
            case .ipv4: place.v4.insert("\(host)")
            case .ipv6: place.v6.insert("\(host)")
            default: break
            }
        }
        return place
    }

    func start(_ onNewNetwork: @escaping @Sendable () -> Void) {
        monitor.pathUpdateHandler = { [weak self] path in
            guard let self else { return }
            if self.tracker.update(Self.place(path)) { onNewNetwork() }
        }
        monitor.start(queue: queue)
    }
}
