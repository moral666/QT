import Foundation

/// Ate quando se espera pelo relay numa ligacao (1.3.0). Igual ao RelayClock.kt do Android, onde
/// estao os testes.
///
/// O relay responde pela ordem dos pedidos: so o mais antigo por responder esta mesmo a espera dele.
/// O tempo de cada pedido comeca a contar quando passa a ser o mais antigo; o que esteve na fila,
/// atras dos outros, nao conta. Os blocos dos anexos tem mais tempo, para passarem numa rede lenta.
///
/// Um pedido de espera so responde quando chega uma mensagem ou outro pedido: com outro atras, e
/// esse que diz ate quando se espera.
struct RelayClock {
    private struct Entry { let at: Double; let timeout: Double; let waits: Bool }

    private var queue: [Entry] = []
    /// Quando o mais antigo passou a se-lo.
    private var headAt: Double = 0

    /// Um pedido vai sair. `timeout`: os segundos do relay para lhe responder. `waits`: pedido de espera.
    mutating func sent(_ now: Double, timeout: Double, waits: Bool) {
        if queue.isEmpty { headAt = now }
        queue.append(Entry(at: now, timeout: timeout, waits: waits))
    }

    /// Chegou a resposta ao mais antigo.
    mutating func answered(_ now: Double) {
        if !queue.isEmpty { queue.removeFirst() }
        headAt = now
    }

    /// Quantos segundos faltam para desistir da ligacao. 0 ou menos: ja passou. `nil`: nada por responder.
    func left(_ now: Double) -> Double? {
        guard let head = queue.first else { return nil }
        var until = headAt + head.timeout
        if head.waits, queue.count > 1 { until = min(until, max(headAt, queue[1].at) + queue[1].timeout) }
        return until - now
    }

    /// Tempo do relay para responder a um pedido normal.
    static let requestSeconds: Double = 15
    /// Um bloco de 40 KB vai em base64: a 20 kbit/s sao uns 22 s so a passar.
    static let blockSeconds: Double = 45

    private static func head(_ request: Data) -> String { String(decoding: request.prefix(24), as: UTF8.self) }

    static func isWait(_ request: Data) -> Bool { head(request).hasPrefix("{\"WaitMessages\"") }

    /// O tempo deste pedido quando quem pede nao diz outro.
    static func timeout(of request: Data) -> Double {
        let h = head(request)
        return h.hasPrefix("{\"BlobPut\"") || h.hasPrefix("{\"BlobGet\"") ? blockSeconds : requestSeconds
    }
}

/// Uma pausa que acaba ao fim de um tempo, ou ja, com `kick`. Um `kick` sem ninguem a espera vale para
/// a pausa seguinte.
@MainActor
final class RetryPause {
    private var pause: Task<Void, Never>?
    private var kicked = false

    func kick() {
        kicked = true
        pause?.cancel()
    }

    /// `true` se acabou por causa de um `kick`.
    @discardableResult
    func wait(_ seconds: Double) async -> Bool {
        if !kicked {
            let p: Task<Void, Never> = Task { _ = try? await Task.sleep(nanoseconds: UInt64(max(seconds, 0) * 1_000_000_000)) }
            pause = p
            await withTaskCancellationHandler {
                await p.value
            } onCancel: {
                p.cancel()
            }
        }
        defer { kicked = false }
        return kicked
    }
}
