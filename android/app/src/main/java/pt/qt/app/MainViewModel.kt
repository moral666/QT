package pt.qt.app

import android.app.Application
import android.net.Uri
import android.os.Build
import android.os.SystemClock
import android.util.Log
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.File
import java.io.IOException
import javax.crypto.Cipher
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.currentCoroutineContext
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.withLock
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.qt_ffi.AttachmentRef
import uniffi.qt_ffi.CallAudio
import uniffi.qt_ffi.CallEndReason
import uniffi.qt_ffi.CallEvent
import uniffi.qt_ffi.VideoResponse
import uniffi.qt_ffi.AttachmentState
import uniffi.qt_ffi.ChatMessage
import uniffi.qt_ffi.ConversationSummary
import uniffi.qt_ffi.GroupInfo
import uniffi.qt_ffi.GroupInvite
import uniffi.qt_ffi.GroupMemberInput
import uniffi.qt_ffi.BatchPace
import uniffi.qt_ffi.ProofJob
import uniffi.qt_ffi.QtClient
import uniffi.qt_ffi.QtException
import uniffi.qt_ffi.ReceiveResult
import uniffi.qt_ffi.RelayDelivered
import uniffi.qt_ffi.RegistrationState
import uniffi.qt_ffi.RelayResponse
import uniffi.qt_ffi.RelayWithoutRoom
import uniffi.qt_ffi.RetryPace
import uniffi.qt_ffi.groupIdOfConversation
import uniffi.qt_ffi.peerBundleFromRelayBytes
import uniffi.qt_ffi.presenceHeartbeatMs
import uniffi.qt_ffi.relayIdOfPublicId
import uniffi.qt_ffi.relayPremiumRequiredReason
import uniffi.qt_ffi.relayBiggerProofBits
import uniffi.qt_ffi.relayElsewhereName
import uniffi.qt_ffi.relayNextToRegister
import uniffi.qt_ffi.relayNoNewAccountsReason
import uniffi.qt_ffi.relayNotRegisteredReason
import uniffi.qt_ffi.relayRateLimitedReason
import uniffi.qt_ffi.relayRecipientDeletedReason
import uniffi.qt_ffi.BackupContact

/** A prova de trabalho maior, quando ha muita gente a criar conta (1.3.0). */
enum class BigProof {
    NONE,
    /** A calcular: o ecra diz que pode demorar e deixa cancelar. */
    WORKING,
    /** A pessoa cancelou: a conta fica, com um botao para tentar de novo. */
    STOPPED,
}

data class UiState(
    val loading: Boolean = true,
    /** Diagnostico da ultima chamada (so com `CallDiag.enabled`), para "Copiar diagnostico". */
    val lastCallDiag: String? = null,
    val hasIdentity: Boolean = false,
    val publicId: String = "",
    val relayUrl: String = BuildConfig.RELAY_URL,
    val relayKeyHex: String = BuildConfig.RELAY_PIN,
    val status: String = "",
    /**
     * Diagnostico da entrega imediata: vazio quando esta ativa; senao, o motivo. Ja nao e
     * mostrado na app (como `status`): fica para depuracao.
     */
    val delivery: String = "",
    val error: String? = null,
    val contacts: List<Contact> = emptyList(),
    /** Conversas com historico (vem do SQLCipher, no Rust), a mais recente primeiro. */
    val conversations: List<ConversationSummary> = emptyList(),
    /** Conversa aberta (contactId) e a janela de mensagens carregada, da MAIS RECENTE para a mais antiga. */
    val openChatId: String? = null,
    val chatMessages: List<ChatMessage> = emptyList(),
    /** Ainda ha mensagens mais antigas por carregar na conversa aberta. */
    val chatHasMore: Boolean = false,
    /** Enviar recibos "Visto" (o utilizador pode desligar). */
    val readReceipts: Boolean = true,
    /** A conta ainda nao esta no relay, ha mais de 20 s: linha discreta no ecra principal (1.3.0). */
    val registering: Boolean = false,
    /** A prova maior, com muita gente a criar conta. */
    val bigProof: BigProof = BigProof.NONE,
    /** Notificacoes com a app fechada (interruptor "Notificações"). */
    val pushOn: Boolean = true,
    /** Ja se pediu a permissao de notificacoes (Android 13+) uma vez. */
    val pushAsked: Boolean = false,
    /** Safety number a mostrar (nome + 60 digitos), ou null. */
    val safetyNumber: String? = null,
    // ----- bloqueio da app -----
    /** A app esta bloqueada agora (base de dados fechada, nada sensivel em memoria). */
    val locked: Boolean = false,
    /** O bloqueio com codigo esta ativo nas definicoes. */
    val lockEnabled: Boolean = false,
    /** Desbloqueio com impressao digital/rosto/PIN do telemovel ativo. */
    val bioEnabled: Boolean = false,
    /** O telemovel permite esse desbloqueio (Android 11+ com bloqueio de ecra). */
    val bioAvailable: Boolean = false,
    /** Bloquear automaticamente depois de a app estar este tempo em segundo plano. */
    val lockTimeoutMs: Long = DEFAULT_LOCK_TIMEOUT_MS,
    /** A verificar o codigo (Argon2 demora ~1 s). */
    val unlocking: Boolean = false,
    /** Mensagem no ecra de bloqueio (codigo errado, esperar...). */
    val lockMessage: String? = null,
    /** Progresso (0 a 1) dos anexos a enviar/descarregar, por message_id. */
    val transfers: Map<String, Float> = emptyMap(),
    /**
     * Pediu-se para apagar a conta mas nao foi possivel apaga-la no servidor (motivo).
     * Nada foi apagado: a app pergunta se quer tentar de novo ou apagar so deste telemovel.
     */
    val wipeServerFailed: String? = null,
    /** Contactos bloqueados (contactId): as mensagens deles sao descartadas ao chegar. */
    val blocked: Set<String> = emptySet(),
    /** Convites: quem me escreveu sem estar nos contactos e mandou o seu ID (contactId). */
    val invites: Set<String> = emptySet(),
    /** Aceitou os termos de utilizacao em vigor (TERMS_VERSION). */
    val termsAccepted: Boolean = true,
    /** Grupos (ate 10 pessoas). A conversa de cada um tem o id `conversationId` ("g:..."). */
    val groups: List<GroupInfo> = emptyList(),
    /** Mostrar aos contactos quando estou online (e ver o deles). */
    val presenceOn: Boolean = true,
    /** Contactos com a app aberta agora (contactId). So em memoria. */
    val online: Set<String> = emptySet(),
    /** Chamada de voz a decorrer (a chamar, a tocar, atendida ou acabada de terminar). */
    val call: CallUi? = null,
    /** Contactos com video (o botao da videochamada so aparece para eles). Vem do Rust. */
    val videoContacts: Set<String> = emptySet(),
    /** "Atender" carregado na notificacao: o ecra atende (pedindo o microfone, se faltar). */
    val answerNow: String? = null,
    /** Fotos de perfil dos contactos (contactId), ja prontas a mostrar. So em memoria. */
    val photos: Map<String, androidx.compose.ui.graphics.ImageBitmap> = emptyMap(),
    /** A minha foto de perfil (null = sem foto). */
    val myPhoto: androidx.compose.ui.graphics.ImageBitmap? = null,
    /** Badges dos contactos (contactId -> numero, so os que tem). Verificados no Rust. */
    val badges: Map<String, Int> = emptyMap(),
    /** O meu badge (0 = nenhum). */
    val myBadge: Int = 0,
    /** Daqui a quantos ms posso trocar de foto (0 = ja). */
    val photoNextChangeMs: Long = 0L,
    /** Foto escolhida e ja reduzida, a espera de "Aplicar" (0.9.11). So em memoria. */
    val photoPreview: androidx.compose.ui.graphics.ImageBitmap? = null,
    /** Aviso curto a mostrar uma vez (Toast), por exemplo "Foto atualizada". */
    val notice: String? = null,
    /** Chave de recuperacao (12 palavras) ativa neste telemovel. */
    val recoveryOn: Boolean = false,
    /** Palavras a mostrar agora (ao criar ou ao pedir para as ver); `null` fora disso. */
    val recoveryWords: List<String>? = null,
    /** A gerar palavras, a recuperar a conta ou a apagar a copia (mostra progresso). */
    val recoveryBusy: Boolean = false,
    /**
     * Premium (0.9.20): com o bloqueio ligado, quem nao tem premium so envia texto (recebe e
     * atende tudo). Antes do Play Billing, os dois vem dos interruptores de teste do ecra Premium.
     */
    val premiumLock: Boolean = false,
    val premium: Boolean = false,
    /** Premium dado pelo relay (operador ou, mais tarde, Play Billing): ate quando, em ms; 0 = nao. */
    val premiumUntil: Long = 0,
    /** Ecra "Sealer Premium" aberto (por um cadeado ou pelas Definicoes). */
    val showPremium: Boolean = false,
    /** Ecra Comunidade (0.9.52): pessoas com medalha, so foto e medalha, pela ordem da lista. */
    val showCommunity: Boolean = false,
    val community: List<CommunityMemberUi> = emptyList(),
    /** A falar com o relay (a lista guardada ja esta no ecra). */
    val communityLoading: Boolean = false,
    /**
     * A lista de contactos guardada nao abriu (0.9.23). Nada e gravado por cima ate o
     * utilizador escolher: reabrir a app (o mais comum) ou comecar uma lista nova.
     */
    val contactsUnreadable: Boolean = false,
    /** Pedir o codigo da app antes de ver ou gerar as palavras de recuperacao (0.9.23). */
    val recoveryAskCode: Boolean = false,
    /** Ja se explicou uma vez a permissao de ecra inteiro das chamadas (Android 14+). */
    val fullScreenAsked: Boolean = true,
    /** Texto que nao chegou a ser enviado (conversa, texto): volta a caixa de escrita (0.9.23). */
    val unsentText: Pair<String, String>? = null,
    /** Grupos que esperam que eu aceite ou recuse (ex.: sai e voltaram a pôr-me) (1.2.0). */
    val groupInvites: List<GroupInvite> = emptyList(),
    /**
     * Bloqueio da app ativo e uma chamada a chegar ao ecra, a mudar para grupo ou acabada agora
     * (falta so bloquear): entretanto nao se mostra nada das conversas (1.2.0).
     */
    val callWaiting: Boolean = false,
    /** O telemovel tocou mas afinal nao ha chamada valida: o ecra por cima do bloqueio fecha ja. */
    val ringGone: Boolean = false,
)

enum class CallPhase { CALLING, RINGING_OUT, INCOMING, ACTIVE, ENDED }

data class CallUi(
    val callId: String,
    val contactId: String,
    val name: String,
    val phase: CallPhase,
    /** Quando foi atendida (SystemClock.elapsedRealtime), para o contador. */
    val answeredAt: Long = 0L,
    val muted: Boolean = false,
    val speaker: Boolean = false,
    /** Porque acabou (no ecra durante uns segundos). */
    val endText: String = "",
    val video: VideoUi = VideoUi(),
    /** Fui eu que recebi a chamada (para a janela de aviso depois de desligar). */
    val incoming: Boolean = false,
    /** Videochamada (quem liga comecou com a camara ligada): "Videochamada de [Nome]". */
    val videoCall: Boolean = false,
    /**
     * Saidas do som que o sistema de chamadas da (0.9.52): telemovel, altifalante, auscultadores,
     * aparelhos Bluetooth. Vazia: sem o sistema (Android 7), o botao alterna como antes.
     */
    val routes: List<AudioRoute> = emptyList(),
    /** A saida do som agora (`AudioRoute.id`), se vier do sistema. */
    val route: String? = null,
)

/** Video da chamada (fase 5b). */
data class VideoUi(
    /** Os dois lados tem video: o botao da camara aparece. */
    val supported: Boolean = false,
    /** A minha camara ligada (o outro so a ve depois de aceitar). */
    val camera: Boolean = false,
    val front: Boolean = true,
    /** Aceitei o video do outro. */
    val accepted: Boolean = false,
    /** Recusei o pedido atual do outro ("Agora nao"). */
    val declined: Boolean = false,
    val peerCamera: Boolean = false,
    val peerAccepts: Boolean = false,
    val peerDeclined: Boolean = false,
    /**
     * O video do outro parou (pausa por rede, sem ligacao direta ou outra razao): o ecra mostra so a
     * foto ou a inicial dele, sem texto. A app nunca diz porque.
     */
    val remoteStalled: Boolean = false,
    /** Imagem do outro: tamanho e rotacao (para a por direita no ecra). */
    val remoteW: Int = 0,
    val remoteH: Int = 0,
    val remoteRotation: Int = 0,
    /** Pre-visualizacao da minha camara: tamanho (muda com a camara). */
    val previewW: Int = 0,
    val previewH: Int = 0,
) {
    /** "[Nome] quer mostrar video": a camara dele ligada e eu ainda nao respondi. */
    val request: Boolean get() = peerCamera && !accepted && !declined
    /** A minha camara ligada e o outro ainda nao respondeu ("A espera de [Nome]..."). */
    val waiting: Boolean get() = camera && !peerAccepts && !peerDeclined
    /** O video do outro esta no ecra. */
    val showRemote: Boolean get() = accepted && peerCamera
}

/** O grupo de uma conversa ("g:..."), se for de um grupo. */
fun UiState.groupOf(conversationId: String): GroupInfo? =
    if (conversationId.startsWith("g:")) groups.firstOrNull { it.conversationId == conversationId } else null

/** Nome a mostrar para um membro de um grupo: "Tu", o nome nos contactos, ou um nome curto. */
fun UiState.memberName(contactId: String): String = when {
    publicId.length >= 68 && publicId.substring(4, 68) == contactId -> s(R.string.t_tu)
    else -> contacts.firstOrNull { it.contactId == contactId }?.nickname ?: s(R.string.t_membro, contactId.take(6))
}

/** Versao dos termos de utilizacao: subir quando mudarem, para voltar a pedir a aceitacao. */
const val TERMS_VERSION = 1

const val DEFAULT_LOCK_TIMEOUT_MS = 60_000L

class MainViewModel(app: Application) : AndroidViewModel(app) {
    private val _ui = MutableStateFlow(UiState())
    val ui: StateFlow<UiState> = _ui

    private val prefs = app.getSharedPreferences("qt_prefs", 0)   // so URL do relay e chave PUBLICA (nao secretos)
    // A base de dados e as chaves sao do processo (SealerCore): o segundo plano tambem as usa.
    private val contactStore = SealerCore.contactStore(app)
    private val dbFile: File = SealerCore.dbFile(app)
    private val storageKeys = SealerCore.storageKeys(app)
    private val bio = BioUnlock(app)
    @Volatile private var qt: QtClient? = null
    /**
     * A ligacao ao relay: uma so para tudo desde a 0.9.45 (pedidos, espera por mensagens e
     * anexos; antes eram tres). Os pedidos vao em fila e um envio acaba a espera (ver RelayLink).
     */
    @Volatile private var link: RelayLink? = null
    @Volatile private var poller: Job? = null
    @Volatile private var transferJob: Job? = null
    /** "Ha anexos para enviar/descarregar": acorda o ciclo de transferencias. */
    private val transferKick = Channel<Unit>(Channel.CONFLATED)
    /** "Tenta ja": a rececao nao espera pela proxima tentativa (ver [awaitRetry]). */
    private val networkKick = Channel<Unit>(Channel.CONFLATED)
    /** Quanto esperar entre tentativas com o relay sem responder (1.3.0). */
    private val pace = RetryPace()
    /** Lotes dos anexos, a enviar e a descarregar: ficam com o que a rede mostrou aguentar. */
    private val uploadPace = BatchPace()
    private val downloadPace = BatchPace()
    // ------------------------------------------------------------- registo da conta (1.3.0)
    @Volatile private var registerJob: Job? = null
    /** "Tenta registar ja": outra rede, a app voltou ao ecra, ou o relay diz que falta a conta. */
    private val registerKick = Channel<Unit>(Channel.CONFLATED)
    /** Quanto esperar entre rondas de registo. Fora do ciclo: mudar de relay comeca outro ciclo. */
    private val registerWaits = RetryPace()
    /** O calculo da prova maior em curso. */
    @Volatile private var proofJob: ProofJob? = null
    /** Bits que o relay da conta pediu, por provar ou ja provados. */
    @Volatile private var proofBits: UInt? = null
    /** Relays que nesta ronda disseram que nao tem lugar. */
    private val noRoom = java.util.Collections.synchronizedList(mutableListOf<RelayWithoutRoom>())
    /** Quando se publicou em cada relay (ele aceita 10 registos por minuto). */
    private val registeredAt = java.util.concurrent.ConcurrentHashMap<String, Long>()
    /** Mostra a linha "ainda nao esta pronta" ao fim de [REGISTER_LATE_MS]. */
    @Volatile private var lateJob: Job? = null
    /** A apagar a conta: o relay deixar de a conhecer e o que se quer. */
    @Volatile private var wiping = false
    /** Para de vigiar a rede (ver [NetworkWatch]). */
    private var stopNetworkWatch: (() -> Unit)? = null
    /** Chave da lista de contactos; so existe em memoria com a base de dados aberta. */
    private val contactsKey: ByteArray? get() = SealerCore.contactsKey()
    /** Chave do armazenamento a espera do BiometricPrompt para ativar a biometria. */
    @Volatile private var pendingBioKey: ByteArray? = null
    /**
     * Tocou com a app bloqueada, sem se saber quem era: a primeira vez que se ler o que chegou
     * diz se ha mesmo uma chamada ([checkRing]).
     */
    @Volatile private var ringUnchecked = false
    /** Quando a app foi para segundo plano (relogio desde o arranque do telemovel). */
    @Volatile private var hiddenAt: Long? = null
    /** Fecha as ligacoes ao relay depois de BACKGROUND_GRACE_MS em segundo plano (ver onAppHidden). */
    @Volatile private var pauseJob: Job? = null
    /** As ligacoes foram fechadas por a app estar em segundo plano: religar ao voltar. */
    @Volatile private var linksPaused = false
    /** A app esta no ecra. Com [pauseLock]: fechar e religar nunca se cruzam. */
    @Volatile private var visible = true
    private val pauseLock = Any()
    /** Ha um BiometricPrompt aberto: sair/voltar a app nao conta para o bloqueio. */
    @Volatile var authInProgress = false
    /** Para que serve o BiometricPrompt aberto (no ViewModel para sobreviver a rodar o ecra). */
    @Volatile var bioPurpose: BioPurpose? = null
    /** Um so envio da outbox de cada vez, partilhado com o segundo plano. */
    private val flushLock get() = SealerCore.flushLock
    /** Contactos que ja se avisou nesta sessao que apagaram a conta (tambem ANTES do init). */
    private val deletedNotified = java.util.Collections.synchronizedSet(mutableSetOf<String>())
    /** Batimento da presenca e atualizacao de quem esta online (com a app aberta). */
    @Volatile private var presenceJob: Job? = null
    // ------------------------------------------------------------- chamadas de voz
    /** Motor de audio da chamada (Rust) e microfone/altifalante (Android). */
    @Volatile private var callAudio: CallAudio? = null
    @Volatile private var callIO: CallAudioIO? = null
    /** De segundo a segundo durante uma chamada: eventos, expiracao e a linha tecnica. */
    @Volatile private var callTicker: Job? = null
    /** Video: camara + codificador, descodificador e o aviso de mudanca de rede. */
    @Volatile private var videoSender: VideoSender? = null
    @Volatile private var videoReceiver: VideoReceiver? = null
    @Volatile private var stopNetWatch: (() -> Unit)? = null
    @Volatile private var selfPreview: android.graphics.SurfaceTexture? = null
    @Volatile private var remoteSurface: android.view.Surface? = null
    /**
     * A minha camara esta em pausa porque a app saiu do ecra (segundo plano ou ecra bloqueado,
     * 0010). O botao continua "ligado": volta sozinha quando a app voltar ao ecra.
     */
    @Volatile private var cameraHeld = false
    /** Abrir e fechar a camara nunca se cruzam (ecra, ciclo da chamada e segundo plano). */
    private val senderLock = Any()
    private val callSounds = CallSounds(app)

    /** Chamadas de grupo (0.9.63; ver GroupCall.kt). */
    val groupCalls = GroupCallController(
        app, viewModelScope, { qt }, { flushOutbox() },
        onAct = { tryNow() },
        nameOf = { cid ->
            // Nunca o QT ID: o nome nos contactos ou "Membro" (como na conversa do grupo).
            _ui.value.contacts.firstOrNull { it.contactId == cid }?.nickname ?: s(R.string.t_membro, cid.take(6))
        },
        sounds = callSounds,
        busy = { _ui.value.call?.let { it.phase != CallPhase.ENDED } == true },
        visible = { visible },
        onError = { e -> error(e) },
        ensureSessions = { ids -> qt?.let { c -> ensureSessions(c, ids) } },
        isContact = { cid -> _ui.value.contacts.any { it.contactId == cid } },
        takeHandover = { handover.also { handover = null } ?: currentHandover() },
        lockEnabled = { _ui.value.lockEnabled },
        onEnding = { coverForLock() },
        onEnded = { lockSoon() },
    )

    /** O que a chamada a dois deixou para a de grupo, ate o grupo ficar com isso. */
    @Volatile private var handover: CallHandover? = null

    private fun currentHandover(): CallHandover? = _ui.value.call?.takeIf { it.phase != CallPhase.ENDED }?.let { c ->
        CallHandover(c.muted, c.speaker, c.callId.takeIf { SystemCalls.manages(it) }, c.routes, c.routes.firstOrNull { it.id == c.route })
    }

    /** Atender, desligar, silenciar e saidas do som vindos do sistema de chamadas (auricular, carro). */
    private val systemCalls = object : SystemCalls.Listener {
        override fun owns(callId: String): Boolean =
            _ui.value.call?.let { it.callId == callId && it.phase != CallPhase.ENDED } == true || groupCalls.ownsSystem(callId)

        override fun onSystemAnswer(callId: String) {
            if (groupCalls.ownsSystem(callId)) {
                groupCalls.answerFromNotification()
                if (!visible) CallNotify.openToAnswer(getApplication())
                return
            }
            val c = _ui.value.call ?: return
            if (c.callId != callId || c.phase != CallPhase.INCOMING) return
            // Como o "Atender" da notificacao: a Activity atende (com a permissao do microfone).
            answerFromNotification()
            if (!visible) CallNotify.openToAnswer(getApplication())
        }

        override fun onSystemHangup(callId: String) {
            // Desligado no sistema (auricular, carro, ou uma chamada GSM atendida por cima): o
            // outro lado recebe o fim, como ao desligar na app.
            if (groupCalls.ownsSystem(callId)) groupCalls.onSystemHangup() else if (owns(callId)) hangupCall()
        }

        override fun onSystemMuted(callId: String, muted: Boolean) {
            if (groupCalls.ownsSystem(callId)) {
                groupCalls.onSystemMuted(muted)
                return
            }
            val c = _ui.value.call ?: return
            if (c.callId != callId || c.muted == muted) return
            callIO?.muted = muted
            _ui.update { u -> u.call?.let { cur -> if (cur.callId == callId) u.copy(call = cur.copy(muted = muted)) else u } ?: u }
        }

        override fun onRoutes(callId: String, routes: List<AudioRoute>, current: AudioRoute?) {
            if (groupCalls.ownsSystem(callId)) {
                groupCalls.onSystemRoutes(routes, current)
                return
            }
            _ui.update { u ->
                u.call?.let { cur ->
                    if (cur.callId != callId) {
                        u
                    } else {
                        u.copy(call = cur.copy(routes = routes, route = current?.id, speaker = current?.kind == RouteKind.SPEAKER))
                    }
                } ?: u
            }
        }
    }
    /**
     * O ficheiro dos contactos existe mas nao abriu nesta sessao: nao se grava por cima nem se
     * envia a copia de recuperacao (senao a lista verdadeira perdia-se). Ver [saveContacts].
     */
    @Volatile private var contactsBroken = false
    /** Bytes da ultima foto decifrada de cada contacto (para nao voltar a descodificar). */
    private val photoCache = HashMap<String, Pair<Int, androidx.compose.ui.graphics.ImageBitmap>>()
    private val bioChannel = Channel<BioRequest>(Channel.BUFFERED)
    /** Pedidos de autenticacao do sistema; a Activity mostra o BiometricPrompt. */
    val bioRequests: Flow<BioRequest> = bioChannel.receiveAsFlow()


    init {
        // Este ecra passa a ser o dono do nucleo (um ecra antigo que acabe ja nao o fecha).
        SealerCore.uiOwner = this
        SystemCalls.listener = systemCalls
        SealerCore.onRingEnded = { coverForLock(); lockSoon() }
        stopNetworkWatch = NetworkWatch.start(app) { onNewNetwork() }
        ImagePrep.cleanCache(app)
        io { openStorage() }
        presenceJob = viewModelScope.launch(Dispatchers.IO) { presenceLoop() }
    }

    /** Abre a base de dados, ou mostra o ecra de bloqueio se o codigo estiver ativo. */
    private suspend fun openStorage() {
        try {
            if (storageKeys.lockEnabled()) {
                showLocked()
                return
            }
            // Ja aberta pelo segundo plano (uma chamada acordou a app): usa a mesma.
            SealerCore.client?.let { setupClient(it); return }
            openClient(storageKeys.storageKey())
        } catch (e: AppLockedException) {
            showLocked()
        } catch (e: StorageKeyUnavailableException) {
            // Nunca se cria uma chave nova por cima: o utilizador decide se apaga os dados locais.
            _ui.update { it.copy(loading = false, error = s(R.string.t_chave_do_armazenamento_seguro_indisponivel, e.message)) }
        } catch (e: Exception) {
            _ui.update { it.copy(loading = false, error = s(R.string.t_nao_foi_possivel_abrir_o_armazenamento, e.safeMsg())) }
        }
    }

    /** Abre o QtClient com a chave do armazenamento. Apaga `key` da memoria no fim. */
    private suspend fun openClient(key: ByteArray) {
        setupClient(SealerCore.open(getApplication(), key))
    }

    /** O ecra passa a usar a base de dados aberta (por ele ou pelo segundo plano). */
    private suspend fun setupClient(client: QtClient) {
        qt = client
        groupCalls.moveNameToCore(client)
        val ck = contactsKey ?: throw IllegalStateException("sem a chave dos contactos")
        // Lista de contactos no formato antigo: passa ja a ter a segunda camada.
        val contacts = try {
            val list = contactStore.load(ck)
            if (list.isNotEmpty() && contactStore.isLegacy()) runCatching { contactStore.save(list, ck) }
            contactsBroken = false
            list
        } catch (e: ContactsUnreadableException) {
            Log.w(TAG, "contactos: o ficheiro nao abriu (${e.cause?.javaClass?.simpleName})")
            contactsBroken = true
            emptyList()
        }
        // O relay da conta, da lista fixa da build (federacao, `Relays`), em todas as builds. O relay
        // de teste das builds debug ate a 0.9.52 (`relay_url`/`relay_key`) ja nao conta: sai.
        prefs.edit().remove("relay_url").remove("relay_key").apply()
        val home = Relays.home(prefs)
        val url = home.url
        val pin = home.pin
        // As ofertas de chamada levam o relay da conta quando nao e o principal (fase 4).
        runCatching { client.callSetRelay(Relays.callName(prefs)) }
        val has = client.hasIdentity()
        // Tudo lido antes do update: a funcao do update pode correr mais de uma vez (concorrencia).
        val publicId = if (has) client.exportPublicIdentity().publicId else ""
        val conversations = client.conversations()
        val blocked = client.blockedContacts().toSet()
        val invites = client.pendingIntros().toSet()
        val recoveryOn = has && client.recoveryEnabled()
        val groupInvites = if (has) runCatching { client.groupInvites() }.getOrDefault(emptyList()) else emptyList()
        _ui.update {
            it.copy(
                loading = false, hasIdentity = has, relayUrl = url, relayKeyHex = pin,
                publicId = publicId,
                contacts = contacts,
                conversations = conversations,
                readReceipts = prefs.getBoolean("read_receipts", true),
                pushOn = Push.isOn(getApplication()),
                pushAsked = prefs.getBoolean("push_asked", false),
                fullScreenAsked = prefs.getBoolean("full_screen_asked", false),
                locked = false, unlocking = false, lockMessage = null,
                lockEnabled = storageKeys.lockEnabled(),
                bioEnabled = bio.isEnabled(), bioAvailable = bio.isAvailable(),
                lockTimeoutMs = prefs.getLong("lock_timeout_ms", DEFAULT_LOCK_TIMEOUT_MS),
                blocked = blocked,
                invites = invites,
                termsAccepted = prefs.getInt("terms_version", 0) >= TERMS_VERSION,
                presenceOn = prefs.getBoolean("presence", true),
                online = emptySet(),
                recoveryOn = recoveryOn,
                premiumLock = prefs.getBoolean(PREF_PREMIUM_ENFORCED, false),
                premiumUntil = prefs.getLong(PREF_PREMIUM_UNTIL, 0),
                premium = premiumCached(),
                contactsUnreadable = contactsBroken,
                groupInvites = groupInvites,
            )
        }
        syncPresence(client)
        updateReceiving()
        adoptRinging(client, justOpened = true)
        if (has) startLink()
    }

    /** Ecra de bloqueio, sem nenhum dado das conversas no estado. */
    private fun showLocked(message: String? = null) {
        synchronized(photoCache) { photoCache.clear() }
        _ui.update {
            UiState(
                loading = false, locked = true, lockEnabled = true,
                bioEnabled = bio.isEnabled(), bioAvailable = bio.isAvailable(),
                lockTimeoutMs = prefs.getLong("lock_timeout_ms", DEFAULT_LOCK_TIMEOUT_MS),
                lockMessage = message,
            )
        }
    }

    /**
     * Fecha a ligacao ao relay e, com [closeCore], a base de dados (apaga as chaves da memoria).
     * Sem [closeCore]: o ecra acabou mas o nucleo continua (outro ecra usa-o, ou ainda falta
     * avisar o outro lado de uma chamada).
     */
    private fun closeSession(closeCore: Boolean = true) {
        stopCallMedia()
        _ui.update { it.copy(call = null) }
        stopRegister()
        lateJob?.cancel()
        lateJob = null
        poller?.cancel()
        poller = null
        transferJob?.cancel()
        transferJob = null
        link?.shutdown()
        link = null
        // Imagens decifradas que estavam em memoria para o ecra, e ficheiros abertos noutra app.
        SealerImages.clearMemory()
        AttachmentCache.clear()
        ImagePrep.cleanAnimated(getApplication<Application>().cacheDir)
        SealerFileProvider.clear()
        pendingPhoto = null
        qt = null
        updateReceiving()
        if (closeCore) SealerCore.close()
    }

    /** O ecra esta visivel e com a base de dados aberta: ele recebe tudo (o segundo plano nao mexe). */
    private fun updateReceiving() {
        // Um ecra antigo (ja substituido) nao mexe no estado do ecra novo.
        val owner = SealerCore.uiOwner
        if (owner != null && owner !== this) return
        SealerCore.uiReceiving = visible && qt != null
    }

    // -------------------------------------------------------------- bloqueio da app

    /** Bloqueia ja (so se o bloqueio estiver ativo). */
    fun lockNow() {
        if (!_ui.value.lockEnabled || _ui.value.locked) return
        // Durante uma chamada nao se fecha a base de dados (a chamada precisa dela).
        if (inCall()) return
        lockSession()
    }

    /** Ha uma chamada no ecra (a dois ou de grupo, a tocar ou atendida) ou a tocar sem ele. */
    private fun inCall(): Boolean =
        _ui.value.call != null || groupCalls.ui.value != null || SealerCore.ringing != null

    /** Primeiro o ecra de bloqueio, so depois fechar: as conversas nunca aparecem pelo meio. */
    private fun lockSession() {
        _ui.update { it.copy(locked = true, call = null, callWaiting = false) }
        closeSession()
        showLocked()
    }

    /** Com o bloqueio ativo, tapa as conversas ate se bloquear ou ate a chamada aparecer. */
    private fun coverForLock() = _ui.update { if (it.lockEnabled && !it.locked) it.copy(callWaiting = true) else it }

    /**
     * Acabou uma chamada (a dois ou de grupo, atendida ou nao): com o bloqueio ativo, a app
     * bloqueia. Espera primeiro pelo que estiver a sair ou a chegar (fechar a base de dados a meio
     * perdia o aviso de "desligou"), com o ecra ja tapado ([coverForLock]).
     */
    private fun lockSoon() {
        if (!_ui.value.lockEnabled || _ui.value.locked) return
        viewModelScope.launch(Dispatchers.IO) {
            withTimeoutOrNull(LOCK_WAIT_MS) { SealerCore.receiveLock.withLock { flushLock.withLock { } } }
            val st = _ui.value
            if (CallLock.lockAtEnd(st.lockEnabled, st.locked, otherCall = inCall())) {
                lockSession()
            } else {
                _ui.update { it.copy(callWaiting = false) }
            }
        }
    }

    /**
     * A app saiu do ecra (Activity.onStop). Conta o tempo para o bloqueio automatico e, ao fim de
     * BACKGROUND_GRACE_MS, fecha as ligacoes ao relay: em segundo plano a app nao mostra nada
     * (ainda nao ha notificacoes), e cada ligacao aberta acordava o radio de 25 em 25 s (ping e
     * pedido de espera), gastando bateria sem proveito. As mensagens ficam no relay ate voltar.
     */
    fun onAppHidden() {
        Push.appVisible = false
        // Videochamada: a minha camara pausa em silencio (privacidade e regras do Android); a voz continua.
        holdCameraForBackground()
        if (authInProgress) return
        hiddenAt = SystemClock.elapsedRealtime()
        synchronized(pauseLock) { visible = false }
        if (_ui.value.ringGone) _ui.update { it.copy(ringGone = false) }
        updateReceiving()
        // Presenca: "offline" a quem me via online (o seletor de fotos nao conta como sair).
        if (!AutoLockPause.active) io { presenceAnnounce(false) }
        scheduleAutoLock()
        pauseJob?.cancel()
        // Chamada a decorrer: as ligacoes ficam abertas (o servico da chamada mantem a app viva).
        if (_ui.value.call != null || groupCalls.ui.value != null) return
        pauseJob = viewModelScope.launch(Dispatchers.IO) {
            delay(BACKGROUND_GRACE_MS)
            // Anexos a meio (enviar ou descarregar): deixa-os acabar, ate BACKGROUND_TRANSFER_MAX_MS.
            val until = SystemClock.elapsedRealtime() + BACKGROUND_TRANSFER_MAX_MS
            while (_ui.value.transfers.isNotEmpty() && SystemClock.elapsedRealtime() < until) delay(5_000L)
            pauseLinks()
        }
    }

    @Volatile private var autoLockJob: Job? = null

    /**
     * Bloqueia em segundo plano quando passa o tempo escolhido (0.9.23). Antes so se via ao
     * voltar a app, e a base de dados e as chaves ficavam em memoria entretanto. Com uma
     * chamada (no ecra ou a tocar) bloqueia quando ela acabar ([lockSoon]). O Android pode atrasar este
     * relogio com o telemovel a dormir: [onAppVisible] volta a ver ao regressar.
     */
    private fun scheduleAutoLock() {
        autoLockJob?.cancel()
        val st = _ui.value
        if (!st.lockEnabled || st.locked) return
        // Leitor de QR, seletor de fotos ou pedido de permissao: mais tempo (como ao voltar).
        val grace = if (AutoLockPause.active) AutoLockPause.GRACE_MS else 0L
        autoLockJob = viewModelScope.launch(Dispatchers.IO) {
            delay(st.lockTimeoutMs + grace)
            if (visible || authInProgress) return@launch
            val now = _ui.value
            if (!now.lockEnabled || now.locked) return@launch
            lockNow()
        }
    }

    /**
     * A app voltou ao ecra (Activity.onStart): bloqueia se passou o tempo escolhido; senao,
     * religa ao relay se as ligacoes tinham sido fechadas em segundo plano.
     */
    fun onAppVisible() {
        Push.appVisible = true
        Push.clear(getApplication())
        autoLockJob?.cancel()
        autoLockJob = null
        synchronized(pauseLock) {
            visible = true
            pauseJob?.cancel()
            pauseJob = null
        }
        updateReceiving()
        registerWaits.reset()   // tambem com as ligacoes fechadas ou a app bloqueada
        CallNotify.clearMissed(getApplication())
        val t = hiddenAt
        hiddenAt = null
        if (t != null) {
            // Voltar do leitor de QR: mais AutoLockPause.GRACE_MS antes de bloquear.
            val grace = if (AutoLockPause.active) AutoLockPause.GRACE_MS else 0L
            AutoLockPause.active = false
            val st = _ui.value
            if (!authInProgress && st.lockEnabled && !st.locked && SystemClock.elapsedRealtime() - t - grace >= st.lockTimeoutMs) {
                // Com uma chamada (no ecra ou a tocar no segundo plano), fechar a base perdia-a:
                // bloqueia quando acabar.
                lockNow()
            }
        }
        // A tocar sem o ecra: ate a chamada passar para aqui, nada das conversas.
        if (SealerCore.ringing != null) coverForLock()
        if (link != null) kickNow()
        resumeLinks()
        // Ligacoes ainda abertas (voltou antes de 30 s): "online" ja. Senao, startLink trata.
        io { if (link != null && !_ui.value.locked) presenceAnnounce(true) }
        // Uma ligacao morta descobre-se ja, e nao com a primeira mensagem.
        io {
            val c = qt ?: return@io
            val l = link ?: return@io
            if (!_ui.value.locked) runCatching { l.request(c.relayRequestPremiumStatus(), LINK_CHECK_MS) }
        }
        // O segundo plano pode ter recebido mensagens ou estar a tocar uma chamada.
        io {
            val c = qt ?: return@io
            // Sem identidade (ecra inicial ou a recuperar a conta) nao ha nada para refrescar: os
            // grupos pedem a identidade e o erro aparecia ao voltar a app (0.9.31; ex.: sair para
            // copiar as 12 palavras de um gestor de palavras-passe).
            if (_ui.value.locked || !_ui.value.hasIdentity) return@io
            refreshViews(c)
            adoptRinging(c)
        }
    }

    /** Fecha as ligacoes ao relay e para a rececao e as transferencias (app em segundo plano). */
    private fun pauseLinks() {
        synchronized(pauseLock) {
            // Voltou ao ecra entretanto; ou bloqueada, sem identidade ou ja fechadas; ou em chamada.
            if (visible || qt == null || link == null || _ui.value.call != null || groupCalls.ui.value != null) return
            stopRegister()
            poller?.cancel()
            poller = null
            transferJob?.cancel()
            transferJob = null
            link?.shutdown()
            link = null
            linksPaused = true
        }
        Log.d(TAG, "segundo plano: ligacoes ao relay fechadas")
    }

    /** Religa ao relay (e vai buscar o que chegou entretanto) se as ligacoes estavam fechadas. */
    private fun resumeLinks() {
        synchronized(pauseLock) {
            if (!linksPaused) return
            linksPaused = false
        }
        // Bloqueada: ao desbloquear, openClient religa.
        if (_ui.value.locked) return
        io { if (qt?.hasIdentity() == true && link == null) startLink(publishBundle = false) }
    }

    fun unlockWithCode(code: String) = io {
        val wait = lockWaitMs()
        if (wait > 0) {
            _ui.update { it.copy(lockMessage = waitMessage(wait)) }
            return@io
        }
        _ui.update { it.copy(unlocking = true, lockMessage = null) }
        try {
            val key = codeAttempt { storageKeys.storageKeyWithCode(code) }
            resetFails()
            refreshLockedKey()
            openClient(key)
        } catch (e: QtException.Crypto) {
            val wait2 = registerFail()
            _ui.update { it.copy(unlocking = false, lockMessage = s(R.string.t_codigo_errado) + (if (wait2 > 0) " " + waitMessage(wait2) else "")) }
        } catch (e: QtException.InvalidInput) {
            _ui.update { it.copy(unlocking = false, lockMessage = s(R.string.t_o_codigo_tem_pelo_menos_digitos, minCodeLen())) }
        } catch (e: Exception) {
            _ui.update { it.copy(unlocking = false, lockMessage = s(R.string.t_nao_foi_possivel_desbloquear, e.safeMsg())) }
        }
    }

    /** Pede o BiometricPrompt para desbloquear. */
    fun requestBioUnlock() = io {
        if (!bio.isEnabled()) return@io
        // Verificacao explicita da versao (o lint do Android exige-a junto da chamada).
        val cipher = if (Build.VERSION.SDK_INT >= 30) bio.cipherForUnlock() else null
        if (cipher == null) {
            _ui.update {
                it.copy(
                    bioEnabled = false,
                    lockMessage = s(R.string.t_a_impressao_digital_ou_o_bloqueio),
                )
            }
            return@io
        }
        bioChannel.send(BioRequest(BioPurpose.UNLOCK, cipher))
    }

    /** O BiometricPrompt autorizou a Cipher de desbloqueio. */
    fun unlockWithBio(cipher: Cipher) = io {
        _ui.update { it.copy(unlocking = true, lockMessage = null) }
        try {
            val key = bio.open(cipher)
            resetFails()
            refreshLockedKey()
            openClient(key)
        } catch (e: Exception) {
            _ui.update { it.copy(unlocking = false, lockMessage = s(R.string.t_nao_foi_possivel_desbloquear_assim_usa)) }
        }
    }

    /** Passa a chave do bloqueio para a nova, se for preciso. Se falhar, fica como estava. */
    private fun refreshLockedKey() {
        runCatching { storageKeys.refreshLockedKey() }
            .onFailure { Log.w(TAG, "chave do bloqueio: fica a antiga (${it.javaClass.simpleName})") }
    }

    /** Erro no BiometricPrompt que o utilizador deve ver (cancelar nao conta). */
    fun bioMessage(msg: String) {
        if (_ui.value.locked) _ui.update { it.copy(lockMessage = msg) } else error(msg)
    }

    fun enableLock(code: String) = io {
        try {
            storageKeys.enableLock(code)
            resetFails()
            _ui.update { it.copy(lockEnabled = true, bioAvailable = bio.isAvailable()) }
        } catch (e: QtException.InvalidInput) {
            error(s(R.string.t_o_codigo_tem_de_ter_pelo, minCodeLen()))
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_ativar_o_bloqueio, e.safeMsg()))
        }
    }

    fun disableLock(code: String) = io {
        if (lockWaitMs() > 0) { error(waitMessage(lockWaitMs())); return@io }
        try {
            codeAttempt { storageKeys.disableLock(code) }
            bio.disable()
            resetFails()
            _ui.update { it.copy(lockEnabled = false, bioEnabled = false) }
        } catch (e: QtException.Crypto) {
            registerFail()
            error(s(R.string.t_codigo_errado))
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_desativar_o_bloqueio, e.safeMsg()))
        }
    }

    fun changeCode(oldCode: String, newCode: String) = io {
        if (lockWaitMs() > 0) { error(waitMessage(lockWaitMs())); return@io }
        try {
            codeAttempt { storageKeys.changeCode(oldCode, newCode) }
            resetFails()
            _ui.update { it.copy(notice = s(R.string.t_codigo_alterado)) }   // aviso curto, nao um erro
        } catch (e: QtException.Crypto) {
            registerFail()
            error(s(R.string.t_o_codigo_atual_esta_errado))
        } catch (e: QtException.InvalidInput) {
            error(s(R.string.t_o_codigo_tem_de_ter_pelo, minCodeLen()))
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_mudar_o_codigo, e.safeMsg()))
        }
    }

    /** Ativar a biometria: confirma o codigo e pede o BiometricPrompt. */
    fun startBioEnable(code: String) = io {
        if (Build.VERSION.SDK_INT < 30 || !bio.isAvailable()) {
            error(s(R.string.t_este_telemovel_nao_permite_desbloquear_assim))
            return@io
        }
        if (lockWaitMs() > 0) { error(waitMessage(lockWaitMs())); return@io }
        try {
            val key = codeAttempt { storageKeys.storageKeyWithCode(code) }
            resetFails()
            pendingBioKey?.fill(0)
            pendingBioKey = key
            if (Build.VERSION.SDK_INT >= 30) bioChannel.send(BioRequest(BioPurpose.ENABLE, bio.cipherForEnable()))
        } catch (e: QtException.Crypto) {
            registerFail()
            error(s(R.string.t_codigo_errado))
        } catch (e: Exception) {
            cancelBioEnable()
            error(s(R.string.t_nao_foi_possivel_ativar, e.safeMsg()))
        }
    }

    /** O BiometricPrompt autorizou a Cipher para guardar a copia da chave. */
    fun finishBioEnable(cipher: Cipher) = io {
        val key = pendingBioKey ?: return@io
        try {
            bio.save(cipher, key)
            _ui.update { it.copy(bioEnabled = true) }
        } catch (e: Exception) {
            bio.disable()
            error(s(R.string.t_nao_foi_possivel_ativar, e.safeMsg()))
        } finally {
            key.fill(0)
            pendingBioKey = null
        }
    }

    fun cancelBioEnable() {
        pendingBioKey?.fill(0)
        pendingBioKey = null
        if (!_ui.value.bioEnabled) bio.disable()
    }

    fun disableBio() {
        bio.disable()
        _ui.update { it.copy(bioEnabled = false) }
    }

    fun setLockTimeout(ms: Long) {
        prefs.edit().putLong("lock_timeout_ms", ms).apply()
        _ui.update { it.copy(lockTimeoutMs = ms) }
    }

    /**
     * Esqueci-me do codigo: sem ele a base de dados nao abre, por isso so resta
     * apagar tudo e comecar de novo (os ficheiros estao cifrados e sao apagados).
     */
    fun wipeLockedData() = io { resetStorage() }

    /** Apaga a base de dados, as chaves, os contactos e as definicoes; abre um armazenamento novo. */
    private suspend fun resetStorage() {
        closeSession()
        cancelBioEnable()
        bio.disable()
        storageKeys.deleteKeyFile()
        for (suffix in listOf("", "-wal", "-shm", "-journal")) File(dbFile.path + suffix).delete()
        // Imagens/GIFs (cifrados com chaves que estavam na base de dados apagada).
        File(dbFile.path + ".anexos").deleteRecursively()
        contactStore.wipe()
        contactsBroken = false
        prefs.edit().clear().apply()
        _ui.update { UiState(loading = true) }
        openStorage()
    }

    // Tentativas erradas: depois de 5, espera 30 s, 1 min, 2 min... ate 15 min.
    // Desde a 0.9.22 a espera conta pelo relogio desde que o telemovel ligou
    // (`elapsedRealtime`, conta tambem com o ecra desligado), que nao se muda nas definicoes:
    // mudar a hora do telemovel ja nao salta a espera. Depois de reiniciar o telemovel esse
    // relogio volta a zero e a espera recomeca inteira (nunca fica mais curta).
    private fun lockWaitMs(): Long {
        // Uma tentativa ficou a meio (a app foi fechada durante o Argon2): conta como errada.
        if (!attemptRunning && prefs.getBoolean(PREF_LOCK_PENDING, false)) {
            prefs.edit().remove(PREF_LOCK_PENDING).commit()
            registerFail()
        }
        val wait = prefs.getLong("lock_wait", 0L)
        if (wait <= 0L) return 0L
        val now = SystemClock.elapsedRealtime()
        var at = prefs.getLong("lock_wait_at", now)
        if (at > now) {   // o telemovel reiniciou: a espera recomeca
            at = now
            prefs.edit().putLong("lock_wait_at", at).apply()
        }
        return (wait - (now - at)).coerceAtLeast(0L)
    }

    private fun registerFail(): Long {
        val n = prefs.getInt("lock_fails", 0) + 1
        val wait = if (n < 5) 0L else (30_000L shl (n - 5).coerceAtMost(5)).coerceAtMost(900_000L)
        prefs.edit()
            .putInt("lock_fails", n)
            .putLong("lock_wait", wait)
            .putLong("lock_wait_at", SystemClock.elapsedRealtime())
            .remove("lock_until")   // formato antigo (hora do telemovel), ate a 0.9.21
            .commit()   // escrito no disco antes de mostrar "codigo errado" (fechar a app nao apaga a tentativa)
        return wait
    }

    /** Ha uma tentativa com o codigo a decorrer (Argon2, ~1 s). */
    @Volatile private var attemptRunning = false

    /**
     * Argon2 com o codigo: a tentativa fica marcada no disco ANTES de calcular (0.9.23). Se a
     * app for fechada a meio, conta como errada na vez seguinte (antes nao contava, e fechar a
     * app durante o calculo permitia tentar sem limite). Certa ou errada, a marca sai no fim.
     */
    private fun <T> codeAttempt(block: () -> T): T {
        attemptRunning = true
        prefs.edit().putBoolean(PREF_LOCK_PENDING, true).commit()
        try {
            return block()
        } finally {
            prefs.edit().remove(PREF_LOCK_PENDING).commit()
            attemptRunning = false
        }
    }

    private fun resetFails() {
        prefs.edit().remove("lock_fails").remove("lock_wait").remove("lock_wait_at").remove("lock_until").apply()
    }

    private fun waitMessage(ms: Long) = s(R.string.t_demasiadas_tentativas_tenta_de_novo_daqui, (ms + 999) / 1000)

    // ---------------------------------------------------------------- configuracao

    fun createIdentity() = io {
        val client = qt ?: return@io
        // Conta nova: comeca no relay que responde mais depressa (0.9.69; se estiver fechado a
        // contas novas, o startLink passa ao seguinte dessa ordem). Nada disto aparece no ecra.
        newRound()
        val first = Relays.byName(newAccountOrder().firstOrNull()) ?: Relays.main
        Relays.setHome(prefs, first.name)
        Log.i(TAG, "conta nova: a registar em ${first.name}")
        Relays.home(prefs).let { h -> _ui.update { it.copy(relayUrl = h.url, relayKeyHex = h.pin) } }
        runCatching { client.callSetRelay(Relays.callName(prefs)) }
        val me = client.createIdentity()
        // Conta nova: "Mostrar quando estou online" comeca desligado (0.9.23). Liga-se no menu.
        // Quem ja tinha conta fica como estava.
        newAccountPresenceOff()
        _ui.update { it.copy(hasIdentity = true, publicId = me.publicId) }
        syncPresence(client)
        startLink()
    }

    private fun newAccountPresenceOff() {
        prefs.edit().putBoolean("presence", false).apply()
        _ui.update { it.copy(presenceOn = false, online = emptySet()) }
    }

    /**
     * Abre as ligacoes ao relay e comeca a receber. Com [publishBundle], republica tambem as
     * chaves publicas (renova os 90 dias no relay): ao abrir a app, desbloquear ou criar o ID.
     * Ao voltar de segundo plano nao e preciso (as chaves ja la estao e nao mudaram), a nao ser que
     * a conta ainda falte registar ([registerLoop]).
     */
    private suspend fun startLink(publishBundle: Boolean = true) {
        val client = qt ?: return
        stopRegister()
        poller?.cancel()
        link?.shutdown()
        val l = RelayLink(client, _ui.value.relayUrl, _ui.value.relayKeyHex.ifBlank { null }, pace) { accountMissing(client) }
        link = l
        transferJob?.cancel()
        status("A ligar ao relay…")
        // Desde a 0.9.45 o bundle vai pela mesma ligacao, a seguir ao pedido das mensagens
        // (o receiveLoop arranca primeiro): normalmente as mensagens continuam a aparecer primeiro.
        poller = viewModelScope.launch(Dispatchers.IO) { receiveLoop(client) }
        transferJob = viewModelScope.launch(Dispatchers.IO) {
            var rounds = 0
            while (isActive) {
                val retry = try {
                    runTransfers()
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    true
                }
                // Depois de uma falha tenta de novo daqui a 15 s, 30 s, 1 min... ate 5 min (ou
                // antes, se houver novidades). Antes era sempre de 15 em 15 s.
                if (retry) {
                    val wait = (RETRY_MS shl rounds.coerceAtMost(4)).coerceAtMost(RETRY_MAX_MS)
                    rounds++
                    withTimeoutOrNull(wait) { transferKick.receive() }
                } else {
                    rounds = 0
                    transferKick.receive()
                }
            }
        }
        transferKick.trySend(Unit)
        registerJob = viewModelScope.launch(Dispatchers.IO) { registerLoop(client, l, publishBundle) }
    }

    /** O que se faz uma vez por ligacao, ja com a conta no relay. `published`: acabou de publicar. */
    private suspend fun afterRegister(client: QtClient, l: RelayLink, published: Boolean) {
        // Notificacoes: o "endereco de campainha" vai sempre que a app se liga (renova o prazo no relay).
        registerPush(client, l)
        // Copia de recuperacao: so se mudou alguma coisa desde a ultima (o relay renova o prazo
        // da que la esta quando recebe o bundle).
        if (published) scheduleBackup()
        refreshPremium(client, l)
        // Presenca: "online" aos contactos (se a app estiver no ecra).
        if (visible) presenceAnnounce(true)
        refreshRevokedBadges(client, l)
    }

    // ------------------------------------------------------------- registo da conta (1.3.0)

    /** Como correu uma tentativa de registo. */
    private enum class Attempt { DONE, MOVED, AGAIN, LATER }

    /**
     * Publica as chaves publicas (`publish`) e, enquanto faltar registar a conta, volta a tentar
     * sozinha: com esperas cada vez maiores, e ja quando muda a rede ou a app volta ao ecra. O que
     * falta esta guardado no nucleo, por isso continua ao abrir a app. Uma tentativa de cada vez.
     */
    private suspend fun registerLoop(client: QtClient, l: RelayLink, publish: Boolean) {
        var renew = publish
        var published = publish
        var ready = false
        while (currentCoroutineContext().isActive) {
            try {
                val state = client.registrationState()
                if (state != RegistrationState.DONE) registrationDue()
                if (state == RegistrationState.DONE && !renew) {
                    registrationDone()
                    if (!ready) {
                        afterRegister(client, l, published)
                        ready = true
                        registerWaits.reset()
                    }
                    registerKick.receive()
                    continue
                }
                // Sem relay: quem descobre que ele voltou e a rececao, para haver uma so tentativa por ciclo.
                if (pace.failing()) withTimeoutOrNull(REGISTER_BLIND_MS) { registerKick.receive() }
                val attempt = try {
                    registerOnce(client, l, state)
                } catch (e: Exception) {
                    currentCoroutineContext().ensureActive()
                    Log.w(TAG, "registo da conta: ${e.safeMsg()}")
                    // Este relay nao respondeu, mas outros disseram que nao tem lugar: segue a ronda.
                    if (state != RegistrationState.DONE && noRoom.isNotEmpty()) nextRelay(null) else Attempt.LATER
                }
                when (attempt) {
                    Attempt.DONE -> {
                        renew = false
                        registerWaits.reset()
                        if (state != RegistrationState.DONE) {
                            published = true
                            ready = false
                            registrationDone()
                            flushOutbox()   // o que ficou a espera do registo
                            transferKick.trySend(Unit)
                        }
                    }
                    Attempt.MOVED -> return   // o startLink do outro relay continua
                    Attempt.AGAIN -> {}
                    Attempt.LATER -> waitRound()
                }
            } catch (e: Exception) {
                // Um erro do nucleo (pode fechar a meio) conta como tentativa falhada: nao pode fechar a app.
                currentCoroutineContext().ensureActive()
                Log.w(TAG, "registo da conta: ${e.safeMsg()}")
                waitRound()
            }
        }
    }

    /**
     * A espera ate a ronda seguinte. So acaba antes do tempo se entretanto [registerWaits] voltar ao
     * principio (outra rede, a app voltou ao ecra, "Tentar de novo"); os outros avisos nao a encurtam.
     */
    private suspend fun waitRound() {
        val until = SystemClock.elapsedRealtime() + registerWaits.failed().toLong()
        while (registerWaits.failing()) {
            val left = until - SystemClock.elapsedRealtime()
            if (left <= 0) return
            withTimeoutOrNull(left) { registerKick.receive() }
        }
    }

    /** Uma tentativa. Com `state` DONE e so a renovacao de uma conta que ja la esta. */
    private suspend fun registerOnce(client: QtClient, l: RelayLink, state: RegistrationState): Attempt {
        val here = Relays.home(prefs).name
        proofBits?.let { if (state != RegistrationState.DONE && !solveProof(client, it)) return Attempt.LATER }
        // O relay aceita 10 registos por minuto e por conta.
        registeredAt[here]?.let { delay((it + REGISTER_GAP_MS - SystemClock.elapsedRealtime()).coerceIn(0L, REGISTER_GAP_MS)) }
        registeredAt[here] = SystemClock.elapsedRealtime()
        if (state == RegistrationState.MISSING) {
            // O relay disse que nao tinha a conta: pode ja la estar outra vez, ou noutro relay, por ter
            // sido recuperada noutro telemovel. Nesse caso este nao a publica por cima.
            val r = l.request(client.relayRequestFetchBundle(relayIdOfPublicId(client.exportPublicIdentity().publicId)))
            if (r is RelayResponse.Bundle) {
                client.registrationConfirmed()
                return Attempt.DONE
            }
            if (r is RelayResponse.Error && relayElsewhereName(r.reason) != null) return elsewhere(client, r.reason, state)
            if (r is RelayResponse.Error && r.reason != relayNotRegisteredReason()) return Attempt.LATER
        }
        val r = l.request(client.relayRequestRegisterBundle(client.publishableBundle()))
        if (r is RelayResponse.Ack) {
            client.registrationConfirmed()
            return Attempt.DONE
        }
        // Sem avisos de ligacao na app: so no registo (adb logcat -s SealerRelay).
        Log.w(TAG, "relay recusou o bundle: ${r.describe()}")
        val reason = (r as? RelayResponse.Error)?.reason ?: return Attempt.LATER
        if (relayElsewhereName(reason) != null) return elsewhere(client, reason, state)
        val bits = relayBiggerProofBits(reason)
        if (bits != null || reason == relayNoNewAccountsReason()) {
            // Numa renovacao, quer dizer que o relay ja nao tem esta conta.
            if (state == RegistrationState.DONE) client.registrationMissing()
            return nextRelay(bits)
        }
        return if (state == RegistrationState.DONE) Attempt.DONE else Attempt.LATER
    }

    /** A conta vive noutro relay. So a publica la quem a criou ou recuperou aqui, ou a renovar. */
    private fun elsewhere(client: QtClient, reason: String, state: RegistrationState): Attempt {
        val publish = state != RegistrationState.MISSING
        if (!publish) client.registrationConfirmed()
        return when {
            moveRelay(reason, publish) -> Attempt.MOVED
            state == RegistrationState.NEW -> Attempt.LATER
            else -> Attempt.DONE
        }
    }

    /**
     * Este relay nao tem lugar (`bits`: a menos que se faca uma prova maior): o seguinte, ou, depois
     * de perguntar a todos, o que pedir a prova mais pequena. Sem nenhum, nova ronda mais tarde.
     */
    private fun nextRelay(bits: UInt?): Attempt {
        val here = Relays.home(prefs).name
        noRoom.add(RelayWithoutRoom(here, bits))
        val next = relayNextToRegister(newAccountOrder(), noRoom.toList())
        if (next == null || (next.bits != null && _ui.value.bigProof == BigProof.STOPPED)) {
            newRound()
            return Attempt.LATER
        }
        proofBits = next.bits
        if (next.name == here) return Attempt.AGAIN
        return if (Relays.byName(next.name)?.let { moveTo(it) } == true) Attempt.MOVED else Attempt.LATER
    }

    private fun newRound() {
        noRoom.clear()
        proofBits = null
    }

    /** A prova maior, com o aviso no ecra. `false` se a pessoa a parou. */
    private suspend fun solveProof(client: QtClient, bits: UInt): Boolean {
        if (_ui.value.bigProof == BigProof.STOPPED) {
            newRound()
            return false
        }
        val job = ProofJob()
        proofJob = job
        _ui.update { it.copy(bigProof = BigProof.WORKING) }
        try {
            return client.biggerProof(bits, job)
        } finally {
            // Cancelado: volta a perguntar, mas so com a prova normal.
            if (_ui.value.bigProof == BigProof.STOPPED) newRound()
            proofJob = null
            _ui.update { if (it.bigProof == BigProof.WORKING) it.copy(bigProof = BigProof.NONE) else it }
        }
    }

    /** "Cancelar" no aviso da prova maior: para o calculo; a conta fica e o que ja se fez tambem. */
    fun cancelProof() {
        _ui.update { it.copy(bigProof = BigProof.STOPPED) }
        proofJob?.cancel()
    }

    /** "Tentar de novo" depois de cancelar. */
    fun retryProof() {
        _ui.update { it.copy(bigProof = BigProof.NONE) }
        kickNow()
    }

    /** O relay respondeu que nao tem esta conta (tambem a quem ja ficou assim com uma versao antiga). */
    private fun accountMissing(client: QtClient) {
        if (!wiping && runCatching { client.registrationMissing() }.getOrDefault(false)) registerKick.trySend(Unit)
    }

    private fun registrationDue() {
        if (lateJob != null) return
        lateJob = viewModelScope.launch {
            delay(REGISTER_LATE_MS)
            _ui.update { it.copy(registering = true) }
        }
    }

    private fun registrationDone() {
        lateJob?.cancel()
        lateJob = null
        newRound()
        _ui.update { if (it.registering || it.bigProof != BigProof.NONE) it.copy(registering = false, bigProof = BigProof.NONE) else it }
    }

    /** Para as tentativas de registo e o calculo da prova (continua na ligacao seguinte). */
    private fun stopRegister() {
        registerJob?.cancel()
        registerJob = null
        proofJob?.cancel()
    }

    /** Uma vez por dia, ao ligar: as medalhas retiradas, para deixarem de aparecer (1.2.0). */
    private suspend fun refreshRevokedBadges(client: QtClient, l: RelayLink) {
        val now = System.currentTimeMillis()
        if (!dayPassed(prefs.getLong(PREF_BADGES_CHECKED, 0L), now)) return
        try {
            val r = l.request(client.relayRequestBadgeRevoked())
            prefs.edit().putLong(PREF_BADGES_CHECKED, now).apply()
            // Sem lista, ou um relay que ainda nao a tem: fica tudo como esta.
            if (r is RelayResponse.BadgeRevokedList && client.badgeRevokedApply(r.data)) refreshBadges(client)
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "medalhas retiradas: ${e.safeMsg()}")
        }
    }

    /**
     * Conta nova (0.9.69): a ordem dos relays medida pelo nucleo, so quando e precisa (ao criar a
     * conta, ou quando o relay responde "sem contas novas", ex.: na recuperacao de uma conta que ja
     * nao existe). Uma vez por sessao; as contas que ja existem nunca medem nem mudam por isto.
     */
    @Volatile private var measuredOrder: List<String>? = null
    private fun newAccountOrder(): List<String> = measuredOrder ?: run {
        val t0 = SystemClock.elapsedRealtime()
        Relays.newAccountOrder().also {
            measuredOrder = it
            // So na build debug (o R8 tira o Log.i da release): a ordem medida, sem enderecos.
            Log.i(TAG, "conta nova: ordem dos relays ${it.joinToString()} (${SystemClock.elapsedRealtime() - t0} ms)")
        }
    }
    /** Mudancas de relay nesta sessao (nunca anda aos saltos entre relays sem fim). */
    private var relayMoves = 0

    /**
     * Federacao (fase 3): o relay diz que a conta vive noutro ("conta noutro relay: X", ex.: conta
     * recuperada noutro telemovel). Guarda o relay da conta e volta a ligar-se a ele (`publish`: ver
     * [startLink]). Verdadeiro se mudou.
     */
    @Synchronized
    private fun moveRelay(reason: String, publish: Boolean = true): Boolean {
        if (relayMoves >= 4) return false
        val target = relayElsewhereName(reason)?.let { Relays.byName(it) } ?: return false
        if (!moveTo(target, publish)) return false
        relayMoves++
        return true
    }

    private fun moveTo(target: RelayInfo, publish: Boolean = true): Boolean {
        if (target.name == Relays.home(prefs).name || !Relays.setHome(prefs, target.name)) return false
        Log.i(TAG, "relay da conta: ${target.name}")
        // O relay novo ainda nao tem as one-time prekeys desta app: o registo leva um lote.
        runCatching { qt?.relayMoved() }
        runCatching { qt?.callSetRelay(Relays.callName(prefs)) }
        _ui.update { it.copy(relayUrl = target.url, relayKeyHex = target.pin) }
        pace.reset()   // o que falhou foi o outro
        io { startLink(publish) }
        return true
    }

    /**
     * Envia ao relay o token FCM deste telemovel (ou vazio, com o interruptor desligado).
     * Sem Firebase nesta build, sem Google Play Services ou sem rede: nada (tenta no proximo arranque).
     */
    private suspend fun registerPush(client: QtClient, l: RelayLink) {
        if (!Push.available) return
        val app = getApplication<Application>()
        val token = if (Push.isOn(app)) Push.token(app) ?: return else ""
        try {
            val r = l.request(client.relayRequestPushToken(token))
            if (r !is RelayResponse.Ack) Log.w(TAG, "relay recusou o token de notificacoes: ${r.describe()}")
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "token de notificacoes: ${e.safeMsg()}")
        }
    }

    /** Interruptor "Notificações". Desligar avisa o relay (token vazio) e esquece o token na Google. */
    fun setPush(on: Boolean) {
        val app = getApplication<Application>()
        Push.setOn(app, on)
        _ui.update { it.copy(pushOn = on) }
        io {
            val client = qt
            val l = link
            if (client != null && l != null) registerPush(client, l)
            if (!on) Push.deleteToken(app)
        }
    }

    /** O aviso da permissao de ecra inteiro (Android 14+) ja foi mostrado. */
    fun markFullScreenAsked() {
        prefs.edit().putBoolean("full_screen_asked", true).apply()
        _ui.update { it.copy(fullScreenAsked = true) }
    }

    /** O pedido de permissao de notificacoes (Android 13+) ja foi mostrado. */
    fun markPushAsked() {
        prefs.edit().putBoolean("push_asked", true).apply()
        _ui.update { it.copy(pushAsked = true) }
    }

    /** "online" (app no ecra) ou "offline" aos contactos. Sem avisos na app se falhar. */
    private suspend fun presenceAnnounce(onScreen: Boolean) {
        val client = qt ?: return
        try {
            if (client.presenceAnnounce(onScreen) > 0u) flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "presenca: ${e.safeMsg()}")
        }
    }

    // ------------------------------------------------------------------- presenca

    /** Diz ao Rust quem sao os contactos (so eles veem o meu estado) e se a presenca esta ligada. */
    private suspend fun syncPresence(client: QtClient) {
        try {
            val n = client.presenceConfigure(_ui.value.presenceOn, _ui.value.contacts.map { it.contactId })
            if (n > 0u) flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "presenca: ${e.safeMsg()}")
        }
        syncCallContacts(client)
        syncPhotos(client)
    }

    // ------------------------------------------------------------------- chamadas: contactos

    /**
     * Diz ao Rust quem sao os contactos: com eles (se me tiverem tambem) a chamada liga direto,
     * sem perguntar nada, e so eles recebem o aviso "tenho video" (uma vez).
     */
    private suspend fun syncCallContacts(client: QtClient) {
        try {
            // Os IDs que a pessoa guardou valem mais do que os que cheguem por um grupo (1.3.0). Com a
            // lista por ler nao se diz nada: ficam os da ultima vez.
            if (!contactsBroken) client.contactIdsSync(_ui.value.contacts.map { it.publicId })
        } catch (e: Exception) {
            Log.w(TAG, "contactos: ${e.safeMsg()}")
        }
        try {
            if (client.callContactsSync(_ui.value.contacts.map { it.contactId }) > 0u) flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "chamadas: ${e.safeMsg()}")
        }
        val video = runCatching { client.callVideoContacts().toSet() }.getOrDefault(emptySet())
        _ui.update { it.copy(videoContacts = video) }
    }

    // ------------------------------------------------------------------- foto de perfil


    /** Envia a minha foto a quem ainda nao a tem (contactos novos) e recarrega as fotos. */
    private suspend fun syncPhotos(client: QtClient) {
        try {
            if (client.profilePhotoSync(_ui.value.contacts.map { it.contactId }) > 0u) flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "foto: ${e.safeMsg()}")
        }
        try {
            if (client.badgeSync(_ui.value.contacts.map { it.contactId }) > 0u) flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "badge: ${e.safeMsg()}")
        }
        refreshPhotos(client)
        refreshBadges(client)
        submitCommunity(client)
    }

    // ------------------------------------------------------------------- comunidade (0.9.52)

    /**
     * Quem tem medalha envia a sua foto para a Comunidade, so quando e preciso (o nucleo decide:
     * primeira vez, medalha ou foto mudou, ou uma semana sem envio). Sem medalha: nada.
     */
    private suspend fun submitCommunity(client: QtClient) {
        val l = link ?: return
        try {
            val req = client.communitySubmitRequest() ?: return
            val r = l.request(req)
            if (r is RelayResponse.Ack) client.communitySubmitSent() else Log.w(TAG, "comunidade: ${r.describe()}")
        } catch (e: CancellationException) {
            throw e
        } catch (e: Exception) {
            Log.w(TAG, "comunidade: ${e.safeMsg()}")
        }
    }

    /**
     * Abre o ecra Comunidade: mostra logo a lista guardada e so depois pergunta ao relay. Poupa
     * trafego: primeiro so o numero da lista; igual ao guardado, nada mais desce. Mudou: o indice
     * e so as fotos novas. Sem lista no relay (ou sem rede), fica a guardada.
     */
    fun openCommunity() {
        _ui.update { it.copy(showCommunity = true, communityLoading = true) }
        io {
            val client = qt ?: return@io
            showCommunity(client)
            try {
                val l = link ?: return@io
                val v = l.request(client.relayRequestCommunityVersion())
                if (v is RelayResponse.CommunityVersion && v.version != 0uL && v.version != client.communityCachedVersion()) {
                    val ix = l.request(client.relayRequestCommunityIndex())
                    if (ix is RelayResponse.CommunityIndex) client.communityApplyIndex(ix.version, ix.data)
                    showCommunity(client)
                }
                // As fotos que faltam (lista nova, ou uma descarga que ficou a meio).
                var want = client.communityMissingPhotos()
                var rounds = 0
                while (want.isNotEmpty() && rounds++ < COMMUNITY_MAX_ROUNDS) {
                    val r = l.request(client.relayRequestCommunityPhotos(want.take(COMMUNITY_PHOTOS_PER_REQUEST)))
                    if (r !is RelayResponse.CommunityPhotos || r.photos.isEmpty()) break
                    for (p in r.photos) client.communityPutPhoto(p.hash, p.data)
                    want = client.communityMissingPhotos()
                }
                showCommunity(client)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "comunidade: ${e.safeMsg()}")
            } finally {
                _ui.update { it.copy(communityLoading = false) }
            }
        }
    }

    fun closeCommunity() = _ui.update { it.copy(showCommunity = false, community = emptyList()) }

    private fun showCommunity(client: QtClient) {
        val members = runCatching { client.communityMembers() }.getOrDefault(emptyList())
            .map { CommunityMemberUi(it.badge.toInt(), it.photo?.let { p -> ProfilePhoto.decode(p) }) }
        _ui.update { if (it.showCommunity) it.copy(community = members) else it }
    }

    /** Badges (o meu e os dos contactos), ja verificados pelo nucleo. */
    private fun refreshBadges(client: QtClient) {
        try {
            val map = HashMap<String, Int>()
            for (c in _ui.value.contacts) {
                val b = client.badgeOf(c.contactId).toInt()
                if (b != Badges.NONE) map[c.contactId] = b
            }
            val mine = client.badgeMine().toInt()
            val mineChanged = mine != _ui.value.myBadge
            if (map != _ui.value.badges || mineChanged) _ui.update { it.copy(badges = map, myBadge = mine) }
            // O meu badge mudou (ou chegou): a copia de recuperacao passa a leva-lo (0.9.29; antes
            // so se refazia quando mudavam os contactos e o badge podia ficar de fora). O Rust so
            // envia se a copia mudou.
            if (mineChanged) scheduleBackup()
        } catch (e: Exception) {
            Log.w(TAG, "badge: ${e.safeMsg()}")
        }
    }

    private fun refreshPhotos(client: QtClient) = synchronized(photoCache) {
        try {
            fun show(key: String, bytes: ByteArray?): androidx.compose.ui.graphics.ImageBitmap? {
                if (bytes == null) return null
                val h = bytes.contentHashCode()
                photoCache[key]?.let { if (it.first == h) return it.second }
                return ProfilePhoto.decode(bytes)?.also { photoCache[key] = h to it }
            }
            val map = HashMap<String, androidx.compose.ui.graphics.ImageBitmap>()
            for (c in _ui.value.contacts) show(c.contactId, client.profilePhotoOf(c.contactId))?.let { map[c.contactId] = it }
            val mine = show(MY_PHOTO, client.profilePhotoMine())
            photoCache.keys.retainAll(map.keys + (if (mine != null) setOf(MY_PHOTO) else emptySet()))
            val wait = client.profilePhotoNextChangeMs()
            _ui.update { it.copy(photos = map, myPhoto = mine, photoNextChangeMs = wait) }
        } catch (e: Exception) {
            Log.w(TAG, "foto: ${e.safeMsg()}")
        }
    }

    /** Foto ja reduzida, a espera de "Aplicar". Nada vai para a base de dados antes disso. */
    @Volatile private var pendingPhoto: ByteArray? = null

    /**
     * Foto escolhida na galeria (ate 20 MB): reduzida aqui e mostrada para confirmar. So
     * "Aplicar" a guarda e envia (e conta para as 72 h). Ate a 0.9.10 era aplicada logo ao
     * escolher, sem se ver nada, e quem tentava outra ficava preso nas 72 h.
     */
    fun previewProfilePhoto(uri: android.net.Uri) = io {
        if (qt == null) return@io
        try {
            val bytes = ProfilePhoto.prepare(getApplication(), uri)
            val img = ProfilePhoto.decode(bytes) ?: throw java.io.IOException("foto ilegivel")
            pendingPhoto = bytes
            _ui.update { it.copy(photoPreview = img) }
        } catch (e: PhotoTooBigException) {
            error(s(R.string.t_a_foto_tem_mais_de_20))
        } catch (e: java.io.IOException) {
            error(s(R.string.t_nao_foi_possivel_ler_essa_imagem))
        }
    }

    /** "Aplicar": guarda a foto, envia-a aos contactos e comeca a contar as 72 h. */
    fun applyProfilePhoto() = io {
        val client = qt ?: return@io
        val bytes = pendingPhoto ?: return@io
        try {
            if (client.profilePhotoSet(bytes, _ui.value.contacts.map { it.contactId }) > 0u) flushOutbox()
            pendingPhoto = null
            _ui.update { it.copy(photoPreview = null, notice = s(R.string.photo_updated)) }
        } catch (e: QtException.InvalidInput) {
            pendingPhoto = null
            _ui.update { it.copy(photoPreview = null) }
            error(if (e.field == "photo_wait") s(R.string.photo_wait) else s(R.string.photo_invalid))
        }
        refreshPhotos(client)
    }

    /** "Cancelar" (ou fechar a janela): esquece a foto escolhida. */
    fun cancelProfilePhoto() {
        pendingPhoto = null
        if (_ui.value.photoPreview != null) _ui.update { it.copy(photoPreview = null) }
    }

    fun dismissNotice() = _ui.update { it.copy(notice = null) }

    /** Tira a minha foto (os contactos deixam de a ver). */
    fun removeProfilePhoto() = io {
        val client = qt ?: return@io
        if (client.profilePhotoRemove(_ui.value.contacts.map { it.contactId }) > 0u) flushOutbox()
        refreshPhotos(client)
    }

    /** Interruptor "Mostrar quando estou online". Desligado: nao mostro o meu nem vejo o dos outros. */
    fun setPresence(on: Boolean) {
        prefs.edit().putBoolean("presence", on).apply()
        _ui.update { it.copy(presenceOn = on, online = if (on) it.online else emptySet()) }
        io {
            val client = qt ?: return@io
            syncPresence(client)
            if (on && visible) presenceAnnounce(true)
        }
    }

    private fun refreshOnline(client: QtClient) {
        val on = client.presenceOnline().toSet()
        if (on != _ui.value.online) _ui.update { it.copy(online = on) }
    }

    /**
     * Com a app aberta: de minuto a minuto atualiza quem esta online (um "online" expira
     * sozinho ao fim de 5 min sem batimento) e, de 4 em 4 min, manda o batimento a quem
     * esta online.
     */
    private suspend fun presenceLoop() {
        var lastBeat = SystemClock.elapsedRealtime()
        while (currentCoroutineContext().isActive) {
            delay(PRESENCE_TICK_MS)
            val client = qt ?: continue
            if (!visible || link == null || _ui.value.locked) continue
            try {
                if (SystemClock.elapsedRealtime() - lastBeat >= presenceHeartbeatMs()) {
                    lastBeat = SystemClock.elapsedRealtime()
                    if (client.presenceHeartbeat() > 0u) flushOutbox()
                }
                refreshOnline(client)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "presenca: ${e.safeMsg()}")
            }
        }
    }

    // ------------------------------------------------------------------- contactos

    /**
     * Grava a lista de contactos. `false` se nao gravou: a lista guardada nao abriu nesta
     * sessao (mostra o aviso; gravar por cima apagava-a) ou a base de dados ja fechou.
     */
    private fun saveContacts(list: List<Contact>): Boolean {
        if (contactsBroken) {
            _ui.update { it.copy(contactsUnreadable = true) }
            return false
        }
        val ck = contactsKey ?: return false
        contactStore.save(list, ck)
        return true
    }

    /** "Fechar" no aviso dos contactos: nada muda (continua sem gravar ate reabrir a app). */
    fun dismissContactsUnreadable() = _ui.update { it.copy(contactsUnreadable = false) }

    /**
     * "Comecar uma lista nova": o ficheiro que nao abre fica guardado a parte (cifrado) e a
     * lista recomeca vazia. A copia de recuperacao passa a ter so os contactos novos.
     */
    fun startNewContactList() = io {
        contactStore.quarantine()
        contactsBroken = false
        _ui.update { it.copy(contactsUnreadable = false, contacts = emptyList()) }
    }

    /** Guarda o contacto. NAO inicia sessao (evita sessoes cruzadas): so ao enviar a 1.a mensagem. */
    fun addContact(nickname: String, publicId: String) = io {
        try {
            // Em minusculas: "QT1:ABC..." (como no QR) e o mesmo ID, e o contactId tem de ser igual
            // ao do nucleo (0.9.23).
            val id = publicId.trim().lowercase()
            val relayId = relayIdOfPublicId(id)               // valida o formato no Rust
            val prev = _ui.value.contacts.firstOrNull { it.publicId == id }
            val name = nickname.trim().ifBlank { prev?.nickname ?: s(R.string.t_contacto) }
            // Ja e meu contacto: guardar outra vez com outro nome e mudar o nome (0.9.72), com o mesmo
            // intervalo entre mudancas.
            if (prev != null && prev.nickname != name && prev.renameWaitMs() > 0L) {
                error(s(R.string.contact_rename_wait, renameWaitMinutes(prev.renameWaitMs())))
                return@io
            }
            val renamedAt = if (prev != null && prev.nickname != name) System.currentTimeMillis() else prev?.renamedAt ?: 0L
            val c = Contact(name, id, relayId, renamedAt)
            if (c.publicId == _ui.value.publicId) { error(s(R.string.t_esse_e_o_teu_proprio_id)); return@io }
            val list = (_ui.value.contacts.filter { it.contactId != c.contactId }) + c
            if (!saveContacts(list)) return@io
            _ui.update { it.copy(contacts = list, error = null) }
            scheduleBackup()
            qt?.let { client ->
                // Escreveu-me antes (convite) e eu adicionei-o a mao: o convite fica resolvido.
                // Antes ficava pendente e a conversa escondia o botao de ligar.
                runCatching { client.dismissIntro(c.contactId) }
                syncPresence(client)
                refreshViews(client)
            }
            transferKick.trySend(Unit)   // as imagens que ja tinha mandado descarregam agora
            flushOutbox()   // recibos que estavam a espera de saber o endereco deste contacto
        } catch (e: QtException) {
            error(s(R.string.t_public_id_invalido))
        }
    }

    /**
     * MUDAR O NOME de um contacto (0.9.72): so neste telemovel (o nome nunca sai dele, a nao ser
     * cifrado na copia da chave de recuperacao). A primeira mudanca e logo; depois, de 10 em 10
     * minutos ([CONTACT_RENAME_COOLDOWN_MS]).
     */
    fun renameContact(contactId: String, nickname: String) = io {
        val name = nickname.trim()
        val old = _ui.value.contacts.firstOrNull { it.contactId == contactId } ?: return@io
        if (name.isBlank() || name == old.nickname) return@io
        val wait = old.renameWaitMs()
        if (wait > 0L) {
            error(s(R.string.contact_rename_wait, renameWaitMinutes(wait)))
            return@io
        }
        val c = old.copy(nickname = name, renamedAt = System.currentTimeMillis())
        val list = _ui.value.contacts.map { if (it.contactId == contactId) c else it }
        if (!saveContacts(list)) return@io
        _ui.update { it.copy(contacts = list, error = null) }
        scheduleBackup()
        qt?.let { refreshViews(it) }
    }

    // ---------------------------------------------------------- safety numbers

    /** Mostra o safety number com este contacto (calculado no Rust a partir dos dois Public IDs). */
    fun showSafetyNumber(contact: Contact) = io {
        val client = qt ?: return@io
        try {
            val n = client.safetyNumber(contact.publicId)
            _ui.update { it.copy(safetyNumber = "${contact.nickname}\n\n\u200E$n") }  // LRM: em arabe os grupos nao trocam de ordem
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_calcular_o_safety, e.safeMsg()))
        }
    }

    fun dismissSafetyNumber() = _ui.update { it.copy(safetyNumber = null) }

    // ------------------------------------------------------------------ conversas

    /** Abre uma conversa: carrega as mensagens mais recentes e marca-as como lidas. */
    fun openChat(contactId: String) = io {
        val client = qt ?: return@io
        val page = client.messagesPage(contactId, null, PAGE.toUInt())
        _ui.update { it.copy(openChatId = contactId, chatMessages = page, chatHasMore = page.size == PAGE) }
        markRead(client, contactId)
    }

    fun closeChat() = _ui.update { it.copy(openChatId = null, chatMessages = emptyList(), chatHasMore = false) }

    /** Scroll ate ao topo: carrega mais uma pagina de mensagens antigas (do disco, cifrado). */
    fun loadOlder() = io {
        val client = qt ?: return@io
        val st = _ui.value
        val cid = st.openChatId ?: return@io
        if (!st.chatHasMore) return@io
        val oldest = st.chatMessages.lastOrNull()?.seq ?: return@io
        val older = client.messagesPage(cid, oldest, PAGE.toUInt())
        _ui.update {
            if (it.openChatId != cid) it
            else it.copy(chatMessages = it.chatMessages + older, chatHasMore = older.size == PAGE)
        }
    }

    // ------------------------------------------------- eliminacao (permanente)

    /**
     * ELIMINAR CONVERSA: apaga para sempre as mensagens desta conversa neste
     * aparelho (incluindo as que ainda estavam por enviar). O contacto e a
     * sessao cifrada mantem-se, por isso podem continuar a falar.
     */
    fun deleteConversation(contactId: String) = io {
        val client = qt ?: return@io
        AttachmentCache.clear()   // nada do que vai ser apagado fica decifrado em memoria
        try {
            client.deleteConversation(contactId)
            _ui.update {
                if (it.openChatId == contactId) it.copy(chatMessages = emptyList(), chatHasMore = false) else it
            }
            refreshViews(client)
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_eliminar_a_conversa, e.safeMsg()))
        }
    }

    /**
     * BLOQUEAR: as mensagens deste contacto passam a ser descartadas ao chegar (no Rust),
     * sem recibos, e deixa de ser possivel enviar-lhe. Ele nao e avisado. A conversa fica.
     */
    fun blockContact(contactId: String) = io {
        val client = qt ?: return@io
        try {
            client.blockContact(contactId)
            _ui.update { it.copy(blocked = it.blocked + contactId) }
            refreshViews(client)
            scheduleBackup()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_bloquear, e.safeMsg()))
        }
    }

    /**
     * Denunciar (0.9.18): as mensagens escolhidas seguem cifradas para o operador (o Rust
     * cifra; o relay nao as le e nao guarda quem denunciou). Se o relay aceitar, bloqueia o
     * contacto. `reason`: "spam", "assedio", "ilegal" ou "outro".
     */
    fun reportContact(contactId: String, messageIds: List<String>, reason: String) = io {
        val client = qt ?: return@io
        val publicId = _ui.value.contacts.firstOrNull { it.contactId == contactId }?.publicId
            ?: runCatching { client.pendingIntro(contactId) }.getOrNull()
        if (publicId == null) {
            error(s(R.string.report_failed))
            return@io
        }
        val l = link ?: run { error(s(R.string.t_sem_ligacao_ao_servidor)); return@io }
        val outcome = try {
            // O ID ainda nao foi confirmado com as chaves do relay: confirma-se primeiro (1.2.0).
            val known = client.publicIdConfirmed(publicId) || PublicIds.confirm(client, l, publicId) == PublicIds.Result.OK
            if (!known) {
                s(R.string.report_failed)
            } else {
                when (val r = l.request(client.relayRequestReport(publicId, messageIds, reason))) {
                    is RelayResponse.Ack -> null
                    is RelayResponse.Error ->
                        if (r.reason == RELAY_UNKNOWN_REQUEST) s(R.string.t_o_servidor_ainda_nao_tem_esta) else s(R.string.t_o_servidor_respondeu, r.reason)
                    else -> s(R.string.t_resposta_inesperada_do_servidor)
                }
            }
        } catch (e: QtException) {
            Log.w("SealerRelay", "denuncia: ${e.safeMsg()}")
            s(R.string.report_failed)
        } catch (e: Exception) {
            s(R.string.t_sem_ligacao_ao_servidor)
        }
        if (outcome != null) {
            error(outcome)
            return@io
        }
        try {
            client.blockContact(contactId)
            _ui.update { it.copy(blocked = it.blocked + contactId, notice = s(R.string.report_sent)) }
            refreshViews(client)
        } catch (e: Exception) {
            _ui.update { it.copy(notice = s(R.string.report_sent)) }
        }
    }

    // ------------------------------------------------------------------- premium

    /**
     * Acao paga (fazer chamadas, criar grupos, enviar fotos, GIFs, voz e ficheiros): sem
     * premium e com o bloqueio ligado, abre o ecra Premium e devolve `true` (a acao nao segue).
     * Quem decide e o operador: pergunta-se ao relay antes de cada acao paga,
     * para o premium dado ou tirado contar logo. Sem rede, fica o ultimo estado conhecido.
     */
    private suspend fun premiumBlocked(): Boolean {
        val c = qt
        val l = link
        if (c != null && l != null) refreshPremium(c, l)
        val u = _ui.value
        if (!u.premiumLock || u.premium) return false
        _ui.update { it.copy(showPremium = true) }
        return true
    }

    fun openPremium() {
        _ui.update { it.copy(showPremium = true) }
        io { val c = qt ?: return@io; val l = link ?: return@io; refreshPremium(c, l) }
    }
    fun closePremium() = _ui.update { it.copy(showPremium = false) }

    /**
     * Premium agora: o que o relay diz, pelo relogio dele (0.9.23). Antes contava o relogio do
     * telemovel: adiantar ou atrasar a hora mudava o que a app mostrava. So um relay antigo
     * (sem `active`) usa o relogio do telemovel.
     */
    private fun premiumNow(until: Long, active: Boolean?): Boolean = active ?: (until > System.currentTimeMillis())

    /** Ultimo estado que o relay deu (antes de ele responder outra vez). */
    private fun premiumCached(): Boolean {
        val until = prefs.getLong(PREF_PREMIUM_UNTIL, 0)
        val active = if (prefs.contains(PREF_PREMIUM_ACTIVE)) prefs.getBoolean(PREF_PREMIUM_ACTIVE, false) else null
        return premiumNow(until, active)
    }

    /**
     * Pergunta ao relay ate quando esta conta tem premium e se o operador ligou o bloqueio (ao
     * ligar, ao abrir o ecra Premium e antes de cada acao paga).
     */
    private suspend fun refreshPremium(client: QtClient, l: RelayLink) {
        try {
            // Com um anexo a frente, o tempo da fila nao conta para o relay, mas a pessoa esta a espera.
            val r = withTimeoutOrNull(2 * PREMIUM_TIMEOUT_MS) { l.request(client.relayRequestPremiumStatus(), PREMIUM_TIMEOUT_MS) }
            if (r is RelayResponse.Premium) {
                val until = r.untilMs.toLong()
                val active = r.active
                val ed = prefs.edit().putLong(PREF_PREMIUM_UNTIL, until).putBoolean(PREF_PREMIUM_ENFORCED, r.enforced)
                if (active != null) ed.putBoolean(PREF_PREMIUM_ACTIVE, active) else ed.remove(PREF_PREMIUM_ACTIVE)
                ed.apply()
                _ui.update { it.copy(premiumUntil = until, premium = premiumNow(until, active), premiumLock = r.enforced) }
            }
        } catch (e: Exception) {
            // Sem rede: fica o ultimo estado conhecido.
        }
    }

    /** O relay recusou um anexo ou uma chamada por falta de premium: mostra o ecra Premium. */
    private fun premiumRefused() {
        _ui.update { it.copy(showPremium = true) }
        io { val c = qt ?: return@io; val l = link ?: return@io; refreshPremium(c, l) }
    }

    // ------------------------------------------------------------ chave de recuperacao

    /** O que fazer depois de confirmar que e o dono (codigo da app ou bloqueio do telemovel). */
    private enum class RecoveryAction { SHOW, CREATE }
    @Volatile private var pendingRecovery: RecoveryAction? = null

    /**
     * Ver ou gerar as 12 palavras so depois de confirmar que e o dono (0.9.23): com o bloqueio
     * da app, o codigo dela; sem ele, o bloqueio do telemovel. Quem pegasse no telemovel
     * desbloqueado podia ver as palavras e levar a conta. Telemovel sem bloqueio nenhum: segue.
     */
    fun recoveryCreate() = recoveryAuth(RecoveryAction.CREATE)

    /** Mostra de novo as palavras atuais (depois de confirmar). */
    fun recoveryShow() = recoveryAuth(RecoveryAction.SHOW)

    private fun recoveryAuth(action: RecoveryAction) = io {
        pendingRecovery = action
        when {
            _ui.value.lockEnabled -> _ui.update { it.copy(recoveryAskCode = true) }
            bio.deviceAuthAvailable() -> bioChannel.send(BioRequest(BioPurpose.RECOVERY, null))
            else -> recoveryAuthorized()
        }
    }

    /** O codigo da app escrito na janela da chave de recuperacao. */
    fun recoveryWithCode(code: String) = io {
        val action = pendingRecovery
        _ui.update { it.copy(recoveryAskCode = false) }
        val wait = lockWaitMs()
        if (wait > 0) { pendingRecovery = null; error(waitMessage(wait)); return@io }
        try {
            codeAttempt { storageKeys.storageKeyWithCode(code) }.fill(0)
            resetFails()
            pendingRecovery = action
            recoveryAuthorized()
        } catch (e: QtException.Crypto) {
            pendingRecovery = null
            val w = registerFail()
            error(s(R.string.t_codigo_errado) + (if (w > 0) " " + waitMessage(w) else ""))
        } catch (e: QtException.InvalidInput) {
            pendingRecovery = null
            error(s(R.string.t_o_codigo_tem_pelo_menos_digitos, minCodeLen()))
        } catch (e: Exception) {
            pendingRecovery = null
            error(s(R.string.t_nao_foi_possivel_desbloquear, e.safeMsg()))
        }
    }

    /** Cancelou a confirmacao (janela do codigo ou do telemovel). */
    fun recoveryCancelAuth() {
        pendingRecovery = null
        _ui.update { it.copy(recoveryAskCode = false) }
    }

    /** Confirmado: faz o que estava pedido. */
    fun recoveryAuthorized() = io {
        when (pendingRecovery.also { pendingRecovery = null }) {
            RecoveryAction.SHOW -> recoveryShowNow()
            RecoveryAction.CREATE -> recoveryCreateNow()
            null -> {}
        }
    }

    /** Gera 12 palavras novas (as antigas deixam de servir) e mostra-as. Argon2: fora da UI. */
    private fun recoveryCreateNow() {
        val client = qt ?: return
        _ui.update { it.copy(recoveryBusy = true) }
        try {
            val words = client.recoveryEnable()
            _ui.update { it.copy(recoveryOn = true, recoveryWords = words, recoveryBusy = false) }
        } catch (e: Exception) {
            _ui.update { it.copy(recoveryBusy = false) }
            error(s(R.string.recovery_failed))
        }
    }

    private fun recoveryShowNow() {
        val words = qt?.recoveryWords() ?: return
        _ui.update { it.copy(recoveryWords = words) }
    }

    /** As palavras foram escritas (e confirmadas): esconde-as e envia a copia ja. */
    fun recoveryWritten() {
        _ui.update { it.copy(recoveryWords = null) }
        scheduleBackup(force = true, delayMs = 0)
    }

    fun recoveryHide() = _ui.update { it.copy(recoveryWords = null) }

    /** Desliga: o relay apaga a copia e as palavras deixam de servir. */
    fun recoveryDisable() = io {
        val client = qt ?: return@io
        val l = link ?: run { error(s(R.string.t_sem_ligacao_ao_servidor)); return@io }
        _ui.update { it.copy(recoveryBusy = true) }
        try {
            var r = l.request(client.relayRequestBackupDeleteSigned())
            // Um relay antigo nao conhece o pedido assinado: o de antes (1.2.0).
            if (r is RelayResponse.Error) r = l.request(client.relayRequestBackupDelete())
            if (r !is RelayResponse.Ack) throw IllegalStateException(r.describe())
            client.recoveryDisable()
            _ui.update { it.copy(recoveryOn = false, recoveryWords = null, recoveryBusy = false) }
        } catch (e: Exception) {
            _ui.update { it.copy(recoveryBusy = false) }
            error(s(R.string.t_sem_ligacao_ao_servidor))
        }
    }

    private var backupJob: Job? = null

    /**
     * Copia de recuperacao: refeita pouco depois de os contactos ou os bloqueados mudarem (e
     * ao abrir a app). O Rust so devolve pedidos se o conteudo mudou (ou com [force]).
     */
    private fun scheduleBackup(force: Boolean = false, delayMs: Long = BACKUP_DELAY_MS) {
        if (!_ui.value.recoveryOn) return
        // Lista de contactos por ler: a copia teria uma lista vazia (e apagava a boa no relay).
        if (contactsBroken) return
        backupJob?.cancel()
        backupJob = viewModelScope.launch(Dispatchers.IO) {
            delay(delayMs)
            val client = qt ?: return@launch
            val l = link ?: return@launch
            try {
                val contacts = _ui.value.contacts.map { BackupContact(it.nickname, it.publicId) }
                val up = client.recoveryBackup(contacts, force)
                if (up.requests.isEmpty()) return@launch
                for (req in up.requests) {
                    val r = l.request(req)
                    if (r !is RelayResponse.Ack) {
                        Log.w(TAG, "copia de recuperacao recusada: ${r.describe()}")
                        return@launch
                    }
                }
                client.recoveryBackupSent(up.digest)
                Log.d(TAG, "copia de recuperacao enviada (${up.requests.size} parte(s))")
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "copia de recuperacao: ${e.safeMsg()}")
            }
        }
    }

    /**
     * RECUPERAR (telemovel sem conta): confere as palavras, vai buscar a copia ao relay (com
     * uma chave temporaria), instala a mesma identidade e os contactos e liga-se. As sessoes
     * com os contactos recomecam sozinhas (`sessionsToRestart`).
     */
    fun restoreAccount(words: List<String>) = io {
        val client = qt ?: return@io
        _ui.update { it.copy(recoveryBusy = true, error = null) }
        try {
            try {
                client.recoveryPrepare(words)
            } catch (e: QtException) {
                error(s(R.string.recovery_bad_words)); return@io
            }
            // A copia esta em todos os relays: se o primeiro nao responder, pergunta-se ao seguinte.
            val first = Relays.home(prefs)
            var found: Pair<RelayInfo, List<ByteArray>>? = null
            var failure = R.string.t_sem_ligacao_ao_servidor
            for (relay in listOf(first) + Relays.all.filter { it.name != first.name }) {
                val l = RelayLink(client, relay.url, relay.pin.ifBlank { null })
                try {
                    val parts = mutableListOf<ByteArray>()
                    var total = 1
                    while (parts.size < total) {
                        val request = client.relayRequestBackupGet(parts.size.toUInt())
                        val r = withTimeoutOrNull(RECOVERY_TRY_MS) { l.request(request) } ?: break
                        when (r) {
                            is RelayResponse.BackupPart -> { total = r.parts.toInt(); parts += r.data }
                            is RelayResponse.BackupNotFound -> { error(s(R.string.recovery_not_found)); return@io }
                            else -> { failure = R.string.t_resposta_inesperada_do_servidor; break }
                        }
                    }
                    if (parts.size >= total) { found = relay to parts; break }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.w(TAG, "recuperacao: ${relay.name} sem resposta")
                } finally {
                    l.shutdown()
                }
            }
            val (relay, parts) = found ?: run { error(s(failure)); return@io }
            val acc = try {
                client.recoveryRestore(parts)
            } catch (e: QtException) {
                error(s(R.string.recovery_bad_backup)); return@io
            }
            val list = acc.contacts.mapNotNull { c ->
                runCatching { Contact(c.nickname.ifBlank { s(R.string.t_contacto) }, c.publicId, relayIdOfPublicId(c.publicId)) }.getOrNull()
            }
            // A conta fica no relay que respondeu; se viver noutro que esteja de pe, o registo diz
            // qual e a app muda (`moveRelay`).
            Relays.setHome(prefs, relay.name)
            runCatching { client.callSetRelay(Relays.callName(prefs)) }
            _ui.update { it.copy(relayUrl = relay.url, relayKeyHex = relay.pin) }
            // A copia substitui a lista; se a lista guardada nao abria, fica guardada a parte.
            if (contactsBroken) { contactStore.quarantine(); contactsBroken = false }
            newAccountPresenceOff()   // como numa conta nova, neste telemovel
            if (!saveContacts(list)) return@io
            val blocked = client.blockedContacts().toSet()
            _ui.update {
                it.copy(
                    hasIdentity = true, publicId = acc.publicId, contacts = list,
                    blocked = blocked, recoveryOn = true, contactsUnreadable = false,
                    notice = s(R.string.recovery_restored),
                )
            }
            refreshViews(client)
            startLink()
            // Presenca, fotos e o meu badge (vem na copia): sem isto o badge so aparecia depois
            // de reiniciar a app (0.9.22), porque so o arranque da app fazia esta sincronizacao.
            syncPresence(client)
        } finally {
            _ui.update { it.copy(recoveryBusy = false) }
        }
    }

    fun unblockContact(contactId: String) = io {
        val client = qt ?: return@io
        try {
            client.unblockContact(contactId)
            _ui.update { it.copy(blocked = it.blocked - contactId) }
            refreshViews(client)
            transferKick.trySend(Unit)
            scheduleBackup()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_desbloquear_2, e.safeMsg()))
        }
    }

    /**
     * ACEITAR CONVITE: quem me escreveu mandou o seu Public ID (cifrado, verificado no Rust
     * contra a identidade da sessao), por isso nao e preciso escreve-lo. Fica nos contactos.
     */
    fun acceptInvite(contactId: String, nickname: String) = io {
        val client = qt ?: return@io
        try {
            val publicId = client.pendingIntro(contactId) ?: run { error(s(R.string.t_este_convite_ja_nao_esta_disponivel)); return@io }
            val c = Contact(nickname.trim().ifBlank { s(R.string.t_contacto_2, contactId.take(4)) }, publicId, relayIdOfPublicId(publicId))
            val list = _ui.value.contacts.filter { it.contactId != c.contactId } + c
            if (!saveContacts(list)) return@io
            client.dismissIntro(contactId)
            _ui.update { it.copy(contacts = list, invites = it.invites - contactId) }
            scheduleBackup()
            syncPresence(client)
            refreshViews(client)
            transferKick.trySend(Unit)   // as imagens que vinham no convite descarregam agora
            flushOutbox()   // recibos que estavam a espera de saber o endereco deste contacto
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_aceitar_o_convite, e.safeMsg()))
        }
    }

    /** RECUSAR CONVITE: apaga a conversa e a sessao (se voltar a escrever, aparece outro convite). */
    fun declineInvite(contactId: String) = deleteContact(contactId)

    /** Aceitou os termos de utilizacao e a politica de privacidade (ecra inicial). */
    fun acceptTerms() {
        prefs.edit().putInt("terms_version", TERMS_VERSION).apply()
        _ui.update { it.copy(termsAccepted = true) }
    }

    /**
     * APAGAR CONTACTO: apaga para sempre as mensagens, o que estava por enviar,
     * as chaves da sessao cifrada e o proprio contacto. Antes de apagar as chaves, avisa o
     * outro lado ("sessao terminada", sem nada no ecra dele): a app dele apaga a sessao e a
     * proxima mensagem dele abre uma nova (aqui aparece como convite). Sem o aviso, ele
     * continuava a cifrar com a sessao antiga e as mensagens perdiam-se. Bloqueado: nao avisa.
     */
    fun deleteContact(contactId: String) = io {
        val client = qt ?: return@io
        AttachmentCache.clear()   // nada do que vai ser apagado fica decifrado em memoria
        try {
            // Endereco no relay: do contacto ou, num convite recusado, do Public ID que ele mandou.
            val relayId = _ui.value.contacts.firstOrNull { it.contactId == contactId }?.relayId
                ?: client.pendingIntro(contactId)?.let { runCatching { relayIdOfPublicId(it) }.getOrNull() }
            // Primeiro o Rust (mensagens + chaves + aviso na outbox), na mesma transacao; depois a lista.
            if (relayId != null) client.deleteContactNotify(contactId, relayId) else client.deleteContact(contactId)
            val list = _ui.value.contacts.filter { it.contactId != contactId }
            saveContacts(list)   // com a lista guardada por ler, nao grava (e mostra o aviso)
            _ui.update {
                it.copy(
                    contacts = list,
                    openChatId = if (it.openChatId == contactId) null else it.openChatId,
                    chatMessages = if (it.openChatId == contactId) emptyList() else it.chatMessages,
                    chatHasMore = if (it.openChatId == contactId) false else it.chatHasMore,
                )
            }
            syncPresence(client)
            refreshViews(client)
            flushOutbox()   // o aviso "sessao terminada" (fica na outbox se nao houver rede)
            scheduleBackup()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_apagar_o_contacto, e.safeMsg()))
        }
    }

    /**
     * APAGAR TODOS OS DADOS: identidade, chaves, contactos, conversas e
     * definicoes deste aparelho. Irreversivel: o teu ID deixa de existir.
     */
    /**
     * Apaga a conta: primeiro no relay (bundle de chaves publicas e mensagens em espera),
     * depois tudo deste telemovel. Se nao for possivel apagar no relay (sem rede, relay
     * antigo), nao apaga nada e pergunta ([UiState.wipeServerFailed]). Com [localOnly], o
     * utilizador aceitou apagar so deste telemovel: o que ficou no relay apaga-se sozinho
     * (o bundle ao fim de 90 dias, as mensagens ao fim de 30).
     */
    fun wipeAllData(localOnly: Boolean = false) = io {
        val client = qt ?: return@io
        _ui.update { it.copy(wipeServerFailed = null) }
        // A partir daqui a conta ja nao se volta a registar, a nao ser que nao se apague.
        wiping = true
        stopRegister()
        if (!localOnly) {
            val problem = deleteOnRelay(client)
            if (problem != null) {
                wiping = false
                _ui.update { it.copy(wipeServerFailed = problem) }
                link?.let { l -> registerJob = viewModelScope.launch(Dispatchers.IO) { registerLoop(client, l, publish = false) } }
                return@io
            }
        }
        try {
            poller?.cancel()
            link?.shutdown()
            link = null
            transferJob?.cancel()
            client.deleteIdentity()          // secure_delete + VACUUM no Rust (e os ficheiros dos anexos)
            Push.deleteToken(getApplication())   // a Google esquece este telemovel (o relay ja apagou o token)
            // Depois apaga os ficheiros e as chaves (incluindo o bloqueio) e abre um armazenamento novo.
            resetStorage()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_apagar_os_dados, e.safeMsg()))
        } finally {
            wiping = false
            registrationDone()
        }
    }

    fun dismissWipeServerFailed() = _ui.update { it.copy(wipeServerFailed = null) }

    /** Pede ao relay para apagar a conta. `null` se apagou; senao, o motivo (para mostrar). */
    private suspend fun deleteOnRelay(client: QtClient): String? {
        val l = link ?: return s(R.string.t_sem_ligacao_ao_servidor)
        return try {
            when (val r = l.request(client.relayRequestDeleteAccount())) {
                is RelayResponse.Ack -> null
                is RelayResponse.Error ->
                    if (r.reason == RELAY_UNKNOWN_REQUEST) s(R.string.t_o_servidor_ainda_nao_tem_esta) else s(R.string.t_o_servidor_respondeu, r.reason)
                else -> s(R.string.t_resposta_inesperada_do_servidor)
            }
        } catch (e: Exception) {
            s(R.string.t_sem_ligacao_ao_servidor)
        }
    }

    fun setReadReceipts(on: Boolean) {
        prefs.edit().putBoolean("read_receipts", on).apply()
        _ui.update { it.copy(readReceipts = on) }
    }

    private suspend fun markRead(client: QtClient, contactId: String) {
        // "Visto" so para contactos: a quem ainda nao aceitei (convite) nao se diz que li.
        val receipts = _ui.value.readReceipts && _ui.value.contacts.any { it.contactId == contactId }
        if (client.markConversationRead(contactId, receipts) > 0u) {
            flushOutbox()
        }
        refreshViews(client)
    }

    /**
     * Recarrega a lista de conversas e as mensagens mais recentes da conversa aberta (estados
     * ✓/✓✓, reacoes e mensagens novas). So relê ate REFRESH_MAX mensagens, mesmo que o
     * utilizador tenha subido muito na conversa: as mais antigas ficam como estavam (ver
     * `mergeWindow`; as que mudam la em cima sao relidas uma a uma, `refreshMessages`).
     */
    private fun refreshViews(client: QtClient) {
        val st = _ui.value
        val cid = st.openChatId
        val n = st.chatMessages.size.coerceIn(PAGE, REFRESH_MAX)
        val window = if (cid != null) client.messagesPage(cid, null, n.toUInt()) else null
        val invites = client.pendingIntros().toSet()
        val groups = client.groups()
        val groupInvites = runCatching { client.groupInvites() }.getOrDefault(emptyList())
        val online = client.presenceOnline().toSet()
        // Quem anunciou que tem video chega como mensagem: o botao da videochamada aparece.
        val video = runCatching { client.callVideoContacts().toSet() }.getOrDefault(emptySet())
        // Lida antes do update: a funcao do update pode correr mais de uma vez (concorrencia).
        val conversations = client.conversations()
        _ui.update {
            it.copy(
                invites = invites,
                groups = groups,
                groupInvites = groupInvites,
                online = online,
                videoContacts = video,
                conversations = conversations,
                chatMessages = if (window != null && it.openChatId == cid) mergeWindow(window, it.chatMessages, n) else it.chatMessages,
            )
        }
    }

    /** Janela nova (as `n` mais recentes) + as mais antigas que ja estavam carregadas. */
    private fun mergeWindow(fresh: List<ChatMessage>, current: List<ChatMessage>, n: Int): List<ChatMessage> {
        if (fresh.size < n) return fresh   // a conversa inteira cabe na janela
        val oldest = fresh.last().seq
        return fresh + current.filter { it.seq < oldest }
    }

    /** Rele mensagens concretas da conversa aberta (ex.: reacao ou recibo numa mensagem antiga). */
    private fun refreshMessages(client: QtClient, conversationId: String, ids: Collection<String>) {
        if (ids.isEmpty() || _ui.value.openChatId != conversationId) return
        val loaded = _ui.value.chatMessages.map { it.messageId }.toSet()
        val updated = ids.filter { it in loaded }.mapNotNull { id -> runCatching { client.message(conversationId, id) }.getOrNull() }
            .associateBy { it.messageId }
        if (updated.isEmpty()) return
        _ui.update {
            if (it.openChatId != conversationId) it
            else it.copy(chatMessages = it.chatMessages.map { m -> updated[m.messageId] ?: m })
        }
    }

    // ---------------------------------------------------------------------- enviar

    fun send(contact: Contact, text: String) = io {
        tryNow()
        val client = qt ?: return@io
        val bytes = text.trim().toByteArray(Charsets.UTF_8)
        if (bytes.isEmpty() || bytes.size > MAX_TEXT_BYTES) {
            unsent(contact.contactId, text)
            error(s(R.string.t_mensagem_vazia_ou_maior_que_bytes, MAX_TEXT_BYTES)); return@io
        }
        try {
            ensureSession(client, contact)
            // Numa so transacao no Rust: ratchet avanca + mensagem guardada + envelope na outbox.
            client.sendText(contact.contactId, text.trim())
        } catch (e: Exception) {
            unsent(contact.contactId, text)
            error(s(R.string.t_nao_foi_possivel_enviar_2, e.safeMsg()))
            return@io
        }
        refreshViews(client)
        flushOutbox()
    }

    /** A mensagem nao ficou guardada: o texto volta a caixa de escrita (antes perdia-se). */
    private fun unsent(conversationId: String, text: String) = _ui.update { it.copy(unsentText = conversationId to text) }

    fun draftRestored() { if (_ui.value.unsentText != null) _ui.update { it.copy(unsentText = null) } }

    /** Envia uma mensagem de voz gravada (`file` e apagado no fim, cifrado ou nao). */
    fun sendVoice(contact: Contact, file: File, durationMs: Long) = sendVoiceTo(contact.contactId, file, durationMs)

    /**
     * Voz para uma conversa a dois ou de grupo ("g:..."). Gratis desde a 0.9.73 (decisao do Nuno):
     * as contas sem premium enviam texto e mensagens de voz ate 10 s; fotos, GIFs e ficheiros sao pagos.
     */
    fun sendVoiceTo(conversationId: String, file: File, durationMs: Long) = io {
        tryNow()
        val client = qt ?: run { file.delete(); return@io }
        try {
            prepareTarget(client, conversationId)
            client.attachmentCreate(conversationId, file.path, VOICE_MIME, durationMs.coerceIn(1L, VOICE_MAX_MS).toUInt(), 0u)
            refreshViews(client)
            transferKick.trySend(Unit)
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_enviar_a_mensagem, e.safeMsg()))
        } finally {
            file.delete()
        }
    }

    /** Reagir com um emoji a uma mensagem (vazio = retirar a minha reacao). */
    fun react(contactId: String, messageId: String, emoji: String) = io {
        tryNow()
        val client = qt ?: return@io
        try {
            client.react(contactId, messageId, emoji)
            refreshViews(client)
            refreshMessages(client, contactId, listOf(messageId))
            flushOutbox()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_reagir, e.safeMsg()))
        }
    }

    // ---------------------------------------------------------------------- grupos
    //
    // Envio a cada membro (ver ffi/src/groups.rs): o relay so ve envelopes 1 a 1. Para
    // escrever no grupo e preciso ter sessao com cada membro; quem ainda nao a tem fica
    // de fora ate a sessao abrir (normalmente no envio seguinte).

    /** Abre sessao com quem ainda nao a tem (bundle no relay). Quem falhar fica para depois. */
    private suspend fun ensureSessions(client: QtClient, publicIds: List<String>) {
        val l = link ?: return
        for (pid in publicIds) {
            val cid = pid.substring(4, 68)
            if (cid in _ui.value.blocked || client.hasSession(cid)) continue
            try {
                val r = l.request(client.relayRequestFetchBundle(relayIdOfPublicId(pid)))
                if (r is RelayResponse.Bundle) client.startSession(pid, peerBundleFromRelayBytes(r.bytes))
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                Log.w(TAG, "sessao com membro do grupo: ${e.safeMsg()}")
            }
        }
    }

    /** NOVO GRUPO: eu (administrador) + ate 9 contactos. Abre a conversa do grupo. */
    fun createGroup(name: String, members: List<Contact>) = io {
        tryNow()
        if (premiumBlocked()) return@io
        val client = qt ?: return@io
        try {
            ensureSessions(client, members.map { it.publicId })
            val g = client.groupCreate(name.trim(), members.map { it.publicId })
            refreshViews(client)
            flushOutbox()
            openChat(g.conversationId)
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_criar_o_grupo, e.safeMsg()))
        }
    }

    fun sendGroup(groupId: String, text: String) = io {
        tryNow()
        val client = qt ?: return@io
        val conv = _ui.value.groups.firstOrNull { it.groupId == groupId }?.conversationId
        val bytes = text.trim().toByteArray(Charsets.UTF_8)
        if (bytes.isEmpty() || bytes.size > MAX_TEXT_BYTES) {
            conv?.let { unsent(it, text) }
            error(s(R.string.t_mensagem_vazia_ou_maior_que_bytes, MAX_TEXT_BYTES)); return@io
        }
        try {
            ensureSessions(client, client.groupMembersNeedingSession(groupId))
            client.groupSendText(groupId, text.trim())
        } catch (e: Exception) {
            conv?.let { unsent(it, text) }
            error(s(R.string.t_nao_foi_possivel_enviar_2, e.safeMsg()))
            return@io
        }
        refreshViews(client)
        flushOutbox()
    }

    fun reactGroup(groupId: String, messageId: String, emoji: String) = io {
        tryNow()
        val client = qt ?: return@io
        try {
            ensureSessions(client, client.groupMembersNeedingSession(groupId))
            client.groupReact(groupId, messageId, emoji)
            refreshViews(client)
            client.group(groupId)?.let { refreshMessages(client, it.conversationId, listOf(messageId)) }
            flushOutbox()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_reagir, e.safeMsg()))
        }
    }

    /** MUDAR O GRUPO (so administradores): nome, membros e administradores (ate 3). */
    fun updateGroup(groupId: String, name: String, members: List<GroupMemberInput>) = io {
        val client = qt ?: return@io
        try {
            ensureSessions(client, members.map { it.publicId })
            client.groupUpdate(groupId, name.trim(), members)
            refreshViews(client)
            flushOutbox()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_mudar_o_grupo, e.safeMsg()))
        }
    }

    /**
     * ACEITAR um convite de grupo (1.2.0): quem saiu volta, com a lista de membros do convite.
     * Se ja la estou, a lista troca pela do convite.
     */
    fun acceptGroupInvite(inv: GroupInvite) = io {
        val client = qt ?: return@io
        try {
            val g = client.groupAccept(inv.groupId, inv.fromContact)
            ensureSessions(client, client.groupMembersNeedingSession(g.groupId))
            refreshViews(client)
            transferKick.trySend(Unit)   // anexos do grupo que esperavam por isto
            flushOutbox()
        } catch (e: QtException) {
            refreshViews(client)
            error(s(R.string.t_este_convite_ja_nao_esta_disponivel))
        }
    }

    /** RECUSAR um convite de grupo. Quem convidou nao e avisado. */
    fun declineGroupInvite(inv: GroupInvite) = io {
        val client = qt ?: return@io
        client.groupDecline(inv.groupId, inv.fromContact)
        refreshViews(client)
    }

    /** SAIR DO GRUPO: os outros sao avisados; a conversa fica ate ser apagada. */
    fun leaveGroup(groupId: String) = io {
        val client = qt ?: return@io
        try {
            client.groupLeave(groupId)
            refreshViews(client)
            flushOutbox()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_sair_do_grupo, e.safeMsg()))
        }
    }

    /** APAGAR GRUPO deste telemovel (sai, se ainda estiver, e apaga as mensagens). */
    fun deleteGroup(groupId: String) = io {
        val client = qt ?: return@io
        AttachmentCache.clear()   // nada do que vai ser apagado fica decifrado em memoria
        try {
            val conv = client.group(groupId)?.conversationId
            client.groupDelete(groupId)
            if (conv != null && _ui.value.openChatId == conv) closeChat()
            refreshViews(client)
            flushOutbox()
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_apagar_o_grupo, e.safeMsg()))
        }
    }

    // ---------------------------------------------------------------- imagens/GIFs

    /**
     * Envia uma imagem/GIF. `uri` vem da galeria ou e uma copia do que o teclado
     * mandou (`keyboardCopy`, apagada no fim). O ficheiro e preparado no telemovel,
     * cifrado pelo Rust e enviado em segundo plano (ver `runTransfers`).
     */
    fun sendImage(contact: Contact, uri: Uri, original: Boolean, keyboardCopy: File? = null) =
        sendImageTo(contact.contactId, uri, original, keyboardCopy)

    /** Imagem/GIF para uma conversa a dois ou de grupo ("g:..."). */
    fun sendImageTo(conversationId: String, uri: Uri, original: Boolean, keyboardCopy: File? = null) = io {
        tryNow()
        if (premiumBlocked()) { keyboardCopy?.delete(); return@io }
        val client = qt ?: run { keyboardCopy?.delete(); return@io }
        val prepared = try {
            ImagePrep.prepare(getApplication<Application>(), uri, original, keepAsIs = keyboardCopy != null)
        } catch (e: ImageTooBigException) {
            error(s(R.string.t_a_imagem_tem_mais_de_25))
            return@io
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_ler_esta_imagem))
            return@io
        } finally {
            keyboardCopy?.delete()
        }
        try {
            prepareTarget(client, conversationId)
            client.attachmentCreate(conversationId, prepared.file.path, prepared.mime, prepared.width.toUInt(), prepared.height.toUInt())
            refreshViews(client)
            transferKick.trySend(Unit)
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_enviar_a_imagem, e.safeMsg()))
        } finally {
            prepared.file.delete()
        }
    }

    /** Ficheiro (PDF, documento...) ate 25 MB, tal como esta. */
    fun sendFile(contact: Contact, uri: Uri) = sendFileTo(contact.contactId, uri)

    /** Ficheiro para uma conversa a dois ou de grupo ("g:..."). O original nao e alterado. */
    fun sendFileTo(conversationId: String, uri: Uri) = io {
        tryNow()
        if (premiumBlocked()) return@io
        val client = qt ?: return@io
        val prepared = try {
            FilePrep.prepare(getApplication<Application>(), uri)
        } catch (e: FileTooBigException) {
            error(s(R.string.t_o_ficheiro_tem_mais_de_25_2))
            return@io
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_ler_este_ficheiro))
            return@io
        }
        try {
            prepareTarget(client, conversationId)
            client.attachmentCreateFile(conversationId, prepared.file.path, prepared.mime, prepared.name)
            refreshViews(client)
            transferKick.trySend(Unit)
        } catch (e: Exception) {
            error(s(R.string.t_nao_foi_possivel_enviar_o_ficheiro, e.safeMsg()))
        } finally {
            prepared.file.delete()
        }
    }

    /**
     * Antes de criar um anexo: a dois, abre a sessao com o contacto; num grupo, abre as
     * sessoes que faltam com os membros (quem falhar fica de fora, como no texto).
     */
    private suspend fun prepareTarget(client: QtClient, conversationId: String) {
        val gid = groupIdOfConversation(conversationId)
        if (gid != null) {
            ensureSessions(client, client.groupMembersNeedingSession(gid))
        } else {
            val contact = _ui.value.contacts.firstOrNull { it.contactId == conversationId }
                ?: throw IllegalStateException(s(R.string.err_unknown_contact))
            ensureSession(client, contact)
        }
    }

    /** O anexo decifrado, so em memoria (imagem para o ecra, voz, ou ficheiro para abrir/guardar). */
    suspend fun attachmentBytes(contactId: String, messageId: String): ByteArray? = withContext(Dispatchers.IO) {
        AttachmentCache.get(contactId, messageId)?.let { return@withContext it }
        try {
            val client = qt ?: return@withContext null
            val bytes = client.attachmentRead(contactId, messageId)
            // Ficheiros (PDF...) nao ficam em cache: sao entregues a outra app ou guardados e depois apagados da memoria.
            if (client.message(contactId, messageId)?.attachment?.fileName == null) {
                AttachmentCache.put(contactId, messageId, bytes)
            }
            bytes
        } catch (e: Exception) {
            null
        }
    }

    private fun setProgress(messageId: String, p: Float?) = _ui.update {
        it.copy(transfers = if (p == null) it.transfers - messageId else it.transfers + (messageId to p))
    }

    /** Recusas do relay (ou erros do nucleo) seguidas, por anexo. So em memoria. */
    private val transferFails = java.util.concurrent.ConcurrentHashMap<String, Int>()

    /**
     * Um anexo que o relay recusa (ou que o nucleo nao consegue tratar) salta-se e os outros
     * seguem (0.9.23: antes o primeiro que falhava parava a fila toda). Ao fim de
     * [TRANSFER_MAX_TRIES] fica como falhado.
     */
    private fun transferRefused(client: QtClient, r: AttachmentRef, e: Exception) {
        setProgress(r.messageId, null)
        val n = (transferFails[r.messageId] ?: 0) + 1
        Log.w(TAG, "anexo recusado ($n/$TRANSFER_MAX_TRIES): ${e.safeMsg()}")
        if (n < TRANSFER_MAX_TRIES) { transferFails[r.messageId] = n; return }
        transferFails.remove(r.messageId)
        runCatching { client.attachmentFailed(r.contactId, r.messageId, false) }
        refreshViews(client)
    }

    /**
     * Envia e descarrega os anexos pendentes (tambem os que ficaram a meio antes de a
     * app fechar). Devolve true se algo falhou e deve ser tentado de novo. Sem rede, para logo
     * (os outros tambem falhariam); uma recusa so salta esse anexo.
     */
    private suspend fun runTransfers(): Boolean {
        var retry = false
        val client = qt ?: return false
        val l = link ?: return false
        for (r in client.attachmentsPendingUpload()) {
            val gid = groupIdOfConversation(r.contactId)
            val beforeSend: suspend () -> Unit
            if (gid != null) {
                // Grupo de que ja sai (ou apagado): o anexo nao chega a sair.
                if (client.group(gid)?.active != true) {
                    client.attachmentFailed(r.contactId, r.messageId, false)
                    refreshViews(client)
                    continue
                }
                beforeSend = { ensureSessions(client, client.groupMembersNeedingSession(gid)) }
            } else {
                if (r.contactId in _ui.value.blocked) continue   // bloqueado: nao se envia (o Rust recusaria)
                val contact = _ui.value.contacts.firstOrNull { it.contactId == r.contactId } ?: continue
                beforeSend = { ensureSession(client, contact) }
            }
            try {
                upload(client, l, r, gid, beforeSend)
                transferFails.remove(r.messageId)
            } catch (e: CancellationException) {
                throw e
            } catch (e: RelayRefusedException) {
                transferRefused(client, r, e); retry = true
            } catch (e: QtException) {
                transferRefused(client, r, e); retry = true
            } catch (e: Exception) {
                setProgress(r.messageId, null)
                return true
            }
        }
        for (r in client.attachmentsPendingDownload()) {
            try {
                download(client, l, r)
                transferFails.remove(r.messageId)
            } catch (e: CancellationException) {
                throw e
            } catch (e: RelayRefusedException) {
                transferRefused(client, r, e); retry = true
            } catch (e: QtException) {
                transferRefused(client, r, e); retry = true
            } catch (e: Exception) {
                setProgress(r.messageId, null)
                return true
            }
        }
        return retry
    }

    private suspend fun upload(client: QtClient, l: RelayLink, r: AttachmentRef, groupId: String?, beforeSend: suspend () -> Unit) {
        val cid = r.contactId
        val mid = r.messageId
        val total = client.message(cid, mid)?.attachment?.transferSize ?: return
        var start = 0uL
        if (client.attachmentBlobId(cid, mid) == null) {
            when (val resp = l.request(client.blobCreateRequest(cid, mid))) {
                is RelayResponse.BlobCreated -> client.attachmentSetBlob(cid, mid, resp.blobId, resp.token)
                is RelayResponse.Error -> {
                    client.attachmentFailed(cid, mid, false)
                    refreshViews(client)
                    if (resp.reason == relayPremiumRequiredReason()) premiumRefused() else error(relayRefusal(resp.reason))
                    return
                }
                else -> throw RelayRefusedException("resposta inesperada do relay")
            }
        } else {
            when (val resp = l.request(client.blobInfoRequest(cid, mid))) {
                is RelayResponse.BlobStatus -> start = resp.received - resp.received % CHUNK
                is RelayResponse.BlobNotFound -> {
                    // Passaram mais de 24 h sem conseguir acabar o envio.
                    client.attachmentFailed(cid, mid, false)
                    refreshViews(client)
                    return
                }
                else -> throw RelayRefusedException("resposta inesperada do relay")
            }
        }
        var offset = start
        while (offset < total) {
            val batch = generateSequence(offset) { it + CHUNK }.takeWhile { it < total }.take(uploadPace.blocks().toInt()).toList()
            val answers = timedBatch(uploadPace, l, batch.map { client.blobPutRequest(cid, mid, it) })
            if (answers.any { it !is RelayResponse.BlobStatus }) throw RelayRefusedException("bloco recusado")
            offset = batch.last() + CHUNK
            setProgress(mid, (minOf(offset, total).toDouble() / total.toDouble()).toFloat())
        }
        beforeSend()
        // A mensagem com a chave entra na outbox (num grupo, uma por membro).
        if (groupId != null) client.groupAttachmentUploaded(groupId, mid) else client.attachmentUploaded(cid, mid)
        setProgress(mid, null)
        refreshViews(client)
        flushOutbox()
    }

    /** Um lote de blocos, a contar o tempo para acertar o seguinte (1 a 4; ver `BatchPace`). */
    private suspend fun timedBatch(size: BatchPace, l: RelayLink, blocks: List<ByteArray>): List<RelayResponse> {
        val t0 = SystemClock.elapsedRealtime()
        val answers = try {
            l.requestMany(blocks)
        } catch (e: Exception) {
            size.done(blocks.size.toUInt(), BATCH_FAILED_MS)   // recomeca com um
            throw e
        }
        size.done(blocks.size.toUInt(), (SystemClock.elapsedRealtime() - t0).toULong())
        return answers
    }

    private suspend fun download(client: QtClient, l: RelayLink, r: AttachmentRef) {
        val cid = r.contactId
        val mid = r.messageId
        var have = client.attachmentDownloadedBytes(cid, mid)
        var total: ULong? = null
        while (true) {
            val t = total
            if (t != null && have >= t) break
            val offsets = if (t == null) listOf(have) else generateSequence(have) { it + CHUNK }.takeWhile { it < t }.take(downloadPace.blocks().toInt()).toList()
            for (resp in timedBatch(downloadPace, l, offsets.map { client.blobGetRequest(cid, mid, it) })) {
                when (resp) {
                    is RelayResponse.BlobData -> {
                        total = resp.size
                        have = client.attachmentWriteChunk(cid, mid, resp.offset, resp.data)
                    }
                    is RelayResponse.BlobNotFound -> {
                        client.attachmentFailed(cid, mid, true)   // expirou (24 h)
                        setProgress(mid, null)
                        refreshViews(client)
                        return
                    }
                    else -> throw RelayRefusedException("resposta inesperada do relay")
                }
            }
            val now = total
            if (now != null && now > 0uL) setProgress(mid, (have.toDouble() / now.toDouble()).toFloat())
        }
        val done = client.attachmentDownloadFinished(cid, mid)
        setProgress(mid, null)
        refreshViews(client)
        // Ja esta no telemovel (e verificado): o relay pode apagar a copia dele. Nos grupos
        // nao: os outros membros ainda a podem estar a descarregar (o relay apaga ao fim de 24 h).
        if (done.attachment?.state == AttachmentState.READY && groupIdOfConversation(cid) == null) {
            runCatching { l.request(client.blobDeleteRequest(cid, mid)) }
        }
    }

    private fun relayRefusal(reason: String): String = when {
        reason.contains("invalida") || reason.contains("desativados") ->
            s(R.string.t_o_servidor_ainda_nao_aceita_anexos)
        reason.contains("limite") -> s(R.string.att_daily_limit)
        reason.contains("espaco") -> s(R.string.att_no_space)
        else -> s(R.string.t_nao_foi_possivel_enviar_o_anexo, reason)
    }

    /**
     * Um contacto apagou-me e as chaves dele ("sessao terminada"): abre ja uma sessao nova com
     * ele, para o que estava por entregar seguir (o Rust volta a cifra-lo, com o convite).
     * Membros de grupos que nao estao nos contactos: tratados pelo ciclo das sessoes dos grupos.
     */
    /**
     * Ultima tentativa de abrir a sessao com cada contacto em [restartSessions] (1.0.4). Sem isto,
     * um contacto sem chaves no relay (ex.: apagou a conta) gastava um pedido de bundle a cada
     * mensagem recebida, e o relay recusava os pedidos (limite de bundles da conta).
     */
    private val restartTriedAt = java.util.concurrent.ConcurrentHashMap<String, Long>()

    private suspend fun restartSessions(client: QtClient) {
        val ids = client.sessionsToRestart()
        if (ids.isEmpty()) return
        var started = false
        // Membros dos grupos que nao estao nos contactos (1.0.4): o endereco vem do Public ID.
        val members by lazy {
            runCatching { client.groups().filter { it.active }.flatMap { it.members }.associate { it.contactId to it.publicId } }
                .getOrDefault(emptyMap())
        }
        val now = SystemClock.elapsedRealtime()
        for (cid in ids) {
            if (cid in _ui.value.blocked) continue
            val last = restartTriedAt[cid]
            if (last != null && now - last < RESTART_RETRY_MS) continue
            val c = _ui.value.contacts.firstOrNull { it.contactId == cid }
                ?: members[cid]?.let { pid -> runCatching { Contact(s(R.string.t_contacto), pid, relayIdOfPublicId(pid)) }.getOrNull() }
                ?: continue
            restartTriedAt[cid] = now
            try {
                ensureSession(client, c)
                started = true
                restartTriedAt.remove(cid)
            } catch (e: CancellationException) {
                throw e
            } catch (e: RelayLimitException) {
                // Limite de pedidos de bundle da conta (ex.: muitos contactos depois de recuperar):
                // os outros esperam pelo ciclo seguinte, sem os 5 minutos.
                restartTriedAt.remove(cid)
                break
            } catch (e: Exception) {
                Log.w(TAG, "sessao nova depois de terminada: ${e.safeMsg()}")
            }
        }
        if (started) {
            refreshViews(client)
            flushOutbox()
        }
    }

    private suspend fun ensureSession(client: QtClient, c: Contact) {
        if (client.hasSession(c.contactId)) return
        val l = link ?: throw IllegalStateException(s(R.string.t_sem_ligacao_ao_servidor))
        when (val r = l.request(client.relayRequestFetchBundle(c.relayId))) {
            is RelayResponse.Bundle -> client.startSession(c.publicId, peerBundleFromRelayBytes(r.bytes))
            is RelayResponse.BundleNotFound -> throw IllegalStateException(s(R.string.err_contact_no_keys))
            is RelayResponse.Error ->
                if (r.reason == relayRateLimitedReason()) throw RelayLimitException()
                else throw IllegalStateException(s(R.string.t_resposta_inesperada_do_servidor))
            else -> throw IllegalStateException(s(R.string.t_resposta_inesperada_do_servidor))
        }
    }

    /**
     * Envia ao relay tudo o que esta na outbox (mensagens e recibos), pela ordem
     * de criacao. So sai da outbox o que o relay confirmar; o resto fica guardado
     * (cifrado) e volta a ser tentado no proximo ciclo - mesmo depois de reiniciar a app.
     */
    private suspend fun flushOutbox() = flushLock.withLock {
        val client = qt ?: return@withLock
        val l = link ?: return@withLock
        var changed = false
        var retried = false
        // Membros dos grupos que nao estao nos contactos: o endereco vem do Public ID na info do grupo.
        val members by lazy {
            client.groups().flatMap { it.members }.associate { it.contactId to it.publicId }
        }
        PublicIds.confirmWaiting(client, l, _ui.value.contacts)
        for (item in client.outbox()) {
            // O relay identifica caixas pela chave de assinatura (do Public ID do contacto).
            val relayId = item.relayId   // aviso "sessao terminada" a quem ja nao esta nos contactos
                ?: _ui.value.contacts.firstOrNull { it.contactId == item.contactId }?.relayId
                ?: members[item.contactId]?.let { runCatching { relayIdOfPublicId(it) }.getOrNull() }
                ?: continue
            val req = try {
                client.relayRequestSendItem(relayId, item)   // recibos/presenca: sem campainha
            } catch (e: QtException) {
                if (PublicIds.isUnconfirmed(e)) continue   // esta espera; as outras seguem
                throw e
            }
            val r = try {
                l.request(req)
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // A ligacao estava morta (ex.: a app parada muito tempo): mais uma tentativa, ja por
                // uma ligacao nova. Repetir e seguro: o destinatario ignora o que ja recebeu.
                if (retried || pace.singleTry()) break
                retried = true
                try {
                    l.request(req)
                } catch (e2: CancellationException) {
                    throw e2
                } catch (e2: Exception) {
                    break   // sem rede: tenta no proximo ciclo, mantendo a ordem
                }
            }
            if (r is RelayResponse.Error && r.reason == relayRateLimitedReason()) {
                // Limite de pedidos da conta: o resto seria recusado tambem. Fica tudo para o
                // proximo ciclo, pela mesma ordem (antes tentava cada item e multiplicava as recusas).
                break
            }
            if (r is RelayResponse.Ack) {
                client.outboxSent(item.outboxId)
                changed = true
            } else if (r is RelayResponse.Error && r.reason == relayPremiumRequiredReason()) {
                // Chamada sem premium (o operador tirou-o entretanto): a oferta nao segue.
                client.outboxSent(item.outboxId)
                changed = true
                if (_ui.value.call?.phase == CallPhase.CALLING) endCallLocal(s(R.string.t_chamada_terminada))
                premiumRefused()
            } else if (r is RelayResponse.Error && r.reason == relayRecipientDeletedReason()) {
                // O contacto apagou a conta: sai da outbox (nunca seria aceite; antes ficava la
                // para sempre) e a mensagem fica por enviar. Avisa uma vez por sessao.
                runCatching { client.outboxDrop(item.outboxId) }
                changed = true
                if (deletedNotified.add(item.contactId)) {
                    val name = _ui.value.contacts.firstOrNull { it.contactId == item.contactId }?.nickname ?: s(R.string.t_este_contacto)
                    error(s(R.string.t_apagou_a_conta_sealer_as_mensagens, name))
                }
            }
            // Outra resposta (ex.: fila do destinatario cheia): fica na outbox e segue para o proximo.
        }
        if (changed) refreshViews(client)
    }

    // ----------------------------------------------------------------- mudanca de rede

    /**
     * O telemovel passou a usar outra rede, ou voltou a ter rede (1.1.2): larga a ligacao ao relay,
     * presa a anterior, e religa ja, sem esperar pelo ping (podia levar dezenas de segundos).
     */
    private fun onNewNetwork() {
        // Sem ligacao (segundo plano, bloqueada, sem identidade): nao ha nada para religar.
        val l = link ?: return
        Log.d(TAG, "rede mudou: a religar ao relay")
        l.reset()
        kickNow()                   // a rececao volta ja, e com ela a outbox e o registo
        transferKick.trySend(Unit)  // anexos a meio retomam
    }

    /**
     * Pausa entre tentativas de receber, que acaba logo com [kickNow]. Com o relay a responder: 3 s.
     * `failed`: sem resposta, cada vez mais, ate um minuto (`RetryPace`).
     */
    private suspend fun awaitRetry(failed: Boolean = false) {
        val ms = if (failed) pace.failed().toLong() else POLL_MS
        withTimeoutOrNull(ms) { networkKick.receive() }
    }

    /** Ha razao para tentar ja (outra rede, a app voltou ao ecra): as esperas voltam ao principio. */
    private fun kickNow() {
        registerWaits.reset()
        kickRelay()
    }

    private fun kickRelay() {
        pace.reset()
        networkKick.trySend(Unit)
        registerKick.trySend(Unit)
    }

    /**
     * A pessoa enviou alguma coisa ou comecou uma chamada: se o relay nao respondia, tenta ja. As
     * esperas entre rondas de registo ficam como estao.
     */
    private fun tryNow() {
        if (pace.failing()) kickRelay()
    }

    // --------------------------------------------------------------------- receber

    /**
     * Recebe mensagens enquanto a sessao estiver aberta.
     *
     * Com um relay que suporta entrega imediata, a app fica a espera (na ligacao de sempre:
     * qualquer outro pedido acaba a espera, ver RelayLink) e o relay responde no instante em que chega uma mensagem (ou ao fim de
     * WAIT_SECONDS, e volta-se a esperar). Um relay antigo responde Error ao pedido de espera:
     * entao volta-se ao metodo antigo, perguntar de POLL_MS em POLL_MS. Sem rede, tambem.
     */
    private suspend fun receiveLoop(client: QtClient) {
        // Se o relay disser que nao conhece o pedido de espera (relay antigo), pergunta-se de
        // POLL_MS em POLL_MS, mas volta-se a tentar a espera de WAIT_RETRY_MS em WAIT_RETRY_MS:
        // o relay pode ter sido atualizado entretanto (nunca desistir para sempre).
        var waitBlockedUntil = 0L
        var first: List<RelayDelivered>? = null
        // A ultima espera acabou cedo e vazia porque outro pedido a interrompeu (um envio, um
        // bloco de anexo...): volta-se logo a esperar, sem perguntar outra vez (a fila estava vazia).
        var interrupted = false
        while (currentCoroutineContext().isActive) {
            if (!interrupted) {
                val wasFailing = pace.failing()
                if (!pollOnce(first)) {
                    // Sem resposta: a espera ia falhar tambem.
                    first = null
                    awaitRetry(failed = true)
                    continue
                }
                if (wasFailing) registerKick.trySend(Unit)   // o relay voltou
            }
            first = null
            interrupted = false
            val w = link
            if (w == null || SystemClock.elapsedRealtime() < waitBlockedUntil) { awaitRetry(); continue }
            try {
                val t0 = SystemClock.elapsedRealtime()
                when (val r = w.request(client.relayRequestWait(WAIT_SECONDS.toUInt()), WAIT_TIMEOUT_MS)) {
                    is RelayResponse.Messages -> {
                        first = r.messages.ifEmpty { null }
                        // Menos de 1 s e vazia: foi interrompida. Uma pausa curta evita um ciclo
                        // apertado se algo correr mal (com anexos ha uma interrupcao por lote).
                        if (first == null && SystemClock.elapsedRealtime() - t0 < INTERRUPTED_MS) {
                            interrupted = true
                            delay(INTERRUPT_PAUSE_MS)
                        }
                        delivery("")
                        if (first != null) Log.d(TAG, "espera: ${r.messages.size} mensagem(ns) ao fim de ${SystemClock.elapsedRealtime() - t0} ms")
                    }
                    is RelayResponse.Error -> {
                        // A conta voltou ao relay dela (recuperada com esse em baixo).
                        if (moveRelay(r.reason)) return
                        if (r.reason == RELAY_UNKNOWN_REQUEST) {
                            waitBlockedUntil = SystemClock.elapsedRealtime() + WAIT_RETRY_MS
                            delivery("Entrega imediata: o relay não a suporta; a verificar de 3 em 3 s")
                        } else {
                            delivery("Entrega imediata: erro do relay (${r.reason})")
                            awaitRetry()
                        }
                        Log.w(TAG, "espera recusada pelo relay: ${r.reason}")
                    }
                    else -> {
                        delivery("Entrega imediata: resposta inesperada (${r.describe()})")
                        Log.w(TAG, "espera: resposta inesperada ${r.describe()}")
                        awaitRetry()
                    }
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                // Sem rede ou relay em baixo: tenta de novo (e pergunta entretanto).
                delivery("Entrega imediata falhou: ${e.safeMsg()}")
                Log.w(TAG, "espera falhou: ${e.javaClass.simpleName}: ${e.safeMsg()}")
                awaitRetry(failed = true)
            }
        }
    }

    /**
     * Busca, guarda e confirma as mensagens em fila. `first`: mensagens que ja chegaram pela
     * ligacao de espera; sao tratadas logo (antes de enviar a outbox), para entregar depressa.
     * `false` se o relay nao respondeu.
     */
    private suspend fun pollOnce(first: List<RelayDelivered>? = null): Boolean = SealerCore.receiveLock.withLock {
        pollOnceLocked(first)
    }

    private suspend fun pollOnceLocked(first: List<RelayDelivered>?): Boolean {
        val client = qt ?: return true
        val l = link ?: return true
        try {
            // Com o relay em baixo ha algum tempo, uma so tentativa por ciclo: a outbox so vai depois
            // de ele responder.
            val outboxAfter = first == null && pace.singleTry()
            if (first == null && !outboxAfter) flushOutbox()
            var received = false
            var read = first != null   // o relay respondeu com o que havia
            var updated = false   // foto, badge, presenca, reacao ou grupo: algo alem de mensagens
            var pending = first
            for (page in 0 until MAX_PAGES) {
                val msgs = pending ?: (l.request(client.relayRequestFetch()) as? RelayResponse.Messages)?.messages ?: break
                pending = null
                if (outboxAfter && !read) flushOutbox()
                read = true
                if (msgs.isEmpty()) break
                val ackIds = mutableListOf<ULong>()
                var gotPage = false
                val statusIds = mutableMapOf<String, MutableSet<String>>()   // recibos: conversa -> mensagens
                var newMessage = false
                for (m in msgs) {
                    try {
                        // Decifrar + guardar no historico + agendar o recibo, tudo numa transacao.
                        when (val r = client.receiveSealed(m.ciphertext)) {
                            is ReceiveResult.StatusChanged -> {
                                received = true; gotPage = true
                                statusIds.getOrPut(r.contactId) { mutableSetOf() }.addAll(r.messageIds)
                            }
                            is ReceiveResult.NewMessage -> { received = true; gotPage = true; newMessage = true }
                            is ReceiveResult.Updated -> { received = true; gotPage = true; updated = true }
                            is ReceiveResult.NoChange -> {}
                        }
                        ackIds += m.id
                    } catch (e: QtException.Storage) {
                        // Problema local: NAO confirmar, o relay volta a entregar mais tarde.
                    } catch (e: QtException) {
                        // Replay (ja processada) ou envelope invalido: nada a recuperar -> confirmar.
                        ackIds += m.id
                    }
                }
                // Mostra ja: as mensagens estao guardadas no telemovel. A confirmacao ao relay e o
                // pedido da pagina seguinte (duas idas a rede) vem depois, sem atrasar o ecra.
                // App em segundo plano (ainda ligada, nos primeiros 30 s): o relay nao toca a
                // campainha porque a ligacao de espera estava aberta, por isso o aviso e daqui.
                if (newMessage && !Push.appVisible) Push.showGeneric(getApplication())
                if (gotPage) {
                    refreshViews(client)
                    for ((conv, ids) in statusIds) refreshMessages(client, conv, ids)
                }
                if (ackIds.isNotEmpty()) l.request(client.relayRequestAck(ackIds))   // so DEPOIS de guardar
            }
            restartSessions(client)
            handleCallEvents(client)
            groupCalls.onEvents(client)
            if (read) checkRing()
            if (received) {
                // Fotos e badges recebidos (Updated) ja; por mensagens novas (contactos com sessao
                // nova), no maximo de minuto a minuto. Antes relia as fotos e os badges de todos os
                // contactos a cada pagina recebida (0.9.23).
                val now = SystemClock.elapsedRealtime()
                if (updated || now - lastPhotoSync >= PHOTO_SYNC_MS) {
                    lastPhotoSync = now
                    syncPhotos(client)
                }
                transferKick.trySend(Unit)   // imagens recebidas: descarregar ja
                client.prepareDeliveryReceipts()
                // A lista ja foi refrescada a cada pagina; so a conversa aberta precisa do "Visto".
                _ui.value.openChatId?.let { markRead(client, it) }
                flushOutbox()
            }
            status("Ligado ao relay")
            return true
        } catch (e: Exception) {
            status("Sem ligacao ao relay: ${e.safeMsg()}")
            // Um erro daqui (do nucleo) nao e o relay a falhar.
            return e is QtException
        }
    }

    /** Ultima vez que [syncPhotos] correu por causa de mensagens recebidas. */
    @Volatile private var lastPhotoSync = 0L

    // ---------------------------------------------------------------- chamadas de voz

    /**
     * Arranca o motor de audio e entra ja na sala do relay das chamadas (enquanto toca).
     * Federacao (fase 4): os dois telemoveis usam o relay das chamadas de quem liga (vem na
     * oferta; sem nome, o principal), mesmo que as contas estejam em relays diferentes.
     */
    private fun startCallAudio(client: QtClient, callId: String) {
        if (callAudio != null) return
        val r = Relays.forCall(prefs, runCatching { client.callRelay(callId) }.getOrNull())
        val pin = relayKeyBytes(r.pin) ?: run { Log.w(TAG, "chamada: sem a chave do relay"); return }
        callAudio = client.callAudioStart(callId, r.url, pin)
    }

    /** Liga o microfone e o altifalante (a chamada foi atendida). */
    private fun startCallIO() {
        if (callIO != null) return
        val a = callAudio ?: return
        val app = getApplication<Application>()
        // No sistema de chamadas (Android 8+): o modo de chamada e a saida do som sao dele.
        val managed = _ui.value.call?.let { SystemCalls.manages(it.callId) } == true
        try {
            callIO = CallAudioIO(app, a.pipe(), managed).also {
                it.onMicLost = { _ui.update { u -> u.copy(notice = s(R.string.call_mic_lost)) } }
                it.start()
                it.muted = _ui.value.call?.muted == true
                // O altifalante escolhido antes de atender continua (0.9.30; antes perdia-se).
                if (_ui.value.call?.speaker == true) it.setSpeaker(true)
            }
        } catch (e: Exception) {
            callIO = null
            if (!managed) callSounds.leaveRoute()
            error(s(R.string.t_nao_foi_possivel_usar_o_microfone_2, e.safeMsg()))
        }
    }

    /** Para tudo o que a chamada usa. `how`: como acabou, para o sistema de chamadas. */
    private fun stopCallMedia(how: CallEnd = CallEnd.LOCAL, forGroup: Boolean = false) {
        val endingId = _ui.value.call?.takeIf { it.phase != CallPhase.ENDED }?.callId
        cameraHeld = false
        stopVideo()
        callSounds.stop()
        // Sem CallAudioIO (ninguem atendeu ou o microfone falhou) nao ha quem devolva o som ao normal.
        // No sistema de chamadas e ele que o devolve (SystemCalls.end, mais abaixo).
        val managed = endingId != null && SystemCalls.manages(endingId)
        callIO?.stop() ?: run { if (!managed) callSounds.leaveRoute() }
        callIO = null
        callAudio?.stop()
        // Depois do `stop` o Rust guarda o resumo final da chamada (so com o diagnostico ligado).
        if (CallDiag.enabled) {
            runCatching { callAudio?.diagnostic() }.getOrNull()?.takeIf { it.isNotBlank() }?.let { d ->
                val text = CallDiag.withHeader(d)
                CallDiag.log(TAG, "chamada terminada: " + d.trim().replace("\n", " | "))
                _ui.update { it.copy(lastCallDiag = text) }
            }
        }
        callAudio?.destroy()
        callAudio = null
        callTicker?.cancel()
        callTicker = null
        CallControl.hangup = null
        val app = getApplication<Application>()
        // Passou a chamada de grupo: o servico e a chamada no sistema continuam, agora para ela.
        // Sem isto, com o ecra apagado, o Android ja nao deixava voltar a usar o microfone.
        if (forGroup) return
        CallService.stop(app)
        CallNotify.clear(app)
        // Depois do audio parado: o sistema devolve o som do telemovel ao normal. O microfone do
        // sistema nunca fica silenciado depois da chamada.
        if (managed && _ui.value.call?.muted == true) SystemCalls.setMuted(app, endingId!!, false)
        SystemCalls.end(endingId, how)
    }

    private var callStatsTick = 0

    private fun ensureCallTicker() {
        if (callTicker?.isActive == true) return
        callTicker = viewModelScope.launch(Dispatchers.IO) {
            while (isActive && _ui.value.call != null) {
                delay(1_000L)
                val client = qt ?: break
                try {
                    handleCallEvents(client)
                    refreshVideoParams()
                    callAudio?.stats()?.let { st ->
                        val via = if (st.transport == "udp") "UDP" else if (st.transport == "websocket") "WebSocket" else st.transport
                        val net = if (st.direct) "direto" + (if (st.bothPaths) " + servidor" else "") else via
                        val rtt = st.relayRttMs?.let { " · ${it} ms ao servidor" } ?: ""
                        val lost = if (st.lost > 0uL) " · ${st.lost} perdidos na rede (${st.dredFrames} recuperados)" else ""
                        val late = if (st.late > 0uL) " · ${st.late} atrasados" else ""
                        val loss = "$lost$late"
                        // Os numeros da rede so vao para o registo (adb logcat), nunca para o ecra.
                        if (++callStatsTick % 5 == 0) CallDiag.log(TAG, "chamada: $net$rtt$loss")
                        if (CallDiag.enabled && callStatsTick % 10 == 0) {
                            runCatching { callAudio?.diagnostic() }.getOrNull()?.let { CallDiag.log(TAG, it.trim().replace("\n", " | ")) }
                        }
                    }
                } catch (e: CancellationException) {
                    throw e
                } catch (e: Exception) {
                    Log.w(TAG, "chamada: ${e.safeMsg()}")
                }
            }
        }
    }

    /**
     * LIGAR a um contacto. As permissoes (microfone; camara na videochamada) ja foram dadas
     * (MainActivity). `video`: videochamada, com a minha camara ligada desde o inicio (o outro
     * so a ve depois de atender e aceitar).
     */
    fun startCall(contact: Contact, video: Boolean = false) = io {
        tryNow()
        if (premiumBlocked()) return@io
        val client = qt ?: return@io
        if (_ui.value.call != null) return@io
        if (contact.contactId in _ui.value.blocked) return@io
        // A chamada entra no sistema de chamadas ANTES de sair (0.9.52). Recusada (o telemovel
        // esta noutra chamada): nada sai e aparece o erro de sempre.
        val sysKey = SystemCalls.newKey()
        val sys = SystemCalls.outgoing(getApplication(), sysKey, if (_ui.value.lockEnabled) null else contact.nickname, video)
        if (sys == false) {
            error(s(R.string.t_nao_foi_possivel_ligar, s(R.string.t_ocupado_noutra_chamada)))
            return@io
        }
        try {
            ensureSession(client, contact)
            val start = if (video) client.callStartVideo(contact.contactId) else client.callStart(contact.contactId)
            val v = if (video) VideoUi(camera = true, accepted = true) else VideoUi()
            _ui.update { it.copy(call = CallUi(start.callId, contact.contactId, contact.nickname, CallPhase.CALLING, video = v, videoCall = video)) }
            SystemCalls.bind(sysKey, start.callId)
            CallControl.hangup = { hangupCall() }
            // "tuu... tuu" logo ao ligar (como no iPhone). Antes so comecava com o aviso "a tocar"
            // do outro telemovel, que nao chega com o bloqueio da app ligado nem sem rede (0.9.29).
            callSounds.ringback(managed = sys == true)
            flushOutbox()
            startCallAudio(client, start.callId)
            if (video) startSender()
            CallService.start(getApplication(), camera = video && !cameraHeld, video = video)
            ensureCallTicker()
        } catch (e: Exception) {
            stopCallMedia(CallEnd.ERROR)
            SystemCalls.end(sysKey, CallEnd.ERROR)
            _ui.update { it.copy(call = null) }
            error(s(R.string.t_nao_foi_possivel_ligar, e.safeMsg()))
        }
    }

    /** ATENDER a chamada que esta a tocar. */
    fun acceptCall() = io {
        tryNow()
        val client = qt ?: return@io
        val c = _ui.value.call ?: return@io
        if (c.phase != CallPhase.INCOMING) return@io
        callSounds.stop()
        CallNotify.clear(getApplication())
        try {
            client.callAccept(c.callId)
            flushOutbox()
            startCallAudio(client, c.callId)
            // O sistema de chamadas fica com o som (modo de chamada, Bluetooth) antes do microfone.
            SystemCalls.answer(c.callId)
            CallService.start(getApplication(), camera = false, video = c.videoCall)
            // O estado de agora (as saidas do som podem ter mudado ao atender).
            _ui.update { u ->
                u.call?.let { cur ->
                    if (cur.callId == c.callId) u.copy(call = cur.copy(phase = CallPhase.ACTIVE, answeredAt = SystemClock.elapsedRealtime())) else u
                } ?: u
            }
            startCallIO()
            videoOnAnswered(client, c.callId)
            handleCallEvents(client)
        } catch (e: Exception) {
            endCallLocal(s(R.string.t_a_chamada_ja_nao_esta_disponivel), CallEnd.ERROR)
        }
    }

    /** RECUSAR (a tocar), CANCELAR (a chamar) ou DESLIGAR (atendida): o motivo sai do estado. */
    fun hangupCall() = io {
        val c = _ui.value.call ?: return@io
        if (c.phase == CallPhase.ENDED) return@io
        try {
            qt?.callHangup(c.callId)
            flushOutbox()
        } catch (e: Exception) {
            Log.w(TAG, "desligar: ${e.safeMsg()}")
        }
        if (c.phase == CallPhase.INCOMING) {
            endCallLocal(s(R.string.t_chamada_recusada), CallEnd.REJECTED)
        } else {
            endCallLocal(s(R.string.t_chamada_terminada), CallEnd.LOCAL)
        }
    }

    /** Diagnostico da chamada em curso (painel dos testers); `null` sem chamada ou desligado. */
    fun callDiagnostic(): String? =
        if (!CallDiag.enabled) null else runCatching { callAudio?.diagnostic() }.getOrNull()?.let { CallDiag.withHeader(it) }

    fun toggleMute() {
        val c = _ui.value.call ?: return
        val m = !c.muted
        callIO?.muted = m
        _ui.update { it.copy(call = c.copy(muted = m)) }
        // O carro e o auricular ficam a saber (so com a chamada no sistema de chamadas).
        SystemCalls.setMuted(getApplication(), c.callId, m)
    }

    fun toggleSpeaker() {
        val c = _ui.value.call ?: return
        // No sistema de chamadas: altifalante <-> telemovel pelas saidas dele (com Bluetooth ou
        // auscultadores o ecra mostra a lista, ver setAudioRoute).
        if (c.routes.isNotEmpty() && SystemCalls.manages(c.callId)) {
            val current = c.routes.firstOrNull { it.id == c.route }
            c.routes.toggleTarget(current)?.let { SystemCalls.setRoute(c.callId, it.id) }
            return
        }
        val on = !c.speaker
        // Antes de atender ainda nao ha microfone/altifalante da chamada: muda a saida do toque
        // (0.9.30; antes o botao so mudava o texto).
        val io = callIO
        if (io != null) runCatching { io.setSpeaker(on) } else callSounds.setSpeaker(on)
        _ui.update { it.copy(call = c.copy(speaker = on)) }
    }

    /** Saida do som escolhida na lista (telemovel, altifalante, auscultadores, Bluetooth). */
    fun setAudioRoute(routeId: String) {
        val c = _ui.value.call ?: return
        if (c.routes.none { it.id == routeId }) return
        SystemCalls.setRoute(c.callId, routeId)
    }

    /** A chamada acabou: para o audio e mostra o motivo durante uns segundos. */
    private fun endCallLocal(text: String, how: CallEnd = CallEnd.LOCAL) {
        val c = _ui.value.call ?: return
        stopCallMedia(how)
        _ui.update { it.copy(call = c.copy(phase = CallPhase.ENDED, endText = text), answerNow = null) }
        viewModelScope.launch {
            delay(ENDED_SHOW_MS)
            _ui.update { u ->
                val cur = u.call
                // Com o bloqueio ativo, o ecra "Chamada terminada" da lugar ao bloqueio.
                if (cur != null && cur.callId == c.callId && cur.phase == CallPhase.ENDED) u.copy(call = null, callWaiting = u.lockEnabled) else u
            }
            if (_ui.value.call == null) lockSoon()
        }
    }

    private fun endText(reason: CallEndReason, incoming: Boolean): String = when (reason) {
        CallEndReason.HANGUP -> s(R.string.t_chamada_terminada)
        CallEndReason.REJECTED -> s(R.string.t_chamada_recusada)
        CallEndReason.BUSY -> s(R.string.t_ocupado_noutra_chamada)
        CallEndReason.NO_ANSWER -> if (incoming) s(R.string.t_chamada_perdida) else s(R.string.t_sem_resposta)
        CallEndReason.CANCELLED -> if (incoming) s(R.string.t_chamada_perdida) else s(R.string.t_chamada_cancelada)
        CallEndReason.EXPIRED -> s(R.string.t_chamada_perdida)
        CallEndReason.GROUP -> s(R.string.t_chamada_terminada)
    }

    /** Como acabou (do outro lado ou pelo Rust), para o sistema de chamadas. */
    private fun endCause(reason: CallEndReason, incoming: Boolean): CallEnd = when (reason) {
        CallEndReason.HANGUP -> CallEnd.REMOTE
        CallEndReason.REJECTED -> CallEnd.REJECTED
        CallEndReason.BUSY -> CallEnd.BUSY
        CallEndReason.NO_ANSWER -> if (incoming) CallEnd.MISSED else CallEnd.REMOTE
        CallEndReason.CANCELLED -> if (incoming) CallEnd.MISSED else CallEnd.CANCELED
        CallEndReason.EXPIRED -> if (incoming) CallEnd.MISSED else CallEnd.REMOTE
        CallEndReason.GROUP -> CallEnd.LOCAL
    }

    /** A chamada a dois passou a chamada de grupo: para o microfone e sai do ecra, sem "terminada". */
    private fun leaveCallForGroup() {
        if (_ui.value.call == null) return
        handover = currentHandover()
        stopCallMedia(CallEnd.LOCAL, forGroup = true)
        _ui.update { it.copy(call = null, answerNow = null, callWaiting = it.lockEnabled) }
        // Se a chamada de grupo nao chegar a arrancar, o servico e a chamada no sistema saem aqui.
        viewModelScope.launch {
            delay(HANDOVER_WAIT_MS)
            val h = handover ?: return@launch
            handover = null
            if (groupCalls.ui.value != null || _ui.value.call != null) return@launch
            CallService.stop(getApplication())
            h.systemId?.let { SystemCalls.end(it, CallEnd.LOCAL) }
            lockSoon()
        }
    }

    /**
     * ADICIONAR A LIGACAO (0.9.71): contactos para a chamada a dois atendida (passa a chamada de
     * grupo) ou para a chamada de grupo em que estou. Como ligar, e premium.
     */
    fun addToCall(chosen: List<Contact>) = io {
        if (premiumBlocked() || chosen.isEmpty()) return@io
        val ids = chosen.map { it.publicId }
        if (groupCalls.ui.value != null) {
            groupCalls.add(ids, peer = null, video = false) {}
            return@io
        }
        val call = _ui.value.call?.takeIf { it.phase == CallPhase.ACTIVE } ?: return@io
        val peer = _ui.value.contacts.firstOrNull { it.contactId == call.contactId } ?: return@io
        groupCalls.add(ids, peer, video = call.video.camera) { leaveCallForGroup() }
    }

    /**
     * Uma chamada a tocar no segundo plano (app fechada, ver SealerCore) passa para o ecra.
     * Com o bloqueio da app nao se sabia qual era: aparece quando chegar a oferta (pollOnce).
     * `justOpened`: o codigo acabou de ser escrito (sem chamada valida, nao se pede outra vez).
     */
    private fun adoptRinging(client: QtClient, justOpened: Boolean = false) {
        // Ainda a mostrar outra chamada (que nao acabou): o toque fica no segundo plano.
        val shown = _ui.value.call
        if (shown != null && shown.phase != CallPhase.ENDED) return
        val r = SealerCore.takeRinging(getApplication()) ?: return
        _ui.update { it.copy(ringGone = false) }
        fun gone() {
            _ui.update { it.copy(ringGone = true, callWaiting = it.callWaiting && !justOpened) }
            if (!justOpened) lockSoon()
        }
        if (r.group) {
            groupCalls.adoptRinging(client, r)
            if (groupCalls.ui.value == null) gone()
            return
        }
        val id = r.callId ?: run { ringUnchecked = true; return }
        // Entretanto acabou (desligou, ou passou o tempo): fica so como perdida.
        if (runCatching { client.callCurrent() }.getOrNull() != id) {
            SealerCore.clearAnswer()
            SystemCalls.end(r.sysKey, CallEnd.MISSED)
            gone()
            return
        }
        // Nome: o do segundo plano, ou o dos contactos (com o bloqueio da app ele nao o sabia).
        val name = r.name ?: _ui.value.contacts.firstOrNull { it.contactId == r.contactId }?.nickname.orEmpty()
        val videoCall = r.video || runCatching { client.callIsVideo(id) }.getOrDefault(false)
        _ui.update { it.copy(call = CallUi(id, r.contactId.orEmpty(), name, CallPhase.INCOMING, incoming = true, videoCall = videoCall)) }
        // A mesma entrada no sistema de chamadas que o segundo plano criou (uma so por chamada).
        SystemCalls.incoming(getApplication(), r.sysKey, id, if (_ui.value.lockEnabled) null else name, videoCall)
        SystemCalls.refresh(id)
        CallControl.hangup = { hangupCall() }
        if (!SealerCore.answerRequested(id) && !r.quiet) callSounds.ringIncoming()
        runCatching { startCallAudio(client, id) }
        ensureCallTicker()
        checkAutoAnswer()
    }

    /**
     * Tocou com a app bloqueada e ja se leu tudo o que chegou: sem chamada valida (cancelada, de um
     * bloqueado ou de quem nao e contacto), acaba ja o que restava do toque (1.2.0).
     */
    private fun checkRing() {
        if (!ringUnchecked) return
        ringUnchecked = false
        if (_ui.value.call != null || groupCalls.ui.value != null) return
        SealerCore.clearAnswer()
        SystemCalls.endUnbound()
        _ui.update { it.copy(ringGone = true) }
    }

    /** "Atender" na notificacao (a Activity abriu com essa acao). */
    fun answerFromNotification() {
        if (groupCalls.answerFromNotification()) return
        // A chamada a que se carregou (com o bloqueio da app ainda nao se sabe: null).
        SealerCore.answerCallId = SealerCore.ringing?.callId ?: _ui.value.call?.callId
        SealerCore.answerRequestedAt = SystemClock.elapsedRealtime()
        checkAutoAnswer()
    }

    /** Ha um "Atender" da notificacao por usar e a chamada esta a tocar: o ecra atende (com a permissao do microfone). */
    private fun checkAutoAnswer() {
        val c = _ui.value.call ?: return
        if (c.phase != CallPhase.INCOMING || !SealerCore.answerRequested(c.callId)) return
        SealerCore.clearAnswer()
        callSounds.stop()
        _ui.update { it.copy(answerNow = c.callId) }
    }

    fun answerConsumed() = _ui.update { it.copy(answerNow = null) }

    /** Eventos das chamadas (vem do Rust, depois de receber mensagens e de segundo a segundo). */
    private suspend fun handleCallEvents(client: QtClient) {
        val events = SealerCore.callEvents(client)
        if (events.isEmpty()) return
        val app = getApplication<Application>()
        for (ev in events) {
            when (ev) {
                is CallEvent.Incoming -> {
                    val contact = _ui.value.contacts.firstOrNull { it.contactId == ev.contactId }
                    // So tocam os contactos guardados (e nao bloqueados). Os outros: recusa em
                    // silencio, sem lhes enviar nada (o aviso fica fora da outbox).
                    if (contact == null || ev.contactId in _ui.value.blocked) {
                        runCatching { client.callHangup(ev.callId)?.let { client.outboxSent(it.outboxId) } }
                        continue
                    }
                    // Ja ha outra chamada no ecra (o Rust so deixa uma de cada vez): recusa.
                    val shown = _ui.value.call
                    if (shown != null && shown.phase != CallPhase.ENDED) {
                        runCatching { client.callHangup(ev.callId) }
                        continue
                    }
                    // Com o bloqueio da app tocou sem se saber qual era e foi recusada no auricular
                    // ou no carro antes de a oferta se decifrar: e esta, recusa tambem.
                    if (SystemCalls.consumeDeclinedUnbound()) {
                        runCatching { client.callHangup(ev.callId) }
                        continue
                    }
                    // A op "videochamada" chega logo a seguir a oferta (normalmente no mesmo lote).
                    val videoCall = runCatching { client.callIsVideo(ev.callId) }.getOrDefault(false)
                    _ui.update { it.copy(call = CallUi(ev.callId, ev.contactId, contact.nickname, CallPhase.INCOMING, incoming = true, videoCall = videoCall)) }
                    // Ja noutra chamada (GSM ou outra app): sem o toque alto por cima da conversa.
                    val quiet = SystemCalls.phoneBusy(app)
                    SystemCalls.incoming(app, null, ev.callId, if (_ui.value.lockEnabled) null else contact.nickname, videoCall)
                    SystemCalls.refresh(ev.callId)
                    CallControl.hangup = { hangupCall() }
                    if (!quiet && !SealerCore.answerRequested(ev.callId)) callSounds.ringIncoming()
                    // Fora do ecra: notificacao de ecra inteiro (sem som: o toque e o de cima).
                    // Com o bloqueio da app, sem nome (a mesma regra que com a app fechada).
                    if (!visible) CallNotify.ringing(app, if (_ui.value.lockEnabled) null else contact.nickname, sound = false, video = videoCall)
                    runCatching { startCallAudio(client, ev.callId) }
                    ensureCallTicker()
                    checkAutoAnswer()
                }
                is CallEvent.Ringing -> _ui.update { u ->
                    val c = u.call
                    if (c != null && c.callId == ev.callId && c.phase == CallPhase.CALLING) {
                        // O toque ja esta a tocar desde o inicio: so muda o texto para "A tocar".
                        u.copy(call = c.copy(phase = CallPhase.RINGING_OUT))
                    } else u
                }
                is CallEvent.Answered -> {
                    val c = _ui.value.call
                    if (c != null && c.callId == ev.callId && c.phase != CallPhase.ACTIVE && c.phase != CallPhase.INCOMING) {
                        // O modo de chamada e a saida escolhida passam para o CallAudioIO.
                        callSounds.stop(keepRoute = true)
                        _ui.update { u ->
                            u.call?.let { cur ->
                                if (cur.callId == c.callId) u.copy(call = cur.copy(phase = CallPhase.ACTIVE, answeredAt = SystemClock.elapsedRealtime())) else u
                            } ?: u
                        }
                        SystemCalls.setActive(c.callId)
                        startCallIO()
                        videoOnAnswered(client, c.callId)
                    }
                }
                is CallEvent.Ended -> {
                    val c = _ui.value.call
                    if (c != null && c.callId == ev.callId && c.phase != CallPhase.ENDED && ev.reason == CallEndReason.GROUP) {
                        // Passou a chamada de grupo (0.9.71): sem o ecra de "terminada".
                        leaveCallForGroup()
                    } else if (c != null && c.callId == ev.callId && c.phase != CallPhase.ENDED) {
                        val incoming = c.phase == CallPhase.INCOMING
                        endCallLocal(endText(ev.reason, incoming), endCause(ev.reason, c.incoming))
                    }
                }
                is CallEvent.Video -> onVideoEvent(ev)
            }
        }
        flushOutbox()
    }

    // ------------------------------------------------------------------ video (fase 5b)

    /** O outro lado: tem video, ligou/desligou a camara, aceitou ou recusou o meu. */
    private fun onVideoEvent(ev: CallEvent.Video) {
        val c = _ui.value.call ?: return
        if (c.callId != ev.callId) return
        val v = c.video
        // A camara dele voltou a ligar: e um pedido novo (a minha recusa antiga ja nao vale).
        val declined = if (ev.peerCamera && !v.peerCamera) false else v.declined
        val nv = v.copy(
            supported = ev.supported,
            peerCamera = ev.peerCamera,
            peerAccepts = ev.peerAccepts,
            peerDeclined = ev.peerDeclined,
            declined = declined,
        )
        // A tocar: a op "videochamada" pode chegar depois da oferta ("Videochamada de [Nome]").
        val videoCall = c.videoCall || (qt?.let { runCatching { it.callIsVideo(ev.callId) }.getOrNull() } ?: false)
        _ui.update { u -> u.call?.let { cur -> u.copy(call = cur.copy(video = nv, videoCall = videoCall)) } ?: u }
        // Fora do ecra, a tocar: o aviso de ecra inteiro passa a "Videochamada de [Nome]" (sem voltar a tocar).
        val stillRinging = _ui.value.call?.let { it.callId == c.callId && it.phase == CallPhase.INCOMING } == true
        if (videoCall && !c.videoCall && stillRinging && !visible) {
            CallNotify.ringing(
                getApplication(), if (_ui.value.lockEnabled) null else c.name,
                sound = false, video = true, update = true,
            )
        }
        // Recusou ver o meu video: desliga a minha camara (ninguem a ia ver), em silencio.
        if (ev.peerDeclined && v.camera && !v.peerDeclined) setCamera(false)
        syncReceiver()
    }

    /** O descodificador so corre com o video do outro aceite e no ecra. */
    private fun syncReceiver() {
        val v = _ui.value.call?.video ?: return
        val a = callAudio ?: return
        if (v.showRemote) {
            val r = videoReceiver ?: VideoReceiver(a.videoIn()) { w, h, rot ->
                _ui.update { u -> u.call?.let { cur -> u.copy(call = cur.copy(video = cur.video.copy(remoteW = w, remoteH = h, remoteRotation = rot))) } ?: u }
            }.also {
                videoReceiver = it
                it.setSurface(remoteSurface)
                it.start()
            }
            r.setSurface(remoteSurface)
        } else {
            videoReceiver?.stop()
            videoReceiver = null
        }
    }

    /** Chamada atendida: o outro lado tem video? E a rede (Wi-Fi ou dados) para o teto. */
    private fun videoOnAnswered(client: QtClient, callId: String) {
        val app = getApplication<Application>()
        val supported = runCatching { client.callVideoSupported(callId) }.getOrDefault(false)
        _ui.update { u ->
            u.call?.let { cur -> if (cur.callId == callId) u.copy(call = cur.copy(video = cur.video.copy(supported = cur.video.supported || supported))) else u } ?: u
        }
        callAudio?.setNetwork(VideoNet.current(app).also { CallDiag.log(TAG, "rede: $it") })
        if (stopNetWatch == null) stopNetWatch = VideoNet.watch(app) { kind ->
            CallDiag.log(TAG, "rede mudou: $kind")
            callAudio?.setNetwork(kind)
        }
    }

    /**
     * A cada segundo: videochamada para quem nao tem video, e se o video do outro parou (o ecra
     * mostra entao so a foto ou a inicial dele). Nada no ecra diz porque parou (rede, sem ligacao direta).
     */
    private fun refreshVideoParams() {
        val c = _ui.value.call ?: return
        // Videochamada para quem afinal nao tem video (app antiga): a minha camara desliga-se.
        if (c.videoCall && c.phase == CallPhase.ACTIVE && c.video.camera && !c.video.supported &&
            SystemClock.elapsedRealtime() - c.answeredAt > NO_VIDEO_AFTER_MS
        ) {
            setCamera(false)
            return
        }
        val last = videoReceiver?.lastFrameAt ?: 0L
        val stalled = c.video.showRemote && (last == 0L || SystemClock.elapsedRealtime() - last > REMOTE_STALL_MS)
        if (stalled != c.video.remoteStalled) {
            _ui.update { u -> u.call?.let { cur -> u.copy(call = cur.copy(video = cur.video.copy(remoteStalled = stalled))) } ?: u }
        }
    }

    /** Botao da camara (a permissao ja foi pedida pela Activity). Ligar e um pedido ao outro. */
    fun toggleCamera() = io {
        val c = _ui.value.call ?: return@io
        if (c.phase != CallPhase.ACTIVE || !c.video.supported) return@io
        if (!c.video.camera && premiumBlocked()) return@io
        setCamera(!c.video.camera)
    }

    private fun setCamera(on: Boolean) {
        val client = qt ?: return
        val c = _ui.value.call ?: return
        try {
            client.callVideoSetCamera(c.callId, on)
        } catch (e: Exception) {
            Log.w(TAG, "camara: ${e.safeMsg()}")
            return
        }
        _ui.update { u ->
            u.call?.let { cur ->
                val v = cur.video
                // Ligar a minha camara tambem aceita o video dele.
                u.copy(call = cur.copy(video = if (on) v.copy(camera = true, accepted = true, declined = false, peerDeclined = false) else v.copy(camera = false)))
            } ?: u
        }
        viewModelScope.launch(Dispatchers.IO) { runCatching { flushOutbox() } }
        if (on) startSender() else stopSender()
        syncReceiver()
        CallService.update(getApplication(), camera = on && !cameraHeld)
    }

    /** Resposta ao pedido do outro: ver, ver e ligar a minha camara, ou agora nao. */
    fun respondVideo(response: VideoResponse) = io {
        val client = qt ?: return@io
        val c = _ui.value.call ?: return@io
        if (response == VideoResponse.VIEW_AND_CAMERA && premiumBlocked()) return@io
        try {
            client.callVideoRespond(c.callId, response)
        } catch (e: Exception) {
            Log.w(TAG, "video: ${e.safeMsg()}")
            return@io
        }
        _ui.update { u ->
            u.call?.let { cur ->
                val v = cur.video
                val nv = when (response) {
                    VideoResponse.VIEW -> v.copy(accepted = true, declined = false)
                    VideoResponse.VIEW_AND_CAMERA -> v.copy(accepted = true, declined = false, camera = true)
                    VideoResponse.NOT_NOW -> v.copy(accepted = false, declined = true)
                }
                u.copy(call = cur.copy(video = nv))
            } ?: u
        }
        flushOutbox()
        if (response == VideoResponse.VIEW_AND_CAMERA) {
            startSender()
            CallService.update(getApplication(), camera = !cameraHeld)
        }
        syncReceiver()
    }

    /** Frontal <-> traseira. */
    fun switchCamera() {
        val vs = videoSender ?: return
        vs.switchCamera()
        _ui.update { u -> u.call?.let { cur -> u.copy(call = cur.copy(video = cur.video.copy(front = !cur.video.front))) } ?: u }
    }

    private fun startSender() {
        synchronized(senderLock) {
            // A app fora do ecra: a camara so abre quando voltar (onAppResumed).
            if (videoSender != null || cameraHeld) return
            val a = callAudio ?: return
            val front = _ui.value.call?.video?.front ?: true
            videoSender = VideoSender(getApplication(), a.videoOut()).also { vs ->
                // Nunca um aviso no ecra sobre a camara (decisao do Nuno, 0.9.67): so o registo.
                vs.onError = { CallDiag.log(TAG, "camara: falhou") }
                vs.onPreview = {
                    val size = vs.previewSize
                    if (size != null) {
                        _ui.update { u -> u.call?.let { cur -> u.copy(call = cur.copy(video = cur.video.copy(previewW = size.width, previewH = size.height))) } ?: u }
                    }
                }
                vs.setPreview(selfPreview)
                vs.start(front)
            }
        }
    }

    private fun stopSender() {
        synchronized(senderLock) {
            videoSender?.let { vs ->
                // Fechada por nos (ex.: segundo plano): uma queda da camara a meio nao e um erro a mostrar.
                vs.onError = null
                vs.stop()
            }
            videoSender = null
        }
    }

    /**
     * A app saiu do ecra (segundo plano ou ecra bloqueado) com a minha camara ligada: a camara
     * fecha e nada sai, sem avisar o outro lado (para ele o video para e ve so a minha foto ou
     * a inicial, sem texto). A voz continua. O botao fica "ligado".
     */
    private fun holdCameraForBackground() {
        // Chamada de grupo: a minha camara pausa para todos (sem avisar), a voz continua.
        groupCalls.hold(true)
        val c = _ui.value.call ?: return
        if (c.phase == CallPhase.ENDED || !c.video.camera) return
        synchronized(senderLock) {
            if (cameraHeld) return
            cameraHeld = true
        }
        callAudio?.videoHold(true)
        stopSender()
        CallService.update(getApplication(), camera = false)
    }

    /**
     * A app voltou ao ecra (Activity.onResume): a camara volta sozinha se continuava ligada. O
     * tipo camara do servico primeiro (o Android so o da com a app no ecra), depois a camara.
     */
    fun onAppResumed() {
        groupCalls.hold(false)
        val cur = _ui.value.call
        if (cur != null && cur.phase != CallPhase.INCOMING && cur.phase != CallPhase.ENDED) CallService.ensure(getApplication())
        synchronized(senderLock) {
            if (!cameraHeld) return
            cameraHeld = false
        }
        val c = _ui.value.call
        val on = c != null && c.phase != CallPhase.ENDED && c.video.camera
        if (on) CallService.update(getApplication(), camera = true)
        callAudio?.videoHold(false)
        if (on) startSender()
    }

    private fun stopVideo() {
        stopSender()
        videoReceiver?.stop()
        videoReceiver = null
        stopNetWatch?.invoke()
        stopNetWatch = null
    }

    /** A vista da minha camara (aparece ou desaparece com o ecra). */
    fun setSelfPreview(st: android.graphics.SurfaceTexture?) {
        selfPreview = st
        videoSender?.setPreview(st)
    }

    /** A vista do video do outro. */
    fun setRemoteSurface(surface: android.view.Surface?) {
        remoteSurface = surface
        videoReceiver?.setSurface(surface)
    }

    // ------------------------------------------------------------------ utilitarios

    fun dismissError() = _ui.update { it.copy(error = null) }
    private fun status(s: String) = _ui.update { it.copy(status = s) }
    private fun delivery(s: String) { if (_ui.value.delivery != s) _ui.update { it.copy(delivery = s) } }
    private fun error(s: String) = _ui.update { it.copy(error = s) }
    /**
     * Trabalho em segundo plano. Qualquer erro e apanhado: ao bloquear, a base de
     * dados fecha e uma operacao que ja estava a meio pode falhar; isso nao pode
     * fechar a app.
     */
    private fun io(block: suspend () -> Unit) {
        viewModelScope.launch(Dispatchers.IO) {
            try {
                block()
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (qt != null) error(s(R.string.t_erro, e.safeMsg()))
            }
        }
    }

    override fun onCleared() {
        stopNetworkWatch?.invoke()
        stopNetworkWatch = null
        val owner = SealerCore.uiOwner === this
        if (owner) SealerCore.uiOwner = null
        if (owner) SealerCore.onRingEnded = null
        if (SystemCalls.listener === systemCalls) SystemCalls.listener = null
        // Chamada a meio: o outro lado e avisado ("desligou") antes de fechar o nucleo.
        val c = _ui.value.call
        val client = qt
        val endCall = client != null && c != null && c.phase != CallPhase.ENDED
        // Chamada de grupo a meio: o microfone e a camara param ja e o "sai" vai aos outros em
        // segundo plano, antes de fechar o nucleo. Antes nada disto acontecia: a captura continuava
        // a enviar sem ecra nenhum para desligar (o botao da notificacao so servia as chamadas a dois).
        val groupCallId = groupCalls.closeForScreenGone()
        val endGroup = client != null && groupCallId != null
        closeSession(closeCore = owner && !endCall && !endGroup)
        if (endCall) SealerCore.hangupInBackground(getApplication(), client!!, c!!.callId, closeAfter = owner && !endGroup)
        if (endGroup) SealerCore.leaveGroupCallInBackground(getApplication(), client!!, groupCallId!!, closeAfter = owner)
        pendingBioKey?.fill(0)
    }

    companion object {
        private const val PREF_PREMIUM_ENFORCED = "premium_enforced"
        /** Fotos da Comunidade pedidas de uma vez, e voltas no maximo por abertura do ecra. */
        private const val COMMUNITY_PHOTOS_PER_REQUEST = 20
        private const val COMMUNITY_MAX_ROUNDS = 60
        private const val PREF_LOCK_PENDING = "lock_pending"
        /** Ultima vez que se perguntou pelas medalhas retiradas (hora do telemovel). */
        private const val PREF_BADGES_CHECKED = "badges_checked"
        /** Fim de uma chamada: quanto se espera pelos envios a meio antes de bloquear. */
        private const val LOCK_WAIT_MS = 5_000L
        private const val PREF_PREMIUM_ACTIVE = "premium_active"
        private const val PREMIUM_TIMEOUT_MS = 4_000L
        private const val PREF_PREMIUM_UNTIL = "premium_until"
        /** Copia de recuperacao: espera um pouco depois de uma mudanca (junta varias seguidas). */
        private const val BACKUP_DELAY_MS = 3_000L
        /** Conta por registar ha mais do que isto: o ecra principal di-lo (1.3.0). */
        private const val REGISTER_LATE_MS = 20_000L
        /** Entre dois registos no mesmo relay: ele aceita 10 por minuto. */
        private const val REGISTER_GAP_MS = 6_500L
        /** Sem relay, o registo espera pela rececao, no maximo isto. */
        private const val REGISTER_BLIND_MS = 60_000L
        /** Um lote de anexo que falhou conta como muito lento. */
        private const val BATCH_FAILED_MS = 600_000uL
        /** Sem entrega imediata (relay antigo): perguntar de 3 em 3 s. */
        private const val POLL_MS = 3_000L
        /** Em segundo plano ha mais do que isto: fecha as ligacoes ao relay (poupa bateria). */
        private const val BACKGROUND_GRACE_MS = 30_000L
        /** Maximo que se espera por anexos a meio antes de fechar, em segundo plano. */
        private const val BACKGROUND_TRANSFER_MAX_MS = 5 * 60_000L
        /** Espera maxima de cada pedido de espera (o relay limita a 25 s). */
        private const val WAIT_SECONDS = 25
        /** Tempo pela resposta a um pedido de espera: a espera mais margem para a rede. */
        private const val WAIT_TIMEOUT_MS = 35_000L
        /** Com um relay sem entrega imediata, voltar a tentar a espera ao fim deste tempo. */
        private const val WAIT_RETRY_MS = 5 * 60_000L
        /** Uma espera vazia que acaba antes disto foi interrompida por outro pedido (0.9.45). */
        private const val INTERRUPTED_MS = 1_000L
        /** Pausa antes de voltar a esperar depois de uma interrupcao. */
        private const val INTERRUPT_PAUSE_MS = 20L
        /** Etiqueta dos registos (adb logcat -s SealerRelay). Nunca regista conteudo nem chaves. */
        private const val TAG = "SealerRelay"
        const val MY_PHOTO = "\u0000eu"
        /** Resposta de um relay a um pedido que nao conhece (relay sem entrega imediata). */
        private const val RELAY_UNKNOWN_REQUEST = "mensagem invalida"
        private const val MAX_PAGES = 20
        private const val MAX_TEXT_BYTES = 9_000
        private const val PAGE = 50
        /** Maximo de mensagens relidas de cada vez que algo muda na conversa aberta. */
        private const val REFRESH_MAX = 200
        /** Bytes cifrados por bloco de anexo (igual ao Rust e ao relay). */
        private const val CHUNK = 40_960uL
        /** Nova tentativa de abrir uma sessao que falhou em [restartSessions] (1.0.4). */
        private const val RESTART_RETRY_MS = 5 * 60_000L
        /** Recuperacao: tempo maximo por pedido a um relay antes de passar ao seguinte. */
        private const val RECOVERY_TRY_MS = 20_000L
        private const val RETRY_MS = 15_000L
        private const val RETRY_MAX_MS = 5 * 60_000L
        /** Recusas seguidas de um anexo antes de ficar como falhado. */
        private const val TRANSFER_MAX_TRIES = 5
        /** De quanto em quanto tempo se atualiza quem esta online (com a app aberta). */
        private const val PRESENCE_TICK_MS = 60_000L
        /** Fotos e badges dos contactos: relidos no maximo de minuto a minuto por mensagens novas. */
        private const val PHOTO_SYNC_MS = 60_000L
        /** Quanto tempo fica no ecra "Chamada terminada". */
        private const val ENDED_SHOW_MS = 2_000L
        /** Ao voltar ao ecra: quanto se espera pela resposta do relay antes de voltar a ligar. */
        private const val LINK_CHECK_MS = 3_000L
        /** A chamada de grupo tem este tempo para ficar com o que a chamada a dois deixou. */
        private const val HANDOVER_WAIT_MS = 5_000L
        /** Videochamada atendida sem "tenho video" do outro ao fim disto: a camara desliga-se. */
        private const val NO_VIDEO_AFTER_MS = 5_000L
        /** Sem imagens do outro ha mais disto: mostra a foto ou a inicial dele no lugar do video. */
        private const val REMOTE_STALL_MS = 2_000L
        fun minCodeLen(): Int = uniffi.qt_ffi.appLockMinCodeLen().toInt()
    }
}

/** O relay respondeu, mas recusou (ou respondeu outra coisa): nao e falta de rede. */
private class RelayRefusedException(msg: String) : IOException(msg)

/** O relay recusou por limite de pedidos da conta ([relayRateLimitedReason]): tentar mais tarde. */
private class RelayLimitException : Exception("limite de pedidos do relay")

private fun RelayResponse.describe(): String = when (this) {
    is RelayResponse.Error -> reason
    else -> this::class.simpleName ?: "?"
}

/**
 * Mensagem curta e SEGURA para mostrar/registar: nunca inclui conteudo nem chaves. Falhas de
 * rede aparecem como "Sem ligacao ao servidor" na lingua da app (0.9.23; antes apareciam os
 * textos tecnicos, em portugues sem acentos). O detalhe fica no registo do RelayLink.
 */
internal fun Exception.safeMsg(): String = when (this) {
    is QtException -> this::class.simpleName ?: "erro"
    is RelayRefusedException -> message ?: "recusado"
    is IOException -> s(R.string.t_sem_ligacao_ao_servidor)
    else -> (message ?: this::class.simpleName ?: "erro").take(120)
}
