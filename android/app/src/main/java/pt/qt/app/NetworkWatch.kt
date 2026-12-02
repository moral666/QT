package pt.qt.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.Network

/** Decide quando uma mudanca de rede obriga a religar. Sem nada do Android, para se testar. */
class NetworkTracker<T : Any>(private var current: T?) {
    /** A rede em uso passou a ser [network]. true: e outra (ou a rede voltou), ha que religar. */
    fun available(network: T): Boolean {
        val changed = network != current
        current = network
        return changed
    }

    /** [network] deixou de existir: se voltar, conta como rede nova. */
    fun lost(network: T) {
        if (network == current) current = null
    }
}

/**
 * Avisa quando o telemovel passa a usar outra rede (Wi-Fi <-> dados moveis) ou volta a ter rede
 * (1.1.2). A ligacao ao relay fica presa a rede anterior; sem isto so o ping dava por isso.
 */
object NetworkWatch {
    /** Devolve o que e preciso chamar para parar, ou null se nao deu para vigiar. */
    fun start(ctx: Context, onNewNetwork: () -> Unit): (() -> Unit)? {
        val cm = ctx.getSystemService(ConnectivityManager::class.java) ?: return null
        return try {
            // A rede atual nao conta como mudanca: o Android anuncia-a logo ao registar.
            val tracker = NetworkTracker(cm.activeNetwork)
            val cb = object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(network: Network) {
                    if (tracker.available(network)) onNewNetwork()
                }

                override fun onLost(network: Network) = tracker.lost(network)
            }
            cm.registerDefaultNetworkCallback(cb)
            ({ runCatching { cm.unregisterNetworkCallback(cb) } })
        } catch (e: Exception) {
            null
        }
    }
}
