package pt.qt.app

import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream

/** Metadados tirados dos PNG, WebP e GIF enviados sem voltar a gravar (0.9.23; GIF desde a 1.4.0). */
class MetaStripTest {
    private fun be32(n: Int) = byteArrayOf((n ushr 24).toByte(), (n ushr 16).toByte(), (n ushr 8).toByte(), n.toByte())
    private fun le32(n: Int) = byteArrayOf(n.toByte(), (n ushr 8).toByte(), (n ushr 16).toByte(), (n ushr 24).toByte())

    private fun pngChunk(type: String, data: ByteArray): ByteArray =
        be32(data.size) + type.toByteArray(Charsets.ISO_8859_1) + data + byteArrayOf(1, 2, 3, 4)   // CRC nao e verificado

    private val pngSig = byteArrayOf(0x89.toByte(), 'P'.code.toByte(), 'N'.code.toByte(), 'G'.code.toByte(), 13, 10, 26, 10)

    private fun webpChunk(type: String, data: ByteArray): ByteArray {
        val pad = if (data.size % 2 == 1) byteArrayOf(0) else byteArrayOf()
        return type.toByteArray(Charsets.ISO_8859_1) + le32(data.size) + data + pad
    }

    private fun riff(vararg chunks: ByteArray): ByteArray {
        val body = ByteArrayOutputStream().apply { chunks.forEach { write(it) } }.toByteArray()
        return "RIFF".toByteArray() + le32(body.size + 4) + "WEBP".toByteArray() + body
    }

    @Test
    fun pngPerdeOsTextosEaDataEFicaComAImagem() {
        val ihdr = pngChunk("IHDR", ByteArray(13) { 1 })
        val idat = pngChunk("IDAT", ByteArray(20) { 7 })
        val iend = pngChunk("IEND", ByteArray(0))
        val png = pngSig + ihdr + pngChunk("tEXt", "Author\u0000Nuno".toByteArray()) +
            pngChunk("eXIf", ByteArray(10)) + pngChunk("tIME", ByteArray(7)) + idat + iend
        val out = MetaStrip.strip(png, "image/png")!!
        assertArrayEquals(pngSig + ihdr + idat + iend, out)
    }

    @Test
    fun pngMalFormadoERecusado() {
        assertNull(MetaStrip.strip(pngSig + be32(1000) + "IDAT".toByteArray(), "image/png"))
        assertNull(MetaStrip.strip(pngSig + pngChunk("IHDR", ByteArray(13)), "image/png"))   // sem IEND
    }

    @Test
    fun webpPerdeExifEXmpETiraAsMarcas() {
        val vp8x = ByteArray(10).also { it[0] = (0x08 or 0x04 or 0x10).toByte() }   // EXIF + XMP + alfa
        val img = webpChunk("VP8L", ByteArray(9) { 3 })
        val webp = riff(webpChunk("VP8X", vp8x), img, webpChunk("EXIF", ByteArray(5)), webpChunk("XMP ", ByteArray(4)))
        val out = MetaStrip.strip(webp, "image/webp")!!
        val expectedX = vp8x.copyOf().also { it[0] = 0x10 }
        assertArrayEquals(riff(webpChunk("VP8X", expectedX), img), out)
        assertEquals(out.size - 8, (out[4].toInt() and 0xFF) or ((out[5].toInt() and 0xFF) shl 8))
        assertFalse(String(out, Charsets.ISO_8859_1).contains("EXIF"))
    }

    @Test
    fun webpSemMetadadosFicaIgual() {
        val webp = riff(webpChunk("VP8 ", ByteArray(12) { 5 }))
        assertArrayEquals(webp, MetaStrip.strip(webp, "image/webp"))
        assertTrue(MetaStrip.strip(webp, "image/jpeg").contentEquals(webp))
    }

    @Test
    fun soPassaOQueServeParaMostrarAImagem() {
        // Blocos que nao se conhecem tambem saem: a origem da imagem (C2PA) e o que vier a ser inventado.
        val ihdr = pngChunk("IHDR", ByteArray(13) { 1 })
        val rest = pngChunk("tRNS", ByteArray(1)) + pngChunk("IDAT", ByteArray(20) { 7 }) + pngChunk("IEND", ByteArray(0))
        val extra = listOf("caBX", "iTXt", "pHYs", "zzZz").fold(ByteArray(0)) { all, t -> all + pngChunk(t, ByteArray(9) { 9 }) }
        assertArrayEquals(pngSig + ihdr + rest, MetaStrip.strip(pngSig + ihdr + extra + rest + extra, "image/png"))

        val img = webpChunk("VP8 ", ByteArray(12) { 5 })
        assertArrayEquals(riff(img), MetaStrip.strip(riff(webpChunk("C2PA", ByteArray(7)), img, webpChunk("zzzz", ByteArray(2))), "image/webp"))

        // Dentro de cada imagem de uma animacao tambem ha blocos.
        val at = ByteArray(16) { 2 }
        val frame = webpChunk("ANMF", at + webpChunk("ALPH", ByteArray(3)) + webpChunk("EXIF", ByteArray(4)) + img)
        val clean = webpChunk("ANMF", at + webpChunk("ALPH", ByteArray(3)) + img)
        assertArrayEquals(riff(clean, clean), MetaStrip.strip(riff(frame, frame), "image/webp"))
        assertNull(MetaStrip.strip(riff(webpChunk("ANMF", at + "VP8 ".toByteArray() + le32(99))), "image/webp"))
    }

    @Test
    fun perfilDeCorSoObrigaAGravarOutraVezNasParadas() {
        val profile = pngChunk("iCCP", ByteArray(30))
        val png = { extra: ByteArray -> pngSig + pngChunk("IHDR", ByteArray(13)) + extra + pngChunk("IDAT", ByteArray(4)) + pngChunk("IEND", ByteArray(0)) }
        assertTrue(MetaStrip.needsReencode(png(profile), "image/png"))
        assertFalse(MetaStrip.needsReencode(png(ByteArray(0)), "image/png"))
        assertFalse(MetaStrip.needsReencode(png(profile + pngChunk("acTL", ByteArray(8))), "image/png"))
        val icc = webpChunk("ICCP", ByteArray(8))
        assertTrue(MetaStrip.needsReencode(riff(webpChunk("VP8X", ByteArray(10)), icc), "image/webp"))
        assertFalse(MetaStrip.needsReencode(riff(icc, webpChunk("ANIM", ByteArray(6))), "image/webp"))
        assertFalse(MetaStrip.needsReencode(ByteArray(3), "image/png"))
        // Na animada o perfil sai, e a marca dele tambem.
        val out = MetaStrip.strip(riff(webpChunk("VP8X", ByteArray(10).also { it[0] = 0x3E }), icc, webpChunk("ANIM", ByteArray(6))), "image/webp")!!
        assertArrayEquals(riff(webpChunk("VP8X", ByteArray(10).also { it[0] = 0x12 }), webpChunk("ANIM", ByteArray(6))), out)
    }

    private fun blocks(vararg data: ByteArray) = data.fold(ByteArray(0)) { all, d -> all + d.size.toByte() + d } + 0
    private fun gifExt(label: Int, vararg data: ByteArray) = byteArrayOf(0x21, label.toByte()) + blocks(*data)

    /** Cabecalho com uma tabela de duas cores. */
    private val gifHead = "GIF89a".toByteArray() + byteArrayOf(1, 0, 1, 0, 0x80.toByte(), 0, 0) + ByteArray(6) { 4 }
    private val gifTime = gifExt(0xF9, byteArrayOf(0, 10, 0, 0))
    private val gifImage = byteArrayOf(0x2C, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2) + blocks(byteArrayOf(0x4C, 1))
    private val gifEnd = byteArrayOf(0x3B)

    @Test
    fun gifFicaSoComAsImagensEOsTempos() {
        val loop = gifExt(0xFF, "NETSCAPE2.0".toByteArray(), byteArrayOf(1, 0, 0))
        val extra = gifExt(0xFE, "feito por alguem".toByteArray()) + gifExt(0xFF, "XMP DataXMP".toByteArray(), ByteArray(200) { 'x'.code.toByte() }) +
            gifExt(0xFF, "ICCRGBG1012".toByteArray(), ByteArray(40))
        val out = MetaStrip.strip(gifHead + extra + loop + gifTime + gifImage + extra + gifTime + gifImage + gifEnd + "lixo".toByteArray(), "image/gif")
        assertArrayEquals(gifHead + loop + gifTime + gifImage + gifTime + gifImage + gifEnd, out)
    }

    @Test
    fun gifCortadoAMeioServeSeTiverUmaImagem() {
        val whole = gifHead + gifTime + gifImage
        assertArrayEquals(whole + gifEnd, MetaStrip.strip(whole, "image/gif"))
        assertArrayEquals(whole + gifEnd, MetaStrip.strip(whole + gifImage.copyOf(gifImage.size - 3), "image/gif"))
        assertNull(MetaStrip.strip(gifHead + gifTime + gifImage.copyOf(12), "image/gif"))
        assertNull(MetaStrip.strip(gifHead.copyOf(15), "image/gif"))
        assertNull(MetaStrip.strip("GIF".toByteArray(), "image/gif"))
        for (cut in 0 until whole.size) MetaStrip.strip(whole.copyOf(cut), "image/gif")   // nunca rebenta
    }
}
