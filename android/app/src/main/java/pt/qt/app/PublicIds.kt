package pt.qt.app

import android.os.SystemClock
import android.util.Log
import java.util.concurrent.ConcurrentHashMap
import kotlinx.coroutines.CancellationException
import uniffi.qt_ffi.QtClient
import uniffi.qt_ffi.QtException
import uniffi.qt_ffi.RelayResponse
import uniffi.qt_ffi.peerBundleFromRelayBytes
import uniffi.qt_ffi.relayIdOfPublicId
import uniffi.qt_ffi.relayRateLimitedReason

/** Depois de uma tentativa falhada, a mesma chave so volta a ser tentada ao fim de [waitMs]. */
class RetryLater(private val waitMs: Long) {
    private val failedAt = ConcurrentHashMap<String, Long>()

    fun ready(key: String, now: Long): Boolean = failedAt[key]?.let { now - it >= waitMs } ?: true

    fun failed(key: String, now: Long) {
        failedAt[key] = now
    }

    fun clear(key: String) {
        failedAt.remove(key)
    }
}

/**
 * Confirmar um Public ID (1.2.0): antes de enviar a alguem, ou de o denunciar, o nucleo confere com
 * as chaves publicas que estao no relay se as duas metades do ID sao da mesma conta. O ecra e o
 * segundo plano usam este.
 */
object PublicIds {
    private const val TAG = "SealerRelay"
    /** Sem as chaves no relay (ou com umas que nao servem): nova tentativa so ao fim disto. */
    private const val RETRY_MS = 5 * 60_000L
    private val later = RetryLater(RETRY_MS)

    enum class Result { OK, NOT_CONFIRMED, RATE_LIMITED }

    /** O erro do nucleo "este ID ainda nao foi confirmado" (a mensagem fica para depois). */
    fun isUnconfirmed(e: Exception): Boolean = e is QtException.InvalidInput && e.field == "public_id_unconfirmed"

    /** Pede as chaves ao relay e confirma. As falhas de rede passam para quem chama. */
    suspend fun confirm(c: QtClient, l: RelayLink, publicId: String): Result {
        val r = l.request(c.relayRequestFetchBundle(relayIdOfPublicId(publicId)))
        return when {
            r is RelayResponse.Bundle -> try {
                c.confirmPublicId(publicId, peerBundleFromRelayBytes(r.bytes))
                later.clear(publicId)
                Result.OK
            } catch (e: QtException) {
                Log.w(TAG, "ID por confirmar: ${e.safeMsg()}")
                Result.NOT_CONFIRMED
            }
            r is RelayResponse.Error && r.reason == relayRateLimitedReason() -> Result.RATE_LIMITED
            else -> Result.NOT_CONFIRMED
        }
    }

    /**
     * Antes de enviar a outbox: confirma quem falta. Quem nao deu para confirmar fica para daqui a
     * [RETRY_MS]; as mensagens dessa pessoa esperam e as dos outros seguem.
     */
    suspend fun confirmWaiting(c: QtClient, l: RelayLink, contacts: List<Contact>) {
        val ids = try {
            c.publicIdsToConfirm(contacts.map { it.publicId })
        } catch (e: QtException) {
            Log.w(TAG, "IDs por confirmar: ${e.safeMsg()}")
            return
        }
        for (pid in ids) {
            if (!later.ready(pid, SystemClock.elapsedRealtime())) continue
            val r = try {
                confirm(c, l, pid)
            } catch (e: CancellationException) {
                throw e
            } catch (e: QtException) {
                Result.NOT_CONFIRMED
            } catch (e: Exception) {
                return   // sem rede: no proximo ciclo
            }
            if (r == Result.RATE_LIMITED) return
            if (r == Result.NOT_CONFIRMED) later.failed(pid, SystemClock.elapsedRealtime())
        }
    }
}
