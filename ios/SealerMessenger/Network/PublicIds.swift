import Foundation

/// Depois de uma tentativa falhada, a mesma chave so volta a ser tentada ao fim de `wait` segundos.
struct RetryLater {
    let wait: Double
    private var failedAt: [String: Double] = [:]

    init(wait: Double) { self.wait = wait }

    func ready(_ key: String, now: Double) -> Bool { failedAt[key].map { now - $0 >= wait } ?? true }
    mutating func failed(_ key: String, now: Double) { failedAt[key] = now }
    mutating func clear(_ key: String) { failedAt[key] = nil }
}

/// Confirmar um Public ID (1.2.0): antes de enviar a alguem, ou de o denunciar, o nucleo confere com
/// as chaves publicas que estao no relay se as duas metades do ID sao da mesma conta. Igual ao
/// PublicIds.kt do Android.
@MainActor
final class PublicIds {
    enum Outcome { case ok, notConfirmed, rateLimited }

    /// Sem as chaves no relay (ou com umas que nao servem): nova tentativa so ao fim de 5 minutos.
    private var later = RetryLater(wait: 5 * 60)

    /// O erro do nucleo "este ID ainda nao foi confirmado" (a mensagem fica para depois).
    nonisolated static func isUnconfirmed(_ error: Error) -> Bool {
        if case QtError.InvalidInput(let field) = error { return field == "public_id_unconfirmed" }
        return false
    }

    /// Pede as chaves ao relay e confirma. As falhas de rede passam para quem chama.
    func confirm(_ client: QtClient, _ l: RelayLink, _ publicId: String) async throws -> Outcome {
        let req = try await background { try client.relayRequestFetchBundle(relayId: try relayIdOfPublicId(publicId: publicId)) }
        switch try await l.request(req) {
        case .bundle(let bytes):
            do {
                try await background { try client.confirmPublicId(publicId: publicId, bundle: try peerBundleFromRelayBytes(bytes: bytes)) }
                later.clear(publicId)
                return .ok
            } catch {
                log("SealerRelay", "ID por confirmar: \(safeMessage(error))")
                return .notConfirmed
            }
        case .error(let reason) where reason == relayRateLimitedReason():
            return .rateLimited
        default:
            return .notConfirmed
        }
    }

    /// Antes de enviar a outbox: confirma quem falta. Quem nao deu para confirmar fica para daqui a
    /// 5 minutos; as mensagens dessa pessoa esperam e as dos outros seguem.
    func confirmWaiting(_ client: QtClient, _ l: RelayLink, contacts: [String]) async {
        let ids: [String]
        do {
            ids = try await background { try client.publicIdsToConfirm(contactPublicIds: contacts) }
        } catch {
            log("SealerRelay", "IDs por confirmar: \(safeMessage(error))")
            return
        }
        for pid in ids where later.ready(pid, now: monotonicSeconds()) {
            let r: Outcome
            do {
                r = try await confirm(client, l, pid)
            } catch is QtError {
                r = .notConfirmed
            } catch {
                return   // sem rede: no proximo ciclo
            }
            if r == .rateLimited { return }
            if r == .notConfirmed { later.failed(pid, now: monotonicSeconds()) }
        }
    }
}
