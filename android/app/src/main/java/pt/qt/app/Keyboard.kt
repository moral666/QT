package pt.qt.app

import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import androidx.compose.runtime.Composable
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.platform.InterceptPlatformTextInput
import androidx.compose.ui.platform.PlatformTextInputInterceptor
import androidx.compose.ui.platform.PlatformTextInputMethodRequest
import androidx.core.view.inputmethod.EditorInfoCompat

/** O pedido de um campo de texto ao teclado, com a marca "nao aprender com isto". */
private class NoLearning(private val field: PlatformTextInputMethodRequest) : PlatformTextInputMethodRequest {
    override fun createInputConnection(outAttributes: EditorInfo): InputConnection =
        field.createInputConnection(outAttributes).also {
            outAttributes.imeOptions = outAttributes.imeOptions or EditorInfoCompat.IME_FLAG_NO_PERSONALIZED_LEARNING
        }
}

@OptIn(ExperimentalComposeUiApi::class)
private val noLearning = PlatformTextInputInterceptor { request, session -> session.startInputMethod(NoLearning(request)) }

/**
 * Pede ao teclado que nao aprenda com o que se escreve na app: as palavras das conversas nao ficam no
 * dicionario dele nem aparecem como sugestoes noutras apps. E o modo anonimo do Gboard; cada teclado
 * decide se respeita o pedido. Vale para todos os campos de texto em [content], incluindo os das janelas.
 * Antes do Android 8 nao faz nada.
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun PrivateKeyboard(content: @Composable () -> Unit) = InterceptPlatformTextInput(noLearning, content)
