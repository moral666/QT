package pt.qt.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** O bloqueio da app durante as chamadas e no fim delas (1.2.0). */
class CallLockTest {
    @Test
    fun comBloqueioUmaChamadaSoMostraOsControlos() {
        assertTrue(CallLock.onlyControls(lockEnabled = true, inCall = true))
        assertFalse(CallLock.onlyControls(lockEnabled = true, inCall = false))
        assertFalse(CallLock.onlyControls(lockEnabled = false, inCall = true))
    }

    @Test
    fun bloqueiaNoFimDaUltimaChamada() {
        assertTrue(CallLock.lockAtEnd(lockEnabled = true, locked = false, otherCall = false))
        assertFalse(CallLock.lockAtEnd(lockEnabled = true, locked = false, otherCall = true))
        assertFalse(CallLock.lockAtEnd(lockEnabled = true, locked = true, otherCall = false))
        assertFalse(CallLock.lockAtEnd(lockEnabled = false, locked = false, otherCall = false))
    }

    @Test
    fun umPedidoPorDia() {
        val day = 24L * 3600 * 1000
        assertTrue(dayPassed(0L, 1_000L))
        assertFalse(dayPassed(1_000L, 1_000L + day - 1))
        assertTrue(dayPassed(1_000L, 1_000L + day))
        // O relogio andou para tras: conta como passado (senao podia nunca mais perguntar).
        assertTrue(dayPassed(10 * day, day))
    }
}
