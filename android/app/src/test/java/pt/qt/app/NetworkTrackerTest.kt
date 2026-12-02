package pt.qt.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Quando e que uma mudanca de rede obriga a religar ao relay (1.1.2). */
class NetworkTrackerTest {
    @Test
    fun aRedeAtualAnunciadaAoRegistarNaoConta() {
        assertFalse(NetworkTracker("wifi").available("wifi"))
    }

    @Test
    fun mudarDeWifiParaDadosEDeVoltaConta() {
        val t = NetworkTracker("wifi")
        assertTrue(t.available("dados"))
        assertFalse(t.available("dados"))
        assertTrue(t.available("wifi"))
    }

    @Test
    fun aMesmaRedeDepoisDePerdidaConta() {
        val t = NetworkTracker("wifi")
        t.lost("wifi")
        assertTrue(t.available("wifi"))
    }

    @Test
    fun semRedeAoArrancarAPrimeiraQueAparecerConta() {
        assertTrue(NetworkTracker<String>(null).available("dados"))
    }

    @Test
    fun perderUmaRedeQueJaNaoEstaEmUsoNaoConta() {
        val t = NetworkTracker("wifi")
        assertTrue(t.available("dados"))
        t.lost("wifi")
        assertFalse(t.available("dados"))
    }
}
