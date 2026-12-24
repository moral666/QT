package pt.qt.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.net.Uri
import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import androidx.exifinterface.media.ExifInterface
import coil.ImageLoader
import coil.compose.AsyncImage
import coil.decode.GifDecoder
import coil.decode.ImageDecoderDecoder
import coil.request.ImageRequest
import uniffi.qt_ffi.AttachmentInfo
import uniffi.qt_ffi.AttachmentState
import uniffi.qt_ffi.ChatMessage
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import java.io.File
import java.io.IOException
import kotlin.math.max
import kotlin.math.roundToInt

// ======================================================================= preparar

/**
 * Tira os metadados de um PNG ou WebP sem voltar a gravar a imagem (fica igual, com a
 * transparencia e a animacao). PNG: sem os blocos de texto, EXIF e data (tEXt, zTXt, iTXt,
 * eXIf, tIME). WebP: sem os blocos EXIF e XMP. `null` se o ficheiro estiver mal formado.
 * Igual a `MetaStrip` do iPhone.
 */
object MetaStrip {
    private val PNG_DROP = setOf("tEXt", "zTXt", "iTXt", "eXIf", "tIME")
    private val WEBP_DROP = setOf("EXIF", "XMP ")

    fun strip(b: ByteArray, mime: String): ByteArray? = try {
        when (mime) {
            "image/png" -> png(b)
            "image/webp" -> webp(b)
            else -> b
        }
    } catch (e: IndexOutOfBoundsException) {
        null
    }

    private fun be32(b: ByteArray, i: Int) =
        ((b[i].toLong() and 0xFF) shl 24) or ((b[i + 1].toLong() and 0xFF) shl 16) or
            ((b[i + 2].toLong() and 0xFF) shl 8) or (b[i + 3].toLong() and 0xFF)

    private fun le32(b: ByteArray, i: Int) =
        (b[i].toLong() and 0xFF) or ((b[i + 1].toLong() and 0xFF) shl 8) or
            ((b[i + 2].toLong() and 0xFF) shl 16) or ((b[i + 3].toLong() and 0xFF) shl 24)

    private fun png(b: ByteArray): ByteArray? {
        if (b.size < 8) return null
        val out = java.io.ByteArrayOutputStream(b.size)
        out.write(b, 0, 8)
        var i = 8
        while (i + 12 <= b.size) {
            val len = be32(b, i)
            val total = 12L + len
            if (len < 0 || i + total > b.size) return null
            val type = String(b, i + 4, 4, Charsets.ISO_8859_1)
            if (type !in PNG_DROP) out.write(b, i, total.toInt())
            i += total.toInt()
            if (type == "IEND") return out.toByteArray()
        }
        return null
    }

    private fun webp(b: ByteArray): ByteArray? {
        if (b.size < 12) return null
        val body = java.io.ByteArrayOutputStream(b.size)
        var i = 12
        while (i + 8 <= b.size) {
            val type = String(b, i, 4, Charsets.ISO_8859_1)
            val len = le32(b, i + 4)
            val total = 8L + len + (len and 1L)
            if (i + 8 + len > b.size) return null
            val end = minOf(b.size.toLong(), i + total).toInt()
            if (type !in WEBP_DROP) {
                val chunk = b.copyOfRange(i, end)
                // VP8X: tira as marcas "tem EXIF" (0x08) e "tem XMP" (0x04).
                if (type == "VP8X" && chunk.size > 8) chunk[8] = (chunk[8].toInt() and 0x08.inv() and 0x04.inv()).toByte()
                body.write(chunk)
            }
            i = end
        }
        val payload = body.toByteArray()
        val size = payload.size + 4
        val out = java.io.ByteArrayOutputStream(payload.size + 12)
        out.write("RIFF".toByteArray(Charsets.ISO_8859_1))
        out.write(byteArrayOf(size.toByte(), (size shr 8).toByte(), (size shr 16).toByte(), (size shr 24).toByte()))
        out.write("WEBP".toByteArray(Charsets.ISO_8859_1))
        out.write(payload)
        return out.toByteArray()
    }
}

class ImageTooBigException : Exception("imagem maior que 25 MB")

/** Ficheiro temporario pronto a cifrar pelo Rust (apagar depois de `attachmentCreate`). */
data class PreparedImage(val file: File, val mime: String, val width: Int, val height: Int)

/**
 * Prepara uma imagem para enviar, tudo no telemovel:
 *  - GIF: vai como esta (para continuar animado);
 *  - fotos: reduzidas para 1600 px no lado maior e JPEG 80 (~300 KB), ou, com
 *    "qualidade original", ate 4096 px e JPEG 92;
 *  - PNG/WebP do teclado (autocolantes) ou em qualidade original: a mesma imagem, sem os
 *    metadados ([MetaStrip], desde a 0.9.23; antes iam tal como estavam).
 * Voltar a gravar a foto apaga os metadados (incluindo a localizacao GPS).
 */
object ImagePrep {
    const val MAX_BYTES = 25L * 1024 * 1024
    private const val COMPRESSED_SIDE = 1600
    private const val ORIGINAL_SIDE = 4096

    fun prepare(ctx: Context, uri: Uri, original: Boolean, keepAsIs: Boolean): PreparedImage {
        val mime = sniffMime(ctx, uri) ?: throw IOException("nao e uma imagem")
        val asIs = mime == "image/gif" || ((original || keepAsIs) && (mime == "image/png" || mime == "image/webp"))
        val out = File(ctx.cacheDir, "envio").apply { mkdirs() }.let { File.createTempFile("img", ".tmp", it) }
        try {
            if (asIs) {
                copyLimited(ctx, uri, out)
                // Data, aparelho e as vezes a localizacao: fora (a imagem fica igual, bit a bit).
                if (mime != "image/gif") {
                    val clean = MetaStrip.strip(out.readBytes(), mime) ?: throw IOException("imagem invalida")
                    out.writeBytes(clean)
                }
                val o = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeFile(out.path, o)
                return PreparedImage(out, mime, max(o.outWidth, 1), max(o.outHeight, 1))
            }
            val bmp = decodeScaled(ctx, uri, if (original) ORIGINAL_SIDE else COMPRESSED_SIDE)
            try {
                out.outputStream().use { s -> bmp.compress(Bitmap.CompressFormat.JPEG, if (original) 92 else 80, s) }
                if (out.length() > MAX_BYTES) throw ImageTooBigException()
                return PreparedImage(out, "image/jpeg", bmp.width, bmp.height)
            } finally {
                bmp.recycle()
            }
        } catch (e: Exception) {
            out.delete()
            throw e
        }
    }

    /** Copia o que o teclado mandou (ja aberto, enquanto a permissao de leitura e valida). Fecha `input`. */
    fun copyToCache(ctx: Context, input: java.io.InputStream): File? = input.use { inp ->
        try {
            val out = File(ctx.cacheDir, "envio").apply { mkdirs() }.let { File.createTempFile("kbd", ".tmp", it) }
            try {
                copyStreamLimited(inp, out)
                out
            } catch (e: Exception) {
                out.delete()
                null
            }
        } catch (e: Exception) {
            null
        }
    }

    /**
     * Ficheiros temporarios em claro que ficaram de uma vez anterior (a app fechou ou foi
     * morta a meio): imagens e ficheiros a preparar para envio e gravacoes de voz.
     * Chamado no arranque, antes de haver qualquer gravacao ou envio a decorrer.
     */
    fun cleanCache(ctx: Context) {
        for (dir in listOf("envio", "voz")) {
            File(ctx.cacheDir, dir).listFiles()?.forEach { it.delete() }
        }
        cleanAnimated(ctx.cacheDir)
    }

    /**
     * Copias temporarias das imagens animadas: no Android 9 e 10, a biblioteca que as mostra (Coil)
     * escreve-as na cache enquanto as abre e, se a app morrer a meio, ficam la. Chamado no arranque
     * e ao bloquear a app (1.2.0).
     */
    fun cleanAnimated(cacheDir: File) {
        cacheDir.listFiles()?.forEach { if (it.isFile && it.name.startsWith("tmp") && it.name.endsWith(".tmp")) it.delete() }
    }

    private fun copyLimited(ctx: Context, uri: Uri, out: File) {
        val input = ctx.contentResolver.openInputStream(uri) ?: throw IOException("sem acesso")
        input.use { copyStreamLimited(it, out) }
    }

    private fun copyStreamLimited(inp: java.io.InputStream, out: File) {
        run {
            out.outputStream().use { o ->
                val buf = ByteArray(64 * 1024)
                var total = 0L
                while (true) {
                    val n = inp.read(buf)
                    if (n < 0) break
                    total += n
                    if (total > MAX_BYTES) throw ImageTooBigException()
                    o.write(buf, 0, n)
                }
            }
        }
    }

    /** O tipo verdadeiro, pelos primeiros bytes (nao pela extensao nem pelo que a app de origem diz). */
    fun sniffMime(ctx: Context, uri: Uri): String? {
        val h = ByteArray(16)
        val n = ctx.contentResolver.openInputStream(uri)?.use { it.read(h) } ?: return null
        if (n < 12) return null
        fun at(i: Int, s: String) = s.indices.all { h[i + it] == s[it].code.toByte() }
        return when {
            at(0, "GIF87a") || at(0, "GIF89a") -> "image/gif"
            h[0] == 0x89.toByte() && at(1, "PNG") -> "image/png"
            h[0] == 0xFF.toByte() && h[1] == 0xD8.toByte() && h[2] == 0xFF.toByte() -> "image/jpeg"
            at(0, "RIFF") && at(8, "WEBP") -> "image/webp"
            at(4, "ftyp") -> "image/heic"   // HEIC/HEIF/AVIF: convertido para JPEG
            else -> null
        }
    }

    private fun decodeScaled(ctx: Context, uri: Uri, maxSide: Int): Bitmap {
        val decoded: Bitmap = if (Build.VERSION.SDK_INT >= 28) {
            // O ImageDecoder ja aplica a rotacao da camara (EXIF) e reduz enquanto le.
            ImageDecoder.decodeBitmap(ImageDecoder.createSource(ctx.contentResolver, uri)) { dec, info, _ ->
                dec.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                val w = info.size.width
                val h = info.size.height
                val scale = minOf(1f, maxSide.toFloat() / max(w, h))
                if (scale < 1f) dec.setTargetSize(max(1, (w * scale).roundToInt()), max(1, (h * scale).roundToInt()))
            }
        } else {
            decodeLegacy(ctx, uri, maxSide)
        }
        val scaled = fit(decoded, maxSide)
        // JPEG nao tem transparencia: fundo branco em vez de preto.
        if (!scaled.hasAlpha()) return scaled
        val flat = Bitmap.createBitmap(scaled.width, scaled.height, Bitmap.Config.ARGB_8888)
        Canvas(flat).apply { drawColor(android.graphics.Color.WHITE); drawBitmap(scaled, 0f, 0f, null) }
        scaled.recycle()
        return flat
    }

    private fun decodeLegacy(ctx: Context, uri: Uri, maxSide: Int): Bitmap {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        ctx.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, bounds) }
        var sample = 1
        while (max(bounds.outWidth, bounds.outHeight) / (sample * 2) >= maxSide) sample *= 2
        val opts = BitmapFactory.Options().apply { inSampleSize = sample }
        val bmp = ctx.contentResolver.openInputStream(uri)?.use { BitmapFactory.decodeStream(it, null, opts) }
            ?: throw IOException("imagem ilegivel")
        val orientation = ctx.contentResolver.openInputStream(uri)?.use {
            ExifInterface(it).getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)
        } ?: ExifInterface.ORIENTATION_NORMAL
        val degrees = when (orientation) {
            ExifInterface.ORIENTATION_ROTATE_90 -> 90f
            ExifInterface.ORIENTATION_ROTATE_180 -> 180f
            ExifInterface.ORIENTATION_ROTATE_270 -> 270f
            else -> 0f
        }
        if (degrees == 0f) return bmp
        val rotated = Bitmap.createBitmap(bmp, 0, 0, bmp.width, bmp.height, Matrix().apply { postRotate(degrees) }, true)
        if (rotated !== bmp) bmp.recycle()
        return rotated
    }

    private fun fit(bmp: Bitmap, maxSide: Int): Bitmap {
        val side = max(bmp.width, bmp.height)
        if (side <= maxSide) return bmp
        val s = maxSide.toFloat() / side
        val out = Bitmap.createScaledBitmap(bmp, max(1, (bmp.width * s).roundToInt()), max(1, (bmp.height * s).roundToInt()), true)
        if (out !== bmp) bmp.recycle()
        return out
    }
}

// ================================================================== mostrar

/**
 * Carregador de imagens (Coil) so para os anexos: sem cache em disco (as imagens
 * em claro nunca sao escritas), GIFs animados. A cache em memoria e limpa ao
 * bloquear a app.
 */
object SealerImages {
    @Volatile private var loader: ImageLoader? = null

    fun loader(ctx: Context): ImageLoader = loader ?: synchronized(this) {
        loader ?: ImageLoader.Builder(ctx.applicationContext)
            .components {
                if (Build.VERSION.SDK_INT >= 28) add(ImageDecoderDecoder.Factory()) else add(GifDecoder.Factory())
            }
            .diskCache(null)
            .crossfade(true)
            .build()
            .also { loader = it }
    }

    fun clearMemory() {
        loader?.memoryCache?.clear()
    }
}

/**
 * Anexos decifrados em memoria (imagens, GIFs e voz), partilhados pela bolha e pelo ecra
 * inteiro, para nao decifrar o mesmo ficheiro de cada vez que aparece no ecra. Limite total
 * de [MAX_BYTES]: quando passa, saem os usados ha mais tempo. Os ficheiros (PDF...) nunca
 * entram aqui. [clear] poe tudo a zeros (ao bloquear a app ou fechar a sessao).
 */
object AttachmentCache {
    const val MAX_BYTES = 40L * 1024 * 1024
    private val map = LinkedHashMap<String, ByteArray>(16, 0.75f, true)   // por ordem de uso
    private var total = 0L

    private fun key(conv: String, id: String) = "$conv/$id"

    @Synchronized
    fun get(conv: String, id: String): ByteArray? = map[key(conv, id)]

    @Synchronized
    fun put(conv: String, id: String, bytes: ByteArray) {
        if (bytes.size > MAX_BYTES) return
        val k = key(conv, id)
        map.remove(k)?.let { total -= it.size }
        map[k] = bytes
        total += bytes.size
        val it = map.entries.iterator()
        while (total > MAX_BYTES && it.hasNext()) {
            val e = it.next()
            if (e.key == k) continue
            total -= e.value.size
            it.remove()
        }
    }

    @Synchronized
    fun clear() {
        for (b in map.values) b.fill(0)
        map.clear()
        total = 0
    }
}

/** Imagens e GIFs maiores que isto nao abrem sozinhos na conversa: so ao tocar (ecra inteiro). */
const val AUTO_LOAD_MAX_BYTES = 8L * 1024 * 1024

/** A imagem decifrada (so em memoria) para `m`, ou null enquanto carrega/se falhar. */
@Composable
fun rememberAttachmentBytes(m: ChatMessage, ready: Boolean, load: suspend (String, String) -> ByteArray?): ByteArray? {
    val bytes by produceState<ByteArray?>(null, m.messageId, ready) {
        value = if (ready) load(m.contactId, m.messageId) else null
    }
    return bytes
}

/**
 * Dimensoes de uma imagem recebida, vistas antes de a abrir (1.2.0): uma com poucos KB pode ter
 * dezenas de milhares de pixeis de lado e gastar centenas de MB. As normais seguem como estao; as
 * extremas abrem ja reduzidas para [MAX_SIDE] (e, se forem animadas, paradas).
 */
object ImageLimits {
    const val MAX_SIDE = 4096

    /** De quantos em quantos pixeis ler (potencia de 2); 1 = a imagem inteira. */
    fun sample(width: Int, height: Int): Int {
        var s = 1
        while (max(width, height) / s > MAX_SIDE) s *= 2
        return s
    }

    /** O que mostrar: os bytes, a imagem ja reduzida, ou `null` se nao for uma imagem. */
    fun safe(bytes: ByteArray): Any? {
        val o = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, o)
        if (o.outWidth <= 0 || o.outHeight <= 0) return null
        val s = sample(o.outWidth, o.outHeight)
        if (s == 1) return bytes
        return BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = s })
    }
}

@Composable
fun AttachmentImage(bytes: ByteArray, key: String, modifier: Modifier, contentScale: ContentScale) {
    val ctx = LocalContext.current
    val data by produceState<Any?>(null, key, bytes) {
        value = withContext(Dispatchers.Default) { runCatching { ImageLimits.safe(bytes) }.getOrNull() }
    }
    val shown = data ?: return
    val request = remember(key, shown) {
        ImageRequest.Builder(ctx).data(shown).memoryCacheKey("att:$key").build()
    }
    AsyncImage(
        model = request,
        contentDescription = s(R.string.t_imagem),
        imageLoader = SealerImages.loader(ctx),
        modifier = modifier,
        contentScale = contentScale,
    )
}

/** Conteudo de uma bolha com anexo: a imagem (ou voz, ou ficheiro), ou o estado da descarga. */
@OptIn(androidx.compose.foundation.ExperimentalFoundationApi::class)
@Composable
fun AttachmentContent(
    m: ChatMessage,
    att: AttachmentInfo,
    progress: Float?,
    load: suspend (String, String) -> ByteArray?,
    onOpen: () -> Unit,
    onLongPress: () -> Unit = {},
) {
    // Ficheiros (PDF, documentos...): nunca mostrados aqui, so abertos ou guardados a pedido.
    if (att.fileName != null) {
        FileContent(m, att, progress, onOpen, onLongPress)
        return
    }
    if (att.mime == VOICE_MIME) {
        VoiceContent(m, att, progress, load, onLongPress)
        return
    }
    val ready = m.outgoing || att.state == AttachmentState.READY
    // Grande demais para abrir sozinha (memoria): mostra o tamanho e abre ao tocar.
    val big = att.size.toLong() > AUTO_LOAD_MAX_BYTES
    val bytes = rememberAttachmentBytes(m, ready && !big, load)
    // Proporcao da imagem, limitada para nao haver bolhas gigantes nem tiras finas.
    val ratio = if (att.width > 0u && att.height > 0u) (att.width.toFloat() / att.height.toFloat()).coerceIn(0.5f, 2f) else 1f
    val w = 240.dp
    Box(
        Modifier.width(w).height(w / ratio).clip(RoundedCornerShape(12.dp))
            .background(Color.Black.copy(alpha = 0.08f))
            .combinedClickable(onClick = { if (bytes != null || (big && ready)) onOpen() }, onLongClick = onLongPress),
        contentAlignment = Alignment.Center,
    ) {
        if (bytes != null) {
            AttachmentImage(bytes, m.messageId, Modifier.fillMaxSize(), ContentScale.Crop)
        } else if (big && ready) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text(if (att.mime == "image/gif") "GIF" else s(R.string.t_foto), fontSize = 15.sp, color = MaterialTheme.colorScheme.onSurface)
                Text(formatSize(att.size.toLong()), fontSize = 13.sp, color = MaterialTheme.colorScheme.onSurfaceVariant)
                Text(s(R.string.t_toca_para_ver), fontSize = 13.sp, color = MaterialTheme.colorScheme.primary)
            }
        }
        val busy = att.state == AttachmentState.UPLOADING || att.state == AttachmentState.DOWNLOADING
        if (busy) {
            Box(Modifier.size(56.dp).clip(RoundedCornerShape(28.dp)).background(Color.Black.copy(alpha = 0.45f)), contentAlignment = Alignment.Center) {
                if (progress != null && progress > 0f) {
                    CircularProgressIndicator(progress = { progress }, color = Color.White, modifier = Modifier.size(40.dp))
                } else {
                    CircularProgressIndicator(color = Color.White, modifier = Modifier.size(40.dp))
                }
            }
        }
        val problem = when (att.state) {
            AttachmentState.EXPIRED -> s(R.string.t_a_imagem_ja_nao_esta_disponivel)
            AttachmentState.FAILED -> if (m.outgoing) s(R.string.t_nao_foi_possivel_enviar) else s(R.string.t_nao_foi_possivel_receber_a_imagem)
            else -> null
        }
        if (problem != null) {
            Text(
                problem,
                Modifier.align(if (bytes != null) Alignment.BottomCenter else Alignment.Center).fillMaxWidth()
                    .background(Color.Black.copy(alpha = 0.55f)).padding(8.dp),
                color = Color.White, fontSize = 13.sp, textAlign = TextAlign.Center,
            )
        }
    }
}

/** Imagem em ecra inteiro (toque para fechar). */
@Composable
fun AttachmentViewer(m: ChatMessage, load: suspend (String, String) -> ByteArray?, onDismiss: () -> Unit) {
    Dialog(onDismissRequest = onDismiss, properties = DialogProperties(usePlatformDefaultWidth = false)) {
        val bytes = rememberAttachmentBytes(m, true, load)
        Box(
            Modifier.fillMaxSize().background(Color.Black).clickable(onClick = onDismiss),
            contentAlignment = Alignment.Center,
        ) {
            if (bytes != null) {
                AttachmentImage(bytes, m.messageId + ":full", Modifier.fillMaxSize(), ContentScale.Fit)
            } else {
                CircularProgressIndicator(color = Color.White)
            }
        }
    }
}

/** Pre-visualizacao antes de enviar, com a opcao de qualidade original. */
@Composable
fun SendImageDialog(uri: Uri, onSend: (original: Boolean) -> Unit, onDismiss: () -> Unit) {
    val ctx = LocalContext.current
    var original by rememberSaveable { mutableStateOf(false) }
    val isGif = remember(uri) { runCatching { ImagePrep.sniffMime(ctx, uri) == "image/gif" }.getOrDefault(false) }
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(if (isGif) s(R.string.t_enviar_gif) else s(R.string.t_enviar_imagem)) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                AsyncImage(
                    model = uri,
                    contentDescription = s(R.string.t_pre_visualizacao),
                    imageLoader = SealerImages.loader(ctx),
                    modifier = Modifier.fillMaxWidth().heightIn(max = 320.dp).clip(RoundedCornerShape(12.dp)),
                    contentScale = ContentScale.Fit,
                )
                if (!isGif) {
                    Row(
                        Modifier.fillMaxWidth().clickable { original = !original },
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Checkbox(checked = original, onCheckedChange = { original = it })
                        Column {
                            Text(s(R.string.t_qualidade_original), style = MaterialTheme.typography.bodyMedium)
                            Text(
                                if (original) s(R.string.t_mais_nitida_mas_gasta_mais_dados) else s(R.string.t_comprimida_envia_mais_depressa_e_gasta),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
                Text(
                    s(R.string.t_cifrada_no_teu_telemovel_antes_de),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = { TextButton(onClick = { onSend(original) }) { Text(s(R.string.t_enviar)) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text(s(R.string.t_cancelar)) } },
    )
}
