package pt.qt.app

import android.content.Context
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.ImageDecoder
import android.graphics.Matrix
import android.net.Uri
import android.os.Build
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.compositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.exifinterface.media.ExifInterface
import java.io.ByteArrayInputStream
import java.io.IOException
import java.nio.ByteBuffer
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt

/** Fotos de perfil ja decifradas e prontas a mostrar, por contactId (os Avatar leem daqui). */
val LocalPhotos = compositionLocalOf<Map<String, ImageBitmap>> { emptyMap() }

class PhotoTooBigException : Exception("foto maior que 20 MB")

/**
 * Foto de perfil: a original pode ter ate 20 MB (as fotos da camara passam muitas vezes dos
 * 3 MB do limite antigo); vai para os contactos um quadrado pequeno em WebP que caiba no
 * limite do Rust (`MAX_PHOTO_BYTES`, 9 973 bytes desde a 0.9.11), dentro de um envelope do
 * tamanho normal. Tudo em memoria: nada em claro no disco.
 */
object ProfilePhoto {
    const val MAX_INPUT_BYTES = 20 * 1024 * 1024
    /**
     * Com folga em relacao ao Rust. Ate a 0.9.10 era 10 000: uma foto reduzida entre 9 974 e
     * 10 000 bytes nao cabia na mensagem (mais 27 bytes de cabecalho) e era recusada.
     */
    private const val MAX_OUT_BYTES = 9_900
    /** Fotos recebidas maiores do que isto nao se mostram (defesa contra imagens estranhas). */
    private const val MAX_SHOWN_SIDE = 1024
    /** Lado minimo depois de reduzir uma foto recebida maior do que as da app. */
    private const val DECODE_SIDE = 256

    /** Le a foto escolhida (ate 20 MB), corta ao centro em quadrado e comprime. */
    fun prepare(ctx: Context, uri: Uri): ByteArray {
        val raw = readLimited(ctx, uri)
        val bmp = decodeSquare(raw, 512)
        try {
            for (side in intArrayOf(256, 224, 192, 160, 128)) {
                val s = if (bmp.width == side) bmp else Bitmap.createScaledBitmap(bmp, side, side, true)
                try {
                    for (q in intArrayOf(80, 70, 60, 50, 40, 30)) {
                        val out = java.io.ByteArrayOutputStream()
                        s.compress(webp(), q, out)
                        if (out.size() <= MAX_OUT_BYTES) return out.toByteArray()
                    }
                } finally {
                    if (s !== bmp) s.recycle()
                }
            }
        } finally {
            bmp.recycle()
        }
        throw IOException("nao foi possivel reduzir a foto")
    }

    /** Foto recebida (bytes do Rust) para mostrar; null se nao for uma imagem aceitavel. */
    fun decode(bytes: ByteArray): ImageBitmap? = runCatching {
        val o = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, o)
        if (o.outWidth <= 0 || o.outHeight <= 0 || max(o.outWidth, o.outHeight) > MAX_SHOWN_SIDE) return null
        // As fotos da app tem 256 px; uma maior (ate 1024) e reduzida ao descodificar (0.9.12):
        // ocupa ate 16 vezes menos memoria e no ecra (ate 160 dp) fica igual.
        var sample = 1
        while (min(o.outWidth, o.outHeight) / (sample * 2) >= DECODE_SIDE) sample *= 2
        BitmapFactory.decodeByteArray(bytes, 0, bytes.size, BitmapFactory.Options().apply { inSampleSize = sample })
            ?.asImageBitmap()
    }.getOrNull()

    @Suppress("DEPRECATION")
    private fun webp(): Bitmap.CompressFormat =
        if (Build.VERSION.SDK_INT >= 30) Bitmap.CompressFormat.WEBP_LOSSY else Bitmap.CompressFormat.WEBP

    private fun readLimited(ctx: Context, uri: Uri): ByteArray {
        val input = ctx.contentResolver.openInputStream(uri) ?: throw IOException("foto ilegivel")
        input.use { s ->
            val out = java.io.ByteArrayOutputStream()
            val buf = ByteArray(64 * 1024)
            while (true) {
                val n = s.read(buf)
                if (n < 0) break
                out.write(buf, 0, n)
                if (out.size() > MAX_INPUT_BYTES) throw PhotoTooBigException()
            }
            return out.toByteArray()
        }
    }

    /** Descodifica (com a rotacao da camara) e corta ao centro num quadrado de `side`. */
    private fun decodeSquare(raw: ByteArray, side: Int): Bitmap {
        val full: Bitmap = if (Build.VERSION.SDK_INT >= 28) {
            ImageDecoder.decodeBitmap(ImageDecoder.createSource(ByteBuffer.wrap(raw))) { dec, info, _ ->
                dec.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
                val w = info.size.width
                val h = info.size.height
                val scale = min(1f, side.toFloat() / min(w, h))
                if (scale < 1f) dec.setTargetSize(max(1, (w * scale).roundToInt()), max(1, (h * scale).roundToInt()))
            }
        } else {
            decodeLegacy(raw, side)
        }
        val crop = min(full.width, full.height)
        val sq = Bitmap.createBitmap(full, (full.width - crop) / 2, (full.height - crop) / 2, crop, crop)
        if (sq !== full) full.recycle()
        val out = if (crop == side) sq else Bitmap.createScaledBitmap(sq, side, side, true)
        if (out !== sq) sq.recycle()
        return out
    }

    private fun decodeLegacy(raw: ByteArray, side: Int): Bitmap {
        val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
        BitmapFactory.decodeByteArray(raw, 0, raw.size, bounds)
        var sample = 1
        while (min(bounds.outWidth, bounds.outHeight) / (sample * 2) >= side) sample *= 2
        val bmp = BitmapFactory.decodeByteArray(raw, 0, raw.size, BitmapFactory.Options().apply { inSampleSize = sample })
            ?: throw IOException("foto ilegivel")
        val orientation = runCatching {
            ExifInterface(ByteArrayInputStream(raw)).getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL)
        }.getOrDefault(ExifInterface.ORIENTATION_NORMAL)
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
}

/** "Daqui a 2 d e 5 h" / "daqui a 3 h" / "daqui a menos de 1 h". */
fun waitText(ms: Long): String {
    val h = (ms + 3_599_999) / 3_600_000
    return when {
        h <= 1 -> s(R.string.t_daqui_a_menos_de_1_h)
        h < 24 -> s(R.string.t_daqui_a_h, h)
        h % 24 == 0L -> s(R.string.t_daqui_a_d, h / 24)
        else -> s(R.string.t_daqui_a_d_e_h, h / 24, h % 24)
    }
}

/**
 * Menu "Foto de perfil": ver, escolher (de 72 em 72 h) ou tirar a foto. Desde a 0.9.11 a foto
 * escolhida aparece primeiro ja cortada, com o aviso das 72 h, e so fica com "Aplicar".
 */
@Composable
fun ProfilePhotoDialog(
    ui: UiState,
    onPick: (Uri) -> Unit,
    onApply: () -> Unit,
    onCancelPreview: () -> Unit,
    onRemove: () -> Unit,
    onDismiss: () -> Unit,
) {
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.PickVisualMedia()) { uri ->
        if (uri != null) onPick(uri)
    }
    val preview = ui.photoPreview
    if (preview != null) {
        AlertDialog(
            onDismissRequest = onCancelPreview,
            title = { Text(s(R.string.t_foto_de_perfil)) },
            text = {
                Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Image(preview, contentDescription = s(R.string.t_a_tua_foto), modifier = Modifier.size(160.dp).clip(CircleShape), contentScale = ContentScale.Crop)
                    Text(s(R.string.photo_preview_note), style = MaterialTheme.typography.bodySmall, textAlign = TextAlign.Center)
                }
            },
            confirmButton = { TextButton(onClick = onApply) { Text(s(R.string.t_aplicar)) } },
            dismissButton = { TextButton(onClick = onCancelPreview) { Text(s(R.string.t_cancelar)) } },
        )
        return
    }
    val canChange = ui.photoNextChangeMs <= 0L
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(s(R.string.t_foto_de_perfil)) },
        text = {
            Column(Modifier.fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, verticalArrangement = Arrangement.spacedBy(12.dp)) {
                val mine = ui.myPhoto
                if (mine != null) {
                    Image(mine, contentDescription = s(R.string.t_a_tua_foto), modifier = Modifier.size(140.dp).clip(CircleShape), contentScale = ContentScale.Crop)
                } else {
                    Avatar("Eu", "eu", sizeDp = 140)
                }
                Text(
                    s(R.string.t_so_os_teus_contactos_a_veem),
                    style = MaterialTheme.typography.bodySmall, textAlign = TextAlign.Center,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                // Quem tem medalha aparece na Comunidade, com a foto (1.2.0).
                if (Badges.inCommunity(ui.myBadge)) {
                    Text(
                        s(R.string.photo_community_note),
                        style = MaterialTheme.typography.bodySmall, textAlign = TextAlign.Center,
                    )
                }
                if (!canChange) {
                    Text(
                        s(R.string.t_proxima_mudanca, waitText(ui.photoNextChangeMs)),
                        style = MaterialTheme.typography.bodySmall, textAlign = TextAlign.Center,
                    )
                }
            }
        },
        confirmButton = {
            Row {
                if (ui.myPhoto != null) TextButton(onClick = onRemove) { Text(s(R.string.t_tirar)) }
                TextButton(
                    enabled = canChange,
                    onClick = {
                        AutoLockPause.active = true   // escolher a foto nao conta como sair da app
                        pick.launch(PickVisualMediaRequest(ActivityResultContracts.PickVisualMedia.ImageOnly))
                    },
                ) { Text(s(R.string.t_escolher_foto)) }
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(s(R.string.t_fechar)) } },
    )
}
