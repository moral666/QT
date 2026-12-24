package pt.qt.app

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Quem aparece na Comunidade ve esse aviso junto a foto (1.2.0): a mesma regra do nucleo. */
class BadgeCommunityTest {
    @Test
    fun todasMenosADez() {
        for (b in 1..9) assertTrue(Badges.inCommunity(b))
        assertFalse(Badges.inCommunity(Badges.NONE))
        assertFalse(Badges.inCommunity(Badges.QF))
        assertFalse(Badges.inCommunity(11))
    }
}
