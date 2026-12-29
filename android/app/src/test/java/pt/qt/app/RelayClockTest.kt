package pt.qt.app

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class RelayClockTest {
    private fun block(name: String) = "{\"$name\":{\"blob_id\":\"x\"}}".toByteArray()

    @Test
    fun umaLigacaoMortaDescobreSeComoAntes() {
        val c = RelayClock()
        assertNull(c.left(0))
        c.sent(1_000, RelayClock.REQUEST_MS, false)
        assertEquals(15_000L, c.left(1_000))
        assertEquals(0L, c.left(16_000))
        // Atras de um pedido de espera: 15 s desde que saiu, e nao os 35 s da espera.
        val w = RelayClock()
        w.sent(0, 35_000, true)
        assertEquals(35_000L, w.left(0))
        w.sent(10_000, RelayClock.REQUEST_MS, false)
        assertEquals(15_000L, w.left(10_000))
        // A verificacao rapida ao voltar a app (3 s) tambem.
        val q = RelayClock()
        q.sent(0, 35_000, true)
        q.sent(5_000, 3_000, false)
        assertEquals(3_000L, q.left(5_000))
    }

    @Test
    fun oTempoNaFilaNaoConta() {
        val c = RelayClock()
        c.sent(0, RelayClock.BLOCK_MS, false)
        c.sent(0, RelayClock.BLOCK_MS, false)
        c.sent(100, RelayClock.REQUEST_MS, false)
        // Dois blocos a 22 s cada: o pedido das mensagens so comeca a contar aos 44 s.
        c.answered(22_000)
        assertEquals(45_000L, c.left(22_000))
        c.answered(44_000)
        assertEquals(15_000L, c.left(44_000))
        c.answered(45_000)
        assertNull(c.left(45_000))
        // Depois de um intervalo parado, conta desde que sai.
        c.sent(90_000, RelayClock.REQUEST_MS, false)
        assertEquals(15_000L, c.left(90_000))
    }

    @Test
    fun umBlocoAtrasDaEsperaTemOTempoDele() {
        val c = RelayClock()
        c.sent(0, 35_000, true)
        c.sent(30_000, RelayClock.BLOCK_MS, false)
        // O relay so acaba a espera quando o bloco la chega, mas a resposta a espera vem na mesma ate aos 35 s.
        assertEquals(5_000L, c.left(30_000))
        c.answered(34_000)
        assertEquals(45_000L, c.left(34_000))
    }

    @Test
    fun soOsBlocosTemMaisTempo() {
        for (b in listOf("BlobPut", "BlobGet")) assertEquals(RelayClock.BLOCK_MS, RelayClock.timeoutOf(block(b)))
        for (b in listOf("BlobCreate", "SendMessage", "FetchMessages")) assertEquals(RelayClock.REQUEST_MS, RelayClock.timeoutOf(block(b)))
        assertTrue(RelayClock.isWait(block("WaitMessages")))
        // 40 KB em base64 a 20 kbit/s cabem com folga.
        assertTrue(40_960 * 4 / 3 * 8 / 20 < RelayClock.BLOCK_MS * 6 / 10)
    }
}
