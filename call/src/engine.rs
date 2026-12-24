//! O motor de uma chamada: liga o microfone ao relay das chamadas e o relay ao
//! altifalante.
//!
//!   push_capture(20 ms)  -> Opus -> cifra (MediaSession) -> fila -> rede
//!   rede -> decifra -> jitter buffer;  pull_playback(20 ms) -> jitter -> Opus/DRED/PLC
//!
//! A REDE corre numa thread propria (tokio, uma thread): entra na sala do relay com um
//! pedido Noise_N (`JoinTicket`: cada pedido e novo, com um numero a crescer; de 500 em 500 ms
//! ate a resposta, e a cada 10 s depois, que tambem serve para medir o tempo ate ao relay).
//! Um relay ainda por atualizar so conhece os pedidos sem numero: sem resposta ao primeiro, vai
//! tambem um desses, e o motor fica com o formato a que o relay responde. Envia e recebe os pacotes. Se o UDP
//! nao responder em 2 s, passa para a reserva `wss://<relay>/call` (feature `ws`).
//!
//! LIGACAO DIRETA (P2P, fase 5). Desligada por omissao: so o nucleo (`qt_ffi::call`) a
//! liga (`p2p_enable`), depois de atender, entre contactos mutuos que disseram OK na janela
//! de aviso. Sem isso o motor nunca recolhe enderecos nem envia nada a ninguem a nao ser ao
//! relay.
//!   * O MESMO socket UDP serve o relay e o caminho direto (dual IPv4/IPv6 quando o
//!     sistema deixa): a porta que o relay ve e a que o outro telemovel vai usar.
//!   * Enderecos: os da rede local (escolha da rota, sem enviar nada) e o IP publico
//!     visto pelo relay (`addr_request`). O nucleo envia-os ao outro lado dentro do ratchet.
//!   * A rede mudou a meio (Wi-Fi para 4G, outra rede Wi-Fi): os enderecos locais sao vistos de
//!     segundo a segundo. Quando mudam (ou a app diz que mudou de rede, `set_network`), recolhe
//!     outra vez os meus enderecos, o nucleo anuncia-os (`p2p_local_candidates` passa a dar a
//!     lista nova) e sonda de novo os do outro lado. Entretanto o audio vai tambem pelo relay.
//!   * Com os enderecos do outro lado: sondas autenticadas (`PathKeys`) a cada 200 ms
//!     durante 10 s. A primeira resposta valida escolhe o caminho; o audio passa a ir
//!     direto (no primeiro segundo ainda vai tambem pelo relay).
//!   * Caminho em uso: uma sonda a cada 100 ms. Cada pacote sai pelos DOIS caminhos
//!     (direto + relay), sem silencio enquanto se decide, quando:
//!       - falta resposta as sondas ha mais de 250 ms (o MEU sentido falhou), ou
//!       - o audio do outro lado vinha pelo direto e parou ha mais de 150 ms (50 pacotes/s:
//!         a falta deles ve-se antes das sondas; quase sempre os dois sentidos caem juntos).
//!   * O audio recebido NAO conta como "o direto esta vivo": so prova o sentido dele para
//!     mim. Se so o meu sentido falhar, sao as sondas que o apanham.
//!   * Volta a so direto quando as respostas regressam e ficam boas 1 s (2 s se o caminho
//!     tinha morrido). Sem resposta em 3 s: so relay, e uma sonda por segundo para voltar.
//!     O relay nunca deixa a sala (os pedidos de entrada a cada 10 s mantem-na aberta).
//!   * A rececao aceita os dois caminhos ao mesmo tempo: o contador e a janela
//!     anti-repeticao sao os mesmos, e a copia repetida e descartada (`duplicates`).
//!   * Audio vindo de fora do relay so e aceite de enderecos que ja mandaram uma sonda
//!     valida (nada de decifrar pacotes de qualquer um).
//!
//! VIDEO (fase 5a, `crate::video`). So pela LIGACAO DIRETA (desde a 0.9.53): nunca sai nada
//! de video para o relay (nem imagens, nem relatorios, nem pedidos de imagem completa). Na
//! duplicacao (direto e relay ao mesmo tempo) o video vai so pelo direto. Sem caminho direto
//! o video fica em pausa (`Pause::NoDirect`) e a voz continua pelo relay; volta sozinho com
//! o direto. O nucleo diz quando se pode enviar (camara ligada E o outro aceitou:
//! `video_set_sending`) e quando se aceita receber (`video_set_receiving`); sem isso nada sai
//! nem se processa. As imagens ja codificadas (H.264, da app) sao partidas em pacotes de ate
//! 1225 bytes e passam por um ritmador (5 ms) ao debito que o controlo de debito decide; o
//! audio nunca espera por ele. Quem recebe remonta as imagens, espera pelos pedacos atrasados,
//! mostra cada imagem quando o audio que esta a tocar chega ao momento em que foi captada,
//! pede uma imagem completa quando perde uma, e manda um relatorio a cada 250 ms (perdas,
//! atraso de fila, perdas no AUDIO, rede).
//!
//! As chaves nunca saem daqui: o nucleo entrega a `MediaSession` (fase 1) e o `JoinTicket`
//! com que se fazem os pedidos de entrada.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use qt_core::call::{
    join_payload, numbered_join_payload, parse_join_ok, MediaSession, Role, RoomKeys, VideoSession, JOIN_KIND, JOIN_OK_KIND, JOIN_OK_LEN,
    JOIN_PROLOGUE,
};
use tokio::sync::{mpsc, oneshot};

use crate::codec::{Decoder, Encoder, EncoderConfig, FRAME_SAMPLES, MAX_OPUS_BYTES};
use crate::jitter::{DelayMeter, JitterBuffer, JitterStats, Slot};
use crate::video::{fragment, RateController, VideoReceiver, VideoRecvStats, DEFAULT_MAX_HEIGHT, MAX_FRAME_BYTES};
pub use crate::video::{Net, Pause, ReceivedFrame, VideoParams};

/// Se o UDP nao der resposta em tanto tempo, tenta a reserva por WebSocket.
const UDP_GIVE_UP: Duration = Duration::from_secs(2);
const JOIN_RETRY: Duration = Duration::from_millis(500);
const WS_RETRY: Duration = Duration::from_secs(5);
const JOIN_KEEPALIVE: Duration = Duration::from_secs(10);
/// Ja na sala e sem resposta a um pedido: repete depressa ate tantas vezes, depois volta aos 10 s.
const JOIN_QUICK_RETRIES: u32 = 4;

/// Maximo de enderecos de cada lado (os meus e os do outro).
pub const MAX_CANDIDATES: usize = 8;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("codec: {0}")]
    Codec(#[from] crate::codec::CodecError),
    #[error("cifra do pacote falhou")]
    Seal,
    #[error("nao foi possivel arrancar a thread da rede")]
    Thread,
    #[error("chave do relay invalida")]
    RelayKey,
}

/// Onde esta o relay das chamadas.
#[derive(Debug, Clone)]
pub struct RelayTarget {
    /// "relay.sealerapp.com:443"
    pub udp: String,
    /// "wss://relay.sealerapp.com/call" (reserva quando o UDP esta bloqueado).
    pub ws_url: Option<String>,
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    pub relay: RelayTarget,
    pub encoder: EncoderConfig,
    /// Usar logo a reserva por WebSocket (testes e redes conhecidas por bloquear UDP).
    pub force_ws: bool,
    /// So para testes e para a ferramenta do PC: deita fora esta % dos pacotes recebidos.
    pub simulated_loss_percent: u32,
    /// So para testes: aceita enderecos 127.0.0.1 / ::1 na ligacao direta.
    pub p2p_allow_loopback: bool,
    /// So para testes: deita fora esta % do audio recebido pelo caminho direto (as sondas passam).
    pub simulated_direct_loss_percent: u32,
    /// So para testes: com caminho direto, envia sempre tambem pelo relay (so o audio: o video
    /// nunca vai pelo relay).
    pub test_both_paths: bool,
}

impl EngineConfig {
    pub fn new(relay: RelayTarget) -> Self {
        EngineConfig {
            relay,
            encoder: EncoderConfig::default(),
            force_ws: false,
            simulated_loss_percent: 0,
            p2p_allow_loopback: false,
            simulated_direct_loss_percent: 0,
            test_both_paths: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Transport {
    #[default]
    Connecting,
    Udp,
    WebSocket,
}

#[derive(Debug, Clone, Default)]
pub struct EngineStats {
    pub transport: Transport,
    pub joined: bool,
    /// O outro telemovel ja esta na sala.
    pub peer_present: bool,
    /// Ida e volta ate ao relay (pedido de entrada -> resposta), em ms.
    pub relay_rtt_ms: Option<u32>,
    /// O audio que envio vai agora direto ao outro telemovel.
    pub direct: bool,
    /// ... e tambem pelo relay (o caminho direto falhou respostas ha pouco: ainda a decidir).
    pub both_paths: bool,
    /// Pacotes de audio recebidos pelo caminho direto.
    pub received_direct: u64,
    /// Copias repetidas descartadas (o mesmo pacote pelos dois caminhos). Nao contam como
    /// recebidas, perdidas nem atrasadas: nem chegam ao jitter buffer.
    pub duplicates: u64,
    /// Sondas do caminho direto enviadas (para ver o gasto: 5/s com o caminho em uso, 1/s
    /// com ele em baixo).
    pub probes_sent: u64,
    pub sent: u64,
    /// Media de bytes Opus por frame enviado.
    pub avg_opus_bytes: u32,
    pub received: u64,
    pub invalid: u64,
    pub simulated_drops: u64,
    /// Frames reconstruidos pelo DRED e preenchidos pelo PLC.
    pub dred_frames: u64,
    pub plc_frames: u64,
    pub jitter: JitterStats,
}

/// Video desta chamada: contas de quem envia e de quem recebe.
#[derive(Debug, Clone, Default)]
pub struct VideoStats {
    pub sent_frames: u64,
    pub sent_packets: u64,
    pub sent_bytes: u64,
    /// Imagens deitadas fora antes de sair (fila acima de ~0,4 s: a rede nao da).
    pub dropped_frames: u64,
    pub queued_bytes: u64,
    pub recv: VideoRecvStats,
    /// Copias repetidas descartadas (o mesmo pacote pelos dois caminhos).
    pub duplicates: u64,
    pub invalid: u64,
    pub keyframe_requests_received: u64,
    /// Perda do meu video medida pelo outro lado (ultimo relatorio, em milesimas).
    pub peer_loss_permille: u32,
    /// Relatorios recebidos e, desses, os que diziam "nada esta a chegar".
    pub feedbacks: u64,
    pub stalls: u64,
}

struct VideoState {
    session: Option<VideoSession>,
    /// Camara ligada E o outro aceitou (decidido pelo nucleo).
    sending: bool,
    /// Aceitei o video do outro E ele tem a camara ligada.
    receiving: bool,
    next_frame_id: u32,
    /// Conteudos a espera do ritmador, AINDA POR CIFRAR: o contador so avanca com pacotes
    /// que saem (um pacote deitado fora da fila nao pode parecer perdido ao outro lado).
    queue: VecDeque<Vec<u8>>,
    /// Bytes que esses conteudos vao ocupar ja cifrados.
    queued_bytes: usize,
    /// Contadores dos pacotes enviados no ultimo ~2 s (para saber se nada esta a chegar).
    sent_log: VecDeque<(u64, Instant)>,
    rx: VideoReceiver,
    ctl: RateController,
    net: Net,
    /// O descodificador falhou: pedir ao outro lado uma imagem completa.
    want_remote_keyframe: bool,
    /// O maior video que este telemovel descodifica (vai para o outro lado a cada 2 s).
    decode_max_height: u16,
    caps_sent_at: Option<Instant>,
    stats: VideoStats,
}

/// Um pacote enviado ha mais disto ja devia aparecer no relatorio (intervalo de 250 ms e
/// ida e volta ate ~550 ms).
const STALL_AGE: Duration = Duration::from_millis(800);

impl VideoState {
    /// Nada esta a chegar: ha pacotes enviados ha mais de `STALL_AGE` acima do maior
    /// contador que o outro lado diz ter recebido.
    fn stalled(&self, highest: Option<u64>, now: Instant) -> bool {
        self.sent_log
            .iter()
            .any(|(c, t)| now.saturating_duration_since(*t) > STALL_AGE && highest.is_none_or(|h| *c > h))
    }

    /// Cifra um conteudo e regista o contador (so para pacotes que vao sair ja).
    fn seal_now(&mut self, body: &[u8], now: Instant) -> Option<Vec<u8>> {
        let p = self.session.as_mut()?.seal(body).ok()?;
        let counter = u64::from_be_bytes(p.get(9..17)?.try_into().ok()?);
        self.sent_log.push_back((counter, now));
        while self.sent_log.front().is_some_and(|(_, t)| now.saturating_duration_since(*t) > Duration::from_secs(2)) {
            self.sent_log.pop_front();
        }
        self.stats.sent_packets += 1;
        self.stats.sent_bytes += p.len() as u64;
        Some(p)
    }
}

/// Descodifica um frame (vazio: silencio). Devolve 1 se teve de usar o PLC.
fn decode_frame(decoder: &mut Decoder, f: &[u8], out: &mut [i16]) -> Result<u64, EngineError> {
    if f.is_empty() {
        out.fill(0);
        return Ok(0);
    }
    if decoder.decode(f, out).is_err() {
        decoder.conceal(out)?;
        return Ok(1);
    }
    Ok(0)
}

/// Silencio (pausa entre palavras): abaixo de ~-40 dBFS.
fn quiet(pcm: &[i16]) -> bool {
    let sum: i64 = pcm.iter().map(|&x| x as i64 * x as i64).sum();
    sum / pcm.len().max(1) as i64 <= 300 * 300
}

/// Linhas de tempo do audio, para sincronizar o video.
#[derive(Default)]
struct AvClock {
    /// Ultimo pacote de audio enviado: (quando, contador).
    send: Option<(Instant, u64)>,
    /// Contador do audio do outro lado que esta a tocar agora.
    play: Option<u64>,
}

struct Playback {
    jitter: JitterBuffer,
    /// Atraso a mais do audio que chega pela ligacao direta (para os relatorios do video).
    direct_delay: DelayMeter,
    decoder: Decoder,
    /// Pacote de onde veio o DRED ja lido (para nao o ler outra vez no mesmo buraco).
    dred_from: Option<u64>,
}

/// O que o nucleo decidiu sobre a ligacao direta (lido pela thread da rede a cada 100 ms).
#[derive(Default)]
struct P2pCtl {
    enabled: bool,
    /// Os meus enderecos, depois de `p2p_enable`. `None`: ainda a recolher. Muda se a rede mudar.
    local: Option<Vec<SocketAddr>>,
    /// Os enderecos do outro lado (vieram cifrados no ratchet). `None`: ainda nao chegaram.
    peer: Option<Vec<SocketAddr>>,
    /// Quantas listas do outro lado ja chegaram (a thread da rede ve se ha uma nova).
    peer_lists: u32,
    /// A app disse que mudou de rede: recolher outra vez os meus enderecos.
    network_changed: bool,
}

struct Shared {
    /// Chaves do audio: so existem depois de atender (antes disso ja se entra na sala).
    media: Mutex<Option<MediaSession>>,
    encoder: Mutex<Encoder>,
    playback: Mutex<Playback>,
    stats: Mutex<EngineStats>,
    opus_bytes: Mutex<u64>,
    p2p: Mutex<P2pCtl>,
    video: Mutex<VideoState>,
    /// Acorda quem espera por uma imagem (`video_pull`).
    video_cv: Condvar,
    clock: Mutex<AvClock>,
    epoch: Instant,
    /// So para testes: deita fora tudo o que chega pelo direto (sondas incluidas), sem deixar
    /// de enviar: o caminho falha so num sentido.
    test_drop_direct_rx: std::sync::atomic::AtomicBool,
    /// So para testes: o socket passa para este endereco local (o telemovel mudou de rede).
    test_new_ip: Mutex<Option<std::net::IpAddr>>,
    room: RoomKeys,
}

pub struct CallEngine {
    shared: Arc<Shared>,
    outbox: mpsc::Sender<Vec<u8>>,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

/// Faz os pedidos para entrar na sala de UM lado de uma chamada. O numero cresce a cada pedido,
/// tambem entre copias (`Clone`): tem de haver um so por chamada e por lado.
#[derive(Clone)]
pub struct JoinTicket {
    relay_public_key: Vec<u8>,
    role: Role,
    room: RoomKeys,
    last: Arc<AtomicU64>,
}

impl JoinTicket {
    pub fn new(relay_public_key: &[u8], role: Role, room: &RoomKeys) -> Result<Self, EngineError> {
        Self::numbered_from(relay_public_key, role, room, Arc::default())
    }

    /// Como `new`, a continuar a contagem de `last` (o ultimo numero usado neste lado da chamada).
    pub fn numbered_from(relay_public_key: &[u8], role: Role, room: &RoomKeys, last: Arc<AtomicU64>) -> Result<Self, EngineError> {
        if relay_public_key.len() != 32 {
            return Err(EngineError::RelayKey);
        }
        Ok(JoinTicket { relay_public_key: relay_public_key.to_vec(), role, room: room.clone(), last })
    }

    fn seal(&self, payload: &[u8]) -> Result<Vec<u8>, EngineError> {
        let msg = qt_transport::noise_n_seal(&self.relay_public_key, JOIN_PROLOGUE, payload).map_err(|_| EngineError::RelayKey)?;
        let mut p = Vec::with_capacity(1 + msg.len());
        p.push(JOIN_KIND);
        p.extend_from_slice(&msg);
        Ok(p)
    }

    /// Um pedido novo, com o numero seguinte.
    pub fn packet(&self) -> Result<Vec<u8>, EngineError> {
        let n = self.last.fetch_add(1, Relaxed) + 1;
        self.seal(&numbered_join_payload(self.role, &self.room, n)[..])
    }

    /// Um pedido sem numero, para os relays ainda por atualizar.
    pub fn old_packet(&self) -> Result<Vec<u8>, EngineError> {
        self.seal(&join_payload(self.role, &self.room)[..])
    }
}

/// A que formato de pedido de entrada responde este relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum JoinFormat {
    #[default]
    Unknown,
    Numbered,
    Old,
}

/// Escolhe o formato dos pedidos de entrada pelas respostas do relay.
#[derive(Debug, Default)]
struct JoinPace {
    format: JoinFormat,
    /// Pedidos seguidos sem resposta.
    unanswered: u32,
    /// Desde a ultima resposta foi algum sem numero? E com numero?
    sent_old: bool,
    sent_numbered: bool,
    /// O relay respondeu, mas tinham ido pedidos dos dois formatos: falta saber a qual.
    ambiguous: bool,
}

impl JoinPace {
    /// Que pedidos enviar agora: (com numero, sem numero).
    fn next(&mut self) -> (bool, bool) {
        let both = match (self.format, self.unanswered) {
            // Respondeu quando foram os dois, e nao respondeu so ao que tem numero: e antigo.
            (JoinFormat::Unknown, n) if self.ambiguous && n >= 2 => {
                self.format = JoinFormat::Old;
                self.ambiguous = false;
                return self.sending(false, true);
            }
            (JoinFormat::Unknown, n) => n > 0 && !self.ambiguous,
            // Deixou de responder (outro relay, ou atualizado a meio): os dois outra vez.
            (_, n) if n >= 2 => {
                self.format = JoinFormat::Unknown;
                self.ambiguous = false;
                true
            }
            (JoinFormat::Old, _) => return self.sending(false, true),
            (JoinFormat::Numbered, _) => false,
        };
        self.sending(true, both)
    }

    fn sending(&mut self, numbered: bool, old: bool) -> (bool, bool) {
        self.unanswered = self.unanswered.saturating_add(1);
        self.sent_numbered |= numbered;
        self.sent_old |= old;
        (numbered, old)
    }

    /// Chegou uma resposta. (O aviso "o outro entrou" e igual: um engano corrige-se sozinho, porque
    /// o formato errado fica sem resposta.)
    fn answered(&mut self) {
        match (self.sent_numbered, self.sent_old) {
            (true, false) => (self.format, self.ambiguous) = (JoinFormat::Numbered, false),
            (false, true) => (self.format, self.ambiguous) = (JoinFormat::Old, false),
            (true, true) => self.ambiguous = self.format == JoinFormat::Unknown,
            (false, false) => return,
        }
        self.unanswered = 0;
        self.sent_numbered = false;
        self.sent_old = false;
    }

    /// Quanto esperar ate ao pedido seguinte.
    fn every(&self, joined: bool) -> Duration {
        if !joined || self.ambiguous || (1..=JOIN_QUICK_RETRIES).contains(&self.unanswered) {
            JOIN_RETRY
        } else {
            JOIN_KEEPALIVE
        }
    }
}

impl CallEngine {
    /// Arranca a chamada ja atendida: entra na sala e fica pronto para `push_capture` /
    /// `pull_playback`.
    pub fn start(cfg: EngineConfig, media: MediaSession, join: JoinTicket) -> Result<Self, EngineError> {
        let room = RoomKeys { room_id: media.room_id(), relay_key: media.relay_key() };
        let e = Self::start_pending(cfg, room, join)?;
        e.attach_media(media);
        Ok(e)
    }

    /// Entra ja na sala (pre-aquecimento: enquanto o telemovel toca), sem as chaves do
    /// audio. O audio comeca quando chegarem (`attach_media`, ao atender).
    pub fn start_pending(cfg: EngineConfig, room: RoomKeys, join: JoinTicket) -> Result<Self, EngineError> {
        let shared = Arc::new(Shared {
            media: Mutex::new(None),
            encoder: Mutex::new(Encoder::new(cfg.encoder)?),
            playback: Mutex::new(Playback { jitter: JitterBuffer::new(), direct_delay: DelayMeter::new(), decoder: Decoder::new()?, dred_from: None }),
            stats: Mutex::new(EngineStats::default()),
            opus_bytes: Mutex::new(0),
            p2p: Mutex::new(P2pCtl::default()),
            video: Mutex::new(VideoState {
                session: None,
                sending: false,
                receiving: false,
                next_frame_id: 0,
                queue: VecDeque::new(),
                queued_bytes: 0,
                sent_log: VecDeque::new(),
                rx: VideoReceiver::new(Instant::now()),
                ctl: RateController::new(),
                net: Net::Unknown,
                want_remote_keyframe: false,
                decode_max_height: DEFAULT_MAX_HEIGHT,
                caps_sent_at: None,
                stats: VideoStats::default(),
            }),
            video_cv: Condvar::new(),
            clock: Mutex::new(AvClock::default()),
            epoch: Instant::now(),
            test_drop_direct_rx: std::sync::atomic::AtomicBool::new(false),
            test_new_ip: Mutex::new(None),
            room,
        });
        let (outbox, rx) = mpsc::channel(64);
        let (stop, stop_rx) = oneshot::channel();
        let s = shared.clone();
        let thread = std::thread::Builder::new()
            .name("qt-call-net".into())
            .spawn(move || {
                let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
                rt.block_on(net::run(s, cfg, join, rx, stop_rx));
            })
            .map_err(|_| EngineError::Thread)?;
        Ok(CallEngine { shared, outbox, stop: Some(stop), thread: Some(thread) })
    }

    /// As chaves do audio (a chamada foi atendida).
    pub fn attach_media(&self, mut media: MediaSession) {
        // O video so sai uma vez de cada `MediaSession`.
        if let (Ok(mut v), Some(video)) = (self.shared.video.lock(), media.video()) {
            v.session = Some(video);
        }
        if let Ok(mut m) = self.shared.media.lock() {
            *m = Some(media);
        }
    }

    /// Ja ha chaves do audio (a chamada foi atendida)?
    pub fn has_media(&self) -> bool {
        self.shared.media.lock().map(|m| m.is_some()).unwrap_or(false)
    }

    /// LIGACAO DIRETA: comecar a recolher os meus enderecos. So o nucleo chama isto (ver
    /// o inicio do ficheiro); sem chaves do audio (antes de atender) nao faz nada.
    pub fn p2p_enable(&self) {
        if !self.has_media() {
            return;
        }
        if let Ok(mut p) = self.shared.p2p.lock() {
            p.enabled = true;
        }
    }

    /// Desliga a ligacao direta ate ao fim da chamada (o audio volta ao relay).
    pub fn p2p_disable(&self) {
        if let Ok(mut p) = self.shared.p2p.lock() {
            // A contagem das listas fica: a thread da rede compara-a com a que ja leu.
            *p = P2pCtl { peer_lists: p.peer_lists, ..P2pCtl::default() };
        }
    }

    /// So para testes: o caminho direto deixa de funcionar no sentido de quem chega a este
    /// motor (tudo o que chega pelo direto e deitado fora; o envio continua).
    pub fn test_drop_direct_rx(&self, on: bool) {
        self.shared.test_drop_direct_rx.store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// So para testes: o telemovel mudou de rede (o socket passa para outro endereco local; o
    /// antigo fecha).
    pub fn test_change_address(&self, ip: std::net::IpAddr) {
        if let Ok(mut t) = self.shared.test_new_ip.lock() {
            *t = Some(ip);
        }
    }

    /// Os meus enderecos, para o nucleo os enviar ao outro lado. `None`: ainda a recolher
    /// (ou ligacao direta desligada). Pode ser uma lista vazia (sem UDP). Se a rede mudar a meio
    /// da chamada, a lista passa a ser outra: o nucleo envia-a de novo.
    pub fn p2p_local_candidates(&self) -> Option<Vec<SocketAddr>> {
        self.shared.p2p.lock().ok().and_then(|p| if p.enabled { p.local.clone() } else { None })
    }

    /// Os enderecos do outro lado (o nucleo ja os decifrou e validou). So com a ligacao direta
    /// ligada. Uma lista nova (a rede dele mudou) substitui a anterior.
    pub fn p2p_set_peer(&self, peer: Vec<SocketAddr>) {
        if let Ok(mut p) = self.shared.p2p.lock() {
            let peer: Vec<SocketAddr> = peer.into_iter().take(MAX_CANDIDATES).collect();
            if p.enabled && p.peer.as_ref() != Some(&peer) {
                p.peer = Some(peer);
                p.peer_lists += 1;
            }
        }
    }

    /// 20 ms do microfone (960 amostras, 48 kHz, mono). Codifica, cifra e envia.
    pub fn push_capture(&self, pcm: &[i16]) -> Result<(), EngineError> {
        if !self.has_media() {
            return Ok(());
        }
        let mut buf = [0u8; MAX_OPUS_BYTES];
        let n = self.shared.encoder.lock().map_err(|_| EngineError::Seal)?.encode(pcm, &mut buf)?;
        let packet = match self.shared.media.lock().map_err(|_| EngineError::Seal)?.as_mut() {
            Some(m) => m.seal(&buf[..n]).map_err(|_| EngineError::Seal)?,
            None => return Ok(()),
        };
        // Linha de tempo do audio (o video e marcado nela).
        if let (Ok(mut c), Some(counter)) = (self.shared.clock.lock(), packet.get(9..17).and_then(|b| b.try_into().ok())) {
            c.send = Some((Instant::now(), u64::from_be_bytes(counter)));
        }
        // Fila cheia (rede parada): o frame perde-se, como na rede.
        let _ = self.outbox.try_send(packet);
        if let (Ok(mut st), Ok(mut bytes)) = (self.shared.stats.lock(), self.shared.opus_bytes.lock()) {
            st.sent += 1;
            *bytes += n as u64;
            st.avg_opus_bytes = (*bytes / st.sent) as u32;
        }
        Ok(())
    }

    /// Os proximos 20 ms para o altifalante (960 amostras, 48 kHz, mono).
    pub fn pull_playback(&self, out: &mut [i16]) -> Result<(), EngineError> {
        if out.len() < FRAME_SAMPLES {
            return Err(crate::codec::CodecError::FrameSize.into());
        }
        let out = &mut out[..FRAME_SAMPLES];
        let Ok(mut pb) = self.shared.playback.lock() else {
            out.fill(0);
            return Ok(());
        };
        let pb = &mut *pb;
        let (mut dred, mut plc) = (0, 0);
        match pb.jitter.pop(Instant::now()) {
            Slot::Waiting => out.fill(0),
            Slot::Frame(f) => {
                plc += decode_frame(&mut pb.decoder, &f, out)?;
                // Atraso a mais e isto era silencio: salta-se ja (ja foi descodificado, o
                // descodificador continua certo e nao se ouve nada). No maximo um por pedido.
                if pb.jitter.drain_wanted() && quiet(out) {
                    if let Some(next) = pb.jitter.take_next() {
                        plc += decode_frame(&mut pb.decoder, &next, out)?;
                    }
                }
            }
            Slot::Lost { ahead_counter, ahead, frames_back } => {
                if pb.dred_from != Some(ahead_counter) {
                    pb.decoder.parse_dred(&ahead, frames_back);
                    pb.dred_from = Some(ahead_counter);
                }
                if pb.decoder.decode_dred(frames_back, out)? {
                    dred += 1;
                } else {
                    plc += 1;
                }
            }
            Slot::Conceal => {
                pb.decoder.conceal(out)?;
                plc += 1;
            }
        }
        let jitter = pb.jitter.stats();
        let playing = pb.jitter.playing();
        if let Ok(mut c) = self.shared.clock.lock() {
            c.play = playing;
        }
        if let Ok(mut st) = self.shared.stats.lock() {
            st.dred_frames += dred;
            st.plc_frames += plc;
            st.jitter = jitter;
        }
        Ok(())
    }

    pub fn stats(&self) -> EngineStats {
        self.shared.stats.lock().map(|s| s.clone()).unwrap_or_default()
    }

    // ------------------------------------------------------------------ video

    /// O nucleo: camara ligada E o outro aceitou ver (ou deixou de ser assim). So com isto
    /// sai video deste telemovel.
    pub fn video_set_sending(&self, on: bool) {
        let now = Instant::now();
        if let Ok(mut v) = self.shared.video.lock() {
            let on = on && v.session.is_some();
            v.sending = on;
            v.ctl.set_sending(on, now);
            if !on {
                v.queue.clear();
                v.queued_bytes = 0;
            }
        }
    }

    /// O nucleo: aceitei o video do outro E ele tem a camara ligada. Sem isto o video que
    /// chegue e deitado fora sem ser lido.
    pub fn video_set_receiving(&self, on: bool) {
        if let Ok(mut v) = self.shared.video.lock() {
            if on && !v.receiving {
                v.rx.reset(Instant::now());
            }
            v.receiving = on;
        }
        self.shared.video_cv.notify_all();
    }

    /// Rede deste telemovel (Wi-Fi ou dados moveis): muda o teto da ligacao direta.
    /// Uma mudanca a meio da chamada tambem obriga a recolher de novo os meus enderecos.
    pub fn set_network(&self, n: Net) {
        let mut changed = false;
        if let Ok(mut v) = self.shared.video.lock() {
            changed = v.net != n && v.net != Net::Unknown;
            v.net = n;
            v.ctl.set_local_net(n);
        }
        if let (true, Ok(mut p)) = (changed, self.shared.p2p.lock()) {
            p.network_changed = p.enabled;
        }
    }

    /// O maior video (altura) que este telemovel codifica com a camara atual e o maior que
    /// descodifica (a app diz, ao ligar a camara e ao comecar a receber). Sem isto: 1080p.
    pub fn video_set_limits(&self, encode_max_height: Option<u16>, decode_max_height: Option<u16>) {
        if let Ok(mut v) = self.shared.video.lock() {
            if let Some(h) = encode_max_height {
                v.ctl.set_local_max_height(h);
            }
            if let Some(h) = decode_max_height {
                v.decode_max_height = h;
                v.caps_sent_at = None;
            }
        }
    }

    /// O que o codificador deve fazer agora (a app pergunta a cada ~250 ms).
    pub fn video_params(&self) -> VideoParams {
        self.shared.video.lock().map(|v| v.ctl.params()).unwrap_or_else(|_| RateController::new().params())
    }

    /// O descodificador falhou: pede ao outro lado uma imagem completa.
    pub fn video_request_keyframe(&self) {
        if let Ok(mut v) = self.shared.video.lock() {
            v.want_remote_keyframe = true;
        }
    }

    /// Uma imagem H.264 ja codificada (com SPS/PPS antes das imagens completas). `rotation`:
    /// quartos de volta para a mostrar direita; `age_ms`: ha quanto tempo foi captada.
    /// `false`: nao saiu (sem autorizacao, em pausa, demasiado grande ou fila cheia).
    pub fn video_push(&self, frame: &[u8], keyframe: bool, rotation: u8, age_ms: u32) -> bool {
        let now = Instant::now();
        if frame.is_empty() || frame.len() > MAX_FRAME_BYTES {
            return false;
        }
        let captured = now.checked_sub(Duration::from_millis(age_ms.min(1_000) as u64)).unwrap_or(now);
        let ts = match self.shared.clock.lock().ok().and_then(|c| c.send) {
            Some((t, counter)) => counter as i64 * 20 + (captured.duration_since(t).as_millis() as i64 - t.duration_since(captured).as_millis() as i64),
            None => captured.duration_since(self.shared.epoch).as_millis() as i64,
        }
        .clamp(0, u32::MAX as i64) as u32;
        let Ok(mut v) = self.shared.video.lock() else { return false };
        let p = v.ctl.params();
        if !p.send || !v.sending || v.session.is_none() {
            return false;
        }
        // Fila acima de ~0,4 s ao debito atual: a rede nao da. Deita fora o que esta na fila
        // e, se esta imagem nao for completa, tambem esta (o outro lado ia precisar de uma
        // completa de qualquer forma): pede-se uma ao codificador.
        let max_backlog = ((p.bitrate_bps as usize / 8) * 2 / 5).max(64 * 1024);
        if v.queued_bytes > max_backlog {
            v.queue.clear();
            v.queued_bytes = 0;
            v.stats.dropped_frames += 1;
            if !keyframe {
                v.ctl.request_keyframe();
                return false;
            }
        }
        let id = v.next_frame_id;
        v.next_frame_id = v.next_frame_id.wrapping_add(1);
        for body in fragment(id, keyframe, rotation, ts, frame) {
            v.queued_bytes += qt_core::call::video_packet_len(body.len());
            v.queue.push_back(body);
        }
        v.stats.sent_frames += 1;
        true
    }

    /// A proxima imagem do outro lado para descodificar, quando for a hora dela (sincronizada
    /// com o audio). Espera ate `timeout`. A app chama isto numa thread propria.
    pub fn video_pull(&self, timeout: Duration) -> Option<ReceivedFrame> {
        let deadline = Instant::now() + timeout;
        let mut v = self.shared.video.lock().ok()?;
        loop {
            let now = Instant::now();
            if v.receiving {
                let audio_ts = self.shared.clock.lock().ok().and_then(|c| c.play).map(|c| (c * 20).min(u32::MAX as u64) as u32);
                if let Some(f) = v.rx.pop(now, audio_ts) {
                    return Some(f);
                }
            }
            if now >= deadline {
                return None;
            }
            let wait = (deadline - now).min(Duration::from_millis(10));
            v = self.shared.video_cv.wait_timeout(v, wait).ok()?.0;
        }
    }

    pub fn video_stats(&self) -> VideoStats {
        self.shared
            .video
            .lock()
            .map(|v| {
                let mut s = v.stats.clone();
                s.recv = v.rx.stats.clone();
                s.queued_bytes = v.queued_bytes as u64;
                s
            })
            .unwrap_or_default()
    }

    /// Desliga: para a rede e espera pela thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for CallEngine {
    fn drop(&mut self) {
        self.shutdown();
    }
}

mod net {
    use super::*;
    use std::collections::VecDeque;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use tokio::net::UdpSocket;

    use qt_core::call::{
        addr_request, is_probe, is_video, parse_addr_ok, CallError, PathKeys, Probe, ADDR_OK_KIND, ADDR_OK_LEN,
        RELAY_VIDEO_KIND, RELAY_VIDEO_LEN,
    };
    use crate::video::{encode_caps, encode_feedback, encode_keyframe_request, parse_body, Body};

    /// A capacidade do descodificador vai para o outro lado a cada tanto (UDP: pode perder-se).
    const CAPS_EVERY: Duration = Duration::from_secs(2);

    #[cfg(feature = "ws")]
    type WsOpt = Option<ws::Sink>;
    #[cfg(not(feature = "ws"))]
    type WsOpt = ();

    /// Ritmador do video: de 5 em 5 ms.
    const PACE_EVERY: Duration = Duration::from_millis(5);

    /// De quanto em quanto tempo se ve se os enderecos locais mudaram (so escolhe a rota: nao sai
    /// nenhum pacote), e o tempo minimo entre duas recolhas.
    const WATCH_EVERY: Duration = Duration::from_secs(1);
    const REGATHER_MIN: Duration = Duration::from_secs(3);
    /// Recolha dos meus enderecos: ate tanto tempo pelo IP publico visto pelo relay.
    const GATHER_TIMEOUT: Duration = Duration::from_millis(1500);
    const ADDR_RETRY: Duration = Duration::from_millis(400);
    const ADDR_TRIES: u32 = 4;
    /// Sondas a todos os enderecos do outro lado: de 200 em 200 ms durante 10 s.
    const PROBE_EVERY: Duration = Duration::from_millis(200);
    const PROBE_WINDOW: Duration = Duration::from_secs(10);
    /// Recebi uma sonda do outro lado e ainda nunca houve caminho: sondo mais um pouco...
    const PROBE_EXTEND: Duration = Duration::from_secs(3);
    /// ... mas a procura inicial (200 ms a todos os enderecos) nunca passa disto.
    const MAX_DISCOVERY: Duration = Duration::from_secs(30);
    /// Caminho em uso: uma sonda a cada 100 ms (cada resposta mostra que o MEU sentido esta vivo).
    const PATH_PROBE_EVERY: Duration = Duration::from_millis(100);
    /// Caminho morto: uma sonda por segundo, para voltar quando der.
    const DEAD_PROBE_EVERY: Duration = Duration::from_secs(1);
    /// Sem resposta ha mais disto: o audio sai pelos dois caminhos (direto + relay).
    const SUSPECT_AFTER: Duration = Duration::from_millis(250);
    /// O audio do outro lado vinha pelo direto (50 pacotes/s) e parou ha mais disto: tambem
    /// pelos dois. Depois de `RX_GAP_MAX` sem nada ja nao conta (o outro lado passou ao relay
    /// de proposito; as sondas decidem).
    const RX_GAP: Duration = Duration::from_millis(150);
    const RX_GAP_MAX: Duration = Duration::from_secs(1);
    /// Depois de uma falha (ou de um caminho novo), continua pelos dois mais este tempo...
    const DUP_HOLD: Duration = Duration::from_secs(1);
    /// ... ou este, se o caminho tinha morrido.
    const RECOVER_HOLD: Duration = Duration::from_secs(2);
    /// Sem resposta em 3 s: o caminho morreu, so relay.
    const PATH_TIMEOUT: Duration = Duration::from_secs(3);
    /// Sondas que ficam a espera de resposta (txid), e por quanto tempo.
    const PENDING_MAX: usize = 256;
    const PENDING_TTL: Duration = Duration::from_secs(5);
    /// O relogio da rede bate a cada 100 ms: uma sonda marcada para uns microssegundos depois
    /// de um tique sai nesse tique (senao saia so no seguinte, um intervalo inteiro mais tarde).
    const TICK_SLACK: Duration = Duration::from_millis(50);
    /// Sondas recebidas por segundo (cada uma custa um HMAC): o resto deita-se fora.
    const PROBES_PER_SEC: u32 = 200;
    /// Para escolher a rota (e o endereco local) sem enviar nada: enderecos de documentacao
    /// (RFC 5737 / RFC 3849), usados so quando o relay nao tem essa familia.
    const ROUTE_V4: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 443);
    const ROUTE_V6: SocketAddr = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)), 443);

    /// Pseudo-aleatorio barato para simular perdas e para os txid das sondas (as sondas sao
    /// autenticadas: o txid nao precisa de ser secreto).
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn percent(&mut self) -> u32 {
            (self.next() % 100) as u32
        }
    }

    enum Incoming {
        /// Do relay (UDP).
        Udp(Vec<u8>),
        /// De outro endereco (o outro telemovel, ou lixo).
        Direct(Vec<u8>, SocketAddr),
        #[cfg_attr(not(feature = "ws"), allow(dead_code))]
        Ws(Vec<u8>),
        #[cfg_attr(not(feature = "ws"), allow(dead_code))]
        WsClosed,
    }

    struct State {
        joined_udp: bool,
        joined_ws: bool,
        last_join: Option<Instant>,
        pace: JoinPace,
        /// Quando tentar (outra vez) a reserva por WebSocket.
        ws_next_try: Instant,
    }

    /// O socket UDP: o mesmo para o relay e para o caminho direto.
    struct Udp {
        sock: Arc<UdpSocket>,
        /// Endereco do relay (forma canonica: IPv4 como IPv4).
        relay: SocketAddr,
        /// Socket IPv6 que tambem fala IPv4 (`::ffff:a.b.c.d`).
        dual: bool,
        /// Socket so IPv6 (quando nao e dual).
        v6: bool,
    }

    impl Udp {
        fn can_reach(&self, a: &SocketAddr) -> bool {
            self.dual || a.is_ipv6() == self.v6
        }
        fn wire(&self, a: SocketAddr) -> SocketAddr {
            match a.ip() {
                IpAddr::V4(v4) if self.dual => SocketAddr::new(IpAddr::V6(v4.to_ipv6_mapped()), a.port()),
                _ => a,
            }
        }
        /// Os enderecos deste telemovel na rede local (sem enviar nada).
        fn local_addresses(&self, allow_loopback: bool) -> Vec<SocketAddr> {
            let Ok(bound) = self.sock.local_addr() else { return Vec::new() };
            let ips = if bound.ip().is_unspecified() {
                let mut dsts = Vec::new();
                if self.dual || !self.v6 {
                    dsts.push(if self.relay.is_ipv4() { self.relay } else { ROUTE_V4 });
                }
                if self.dual || self.v6 {
                    dsts.push(if self.relay.is_ipv6() { self.relay } else { ROUTE_V6 });
                }
                dsts.into_iter().filter_map(local_ip_towards).collect()
            } else {
                vec![bound.ip()]
            };
            ips.into_iter()
                .map(|ip| canon(SocketAddr::new(ip, bound.port())))
                .filter(|a| a.port() != 0 && usable(a.ip(), allow_loopback))
                .collect()
        }
        async fn send(&self, data: &[u8], to: SocketAddr) {
            let _ = self.sock.send_to(data, self.wire(to)).await;
        }
    }

    pub(super) fn canon(a: SocketAddr) -> SocketAddr {
        SocketAddr::new(a.ip().to_canonical(), a.port())
    }

    /// Endereco que vale a pena dar ao outro lado / sondar (nada de loopback, link-local,
    /// multicast ou documentacao).
    pub(super) fn usable(ip: IpAddr, allow_loopback: bool) -> bool {
        if ip.is_loopback() {
            return allow_loopback;
        }
        match ip.to_canonical() {
            IpAddr::V4(a) => !(a.is_unspecified() || a.is_link_local() || a.is_broadcast() || a.is_multicast() || a.is_documentation()),
            IpAddr::V6(a) => {
                let s = a.segments();
                !(a.is_unspecified() || a.is_multicast() || (s[0] & 0xffc0) == 0xfe80 || (s[0] == 0x2001 && s[1] == 0x0db8))
            }
        }
    }

    /// Endereco local que o sistema usaria para chegar a `dst`. `connect` num socket UDP
    /// so escolhe a rota: nao sai nenhum pacote.
    fn local_ip_towards(dst: SocketAddr) -> Option<IpAddr> {
        let bind: SocketAddr = if dst.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
        let s = std::net::UdpSocket::bind(bind).ok()?;
        s.connect(dst).ok()?;
        Some(s.local_addr().ok()?.ip())
    }

    /// Por onde sai cada pacote de audio.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Route {
        Relay,
        Direct,
        /// Direto E relay (o outro lado descarta a copia).
        Both,
    }

    struct Gather {
        started: Instant,
        host: Vec<SocketAddr>,
        srflx: Option<SocketAddr>,
        txid: u64,
        next_req: Instant,
        tries: u32,
        done: bool,
    }

    /// A ligacao direta, do lado da thread da rede.
    #[derive(Default)]
    struct Direct {
        enabled: bool,
        keys: Option<PathKeys>,
        gather: Option<Gather>,
        /// Proxima vez que se olha para os enderecos locais, e quantas vezes seguidas estavam
        /// diferentes (so conta a segunda: a meio de uma mudanca as rotas andam a saltar).
        next_watch: Option<Instant>,
        differs: u32,
        /// Listas do outro lado ja lidas.
        peer_lists: u32,
        /// Enderecos do outro lado a sondar (os que vieram no ratchet e os de onde chegaram sondas).
        targets: Vec<SocketAddr>,
        /// Enderecos de onde ja chegou uma sonda valida: so deles se aceita audio direto.
        trusted: Vec<SocketAddr>,
        pending: VecDeque<(u64, Instant)>,
        path: Option<SocketAddr>,
        last_ack: Option<Instant>,
        /// Ultimo pacote de audio valido que chegou pelo direto.
        last_rx: Option<Instant>,
        probe_until: Option<Instant>,
        /// Limite da procura inicial (`MAX_DISCOVERY` depois de chegarem os enderecos).
        discovery_until: Option<Instant>,
        /// De onde veio a ultima sonda do outro lado (com o caminho em baixo, tambem se sonda la).
        last_ping_from: Option<SocketAddr>,
        next_probe: Option<Instant>,
        next_keepalive: Option<Instant>,
        /// Ate quando o audio sai tambem pelo relay depois de uma falha.
        dup_until: Option<Instant>,
        budget: (Option<Instant>, u32),
    }

    impl Direct {
        /// A rede deste telemovel mudou desde a ultima recolha? `told`: a app disse que sim.
        fn network_changed(&mut self, told: bool, now: Instant, addresses: impl FnOnce() -> Vec<SocketAddr>) -> bool {
            let Some(g) = self.gather.as_ref() else { return false };
            if told {
                self.differs = 0;
                return true;
            }
            if !g.done || self.next_watch.is_some_and(|t| now < t) {
                return false;
            }
            self.next_watch = Some(now + WATCH_EVERY);
            let seen = addresses();
            // Sem rede nenhuma: espera por ela.
            if seen.is_empty() || (seen.len() == g.host.len() && seen.iter().all(|a| g.host.contains(a))) {
                self.differs = 0;
                return false;
            }
            self.differs += 1;
            if self.differs < 2 {
                return false;
            }
            self.differs = 0;
            true
        }
        fn alive(&self, now: Instant) -> bool {
            self.path.is_some() && self.last_ack.is_some_and(|t| now.duration_since(t) < PATH_TIMEOUT)
        }
        /// Por onde sai o proximo pacote (ver o inicio do ficheiro).
        fn route(&mut self, now: Instant) -> Route {
            let (Some(_), Some(t)) = (self.path, self.last_ack) else { return Route::Relay };
            let age = now.duration_since(t);
            if age >= PATH_TIMEOUT {
                return Route::Relay;
            }
            let rx_stopped = self.last_rx.is_some_and(|r| (RX_GAP..RX_GAP_MAX).contains(&now.duration_since(r)));
            if age > SUSPECT_AFTER || rx_stopped {
                let hold = now + DUP_HOLD;
                self.dup_until = Some(self.dup_until.map_or(hold, |u| u.max(hold)));
                return Route::Both;
            }
            if self.dup_until.is_some_and(|u| now < u) {
                Route::Both
            } else {
                Route::Direct
            }
        }
        fn trust(&mut self, a: SocketAddr) {
            if !self.trusted.contains(&a) {
                if self.trusted.len() >= 2 * MAX_CANDIDATES {
                    self.trusted.remove(0);
                }
                self.trusted.push(a);
            }
        }
        fn add_target(&mut self, a: SocketAddr) -> bool {
            if self.targets.contains(&a) || self.targets.len() >= 2 * MAX_CANDIDATES {
                return false;
            }
            self.targets.push(a);
            true
        }
        fn probe_allowed(&mut self, now: Instant) -> bool {
            let (start, n) = &mut self.budget;
            if start.is_none_or(|s| now.duration_since(s) >= Duration::from_secs(1)) {
                *start = Some(now);
                *n = 0;
            }
            *n += 1;
            *n <= PROBES_PER_SEC
        }
    }

    fn set_stats(shared: &Shared, f: impl FnOnce(&mut EngineStats)) {
        if let Ok(mut st) = shared.stats.lock() {
            f(&mut st);
        }
    }

    /// Por onde sai um pacote (audio ou video): direto, relay ou os dois.
    fn route_now(udp: &Option<Arc<Udp>>, cfg: &EngineConfig, d: &mut Direct, now: Instant) -> Route {
        match (udp.is_some(), d.route(now)) {
            (false, _) => Route::Relay,
            (true, Route::Direct) if cfg.test_both_paths => Route::Both,
            (true, r) => r,
        }
    }

    /// Por onde sai o VIDEO: so pelo direto (`Both` passa a `Direct`). Sem direto fica a espera
    /// (`None`: nem se cifra, e o controlo de debito pausa).
    fn video_route(route: Route) -> Option<Route> {
        match route {
            Route::Direct | Route::Both => Some(Route::Direct),
            Route::Relay => None,
        }
    }

    /// Envia um pacote pelo caminho `route`. Sem estar na sala, o relay deitava fora: nem se envia.
    #[cfg_attr(not(feature = "ws"), allow(unused_variables))]
    async fn send_out(udp: &Option<Arc<Udp>>, ws: &mut WsOpt, st: &State, d: &Direct, route: Route, packet: Vec<u8>) {
        if let (Some(u), Some(p), Route::Direct | Route::Both) = (udp, d.path, route) {
            u.send(&packet, p).await;
        }
        if route != Route::Direct {
            if let (Some(u), true) = (udp, st.joined_udp) {
                u.send(&packet, u.relay).await;
            } else if st.joined_ws {
                #[cfg(feature = "ws")]
                if let Some(w) = ws.as_mut() {
                    let _ = w.send(packet).await;
                }
            }
        }
    }

    /// Le o socket ate ele fechar (`Udp` largado: a tarefa para) e entrega tudo ao ciclo da rede.
    fn listen(u: &Udp, tx: mpsc::Sender<Incoming>) -> tokio::task::JoinHandle<()> {
        let (sock, relay) = (u.sock.clone(), u.relay);
        tokio::spawn(async move {
            let mut buf = vec![0u8; 2048];
            loop {
                match sock.recv_from(&mut buf).await {
                    Ok((n, from)) => {
                        let from = canon(from);
                        let msg = if from == relay { Incoming::Udp(buf[..n].to_vec()) } else { Incoming::Direct(buf[..n].to_vec(), from) };
                        if tx.send(msg).await.is_err() {
                            break;
                        }
                    }
                    // Ex.: "porta inalcancavel" enquanto o relay reinicia. Continua a ouvir.
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        })
    }

    /// Pede a entrada na sala pelos caminhos que ainda servem. Cada pedido e novo.
    #[cfg_attr(not(feature = "ws"), allow(unused_variables))]
    async fn send_join(join: &JoinTicket, st: &mut State, udp: Option<&Udp>, ws: &mut WsOpt) {
        st.last_join = Some(Instant::now());
        let (numbered, old) = st.pace.next();
        let packets = || [numbered.then(|| join.packet()), old.then(|| join.old_packet())].into_iter().flatten().flatten();
        if let (Some(u), false) = (udp, st.joined_ws) {
            for p in packets() {
                u.send(&p, u.relay).await;
            }
        }
        #[cfg(feature = "ws")]
        if let (Some(w), false) = (ws.as_mut(), st.joined_udp) {
            for p in packets() {
                let _ = w.send(p).await;
            }
        }
    }

    pub(super) async fn run(
        shared: Arc<Shared>,
        cfg: EngineConfig,
        join: JoinTicket,
        mut outbox: mpsc::Receiver<Vec<u8>>,
        mut stop: oneshot::Receiver<()>,
    ) {
        let (in_tx, mut inbox) = mpsc::channel::<Incoming>(256);
        let mut udp: Option<Arc<Udp>> = if cfg.force_ws { None } else { open_udp(&cfg.relay.udp).await.map(Arc::new) };
        let mut listener = udp.as_deref().map(|u| listen(u, in_tx.clone()));
        #[cfg(feature = "ws")]
        let mut ws: WsOpt = None;
        #[cfg(not(feature = "ws"))]
        let mut ws: WsOpt = ();
        let mut pace = tokio::time::interval(PACE_EVERY);
        pace.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut pacer = Pacer { tokens: 0.0, at: Instant::now() };
        let mut audio_ref = (0u64, 0u64);
        let first_ws = if udp.is_none() { Instant::now() } else { Instant::now() + UDP_GIVE_UP };
        let mut st = State { joined_udp: false, joined_ws: false, last_join: None, pace: JoinPace::default(), ws_next_try: first_ws };
        let mut d = Direct::default();
        let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ seed | 1);
        let mut tick = tokio::time::interval(Duration::from_millis(100));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(msg) = inbox.recv() => {
                    let (data, via_ws) = match msg {
                        Incoming::Udp(x) => (x, false),
                        Incoming::Ws(x) => (x, true),
                        Incoming::Direct(data, from) => {
                            if let Some(u) = &udp {
                                on_direct(&shared, &cfg, u, &mut d, &mut rng, &data, from).await;
                            }
                            continue;
                        }
                        Incoming::WsClosed => {
                            #[cfg(feature = "ws")]
                            { ws = None; }
                            st.joined_ws = false;
                            continue;
                        }
                    };
                    // Resposta "o teu endereco e ..." (so pelo UDP).
                    if !via_ws && data.len() == ADDR_OK_LEN && data[0] == ADDR_OK_KIND {
                        if let (Some(g), Some((txid, addr))) = (d.gather.as_mut(), parse_addr_ok(&shared.room, &data)) {
                            if txid == g.txid && !g.done {
                                g.srflx = Some(addr);
                            }
                        }
                        continue;
                    }
                    on_packet(&shared, &cfg, &mut st, &mut rng, &data, via_ws);
                }
                Some(packet) = outbox.recv() => {
                    // Audio: sai logo, nunca espera pelo video.
                    let route = route_now(&udp, &cfg, &mut d, Instant::now());
                    send_out(&udp, &mut ws, &st, &d, route, packet).await;
                }
                _ = pace.tick() => {
                    let now = Instant::now();
                    let route = route_now(&udp, &cfg, &mut d, now);
                    // Sem caminho direto: o video espera (nem se cifra).
                    if let Some(vroute) = video_route(route) {
                        for p in pacer.take(&shared, now) {
                            send_out(&udp, &mut ws, &st, &d, vroute, p).await;
                        }
                    }
                }
                _ = tick.tick() => {
                    let joined = st.joined_udp || st.joined_ws;
                    if let Some(ip) = shared.test_new_ip.lock().ok().and_then(|mut t| t.take()) {
                        if let (Some(u), Ok(sock)) = (udp.as_ref(), UdpSocket::bind(SocketAddr::new(ip, 0)).await) {
                            let new = Udp { sock: Arc::new(sock), relay: u.relay, dual: false, v6: ip.is_ipv6() };
                            if let Some(l) = listener.replace(listen(&new, in_tx.clone())) {
                                l.abort();
                            }
                            udp = Some(Arc::new(new));
                        }
                    }
                    if st.last_join.is_none_or(|t| t.elapsed() >= st.pace.every(joined)) {
                        send_join(&join, &mut st, udp.as_deref(), &mut ws).await;
                    }
                    // Sem resposta por UDP: reserva por WebSocket (de novo a cada 5 s se falhar
                    // ou se a ligacao cair).
                    #[cfg(feature = "ws")]
                    if !joined && ws.is_none() && Instant::now() >= st.ws_next_try {
                        st.ws_next_try = Instant::now() + WS_RETRY;
                        if let Some(url) = &cfg.relay.ws_url {
                            if let Some(sink) = ws::connect(url, in_tx.clone()).await {
                                ws = Some(sink);
                                send_join(&join, &mut st, udp.as_deref(), &mut ws).await;
                            }
                        }
                    }
                    #[cfg(not(feature = "ws"))]
                    let _ = (st.ws_next_try, WS_RETRY);
                    p2p_tick(&shared, &cfg, udp.as_deref(), &mut st, &mut d, &mut rng).await;
                    let now = Instant::now();
                    let route = route_now(&udp, &cfg, &mut d, now);
                    // Relatorios e pedidos de imagem: so pelo direto, como as imagens.
                    let vroute = video_route(route);
                    for p in video_tick(&shared, vroute.is_some(), &mut audio_ref, now) {
                        if let Some(r) = vroute {
                            send_out(&udp, &mut ws, &st, &d, r, p).await;
                        }
                    }
                }
            }
        }
    }

    /// A cada 100 ms: o que o nucleo decidiu, recolha dos meus enderecos e sondas.
    async fn p2p_tick(shared: &Shared, cfg: &EngineConfig, udp: Option<&Udp>, st: &mut State, d: &mut Direct, rng: &mut Rng) {
        let (enabled, peer, lists, told) = match shared.p2p.lock() {
            Ok(mut p) => {
                let peer = if d.peer_lists == p.peer_lists { None } else { p.peer.clone() };
                (p.enabled, peer, p.peer_lists, std::mem::take(&mut p.network_changed))
            }
            Err(_) => return,
        };
        if !enabled {
            if d.enabled {
                // Desligada a meio (ex.: "sempre pelo relay"): esquece tudo, o audio volta ao relay.
                *d = Direct::default();
                set_stats(shared, |s| {
                    s.direct = false;
                    s.both_paths = false;
                });
            }
            return;
        }
        d.enabled = true;
        let Some(u) = udp else {
            // So WebSocket: nao ha caminho direto possivel.
            if let Ok(mut p) = shared.p2p.lock() {
                p.local.get_or_insert_with(Vec::new);
            }
            return;
        };
        if d.keys.is_none() {
            d.keys = shared.media.lock().ok().and_then(|m| m.as_ref().map(|m| m.path_keys()));
        }
        let now = Instant::now();

        // 1. Os meus enderecos: os locais (sem enviar nada) e o visto pelo relay. Se a rede mudou,
        // recolhe-os outra vez; ate la fica a lista anterior.
        if d.network_changed(told, now, || u.local_addresses(cfg.p2p_allow_loopback)) {
            d.gather = None;
            d.next_watch = Some(now + REGATHER_MIN);
            // O endereco no relay tambem mudou: pede ja a entrada, e o audio vai pelos dois.
            st.last_join = None;
            d.dup_until = Some(now + RECOVER_HOLD);
            // O outro lado pode so chegar ao meu endereco novo depois de eu lhe enviar algo.
            if !d.targets.is_empty() {
                d.discovery_until = Some(now + MAX_DISCOVERY);
                d.probe_until = Some(now + PROBE_WINDOW);
            }
        }
        if d.gather.is_none() {
            let host = u.local_addresses(cfg.p2p_allow_loopback);
            d.gather = Some(Gather { started: now, host, srflx: None, txid: rng.next(), next_req: now, tries: 0, done: false });
        }
        if let Some(g) = d.gather.as_mut().filter(|g| !g.done) {
            if g.srflx.is_none() && st.joined_udp && now >= g.next_req && g.tries < ADDR_TRIES {
                g.tries += 1;
                g.next_req = now + ADDR_RETRY;
                u.send(&addr_request(&shared.room, g.txid), u.relay).await;
            }
            if g.srflx.is_some() || now.duration_since(g.started) >= GATHER_TIMEOUT {
                g.done = true;
                let mut local: Vec<SocketAddr> = Vec::new();
                for a in g.srflx.iter().chain(g.host.iter()) {
                    if usable(a.ip(), cfg.p2p_allow_loopback) && !local.contains(a) && local.len() < MAX_CANDIDATES {
                        local.push(*a);
                    }
                }
                if let Ok(mut p) = shared.p2p.lock() {
                    if p.enabled {
                        p.local = Some(local);
                    }
                }
            }
        }

        // 2. Os enderecos do outro lado (outra lista: a rede dele mudou; fica tambem o caminho em
        // uso, ate deixar de responder).
        if let Some(peer) = peer {
            let first = d.peer_lists == 0;
            d.peer_lists = lists;
            if !first {
                d.targets = d.path.into_iter().collect();
                d.discovery_until = None;
            }
            for a in peer.into_iter().map(canon) {
                if a != u.relay && u.can_reach(&a) && usable(a.ip(), cfg.p2p_allow_loopback) {
                    d.add_target(a);
                }
            }
            let limit = *d.discovery_until.get_or_insert(now + MAX_DISCOVERY);
            if !d.targets.is_empty() && (d.path.is_none() || !first) {
                d.probe_until = Some((now + PROBE_WINDOW).min(limit));
            }
        }

        // 3. Sondas.
        let Some(keys) = d.keys.clone() else { return };
        while d.pending.front().is_some_and(|(_, t)| now.duration_since(*t) >= PENDING_TTL) {
            d.pending.pop_front();
        }
        let mut send_to: Vec<SocketAddr> = Vec::new();
        if d.probe_until.is_some_and(|t| now < t) && d.next_probe.is_none_or(|t| now + TICK_SLACK >= t) {
            d.next_probe = Some(now + PROBE_EVERY);
            send_to.extend(d.targets.iter().copied());
        }
        // O caminho em uso (pode nao estar nos `targets`: NAT que muda a porta). Em baixo:
        // so uma sonda por segundo (la e de onde o outro lado sondou por ultimo), ate responder.
        if let Some(p) = d.path {
            if d.next_keepalive.is_none_or(|t| now + TICK_SLACK >= t) {
                let alive = d.alive(now);
                d.next_keepalive = Some(now + if alive { PATH_PROBE_EVERY } else { DEAD_PROBE_EVERY });
                let extra = if alive { None } else { d.last_ping_from.filter(|a| *a != p) };
                for a in std::iter::once(p).chain(extra) {
                    if !send_to.contains(&a) {
                        send_to.push(a);
                    }
                }
            }
        }
        for a in send_to {
            let txid = rng.next();
            if d.pending.len() >= PENDING_MAX {
                d.pending.pop_front();
            }
            d.pending.push_back((txid, now));
            u.send(&keys.probe(Probe::Ping(txid)), a).await;
            set_stats(shared, |s| s.probes_sent += 1);
        }
        let route = d.route(now);
        set_stats(shared, |s| {
            s.direct = route != Route::Relay;
            s.both_paths = route == Route::Both;
        });
    }

    /// Pacote de fora do relay: sonda do outro lado, ou audio por um caminho ja provado.
    async fn on_direct(shared: &Shared, cfg: &EngineConfig, u: &Udp, d: &mut Direct, rng: &mut Rng, data: &[u8], from: SocketAddr) {
        if !d.enabled || shared.test_drop_direct_rx.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        if is_probe(data) {
            let Some(keys) = d.keys.clone() else { return };
            if !d.probe_allowed(now) {
                return;
            }
            match keys.parse(data) {
                Some(Probe::Ping(txid)) => {
                    u.send(&keys.probe(Probe::Ack(txid)), from).await;
                    d.trust(from);
                    // Endereco novo do outro lado (ex.: NAT que muda a porta): tambem se sonda.
                    if usable(from.ip(), cfg.p2p_allow_loopback) {
                        d.add_target(from);
                        d.last_ping_from = Some(from);
                    }
                    // Ainda a procurar o primeiro caminho: sonda mais um pouco (com limite). Com
                    // um caminho que caiu, fica a 1 sonda/s (bateria) ate ele responder.
                    if d.path.is_none() {
                        let limit = *d.discovery_until.get_or_insert(now + MAX_DISCOVERY);
                        let until = (now + PROBE_EXTEND).min(limit);
                        d.probe_until = Some(d.probe_until.map_or(until, |t| t.max(until)));
                    }
                }
                Some(Probe::Ack(txid)) => {
                    let Some(i) = d.pending.iter().position(|(t, _)| *t == txid) else { return };
                    d.pending.remove(i);
                    d.trust(from);
                    // Fica o primeiro caminho que responde; outro so se este morrer.
                    if d.path == Some(from) || !d.alive(now) {
                        let hold = match (d.path, d.alive(now)) {
                            // Caminho novo: ainda 1 s tambem pelo relay.
                            (None, _) => Some(DUP_HOLD),
                            // Tinha morrido e voltou: 2 s pelos dois antes de confiar.
                            (Some(_), false) => Some(RECOVER_HOLD),
                            _ => None,
                        };
                        if let Some(h) = hold {
                            let until = now + h;
                            d.dup_until = Some(d.dup_until.map_or(until, |u| u.max(until)));
                            // Respondeu: volta ja as sondas de 100 ms (estava a 1/s).
                            d.next_keepalive = Some(now + PATH_PROBE_EVERY);
                        }
                        d.path = Some(from);
                        d.last_ack = Some(now);
                        // Ja ha caminho: acabou a procura a todos os enderecos.
                        d.probe_until = None;
                        set_stats(shared, |s| s.direct = true);
                    }
                }
                None => {}
            }
            return;
        }
        if d.trusted.contains(&from) {
            if cfg.simulated_direct_loss_percent > 0 && rng.percent() < cfg.simulated_direct_loss_percent {
                set_stats(shared, |s| s.simulated_drops += 1);
                return;
            }
            if is_video(data) {
                on_video(shared, data, now);
                return;
            }
            if let Some(counter) = on_media(shared, cfg, rng, data) {
                d.last_rx = Some(now);
                set_stats(shared, |s| s.received_direct += 1);
                if let Ok(mut pb) = shared.playback.lock() {
                    pb.direct_delay.push(counter, now);
                }
            }
        }
    }

    /// Ritmador do video: deixa sair os pacotes ao debito pedido (com 30% de folga), para
    /// as imagens grandes nao sairem de rajada e atropelarem o audio.
    struct Pacer {
        tokens: f64,
        at: Instant,
    }

    impl Pacer {
        fn take(&mut self, shared: &Shared, now: Instant) -> Vec<Vec<u8>> {
            let Ok(mut v) = shared.video.lock() else { return Vec::new() };
            let dt = now.duration_since(self.at).as_secs_f64().min(0.1);
            self.at = now;
            // Em pausa (ou sem autorizacao): o que estava na fila ja nao serve.
            if !v.queue.is_empty() && !(v.sending && v.ctl.params().send) {
                v.queue.clear();
                v.queued_bytes = 0;
            }
            if v.queue.is_empty() {
                self.tokens = 0.0;
                return Vec::new();
            }
            let rate = v.ctl.bitrate() as f64 * 1.3 / 8.0 + 4_000.0;
            let cap = (rate * 0.03).max(2.0 * qt_core::call::VIDEO_MAX_PACKET as f64);
            self.tokens = (self.tokens + rate * dt).min(cap);
            let mut out = Vec::new();
            while let Some(len) = v.queue.front().map(|b| qt_core::call::video_packet_len(b.len())) {
                if (len as f64) > self.tokens {
                    break;
                }
                self.tokens -= len as f64;
                let body = v.queue.pop_front().expect("acabado de ver");
                v.queued_bytes -= len;
                // Cifrado so agora: o contador avanca so com o que sai.
                if let Some(p) = v.seal_now(&body, now) {
                    out.push(p);
                }
            }
            out
        }
    }

    /// A cada 100 ms: controlo de debito, relatorio para quem envia e pedidos de imagem
    /// completa. Devolve os pacotes a enviar.
    fn video_tick(shared: &Shared, direct: bool, audio_ref: &mut (u64, u64), now: Instant) -> Vec<Vec<u8>> {
        // Perdas do audio desde o ultimo relatorio (o audio tem sempre prioridade).
        let (lost, received, audio_delay) = shared
            .playback
            .lock()
            .map(|p| {
                let s = p.jitter.stats();
                (s.lost + s.gave_up, s.received, p.direct_delay.delay_ms())
            })
            .unwrap_or_default();
        let Ok(mut v) = shared.video.lock() else { return Vec::new() };
        v.ctl.set_path(direct, now);
        v.ctl.tick(now);
        let mut bodies = Vec::new();
        // Sem direto nada sai (o relay nao leva video): nem relatorios nem pedidos. Os pedidos de
        // imagem completa ficam para quando o direto voltar.
        if v.receiving && direct {
            let (dl, dr) = (lost.saturating_sub(audio_ref.0), received.saturating_sub(audio_ref.1));
            let pct = (dl * 100).checked_div(dl + dr).map_or(0, |p| p.min(100) as u8);
            let net = v.net;
            if let Some(fb) = v.rx.feedback(now, pct, net, audio_delay) {
                *audio_ref = (lost, received);
                bodies.push(encode_feedback(&fb));
            }
            // O maior video que eu descodifico (as apps antigas deitam-no fora).
            if v.caps_sent_at.is_none_or(|t| now.duration_since(t) >= CAPS_EVERY) {
                v.caps_sent_at = Some(now);
                bodies.push(encode_caps(v.decode_max_height));
            }
            let want = std::mem::take(&mut v.want_remote_keyframe);
            if v.rx.take_keyframe_request(now) || want {
                bodies.push(encode_keyframe_request());
            }
        } else {
            *audio_ref = (lost, received);
        }
        bodies.iter().filter_map(|b| v.seal_now(b, now)).collect()
    }

    /// Pacote de video do outro lado (pelo relay ou direto).
    fn on_video(shared: &Shared, data: &[u8], now: Instant) {
        let Ok(mut v) = shared.video.lock() else { return };
        let Some(session) = v.session.as_mut() else { return };
        let (counter, body) = match session.open(data) {
            Ok(x) => x,
            Err(CallError::Replay) => {
                v.stats.duplicates += 1;
                return;
            }
            Err(_) => {
                v.stats.invalid += 1;
                return;
            }
        };
        // Todos os pacotes contam para as perdas (o contador e um so para todos os tipos).
        if v.receiving {
            v.rx.on_packet(counter, data.len());
        }
        match parse_body(&body) {
            Some(Body::Frag(f)) => {
                // Sem ter aceitado: nem se le (consentimento de quem recebe).
                if v.receiving {
                    v.rx.on_fragment(f, now);
                    drop(v);
                    shared.video_cv.notify_all();
                }
            }
            Some(Body::Feedback(fb)) => {
                let stalled = v.stalled(fb.highest, now);
                v.stats.feedbacks += 1;
                v.stats.stalls += stalled as u64;
                if fb.expected > 0 {
                    v.stats.peer_loss_permille = 1000 - (fb.received as u64 * 1000 / fb.expected as u64) as u32;
                }
                v.ctl.on_feedback(&fb, stalled, now);
            }
            Some(Body::Keyframe) => {
                v.stats.keyframe_requests_received += 1;
                v.ctl.request_keyframe();
            }
            Some(Body::Caps { max_height }) => v.ctl.set_peer_max_height(max_height),
            None => v.stats.invalid += 1,
        }
    }

    async fn open_udp(target: &str) -> Option<Udp> {
        let relay = canon(tokio::net::lookup_host(target).await.ok()?.next()?);
        // Dual (IPv6 + IPv4): o caminho direto pode ir por IPv6 mesmo com o relay so em IPv4.
        if let Some(sock) = dual_stack() {
            return Some(Udp { sock: Arc::new(sock), relay, dual: true, v6: true });
        }
        let local: SocketAddr = if relay.is_ipv4() { (Ipv4Addr::UNSPECIFIED, 0).into() } else { (Ipv6Addr::UNSPECIFIED, 0).into() };
        let sock = UdpSocket::bind(local).await.ok()?;
        Some(Udp { sock: Arc::new(sock), relay, dual: false, v6: relay.is_ipv6() })
    }

    fn dual_stack() -> Option<UdpSocket> {
        use socket2::{Domain, Protocol, Socket, Type};
        let s = Socket::new(Domain::IPV6, Type::DGRAM, Some(Protocol::UDP)).ok()?;
        s.set_only_v6(false).ok()?;
        s.set_nonblocking(true).ok()?;
        s.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)).into()).ok()?;
        UdpSocket::from_std(s.into()).ok()
    }

    fn on_packet(shared: &Shared, cfg: &EngineConfig, st: &mut State, rng: &mut Rng, data: &[u8], via_ws: bool) {
        if data.len() == JOIN_OK_LEN && data[0] == JOIN_OK_KIND {
            if let Some(peer) = parse_join_ok(&shared.room, data) {
                if via_ws {
                    st.joined_ws = true;
                } else {
                    st.joined_udp = true;
                }
                st.pace.answered();
                let rtt = st.last_join.map(|t| t.elapsed().as_millis() as u32);
                let transport = if st.joined_udp { Transport::Udp } else { Transport::WebSocket };
                set_stats(shared, |s| {
                    s.joined = true;
                    s.transport = transport;
                    s.peer_present |= peer;
                    if let Some(r) = rtt.filter(|r| *r < 5_000) {
                        s.relay_rtt_ms = Some(r);
                    }
                });
            }
            return;
        }
        // Aviso do relay sobre o video: so para as apps antigas (esta nunca envia video ao relay).
        if data.len() == RELAY_VIDEO_LEN && data[0] == RELAY_VIDEO_KIND {
            return;
        }
        if is_video(data) {
            on_video(shared, data, Instant::now());
            return;
        }
        on_media(shared, cfg, rng, data);
    }

    /// Um pacote de audio (pelo relay ou direto). `Some(contador)`: valido, novo e entregue ao
    /// jitter buffer.
    fn on_media(shared: &Shared, cfg: &EngineConfig, rng: &mut Rng, data: &[u8]) -> Option<u64> {
        if cfg.simulated_loss_percent > 0 && rng.percent() < cfg.simulated_loss_percent {
            set_stats(shared, |s| s.simulated_drops += 1);
            return None;
        }
        let opened = shared.media.lock().ok().and_then(|mut m| m.as_mut().map(|m| m.open(data)));
        match opened {
            Some(Ok((counter, frame))) => {
                if let Ok(mut pb) = shared.playback.lock() {
                    pb.jitter.push(counter, frame, Instant::now());
                }
                set_stats(shared, |s| {
                    s.received += 1;
                    s.peer_present = true;
                });
                Some(counter)
            }
            // O mesmo pacote pelos dois caminhos (ou repetido pela rede): a copia nao conta.
            Some(Err(CallError::Replay)) => {
                set_stats(shared, |s| s.duplicates += 1);
                None
            }
            _ => {
                set_stats(shared, |s| s.invalid += 1);
                None
            }
        }
    }

    #[cfg(feature = "ws")]
    mod ws {
        use super::Incoming;
        use futures_util::stream::SplitSink;
        use futures_util::{SinkExt, StreamExt};
        use tokio::sync::mpsc;
        use tokio_tungstenite::tungstenite::Message;
        use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

        type Stream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

        pub(super) struct Sink(SplitSink<Stream, Message>);

        impl Sink {
            pub(super) async fn send(&mut self, data: Vec<u8>) -> Result<(), ()> {
                self.0.send(Message::Binary(data)).await.map_err(|_| ())
            }
        }

        /// Liga a `wss://.../call` (5 s no maximo). O que chegar vai para `tx`.
        pub(super) async fn connect(url: &str, tx: mpsc::Sender<Incoming>) -> Option<Sink> {
            // TLS: escolhe o fornecedor de criptografia (ring); se ja houver um, fica esse.
            let _ = rustls::crypto::ring::default_provider().install_default();
            let fut = tokio_tungstenite::connect_async(url);
            let (stream, _) = tokio::time::timeout(std::time::Duration::from_secs(5), fut).await.ok()?.ok()?;
            let (sink, mut read) = stream.split();
            tokio::spawn(async move {
                while let Some(Ok(msg)) = read.next().await {
                    if let Message::Binary(b) = msg {
                        if tx.send(Incoming::Ws(b)).await.is_err() {
                            return;
                        }
                    }
                }
                let _ = tx.send(Incoming::WsClosed).await;
            });
            Some(Sink(sink))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::net::{canon, usable};
    use super::{JoinFormat, JoinPace, JoinTicket, Role, RoomKeys, JOIN_KEEPALIVE, JOIN_RETRY};
    use std::net::{IpAddr, SocketAddr};

    /// `rounds` rondas de pedidos a um relay que so responde aos formatos dados. Devolve quantas
    /// tiveram resposta.
    fn rounds(p: &mut JoinPace, n: usize, takes_numbered: bool, takes_old: bool) -> usize {
        (0..n)
            .filter(|_| {
                let (numbered, old) = p.next();
                assert!(numbered || old, "vai sempre pelo menos um pedido");
                let ok = (numbered && takes_numbered) || (old && takes_old);
                if ok {
                    p.answered();
                }
                ok
            })
            .count()
    }

    #[test]
    fn pedidos_de_entrada_no_formato_que_o_relay_conhece() {
        // Relay novo: so pedidos com numero, desde o primeiro.
        let mut p = JoinPace::default();
        assert_eq!(p.next(), (true, false));
        p.answered();
        assert_eq!((p.format, p.every(true)), (JoinFormat::Numbered, JOIN_KEEPALIVE));
        assert_eq!(rounds(&mut p, 5, true, true), 5);
        assert!(!p.sent_old && p.format == JoinFormat::Numbered);

        // Relay por atualizar: entra a segunda tentativa e fica no formato dele.
        let mut p = JoinPace::default();
        assert_eq!(rounds(&mut p, 1, false, true), 0);
        assert_eq!(p.every(false), JOIN_RETRY);
        assert_eq!(rounds(&mut p, 1, false, true), 1);
        rounds(&mut p, 4, false, true);
        assert_eq!(p.format, JoinFormat::Old);
        assert_eq!(rounds(&mut p, 5, false, true), 5, "ja nao falha nenhum");
        assert_eq!(p.every(true), JOIN_KEEPALIVE);

        // Atualizado a meio da chamada, a deixar de aceitar os antigos: volta aos com numero.
        rounds(&mut p, 6, true, false);
        assert_eq!(p.format, JoinFormat::Numbered);

        // Relay novo com a primeira resposta perdida: acaba nos com numero.
        let mut p = JoinPace::default();
        p.next();
        rounds(&mut p, 4, true, false);
        assert_eq!(p.format, JoinFormat::Numbered);
    }

    #[test]
    fn cada_pedido_de_entrada_leva_um_numero_maior() {
        let relay = qt_transport::generate_static_keypair().unwrap();
        let room = RoomKeys::derive(&[1; 32], &[2; 16]);
        let t = JoinTicket::new(&relay.public, Role::Caller, &room).unwrap();
        let number = |p: Vec<u8>| {
            let open = qt_transport::noise_n_open(&relay.private, super::JOIN_PROLOGUE, &p[1..]).unwrap();
            qt_core::call::parse_join_request(&open).unwrap().number
        };
        let copy = t.clone();
        let seen = [t.packet(), copy.packet(), t.packet()].map(|p| number(p.unwrap()));
        assert_eq!(seen, [Some(1), Some(2), Some(3)]);
        assert_eq!(number(t.old_packet().unwrap()), None);
        assert!(JoinTicket::new(&[0; 31], Role::Caller, &room).is_err());
    }

    #[test]
    fn enderecos_que_valem_para_a_ligacao_direta() {
        let ok = |s: &str| usable(s.parse::<IpAddr>().unwrap(), false);
        assert!(ok("192.168.1.5") && ok("10.1.2.3") && ok("100.70.1.1") && ok("85.240.1.1"));
        assert!(ok("2a01:1::5") && ok("fd00::1"));
        assert!(!ok("127.0.0.1") && !ok("::1") && !ok("0.0.0.0") && !ok("::"));
        assert!(!ok("169.254.1.1") && !ok("fe80::1") && !ok("224.0.0.1") && !ok("ff02::1"));
        assert!(!ok("192.0.2.1") && !ok("2001:db8::1"), "documentacao");
        assert!(usable("127.0.0.1".parse().unwrap(), true), "testes");
        let m: SocketAddr = "[::ffff:1.2.3.4]:9".parse().unwrap();
        assert_eq!(canon(m), "1.2.3.4:9".parse().unwrap());
    }
}
