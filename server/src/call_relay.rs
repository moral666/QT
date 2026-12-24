//! Relay das CHAMADAS DE VOZ: reencaminha os pacotes de audio (ja cifrados ponta a
//! ponta pelos telemoveis) entre os dois lados de uma sala. Desenho aprovado pelo
//! Nuno a 19/10/2026 (A1 + B1), ver docs/protocol-spec.md, seccao 18.
//!
//!   * SALAS ANONIMAS. Um telemovel entra com um pedido cifrado para a chave estatica
//!     do relay (Noise_N, `qt_core::call`): o relay fica a saber o codigo da sala, o
//!     papel (quem liga / quem atende) e a chave das etiquetas. Nunca sabe a conta, e
//!     este processo nem tem acesso ao Redis.
//!   * UDP 443 e, se o UDP estiver bloqueado, uma ligacao WebSocket SEM CONTA
//!     (`wss://relay.sealerapp.com/call`, pelo HAProxy) com os mesmos pacotes. Os dois
//!     lados podem estar em transportes diferentes.
//!   * MUDANCA DE IP (Wi-Fi para 4G): um pacote com etiqueta valida e contador maior
//!     do que o ultimo visto, vindo de outro endereco, muda o endereco desse lado (como
//!     no WireGuard). Um pacote antigo repetido de outro sitio nao desvia nada. Um pedido de
//!     entrada tambem o muda, so com um numero maior do que o ultimo desse lado (os pedidos sem
//!     numero, de apps antigas, aceitam-se enquanto o lado nunca tiver entrado com numero).
//!   * Nada decifra o audio. Sem registos com IPs: so contagens por minuto.
//!   * LIGACAO DIRETA (fase 5): quem ja esta numa sala pode perguntar "que endereco
//!     ves?" (`addr_request`, com a etiqueta da sala). O relay responde com o IP e a
//!     porta de onde veio o pedido, em menos bytes. Sem sala ou sem etiqueta valida, nada.
//!     O relay ja via esse IP: nao fica a saber mais nada.
//!
//!   * SEM VIDEO (desde a 0.9.53). O video so vai pela ligacao direta entre contactos mutuos;
//!     este relay nunca encaminha um pacote de video (`0x40|papel`). As apps 0.9.37 a 0.9.52
//!     ainda o enviam: o pacote e deitado fora e quem o enviou (lado valido da sala, do endereco
//!     atual) recebe "sem video pelo relay" (`relay_video_notice`, modo 2), no maximo de 5 em
//!     5 s. Essas apps param entao de enviar imagens e a voz continua. Os pacotes das fichas
//!     dessas apps (resgate `0x25` e chave do mes `0x27`) nao tem resposta: elas desistem sozinhas
//!     ao fim de 4 pedidos (2 s) e nunca repetem sem parar.
//!
//! LIMITES (para nao servir de tunel gratis): 2 lados por sala; a sala fecha se o
//! segundo nao entrar em 60 s ou ao fim de 30 s sem pacotes; salas por IP e no total;
//! salas so com um lado, das quais sai a mais antiga (uma sala com os 2 lados nunca sai);
//! pedidos de entrada por IP e no total; pacotes por segundo por lado; tamanhos validos. O
//! relay nunca responde com mais bytes do que recebeu.
//!
//! A logica (`CallRelay`) nao faz rede (testes simples); `serve` liga-a aos sockets.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qt_core::call::{
    addr_ok, addr_request_room, join_ok, parse_header, parse_join_request, parse_video_header, relay_tag_valid,
    relay_video_notice, JoinRequest, RelayVideo, Role, ADDR_KIND, ADDR_LEN, JOIN_KIND, JOIN_PAYLOAD_LEN, JOIN_PROLOGUE, MAX_PAD,
    MEDIA_OVERHEAD, NUMBERED_JOIN_PAYLOAD_LEN, ROOM_ID_LEN, VIDEO_KIND, VIDEO_MAX_PACKET,
};
use zeroize::Zeroizing;

/// Tamanho exato de um pedido de entrada com numero e do formato antigo, sem ele.
pub const JOIN_LEN: usize = 1 + qt_transport::NOISE_N_OVERHEAD + NUMBERED_JOIN_PAYLOAD_LEN;
pub const OLD_JOIN_LEN: usize = 1 + qt_transport::NOISE_N_OVERHEAD + JOIN_PAYLOAD_LEN;
/// Maior pacote de audio aceite (com o maior `pad`).
pub const MAX_AUDIO_PACKET: usize = MEDIA_OVERHEAD + MAX_PAD;
/// Maior pacote aceite: o de video das apps antigas (recusado, mas sem fechar a ligacao
/// WebSocket delas, que tambem leva a voz).
pub const MAX_PACKET: usize = if VIDEO_MAX_PACKET > MAX_AUDIO_PACKET { VIDEO_MAX_PACKET } else { MAX_AUDIO_PACKET };
/// IPs guardados para o limite de pedidos de entrada (limpos de 5 em 5 s).
const MAX_JOIN_IPS: usize = 100_000;
/// "Sem video pelo relay" a quem ainda o envia (apps antigas), no maximo de tanto em tanto tempo.
const VIDEO_NOTICE_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Endpoint {
    Udp(SocketAddr),
    /// Ligacao WebSocket (reserva quando o UDP esta bloqueado), pelo numero.
    Ws(u64),
}

#[derive(Debug, Clone)]
pub struct CallLimits {
    pub max_rooms: usize,
    /// Nas redes moveis muitos clientes saem pelo mesmo IP (CGNAT): nao pode ser baixo.
    pub rooms_per_ip: u32,
    /// Pedidos de entrada por IP a cada 10 s (cada um custa uma operacao X25519).
    pub joins_per_ip: u32,
    /// Entradas validas por segundo, em todo o relay. So conta quem decifra bem (ver `TRIES_PER_JOIN`).
    pub joins_per_sec: u32,
    /// Pacotes por segundo de cada lado (o audio usa 50).
    pub packets_per_sec: u32,
    /// Salas so com um lado, no maximo. Quando chega a isto, sai a mais antiga: quem esta mesmo
    /// a ligar volta a pedir a entrada e a sala reaparece.
    pub max_half_open: usize,
    /// Maior pacote de voz (169 bytes nas apps, com folga).
    pub max_packet: usize,
    pub join_timeout: Duration,
    pub idle_timeout: Duration,
}

impl Default for CallLimits {
    fn default() -> Self {
        CallLimits {
            max_rooms: 2_000,
            rooms_per_ip: 20,
            joins_per_ip: 60,
            joins_per_sec: 500,
            packets_per_sec: 60,
            max_half_open: 500,
            max_packet: 256,
            join_timeout: Duration::from_secs(60),
            idle_timeout: Duration::from_secs(30),
        }
    }
}

/// Contagens anonimas (uma linha por minuto no registo).
#[derive(Default)]
pub struct CallStats {
    pub joins: AtomicU64,
    pub joins_rejected: AtomicU64,
    pub rooms_opened: AtomicU64,
    pub forwarded: AtomicU64,
    pub dropped: AtomicU64,
    pub roamed: AtomicU64,
    /// Respostas "que endereco ves?" (ligacao direta).
    pub addr_answered: AtomicU64,
    /// Pacotes de video recebidos (so de apps antigas) e deitados fora. Nunca se encaminha video.
    pub video_refused: AtomicU64,
    /// Avisos "sem video pelo relay" enviados a essas apps.
    pub video_notices: AtomicU64,
    /// Salas so com um lado que sairam para dar lugar a outras.
    pub half_open_evicted: AtomicU64,
}

/// Pedidos que se tentam decifrar por cada entrada valida do limite `joins_per_sec`. Largo: os
/// pedidos invalidos nao tiram lugar aos validos, mas tambem nao ocupam o processador todo.
const TRIES_PER_JOIN: f64 = 10.0;

/// Limite por segundo, com um segundo de reserva.
struct Bucket {
    rate: f64,
    tokens: f64,
    refill_at: Instant,
}

impl Bucket {
    fn new(rate: f64) -> Self {
        Bucket { rate, tokens: rate, refill_at: Instant::now() }
    }

    fn take(&mut self, now: Instant) -> bool {
        self.tokens = (self.tokens + now.duration_since(self.refill_at).as_secs_f64() * self.rate).min(self.rate);
        self.refill_at = now;
        if self.tokens < 1.0 {
            return false;
        }
        self.tokens -= 1.0;
        true
    }
}

struct Slot {
    ep: Endpoint,
    last_counter: Option<u64>,
    tokens: f64,
    refill_at: Instant,
    /// Ultimo aviso "sem video pelo relay" a este lado (apps antigas).
    video_notice: Option<Instant>,
}

impl Slot {
    fn new(ep: Endpoint, pps: u32, now: Instant) -> Self {
        Slot { ep, last_counter: None, tokens: pps as f64, refill_at: now, video_notice: None }
    }
}

struct Room {
    relay_key: Zeroizing<[u8; 32]>,
    slots: [Option<Slot>; 2],
    /// Numero do ultimo pedido de entrada aceite de cada lado. Fica com a sala, mesmo que o lado
    /// saia dela.
    joined: [Option<u64>; 2],
    created: Instant,
    last_activity: Instant,
    creator_ip: IpAddr,
}

impl Room {
    /// Este pedido e mais novo do que o ultimo desse lado? Sem numero (formato antigo): so se o
    /// lado nunca entrou com numero.
    fn newer(&self, role: Role, number: Option<u64>) -> bool {
        self.joined[idx(role)].is_none_or(|last| number.is_some_and(|n| n > last))
    }
}

pub struct CallRelay {
    static_private: Zeroizing<Vec<u8>>,
    limits: CallLimits,
    rooms: HashMap<[u8; ROOM_ID_LEN], Room>,
    rooms_by_ip: HashMap<IpAddr, u32>,
    join_rate: HashMap<IpAddr, (Instant, u32)>,
    /// Entradas validas (`joins_per_sec`).
    joins: Bucket,
    /// Pedidos a decifrar, validos ou nao.
    tries: Bucket,
    pub stats: Arc<CallStats>,
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn idx(role: Role) -> usize {
    role as usize
}

/// Tem o tamanho de um pedido de entrada (dos dois formatos)?
fn is_join(data: &[u8]) -> bool {
    data.first() == Some(&JOIN_KIND) && matches!(data.len(), JOIN_LEN | OLD_JOIN_LEN)
}

/// Decifra um pedido de entrada. E a parte cara (X25519): corre fora do lock em `process`.
fn open_join(static_private: &[u8], data: &[u8]) -> Option<JoinRequest> {
    let plain = Zeroizing::new(qt_transport::noise_n_open(static_private, JOIN_PROLOGUE, &data[1..]).ok()?);
    parse_join_request(&plain)
}

impl CallRelay {
    pub fn new(static_private: &[u8], limits: CallLimits) -> Self {
        let limits_joins_per_sec = limits.joins_per_sec;
        CallRelay {
            static_private: Zeroizing::new(static_private.to_vec()),
            limits,
            rooms: HashMap::new(),
            rooms_by_ip: HashMap::new(),
            join_rate: HashMap::new(),
            joins: Bucket::new(limits_joins_per_sec as f64),
            tries: Bucket::new(limits_joins_per_sec as f64 * TRIES_PER_JOIN),
            stats: Arc::new(CallStats::default()),
        }
    }

    pub fn rooms(&self) -> usize {
        self.rooms.len()
    }

    /// Um pacote chegou de `from` (IP real `ip`). Devolve o que enviar e para onde.
    pub fn handle(&mut self, data: &[u8], from: Endpoint, ip: IpAddr, now: Instant) -> Vec<(Endpoint, Vec<u8>)> {
        let out = match data.first() {
            Some(_) if is_join(data) => {
                if !self.join_gate(ip, now) {
                    return Vec::new();
                }
                let opened = open_join(&self.static_private, data);
                return self.join_finish(opened, from, ip, now);
            }
            Some(&ADDR_KIND) if data.len() == ADDR_LEN => self.on_addr(data, from, ip, now),
            // Video (so das apps antigas): nunca passa; conta a parte, nao como descartado.
            Some(k) if k & !1 == VIDEO_KIND && data.len() <= VIDEO_MAX_PACKET => return self.on_video(data, from, now),
            Some(_) if data.len() <= self.limits.max_packet.min(MAX_AUDIO_PACKET) => self.on_media(data, from, now),
            _ => Vec::new(),
        };
        if out.is_empty() {
            self.stats.dropped.fetch_add(1, Relaxed);
        }
        out
    }

    fn join_allowed(&mut self, ip: IpAddr, now: Instant) -> bool {
        if self.join_rate.len() >= MAX_JOIN_IPS && !self.join_rate.contains_key(&ip) {
            return false;
        }
        let e = self.join_rate.entry(ip).or_insert((now, 0));
        if now.duration_since(e.0) >= Duration::from_secs(10) {
            *e = (now, 0);
        }
        e.1 += 1;
        if e.1 > self.limits.joins_per_ip {
            return false;
        }
        self.tries.take(now)
    }

    /// Primeira parte de um pedido de entrada: os limites, antes de decifrar. O limite de entradas
    /// de todo o relay so se gasta depois, com pedidos validos (`join_finish`).
    pub fn join_gate(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ok = self.join_allowed(ip, now);
        if !ok {
            self.join_refused();
        }
        ok
    }

    fn join_refused(&self) -> Vec<(Endpoint, Vec<u8>)> {
        self.stats.joins_rejected.fetch_add(1, Relaxed);
        self.stats.dropped.fetch_add(1, Relaxed);
        Vec::new()
    }

    fn release_ip(&mut self, ip: IpAddr) {
        if let Some(n) = self.rooms_by_ip.get_mut(&ip) {
            *n -= 1;
            if *n == 0 {
                self.rooms_by_ip.remove(&ip);
            }
        }
    }

    /// Ha lugar para uma sala nova? Sem lugar, sai a sala so com um lado mais antiga. Uma sala com
    /// os dois lados nunca sai.
    fn make_room(&mut self) -> bool {
        // So olha para as salas todas quando ja ha muitas (com poucas, nada a fazer).
        if self.rooms.len() < self.limits.max_half_open.min(self.limits.max_rooms) {
            return true;
        }
        let (mut half_open, mut oldest) = (0, None);
        for (id, r) in &self.rooms {
            if r.slots.iter().all(Option::is_some) {
                continue;
            }
            half_open += 1;
            if oldest.is_none_or(|(at, _, _)| r.created < at) {
                oldest = Some((r.created, *id, r.creator_ip));
            }
        }
        if half_open < self.limits.max_half_open && self.rooms.len() < self.limits.max_rooms {
            return true;
        }
        let Some((_, id, ip)) = oldest else { return false };
        self.rooms.remove(&id);
        self.release_ip(ip);
        self.stats.half_open_evicted.fetch_add(1, Relaxed);
        true
    }

    /// Segunda parte de um pedido de entrada (`opened` = `None`: nao decifrou).
    pub fn join_finish(&mut self, opened: Option<JoinRequest>, from: Endpoint, ip: IpAddr, now: Instant) -> Vec<(Endpoint, Vec<u8>)> {
        let Some(JoinRequest { role, room: keys, number }) = opened else { return self.join_refused() };
        // Um pedido ja usado nao conta como valido (nem gasta o limite de todo o relay).
        if self.rooms.get(&keys.room_id).is_some_and(|r| !r.newer(role, number)) {
            return self.join_refused();
        }
        if !self.joins.take(now) {
            return self.join_refused();
        }
        if !self.rooms.contains_key(&keys.room_id) {
            let per_ip = self.rooms_by_ip.get(&ip).copied().unwrap_or(0);
            if per_ip >= self.limits.rooms_per_ip || !self.make_room() {
                return self.join_refused();
            }
            self.rooms.insert(
                keys.room_id,
                Room { relay_key: Zeroizing::new(keys.relay_key), slots: [None, None], joined: [None, None], created: now, last_activity: now, creator_ip: ip },
            );
            *self.rooms_by_ip.entry(ip).or_insert(0) += 1;
            self.stats.rooms_opened.fetch_add(1, Relaxed);
        }
        let room = self.rooms.get_mut(&keys.room_id).expect("sala acabada de ver");
        if !ct_eq(&room.relay_key[..], &keys.relay_key) {
            return self.join_refused();
        }
        self.stats.joins.fetch_add(1, Relaxed);
        room.last_activity = now;
        let me = idx(role);
        if number.is_some() {
            room.joined[me] = number;
        }
        let newly_joined = room.slots[me].is_none();
        match room.slots[me].as_mut() {
            // Voltar a pedir (de outro endereco tambem: socket novo): o lado passa para la.
            Some(s) => s.ep = from,
            None => room.slots[me] = Some(Slot::new(from, self.limits.packets_per_sec, now)),
        }
        let other = room.slots[1 - me].as_ref().map(|s| s.ep);
        let mut out = vec![(from, join_ok(&keys, other.is_some()).to_vec())];
        // O outro estava sozinho: fica a saber que ja ha alguem (para comecar o audio).
        if let (Some(ep), true) = (other, newly_joined) {
            out.push((ep, join_ok(&keys, true).to_vec()));
        }
        out
    }

    /// "Que endereco ves?": so por UDP (pela ligacao WebSocket nao ha endereco util), so
    /// para salas abertas e com a etiqueta da sala; conta para o limite de pedidos por IP.
    fn on_addr(&mut self, data: &[u8], from: Endpoint, ip: IpAddr, now: Instant) -> Vec<(Endpoint, Vec<u8>)> {
        let Endpoint::Udp(seen) = from else { return Vec::new() };
        let Some(room_id) = addr_request_room(data) else { return Vec::new() };
        if !self.rooms.contains_key(&room_id) || !self.join_allowed(ip, now) {
            return Vec::new();
        }
        let room = self.rooms.get(&room_id).expect("sala acabada de ver");
        match addr_ok(&room.relay_key, data, &seen) {
            // Como na entrada: so um pedido com a etiqueta certa conta no limite de todo o relay.
            Some(ok) if self.joins.take(now) => {
                self.stats.addr_answered.fetch_add(1, Relaxed);
                vec![(from, ok.to_vec())]
            }
            _ => Vec::new(),
        }
    }

    /// Video (apps antigas): deitado fora sempre. A quem o envia (lado valido da sala, do
    /// endereco atual, etiqueta valida) vai "sem video pelo relay", no maximo de 5 em 5 s, para
    /// parar de enviar. O aviso (18 bytes) e menor do que qualquer pacote de video.
    fn on_video(&mut self, data: &[u8], from: Endpoint, now: Instant) -> Vec<(Endpoint, Vec<u8>)> {
        self.stats.video_refused.fetch_add(1, Relaxed);
        let Some(h) = parse_video_header(data) else { return Vec::new() };
        let Some(room) = self.rooms.get_mut(&h.room_id) else { return Vec::new() };
        if !relay_tag_valid(&room.relay_key, data) {
            return Vec::new();
        }
        let Some(slot) = room.slots[idx(h.role)].as_mut() else { return Vec::new() };
        if slot.ep != from || slot.video_notice.is_some_and(|t| now.duration_since(t) < VIDEO_NOTICE_EVERY) {
            return Vec::new();
        }
        slot.video_notice = Some(now);
        self.stats.video_notices.fetch_add(1, Relaxed);
        vec![(from, relay_video_notice(&h.room_id, &room.relay_key, RelayVideo::Denied).to_vec())]
    }

    fn on_media(&mut self, data: &[u8], from: Endpoint, now: Instant) -> Vec<(Endpoint, Vec<u8>)> {
        let Some(h) = parse_header(data) else { return Vec::new() };
        let Some(room) = self.rooms.get_mut(&h.room_id) else { return Vec::new() };
        if !relay_tag_valid(&room.relay_key, data) {
            return Vec::new();
        }
        let pps = self.limits.packets_per_sec as f64;
        let (me, other) = (idx(h.role), 1 - idx(h.role));
        let Some(slot) = room.slots[me].as_mut() else { return Vec::new() };
        // Balde de fichas: `pps` por segundo, no maximo 1 s de reserva.
        let elapsed = now.duration_since(slot.refill_at).as_secs_f64();
        slot.tokens = (slot.tokens + elapsed * pps).min(pps);
        slot.refill_at = now;
        if slot.tokens < 1.0 {
            return Vec::new();
        }
        slot.tokens -= 1.0;
        if slot.ep != from {
            if slot.last_counter.is_some_and(|c| h.counter <= c) {
                return Vec::new();
            }
            slot.ep = from;
            self.stats.roamed.fetch_add(1, Relaxed);
        }
        slot.last_counter = Some(slot.last_counter.map_or(h.counter, |c| c.max(h.counter)));
        room.last_activity = now;
        match room.slots[other].as_ref() {
            Some(peer) => {
                self.stats.forwarded.fetch_add(1, Relaxed);
                vec![(peer.ep, data.to_vec())]
            }
            None => Vec::new(),
        }
    }

    /// Fecha salas abandonadas. Chamar a cada poucos segundos.
    pub fn sweep(&mut self, now: Instant) -> usize {
        let l = &self.limits;
        let mut closed = Vec::new();
        self.rooms.retain(|_, r| {
            let full = r.slots.iter().all(Option::is_some);
            let keep = now.duration_since(r.last_activity) < l.idle_timeout && (full || now.duration_since(r.created) < l.join_timeout);
            if !keep {
                closed.push(r.creator_ip);
            }
            keep
        });
        for ip in &closed {
            self.release_ip(*ip);
        }
        self.join_rate.retain(|_, (t, _)| now.duration_since(*t) < Duration::from_secs(10));
        closed.len()
    }

    /// Uma ligacao WebSocket fechou: esse lado sai das salas onde estava.
    pub fn endpoint_gone(&mut self, ep: Endpoint) {
        for r in self.rooms.values_mut() {
            for s in r.slots.iter_mut() {
                if s.as_ref().is_some_and(|x| x.ep == ep) {
                    *s = None;
                }
            }
        }
    }
}

// ------------------------------------------------------------------ rede

type WsSenders = Mutex<HashMap<u64, tokio::sync::mpsc::Sender<Vec<u8>>>>;

struct Shared {
    relay: Mutex<CallRelay>,
    static_private: Zeroizing<Vec<u8>>,
    udp: Arc<tokio::net::UdpSocket>,
    ws: WsSenders,
    next_ws: AtomicU64,
}

fn deliver(shared: &Shared, out: Vec<(Endpoint, Vec<u8>)>) {
    for (ep, data) in out {
        match ep {
            // `try_send_to`: nunca espera; se o buffer do socket estiver cheio, o pacote
            // perde-se (audio em tempo real: melhor perder do que atrasar).
            Endpoint::Udp(addr) => {
                let _ = shared.udp.try_send_to(&data, addr);
            }
            Endpoint::Ws(id) => {
                if let Some(tx) = shared.ws.lock().ok().and_then(|m| m.get(&id).cloned()) {
                    let _ = tx.try_send(data);
                }
            }
        }
    }
}

fn process(shared: &Shared, data: &[u8], from: Endpoint, ip: IpAddr) {
    // Decifrar um pedido de entrada e a unica parte cara: faz-se sem segurar o estado das salas,
    // para nao atrasar o audio de quem ja esta em chamada.
    if is_join(data) {
        let now = Instant::now();
        if !matches!(shared.relay.lock().map(|mut r| r.join_gate(ip, now)), Ok(true)) {
            return;
        }
        let opened = open_join(&shared.static_private, data);
        if let Ok(mut r) = shared.relay.lock() {
            let out = r.join_finish(opened, from, ip, Instant::now());
            drop(r);
            deliver(shared, out);
        }
        return;
    }
    let out = match shared.relay.lock() {
        Ok(mut r) => r.handle(data, from, ip, Instant::now()),
        Err(_) => return,
    };
    deliver(shared, out);
}

async fn udp_loop(shared: Arc<Shared>) {
    let mut buf = vec![0u8; 2048];
    loop {
        let Ok((n, addr)) = shared.udp.recv_from(&mut buf).await else {
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        };
        process(&shared, &buf[..n], Endpoint::Udp(addr), addr.ip());
    }
}

/// IP real de quem liga por WebSocket. Atras do HAProxy (ligacao vinda de localhost),
/// vale o `X-Forwarded-For` que o HAProxy poe (substitui o que o cliente mandar).
fn real_ip(peer: SocketAddr, forwarded: Option<&str>) -> IpAddr {
    if peer.ip().is_loopback() {
        if let Some(ip) = forwarded.and_then(|v| v.split(',').next()).and_then(|v| v.trim().parse().ok()) {
            return ip;
        }
    }
    peer.ip()
}

// O tipo do erro da callback e imposto pelo tungstenite.
#[allow(clippy::result_large_err)]
async fn ws_connection(shared: Arc<Shared>, tcp: tokio::net::TcpStream, peer: SocketAddr) {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
    use tokio_tungstenite::tungstenite::Message;

    let mut forwarded: Option<String> = None;
    let cb = |req: &Request, resp: Response| {
        forwarded = req.headers().get("x-forwarded-for").and_then(|v| v.to_str().ok()).map(str::to_string);
        Ok(resp)
    };
    let cfg = tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
        max_message_size: Some(MAX_PACKET),
        max_frame_size: Some(MAX_PACKET),
        ..Default::default()
    };
    let accept = tokio_tungstenite::accept_hdr_async_with_config(tcp, cb, Some(cfg));
    let Ok(Ok(ws)) = tokio::time::timeout(Duration::from_secs(5), accept).await else { return };
    let ip = real_ip(peer, forwarded.as_deref());
    let id = shared.next_ws.fetch_add(1, Relaxed);
    let ep = Endpoint::Ws(id);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    if let Ok(mut m) = shared.ws.lock() {
        m.insert(id, tx);
    }
    let (mut sink, mut stream) = ws.split();
    // Sem nada durante o tempo de uma sala parada: a ligacao fecha.
    let idle = Duration::from_secs(40);
    loop {
        tokio::select! {
            msg = tokio::time::timeout(idle, stream.next()) => match msg {
                Ok(Some(Ok(Message::Binary(b)))) => process(&shared, &b, ep, ip),
                Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => {}
                _ => break,
            },
            Some(out) = rx.recv() => {
                if sink.send(Message::Binary(out)).await.is_err() {
                    break;
                }
            }
        }
    }
    if let Ok(mut m) = shared.ws.lock() {
        m.remove(&id);
    }
    if let Ok(mut r) = shared.relay.lock() {
        r.endpoint_gone(ep);
    }
}

async fn ws_loop(shared: Arc<Shared>, listener: tokio::net::TcpListener, max_ws: usize) {
    let slots = Arc::new(tokio::sync::Semaphore::new(max_ws));
    loop {
        let Ok((tcp, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else { continue };
        let shared = shared.clone();
        tokio::spawn(async move {
            ws_connection(shared, tcp, peer).await;
            drop(permit);
        });
    }
}

/// Liga a logica aos sockets e devolve as contagens (para a linha por minuto).
/// `ws` e a reserva por TCP (atras do HAProxy, so em localhost).
pub fn serve(udp: tokio::net::UdpSocket, ws: Option<tokio::net::TcpListener>, static_private: &[u8], limits: CallLimits) -> Arc<CallStats> {
    let max_ws = limits.max_rooms * 2;
    let relay = CallRelay::new(static_private, limits);
    let stats = relay.stats.clone();
    let shared = Arc::new(Shared {
        relay: Mutex::new(relay),
        static_private: Zeroizing::new(static_private.to_vec()),
        udp: Arc::new(udp),
        ws: Mutex::new(HashMap::new()),
        next_ws: AtomicU64::new(1),
    });
    tokio::spawn(udp_loop(shared.clone()));
    if let Some(l) = ws {
        tokio::spawn(ws_loop(shared.clone(), l, max_ws));
    }
    let s = shared.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tick.tick().await;
            if let Ok(mut r) = s.relay.lock() {
                r.sweep(Instant::now());
            }
        }
    });
    stats
}

/// Salas abertas agora (para a linha por minuto). `None` se o estado estiver bloqueado.
pub fn take_line(stats: &CallStats) -> Option<String> {
    let v = [
        stats.joins.swap(0, Relaxed),
        stats.joins_rejected.swap(0, Relaxed),
        stats.rooms_opened.swap(0, Relaxed),
        stats.forwarded.swap(0, Relaxed),
        stats.dropped.swap(0, Relaxed),
        stats.roamed.swap(0, Relaxed),
        stats.addr_answered.swap(0, Relaxed),
        stats.video_refused.swap(0, Relaxed),
        stats.video_notices.swap(0, Relaxed),
        stats.half_open_evicted.swap(0, Relaxed),
    ];
    (v.iter().any(|x| *x > 0)).then(|| {
        format!(
            "chamadas: entradas={} recusadas={} salas_novas={} pacotes={} descartados={} mudancas_de_ip={} enderecos={} video_recusado={} avisos_sem_video={} salas_retiradas={}",
            v[0], v[1], v[2], v[3], v[4], v[5], v[6], v[7], v[8], v[9]
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qt_core::call::{join_payload, numbered_join_payload, parse_join_ok, CallKeys, MediaSession, RoomKeys};

    struct Side {
        media: MediaSession,
        room: RoomKeys,
        role: Role,
    }

    fn sides(offer: u8) -> (Side, Side) {
        let (o, a, id) = ([offer; 32], [2u8; 32], [3u8; 16]);
        let mk = |role| Side {
            media: MediaSession::new(CallKeys::derive(&o, &a, &id, role), 64).unwrap(),
            room: RoomKeys::derive(&o, &id),
            role,
        };
        (mk(Role::Caller), mk(Role::Callee))
    }

    fn seal(pubkey: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut p = vec![JOIN_KIND];
        p.extend(qt_transport::noise_n_seal(pubkey, JOIN_PROLOGUE, payload).unwrap());
        p
    }

    /// Pedido no formato antigo (apps ate a 1.1.x).
    fn join(pubkey: &[u8], s: &Side) -> Vec<u8> {
        seal(pubkey, &join_payload(s.role, &s.room)[..])
    }

    /// Pedido com numero.
    fn numbered(pubkey: &[u8], s: &Side, n: u64) -> Vec<u8> {
        seal(pubkey, &numbered_join_payload(s.role, &s.room, n)[..])
    }

    fn ep(port: u16) -> Endpoint {
        Endpoint::Udp(SocketAddr::from(([10, 0, 0, 1], port)))
    }

    fn ip() -> IpAddr {
        IpAddr::from([10, 0, 0, 1])
    }

    fn setup(limits: CallLimits) -> (CallRelay, Vec<u8>) {
        let k = qt_transport::generate_static_keypair().unwrap();
        (CallRelay::new(&k.private, limits), k.public)
    }

    #[test]
    fn entrar_e_falar_pelos_dois_lados() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, mut b) = sides(1);
        let t = Instant::now();
        assert_eq!((join(&pk, &a).len(), numbered(&pk, &a, 1).len()), (OLD_JOIN_LEN, JOIN_LEN));
        let out = r.handle(&join(&pk, &a), ep(1), ip(), t);
        assert_eq!(out.len(), 1);
        assert_eq!(parse_join_ok(&a.room, &out[0].1), Some(false));
        let out = r.handle(&join(&pk, &b), ep(2), ip(), t);
        // O Bob recebe "a Alice ja esta" e a Alice fica a saber que o Bob chegou.
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].0, parse_join_ok(&b.room, &out[0].1)), (ep(2), Some(true)));
        assert_eq!((out[1].0, parse_join_ok(&a.room, &out[1].1)), (ep(1), Some(true)));

        let p = a.media.seal(b"ola").unwrap();
        let out = r.handle(&p, ep(1), ip(), t);
        assert_eq!(out, vec![(ep(2), p.clone())]);
        assert_eq!(b.media.open(&out[0].1).unwrap().1, b"ola");
        let q = b.media.seal(b"ola!").unwrap();
        assert_eq!(r.handle(&q, ep(2), ip(), t), vec![(ep(1), q)]);
        assert_eq!(r.rooms(), 1);
    }

    #[test]
    fn pedidos_de_entrada_com_numero_so_contam_uma_vez() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, b) = sides(1);
        let t = Instant::now();
        let first = numbered(&pk, &a, 1);
        assert_eq!(r.handle(&first, ep(1), ip(), t).len(), 1);
        assert_eq!(r.handle(&numbered(&pk, &b, 1), ep(2), ip(), t).len(), 2, "cada lado tem a sua contagem");
        // O mesmo pedido, ou um com numero menor, nao muda nada, venha de onde vier.
        assert!(r.handle(&first, ep(3), ip(), t).is_empty());
        assert!(r.handle(&numbered(&pk, &a, 0), ep(3), ip(), t).is_empty());
        let voz = r.handle(&a.media.seal(b"1").unwrap(), ep(1), ip(), t);
        assert_eq!(voz[0].0, ep(2));
        assert_eq!(r.rooms[&a.room.room_id].slots[0].as_ref().unwrap().ep, ep(1));
        // Um numero maior muda o endereco (socket novo).
        assert_eq!(r.handle(&numbered(&pk, &a, 2), ep(4), ip(), t).len(), 1);
        assert_eq!(r.rooms[&a.room.room_id].slots[0].as_ref().unwrap().ep, ep(4));
        // O lado saiu (WebSocket fechado, por exemplo): a contagem fica com a sala.
        r.endpoint_gone(ep(4));
        assert!(r.handle(&numbered(&pk, &a, 2), ep(3), ip(), t).is_empty());
        assert_eq!(r.handle(&numbered(&pk, &a, 3), ep(5), ip(), t).len(), 1 + 1);
    }

    #[test]
    fn pedido_antigo_so_vale_para_quem_nunca_entrou_com_numero() {
        let (mut r, pk) = setup(CallLimits::default());
        let (a, b) = sides(1);
        let t = Instant::now();
        // App antiga: entra, repete e muda de endereco como sempre.
        assert_eq!(r.handle(&join(&pk, &a), ep(1), ip(), t).len(), 1);
        assert_eq!(r.handle(&join(&pk, &a), ep(6), ip(), t).len(), 1);
        // App nova do outro lado: com numero; o formato antigo ja nao a muda.
        assert_eq!(r.handle(&numbered(&pk, &b, 1), ep(2), ip(), t).len(), 2);
        assert!(r.handle(&join(&pk, &b), ep(3), ip(), t).is_empty());
        assert_eq!(r.rooms[&a.room.room_id].slots[1].as_ref().unwrap().ep, ep(2));
        // Quem entrou primeiro sem numero passa a contar assim que o enviar.
        assert_eq!(r.handle(&numbered(&pk, &a, 1), ep(6), ip(), t).len(), 1);
        assert!(r.handle(&join(&pk, &a), ep(7), ip(), t).is_empty());
    }

    #[test]
    fn salas_so_com_um_lado_saem_a_mais_antiga_primeiro() {
        let limits = CallLimits { max_half_open: 2, max_rooms: 3, rooms_per_ip: 100, joins_per_ip: 100, ..CallLimits::default() };
        let (mut r, pk) = setup(limits);
        let t = Instant::now();
        // Uma chamada com os dois lados.
        let (a, b) = sides(1);
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        // Duas salas so com um lado: a segunda enche o limite.
        let (c, _) = sides(2);
        let (d, _) = sides(3);
        r.handle(&join(&pk, &c), ep(3), ip(), t);
        r.handle(&join(&pk, &d), ep(4), ip(), t + Duration::from_secs(1));
        assert_eq!(r.rooms(), 3);
        // A seguinte tira a mais antiga so com um lado; a chamada fica.
        let (e, _) = sides(4);
        assert_eq!(r.handle(&join(&pk, &e), ep(5), ip(), t + Duration::from_secs(2)).len(), 1);
        assert_eq!(r.rooms(), 3);
        assert!(r.rooms.contains_key(&a.room.room_id), "a sala com os dois lados nunca sai");
        assert!(!r.rooms.contains_key(&c.room.room_id));
        assert!(r.rooms.contains_key(&d.room.room_id));
        assert_eq!(r.rooms_by_ip[&ip()], 3);
        // Quem foi retirado volta a pedir e a sala reaparece.
        assert_eq!(r.handle(&join(&pk, &c), ep(3), ip(), t + Duration::from_secs(3)).len(), 1);
        assert!(r.rooms.contains_key(&c.room.room_id));
    }

    #[test]
    fn so_chamadas_cheias_nao_cabe_mais_nenhuma() {
        let limits = CallLimits { max_half_open: 1, max_rooms: 1, ..CallLimits::default() };
        let (mut r, pk) = setup(limits);
        let t = Instant::now();
        let (a, b) = sides(1);
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let (c, _) = sides(2);
        assert!(r.handle(&join(&pk, &c), ep(3), ip(), t).is_empty());
        assert_eq!(r.rooms(), 1);
    }

    #[test]
    fn pedidos_de_entrada_limitados_em_todo_o_relay() {
        let (mut r, pk) = setup(CallLimits { joins_per_sec: 2, ..CallLimits::default() });
        let t = Instant::now();
        let ips: Vec<IpAddr> = (1..=3).map(|i| IpAddr::from([10, 0, 0, i])).collect();
        for (i, a) in ips.iter().enumerate() {
            let (s, _) = sides(10 + i as u8);
            let out = r.handle(&join(&pk, &s), ep(1 + i as u16), *a, t);
            assert_eq!(out.is_empty(), i == 2, "{i}");
        }
        // Um segundo depois ha vaga outra vez.
        let (s, _) = sides(30);
        assert_eq!(r.handle(&join(&pk, &s), ep(9), ips[2], t + Duration::from_secs(1)).len(), 1);
    }

    #[test]
    fn so_pedidos_validos_contam_no_limite_de_todo_o_relay() {
        let (mut r, pk) = setup(CallLimits { joins_per_sec: 2, ..CallLimits::default() });
        let outra = qt_transport::generate_static_keypair().unwrap().public;
        let t = Instant::now();
        let de = |i: u8| IpAddr::from([10, 0, 1, i]);
        let (a, b) = sides(1);
        // Pedidos que nao decifram, muito acima do limite de entradas: os validos entram na mesma.
        for i in 0..15 {
            assert!(r.handle(&join(&outra, &a), ep(100 + i as u16), de(i), t).is_empty());
        }
        assert_eq!(r.handle(&join(&pk, &a), ep(1), de(50), t).len(), 1);
        assert_eq!(r.handle(&join(&pk, &b), ep(2), de(51), t).len(), 2);
        // O mesmo com "que endereco ves?" de uma sala com a etiqueta errada.
        let t = t + Duration::from_secs(1);
        let mut errado = qt_core::call::addr_request(&a.room, 9);
        *errado.last_mut().unwrap() ^= 1;
        for i in 0..15 {
            assert!(r.handle(&errado, ep(100 + i as u16), de(i), t).is_empty());
        }
        assert_eq!(r.handle(&qt_core::call::addr_request(&a.room, 9), ep(1), de(50), t).len(), 1);
        // Decifrar tambem tem limite, para o audio de quem esta em chamada nao esperar.
        let t = t + Duration::from_secs(1);
        let aceites = (0..60).filter(|i| r.join_gate(de(*i), t)).count();
        assert_eq!(aceites, 2 * TRIES_PER_JOIN as usize);
    }

    #[test]
    fn pacote_de_voz_acima_do_teto_nao_passa() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, b) = sides(1);
        let t = Instant::now();
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let p = a.media.seal(b"x").unwrap();
        assert_eq!(p.len(), MEDIA_OVERHEAD + 64, "o tamanho das apps cabe no teto");
        assert_eq!(r.handle(&p, ep(1), ip(), t).len(), 1);
        let mut big = p.clone();
        big.resize(CallLimits::default().max_packet + 1, 0);
        assert!(r.handle(&big, ep(1), ip(), t).is_empty());
    }

    #[test]
    fn sem_entrar_ou_com_etiqueta_errada_nada_passa() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, b) = sides(1);
        let t = Instant::now();
        // Audio antes de entrar: a sala nem existe.
        assert!(r.handle(&a.media.seal(b"x").unwrap(), ep(1), ip(), t).is_empty());
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let mut p = a.media.seal(b"x").unwrap();
        let n = p.len();
        p[n - 1] ^= 1;
        assert!(r.handle(&p, ep(1), ip(), t).is_empty());
        // Pedido de entrada para outra chave de relay: nao abre.
        let outra = qt_transport::generate_static_keypair().unwrap();
        let (c, _) = sides(9);
        assert!(r.handle(&join(&outra.public, &c), ep(3), ip(), t).is_empty());
        // Lixo e pacotes demasiado grandes.
        assert!(r.handle(&[0x20; 10], ep(3), ip(), t).is_empty());
        assert!(r.handle(&vec![0x10; MAX_PACKET + 1], ep(3), ip(), t).is_empty());
    }

    #[test]
    fn mudar_de_ip_so_com_pacote_novo() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, b) = sides(1);
        let t = Instant::now();
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let p0 = a.media.seal(b"0").unwrap();
        let p1 = a.media.seal(b"1").unwrap();
        r.handle(&p1, ep(1), ip(), t);
        // Alguem repete de outro sitio um pacote antigo (ou o mesmo): nao desvia a sala.
        assert!(r.handle(&p0, ep(66), ip(), t).is_empty());
        assert!(r.handle(&p1, ep(66), ip(), t).is_empty());
        // A Alice passa para o 4G: o pacote seguinte, com etiqueta valida, muda o endereco.
        let p2 = a.media.seal(b"2").unwrap();
        assert_eq!(r.handle(&p2, ep(7), ip(), t).len(), 1);
        // A resposta do Bob ja vai para o endereco novo.
        let (_, mut b2) = sides(1);
        let q = b2.media.seal(b"q").unwrap();
        assert_eq!(r.handle(&q, ep(2), ip(), t)[0].0, ep(7));
        // E o endereco antigo deixou de contar.
        let p_old = a.media.seal(b"3").unwrap();
        assert_eq!(r.handle(&p_old, ep(1), ip(), t).len(), 1, "pacote mais novo do endereco antigo volta a mudar");
        let _ = b;
    }

    #[test]
    fn limite_de_pacotes_por_segundo() {
        let limits = CallLimits { packets_per_sec: 10, ..Default::default() };
        let (mut r, pk) = setup(limits);
        let (mut a, b) = sides(1);
        let t = Instant::now();
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let passed = (0..30).filter(|_| !r.handle(&a.media.seal(b"x").unwrap(), ep(1), ip(), t).is_empty()).count();
        assert_eq!(passed, 10);
        let later = t + Duration::from_secs(1);
        assert!(!r.handle(&a.media.seal(b"x").unwrap(), ep(1), ip(), later).is_empty());
    }

    #[test]
    fn salas_por_ip_e_entradas_por_ip() {
        let limits = CallLimits { rooms_per_ip: 2, joins_per_ip: 5, ..Default::default() };
        let (mut r, pk) = setup(limits);
        let t = Instant::now();
        for i in 0..2u8 {
            let (a, _) = sides(10 + i);
            assert_eq!(r.handle(&join(&pk, &a), ep(1), ip(), t).len(), 1);
        }
        let (a, _) = sides(20);
        assert!(r.handle(&join(&pk, &a), ep(1), ip(), t).is_empty(), "terceira sala do mesmo IP");
        // Outro IP pode.
        let other = IpAddr::from([10, 0, 0, 2]);
        assert_eq!(r.handle(&join(&pk, &a), ep(9), other, t).len(), 1);
        // Mais de 5 pedidos em 10 s do mesmo IP: recusados (ja foram 3).
        let (x, _) = sides(10);
        assert_eq!(r.handle(&join(&pk, &x), ep(1), ip(), t).len(), 1);
        assert_eq!(r.handle(&join(&pk, &x), ep(1), ip(), t).len(), 1);
        assert!(r.handle(&join(&pk, &x), ep(1), ip(), t).is_empty());
        let later = t + Duration::from_secs(11);
        assert_eq!(r.handle(&join(&pk, &x), ep(1), ip(), later).len(), 1);
    }

    #[test]
    fn salas_abandonadas_fecham() {
        let (mut r, pk) = setup(CallLimits::default());
        let t = Instant::now();
        let (a, b) = sides(1);
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        // So um lado: fecha aos 60 s mesmo que repita o pedido.
        r.handle(&join(&pk, &a), ep(1), ip(), t + Duration::from_secs(25));
        r.handle(&join(&pk, &a), ep(1), ip(), t + Duration::from_secs(50));
        assert_eq!(r.sweep(t + Duration::from_secs(55)), 0);
        assert_eq!(r.sweep(t + Duration::from_secs(61)), 1);
        // Dois lados e silencio: fecha aos 30 s sem pacotes.
        let t2 = t + Duration::from_secs(100);
        r.handle(&join(&pk, &a), ep(1), ip(), t2);
        r.handle(&join(&pk, &b), ep(2), ip(), t2);
        assert_eq!(r.sweep(t2 + Duration::from_secs(29)), 0);
        assert_eq!(r.sweep(t2 + Duration::from_secs(31)), 1);
        assert_eq!(r.rooms(), 0);
        assert!(r.rooms_by_ip.is_empty());
    }

    #[test]
    fn resposta_nunca_maior_que_o_pedido() {
        let (mut r, pk) = setup(CallLimits::default());
        let (a, _) = sides(1);
        let p = join(&pk, &a);
        let out = r.handle(&p, ep(1), ip(), Instant::now());
        assert!(out[0].1.len() < p.len());
    }

    #[test]
    fn endereco_visto_so_para_salas_abertas() {
        use qt_core::call::{addr_request, parse_addr_ok};
        let (mut r, pk) = setup(CallLimits::default());
        let (a, _) = sides(1);
        let t = Instant::now();
        let req = addr_request(&a.room, 9);
        // Sem sala: nada (o relay nao serve de STUN publico).
        assert!(r.handle(&req, ep(1), ip(), t).is_empty());
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        let out = r.handle(&req, ep(5), ip(), t);
        assert_eq!(out.len(), 1);
        assert!(out[0].1.len() < req.len(), "resposta menor que o pedido");
        let Endpoint::Udp(seen) = ep(5) else { unreachable!() };
        assert_eq!((out[0].0, parse_addr_ok(&a.room, &out[0].1)), (ep(5), Some((9, seen))));
        // Etiqueta de outra sala ou pela ligacao WebSocket: nada.
        let (c, _) = sides(2);
        let mut forged = addr_request(&c.room, 9);
        forged[1..9].copy_from_slice(&a.room.room_id);
        assert!(r.handle(&forged, ep(5), ip(), t).is_empty());
        assert!(r.handle(&req, Endpoint::Ws(1), ip(), t).is_empty());
        // Nao muda o endereco do lado na sala (nao e audio).
        assert_eq!(r.rooms[&a.room.room_id].slots[0].as_ref().map(|s| s.ep), Some(ep(1)));
    }

    /// Video das apps antigas (0.9.37 a 0.9.52): nunca passa. Quem o envia recebe "sem video pelo
    /// relay" (modo 2), no maximo de 5 em 5 s; o audio continua a passar.
    #[test]
    fn video_nunca_passa_e_quem_envia_ouve_sem_video() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, mut b) = sides(1);
        let t = Instant::now();
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        let mut va = a.media.video().unwrap();
        let p = va.seal(&[7u8; 1000]).unwrap();
        // So o aviso, para quem enviou; nada para o outro lado.
        let out = r.handle(&p, ep(1), ip(), t);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].0, qt_core::call::parse_relay_video_notice(&a.room, &out[0].1)), (ep(1), Some(RelayVideo::Denied)));
        assert!(out[0].1.len() < p.len(), "resposta menor que o pedido");
        // Mais video logo a seguir (imagens e relatorios pequenos): nada, nem aviso.
        for body in [&[7u8; 1000][..], &[1u8; 10][..]] {
            assert!(r.handle(&va.seal(body).unwrap(), ep(1), ip(), t + Duration::from_secs(1)).is_empty());
        }
        // 5 s depois: outro aviso.
        let out = r.handle(&va.seal(&[7u8; 10]).unwrap(), ep(1), ip(), t + Duration::from_secs(5));
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, ep(1));
        // Do outro lado tambem nunca passa.
        let mut vb = b.media.video().unwrap();
        let out = r.handle(&vb.seal(&[7u8; 1000]).unwrap(), ep(2), ip(), t);
        assert_eq!(out.iter().map(|x| x.0).collect::<Vec<_>>(), vec![ep(2)]);
        // Sem resposta: de outro endereco, com etiqueta errada, de uma sala que nao existe ou
        // com tamanho invalido.
        assert!(r.handle(&va.seal(b"x").unwrap(), ep(9), ip(), t + Duration::from_secs(20)).is_empty());
        let mut bad = va.seal(b"x").unwrap();
        let n = bad.len();
        bad[n - 1] ^= 1;
        assert!(r.handle(&bad, ep(1), ip(), t + Duration::from_secs(30)).is_empty());
        let (mut c, _) = sides(5);
        assert!(r.handle(&c.media.video().unwrap().seal(b"x").unwrap(), ep(1), ip(), t).is_empty());
        assert!(r.handle(&p[..p.len() - 3], ep(1), ip(), t + Duration::from_secs(40)).is_empty());
        // O audio continua a passar.
        let (mut a2, _) = sides(1);
        assert_eq!(r.handle(&a2.media.seal(b"voz").unwrap(), ep(1), ip(), t).len(), 1);
        assert_eq!((r.stats.video_refused.load(Relaxed), r.stats.video_notices.load(Relaxed)), (9, 3));
    }

    /// Pacotes das fichas das apps antigas (resgate `0x25`, chave do mes `0x27`): sem resposta,
    /// e a sala continua (a voz passa).
    #[test]
    fn pacotes_das_fichas_das_apps_antigas_sem_resposta() {
        let (mut r, pk) = setup(CallLimits::default());
        let (mut a, b) = sides(1);
        let t = Instant::now();
        r.handle(&join(&pk, &a), ep(1), ip(), t);
        r.handle(&join(&pk, &b), ep(2), ip(), t);
        // Os tamanhos exatos que as apps antigas usavam: resgate (Noise_N + 210 bytes) e pedido
        // da chave (64 bytes, com a sala no inicio).
        let mut redeem = vec![0x25u8];
        redeem.extend(qt_transport::noise_n_seal(&pk, b"QT-CALL-FICHA-v1", &[0u8; 210]).unwrap());
        let mut key_req = vec![0x27u8; 64];
        key_req[1..9].copy_from_slice(&a.room.room_id);
        for p in [&redeem, &key_req] {
            assert!(r.handle(p, ep(1), ip(), t).is_empty());
        }
        assert_eq!(r.handle(&a.media.seal(b"voz").unwrap(), ep(1), ip(), t).len(), 1);
    }
}
