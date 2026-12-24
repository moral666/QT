package pt.qt.app

import java.io.File
import java.nio.file.Files
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** As imagens extremas abrem reduzidas e a cache das animadas e limpa (1.2.0). */
class ImageLimitsTest {
    @Test
    fun asImagensNormaisFicamComoEstao() {
        assertEquals(1, ImageLimits.sample(1600, 1200))
        assertEquals(1, ImageLimits.sample(4096, 4096))
    }

    @Test
    fun asExtremasFicamDentroDoLimite() {
        assertEquals(2, ImageLimits.sample(4097, 10))
        for ((w, h) in listOf(30_000 to 30_000, 65_535 to 1, 1 to 65_535, Int.MAX_VALUE to 1)) {
            assertTrue(maxOf(w, h) / ImageLimits.sample(w, h) <= ImageLimits.MAX_SIDE)
        }
    }

    @Test
    fun aLimpezaSoApagaAsCopiasDasAnimadas() {
        val dir = Files.createTempDirectory("cache").toFile()
        try {
            val copy = File(dir, "tmp123.tmp").apply { writeText("x") }
            val other = File(dir, "outra.tmp").apply { writeText("x") }
            val sub = File(dir, "tmp.tmp").apply { mkdir() }
            ImagePrep.cleanAnimated(dir)
            assertFalse(copy.exists())
            assertTrue(other.exists())
            assertTrue(sub.exists())
        } finally {
            dir.deleteRecursively()
        }
    }
}
