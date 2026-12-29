package pt.qt.app

/**
 * Ate quando se espera pelo relay numa ligacao (1.3.0). Sem nada da rede, para se testar.
 *
 * O relay responde pela ordem dos pedidos: so o mais antigo por responder esta mesmo a espera dele.
 * O tempo de cada pedido comeca a contar quando passa a ser o mais antigo; o que esteve na fila,
 * atras dos outros, nao conta. Os blocos dos anexos tem mais tempo, para passarem numa rede lenta.
 *
 * Um pedido de espera so responde quando chega uma mensagem ou outro pedido: com outro atras, e
 * esse que diz ate quando se espera.
 */
class RelayClock {
    private class Entry(val at: Long, val timeoutMs: Long, val waits: Boolean)

    private val queue = ArrayDeque<Entry>()
    /** Quando o mais antigo passou a se-lo. */
    private var headAt = 0L

    /** Um pedido vai sair. `timeoutMs`: o tempo do relay para lhe responder. `waits`: pedido de espera. */
    fun sent(now: Long, timeoutMs: Long, waits: Boolean) {
        if (queue.isEmpty()) headAt = now
        queue.addLast(Entry(now, timeoutMs, waits))
    }

    /** Chegou a resposta ao mais antigo. */
    fun answered(now: Long) {
        queue.removeFirstOrNull()
        headAt = now
    }

    /** Quanto falta (ms) para desistir da ligacao. 0 ou menos: ja passou. `null`: nada por responder. */
    fun left(now: Long): Long? {
        val head = queue.firstOrNull() ?: return null
        var until = headAt + head.timeoutMs
        val next = queue.getOrNull(1)
        if (head.waits && next != null) until = minOf(until, maxOf(headAt, next.at) + next.timeoutMs)
        return until - now
    }

    companion object {
        /** Tempo do relay para responder a um pedido normal. */
        const val REQUEST_MS = 15_000L
        /** Um bloco de 40 KB vai em base64: a 20 kbit/s sao uns 22 s so a passar. */
        const val BLOCK_MS = 45_000L
        private val BLOCKS = listOf("{\"BlobPut\"", "{\"BlobGet\"")

        private fun head(request: ByteArray) = String(request, 0, minOf(request.size, 24), Charsets.ISO_8859_1)

        fun isWait(request: ByteArray): Boolean = head(request).startsWith("{\"WaitMessages\"")

        /** O tempo deste pedido quando quem pede nao diz outro. */
        fun timeoutOf(request: ByteArray): Long = if (BLOCKS.any { head(request).startsWith(it) }) BLOCK_MS else REQUEST_MS
    }
}
