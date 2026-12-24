package pt.qt.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.qt_ffi.QtException

/** Confirmar IDs publicos e a chave do relay (1.2.0). */
class PublicIdsTest {
    @Test
    fun quemFalhouSoVoltaATentarDepoisDaEspera() {
        val r = RetryLater(1_000L)
        assertTrue(r.ready("a", 0L))
        r.failed("a", 100L)
        assertFalse(r.ready("a", 1_099L))
        assertTrue(r.ready("b", 200L))
        assertTrue(r.ready("a", 1_100L))
        r.failed("a", 2_000L)
        r.clear("a")
        assertTrue(r.ready("a", 2_001L))
    }

    @Test
    fun soOErroDoIdPorConfirmarSaltaAMensagem() {
        assertTrue(PublicIds.isUnconfirmed(QtException.InvalidInput("public_id_unconfirmed")))
        assertFalse(PublicIds.isUnconfirmed(QtException.InvalidInput("public_id")))
        assertFalse(PublicIds.isUnconfirmed(QtException.Storage()))
        assertFalse(PublicIds.isUnconfirmed(IllegalStateException()))
    }

    @Test
    fun aChaveDoRelayTem64DigitosHexadecimais() {
        val key = ByteArray(32) { (it * 8).toByte() }
        assertArrayEquals(key, relayKeyBytes(key.toHex()))
        assertArrayEquals(key, relayKeyBytes(" " + key.toHex().uppercase() + "\n"))
        assertNull(relayKeyBytes(null))
        assertNull(relayKeyBytes(""))
        assertNull(relayKeyBytes(key.toHex().dropLast(2)))
        assertNull(relayKeyBytes("+1" + key.toHex().drop(2)))
        assertNull(relayKeyBytes("zz" + key.toHex().drop(2)))
    }
}
