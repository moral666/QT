import AVFoundation
import CallKit
import Combine
import Foundation
import LocalAuthentication
import SwiftUI
import UIKit
import UserNotifications

/// A prova de trabalho maior, quando ha muita gente a criar conta (1.3.0).
enum BigProof {
    case idle
    /// A calcular: o ecra diz que pode demorar e deixa cancelar.
    case working
    /// A pessoa cancelou: a conta fica, com um botao para tentar de novo.
    case stopped
}

struct UiState {
    var loading = true
    var hasIdentity = false
    var publicId = ""
    var relayUrl = Config.relayURL
    var relayKeyHex = Config.relayPin
    /// Estado da ligacao: nunca mostrado na app (decisao do Nuno), so no registo.
    var status = ""
    /// A conta ainda nao esta no relay, ha mais de 20 s: linha discreta no ecra principal (1.3.0).
    var registering = false
    /// A prova maior, com muita gente a criar conta.
    var bigProof = BigProof.idle
    var error: String?
    var contacts: [Contact] = []
    /// Conversas com historico (vem do SQLCipher, no Rust), a mais recente primeiro.
    var conversations: [ConversationSummary] = []
    /// Conversa aberta (contactId ou "g:...") e a janela de mensagens, da MAIS RECENTE para a mais antiga.
    var openChatId: String?
    var chatMessages: [ChatMessage] = []
    var chatHasMore = false
    /// Enviar recibos "Visto" (o utilizador pode desligar).
    var readReceipts = true
    /// Notificacoes com a app fechada (interruptor "Notificações").
    var pushOn = true
    /// Ja se pediu a permissao de notificacoes uma vez.
    var pushAsked = false
    /// Safety number a mostrar (nome + 60 digitos), ou nil.
    var safetyNumber: String?
    // ----- bloqueio da app -----
    var locked = false
    var lockEnabled = false
    var bioEnabled = false
    var bioAvailable = false
    var lockTimeoutMs: Int64 = defaultLockTimeoutMs
    var unlocking = false
    var lockMessage: String?
    /// Progresso (0 a 1) dos anexos a enviar/descarregar, por message_id.
    var transfers: [String: Double] = [:]
    /// Nao foi possivel apagar a conta no servidor (motivo). Nada foi apagado.
    var wipeServerFailed: String?
    /// Contactos bloqueados (contactId).
    var blocked: Set<String> = []
    /// Convites: quem me escreveu sem estar nos contactos (contactId).
    var invites: Set<String> = []
    /// Aceitou os termos de utilizacao em vigor (termsVersion).
    var termsAccepted = true
    /// Grupos (ate 10 pessoas). A conversa de cada um tem o id `conversationId` ("g:...").
    var groups: [GroupInfo] = []
    /// Mostrar aos contactos quando estou online (e ver o deles).
    var presenceOn = true
    /// Contactos com a app aberta agora (contactId). So em memoria.
    var online: Set<String> = []
    /// Chamada de voz a decorrer.
    var call: CallUi?
    /// Fotos de perfil dos contactos (contactId). So em memoria.
    var photos: [String: UIImage] = [:]
    var myPhoto: UIImage?
    /// Badges dos contactos (contactId -> numero, so os que tem). Verificados no Rust.
    var badges: [String: Int] = [:]
    /// O meu badge (0 = nenhum).
    var myBadge: Int = 0
    /// Daqui a quantos ms posso trocar de foto (0 = ja).
    var photoNextChangeMs: Int64 = 0
    /// Foto escolhida e ja reduzida, a espera de "Aplicar". So em memoria.
    var photoPreview: UIImage?
    /// Aviso curto a mostrar uma vez (ex.: "Foto atualizada").
    var notice: String?
    /// Chave de recuperacao (12 palavras) ativa neste iPhone.
    var recoveryOn = false
    /// Palavras a mostrar agora (ao criar ou ao pedir para as ver); `nil` fora disso.
    var recoveryWords: [String]?
    /// A gerar palavras, a recuperar a conta ou a apagar a copia.
    var recoveryBusy = false
    /// Pedir o codigo da app antes de ver ou gerar as palavras de recuperacao (0.9.23).
    var recoveryAskCode = false
    /// Texto que nao chegou a ser enviado: volta a caixa de escrita (0.9.23).
    var unsentText: (conversationId: String, text: String)?
    /// Premium (0.9.20): com o bloqueio ligado, quem nao tem premium so envia texto.
    var premiumLock = false
    var premium = false
    /// Premium dado pelo relay: ate quando (ms); 0 = nao.
    var premiumUntil: Int64 = 0
    var showPremium = false
    /// Comunidade (0.9.52): pessoas com medalha, so foto e medalha, pela ordem da lista.
    var showCommunity = false
    var community: [CommunityMemberUi] = []
    /// A falar com o relay (a lista guardada ja esta no ecra).
    var communityLoading = false
    /// A lista de contactos guardada nao abriu (0.9.23): nada e gravado por cima ate o
    /// utilizador escolher reabrir a app ou comecar uma lista nova.
    var contactsUnreadable = false
    /// Grupos que esperam que eu aceite ou recuse (ex.: sai e voltaram a pôr-me) (1.2.0).
    var groupInvites: [GroupInvite] = []
    /// Bloqueio da app ativo e uma chamada a chegar ao ecra, a mudar para grupo ou acabada agora
    /// (falta so bloquear): entretanto nao se mostra nada das conversas (1.2.0).
    var callWaiting = false
    /// Contactos com video (o botao da videochamada so aparece para eles). Vem do Rust.
    var videoContacts: Set<String> = []

    func groupOf(_ conversationId: String) -> GroupInfo? {
        conversationId.hasPrefix("g:") ? groups.first { $0.conversationId == conversationId } : nil
    }

    /// Nome de um membro de um grupo: "Tu", o nome nos contactos, ou um nome curto.
    func memberName(_ contactId: String) -> String {
        if publicId.count >= 68, contactIdOf(publicId) == contactId { return s("t_tu") }
        return contacts.first { $0.contactId == contactId }?.nickname ?? s("t_membro", String(contactId.prefix(6)))
    }

    func contact(_ id: String) -> Contact? { contacts.first { $0.contactId == id } }
}

enum CallPhase { case calling, ringingOut, incoming, active, ended }

struct CallUi: Equatable {
    let callId: String
    let contactId: String
    var name: String
    var phase: CallPhase
    /// Quando foi atendida (relogio monotono, s), para o contador.
    var answeredAt: Double = 0
    var muted = false
    var speaker = false
    var endText = ""
    /// Videochamada (quem liga comecou com a camara ligada): "Videochamada de [Nome]".
    var videoCall = false
    var video = VideoUi()
}

/// Video da chamada (0.9.50, igual ao VideoUi do Android).
struct VideoUi: Equatable {
    /// Os dois lados tem video: o botao da camara aparece.
    var supported = false
    /// A minha camara ligada.
    var camera = false
    var front = true
    /// Aceitei o video do outro.
    var accepted = false
    /// Recusei o pedido atual do outro ("Agora nao").
    var declined = false
    var peerCamera = false
    var peerAccepts = false
    var peerDeclined = false
    /// O video do outro parou (pausa por rede, sem ligacao direta ou outra razao): o ecra mostra so a
    /// foto ou a inicial dele, sem texto.
    var remoteStalled = false
    /// Quanto rodar o video do outro (graus, sentido dos ponteiros).
    var remoteRotation: UInt32 = 0

    /// "[Nome] quer mostrar video": a camara dele ligada e eu ainda nao respondi.
    var request: Bool { peerCamera && !accepted && !declined }
    /// "A espera de [Nome]...": a minha camara ligada e ele ainda nao respondeu.
    var waiting: Bool { camera && !peerAccepts && !peerDeclined }
    /// O video do outro esta no ecra.
    var showRemote: Bool { accepted && peerCamera }
}

/// Versao dos termos de utilizacao: subir quando mudarem, para voltar a pedir a aceitacao.
let termsVersion = 1
let defaultLockTimeoutMs: Int64 = 60_000

/// Relogio que conta tambem com o iPhone a dormir (como o elapsedRealtime do Android).
func monotonicSeconds() -> Double { Double(clock_gettime_nsec_np(CLOCK_MONOTONIC)) / 1e9 }

/// Mesma logica que o MainViewModel.kt (e o SealerCore.kt) do Android. Um so por processo
/// (`AppModel.shared`): o ecra e o segundo plano (chamadas acordadas pelo PushKit) usam o
/// mesmo QtClient, porque dois na mesma base de dados estragavam o Double Ratchet.
/// O estado vive na thread principal; tudo o que toca no SQLCipher/criptografia corre em
/// `background { }`.
@MainActor
final class AppModel: ObservableObject {
    static let shared = AppModel()

    @Published private(set) var ui = UiState()

    /// Chamadas de grupo (0.9.64; ver Calls/GroupCall.swift). As mudancas dela redesenham a app.
    lazy var groupCalls: GroupCallModel = makeGroupCalls()
    private var groupCallsSink: AnyCancellable?

    private func makeGroupCalls() -> GroupCallModel {
        let m = GroupCallModel()
        m.onAct = { [weak self] in self?.tryNow() }
        m.attach(
            client: { [weak self] in self?.qt },
            flush: { [weak self] in await self?.flushOutbox() },
            nameOf: { [weak self] id in self?.ui.memberName(id) ?? id },
            busy: { [weak self] in self?.ui.call.map { $0.phase != .ended } ?? false },
            onError: { [weak self] m in self?.showError(m) },
            ensureSessions: { [weak self] ids in
                guard let self, let client = self.qt else { return }
                await self.ensureSessions(client, ids)
            },
            isContact: { [weak self] cid in self?.ui.contacts.contains { $0.contactId == cid } ?? false },
            takeHandover: { [weak self] in self?.takeHandover() },
            takePendingRing: { [weak self] in
                guard let self, let pr = self.pendingRing else { return nil }
                self.pendingRing = nil
                return pr.uuid
            },
            consumeAnswer: { [weak self] in
                guard let self, self.answerRequested() else { return false }
                self.answerRequestedAt = 0
                return true
            },
            callKitName: { [weak self] cid in
                guard let self, let c = self.ui.contact(cid) else { return "" }
                return self.callKitName(c)
            },
            onEnding: { [weak self] in self?.coverForLock() },
            onEnded: { [weak self] in self?.lockSoon() }
        )
        groupCallsSink = m.objectWillChange.sink { [weak self] _ in self?.objectWillChange.send() }
        return m
    }
    /// So na build de testes (Debug): as ultimas linhas do registo da chamada, no ecra da chamada.
    @Published private(set) var callDiag: [String] = []

    private let prefs = UserDefaults.standard   // so URL do relay, chave PUBLICA e opcoes (nao secretos)
    private var qt: QtClient?
    /// Chave da lista de contactos; so existe em memoria com a base de dados aberta.
    private var contactsKey: Data?
    /// O ficheiro dos contactos existe mas nao abriu nesta sessao: nao se grava por cima nem
    /// se envia a copia de recuperacao (ver `saveContacts`).
    private var contactsBroken = false
    /// A ligacao ao relay: uma so para tudo desde a 0.9.32 (pedidos, espera por mensagens e
    /// anexos; antes eram tres). Os pedidos vao em fila e um envio acaba a espera (ver RelayLink).
    private var link: RelayLink?
    private var poller: Task<Void, Never>?
    private var transferTask: Task<Void, Never>?
    private var transferKick: AsyncStream<Void>.Continuation?
    /// Avisa quando o iPhone muda de rede.
    private let networkWatch = NetworkWatch()
    /// A pausa entre tentativas de receber; `kickNow` acaba com ela (ver `awaitRetry`).
    private let retryPause = RetryPause()
    /// Quanto esperar entre tentativas com o relay sem responder (1.3.0).
    private let pace = RetryPace()
    /// Lotes dos anexos, a enviar e a descarregar: ficam com o que a rede mostrou aguentar.
    private let uploadPace = BatchPace()
    private let downloadPace = BatchPace()
    // ------------------------------------------------------------- registo da conta (1.3.0)
    private var registerTask: Task<Void, Never>?
    /// "Tenta registar ja": outra rede, a app voltou ao ecra, ou o relay diz que falta a conta.
    private let registerPause = RetryPause()
    /// Quanto esperar entre rondas de registo. Fora do ciclo: mudar de relay comeca outro ciclo.
    private let registerWaits = RetryPace()
    /// O calculo da prova maior em curso.
    private var proofJob: ProofJob?
    /// Bits que o relay da conta pediu, por provar ou ja provados.
    private var proofBits: UInt32?
    /// Relays que nesta ronda disseram que nao tem lugar.
    private var noRoom: [RelayWithoutRoom] = []
    /// Quando se publicou em cada relay (ele aceita 10 registos por minuto).
    private var registeredAt: [String: Double] = [:]
    /// Mostra a linha "ainda nao esta pronta" ao fim de `registerLateSeconds`.
    private var lateTask: Task<Void, Never>?
    /// A apagar a conta: o relay deixar de a conhecer e o que se quer.
    private var wiping = false
    private let flushLock = AsyncLock()
    private let receiveLock = AsyncLock()
    /// Quando a app foi para segundo plano (relogio monotono).
    private var hiddenAt: Double?
    private var pauseTask: Task<Void, Never>?
    private var linksPaused = false
    /// As chaves publicas ainda nao foram republicadas desde que a app abriu.
    private var publishOnResume = false
    /// A app esta no ecra (cena ativa).
    private(set) var visible = false
    /// Confirmar os IDs publicos antes de enviar ou denunciar (1.2.0).
    private let publicIds = PublicIds()
    private var presenceTask: Task<Void, Never>?
    private var deletedNotified = Set<String>()
    private var photoCache: [String: (Int, UIImage)] = [:]
    private var pendingPhoto: Data?
    private var bgTask: UIBackgroundTaskIdentifier = .invalid
    /// Anexos decifrados em memoria (imagens e voz; ficheiros nunca).
    private let attachmentCache = AttachmentCache()
    // ------------------------------------------------------------- chamadas
    private var callAudio: CallAudio?
    private var callIO: CallAudioIO?
    /// O CallKit ja ativou o audio desta chamada (so entao se liga o microfone).
    private var audioSessionActive = false
    private var callTicker: Task<Void, Never>?
    /// Eventos de chamada lidos mas ainda por tratar.
    private var callStatsTick = 0
    /// Chamada mostrada pelo CallKit (callId -> UUID).
    private var callKitIds: [String: UUID] = [:]
    /// O que a chamada a dois deixou para a de grupo, ate o grupo ficar com isso.
    private var handover: CallHandover?
    /// Push VoIP que ainda nao se sabe de que chamada e (bloqueio da app, ou a oferta ainda a chegar).
    /// `locked`: tocou com a app ja bloqueada (no fim nao se bloqueia outra vez).
    private var pendingRing: (uuid: UUID, at: Double, locked: Bool)?
    /// Carregou-se em "Atender" no CallKit antes de a app saber qual era a chamada.
    private var answerRequestedAt: Double = 0
    // ------------------------------------------------------------- video (0.9.50)
    /// Camara + codificador, descodificador e o aviso de mudanca de rede.
    private var videoSender: VideoSender?
    private var videoReceiver: VideoReceiver?
    private var videoNet: VideoNet?
    /// A minha camara esta ligada mas parada porque a app saiu do ecra.
    private var cameraHeld = false
    /// A sessao da minha camara (a pre-visualizacao liga-se a ela) e a camada do video do outro.
    @Published private(set) var selfVideoSession: AVCaptureSession?
    @Published private(set) var remoteVideoLayer: AVSampleBufferDisplayLayer?

    private static let pollSeconds: Double = 3
    /// Conta por registar ha mais do que isto: o ecra principal di-lo (1.3.0).
    private static let registerLateSeconds: UInt64 = 20
    /// Entre dois registos no mesmo relay: ele aceita 10 por minuto.
    private static let registerGapSeconds: Double = 6.5
    /// Sem relay, o registo espera pela rececao, no maximo isto.
    private static let registerBlindSeconds: Double = 60
    /// Com a conta registada: fica a espera de um aviso do relay.
    private static let registerIdleSeconds: Double = 86_400
    /// Um lote de anexo que falhou conta como muito lento.
    private static let batchFailedMs: UInt64 = 600_000
    private static let backgroundGraceSeconds: UInt64 = 25
    private static let waitSeconds: UInt32 = 25
    private static let waitTimeoutSeconds: Double = 35
    private static let waitRetrySeconds: Double = 300
    private static let relayUnknownRequest = "mensagem invalida"
    /// Recuperacao: tempo maximo por pedido a um relay antes de passar ao seguinte.
    private static let recoveryTryNanos: UInt64 = 20_000_000_000
    private static let maxPages = 20
    private static let maxTextBytes = 9_000
    private static let page = 50
    private static let refreshMax = 200
    private static let chunk: UInt64 = 40 * 1024
    private static let presenceTickSeconds: UInt64 = 60
    private static let endedShowSeconds: Double = 2
    /// Videochamada para quem afinal nao tem video: a camara desliga-se ao fim disto.
    private static let noVideoAfterSeconds: Double = 5
    /// Sem imagens do outro ha mais do que isto: mostra so a foto ou a inicial dele.
    private static let remoteStallSeconds: Double = 2
    /// Quanto tempo uma chamada toca (igual ao Rust).
    static let ringSeconds: Double = 45
    private static let answerValidSeconds: Double = 60
    /// Fim de uma chamada: quanto se espera pelos envios a meio antes de bloquear (decimos de segundo).
    private static let lockWaitTenths = 50
    static let myPhotoKey = "\u{0}eu"

    private init() {
        // Aberta pelo utilizador (inactive -> active) ou acordada em segundo plano por uma chamada.
        visible = UIApplication.shared.applicationState != .background
        AppFiles.cleanTemporary()
        Task { await openStorage() }
        presenceTask = Task { [weak self] in await self?.presenceLoop() }
        networkWatch.start { [weak self] in
            Task { @MainActor in self?.onNewNetwork() }
        }
    }

    // ================================================================ armazenamento

    private func dbFile() throws -> URL { try AppFiles.url("qt.db") }

    /// Abre a base de dados, ou mostra o ecra de bloqueio se o codigo estiver ativo.
    private func openStorage() async {
        do {
            if await background({ StorageKeyProvider.lockEnabled() }) {
                showLocked()
                return
            }
            let db = try dbFile()
            let key = try await background { try StorageKeyProvider.storageKey(dbFile: db) }
            try await openClient(key)
        } catch is AppLockedError {
            showLocked()
        } catch let e as SecureStoreError {
            // Nunca se cria uma chave nova por cima: o utilizador decide se apaga os dados locais.
            ui.loading = false
            ui.error = s("t_chave_do_armazenamento_seguro_indisponivel", e.message)
        } catch {
            ui.loading = false
            ui.error = s("t_nao_foi_possivel_abrir_o_armazenamento", safeMessage(error))
        }
    }

    /// Abre o QtClient com a chave do armazenamento. Apaga `key` da memoria no fim.
    private func openClient(_ key: Data) async throws {
        let db = try dbFile()
        let ck = contactsKeyFrom(key)
        let client: QtClient = try await background {
            var k = key
            defer { k.resetBytes(in: 0..<k.count) }
            AppFiles.applyProtection()
            return try QtClient.open(path: db.path, storageKey: k)
        }
        contactsKey = ck
        try await setupClient(client)
    }

    private func setupClient(_ client: QtClient) async throws {
        qt = client
        groupCalls.moveNameToCore(client)
        guard let ck = contactsKey else { throw SecureStoreError(message: "sem a chave dos contactos") }
        // O relay da conta, da lista fixa da build (federacao, `Relays`), em todas as builds. O relay
        // de teste das builds Debug ate a 0.9.52 (`relay_url`/`relay_key`) ja nao conta: sai.
        prefs.removeObject(forKey: "relay_url")
        prefs.removeObject(forKey: "relay_key")
        let home = Relays.home(prefs)
        let url = home.url
        let pin = home.pin
        // As ofertas de chamada levam o relay da conta quando nao e o principal (fase 4).
        try? client.callSetRelay(name: Relays.callName(prefs))
        struct Loaded: Sendable {
            let has: Bool; let publicId: String; let contacts: [Contact]; let contactsBroken: Bool
            let convs: [ConversationSummary]
            let blocked: [String]; let invites: [String]; let groupInvites: [GroupInvite]
            let lockEnabled: Bool; let recoveryOn: Bool
        }
        let l = try await background { () -> Loaded in
            var contacts: [Contact] = []
            var broken = false
            do {
                contacts = try ContactStore.load(key: ck)
                if !contacts.isEmpty, ContactStore.isLegacy() { try? ContactStore.save(contacts, key: ck) }
            } catch {
                broken = true
            }
            let has = try client.hasIdentity()
            let pid = try has ? client.exportPublicIdentity().publicId : ""
            return Loaded(
                has: has, publicId: pid,
                contacts: contacts, contactsBroken: broken, convs: try client.conversations(),
                blocked: try client.blockedContacts(), invites: try client.pendingIntros(),
                groupInvites: has ? (try? client.groupInvites()) ?? [] : [],
                lockEnabled: StorageKeyProvider.lockEnabled(),
                recoveryOn: has ? try client.recoveryEnabled() : false
            )
        }
        var u = ui
        u.loading = false
        u.hasIdentity = l.has
        u.relayUrl = url
        u.relayKeyHex = pin
        u.publicId = l.publicId
        u.contacts = l.contacts
        contactsBroken = l.contactsBroken
        u.contactsUnreadable = l.contactsBroken
        if l.contactsBroken { log("SealerRelay", "contactos: o ficheiro nao abriu") }
        u.conversations = l.convs
        u.readReceipts = prefs.object(forKey: "read_receipts") as? Bool ?? true
        u.pushOn = prefs.object(forKey: "push_on") as? Bool ?? true
        u.pushAsked = prefs.bool(forKey: "push_asked")
        u.locked = false
        u.unlocking = false
        u.lockMessage = nil
        u.lockEnabled = l.lockEnabled
        u.bioEnabled = BioUnlock.isEnabled()
        u.bioAvailable = BioUnlock.isAvailable()
        u.lockTimeoutMs = (prefs.object(forKey: "lock_timeout_ms") as? Int64) ?? defaultLockTimeoutMs
        u.blocked = Set(l.blocked)
        u.invites = Set(l.invites)
        u.groupInvites = l.groupInvites
        u.recoveryOn = l.recoveryOn
        u.premiumLock = prefs.bool(forKey: "premium_enforced")
        u.premiumUntil = (prefs.object(forKey: "premium_until") as? Int64) ?? 0
        u.premium = premiumNow(u.premiumUntil, active: prefs.object(forKey: "premium_active") as? Bool)
        u.termsAccepted = prefs.integer(forKey: "terms_version") >= termsVersion
        u.presenceOn = prefs.object(forKey: "presence") as? Bool ?? true
        u.online = []
        ui = u
        await syncPresence(client)
        if l.has {
            // Ecra visivel, ou uma chamada acordou a app (PushKit): liga ja. Senao, ao voltar.
            if visible || pendingRing != nil { await startLink() } else { linksPaused = true; publishOnResume = true }
        }
        await refreshViews(client)
    }

    /// Ecra de bloqueio, sem nenhum dado das conversas no estado.
    private func showLocked(_ message: String? = nil) {
        photoCache.removeAll()
        var u = UiState()
        u.loading = false
        u.locked = true
        u.lockEnabled = true
        u.bioEnabled = BioUnlock.isEnabled()
        u.bioAvailable = BioUnlock.isAvailable()
        u.lockTimeoutMs = (prefs.object(forKey: "lock_timeout_ms") as? Int64) ?? defaultLockTimeoutMs
        u.lockMessage = message
        u.call = ui.call.flatMap { $0.phase == .ended ? nil : $0 }
        ui = u
    }

    /// Fecha a base de dados e as ligacoes ao relay; apaga as chaves da memoria.
    private func closeSession() {
        stopCallMedia()
        for (_, uuid) in callKitIds { CallKitBridge.shared.reportEnded(uuid, reason: .remoteEnded) }
        callKitIds.removeAll()
        ui.call = nil
        closeLinks()
        lateTask?.cancel(); lateTask = nil
        attachmentCache.clear()
        FilePreview.clear()
        pendingPhoto = nil
        qt = nil
        if let n = contactsKey?.count { contactsKey?.resetBytes(in: 0..<n) }
        contactsKey = nil
    }

    private func closeLinks() {
        stopRegister()
        poller?.cancel(); poller = nil
        transferTask?.cancel(); transferTask = nil
        let l = link
        link = nil
        Task { await l?.close() }
    }

    // ================================================================ bloqueio da app

    /// Bloqueia ja (so se o bloqueio estiver ativo).
    func lockNow() {
        // Durante uma chamada (a dois ou de grupo) nao se fecha a base de dados: a chamada precisa dela.
        guard ui.lockEnabled, !ui.locked, !inCall() else { return }
        closeSession()
        showLocked()
    }

    /// Ha uma chamada no ecra (a dois ou de grupo, a tocar ou atendida) ou a tocar no CallKit.
    private func inCall() -> Bool { ui.call != nil || groupCalls.ui != nil || pendingRing != nil }

    /// Com o bloqueio ativo, tapa as conversas ate se bloquear ou ate a chamada aparecer.
    private func coverForLock() { if ui.lockEnabled, !ui.locked { ui.callWaiting = true } }

    /// Acabou uma chamada (a dois ou de grupo, atendida ou nao): com o bloqueio ativo, a app
    /// bloqueia (1.2.0). Espera primeiro pelo que estiver a sair ou a chegar (fechar a base de dados
    /// a meio perdia o aviso de "desligou"), com o ecra ja tapado (`coverForLock`).
    private func lockSoon() {
        guard ui.lockEnabled, !ui.locked else { return }
        let bg = UIApplication.shared.beginBackgroundTask(withName: "sealer-bloqueio")
        Task {
            for _ in 0..<Self.lockWaitTenths {
                let receiving = await receiveLock.busy
                let sending = await flushLock.busy
                if !receiving && !sending { break }
                try? await Task.sleep(nanoseconds: 100_000_000)
            }
            if CallLock.lockAtEnd(lockEnabled: ui.lockEnabled, locked: ui.locked, otherCall: inCall()) {
                lockNow()
            } else if ui.callWaiting {
                ui.callWaiting = pendingRing != nil
            }
            if bg != .invalid { UIApplication.shared.endBackgroundTask(bg) }
        }
    }

    /// A app saiu do ecra (cena em segundo plano). Conta o tempo para o bloqueio e, ao fim de
    /// alguns segundos, fecha as ligacoes ao relay (o iOS corta-as de qualquer forma).
    func onAppHidden() {
        guard visible else { return }
        visible = false
        hiddenAt = monotonicSeconds()
        Task { await presenceAnnounce(false) }
        scheduleAutoLock()
        pauseTask?.cancel()
        // Videochamada: a minha camara pausa em silencio; a voz continua.
        holdCameraForBackground()
        if ui.call != nil || groupCalls.ui != nil { return }   // chamada: o CallKit (ou o audio do grupo) mantem a app viva, as ligacoes ficam
        // O iOS da ~30 s para acabar o que estava a meio (envios, "offline", recibos).
        if bgTask == .invalid {
            bgTask = UIApplication.shared.beginBackgroundTask(withName: "sealer-envios") { [weak self] in
                MainActor.assumeIsolated { self?.pauseLinks(); self?.endBackgroundTask() }
            }
        }
        pauseTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: Self.backgroundGraceSeconds * 1_000_000_000)
            guard let self, !Task.isCancelled else { return }
            self.pauseLinks()
            self.endBackgroundTask()
        }
    }

    private var autoLockTask: Task<Void, Never>?

    /// Bloqueia em segundo plano quando passa o tempo escolhido; com "Imediatamente", logo ao
    /// sair (0.9.23). Antes so se via ao voltar a app, e a base de dados e as chaves ficavam em
    /// memoria entretanto. Com uma chamada (no ecra ou a tocar) bloqueia quando ela acabar (`lockSoon`).
    private func scheduleAutoLock() {
        autoLockTask?.cancel()
        autoLockTask = nil
        guard ui.lockEnabled, !ui.locked else { return }
        let ms = ui.lockTimeoutMs
        if ms <= 0 { lockInBackground(); return }
        autoLockTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(ms) * 1_000_000)
            guard let self, !Task.isCancelled else { return }
            self.lockInBackground()
        }
    }

    private func lockInBackground() {
        guard !visible else { return }
        lockNow()
    }

    private func endBackgroundTask() {
        if bgTask != .invalid {
            UIApplication.shared.endBackgroundTask(bgTask)
            bgTask = .invalid
        }
    }

    /// A app voltou ao ecra: bloqueia se passou o tempo escolhido; senao, religa ao relay.
    func onAppVisible() {
        let wasVisible = visible
        visible = true
        registerWaits.reset()   // tambem com as ligacoes fechadas ou a app bloqueada
        resumeCameraAfterBackground()
        autoLockTask?.cancel(); autoLockTask = nil
        pauseTask?.cancel(); pauseTask = nil
        endBackgroundTask()
        UNUserNotificationCenter.current().removeAllDeliveredNotifications()
        if let t = hiddenAt {
            hiddenAt = nil
            if ui.lockEnabled, !ui.locked, monotonicSeconds() - t >= Double(ui.lockTimeoutMs) / 1000 {
                lockNow()
            }
        }
        if ui.locked || ui.loading { return }
        if !wasVisible, let w = link {
            // Em segundo plano o iOS corta as ligacoes: a espera pendente estaria num socket morto.
            // O proximo pedido volta a ligar.
            Task { await w.close() }
        }
        if link != nil { kickNow() }
        resumeLinks()
        Task {
            guard let c = qt else { return }
            if link != nil { await presenceAnnounce(true) }
            await pollOnce()
            await refreshViews(c)
        }
        kickTransfers()
    }

    private func pauseLinks() {
        if visible || qt == nil || link == nil || ui.call != nil || groupCalls.ui != nil || pendingRing != nil { return }
        closeLinks()
        linksPaused = true
        log("SealerRelay", "segundo plano: ligacoes ao relay fechadas")
    }

    private func resumeLinks() {
        guard linksPaused else { return }
        linksPaused = false
        if ui.locked { return }
        Task {
            guard let c = qt, (try? await background({ try c.hasIdentity() })) == true, link == nil else { return }
            let publish = publishOnResume
            publishOnResume = false
            await startLink(publishBundle: publish)
        }
    }

    func unlockWithCode(_ code: String) {
        let wait = lockWaitMs()
        if wait > 0 { ui.lockMessage = waitMessage(wait); return }
        ui.unlocking = true
        ui.lockMessage = nil
        Task {
            do {
                let key = try await codeAttempt { try await background { try StorageKeyProvider.storageKeyWithCode(code) } }
                resetFails()
                try await openClient(key)
                afterUnlock()
            } catch QtError.Crypto {
                let w = registerFail()
                ui.unlocking = false
                ui.lockMessage = s("t_codigo_errado") + (w > 0 ? " " + waitMessage(w) : "")
            } catch QtError.InvalidInput {
                ui.unlocking = false
                ui.lockMessage = s("t_o_codigo_tem_pelo_menos_digitos", Self.minCodeLen)
            } catch {
                ui.unlocking = false
                ui.lockMessage = s("t_nao_foi_possivel_desbloquear", safeMessage(error))
            }
        }
    }

    /// Face ID / Touch ID / codigo do iPhone.
    func requestBioUnlock() {
        guard BioUnlock.isEnabled(), !ui.unlocking else {
            if !BioUnlock.isEnabled() { ui.bioEnabled = false }
            return
        }
        ui.unlocking = true
        ui.lockMessage = nil
        let reason = s("t_desbloquear", Config.appName)
        Task {
            guard let key = await background({ BioUnlock.open(reason: reason) }) else {
                ui.unlocking = false
                ui.bioEnabled = BioUnlock.isEnabled()
                if !ui.bioEnabled { ui.lockMessage = s("ios_bio_changed") }
                return
            }
            do {
                resetFails()
                try await openClient(key)
                afterUnlock()
            } catch {
                ui.unlocking = false
                ui.lockMessage = s("t_nao_foi_possivel_desbloquear_assim_usa")
            }
        }
    }

    /// Desbloqueada: uma chamada que tocou com a app bloqueada passa para o ecra.
    private func afterUnlock() {
        if pendingRing != nil || answerRequested() { Task { await pollOnce() } }
    }

    func enableLock(_ code: String) {
        Task {
            do {
                let db = try dbFile()
                try await background { try StorageKeyProvider.enableLock(code: code, dbFile: db) }
                resetFails()
                // Um Face ID antigo (de antes do bloqueio, ou de outra instalacao) nao fica a valer.
                BioUnlock.disable()
                ui.bioEnabled = false
                ui.lockEnabled = true
                ui.bioAvailable = BioUnlock.isAvailable()
            } catch QtError.InvalidInput {
                showError(s("t_o_codigo_tem_de_ter_pelo", Self.minCodeLen))
            } catch {
                showError(s("t_nao_foi_possivel_ativar_o_bloqueio", safeMessage(error)))
            }
        }
    }

    func disableLock(_ code: String) {
        if lockWaitMs() > 0 { showError(waitMessage(lockWaitMs())); return }
        Task {
            do {
                try await codeAttempt { try await background { try StorageKeyProvider.disableLock(code: code) } }
                BioUnlock.disable()
                resetFails()
                ui.lockEnabled = false
                ui.bioEnabled = false
            } catch QtError.Crypto {
                _ = registerFail()
                showError(s("t_codigo_errado"))
            } catch {
                showError(s("t_nao_foi_possivel_desativar_o_bloqueio", safeMessage(error)))
            }
        }
    }

    func changeCode(_ old: String, _ new: String) {
        if lockWaitMs() > 0 { showError(waitMessage(lockWaitMs())); return }
        Task {
            do {
                try await codeAttempt { try await background { try StorageKeyProvider.changeCode(old: old, new: new) } }
                resetFails()
                ui.notice = s("t_codigo_alterado")   // aviso curto, nao um erro
            } catch QtError.Crypto {
                _ = registerFail()
                showError(s("t_o_codigo_atual_esta_errado"))
            } catch QtError.InvalidInput {
                showError(s("t_o_codigo_tem_de_ter_pelo", Self.minCodeLen))
            } catch {
                showError(s("t_nao_foi_possivel_mudar_o_codigo", safeMessage(error)))
            }
        }
    }

    /// Ativar o Face ID: confirma o codigo e pede a autenticacao do iPhone.
    func startBioEnable(_ code: String) {
        guard BioUnlock.isAvailable() else { showError(s("ios_bio_unavailable")); return }
        if lockWaitMs() > 0 { showError(waitMessage(lockWaitMs())); return }
        let reason = s("t_ativar_desbloqueio_rapido")
        Task {
            do {
                var key = try await codeAttempt { try await background { try StorageKeyProvider.storageKeyWithCode(code) } }
                let k = key
                key.resetBytes(in: 0..<key.count)
                try await background {
                    var copy = k
                    defer { copy.resetBytes(in: 0..<copy.count) }
                    try BioUnlock.save(copy, reason: reason)
                }
                resetFails()
                ui.bioEnabled = true
            } catch QtError.Crypto {
                _ = registerFail()
                showError(s("t_codigo_errado"))
            } catch let e as LAError where [.userCancel, .appCancel, .systemCancel].contains(e.code) {
                // Cancelou o Face ID: nada a dizer.
            } catch {
                showError(s("t_nao_foi_possivel_ativar", safeMessage(error)))
            }
        }
    }

    func disableBio() {
        BioUnlock.disable()
        ui.bioEnabled = false
    }

    func setLockTimeout(_ ms: Int64) {
        prefs.set(ms, forKey: "lock_timeout_ms")
        ui.lockTimeoutMs = ms
    }

    /// Esqueci-me do codigo: so resta apagar tudo e comecar de novo.
    func wipeLockedData() { Task { await resetStorage() } }

    private func resetStorage() async {
        closeSession()
        BioUnlock.disable()
        StorageKeyProvider.deleteKeyFile()
        if let db = try? dbFile() {
            for suffix in ["", "-wal", "-shm", "-journal"] { try? FileManager.default.removeItem(atPath: db.path + suffix) }
            try? FileManager.default.removeItem(atPath: db.path + ".anexos")
        }
        ContactStore.wipe()
        contactsBroken = false
        for k in ["relay_url", "relay_key", "relay_home", "read_receipts", "push_on", "push_asked", "lock_timeout_ms", "terms_version",
                  "presence", "lock_fails", "lock_until", "lock_wait", "lock_wait_at", "lock_pending",
                  "premium_until", "premium_enforced", "premium_active", "badges_checked"] {
            prefs.removeObject(forKey: k)
        }
        ui = UiState()
        await openStorage()
    }

    /// Relogio desde que o iPhone ligou, em ms. Conta tambem com o iPhone a dormir e nao se muda
    /// nas definicoes (ao contrario da hora): mudar a hora ja nao salta a espera (0.9.22).
    private static func bootClockMs() -> Int64 {
        Int64(clock_gettime_nsec_np(CLOCK_MONOTONIC) / 1_000_000)
    }

    /// Espera que falta. Depois de reiniciar o iPhone o relogio volta a zero e a espera recomeca
    /// inteira (nunca fica mais curta).
    private func lockWaitMs() -> Int64 {
        // Uma tentativa ficou a meio (a app foi fechada durante o Argon2): conta como errada.
        if !attemptRunning, prefs.bool(forKey: "lock_pending") {
            prefs.removeObject(forKey: "lock_pending")
            _ = registerFail()
        }
        let wait = Int64(prefs.integer(forKey: "lock_wait"))
        guard wait > 0 else { return 0 }
        let now = Self.bootClockMs()
        var at = (prefs.object(forKey: "lock_wait_at") as? NSNumber)?.int64Value ?? now
        if at > now {   // o iPhone reiniciou
            at = now
            prefs.set(NSNumber(value: at), forKey: "lock_wait_at")
        }
        return max(0, wait - (now - at))
    }

    /// Tentativas erradas: depois de 5, espera 30 s, 1 min, 2 min... ate 15 min.
    private func registerFail() -> Int64 {
        let n = prefs.integer(forKey: "lock_fails") + 1
        let wait: Int64 = n < 5 ? 0 : min(30_000 << Int64(min(n - 5, 5)), 900_000)
        prefs.set(n, forKey: "lock_fails")
        prefs.set(Int(wait), forKey: "lock_wait")
        prefs.set(NSNumber(value: Self.bootClockMs()), forKey: "lock_wait_at")
        prefs.removeObject(forKey: "lock_until")   // formato antigo (hora do iPhone), ate a 0.9.21
        prefs.synchronize()   // no disco antes de mostrar "codigo errado"
        return wait
    }

    /// Ha uma tentativa com o codigo a decorrer (Argon2, ~1 s).
    private var attemptRunning = false

    /// Argon2 com o codigo: a tentativa fica marcada no disco ANTES de calcular (0.9.23). Se a
    /// app for fechada a meio, conta como errada na vez seguinte. Certa ou errada, sai no fim.
    private func codeAttempt<T>(_ op: () async throws -> T) async rethrows -> T {
        attemptRunning = true
        prefs.set(true, forKey: "lock_pending")
        prefs.synchronize()
        defer {
            prefs.removeObject(forKey: "lock_pending")
            prefs.synchronize()
            attemptRunning = false
        }
        return try await op()
    }

    private func resetFails() {
        for k in ["lock_fails", "lock_wait", "lock_wait_at", "lock_until"] { prefs.removeObject(forKey: k) }
    }

    private func waitMessage(_ ms: Int64) -> String { s("t_demasiadas_tentativas_tenta_de_novo_daqui", (ms + 999) / 1000) }

    static var minCodeLen: Int { Int(appLockMinCodeLen()) }

    // ================================================================ configuracao

    func createIdentity() {
        Task {
            guard let client = qt else { return }
            // Conta nova: comeca no relay que responde mais depressa (0.9.69; se estiver fechado
            // a contas novas, o startLink passa ao seguinte dessa ordem). Nada disto aparece no ecra.
            newRound()
            let order = await newAccountOrder()
            Relays.setHome(prefs, (Relays.byName(order.first) ?? Relays.main).name)
            log("SealerRelay", "conta nova: a registar em \(Relays.home(prefs).name)")
            let h = Relays.home(prefs)
            ui.relayUrl = h.url
            ui.relayKeyHex = h.pin
            try? client.callSetRelay(name: Relays.callName(prefs))
            do {
                let me = try await background { try client.createIdentity() }
                // Conta nova: "Mostrar quando estou online" comeca desligado (0.9.23).
                // Quem ja tinha conta fica como estava.
                newAccountPresenceOff()
                ui.hasIdentity = true
                ui.publicId = me.publicId
                await syncPresence(client)
                await startLink()
            } catch {
                showError(s("t_erro", safeMessage(error)))
            }
        }
    }

    private func newAccountPresenceOff() {
        prefs.set(false, forKey: "presence")
        ui.presenceOn = false
        ui.online = []
    }

    private func newLink(_ client: QtClient) -> RelayLink {
        RelayLink(qt: client, url: ui.relayUrl, pinnedRelayKeyHex: ui.relayKeyHex.isEmpty ? nil : ui.relayKeyHex, pace: pace) { [weak self] in
            // So quando se fica a saber: com `false` ja ha uma tentativa em curso ou marcada.
            guard (try? client.registrationMissing()) == true else { return }
            Task { @MainActor in self?.accountMissing() }
        }
    }

    /// Conta nova (0.9.69): a ordem dos relays medida pelo nucleo, so quando e precisa (ao criar a
    /// conta, ou quando o relay responde "sem contas novas", ex.: na recuperacao de uma conta que
    /// ja nao existe). Uma vez por sessao; as contas que ja existem nunca medem nem mudam por isto.
    private var measuredOrder: [String]?
    private func newAccountOrder() async -> [String] {
        if let o = measuredOrder { return o }
        let t0 = Date()
        let o = await background { Relays.newAccountOrder() }
        measuredOrder = o
        log("SealerRelay", "conta nova: ordem dos relays \(o.joined(separator: ", ")) (\(Int(Date().timeIntervalSince(t0) * 1000)) ms)")
        return o
    }
    /// Mudancas de relay nesta sessao (nunca anda aos saltos entre relays sem fim).
    private var relayMoves = 0

    /// Federacao (fase 3): o relay diz que a conta vive noutro ("conta noutro relay: X", ex.: conta
    /// recuperada noutro telemovel). Guarda o relay da conta e volta a ligar-se a ele (`publish`: ver
    /// `startLink`). Verdadeiro se mudou.
    private func moveRelay(_ reason: String, publish: Bool = true) async -> Bool {
        guard relayMoves < 4, let target = Relays.byName(relayElsewhereName(reason: reason)) else { return false }
        guard await moveTo(target, publish: publish) else { return false }
        relayMoves += 1
        return true
    }

    private func moveTo(_ target: RelayInfo, publish: Bool = true) async -> Bool {
        guard target.name != Relays.home(prefs).name, Relays.setHome(prefs, target.name) else { return false }
        log("SealerRelay", "relay da conta: \(target.name)")
        // O relay novo ainda nao tem as one-time prekeys desta app: o registo leva um lote.
        if let client = qt { _ = try? await background { try client.relayMoved() } }
        try? qt?.callSetRelay(name: Relays.callName(prefs))
        ui.relayUrl = target.url
        ui.relayKeyHex = target.pin
        pace.reset()   // o que falhou foi o outro
        Task { await startLink(publishBundle: publish) }
        return true
    }

    /// Abre as ligacoes ao relay e comeca a receber. Com `publishBundle`, republica tambem as
    /// chaves publicas (renova os 90 dias no relay); sem ele, so se a conta ainda faltar registar
    /// (`registerLoop`).
    private func startLink(publishBundle: Bool = true) async {
        guard let client = qt else { return }
        closeLinks()
        linksPaused = false
        let l = newLink(client)
        link = l
        // Desde a 0.9.32 tudo vai pela mesma ligacao (o bundle e o token seguem a seguir ao
        // pedido das mensagens, que normalmente sai primeiro).
        status("A ligar ao relay…")
        poller = Task { [weak self] in await self?.receiveLoop(client) }
        startTransfers()
        registerTask = Task { [weak self] in await self?.registerLoop(client, l, publish: publishBundle) }
    }

    /// O que se faz uma vez por ligacao, ja com a conta no relay. `published`: acabou de publicar.
    private func afterRegister(_ client: QtClient, _ l: RelayLink, published: Bool) async {
        await registerPush(client, l)
        if visible { await presenceAnnounce(true) }
        // Copia de recuperacao: so se mudou alguma coisa desde a ultima.
        if published { scheduleBackup() }
        await refreshPremium(client, l)
        await refreshRevokedBadges(client, l)
    }

    // ================================================================ registo da conta (1.3.0)

    /// Como correu uma tentativa de registo.
    private enum Attempt { case done, moved, again, later }

    /// Publica as chaves publicas (`publish`) e, enquanto faltar registar a conta, volta a tentar
    /// sozinha: com esperas cada vez maiores, e ja quando muda a rede ou a app volta ao ecra. O que
    /// falta esta guardado no nucleo, por isso continua ao abrir a app. Uma tentativa de cada vez.
    private func registerLoop(_ client: QtClient, _ l: RelayLink, publish: Bool) async {
        var renew = publish
        var published = publish
        var ready = false
        while !Task.isCancelled {
            let state: RegistrationState
            do {
                state = try await background { try client.registrationState() }
            } catch {
                // Um erro do nucleo (pode fechar a meio) conta como tentativa falhada: o ciclo continua.
                if Task.isCancelled { return }
                log("SealerRelay", "registo da conta: \(safeMessage(error))")
                await waitRound()
                continue
            }
            if Task.isCancelled { return }
            if state != .done { registrationDue() }
            if state == .done && !renew {
                registrationDone()
                if !ready {
                    ready = true
                    await afterRegister(client, l, published: published)
                    if !Task.isCancelled { registerWaits.reset() }
                }
                await registerPause.wait(Self.registerIdleSeconds)
                continue
            }
            // Sem relay: quem descobre que ele voltou e a rececao, para haver uma so tentativa por ciclo.
            if pace.failing() { await registerPause.wait(Self.registerBlindSeconds) }
            if Task.isCancelled { return }
            var attempt: Attempt
            do {
                attempt = try await registerOnce(client, l, state)
            } catch {
                if Task.isCancelled { return }
                log("SealerRelay", "registo da conta: \(safeMessage(error))")
                // Este relay nao respondeu, mas outros disseram que nao tem lugar: segue a ronda.
                attempt = state != .done && !noRoom.isEmpty ? await nextRelay(nil) : .later
            }
            if Task.isCancelled && attempt != .moved { return }
            switch attempt {
            case .done:
                renew = false
                registerWaits.reset()
                if state != .done {
                    published = true
                    ready = false
                    registrationDone()
                    await flushOutbox()   // o que ficou a espera do registo
                    kickTransfers()
                }
            case .moved:
                return   // o startLink do outro relay continua
            case .again:
                break
            case .later:
                await waitRound()
            }
        }
    }

    /// A espera ate a ronda seguinte. So acaba antes do tempo se entretanto `registerWaits` voltar ao
    /// principio (outra rede, a app voltou ao ecra, "Tentar de novo"); os outros avisos nao a encurtam.
    private func waitRound() async {
        let until = monotonicSeconds() + Double(registerWaits.failed()) / 1000
        while registerWaits.failing() && !Task.isCancelled {
            let left = until - monotonicSeconds()
            if left <= 0 { return }
            await registerPause.wait(left)
        }
    }

    /// Uma tentativa. Com `state` .done e so a renovacao de uma conta que ja la esta.
    private func registerOnce(_ client: QtClient, _ l: RelayLink, _ state: RegistrationState) async throws -> Attempt {
        let here = Relays.home(prefs).name
        if let bits = proofBits, state != .done, try await !solveProof(client, bits) { return .later }
        // O relay aceita 10 registos por minuto e por conta.
        if let last = registeredAt[here] {
            let gap = min(max(last + Self.registerGapSeconds - monotonicSeconds(), 0), Self.registerGapSeconds)
            try await Task.sleep(nanoseconds: UInt64(gap * 1_000_000_000))
        }
        registeredAt[here] = monotonicSeconds()
        if state == .missing {
            // O relay disse que nao tinha a conta: pode ja la estar outra vez, ou noutro relay, por ter
            // sido recuperada noutro telemovel. Nesse caso este nao a publica por cima.
            let req = try await background {
                try client.relayRequestFetchBundle(relayId: try relayIdOfPublicId(publicId: try client.exportPublicIdentity().publicId))
            }
            switch try await l.request(req) {
            case .bundle:
                try await background { try client.registrationConfirmed() }
                return .done
            case .error(let reason) where relayElsewhereName(reason: reason) != nil:
                return await elsewhere(client, reason, state)
            case .error(let reason) where reason != relayNotRegisteredReason():
                return .later
            default:
                break
            }
        }
        let r = try await l.request(try await background { try client.relayRequestRegisterBundle(bundleBytes: try client.publishableBundle()) })
        if case .ack = r {
            try await background { try client.registrationConfirmed() }
            return .done
        }
        log("SealerRelay", "relay recusou o bundle: \(r.describe)")
        guard case .error(let reason) = r else { return .later }
        if relayElsewhereName(reason: reason) != nil { return await elsewhere(client, reason, state) }
        let bits = relayBiggerProofBits(reason: reason)
        if bits != nil || reason == relayNoNewAccountsReason() {
            // Numa renovacao, quer dizer que o relay ja nao tem esta conta.
            if state == .done { _ = try await background { try client.registrationMissing() } }
            return await nextRelay(bits)
        }
        return state == .done ? .done : .later
    }

    /// A conta vive noutro relay. So a publica la quem a criou ou recuperou aqui, ou a renovar.
    private func elsewhere(_ client: QtClient, _ reason: String, _ state: RegistrationState) async -> Attempt {
        let publish = state != .missing
        if !publish { _ = try? await background { try client.registrationConfirmed() } }
        if await moveRelay(reason, publish: publish) { return .moved }
        return state == .new ? .later : .done
    }

    /// Este relay nao tem lugar (`bits`: a menos que se faca uma prova maior): o seguinte, ou, depois
    /// de perguntar a todos, o que pedir a prova mais pequena. Sem nenhum, nova ronda mais tarde.
    private func nextRelay(_ bits: UInt32?) async -> Attempt {
        let here = Relays.home(prefs).name
        noRoom.append(RelayWithoutRoom(name: here, bits: bits))
        let order = await newAccountOrder()
        guard let next = relayNextToRegister(order: order, asked: noRoom), next.bits == nil || ui.bigProof != .stopped else {
            newRound()
            return .later
        }
        proofBits = next.bits
        if next.name == here { return .again }
        guard let target = Relays.byName(next.name) else { return .later }
        return await moveTo(target) ? .moved : .later
    }

    private func newRound() {
        noRoom.removeAll()
        proofBits = nil
    }

    /// A prova maior, com o aviso no ecra. `false` se a pessoa a parou.
    private func solveProof(_ client: QtClient, _ bits: UInt32) async throws -> Bool {
        if ui.bigProof == .stopped {
            newRound()
            return false
        }
        let job = ProofJob()
        proofJob = job
        ui.bigProof = .working
        defer {
            // Cancelado: volta a perguntar, mas so com a prova normal.
            if ui.bigProof == .stopped { newRound() }
            if ui.bigProof == .working { ui.bigProof = .idle }
            if proofJob === job { proofJob = nil }
        }
        // Minutos de calculo: numa fila do sistema, para nao ocupar uma das threads do Swift.
        return try await withCheckedThrowingContinuation { k in
            DispatchQueue.global(qos: .userInitiated).async {
                k.resume(with: Result { try client.biggerProof(bits: bits, job: job) })
            }
        }
    }

    /// "Cancelar" no aviso da prova maior: para o calculo; a conta fica e o que ja se fez tambem.
    func cancelProof() {
        ui.bigProof = .stopped
        proofJob?.cancel()
    }

    /// "Tentar de novo" depois de cancelar.
    func retryProof() {
        ui.bigProof = .idle
        kickNow()
    }

    /// O relay respondeu que nao tem esta conta e ela ficou marcada por registar (tambem a quem ja
    /// ficou assim com uma versao antiga).
    private func accountMissing() {
        if !wiping { registerPause.kick() }
    }

    private func registrationDue() {
        guard lateTask == nil else { return }
        lateTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: Self.registerLateSeconds * 1_000_000_000)
            if !Task.isCancelled { self?.ui.registering = true }
        }
    }

    private func registrationDone() {
        lateTask?.cancel()
        lateTask = nil
        newRound()
        if ui.registering { ui.registering = false }
        if ui.bigProof != .idle { ui.bigProof = .idle }
    }

    /// Para as tentativas de registo e o calculo da prova (continua na ligacao seguinte).
    private func stopRegister() {
        registerTask?.cancel()
        registerTask = nil
        proofJob?.cancel()
    }

    /// Uma vez por dia, ao ligar: as medalhas retiradas, para deixarem de aparecer (1.2.0).
    private func refreshRevokedBadges(_ client: QtClient, _ l: RelayLink) async {
        let now = nowMs()
        let last = (prefs.object(forKey: "badges_checked") as? NSNumber)?.int64Value ?? 0
        guard dayPassed(last: last, now: now) else { return }
        do {
            let r = try await l.request(try await background { try client.relayRequestBadgeRevoked() })
            prefs.set(NSNumber(value: now), forKey: "badges_checked")
            // Sem lista, ou um relay que ainda nao a tem: fica tudo como esta.
            guard case .badgeRevokedList(let data) = r else { return }
            if try await background({ try client.badgeRevokedApply(data: data) }) { await refreshBadges(client) }
        } catch {
            log("SealerRelay", "medalhas retiradas: \(safeMessage(error))")
        }
    }

    // ================================================================ notificacoes

    /// Envia ao relay o token da Apple deste iPhone (ou vazio, com o interruptor desligado).
    func registerPush(_ client: QtClient, _ l: RelayLink) async {
        let token: String
        if ui.pushOn {
            guard let t = PushTokens.shared.relayToken() else { return }
            token = t
        } else {
            token = ""
        }
        do {
            let req = try await background { try client.relayRequestPushToken(token: token) }
            let r = try await l.request(req)
            if case .ack = r {} else { log("SealerPush", "relay recusou o token: \(r.describe)") }
        } catch {
            log("SealerPush", "token: \(safeMessage(error))")
        }
    }

    /// O iOS deu um token novo (alertas ou VoIP): manda-o ao relay se estiver ligado.
    func pushTokensChanged() {
        guard let client = qt, let f = link, ui.hasIdentity else { return }
        Task { await registerPush(client, f) }
    }

    /// Interruptor "Notificações". Desligar avisa o relay (token vazio).
    func setPush(_ on: Bool) {
        prefs.set(on, forKey: "push_on")
        ui.pushOn = on
        if on { PushTokens.shared.askPermission() }
        guard let client = qt, let f = link else { return }
        Task { await registerPush(client, f) }
    }

    func markPushAsked() {
        prefs.set(true, forKey: "push_asked")
        ui.pushAsked = true
    }

    /// Com a app fora do ecra mas ainda ligada: o aviso de sempre, sem nome nem texto.
    private func showGenericNotice() {
        guard !visible, ui.pushOn else { return }
        let content = UNMutableNotificationContent()
        content.title = Config.appName
        content.body = s("t_tens_mensagens_novas")
        content.sound = .default
        content.threadIdentifier = "qt"
        let req = UNNotificationRequest(identifier: "qt-mensagens", content: content, trigger: nil)
        UNUserNotificationCenter.current().add(req)
    }

    // ================================================================ presenca

    private func presenceAnnounce(_ onScreen: Bool) async {
        guard let client = qt else { return }
        if let n = try? await background({ try client.presenceAnnounce(visible: onScreen) }), n > 0 { await flushOutbox() }
    }

    /// Diz ao Rust quem sao os contactos (so eles veem o meu estado) e se a presenca esta ligada.
    private func syncPresence(_ client: QtClient) async {
        let on = ui.presenceOn
        let ids = ui.contacts.map(\.contactId)
        if let n = try? await background({ try client.presenceConfigure(share: on, contactIds: ids) }), n > 0 { await flushOutbox() }
        await syncCallContacts(client)
        await syncPhotos(client)
    }

    /// Diz ao Rust quem sao os contactos: com eles (se me tiverem tambem) a chamada liga direto,
    /// sem perguntar nada, e so eles recebem o aviso "tenho video" (uma vez). Igual ao Android.
    private func syncCallContacts(_ client: QtClient) async {
        let ids = ui.contacts.map(\.contactId)
        // Os IDs que a pessoa guardou valem mais do que os que cheguem por um grupo (1.3.0). Com a lista
        // por ler nao se diz nada: ficam os da ultima vez.
        if !contactsBroken {
            let saved = ui.contacts.map(\.publicId)
            do {
                try await background { try client.contactIdsSync(publicIds: saved) }
            } catch {
                log("SealerRelay", "contactos: \(safeMessage(error))")
            }
        }
        if let n = try? await background({ try client.callContactsSync(contactIds: ids) }), n > 0 { await flushOutbox() }
        if let v = try? await background({ try client.callVideoContacts() }) { ui.videoContacts = Set(v) }
    }

    func setPresence(_ on: Bool) {
        prefs.set(on, forKey: "presence")
        ui.presenceOn = on
        if !on { ui.online = [] }
        Task {
            guard let client = qt else { return }
            await syncPresence(client)
            if on && visible { await presenceAnnounce(true) }
        }
    }

    /// Com a app aberta: de minuto a minuto atualiza quem esta online e manda o batimento.
    private func presenceLoop() async {
        var lastBeat = monotonicSeconds()
        while !Task.isCancelled {
            try? await Task.sleep(nanoseconds: Self.presenceTickSeconds * 1_000_000_000)
            guard let client = qt, visible, link != nil, !ui.locked else { continue }
            if monotonicSeconds() - lastBeat >= Double(presenceHeartbeatMs()) / 1000 {
                lastBeat = monotonicSeconds()
                if let n = try? await background({ try client.presenceHeartbeat() }), n > 0 { await flushOutbox() }
            }
            let on = await background { Set(client.presenceOnline()) }
            if on != ui.online { ui.online = on }
        }
    }

    // ================================================================ foto de perfil

    private func syncPhotos(_ client: QtClient) async {
        let ids = ui.contacts.map(\.contactId)
        if let n = try? await background({ try client.profilePhotoSync(contactIds: ids) }), n > 0 { await flushOutbox() }
        if let n = try? await background({ try client.badgeSync(contactIds: ids) }), n > 0 { await flushOutbox() }
        await refreshPhotos(client)
        await refreshBadges(client)
        await submitCommunity(client)
    }

    // ================================================================ comunidade (0.9.52)

    /// Quem tem medalha envia a sua foto para a Comunidade, so quando e preciso (o nucleo decide:
    /// primeira vez, medalha ou foto mudou, ou uma semana sem envio). Sem medalha: nada.
    private func submitCommunity(_ client: QtClient) async {
        guard let l = link,
              let req = try? await background({ try client.communitySubmitRequest() }) else { return }
        do {
            let r = try await l.request(req)
            if case .ack = r { _ = try? await background { try client.communitySubmitSent() } }
            else { log("SealerRelay", "comunidade: \(r.describe)") }
        } catch {
            log("SealerRelay", "comunidade: sem resposta")
        }
    }

    /// Abre o ecra Comunidade: mostra logo a lista guardada e so depois pergunta ao relay. Poupa
    /// trafego: primeiro so o numero da lista; igual ao guardado, nada mais desce. Mudou: o indice
    /// e so as fotos novas. Sem lista no relay (ou sem rede), fica a guardada.
    func openCommunity() {
        ui.showCommunity = true
        ui.communityLoading = true
        guard let client = qt else { ui.communityLoading = false; return }
        Task {
            await showCommunity(client)
            defer { ui.communityLoading = false }
            guard let l = link else { return }
            do {
                let vreq = try await background { try client.relayRequestCommunityVersion() }
                if case .communityVersion(let v) = try await l.request(vreq),
                   v != 0, v != (try? await background({ try client.communityCachedVersion() })) {
                    let ireq = try await background { try client.relayRequestCommunityIndex() }
                    if case .communityIndex(let version, let data) = try await l.request(ireq) {
                        _ = try? await background { try client.communityApplyIndex(version: version, data: data) }
                    }
                    await showCommunity(client)
                }
                // As fotos que faltam (lista nova, ou uma descarga que ficou a meio).
                var want = (try? await background { try client.communityMissingPhotos() }) ?? []
                var rounds = 0
                while !want.isEmpty && rounds < 60 {
                    rounds += 1
                    let batch = Array(want.prefix(20))
                    let preq = try await background { try client.relayRequestCommunityPhotos(hashes: batch) }
                    guard case .communityPhotos(let photos) = try await l.request(preq), !photos.isEmpty else { break }
                    try await background {
                        for p in photos { _ = try client.communityPutPhoto(hash: p.hash, data: p.data) }
                    }
                    want = (try? await background { try client.communityMissingPhotos() }) ?? []
                }
                await showCommunity(client)
            } catch {
                log("SealerRelay", "comunidade: sem resposta")
            }
        }
    }

    func closeCommunity() {
        ui.showCommunity = false
        ui.community = []
    }

    private func showCommunity(_ client: QtClient) async {
        let raw = (try? await background { try client.communityMembers() }) ?? []
        guard ui.showCommunity else { return }
        ui.community = raw.enumerated().map { i, m in
            CommunityMemberUi(id: i, badge: Int(m.badge), photo: m.photo.flatMap { ProfilePhoto.decode($0) })
        }
    }

    /// Badges (o meu e os dos contactos), ja verificados pelo nucleo.
    private func refreshBadges(_ client: QtClient) async {
        let ids = ui.contacts.map(\.contactId)
        struct Raw: Sendable { let theirs: [String: Int]; let mine: Int }
        guard let raw = try? await background({ () -> Raw in
            var m: [String: Int] = [:]
            for id in ids {
                let b = Int(try client.badgeOf(contactId: id))
                if b != Badges.none { m[id] = b }
            }
            return Raw(theirs: m, mine: Int(try client.badgeMine()))
        }) else { return }
        if raw.theirs != ui.badges { ui.badges = raw.theirs }
        if raw.mine != ui.myBadge {
            ui.myBadge = raw.mine
            // O meu badge mudou (ou chegou): a copia de recuperacao passa a leva-lo (0.9.29;
            // antes so se refazia quando mudavam os contactos e o badge podia ficar de fora).
            scheduleBackup()
        }
    }

    private func refreshPhotos(_ client: QtClient) async {
        let ids = ui.contacts.map(\.contactId)
        struct Raw: Sendable { let theirs: [String: Data]; let mine: Data?; let wait: Int64 }
        guard let raw = try? await background({ () -> Raw in
            var m: [String: Data] = [:]
            for id in ids { if let d = try client.profilePhotoOf(contactId: id) { m[id] = d } }
            return Raw(theirs: m, mine: try client.profilePhotoMine(), wait: try client.profilePhotoNextChangeMs())
        }) else { return }
        func show(_ key: String, _ bytes: Data?) -> UIImage? {
            guard let bytes else { return nil }
            let h = bytes.hashValue
            if let c = photoCache[key], c.0 == h { return c.1 }
            guard let img = ProfilePhoto.decode(bytes) else { return nil }
            photoCache[key] = (h, img)
            return img
        }
        var map: [String: UIImage] = [:]
        for (id, d) in raw.theirs { if let i = show(id, d) { map[id] = i } }
        let mine = show(Self.myPhotoKey, raw.mine)
        let keep = Set(map.keys).union(mine != nil ? [Self.myPhotoKey] : [])
        photoCache = photoCache.filter { keep.contains($0.key) }
        ui.photos = map
        ui.myPhoto = mine
        ui.photoNextChangeMs = raw.wait
    }

    /// Foto escolhida (ate 20 MB): reduzida aqui e mostrada para confirmar. So "Aplicar" a envia.
    func previewProfilePhoto(_ data: Data) {
        guard qt != nil else { return }
        Task {
            do {
                let bytes = try await background { try ProfilePhoto.prepare(data) }
                guard let img = ProfilePhoto.decode(bytes) else { throw ImagePrepError.unreadable }
                pendingPhoto = bytes
                ui.photoPreview = img
            } catch ImagePrepError.tooBig {
                showError(s("t_a_foto_tem_mais_de_20"))
            } catch {
                showError(s("t_nao_foi_possivel_ler_essa_imagem"))
            }
        }
    }

    func applyProfilePhoto() {
        guard let client = qt, let bytes = pendingPhoto else { return }
        let ids = ui.contacts.map(\.contactId)
        Task {
            do {
                let n = try await background { try client.profilePhotoSet(photo: bytes, contactIds: ids) }
                pendingPhoto = nil
                ui.photoPreview = nil
                ui.notice = s("photo_updated")
                if n > 0 { await flushOutbox() }
            } catch QtError.InvalidInput(let field) {
                pendingPhoto = nil
                ui.photoPreview = nil
                showError(field == "photo_wait" ? s("photo_wait") : s("photo_invalid"))
            } catch {
                pendingPhoto = nil
                ui.photoPreview = nil
                showError(s("photo_invalid"))
            }
            await refreshPhotos(client)
        }
    }

    func cancelProfilePhoto() {
        pendingPhoto = nil
        if ui.photoPreview != nil { ui.photoPreview = nil }
    }

    func dismissNotice() { ui.notice = nil }

    func removeProfilePhoto() {
        guard let client = qt else { return }
        let ids = ui.contacts.map(\.contactId)
        Task {
            if let n = try? await background({ try client.profilePhotoRemove(contactIds: ids) }), n > 0 { await flushOutbox() }
            await refreshPhotos(client)
        }
    }

    // ================================================================ contactos

    /// Grava a lista de contactos. Com a lista guardada por ler nesta sessao, nao grava (gravar
    /// por cima apagava-a): mostra o aviso e lanca `ContactsUnreadableError`.
    private func saveContacts(_ list: [Contact]) async throws {
        if contactsBroken {
            ui.contactsUnreadable = true
            throw ContactsUnreadableError()
        }
        guard let ck = contactsKey else { throw SecureStoreError(message: "sem a chave dos contactos") }
        try await background { try ContactStore.save(list, key: ck) }
        ui.contacts = list
        scheduleBackup()
    }

    /// "Fechar" no aviso dos contactos: continua sem gravar ate reabrir a app.
    func dismissContactsUnreadable() { ui.contactsUnreadable = false }

    /// "Comecar uma lista nova": o ficheiro que nao abre fica guardado a parte (cifrado).
    func startNewContactList() {
        Task {
            await background { ContactStore.quarantine() }
            contactsBroken = false
            ui.contactsUnreadable = false
            ui.contacts = []
        }
    }

    // ================================================================ premium

    /// Premium agora: o que o relay diz, pelo relogio dele (0.9.23). Antes contava o relogio do
    /// iPhone: mudar a hora mudava o que a app mostrava. So um relay antigo (sem `active`) usa o
    /// relogio do iPhone.
    private func premiumNow(_ until: Int64, active: Bool?) -> Bool {
        active ?? (until > Int64(Date().timeIntervalSince1970 * 1000))
    }

    /// Acao paga sem premium e com o bloqueio ligado: abre o ecra Premium e devolve `true`.
    /// Quem decide e o operador: pergunta-se ao relay antes de cada acao paga;
    /// sem rede, fica o ultimo estado conhecido.
    private func premiumBlocked() async -> Bool {
        if let client = qt, let l = link { await refreshPremium(client, l) }
        guard ui.premiumLock && !ui.premium else { return false }
        ui.showPremium = true
        return true
    }

    func openPremium() {
        ui.showPremium = true
        guard let client = qt, let l = link else { return }
        Task { await refreshPremium(client, l) }
    }

    func closePremium() { ui.showPremium = false }

    /// O relay recusou um anexo ou uma chamada por falta de premium: mostra o ecra Premium.
    private func premiumRefused() {
        openPremium()
    }

    /// Pergunta ao relay ate quando esta conta tem premium e se o operador ligou o bloqueio.
    private func refreshPremium(_ client: QtClient, _ l: RelayLink) async {
        guard let req = try? await background({ try client.relayRequestPremiumStatus() }) else { return }
        // Com um anexo a frente, o tempo da fila nao conta para o relay, mas a pessoa esta a espera.
        let ask = Task { try await l.request(req, timeout: 4) }
        let limit = Task {
            try await Task.sleep(nanoseconds: 8_000_000_000)
            ask.cancel()
        }
        defer { limit.cancel() }
        guard let r = try? await ask.value, case .premium(let until, let enforced, let active) = r else { return }
        let u = Int64(clamping: until)
        prefs.set(u, forKey: "premium_until")
        prefs.set(enforced, forKey: "premium_enforced")
        if let active { prefs.set(active, forKey: "premium_active") } else { prefs.removeObject(forKey: "premium_active") }
        ui.premiumUntil = u
        ui.premium = premiumNow(u, active: active)
        ui.premiumLock = enforced
    }

    // ================================================================ chave de recuperacao

    private var backupTask: Task<Void, Never>?

    private enum RecoveryAction { case show, create }
    private var pendingRecovery: RecoveryAction?

    /// Ver ou gerar as 12 palavras so depois de confirmar que e o dono (0.9.23): com o bloqueio
    /// da app, o codigo dela; sem ele, o Face ID ou o codigo do iPhone. Quem pegasse no iPhone
    /// desbloqueado podia ver as palavras e levar a conta.
    func recoveryCreate() { recoveryAuth(.create) }

    func recoveryShow() { recoveryAuth(.show) }

    private func recoveryAuth(_ action: RecoveryAction) {
        pendingRecovery = action
        if ui.lockEnabled { ui.recoveryAskCode = true; return }
        let reason = s("recovery_auth")
        Task {
            if await background({ BioUnlock.confirmOwner(reason: reason) }) { recoveryAuthorized() } else { pendingRecovery = nil }
        }
    }

    /// O codigo da app escrito na janela da chave de recuperacao.
    func recoveryWithCode(_ code: String) {
        // Guardado ja: fechar a janela tambem chama recoveryCancelAuth.
        let action = pendingRecovery
        ui.recoveryAskCode = false
        let wait = lockWaitMs()
        if wait > 0 { pendingRecovery = nil; showError(waitMessage(wait)); return }
        Task {
            do {
                var key = try await codeAttempt { try await background { try StorageKeyProvider.storageKeyWithCode(code) } }
                key.resetBytes(in: 0..<key.count)
                resetFails()
                pendingRecovery = action
                recoveryAuthorized()
            } catch QtError.Crypto {
                pendingRecovery = nil
                let w = registerFail()
                showError(s("t_codigo_errado") + (w > 0 ? " " + waitMessage(w) : ""))
            } catch {
                pendingRecovery = nil
                showError(s("t_nao_foi_possivel_desbloquear", safeMessage(error)))
            }
        }
    }

    func recoveryCancelAuth() {
        pendingRecovery = nil
        ui.recoveryAskCode = false
    }

    private func recoveryAuthorized() {
        let action = pendingRecovery
        pendingRecovery = nil
        switch action {
        case .show: recoveryShowNow()
        case .create: recoveryCreateNow()
        case nil: break
        }
    }

    /// Gera 12 palavras novas (as antigas deixam de servir) e mostra-as. Argon2: fora da UI.
    private func recoveryCreateNow() {
        guard let client = qt else { return }
        ui.recoveryBusy = true
        Task {
            do {
                let words = try await background { try client.recoveryEnable() }
                ui.recoveryOn = true
                ui.recoveryWords = words
            } catch {
                showError(s("recovery_failed"))
            }
            ui.recoveryBusy = false
        }
    }

    private func recoveryShowNow() {
        guard let client = qt else { return }
        Task { ui.recoveryWords = (try? await background { try client.recoveryWords() }) ?? nil }
    }

    /// As palavras foram escritas e confirmadas: esconde-as e envia a copia ja.
    func recoveryWritten() {
        ui.recoveryWords = nil
        scheduleBackup(force: true, delay: 0)
    }

    func recoveryHide() { ui.recoveryWords = nil }

    /// Desliga: o relay apaga a copia e as palavras deixam de servir.
    func recoveryDisable() {
        guard let client = qt, let l = link else { showError(s("t_sem_ligacao_ao_servidor")); return }
        ui.recoveryBusy = true
        Task {
            do {
                var r = try await l.request(try await background { try client.relayRequestBackupDeleteSigned() })
                // Um relay antigo nao conhece o pedido assinado: o de antes (1.2.0).
                if case .error = r { r = try await l.request(try await background { try client.relayRequestBackupDelete() }) }
                guard case .ack = r else { throw SecureStoreError(message: r.describe) }
                try await background { try client.recoveryDisable() }
                ui.recoveryOn = false
                ui.recoveryWords = nil
            } catch {
                showError(s("t_sem_ligacao_ao_servidor"))
            }
            ui.recoveryBusy = false
        }
    }

    /// Copia de recuperacao: refeita pouco depois de os contactos ou os bloqueados mudarem (e
    /// ao abrir a app). O Rust so devolve pedidos se o conteudo mudou (ou com `force`).
    func scheduleBackup(force: Bool = false, delay: Double = 3) {
        // Lista de contactos por ler: a copia teria uma lista vazia (e apagava a boa no relay).
        guard ui.recoveryOn, !contactsBroken else { return }
        backupTask?.cancel()
        backupTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(delay * 1_000_000_000))
            guard let self, !Task.isCancelled, let client = self.qt, let l = self.link else { return }
            let contacts = self.ui.contacts.map { BackupContact(nickname: $0.nickname, publicId: $0.publicId) }
            do {
                let up = try await background { try client.recoveryBackup(contacts: contacts, force: force) }
                if up.requests.isEmpty { return }
                for req in up.requests {
                    let r = try await l.request(req)
                    guard case .ack = r else { log("SealerRelay", "copia de recuperacao recusada: \(r.describe)"); return }
                }
                let digest = up.digest
                try await background { try client.recoveryBackupSent(digest: digest) }
            } catch {
                log("SealerRelay", "copia de recuperacao: \(safeMessage(error))")
            }
        }
    }

    /// RECUPERAR (iPhone sem conta): confere as palavras, vai buscar a copia ao relay (com uma
    /// chave temporaria), instala a mesma identidade e os contactos e liga-se. As sessoes com
    /// os contactos recomecam sozinhas (`sessionsToRestart`).
    func restoreAccount(_ words: [String]) {
        guard let client = qt else { return }
        ui.recoveryBusy = true
        ui.error = nil
        Task {
            defer { ui.recoveryBusy = false }
            do {
                try await background { try client.recoveryPrepare(words: words) }
            } catch {
                showError(s("recovery_bad_words")); return
            }
            // A copia esta em todos os relays: se o primeiro nao responder, pergunta-se ao seguinte.
            let first = Relays.home(prefs)
            var found: (relay: RelayInfo, parts: [Data])?
            var failure = "t_sem_ligacao_ao_servidor"
            for relay in [first] + Relays.all.filter({ $0.name != first.name }) {
                let l = RelayLink(qt: client, url: relay.url, pinnedRelayKeyHex: relay.pin.isEmpty ? nil : relay.pin)
                var parts: [Data] = []
                var total: UInt32 = 1
                do {
                    fetch: while UInt32(parts.count) < total {
                        let n = UInt32(parts.count)
                        let bytes = try await background { try client.relayRequestBackupGet(part: n) }
                        // Um relay em baixo nao pode prender a recuperacao.
                        let limit = Task {
                            try await Task.sleep(nanoseconds: Self.recoveryTryNanos)
                            await l.shutdown()
                        }
                        defer { limit.cancel() }
                        switch try await l.request(bytes) {
                        case .backupPart(_, let all, let data):
                            total = all
                            parts.append(data)
                        case .backupNotFound:
                            await l.shutdown(); showError(s("recovery_not_found")); return
                        default:
                            failure = "t_resposta_inesperada_do_servidor"
                            break fetch
                        }
                    }
                } catch {
                    log("SealerRelay", "recuperacao: \(relay.name) sem resposta")
                }
                await l.shutdown()
                if UInt32(parts.count) >= total {
                    found = (relay, parts)
                    break
                }
            }
            guard let found else { showError(s(failure)); return }
            let (relay, all) = (found.relay, found.parts)
            guard let acc = try? await background({ try client.recoveryRestore(parts: all) }) else {
                showError(s("recovery_bad_backup")); return
            }
            // A conta fica no relay que respondeu; se viver noutro que esteja de pe, o registo diz
            // qual e a app muda (`moveRelay`).
            Relays.setHome(prefs, relay.name)
            try? client.callSetRelay(name: Relays.callName(prefs))
            ui.relayUrl = relay.url
            ui.relayKeyHex = relay.pin
            let list = acc.contacts.compactMap { c -> Contact? in
                guard let r = try? relayIdOfPublicId(publicId: c.publicId) else { return nil }
                return Contact(nickname: c.nickname.isEmpty ? s("t_contacto") : c.nickname, publicId: c.publicId, relayId: r)
            }
            ui.hasIdentity = true
            ui.publicId = acc.publicId
            ui.recoveryOn = true
            newAccountPresenceOff()   // como numa conta nova, neste iPhone
            // A copia substitui a lista; se a lista guardada nao abria, fica guardada a parte.
            if contactsBroken {
                await background { ContactStore.quarantine() }
                contactsBroken = false
                ui.contactsUnreadable = false
            }
            try? await saveContacts(list)
            ui.blocked = Set((try? await background { try client.blockedContacts() }) ?? [])
            ui.notice = s("recovery_restored")
            await refreshViews(client)
            await startLink()
            // Presenca, fotos e o meu badge (vem na copia): sem isto o badge so aparecia depois
            // de reiniciar a app (0.9.22).
            await syncPresence(client)
        }
    }

    /// Guarda o contacto. NAO inicia sessao (evita sessoes cruzadas): so ao enviar a 1.a mensagem.
    func addContact(nickname: String, publicId: String) {
        Task {
            // Em minusculas: "QT1:ABC..." e o mesmo ID, e o contactId tem de ser igual ao do nucleo.
            let id = publicId.trimmingCharacters(in: .whitespacesAndNewlines).lowercased()
            guard let relayId = try? relayIdOfPublicId(publicId: id) else { showError(s("t_public_id_invalido")); return }
            let typed = nickname.trimmingCharacters(in: .whitespaces)
            let prev = ui.contacts.first { $0.publicId == id }
            let name = typed.isEmpty ? (prev?.nickname ?? s("t_contacto")) : typed
            // Ja e meu contacto: guardar outra vez com outro nome e mudar o nome (0.9.72), com o mesmo
            // intervalo entre mudancas.
            if let prev, prev.nickname != name, prev.renameWaitMs() > 0 {
                showError(s("contact_rename_wait", renameWaitMinutes(prev.renameWaitMs())))
                return
            }
            let renamedAt: Int64 = (prev != nil && prev?.nickname != name) ? nowMs() : (prev?.renamedAt ?? 0)
            let c = Contact(nickname: name, publicId: id, relayId: relayId, renamedAt: renamedAt)
            if c.publicId == ui.publicId { showError(s("t_esse_e_o_teu_proprio_id")); return }
            do {
                try await saveContacts(ui.contacts.filter { $0.contactId != c.contactId } + [c])
            } catch is ContactsUnreadableError {
                return   // o aviso dos contactos ja esta no ecra
            } catch {
                showError(s("t_erro", safeMessage(error))); return
            }
            ui.error = nil
            if let q = qt {
                // Escreveu-me antes (convite) e eu adicionei-o a mao: o convite fica resolvido.
                let cid = c.contactId
                _ = try? await background { try q.dismissIntro(contactId: cid) }
                await syncPresence(q)
                await refreshViews(q)
                kickTransfers()   // as imagens que ja tinha mandado descarregam agora
            }
            await flushOutbox()   // recibos que estavam a espera de saber o endereco deste contacto
        }
    }

    /// MUDAR O NOME de um contacto (0.9.72): so neste iPhone (o nome nunca sai dele, a nao ser
    /// cifrado na copia da chave de recuperacao). A primeira mudanca e logo; depois, de 10 em 10
    /// minutos (`contactRenameCooldownMs`). Igual ao Android.
    func renameContact(_ contactId: String, nickname: String) {
        let name = nickname.trimmingCharacters(in: .whitespaces)
        guard let old = ui.contacts.first(where: { $0.contactId == contactId }), !name.isEmpty, name != old.nickname else { return }
        let wait = old.renameWaitMs()
        if wait > 0 { showError(s("contact_rename_wait", renameWaitMinutes(wait))); return }
        let c = Contact(nickname: name, publicId: old.publicId, relayId: old.relayId, renamedAt: nowMs())
        Task {
            do {
                try await saveContacts(ui.contacts.map { $0.contactId == contactId ? c : $0 })
            } catch is ContactsUnreadableError {
                return
            } catch {
                showError(s("t_erro", safeMessage(error))); return
            }
            ui.error = nil
            if let q = qt { await refreshViews(q) }
        }
    }

    func showSafetyNumber(_ contact: Contact) {
        guard let client = qt else { return }
        Task {
            do {
                let n = try await background { try client.safetyNumber(peerPublicId: contact.publicId) }
                ui.safetyNumber = "\(contact.nickname)\n\n\u{200E}\(n)"  // LRM: em arabe os grupos nao trocam de ordem
            } catch {
                showError(s("t_nao_foi_possivel_calcular_o_safety", safeMessage(error)))
            }
        }
    }

    func dismissSafetyNumber() { ui.safetyNumber = nil }

    // ================================================================ conversas

    func openChat(_ id: String) {
        guard let client = qt else { return }
        let limit = UInt32(Self.page)
        Task {
            guard let page = try? await background({ try client.messagesPage(contactId: id, beforeSeq: nil, limit: limit) }) else { return }
            ui.openChatId = id
            ui.chatMessages = page
            ui.chatHasMore = page.count == Self.page
            await markRead(client, id)
        }
    }

    func closeChat() {
        ui.openChatId = nil
        ui.chatMessages = []
        ui.chatHasMore = false
    }

    private var loadingOlder = false

    func loadOlder() {
        guard !loadingOlder, let client = qt, let cid = ui.openChatId, ui.chatHasMore,
              let oldest = ui.chatMessages.last?.seq else { return }
        loadingOlder = true
        let limit = UInt32(Self.page)
        Task {
            defer { loadingOlder = false }
            guard let older = try? await background({ try client.messagesPage(contactId: cid, beforeSeq: oldest, limit: limit) }) else { return }
            guard ui.openChatId == cid else { return }
            ui.chatMessages += older
            ui.chatHasMore = older.count == Self.page
        }
    }

    /// ELIMINAR CONVERSA: apaga para sempre as mensagens desta conversa neste iPhone.
    func deleteConversation(_ id: String) {
        guard let client = qt else { return }
        attachmentCache.clear()
        Task {
            do {
                try await background { try client.deleteConversation(contactId: id) }
                if ui.openChatId == id { ui.chatMessages = []; ui.chatHasMore = false }
                await refreshViews(client)
            } catch {
                showError(s("t_nao_foi_possivel_eliminar_a_conversa", safeMessage(error)))
            }
        }
    }

    /// BLOQUEAR: as mensagens deste contacto passam a ser descartadas ao chegar (no Rust).
    func blockContact(_ id: String) {
        guard let client = qt else { return }
        Task {
            do {
                try await background { try client.blockContact(contactId: id) }
                ui.blocked.insert(id)
                await refreshViews(client)
                scheduleBackup()
            } catch {
                showError(s("t_nao_foi_possivel_bloquear", safeMessage(error)))
            }
        }
    }

    /// DENUNCIAR (0.9.18): as mensagens escolhidas seguem cifradas para o operador (o Rust
    /// cifra; o relay nao as le e nao guarda quem denunciou). Se o relay aceitar, bloqueia o
    /// contacto. `reason`: "spam", "assedio", "ilegal" ou "outro".
    func reportContact(_ id: String, messageIds: [String], reason: String) {
        guard let client = qt else { return }
        Task {
            var found = ui.contacts.first(where: { $0.contactId == id })?.publicId
            if found == nil {
                found = try? await background { try client.pendingIntro(contactId: id) }
            }
            guard let publicId = found else { showError(s("report_failed")); return }
            guard let l = link else { showError(s("t_sem_ligacao_ao_servidor")); return }
            // O ID ainda nao foi confirmado com as chaves do relay: confirma-se primeiro (1.2.0).
            do {
                var known = try await background { try client.publicIdConfirmed(publicId: publicId) }
                if !known { known = try await publicIds.confirm(client, l, publicId) == .ok }
                if !known { showError(s("report_failed")); return }
            } catch is QtError {
                showError(s("report_failed")); return
            } catch {
                showError(s("t_sem_ligacao_ao_servidor")); return
            }
            let request: Data
            do {
                request = try await background {
                    try client.relayRequestReport(publicId: publicId, messageIds: messageIds, reason: reason)
                }
            } catch {
                showError(s("report_failed")); return
            }
            do {
                switch try await l.request(request) {
                case .ack: break
                case .error(let r):
                    showError(r == Self.relayUnknownRequest ? s("t_o_servidor_ainda_nao_tem_esta") : s("t_o_servidor_respondeu", r))
                    return
                default:
                    showError(s("t_resposta_inesperada_do_servidor")); return
                }
            } catch {
                showError(s("t_sem_ligacao_ao_servidor")); return
            }
            _ = try? await background { try client.blockContact(contactId: id) }
            ui.blocked.insert(id)
            ui.notice = s("report_sent")
            await refreshViews(client)
        }
    }

    func unblockContact(_ id: String) {
        guard let client = qt else { return }
        Task {
            do {
                try await background { try client.unblockContact(contactId: id) }
                ui.blocked.remove(id)
                await refreshViews(client)
                kickTransfers()
                scheduleBackup()
            } catch {
                showError(s("t_nao_foi_possivel_desbloquear_2", safeMessage(error)))
            }
        }
    }

    /// ACEITAR CONVITE: o Public ID veio cifrado e verificado no Rust; fica nos contactos.
    func acceptInvite(_ id: String, nickname: String) {
        guard let client = qt else { return }
        Task {
            do {
                guard let pid = try await background({ try client.pendingIntro(contactId: id) }) else {
                    showError(s("t_este_convite_ja_nao_esta_disponivel")); return
                }
                let n = nickname.trimmingCharacters(in: .whitespaces)
                let c = Contact(nickname: n.isEmpty ? s("t_contacto_2", String(id.prefix(4))) : n,
                                publicId: pid, relayId: try relayIdOfPublicId(publicId: pid))
                try await saveContacts(ui.contacts.filter { $0.contactId != c.contactId } + [c])
                try await background { try client.dismissIntro(contactId: id) }
                ui.invites.remove(id)
                await syncPresence(client)
                await refreshViews(client)
                kickTransfers()   // as imagens que vinham no convite descarregam agora
                await flushOutbox()
            } catch is ContactsUnreadableError {
                // o aviso dos contactos ja esta no ecra
            } catch {
                showError(s("t_nao_foi_possivel_aceitar_o_convite", safeMessage(error)))
            }
        }
    }

    func declineInvite(_ id: String) { deleteContact(id) }

    func acceptTerms() {
        prefs.set(termsVersion, forKey: "terms_version")
        ui.termsAccepted = true
    }

    /// APAGAR CONTACTO: mensagens, envios pendentes, chaves da sessao e o contacto. Avisa o
    /// outro lado ("sessao terminada"), para a proxima mensagem dele abrir uma sessao nova.
    func deleteContact(_ id: String) {
        guard let client = qt else { return }
        attachmentCache.clear()
        let known = ui.contacts.first { $0.contactId == id }?.relayId
        Task {
            do {
                var relayId = known
                if relayId == nil, let pid = try? await background({ try client.pendingIntro(contactId: id) }) {
                    relayId = try? relayIdOfPublicId(publicId: pid)
                }
                let r = relayId
                try await background {
                    if let r { try client.deleteContactNotify(contactId: id, relayId: r) } else { try client.deleteContact(contactId: id) }
                }
                // Com a lista guardada por ler, nao grava (o aviso aparece) e segue.
                try? await saveContacts(ui.contacts.filter { $0.contactId != id })
                if ui.openChatId == id { closeChat() }
                await syncPresence(client)
                await refreshViews(client)
                await flushOutbox()
            } catch {
                showError(s("t_nao_foi_possivel_apagar_o_contacto", safeMessage(error)))
            }
        }
    }

    /// Apaga a conta: primeiro no relay (bundle e mensagens em espera), depois tudo deste iPhone.
    func wipeAllData(localOnly: Bool = false) {
        guard let client = qt else { return }
        ui.wipeServerFailed = nil
        // A partir daqui a conta ja nao se volta a registar, a nao ser que nao se apague.
        wiping = true
        stopRegister()
        Task {
            defer { wiping = false }
            if !localOnly, let problem = await deleteOnRelay(client) {
                ui.wipeServerFailed = problem
                if let l = link { registerTask = Task { [weak self] in await self?.registerLoop(client, l, publish: false) } }
                return
            }
            do {
                closeLinks()
                try await background { try client.deleteIdentity() }
                await resetStorage()
            } catch {
                showError(s("t_nao_foi_possivel_apagar_os_dados", safeMessage(error)))
            }
        }
    }

    func dismissWipeServerFailed() { ui.wipeServerFailed = nil }

    private func deleteOnRelay(_ client: QtClient) async -> String? {
        guard let l = link else { return s("t_sem_ligacao_ao_servidor") }
        do {
            switch try await l.request(try await background { try client.relayRequestDeleteAccount() }) {
            case .ack: return nil
            case .error(let reason):
                return reason == Self.relayUnknownRequest ? s("t_o_servidor_ainda_nao_tem_esta") : s("t_o_servidor_respondeu", reason)
            default: return s("t_resposta_inesperada_do_servidor")
            }
        } catch {
            return s("t_sem_ligacao_ao_servidor")
        }
    }

    func setReadReceipts(_ on: Bool) {
        prefs.set(on, forKey: "read_receipts")
        ui.readReceipts = on
    }

    private func markRead(_ client: QtClient, _ id: String) async {
        // "Visto" so para contactos: a quem ainda nao aceitei (convite) nao se diz que li.
        let send = ui.readReceipts && (ui.contacts.contains { $0.contactId == id } || id.hasPrefix("g:"))
        if let n = try? await background({ try client.markConversationRead(contactId: id, sendReadReceipt: send) }), n > 0 {
            await flushOutbox()
        }
        await refreshViews(client)
    }

    /// Recarrega a lista de conversas e as mensagens mais recentes da conversa aberta.
    private func refreshViews(_ client: QtClient) async {
        let cid = ui.openChatId
        let n = min(max(ui.chatMessages.count, Self.page), Self.refreshMax)
        struct R: Sendable {
            let window: [ChatMessage]?; let invites: [String]; let groups: [GroupInfo]; let online: [String]; let convs: [ConversationSummary]
            let video: [String]; let groupInvites: [GroupInvite]
        }
        guard let r = try? await background({ () -> R in
            R(window: try cid.map { try client.messagesPage(contactId: $0, beforeSeq: nil, limit: UInt32(n)) },
              invites: try client.pendingIntros(), groups: try client.groups(), online: client.presenceOnline(),
              convs: try client.conversations(),
              // Quem anunciou que tem video chega como mensagem: o botao da videochamada aparece.
              video: (try? client.callVideoContacts()) ?? [],
              groupInvites: (try? client.groupInvites()) ?? [])
        }) else { return }
        let video = Set(r.video)
        if video != ui.videoContacts { ui.videoContacts = video }
        ui.invites = Set(r.invites)
        ui.groups = r.groups
        if r.groupInvites != ui.groupInvites { ui.groupInvites = r.groupInvites }
        let on = Set(r.online)
        if on != ui.online { ui.online = on }
        ui.conversations = r.convs
        if let w = r.window, ui.openChatId == cid { ui.chatMessages = mergeWindow(w, ui.chatMessages, n) }
    }

    private func mergeWindow(_ fresh: [ChatMessage], _ current: [ChatMessage], _ n: Int) -> [ChatMessage] {
        guard fresh.count >= n, let oldest = fresh.last?.seq else { return fresh }
        return fresh + current.filter { $0.seq < oldest }
    }

    /// Rele mensagens concretas da conversa aberta (ex.: reacao ou recibo numa mensagem antiga).
    private func refreshMessages(_ client: QtClient, _ conv: String, _ ids: [String]) async {
        guard !ids.isEmpty, ui.openChatId == conv else { return }
        let loaded = Set(ui.chatMessages.map(\.messageId))
        let want = ids.filter { loaded.contains($0) }
        guard !want.isEmpty else { return }
        let updated = await background { () -> [String: ChatMessage] in
            var m: [String: ChatMessage] = [:]
            for id in want { if let x = try? client.message(contactId: conv, messageId: id) { m[id] = x } }
            return m
        }
        guard !updated.isEmpty, ui.openChatId == conv else { return }
        ui.chatMessages = ui.chatMessages.map { updated[$0.messageId] ?? $0 }
    }

    // ================================================================ enviar

    func send(_ contact: Contact, _ text: String) {
        tryNow()
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty, trimmed.utf8.count <= Self.maxTextBytes else {
            ui.unsentText = (contact.contactId, text)
            showError(s("t_mensagem_vazia_ou_maior_que_bytes", Self.maxTextBytes)); return
        }
        guard let client = qt else { return }
        Task {
            do {
                try await ensureSession(client, contact)
                _ = try await background { try client.sendText(contactId: contact.contactId, text: trimmed) }
            } catch {
                ui.unsentText = (contact.contactId, text)
                showError(s("t_nao_foi_possivel_enviar_2", safeMessage(error)))
                return
            }
            await refreshViews(client)
            await flushOutbox()
        }
    }

    func draftRestored() { if ui.unsentText != nil { ui.unsentText = nil } }

    /// Mensagem de voz (o ficheiro e apagado no fim, cifrado ou nao).
    func sendVoice(to conv: String, file: URL, durationMs: Int64) {
        tryNow()
        guard let client = qt else { try? FileManager.default.removeItem(at: file); return }
        // Gratis desde a 0.9.73 (decisao do Nuno): as contas sem premium enviam texto e mensagens de
        // voz ate 10 s; fotos, GIFs e ficheiros sao pagos.
        Task {
            defer { try? FileManager.default.removeItem(at: file) }
            do {
                try await prepareTarget(client, conv)
                let ms = UInt32(min(max(durationMs, 1), Voice.maxMs))
                _ = try await background {
                    try client.attachmentCreate(contactId: conv, sourcePath: file.path, mime: Voice.mime, width: ms, height: 0)
                }
                await refreshViews(client)
                kickTransfers()
            } catch {
                showError(s("t_nao_foi_possivel_enviar_a_mensagem", safeMessage(error)))
            }
        }
    }

    /// Reagir com um emoji (vazio = retirar a minha reacao). A dois ou num grupo.
    func react(_ conv: String, _ messageId: String, _ emoji: String) {
        tryNow()
        guard let client = qt else { return }
        Task {
            do {
                if let gid = groupIdOfConversation(conversationId: conv) {
                    try await ensureSessions(client, try await background { try client.groupMembersNeedingSession(groupId: gid) })
                    try await background { try client.groupReact(groupId: gid, messageId: messageId, emoji: emoji) }
                } else {
                    try await background { try client.react(contactId: conv, messageId: messageId, emoji: emoji) }
                }
                await refreshViews(client)
                await refreshMessages(client, conv, [messageId])
                await flushOutbox()
            } catch {
                showError(s("t_nao_foi_possivel_reagir", safeMessage(error)))
            }
        }
    }

    // ================================================================ grupos

    /// Abre sessao com quem ainda nao a tem. Quem falhar fica para depois.
    private func ensureSessions(_ client: QtClient, _ publicIds: [String]) async {
        guard let l = link else { return }
        for pid in publicIds {
            let cid = contactIdOf(pid)
            if ui.blocked.contains(cid) { continue }
            if (try? await background({ try client.hasSession(contactId: cid) })) == true { continue }
            do {
                let req = try await background { try client.relayRequestFetchBundle(relayId: try relayIdOfPublicId(publicId: pid)) }
                if case .bundle(let bytes) = try await l.request(req) {
                    _ = try await background { try client.startSession(publicId: pid, bundle: try peerBundleFromRelayBytes(bytes: bytes)) }
                }
            } catch {
                log("SealerRelay", "sessao com membro do grupo: \(safeMessage(error))")
            }
        }
    }

    func createGroup(name: String, members: [Contact]) {
        tryNow()
        guard let client = qt else { return }
        Task {
            if await premiumBlocked() { return }
            do {
                await ensureSessions(client, members.map(\.publicId))
                let n = name.trimmingCharacters(in: .whitespaces)
                let g = try await background { try client.groupCreate(name: n, memberPublicIds: members.map(\.publicId)) }
                await refreshViews(client)
                await flushOutbox()
                openChat(g.conversationId)
            } catch {
                showError(s("t_nao_foi_possivel_criar_o_grupo", safeMessage(error)))
            }
        }
    }

    func sendGroup(_ groupId: String, _ text: String) {
        tryNow()
        let trimmed = text.trimmingCharacters(in: .whitespacesAndNewlines)
        let conv = ui.groups.first { $0.groupId == groupId }?.conversationId
        guard !trimmed.isEmpty, trimmed.utf8.count <= Self.maxTextBytes else {
            if let conv { ui.unsentText = (conv, text) }
            showError(s("t_mensagem_vazia_ou_maior_que_bytes", Self.maxTextBytes)); return
        }
        guard let client = qt else { return }
        Task {
            do {
                await ensureSessions(client, try await background { try client.groupMembersNeedingSession(groupId: groupId) })
                _ = try await background { try client.groupSendText(groupId: groupId, text: trimmed) }
            } catch {
                if let conv { ui.unsentText = (conv, text) }
                showError(s("t_nao_foi_possivel_enviar_2", safeMessage(error)))
                return
            }
            await refreshViews(client)
            await flushOutbox()
        }
    }

    /// MUDAR O GRUPO (so administradores): nome, membros e administradores (ate 3).
    func updateGroup(_ groupId: String, name: String, members: [GroupMemberInput]) {
        guard let client = qt else { return }
        Task {
            do {
                await ensureSessions(client, members.map(\.publicId))
                let n = name.trimmingCharacters(in: .whitespaces)
                _ = try await background { try client.groupUpdate(groupId: groupId, name: n, members: members) }
                await refreshViews(client)
                await flushOutbox()
            } catch {
                showError(s("t_nao_foi_possivel_mudar_o_grupo", safeMessage(error)))
            }
        }
    }

    /// ACEITAR um convite de grupo (1.2.0): quem saiu volta, com a lista de membros do convite. Se ja
    /// la estou, a lista troca pela do convite.
    func acceptGroupInvite(_ inv: GroupInvite) {
        guard let client = qt else { return }
        Task {
            do {
                let g = try await background { try client.groupAccept(groupId: inv.groupId, fromContact: inv.fromContact) }
                await ensureSessions(client, try await background { try client.groupMembersNeedingSession(groupId: g.groupId) })
                await refreshViews(client)
                kickTransfers()   // anexos do grupo que esperavam por isto
                await flushOutbox()
            } catch {
                await refreshViews(client)
                showError(s("t_este_convite_ja_nao_esta_disponivel"))
            }
        }
    }

    /// RECUSAR um convite de grupo. Quem convidou nao e avisado.
    func declineGroupInvite(_ inv: GroupInvite) {
        guard let client = qt else { return }
        Task {
            _ = try? await background { () -> Void in try client.groupDecline(groupId: inv.groupId, fromContact: inv.fromContact) }
            await refreshViews(client)
        }
    }

    func leaveGroup(_ groupId: String) {
        guard let client = qt else { return }
        Task {
            do {
                try await background { try client.groupLeave(groupId: groupId) }
                await refreshViews(client)
                await flushOutbox()
            } catch {
                showError(s("t_nao_foi_possivel_sair_do_grupo", safeMessage(error)))
            }
        }
    }

    func deleteGroup(_ groupId: String) {
        guard let client = qt else { return }
        attachmentCache.clear()
        Task {
            do {
                let conv = try await background { try client.group(groupId: groupId)?.conversationId }
                try await background { try client.groupDelete(groupId: groupId) }
                if let conv, ui.openChatId == conv { closeChat() }
                await refreshViews(client)
                await flushOutbox()
            } catch {
                showError(s("t_nao_foi_possivel_apagar_o_grupo", safeMessage(error)))
            }
        }
    }

    // ================================================================ anexos

    /// Imagem/GIF (galeria ou colada) para uma conversa a dois ou de grupo.
    func sendImage(to conv: String, data: Data, original: Bool, pasted: Bool) {
        tryNow()
        guard let client = qt else { return }
        Task {
            if await premiumBlocked() { return }
            let prepared: PreparedImage
            do {
                prepared = try await background { try ImagePrep.prepare(data, original: original, keepAsIs: pasted) }
            } catch ImagePrepError.tooBig {
                showError(s("t_a_imagem_tem_mais_de_25")); return
            } catch {
                showError(s("t_nao_foi_possivel_ler_esta_imagem")); return
            }
            defer { try? FileManager.default.removeItem(at: prepared.url) }
            do {
                try await prepareTarget(client, conv)
                _ = try await background {
                    try client.attachmentCreate(contactId: conv, sourcePath: prepared.url.path,
                                                mime: prepared.mime, width: prepared.width, height: prepared.height)
                }
                await refreshViews(client)
                kickTransfers()
            } catch {
                showError(s("t_nao_foi_possivel_enviar_a_imagem", safeMessage(error)))
            }
        }
    }

    /// Ficheiro (PDF, documento...) ate 25 MB, tal como esta.
    func sendFile(to conv: String, url: URL) {
        tryNow()
        guard let client = qt else { return }
        Task {
            if await premiumBlocked() { return }
            let prepared: PreparedFile
            // A copia que o seletor de ficheiros pos na pasta temporaria da app ja nao faz falta.
            defer {
                if url.resolvingSymlinksInPath().path.hasPrefix(FileManager.default.temporaryDirectory.resolvingSymlinksInPath().path) {
                    try? FileManager.default.removeItem(at: url)
                }
            }
            do {
                prepared = try await background { try FilePrep.prepare(url) }
            } catch FilePrepError.tooBig {
                showError(s("t_o_ficheiro_tem_mais_de_25_2")); return
            } catch {
                showError(s("t_nao_foi_possivel_ler_este_ficheiro")); return
            }
            defer { try? FileManager.default.removeItem(at: prepared.url) }
            do {
                try await prepareTarget(client, conv)
                _ = try await background {
                    try client.attachmentCreateFile(contactId: conv, sourcePath: prepared.url.path, mime: prepared.mime, fileName: prepared.name)
                }
                await refreshViews(client)
                kickTransfers()
            } catch {
                showError(s("t_nao_foi_possivel_enviar_o_ficheiro", safeMessage(error)))
            }
        }
    }

    /// O relay respondeu, mas recusou (ou respondeu outra coisa): nao e falta de rede.
    private struct RelayRefused: LocalizedError {
        let message: String
        var errorDescription: String? { message }
    }

    private struct PlainError: LocalizedError {
        let errorDescription: String?
        init(_ m: String) { errorDescription = m }
    }

    /// A dois: abre a sessao com o contacto; num grupo: as sessoes que faltam com os membros.
    private func prepareTarget(_ client: QtClient, _ conv: String) async throws {
        if let gid = groupIdOfConversation(conversationId: conv) {
            await ensureSessions(client, try await background { try client.groupMembersNeedingSession(groupId: gid) })
        } else {
            guard let c = ui.contact(conv) else { throw PlainError(s("err_unknown_contact")) }
            try await ensureSession(client, c)
        }
    }

    /// O anexo decifrado, so em memoria (imagem, voz, ou ficheiro para ver/guardar).
    func attachmentBytes(_ m: ChatMessage) async -> Data? {
        if let d = attachmentCache.get(m.contactId, m.messageId) { return d }
        guard let client = qt else { return nil }
        let cid = m.contactId, mid = m.messageId
        guard let d = try? await background({ try client.attachmentRead(contactId: cid, messageId: mid) }) else { return nil }
        // Ficheiros nao ficam em cache: sao vistos ou guardados e depois apagados da memoria.
        if m.attachment?.fileName == nil { attachmentCache.put(cid, mid, d) }
        return d
    }

    private func kickTransfers() { transferKick?.yield() }

    private func setProgress(_ id: String, _ p: Double?) { ui.transfers[id] = p }

    /// Falhas seguidas das transferencias (para esperar mais entre tentativas).
    private var transferRounds = 0
    /// Recusas do relay (ou erros do nucleo) seguidas, por anexo. So em memoria.
    private var transferFails: [String: Int] = [:]
    private static let transferMaxTries = 5

    private func startTransfers() {
        transferTask?.cancel()
        let (stream, cont) = AsyncStream<Void>.makeStream(bufferingPolicy: .bufferingNewest(1))
        transferKick = cont
        transferTask = Task { [weak self] in
            for await _ in stream {
                guard let self, !Task.isCancelled else { return }
                if await self.runTransfers() {
                    // Falhou: tenta de novo daqui a 15 s, 30 s, 1 min... ate 5 min (ou antes, se
                    // houver novidades). Antes era sempre de 15 em 15 s.
                    let wait = min(15 << min(self.transferRounds, 4), 300)
                    self.transferRounds += 1
                    Task { [weak self] in
                        try? await Task.sleep(nanoseconds: UInt64(wait) * 1_000_000_000)
                        self?.kickTransfers()
                    }
                } else {
                    self.transferRounds = 0
                }
            }
        }
        cont.yield()
    }

    /// Um anexo que o relay recusa (ou que o nucleo nao consegue tratar) salta-se e os outros
    /// seguem (0.9.23: antes o primeiro que falhava parava a fila toda). Ao fim de
    /// `transferMaxTries` fica como falhado.
    private func transferRefused(_ client: QtClient, _ r: AttachmentRef, _ error: Error) async {
        setProgress(r.messageId, nil)
        let n = (transferFails[r.messageId] ?? 0) + 1
        log("SealerRelay", "anexo recusado (\(n)/\(Self.transferMaxTries)): \(safeMessage(error))")
        if n < Self.transferMaxTries { transferFails[r.messageId] = n; return }
        transferFails[r.messageId] = nil
        let cid = r.contactId, mid = r.messageId
        _ = try? await background { try client.attachmentFailed(contactId: cid, messageId: mid, expired: false) }
        await refreshViews(client)
    }

    /// Envia e descarrega os anexos pendentes. Devolve true se algo falhou e deve ser tentado.
    /// Sem rede, para logo (os outros tambem falhariam); uma recusa so salta esse anexo.
    private func runTransfers() async -> Bool {
        guard let client = qt, let l = link else { return false }
        var retry = false
        let ups = (try? await background { try client.attachmentsPendingUpload() }) ?? []
        for r in ups {
            let gid = groupIdOfConversation(conversationId: r.contactId)
            if let gid {
                // Grupo de que ja sai (ou apagado): o anexo nao chega a sair.
                if (try? await background({ try client.group(groupId: gid)?.active })) != true {
                    _ = try? await background { try client.attachmentFailed(contactId: r.contactId, messageId: r.messageId, expired: false) }
                    await refreshViews(client)
                    continue
                }
            } else {
                if ui.blocked.contains(r.contactId) { continue }
                if ui.contact(r.contactId) == nil { continue }
            }
            do {
                try await upload(client, l, r, gid)
                transferFails[r.messageId] = nil
            } catch let e as RelayRefused {
                await transferRefused(client, r, e); retry = true
            } catch let e as QtError {
                await transferRefused(client, r, e); retry = true
            } catch {
                setProgress(r.messageId, nil); return true
            }
        }
        let downs = (try? await background { try client.attachmentsPendingDownload() }) ?? []
        for r in downs {
            do {
                try await download(client, l, r)
                transferFails[r.messageId] = nil
            } catch let e as RelayRefused {
                await transferRefused(client, r, e); retry = true
            } catch let e as QtError {
                await transferRefused(client, r, e); retry = true
            } catch {
                setProgress(r.messageId, nil); return true
            }
        }
        return retry
    }

    private func upload(_ client: QtClient, _ l: RelayLink, _ r: AttachmentRef, _ gid: String?) async throws {
        let cid = r.contactId, mid = r.messageId
        guard let total = try await background({ try client.message(contactId: cid, messageId: mid)?.attachment?.transferSize }) else { return }
        var start: UInt64 = 0
        if try await background({ try client.attachmentBlobId(contactId: cid, messageId: mid) }) == nil {
            switch try await l.request(try await background { try client.blobCreateRequest(contactId: cid, messageId: mid) }) {
            case .blobCreated(let blobId, let token):
                try await background { try client.attachmentSetBlob(contactId: cid, messageId: mid, blobId: blobId, token: token) }
            case .error(let reason):
                _ = try? await background { try client.attachmentFailed(contactId: cid, messageId: mid, expired: false) }
                await refreshViews(client)
                if reason == relayPremiumRequiredReason() { premiumRefused() } else { showError(relayRefusal(reason)) }
                return
            default:
                throw RelayRefused(message: "resposta inesperada do relay")
            }
        } else {
            switch try await l.request(try await background { try client.blobInfoRequest(contactId: cid, messageId: mid) }) {
            case .blobStatus(_, let received, _):
                start = received - received % Self.chunk
            case .blobNotFound:
                _ = try? await background { try client.attachmentFailed(contactId: cid, messageId: mid, expired: false) }
                await refreshViews(client)
                return
            default:
                throw RelayRefused(message: "resposta inesperada do relay")
            }
        }
        var offset = start
        while offset < total {
            let batch = Array(stride(from: offset, to: total, by: Int(Self.chunk)).prefix(Int(uploadPace.blocks())))
            let reqs = try await background { try batch.map { try client.blobPutRequest(contactId: cid, messageId: mid, offset: $0) } }
            let answers = try await timedBatch(uploadPace, l, reqs)
            guard answers.allSatisfy({ if case .blobStatus = $0 { return true } else { return false } }) else {
                throw RelayRefused(message: "bloco recusado")
            }
            offset = (batch.last ?? offset) + Self.chunk
            setProgress(mid, Double(min(offset, total)) / Double(total))
        }
        if let gid {
            await ensureSessions(client, try await background { try client.groupMembersNeedingSession(groupId: gid) })
            _ = try await background { try client.groupAttachmentUploaded(groupId: gid, messageId: mid) }
        } else {
            guard let c = ui.contact(cid) else { return }
            try await ensureSession(client, c)
            _ = try await background { try client.attachmentUploaded(contactId: cid, messageId: mid) }
        }
        setProgress(mid, nil)
        await refreshViews(client)
        await flushOutbox()
    }

    /// Um lote de blocos, a contar o tempo para acertar o seguinte (1 a 4; ver `BatchPace`).
    private func timedBatch(_ size: BatchPace, _ l: RelayLink, _ blocks: [Data]) async throws -> [RelayResponse] {
        let t0 = monotonicSeconds()
        do {
            let answers = try await l.requestMany(blocks)
            size.done(blocks: UInt32(blocks.count), elapsedMs: UInt64(max(monotonicSeconds() - t0, 0) * 1000))
            return answers
        } catch {
            size.done(blocks: UInt32(blocks.count), elapsedMs: Self.batchFailedMs)   // recomeca com um
            throw error
        }
    }

    private func download(_ client: QtClient, _ l: RelayLink, _ r: AttachmentRef) async throws {
        let cid = r.contactId, mid = r.messageId
        var have = try await background { try client.attachmentDownloadedBytes(contactId: cid, messageId: mid) }
        var total: UInt64?
        while true {
            if let t = total, have >= t { break }
            let offsets: [UInt64] = total.map { Array(stride(from: have, to: $0, by: Int(Self.chunk)).prefix(Int(downloadPace.blocks()))) } ?? [have]
            let reqs = try await background { try offsets.map { try client.blobGetRequest(contactId: cid, messageId: mid, offset: $0) } }
            for resp in try await timedBatch(downloadPace, l, reqs) {
                switch resp {
                case .blobData(let off, let size, let data):
                    total = size
                    have = try await background { try client.attachmentWriteChunk(contactId: cid, messageId: mid, offset: off, data: data) }
                case .blobNotFound:
                    _ = try? await background { try client.attachmentFailed(contactId: cid, messageId: mid, expired: true) }
                    setProgress(mid, nil)
                    await refreshViews(client)
                    return
                default:
                    throw RelayRefused(message: "resposta inesperada do relay")
                }
            }
            if let t = total, t > 0 { setProgress(mid, Double(have) / Double(t)) }
        }
        let done = try await background { try client.attachmentDownloadFinished(contactId: cid, messageId: mid) }
        setProgress(mid, nil)
        await refreshViews(client)
        // Ja esta no iPhone: o relay pode apagar a copia. Nos grupos nao (os outros ainda descarregam).
        if done.attachment?.state == .ready, groupIdOfConversation(conversationId: cid) == nil,
           let req = try? await background({ try client.blobDeleteRequest(contactId: cid, messageId: mid) }) {
            _ = try? await l.request(req)
        }
    }

    private func relayRefusal(_ reason: String) -> String {
        if reason.contains("invalida") || reason.contains("desativados") { return s("t_o_servidor_ainda_nao_aceita_anexos") }
        if reason.contains("limite") { return s("att_daily_limit") }
        if reason.contains("espaco") { return s("att_no_space") }
        return s("t_nao_foi_possivel_enviar_o_anexo", reason)
    }

    // ================================================================ sessoes e outbox

    /// Um contacto apagou-me e as chaves dele ("sessao terminada"): abre ja uma sessao nova.
    /// Ultima tentativa de abrir a sessao com cada contacto em `restartSessions` (1.0.4). Sem isto,
    /// um contacto sem chaves no relay (ex.: apagou a conta) gastava um pedido de bundle a cada
    /// mensagem recebida, e o relay recusava os pedidos (limite de bundles da conta).
    private var restartTriedAt: [String: Double] = [:]
    private static let restartRetrySeconds: Double = 5 * 60

    private func restartSessions(_ client: QtClient) async {
        guard let ids = try? await background({ try client.sessionsToRestart() }), !ids.isEmpty else { return }
        var started = false
        // Membros dos grupos que nao estao nos contactos (1.0.4): o endereco vem do Public ID.
        var members: [String: String]?
        let now = monotonicSeconds()
        for cid in ids {
            if ui.blocked.contains(cid) { continue }
            if let last = restartTriedAt[cid], now - last < Self.restartRetrySeconds { continue }
            var contact = ui.contact(cid)
            if contact == nil {
                if members == nil {
                    members = await background {
                        var m: [String: String] = [:]
                        for g in (try? client.groups()) ?? [] where g.active { for x in g.members { m[x.contactId] = x.publicId } }
                        return m
                    }
                }
                if let pid = members?[cid], let r = try? relayIdOfPublicId(publicId: pid) {
                    contact = Contact(nickname: s("t_contacto"), publicId: pid, relayId: r)
                }
            }
            guard let c = contact else { continue }
            restartTriedAt[cid] = now
            do {
                try await ensureSession(client, c)
                started = true
                restartTriedAt[cid] = nil
            } catch is RelayLimitError {
                // Limite de pedidos de bundle da conta (ex.: muitos contactos depois de recuperar):
                // os outros esperam pelo ciclo seguinte, sem os 5 minutos.
                restartTriedAt[cid] = nil
                break
            } catch {
                log("SealerRelay", "sessao nova depois de terminada: \(safeMessage(error))")
            }
        }
        if started {
            await refreshViews(client)
            await flushOutbox()
        }
    }

    private func ensureSession(_ client: QtClient, _ c: Contact) async throws {
        if try await background({ try client.hasSession(contactId: c.contactId) }) { return }
        guard let l = link else { throw PlainError(s("t_sem_ligacao_ao_servidor")) }
        let req = try await background { try client.relayRequestFetchBundle(relayId: c.relayId) }
        switch try await l.request(req) {
        case .bundle(let bytes):
            _ = try await background { try client.startSession(publicId: c.publicId, bundle: try peerBundleFromRelayBytes(bytes: bytes)) }
        case .bundleNotFound:
            throw PlainError(s("err_contact_no_keys"))
        case .error(let reason) where reason == relayRateLimitedReason():
            throw RelayLimitError()
        case let other:
            log("SealerRelay", "bundle: resposta inesperada \(other.describe)")
            throw PlainError(s("t_resposta_inesperada_do_servidor"))
        }
    }

    /// O relay recusou por limite de pedidos da conta (`relayRateLimitedReason`): tentar mais tarde.
    private struct RelayLimitError: Error {}

    /// Envia ao relay tudo o que esta na outbox, pela ordem. So sai o que o relay confirmar.
    private func flushOutbox() async {
        await flushLock.lock()
        await flushOutboxLocked()
        await flushLock.unlock()
    }

    private func flushOutboxLocked() async {
        guard let client = qt, let l = link else { return }
        await publicIds.confirmWaiting(client, l, contacts: ui.contacts.map(\.publicId))
        guard let items = try? await background({ try client.outbox() }) else { return }
        var members: [String: String]?
        var changed = false
        var retried = false
        itemLoop: for item in items {
            var relayId = item.relayId ?? ui.contact(item.contactId)?.relayId
            if relayId == nil {
                if members == nil {
                    members = await background {
                        var m: [String: String] = [:]
                        for g in (try? client.groups()) ?? [] { for x in g.members { m[x.contactId] = x.publicId } }
                        return m
                    }
                }
                if let pid = members?[item.contactId] { relayId = try? relayIdOfPublicId(publicId: pid) }
            }
            guard let rid = relayId else { continue }
            let req: Data
            do {
                req = try await background { try client.relayRequestSendItem(toRelayId: rid, item: item) }
            } catch {
                if PublicIds.isUnconfirmed(error) { continue }   // esta espera; as outras seguem
                break
            }
            let r: RelayResponse
            do {
                r = try await l.request(req)
            } catch {
                // A ligacao estava morta (ex.: a app parada muito tempo): mais uma tentativa, ja por
                // uma ligacao nova. Repetir e seguro: o destinatario ignora o que ja recebeu.
                if retried || pace.singleTry() { break }
                retried = true
                guard let again = try? await l.request(req) else { break }   // sem rede: fica para o proximo ciclo
                r = again
            }
            switch r {
            case .ack:
                _ = try? await background { try client.outboxSent(outboxId: item.outboxId) }
                changed = true
            case .error(let reason) where reason == relayRateLimitedReason():
                // Limite de pedidos da conta: o resto seria recusado tambem. Fica tudo para o
                // proximo ciclo, pela mesma ordem (antes tentava cada item e multiplicava as recusas).
                break itemLoop
            case .error(let reason) where reason == relayPremiumRequiredReason():
                // Chamada sem premium (o operador tirou-o entretanto): a oferta nao segue.
                _ = try? await background { try client.outboxSent(outboxId: item.outboxId) }
                changed = true
                if ui.call?.phase == .calling { endCallLocal(s("t_chamada_terminada"), fromUser: true) }
                premiumRefused()
            case .error(let reason) where reason == relayRecipientDeletedReason():
                // O contacto apagou a conta: sai da outbox (nunca seria aceite) e a mensagem fica
                // por enviar (0.9.23; antes ficava na outbox para sempre).
                _ = try? await background { try client.outboxDrop(outboxId: item.outboxId) }
                changed = true
                if deletedNotified.insert(item.contactId).inserted {
                    showError(s("t_apagou_a_conta_sealer_as_mensagens", ui.contact(item.contactId)?.nickname ?? s("t_este_contacto")))
                }
            default:
                break   // ex.: fila cheia: fica na outbox
            }
        }
        if changed { await refreshViews(client) }
    }

    // ================================================================ receber

    /// O iPhone passou a usar outra rede, ou voltou a ter rede (1.1.2): larga a ligacao ao relay,
    /// presa a anterior, e religa ja, sem esperar que o pedido em curso esgote o tempo.
    private func onNewNetwork() {
        // Sem ligacao (segundo plano, bloqueada, sem identidade): nao ha nada para religar.
        guard let l = link else { return }
        log("SealerRelay", "rede mudou: a religar ao relay")
        Task {
            await l.reset()
            kickNow()                // a rececao volta ja, e com ela a outbox e o registo
            kickTransfers()          // anexos a meio retomam
        }
    }

    /// Pausa entre tentativas de receber, que acaba logo com `kickNow`. Com o relay a responder: 3 s.
    /// `failed`: sem resposta, cada vez mais, ate um minuto (`RetryPace`).
    private func awaitRetry(failed: Bool = false) async {
        await retryPause.wait(failed ? Double(pace.failed()) / 1000 : Self.pollSeconds)
    }

    /// Ha razao para tentar ja (outra rede, a app voltou ao ecra): as esperas voltam ao principio.
    private func kickNow() {
        registerWaits.reset()
        kickRelay()
    }

    private func kickRelay() {
        pace.reset()
        retryPause.kick()
        registerPause.kick()
    }

    /// A pessoa enviou alguma coisa ou comecou uma chamada: se o relay nao respondia, tenta ja. As
    /// esperas entre rondas de registo ficam como estao.
    private func tryNow() {
        if pace.failing() { kickRelay() }
    }

    private func receiveLoop(_ client: QtClient) async {
        var waitBlockedUntil: Double = 0
        var first: [RelayDelivered]?
        // A ultima espera acabou cedo e vazia porque outro pedido a interrompeu (um envio, um
        // bloco de anexo...): volta-se logo a esperar, sem perguntar outra vez (a fila estava vazia).
        var interrupted = false
        while !Task.isCancelled {
            if !interrupted {
                let wasFailing = pace.failing()
                if await !pollOnce(first: first) {
                    if Task.isCancelled { return }
                    // Sem resposta: a espera ia falhar tambem.
                    first = nil
                    await awaitRetry(failed: true)
                    continue
                }
                if wasFailing { registerPause.kick() }   // o relay voltou
            }
            first = nil
            interrupted = false
            guard let w = link, monotonicSeconds() >= waitBlockedUntil else {
                await awaitRetry()
                continue
            }
            do {
                let secs = Self.waitSeconds
                let req = try await background { try client.relayRequestWait(timeoutSecs: secs) }
                let t0 = monotonicSeconds()
                switch try await w.request(req, timeout: Self.waitTimeoutSeconds) {
                case .messages(let msgs):
                    first = msgs.isEmpty ? nil : msgs
                    // Menos de 1 s e vazia: foi interrompida. Uma pausa curta evita um ciclo
                    // apertado se algo correr mal (com anexos ha uma interrupcao por lote).
                    if msgs.isEmpty && monotonicSeconds() - t0 < 1 {
                        interrupted = true
                        try? await Task.sleep(nanoseconds: 20_000_000)
                    }
                case .error(let reason):
                    // A conta voltou ao relay dela (recuperada com esse em baixo).
                    if await moveRelay(reason) { return }
                    if reason == Self.relayUnknownRequest {
                        waitBlockedUntil = monotonicSeconds() + Self.waitRetrySeconds
                    } else {
                        await awaitRetry()
                    }
                    log("SealerRelay", "espera recusada pelo relay: \(reason)")
                default:
                    await awaitRetry()
                }
            } catch {
                if Task.isCancelled { return }
                log("SealerRelay", "espera falhou: \(safeMessage(error))")
                await awaitRetry(failed: true)
            }
        }
    }

    /// Ultima vez que `syncPhotos` correu por causa de mensagens recebidas.
    private var lastPhotoSync: Double = 0

    /// `false` se o relay nao respondeu.
    @discardableResult
    private func pollOnce(first: [RelayDelivered]? = nil) async -> Bool {
        await receiveLock.lock()
        let ok = await pollOnceLocked(first)
        await receiveLock.unlock()
        return ok
    }

    private func pollOnceLocked(_ first: [RelayDelivered]?) async -> Bool {
        guard let client = qt, let l = link else { return true }
        do {
            // Com o relay em baixo ha algum tempo, uma so tentativa por ciclo: a outbox so vai depois
            // de ele responder.
            var outboxAfter = first == nil && pace.singleTry()
            if first == nil && !outboxAfter { await flushOutbox() }
            var received = false
            var updated = false   // foto, badge, presenca, reacao ou grupo: algo alem de mensagens
            var pending = first
            var readAt: Double?   // quando se pediu ao relay o que havia (e ele respondeu)
            for _ in 0..<Self.maxPages {
                let msgs: [RelayDelivered]
                if let p = pending {
                    msgs = p
                    pending = nil
                } else {
                    let askedAt = monotonicSeconds()
                    guard case .messages(let m) = try await l.request(try await background { try client.relayRequestFetch() }) else { break }
                    msgs = m
                    readAt = askedAt
                }
                if outboxAfter {
                    outboxAfter = false
                    await flushOutbox()
                }
                if msgs.isEmpty { break }
                struct Page: Sendable {
                    var ack: [UInt64] = []; var got = false; var fresh = false; var updated = false
                    var status: [String: [String]] = [:]
                }
                let page = try await background { () -> Page in
                    var p = Page()
                    for m in msgs {
                        do {
                            switch try client.receiveSealed(sealedEnvelope: m.ciphertext) {
                            case .statusChanged(let cid, let ids, _):
                                p.got = true
                                p.status[cid, default: []] += ids
                            case .newMessage: p.got = true; p.fresh = true
                            case .updated: p.got = true; p.updated = true
                            case .noChange: break
                            }
                            p.ack.append(m.id)
                        } catch QtError.Storage {
                            // Problema local: NAO confirmar, o relay volta a entregar mais tarde.
                        } catch {
                            p.ack.append(m.id)   // repetida ou invalida
                        }
                    }
                    return p
                }
                if page.updated { updated = true }
                if page.got {
                    received = true
                    // Fora do ecra (ainda ligada): o relay nao toca a campainha porque a espera estava aberta.
                    if page.fresh { showGenericNotice() }
                    await refreshViews(client)
                    for (conv, ids) in page.status { await refreshMessages(client, conv, ids) }
                }
                if !page.ack.isEmpty {
                    let ids = page.ack
                    _ = try await l.request(try await background { try client.relayRequestAck(ids: ids) })
                }
            }
            await restartSessions(client)
            await handleCallEvents(client)
            await groupCalls.onEvents(client)
            if let readAt { await endRingWithoutCall(client, readAt: readAt) }
            if received {
                // Fotos e badges recebidos (updated) ja; por mensagens novas (contactos com sessao
                // nova), no maximo de minuto a minuto. Antes relia as fotos e os badges de todos os
                // contactos a cada pagina recebida (0.9.23).
                let now = monotonicSeconds()
                if updated || now - lastPhotoSync >= 60 {
                    lastPhotoSync = now
                    await syncPhotos(client)
                }
                kickTransfers()
                _ = try? await background { try client.prepareDeliveryReceipts() }
                // A lista ja foi refrescada a cada pagina; so a conversa aberta precisa do "Visto".
                if let open = ui.openChatId, visible { await markRead(client, open) }
                await flushOutbox()
            }
            status("Ligado ao relay")
            return true
        } catch {
            status("Sem ligacao ao relay: \(safeMessage(error))")
            // Um erro daqui (do nucleo) nao e o relay a falhar.
            return error is QtError
        }
    }

    // ================================================================ chamadas de voz

    /// Arranca o motor de audio e entra ja na sala do relay das chamadas.
    /// Federacao (fase 4): os dois telemoveis usam o relay das chamadas de quem liga (vem na
    /// oferta; sem nome, o principal), mesmo que as contas estejam em relays diferentes.
    private func startCallAudio(_ client: QtClient, _ callId: String) async {
        guard callAudio == nil else { return }
        let r = Relays.forCall(prefs, try? client.callRelay(callId: callId))
        guard let pin = relayKeyData(r.pin) else { diag("chamada: sem a chave do relay"); return }
        let url = r.url
        do {
            callAudio = try await background { try client.callAudioStart(callId: callId, relayUrl: url, relayPublicKey: pin) }
            diag("motor de audio a correr (\(url))")
        } catch {
            diag("motor de audio nao arrancou: \(safeMessage(error))")
        }
    }

    /// O CallKit ativou o audio: liga o microfone e o altifalante.
    func callAudioSessionActivated() {
        diag("CallKit ativou o audio")
        audioSessionActive = true
        startCallIOIfReady()
        groupCalls.audioSessionActivated()
    }

    /// Ha casos em que o CallKit nao chega a avisar que ativou o audio (por exemplo, a sessao
    /// de audio ja estava ativa por uma mensagem de voz). Ao fim de 1,5 s ativa-se aqui.
    private func activateAudioFallback() {
        let id = ui.call?.callId
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 1_500_000_000)
            guard let self, !self.audioSessionActive, self.callIO == nil, let c = self.ui.call, c.callId == id,
                  c.phase != .ended, c.phase != .incoming else { return }
            self.diag("CallKit nao ativou o audio: a ativar na app")
            CallKitBridge.configureAudioSession()
            do {
                try AVAudioSession.sharedInstance().setActive(true)
                self.callAudioSessionActivated()
            } catch {
                self.diag("sessao de audio: \(safeMessage(error))")
            }
        }
    }

    private func startCallIOIfReady() {
        guard callIO == nil, let a = callAudio, let c = ui.call, c.phase != .ended, c.phase != .incoming else { return }
        guard audioSessionActive else { activateAudioFallback(); return }
        let io = CallAudioIO(audio: a)
        do {
            try io.start()
            diag("microfone e altifalante ligados (\(io.inputDescription))")
            io.muted = c.muted
            io.ringback = c.phase == .calling || c.phase == .ringingOut
            if c.speaker { io.setSpeaker(true) }
            io.onMicLost = { [weak self] in
                Task { @MainActor in self?.ui.notice = s("call_mic_lost") }
            }
            callIO = io
        } catch {
            diag("microfone: \(safeMessage(error))")
            showError(s("t_nao_foi_possivel_usar_o_microfone_2", safeMessage(error)))
        }
    }

    func callAudioSessionDeactivated() {
        diag("CallKit desativou o audio")
        audioSessionActive = false
        callIO?.stop()
        callIO = nil
        groupCalls.audioSessionDeactivated()
    }

    private func stopCallMedia() {
        cameraHeld = false
        stopVideo()
        audioSessionActive = false
        callIO?.stop()
        callIO = nil
        callAudio?.stop()
        callAudio = nil
        callTicker?.cancel()
        callTicker = nil
    }

    private func ensureCallTicker() {
        guard callTicker == nil else { return }
        callTicker = Task { [weak self] in
            while !Task.isCancelled {
                try? await Task.sleep(nanoseconds: 1_000_000_000)
                guard let self, self.ui.call != nil || self.pendingRing != nil, let client = self.qt else { break }
                await self.handleCallEvents(client)
                self.expirePendingRing()
                self.refreshVideoParams()
                if let st = self.callAudio?.stats() {
                    self.callStatsTick += 1
                    if self.callStatsTick % 5 == 0 {
                        let rtt = st.relayRttMs.map { " · \($0) ms ao servidor" } ?? ""
                        let io = self.callIO.map { " · micro \($0.stats.sent) / altifalante \($0.stats.pulled) blocos · \($0.debugLine)" } ?? " · sem microfone/altifalante"
                        self.diag("chamada: \(st.transport), sala \(st.joined ? "sim" : "nao"), outro lado \(st.peerPresent ? "sim" : "nao")\(rtt) · recebidos \(st.received) · \(st.lost) perdidos (\(st.dredFrames) recuperados) · \(st.late) atrasados\(io)")
                    }
                }
            }
            self?.callTicker = nil
        }
    }

    /// LIGAR a um contacto (o microfone, e a camara na videochamada, sao pedidos pelo ecra antes).
    /// `video`: videochamada, com a minha camara ligada desde o inicio (o outro so a ve depois
    /// de atender e aceitar).
    func startCall(_ contact: Contact, video: Bool = false) {
        tryNow()
        guard let client = qt, ui.call == nil, !ui.blocked.contains(contact.contactId) else { return }
        Task {
            if await premiumBlocked() { return }
            guard ui.call == nil else { return }
            do {
                try await ensureSession(client, contact)
                let id = contact.contactId
                let start = try await background { try video ? client.callStartVideo(contactId: id) : client.callStart(contactId: id) }
                callDiag = []
                diag(video ? "videochamada: a ligar" : "a ligar")
                ui.call = CallUi(callId: start.callId, contactId: contact.contactId, name: contact.nickname, phase: .calling,
                                 videoCall: video, video: video ? VideoUi(camera: true, accepted: true) : VideoUi())
                let uuid = UUID()
                callKitIds[start.callId] = uuid
                CallKitBridge.shared.startOutgoing(uuid, name: callKitName(contact), video: video)
                await flushOutbox()
                await startCallAudio(client, start.callId)
                if video { startSender() }
                startCallIOIfReady()
                ensureCallTicker()
            } catch {
                stopCallMedia()
                ui.call = nil
                showError(s("t_nao_foi_possivel_ligar", safeMessage(error)))
            }
        }
    }

    /// ATENDER (no ecra da app ou no CallKit).
    func acceptCall() {
        tryNow()
        guard let client = qt, let c = ui.call, c.phase == .incoming else { return }
        // Quem nunca ligou nem gravou voz ainda nao deu o microfone (0.9.23): pede-o agora e,
        // se estiver recusado, avisa (antes atendia sem som do seu lado e sem dizer nada).
        switch AVAudioApplication.shared.recordPermission {
        case .denied: showError(s("ios_mic_denied_call"))
        case .undetermined: AVAudioApplication.requestRecordPermission { _ in }
        default: break
        }
        Task {
            do {
                diag("atendida no iPhone")
                _ = try await background { try client.callAccept(callId: c.callId) }
                await flushOutbox()
                await startCallAudio(client, c.callId)
                var a = c
                a.phase = .active
                a.answeredAt = monotonicSeconds()
                ui.call = a
                if let uuid = callKitIds[c.callId] { CallKitBridge.shared.answerFromApp(uuid) }
                startCallIOIfReady()   // se o CallKit ja ativou o audio
                await videoOnAnswered(client, c.callId)
                await handleCallEvents(client)
            } catch {
                endCallLocal(s("t_a_chamada_ja_nao_esta_disponivel"))
            }
        }
    }

    /// RECUSAR (a tocar), CANCELAR (a chamar) ou DESLIGAR (atendida).
    func hangupCall() {
        guard let c = ui.call, c.phase != .ended else { return }
        let client = qt
        Task {
            if let client { _ = try? await background { try client.callHangup(callId: c.callId) } }
            await flushOutbox()
        }
        endCallLocal(c.phase == .incoming ? s("t_chamada_recusada") : s("t_chamada_terminada"), fromUser: true)
    }

    func toggleMute() {
        guard var c = ui.call else { return }
        c.muted.toggle()
        callIO?.muted = c.muted
        ui.call = c
        if let uuid = callKitIds[c.callId] { CallKitBridge.shared.setMuted(uuid, c.muted) }
    }

    /// O CallKit mudou o "silenciar" (botao do ecra de chamada do iPhone).
    func setMutedFromSystem(_ muted: Bool) {
        if groupCalls.ui != nil {
            groupCalls.setMutedFromSystem(muted)
            return
        }
        guard var c = ui.call, c.muted != muted else { return }
        c.muted = muted
        callIO?.muted = muted
        ui.call = c
    }

    func toggleSpeaker() {
        guard var c = ui.call else { return }
        c.speaker.toggle()
        callIO?.setSpeaker(c.speaker)
        ui.call = c
    }

    /// A chamada acabou: para o audio e mostra o motivo durante uns segundos.
    private func endCallLocal(_ text: String, fromUser: Bool = false, reason: CXCallEndedReason = .remoteEnded) {
        guard var c = ui.call else { return }
        stopCallMedia()
        if let uuid = callKitIds.removeValue(forKey: c.callId) {
            if fromUser { CallKitBridge.shared.requestEnd(uuid) } else { CallKitBridge.shared.reportEnded(uuid, reason: reason) }
        }
        c.phase = .ended
        c.endText = text
        ui.call = c
        let id = c.callId
        // Fora do ecra, o iOS podia parar a app antes de a bloquear.
        let bg = UIApplication.shared.beginBackgroundTask(withName: "sealer-chamada")
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: UInt64(Self.endedShowSeconds * 1_000_000_000))
            defer { if bg != .invalid { UIApplication.shared.endBackgroundTask(bg) } }
            guard let self else { return }
            if let cur = self.ui.call, cur.callId == id, cur.phase == .ended {
                self.coverForLock()   // o ecra "Chamada terminada" da lugar ao bloqueio
                self.ui.call = nil
            }
            if self.ui.call == nil { self.lockSoon() }
            if !self.visible { self.onAppHiddenAfterCall() }
        }
    }

    /// A chamada acabou com a app fora do ecra: volta ao comportamento normal (fecha as ligacoes).
    private func onAppHiddenAfterCall() {
        guard !visible, ui.call == nil, pendingRing == nil else { return }
        pauseTask?.cancel()
        pauseTask = Task { [weak self] in
            try? await Task.sleep(nanoseconds: 10_000_000_000)
            self?.pauseLinks()
        }
    }

    private func endText(_ reason: CallEndReason, incoming: Bool) -> String {
        switch reason {
        case .hangup: return s("t_chamada_terminada")
        case .rejected: return s("t_chamada_recusada")
        case .busy: return s("t_ocupado_noutra_chamada")
        case .noAnswer: return incoming ? s("t_chamada_perdida") : s("t_sem_resposta")
        case .cancelled: return incoming ? s("t_chamada_perdida") : s("t_chamada_cancelada")
        case .expired: return s("t_chamada_perdida")
        case .group: return s("t_chamada_terminada")
        }
    }

    /// A chamada a dois passou a chamada de grupo: para o microfone e sai do ecra, sem "terminada".
    /// A chamada no CallKit nao acaba aqui: passa para o grupo, e assim a sessao de audio nunca muda
    /// de dono (acabar uma e arrancar a outra podia deixar a chamada sem som, sobretudo bloqueado).
    private func leaveCallForGroup() {
        guard ui.call != nil else { return }
        handover = takeHandover()
        stopCallMedia()
        coverForLock()   // ate ao ecra da chamada de grupo
        ui.call = nil
        // Se a chamada de grupo nao chegar a arrancar, a chamada no CallKit acaba aqui.
        Task { [weak self] in
            try? await Task.sleep(nanoseconds: 5_000_000_000)
            guard let self else { return }
            let h = self.handover
            self.handover = nil
            if self.groupCalls.ui != nil || self.ui.call != nil { return }
            if let uuid = h?.callKitId { CallKitBridge.shared.reportEnded(uuid, reason: .remoteEnded) }
            self.lockSoon()
        }
    }

    /// O que a chamada a dois deixa para a de grupo (uma so vez).
    private func takeHandover() -> CallHandover? {
        if let h = handover {
            handover = nil
            return h
        }
        guard let c = ui.call, c.phase != .ended else { return nil }
        return CallHandover(muted: c.muted, speaker: c.speaker, callKitId: callKitIds.removeValue(forKey: c.callId), audioActive: audioSessionActive)
    }

    /// ADICIONAR A LIGACAO (0.9.71): contactos para a chamada a dois atendida (passa a chamada de
    /// grupo) ou para a chamada de grupo em que estou. Como ligar, e premium.
    func addToCall(_ chosen: [Contact]) {
        guard !chosen.isEmpty else { return }
        let ids = chosen.map(\.publicId)
        Task {
            if await premiumBlocked() { return }
            if groupCalls.ui != nil {
                groupCalls.add(ids, peer: nil, video: false) {}
                return
            }
            guard let call = ui.call, call.phase == .active,
                  let peer = ui.contacts.first(where: { $0.contactId == call.contactId }) else { return }
            groupCalls.add(ids, peer: peer, video: call.video.camera) { [weak self] in self?.leaveCallForGroup() }
        }
    }

    private func callKitReason(_ reason: CallEndReason, incoming: Bool) -> CXCallEndedReason {
        switch reason {
        case .hangup, .rejected, .busy: return .remoteEnded
        case .noAnswer, .cancelled, .expired: return incoming ? .unanswered : .remoteEnded
        case .group: return .remoteEnded
        }
    }

    /// Nome no ecra de chamada do iPhone (tambem no ecra bloqueado): nunca com o bloqueio da
    /// app ativo, em nenhum caminho (PushKit, ligacao ao relay ou chamada feita).
    /// Vazio = o nome generico do CallKit ("Chamada SEALER" ou "Videochamada SEALER").
    private func callKitName(_ contact: Contact) -> String {
        ui.lockEnabled ? "" : contact.nickname
    }

    private func answerRequested() -> Bool {
        answerRequestedAt > 0 && monotonicSeconds() - answerRequestedAt < Self.answerValidSeconds
    }

    /// Eventos das chamadas (vem do Rust, depois de receber mensagens e de segundo a segundo).
    private func handleCallEvents(_ client: QtClient) async {
        guard let events = try? await background({ try client.callEvents() }), !events.isEmpty else { return }
        for ev in events {
            switch ev {
            case .incoming(let callId, let contactId):
                // So tocam os contactos guardados (e nao bloqueados). Os outros: recusa em silencio.
                guard let contact = ui.contact(contactId), !ui.blocked.contains(contactId) else {
                    _ = try? await background { () -> Void in
                        if let item = try client.callHangup(callId: callId) { try client.outboxSent(outboxId: item.outboxId) }
                    }
                    // O PushKit ja mostrou esta chamada no CallKit: para ja de tocar (0.9.23).
                    // Antes ficava a tocar ate 20 s (45 s com o bloqueio da app).
                    endPendingRing(reason: .declinedElsewhere)
                    continue
                }
                if let shown = ui.call, shown.phase != .ended {
                    _ = try? await background { try client.callHangup(callId: callId) }   // ja ha outra: ocupado
                    continue
                }
                callDiag = []
                diag("chamada a chegar")
                // A op "videochamada" chega logo a seguir a oferta (normalmente no mesmo lote).
                let videoCall = (try? await background { try client.callIsVideo(callId: callId) }) ?? false
                ui.call = CallUi(callId: callId, contactId: contactId, name: contact.nickname, phase: .incoming, videoCall: videoCall)
                if let pr = pendingRing {
                    // A chamada que o PushKit ja mostrou no CallKit (sem nome): passa a ter o nome.
                    pendingRing = nil
                    callKitIds[callId] = pr.uuid
                    CallKitBridge.shared.updateName(pr.uuid, name: callKitName(contact), video: videoCall)
                } else {
                    let uuid = UUID()
                    callKitIds[callId] = uuid
                    // A mesma regra que pelo PushKit (0.9.23): com o bloqueio da app, sem nome.
                    CallKitBridge.shared.reportIncoming(uuid, name: callKitName(contact), video: videoCall) { [weak self] ok in
                        if !ok { Task { @MainActor in self?.hangupCall() } }
                    }
                }
                await startCallAudio(client, callId)
                ensureCallTicker()
                if answerRequested() {
                    answerRequestedAt = 0
                    acceptCall()
                }
            case .ringing(let callId):
                if var c = ui.call, c.callId == callId, c.phase == .calling {
                    c.phase = .ringingOut
                    ui.call = c
                    callIO?.ringback = true
                }
            case .answered(let callId):
                if var c = ui.call, c.callId == callId, c.phase != .active, c.phase != .incoming {
                    diag("o outro lado atendeu")
                    c.phase = .active
                    c.answeredAt = monotonicSeconds()
                    ui.call = c
                    callIO?.ringback = false
                    if let uuid = callKitIds[callId] { CallKitBridge.shared.reportConnected(uuid) }
                    await videoOnAnswered(client, callId)
                }
            case .ended(let callId, _, let reason):
                if reason == .group {
                    // Passou a chamada de grupo (0.9.71): sem o ecra de "terminada".
                    if let c = ui.call, c.callId == callId { leaveCallForGroup() }
                } else if let c = ui.call, c.callId == callId, c.phase != .ended {
                    let incoming = c.phase == .incoming
                    endCallLocal(endText(reason, incoming: incoming), reason: callKitReason(reason, incoming: incoming))
                } else if ui.call == nil || ui.call?.phase == .ended {
                    // Acabou antes de chegar ao ecra (so existia o toque do PushKit): para de tocar.
                    endPendingRing(reason: callKitReason(reason, incoming: true))
                }
            case .video(let callId, let supported, let peerCamera, let peerAccepts, let peerDeclined):
                await onVideoEvent(client, callId: callId, supported: supported, peerCamera: peerCamera,
                                   peerAccepts: peerAccepts, peerDeclined: peerDeclined)
            }
        }
        await flushOutbox()
    }

    // ---------------------------------------------------------------- video (0.9.50)

    /// O outro lado: tem video, ligou/desligou a camara, aceitou ou recusou o meu.
    private func onVideoEvent(_ client: QtClient, callId: String, supported: Bool, peerCamera: Bool,
                              peerAccepts: Bool, peerDeclined: Bool) async {
        // A tocar: a op "videochamada" pode chegar depois da oferta ("Videochamada de [Nome]").
        let isVideo = (try? await background { try client.callIsVideo(callId: callId) }) ?? false
        guard var c = ui.call, c.callId == callId else { return }
        let v = c.video
        var nv = v
        // A camara dele voltou a ligar: e um pedido novo (a minha recusa antiga ja nao vale).
        if peerCamera && !v.peerCamera { nv.declined = false }
        nv.supported = supported
        nv.peerCamera = peerCamera
        nv.peerAccepts = peerAccepts
        nv.peerDeclined = peerDeclined
        let wasVideoCall = c.videoCall
        c.videoCall = c.videoCall || isVideo
        c.video = nv
        ui.call = c
        // A tocar no ecra do iPhone: passa a "videochamada" (sem voltar a tocar).
        if c.videoCall && !wasVideoCall && c.phase == .incoming, let uuid = callKitIds[callId], let contact = ui.contact(c.contactId) {
            CallKitBridge.shared.updateName(uuid, name: callKitName(contact), video: true)
        }
        // Recusou ver o meu video: desliga a minha camara (ninguem a ia ver), em silencio.
        if peerDeclined && v.camera && !v.peerDeclined { await setCamera(false) }
        syncReceiver()
    }

    /// O descodificador so corre com o video do outro aceite e no ecra.
    private func syncReceiver() {
        guard let v = ui.call?.video, let a = callAudio else { return }
        if v.showRemote {
            guard videoReceiver == nil else { return }
            let r = VideoReceiver(audio: a)
            r.onRotation = { [weak self] rot in
                Task { @MainActor in
                    guard let self, var c = self.ui.call, c.video.remoteRotation != rot else { return }
                    c.video.remoteRotation = rot
                    self.ui.call = c
                }
            }
            videoReceiver = r
            remoteVideoLayer = r.layer
            r.start()
        } else if let r = videoReceiver {
            r.stop()
            videoReceiver = nil
            remoteVideoLayer = nil
        }
    }

    /// Chamada atendida: o outro lado tem video? E a rede (Wi-Fi ou dados) para o teto.
    private func videoOnAnswered(_ client: QtClient, _ callId: String) async {
        let supported = (try? await background { try client.callVideoSupported(callId: callId) }) ?? false
        if supported, var c = ui.call, c.callId == callId, !c.video.supported {
            c.video.supported = true
            ui.call = c
        }
        if videoNet == nil {
            let net = VideoNet()
            videoNet = net
            net.start { [weak self] kind in
                Task { @MainActor in
                    guard let self else { return }
                    self.diag("rede: \(kind)")
                    self.callAudio?.setNetwork(kind: kind)
                }
            }
        }
        syncReceiver()
    }

    /// De segundo a segundo: videochamada para quem nao tem video, e se o video do outro parou
    /// (o ecra mostra entao so a foto ou a inicial dele). Nada no ecra diz porque parou.
    private func refreshVideoParams() {
        guard let c = ui.call else { return }
        // Videochamada para quem afinal nao tem video (app antiga): a minha camara desliga-se.
        if c.videoCall && c.phase == .active && c.video.camera && !c.video.supported &&
            monotonicSeconds() - c.answeredAt > Self.noVideoAfterSeconds {
            Task { await setCamera(false) }
            return
        }
        let last = videoReceiver?.lastFrameAt ?? 0
        let stalled = c.video.showRemote && (last == 0 || monotonicSeconds() - last > Self.remoteStallSeconds)
        if stalled != c.video.remoteStalled, var cur = ui.call {
            cur.video.remoteStalled = stalled
            ui.call = cur
        }
    }

    /// Botao da camara (a permissao ja foi pedida pelo ecra). Ligar e um pedido ao outro.
    func toggleCamera() {
        guard let c = ui.call, c.phase == .active, c.video.supported else { return }
        let on = !c.video.camera
        Task {
            if on {
                if await premiumBlocked() { return }
            }
            await setCamera(on)
        }
    }

    private func setCamera(_ on: Bool) async {
        guard let client = qt, let c = ui.call else { return }
        let id = c.callId
        do {
            _ = try await background { try client.callVideoSetCamera(callId: id, on: on) }
        } catch {
            diag("camara: \(safeMessage(error))")
            return
        }
        if var cur = ui.call, cur.callId == id {
            if on {
                // Ligar a minha camara tambem aceita o video dele.
                cur.video.camera = true
                cur.video.accepted = true
                cur.video.declined = false
                cur.video.peerDeclined = false
            } else {
                cur.video.camera = false
            }
            ui.call = cur
        }
        if on { startSender() } else { stopSender() }
        syncReceiver()
        await flushOutbox()
    }

    /// Resposta ao pedido do outro: ver, ver e ligar a minha camara, ou agora nao.
    func respondVideo(_ response: VideoResponse) {
        guard let client = qt, let c = ui.call else { return }
        let id = c.callId
        Task {
            if response == .viewAndCamera {
                if await premiumBlocked() { return }
            }
            do {
                _ = try await background { try client.callVideoRespond(callId: id, response: response) }
            } catch {
                diag("video: \(safeMessage(error))")
                return
            }
            if var cur = ui.call, cur.callId == id {
                switch response {
                case .view:
                    cur.video.accepted = true
                    cur.video.declined = false
                case .viewAndCamera:
                    cur.video.accepted = true
                    cur.video.declined = false
                    cur.video.camera = true
                case .notNow:
                    cur.video.accepted = false
                    cur.video.declined = true
                }
                ui.call = cur
            }
            await flushOutbox()
            if response == .viewAndCamera { startSender() }
            syncReceiver()
        }
    }

    /// Frontal <-> traseira.
    func switchCamera() {
        guard let vs = videoSender, var c = ui.call else { return }
        vs.switchCamera()
        c.video.front.toggle()
        ui.call = c
    }

    private func startSender() {
        // A app fora do ecra: a camara so abre quando voltar (`resumeCameraAfterBackground`).
        guard videoSender == nil, !cameraHeld, let a = callAudio else { return }
        let vs = VideoSender(audio: a)
        // Nunca um aviso no ecra sobre a camara (decisao do Nuno, 0.9.67): so o registo.
        vs.onError = { log("SealerVideo", "camara: falhou") }
        videoSender = vs
        selfVideoSession = vs.session
        vs.start(front: ui.call?.video.front ?? true)
    }

    private func stopSender() {
        guard let vs = videoSender else { return }
        // Fechada por nos (ex.: segundo plano): uma queda da camara a meio nao e um erro a mostrar.
        vs.stop()
        videoSender = nil
        selfVideoSession = nil
    }

    /// A app saiu do ecra com a minha camara ligada: a camara fecha e nada sai, sem avisar o
    /// outro lado (para ele o video para e ve so a minha foto ou a inicial, sem texto). A voz
    /// continua e o botao fica "ligado". O iOS tambem nao deixa usar a camara fora do ecra.
    private func holdCameraForBackground() {
        groupCalls.hold(true)
        guard let c = ui.call, c.phase != .ended, c.video.camera, !cameraHeld else { return }
        cameraHeld = true
        callAudio?.videoHold(on: true)
        stopSender()
    }

    /// A app voltou ao ecra: a camara volta sozinha se continuava ligada.
    private func resumeCameraAfterBackground() {
        groupCalls.hold(false)
        guard cameraHeld else { return }
        cameraHeld = false
        let on = ui.call.map { $0.phase != .ended && $0.video.camera } ?? false
        callAudio?.videoHold(on: false)
        if on { startSender() }
    }

    private func stopVideo() {
        stopSender()
        videoReceiver?.stop()
        videoReceiver = nil
        remoteVideoLayer = nil
        videoNet?.stop()
        videoNet = nil
    }

    /// Diagnostico da chamada em curso (toque longo no tempo da chamada): os numeros que vem do
    /// Rust, sem IPs, IDs nem conteudo. Nada sai sozinho: o tester copia e envia se quiser.
    func callDiagnostic() -> String? {
        guard let a = callAudio else { return nil }
        let d = a.diagnostic()
        return d.isEmpty ? nil : "Sealer \(Config.version) (iOS \(UIDevice.current.systemVersion))\n\(d)"
    }

    // ---------------------------------------------------------------- PushKit / CallKit

    /// Push VoIP (uma chamada a chegar com a app fechada ou em segundo plano). O CallKit ja
    /// mostra "Chamada SEALER" (o iOS obriga); aqui descobre-se de quem e e, se ninguem estiver
    /// a ligar (chamada ja acabada), termina-se.
    func onVoipPush(_ uuid: UUID) {
        if ui.call.map({ $0.phase != .ended }) == true || groupCalls.ui != nil {
            CallKitBridge.shared.reportEnded(uuid, reason: .failed)   // ocupado: o Rust responde ao outro
            return
        }
        pendingRing = (uuid, monotonicSeconds(), ui.locked || ui.loading)
        coverForLock()   // ate se saber quem e: nada das conversas
        ensureCallTicker()
        if ui.locked || ui.loading { return }   // bloqueio da app: o codigo e pedido ao atender
        Task {
            if link == nil {
                let publish = publishOnResume
                publishOnResume = false
                linksPaused = false
                await startLink(publishBundle: publish)
            }
            await pollOnce()
        }
    }

    /// Termina no CallKit o toque do PushKit que ainda nao tinha chamada (recusada ou acabada).
    private func endPendingRing(reason: CXCallEndedReason) {
        guard let pr = pendingRing else { return }
        pendingRing = nil
        answerRequestedAt = 0
        CallKitBridge.shared.reportEnded(pr.uuid, reason: reason)
        onAppHiddenAfterCall()
        if !pr.locked { lockSoon() }
    }

    /// Ja se leu tudo o que o relay tinha quando o iPhone comecou a tocar e nao ha chamada valida
    /// (cancelada, de um bloqueado ou de quem nao e contacto): para ja de tocar (1.2.0; antes tocava
    /// ate 20 s). O push so sai depois de a oferta estar na fila do relay.
    private func endRingWithoutCall(_ client: QtClient, readAt: Double) async {
        guard let pr = pendingRing, readAt >= pr.at else { return }
        // O nucleo tem uma chamada que ainda nao chegou ao ecra: nao e este o caso.
        do {
            if try await background({ try client.callCurrent() }) != nil { return }
        } catch {
            return
        }
        guard let now = pendingRing, now.uuid == pr.uuid, groupCalls.ui == nil else { return }
        if let c = ui.call, c.phase != .ended { return }
        endPendingRing(reason: .unanswered)
    }

    /// O PushKit acordou a app mas a chamada nao apareceu (ou passou o tempo de tocar).
    private func expirePendingRing() {
        guard let pr = pendingRing else { return }
        let age = monotonicSeconds() - pr.at
        // Com a base aberta, a oferta chega em segundos; com o bloqueio da app, toca ate ao fim.
        let limit = (ui.locked || ui.loading) ? Self.ringSeconds : 20
        if age > limit { endPendingRing(reason: .unanswered) }
    }

    /// "Atender" no ecra do iPhone (CallKit).
    func answerFromSystem(_ uuid: UUID) {
        if groupCalls.ownsSystem(uuid) {
            groupCalls.join()
            return
        }
        if let callId = callKitIds.first(where: { $0.value == uuid })?.key, ui.call?.callId == callId {
            if ui.call?.phase == .incoming { acceptCall() }
            return
        }
        // Ainda nao se sabe qual e (bloqueio da app, ou a oferta a chegar): atende quando aparecer.
        answerRequestedAt = monotonicSeconds()
    }

    /// "Desligar" / "Recusar" no ecra do iPhone (CallKit).
    func endFromSystem(_ uuid: UUID) {
        if groupCalls.ownsSystem(uuid) {
            groupCalls.leaveFromSystem()
            return
        }
        if let pr = pendingRing, pr.uuid == uuid {
            pendingRing = nil
            answerRequestedAt = 0
            onAppHiddenAfterCall()
            if !pr.locked { lockSoon() }
            return
        }
        guard let callId = callKitIds.first(where: { $0.value == uuid })?.key else { return }
        callKitIds.removeValue(forKey: callId)
        if ui.call?.callId == callId { hangupCall() }
    }

    // ================================================================ utilitarios

    /// Registo das chamadas (SealerCall). Na build Debug tambem aparece no ecra da chamada.
    private func diag(_ m: String) {
        log("SealerCall", m)
        #if DEBUG
        let f = DateFormatter()
        f.dateFormat = "HH:mm:ss"
        callDiag.append(f.string(from: Date()) + " " + m)
        if callDiag.count > 10 { callDiag.removeFirst(callDiag.count - 10) }
        #endif
    }

    func dismissError() { ui.error = nil }
    private func status(_ s: String) {
        if ui.status != s {
            ui.status = s
            log("SealerRelay", s)
        }
    }
    private func showError(_ m: String) { ui.error = m }
}

/// Anexos decifrados em memoria (imagens e voz), ate ~24 MB; os mais antigos saem primeiro.
final class AttachmentCache: @unchecked Sendable {
    private let lock = NSLock()
    private var items: [(key: String, data: Data)] = []
    private var total = 0
    private let max = 24 * 1024 * 1024

    func get(_ cid: String, _ mid: String) -> Data? {
        lock.lock(); defer { lock.unlock() }
        let k = cid + "/" + mid
        guard let i = items.firstIndex(where: { $0.key == k }) else { return nil }
        let it = items.remove(at: i)
        items.append(it)
        return it.data
    }

    func put(_ cid: String, _ mid: String, _ d: Data) {
        guard d.count <= max / 2 else { return }
        lock.lock(); defer { lock.unlock() }
        let k = cid + "/" + mid
        if let i = items.firstIndex(where: { $0.key == k }) { total -= items[i].data.count; items.remove(at: i) }
        items.append((k, d))
        total += d.count
        while total > max, !items.isEmpty { total -= items.removeFirst().data.count }
    }

    func clear() {
        lock.lock(); defer { lock.unlock() }
        items.removeAll()
        total = 0
    }
}
