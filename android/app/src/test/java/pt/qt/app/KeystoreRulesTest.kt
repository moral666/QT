package pt.qt.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Quando a chave do bloqueio exige o telemovel desbloqueado, e quando se troca a antiga (1.2.0). */
class KeystoreRulesTest {
    @Test
    fun soExigeOTelemovelDesbloqueadoAPartirDoAndroid15() {
        for (sdk in 24..34) assertFalse(KeystoreBox.requiresUnlocked(sdk, wanted = true))
        assertTrue(KeystoreBox.requiresUnlocked(35, wanted = true))
        assertTrue(KeystoreBox.requiresUnlocked(36, wanted = true))
        assertFalse(KeystoreBox.requiresUnlocked(36, wanted = false))
    }

    @Test
    fun aChaveAntigaSoSeTrocaOndeOSistemaAPodeApagar() {
        assertFalse(KeystoreBox.oldKeyAtRisk(27))   // antes do 9 a exigencia nao existia
        assertTrue(KeystoreBox.oldKeyAtRisk(28))
        assertTrue(KeystoreBox.oldKeyAtRisk(34))
        assertFalse(KeystoreBox.oldKeyAtRisk(35))
    }
}
