//! Chamadas de voz 1 a 1: sinalizacao dentro do Double Ratchet (tipo 11).
//!
//! DESENHO (ver docs/protocol-spec.md, seccao 18):
//!   * A oferta, o "a tocar", a resposta e o desligar vao como mensagens cifradas
//!     iguais as outras (envelope v3 com enchimento): o relay nao sabe que e uma
//!     chamada pelo conteudo. A oferta e o cancelamento antes de atender tocam a
//!     campainha marcada como chamada (`CallWake`): assim uma app fechada com o
//!     bloqueio ativo toca ou para sem decifrar nada (aprovado a 19/10/2026; o relay e a
//!     Google ficam a saber o momento de uma chamada). O resto vai `silent`.
//!   * Cada lado contribui 32 bytes aleatorios (oferta e resposta). As chaves do
//!     audio, o codigo da sala e a chave do relay saem dai (`qt_core::call`).
//!   * Tudo fica SO em memoria (nada em disco). Uma chamada de cada vez.
//!   * O audio comeca SEMPRE pelo relay. LIGACAO DIRETA (P2P, fase 5) AUTOMATICA, ja na
//!     primeira chamada, so depois de atender e so se, DESTE lado, o outro estiver nos
//!     contactos (`call_contacts_sync`) e nao bloqueado (`p2p_allowed`). Sem janela de aviso,
//!     opcao, verificacao, QR nem codigos. Cada lado ve o IP do outro (protocol-spec, threat model):
//!       1. cada lado que cumpre a regra envia "posso" (op 5, sem enderecos);
//!       2. so quem enviou "posso" E recebeu o "posso" do outro envia os seus enderecos
//!          (op 6). Assim so ha enderecos entre contactos MUTUOS: quem nao tem o outro nos
//!          contactos (ou o bloqueou) nunca envia "posso";
//!       3. os enderecos recebidos so vao para o motor de quem enviou "posso" (a regra
//!          volta a ser verificada nesse momento).
//!   * Contacto apagado, bloqueado ou tirado dos contactos a meio de uma chamada: o audio
//!     volta logo ao relay e os meus enderecos ja nao saem.
//!   * O motor (`qt_call::engine`) tenta o caminho direto e, se falhar, fica no relay sem
//!     cortar a chamada. Uma versao antiga da app ignora as ops 5 e 6: fica no relay.
//!   * VIDEO (fase 5a). Depois de atender, quem tem motor de video envia "tenho video" (op
//!     7); o botao da camara so aparece se o outro tambem disse (`call_video_supported`). O
//!     estado do video vai na op 8 (camara ligada, aceito o teu video, recusei o teu pedido).
//!     CONSENTIMENTO: o video de A so sai quando B aceitou ver (`call_video_respond`); quem
//!     recebe nem le video que nao aceitou. Ligar a propria camara aceita o video do outro.
//!     Uma app antiga ignora as ops 7 e 8: so voz, sem erro.
//!   * VIDEOCHAMADA (botao da conversa): `call_start_video` envia, logo a seguir a oferta, a
//!     op 7 com "videochamada" (`CAP_VIDEO_CALL`): quem recebe ve "Videochamada de [Nome]"
//!     (`call_is_video`). A camara de quem liga comeca ligada; depois de atender o pedido
//!     segue sozinho (op 8) e quem atendeu escolhe se ve, como num pedido normal.
//!   * ANUNCIO "tenho video" fora de uma chamada (op 7 com o call_id fixo `CAPS_ANNOUNCE_ID`):
//!     uma vez por contacto (`call_contacts_sync`), para o botao da videochamada so aparecer
//!     a quem tem video (`call_video_contacts`). Desde a 1.4.0 diz tambem que esta app abre
//!     envelopes fechados por inteiro (`CAP_SEALED_V3`), para as conversas que ja existiam.
//!   * Ligamos os dois ao mesmo tempo um ao outro: fica a chamada com o call_id menor;
//!     quem tinha a outra recebe `Ended(Cancelled)` dela e `Incoming` da que fica.
//!   * So contactos (`call_contacts_sync`) fazem tocar. Uma oferta de outra pessoa e recusada
//!     logo, sem ocupar a linha e sem evento para a app; a excecao e quem eu proprio estou a
//!     chamar (os dois a ligar ao mesmo tempo).
//!   * A rede muda a meio (Wi-Fi para 4G): o motor recolhe outra vez os enderecos e, se forem
//!     outros, vai uma op 6 nova, com a mesma regra. No maximo `MAX_ADDR_LISTS` por chamada em
//!     cada sentido. Uma app antiga so le a primeira.
//!
//! FORMATO: payload v1, tipo 11; `msg_id` = `call_id` (uma versao antiga da app mostra
//! "atualiza a app" uma vez por chamada). Corpo: [1 op][16 call_id] e:
//!   op 1 oferta:   [32 offer_secret][2 pad BE] e, opcional (federacao, fase 4), [1 n][n nome]: o
//!                  relay das chamadas a usar, o de quem liga. So vai quando quem liga NAO esta no
//!                  relay principal da lista das apps; sem ele, os dois usam o principal. Uma app
//!                  antiga ignora uma oferta com nome (so acontece com contas noutro relay).
//!   op 2 resposta: [32 answer_secret]
//!   op 3 desligar: [1 motivo] (1 desligou, 2 recusou, 3 ocupado, 4 sem resposta, 5 cancelou)
//!                  (o 6, "chegou tarde", so existe localmente e nunca e enviado)
//!   op 4 a tocar:  (vazio)
//!   op 5 posso ligar direto: (vazio)               (so depois de atender)
//!   op 6 enderecos: [1 n, 1..=5][n x 19 endereco]  (`qt_core::call::encode_addr`)
//!   op 7 capacidades: [1 bit0 = video, bit1 = videochamada] (depois de atender; antes de
//!                  atender so de quem liga, com bit1; fora de uma chamada = anuncio)
//!   op 8 video: [2 seq BE][1 bit0 camara ligada, bit1 aceito o teu video, bit2 recusei]

use std::collections::VecDeque;
use std::net::SocketAddr;

// `encode_addr` e os dois `may_*`: so com o motor das chamadas (`calls`).
#[cfg_attr(not(feature = "calls"), allow(unused_imports))]
use qt_core::call::{
    decode_addr, encode_addr, numbered_join_payload, parse_join_ok, CallKeys, MediaSession, Role, RoomKeys, ADDR_BYTES, JOIN_KIND,
    JOIN_PROLOGUE, MAX_PAD, MIN_PAD,
};
use qt_storage as st;
use qt_storage::messages as hm;
use zeroize::Zeroizing;

use crate::client::{bad, hex, unhex, QtClient, QtError};
use crate::history::{is_blocked_in, now_ms, CallWake, OutboxItem, ReceiveResult, HDR, PAYLOAD_V1};

pub(crate) const T_CALL: u8 = 11;
const OP_OFFER: u8 = 1;
const OP_ANSWER: u8 = 2;
const OP_HANGUP: u8 = 3;
const OP_RINGING: u8 = 4;
const OP_P2P_READY: u8 = 5;
const OP_P2P_ADDRS: u8 = 6;
const OP_CAPS: u8 = 7;
const OP_VIDEO: u8 = 8;
const CAP_VIDEO: u8 = 1;
/// Op 7 de quem liga, logo a seguir a oferta: videochamada (a camara de quem liga comeca ligada).
const CAP_VIDEO_CALL: u8 = 2;
/// Esta app abre envelopes fechados por inteiro (ver `peer_ids::opens_v3`). Vai em todas as ops 7; as
/// apps ate a 1.3.0 so leem as duas marcas de cima.
const CAP_SEALED_V3: u8 = 4;
/// call_id da op 7 fora de uma chamada (anuncio "tenho video"). Fixo: uma app sem chamadas
/// mostra "atualiza a app" uma so vez; uma app com chamadas ignora-a (nao e a chamada atual).
const CAPS_ANNOUNCE_ID: [u8; 16] = *b"QT-CAPS-v1\0\0\0\0\0\0";
const V_CAMERA: u8 = 1;
const V_ACCEPT: u8 = 2;
const V_DECLINED: u8 = 4;

/// Maximo de enderecos numa mensagem op 6: o corpo do tipo 11 tem no maximo 128 bytes
/// (`history.rs`), e 17 + 1 + 5 x 19 = 113. O motor da primeiro o IP publico.
pub const MAX_P2P_ADDRS: usize = 5;
const _: () = assert!(17 + 1 + MAX_P2P_ADDRS * ADDR_BYTES <= 128);
/// Listas de enderecos por chamada, em cada sentido (uma por mudanca de rede).
pub(crate) const MAX_ADDR_LISTS: u8 = 20;
/// Um sinal de chamada que nao saiu neste prazo ja nao serve para nada.
const SIGNAL_TTL_MS: i64 = 2 * 60 * 1000;
/// Esta nos meus contactos (a lista e da app: `call_contacts_sync`).
pub(crate) const KV_CONTACT: &str = "call:contact:";
/// Resposta a antiga janela de aviso da ligacao direta (0005). Ja nao se usa: apagada no
/// `call_contacts_sync` (o P2P e automatico entre contactos mutuos desde o 0006).
const KV_DIRECT_OLD: &str = "call:direct:";
/// O contacto disse que tem video (anuncio ou numa chamada).
const KV_PEER_VIDEO: &str = "call:video:";
/// O que ja anunciei a este contacto (o byte das capacidades).
const KV_CAPS_SENT: &str = "call:caps:sent:";
/// Uma chamada atendida que durou isto sem a op 7 do outro: ele deixou de ter video (ex.:
/// passou a conta para um telemovel sem video). O botao da videochamada desaparece.
const NO_CAPS_AFTER_MS: i64 = 10_000;

/// Uma oferta que chega mais tarde do que isto (ficou na fila do relay) ja nao toca:
/// fica como chamada perdida.
pub const OFFER_TTL_MS: i64 = 45_000;
/// Sem resposta ao fim disto, quem liga desiste (e quem recebe deixa de tocar).
pub const RING_TIMEOUT_MS: i64 = 45_000;
/// Tamanho fixo do frame cifrado (fase 1). A fase do audio afina este valor.
pub const DEFAULT_PAD: u16 = 128;
const MAX_EVENTS: usize = 64;
/// Chamadas terminadas de que ainda nos lembramos (para ignorar respostas atrasadas).
const MAX_ENDED: usize = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum CallEndReason {
    /// Alguem desligou uma chamada atendida.
    Hangup,
    /// Quem recebeu recusou.
    Rejected,
    /// Quem recebeu ja estava noutra chamada.
    Busy,
    /// Ninguem atendeu a tempo.
    NoAnswer,
    /// Quem ligou desistiu antes de atenderem (do lado de quem recebe: chamada perdida).
    Cancelled,
    /// A oferta chegou tarde demais (telemovel sem rede): chamada perdida.
    Expired,
    /// Passou a chamada de grupo (0.9.71, "Adicionar a ligacao"): sem ecra de "terminada".
    Group,
}

impl CallEndReason {
    fn to_byte(self) -> u8 {
        match self {
            CallEndReason::Hangup => 1,
            CallEndReason::Rejected => 2,
            CallEndReason::Busy => 3,
            CallEndReason::NoAnswer => 4,
            CallEndReason::Cancelled => 5,
            CallEndReason::Expired => 6,
            // Nunca vai na rede: do outro lado acaba com o convite do grupo.
            CallEndReason::Group => 1,
        }
    }
    fn from_byte(b: u8) -> Option<Self> {
        Some(match b {
            1 => CallEndReason::Hangup,
            2 => CallEndReason::Rejected,
            3 => CallEndReason::Busy,
            4 => CallEndReason::NoAnswer,
            5 => CallEndReason::Cancelled,
            6 => CallEndReason::Expired,
            _ => return None,
        })
    }
}

/// O que aconteceu as chamadas desde a ultima vez (`call_events`).
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Enum)]
pub enum CallEvent {
    /// Alguem esta a ligar-me: mostrar o ecra de chamada (atender / recusar).
    Incoming { call_id: String, contact_id: String },
    /// O telemovel de quem chamei esta a tocar.
    Ringing { call_id: String },
    /// Atenderam (do meu lado ou do outro): o audio pode comecar.
    Answered { call_id: String },
    /// A chamada acabou (ou nunca chegou a tocar).
    Ended { call_id: String, contact_id: String, reason: CallEndReason },
    /// Video: o outro lado disse que tem video (`supported`) ou mudou o estado dele.
    /// `peer_camera` sem eu ter aceitado = pedido ("[Nome] quer mostrar video").
    Video { call_id: String, supported: bool, peer_camera: bool, peer_accepts: bool, peer_declined: bool },
}

/// Resposta ao pedido de video do outro lado.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum VideoResponse {
    /// Ver o video dele (a minha camara fica como esta).
    View,
    /// Ver e ligar tambem a minha camara.
    ViewAndCamera,
    /// Agora nao: nada do video dele chega a este telemovel.
    NotNow,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct CallStart {
    pub call_id: String,
    /// A oferta, ja na outbox: enviar ja ao relay (toca a campainha).
    pub item: OutboxItem,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MediaFrame {
    /// Numero do pacote (para ordenar no jitter buffer).
    pub counter: u64,
    pub frame: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    /// Liguei; espero resposta.
    Outgoing,
    /// Estao a ligar-me; ainda nao atendi.
    Incoming,
    /// Atendida: ha chaves de audio.
    Active,
}

struct Call {
    id: [u8; 16],
    contact: String,
    state: State,
    role: Role,
    offer_secret: Zeroizing<[u8; 32]>,
    /// Sala no relay (so depende da oferta): da para entrar enquanto toca.
    room: RoomKeys,
    pad: u16,
    since: i64,
    /// So para quem liga: o id da oferta na outbox (para a tirar se cancelar antes de sair).
    offer_outbox: Option<[u8; 16]>,
    media: Option<MediaSession>,
    /// O motor de audio (feature `calls`), se a app ja o arrancou: recebe as chaves do
    /// audio quando a chamada e atendida e para quando acaba.
    #[cfg(feature = "calls")]
    audio: Option<std::sync::Arc<crate::call_audio::CallAudio>>,
    p2p: P2p,
    video: VideoSig,
    /// Relay das chamadas desta chamada (federacao): o de quem liga. `None`: o principal.
    relay: Option<String>,
    /// Numero do ultimo pedido de entrada na sala deste lado (`qt_call::engine::JoinTicket`).
    joins: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

/// Video desta chamada (ver o inicio do ficheiro).
#[derive(Default)]
struct VideoSig {
    caps_sent: bool,
    peer_caps: bool,
    /// Videochamada (botao da conversa): a camara de quem liga comeca ligada.
    video_call: bool,
    /// A minha camara ligada (quero mostrar video).
    camera: bool,
    /// Aceito o video do outro.
    accept: bool,
    /// Recusei o pedido atual do outro.
    declined: bool,
    seq_out: u16,
    peer_camera: bool,
    peer_accept: bool,
    peer_declined: bool,
    peer_seq: Option<u16>,
}

impl VideoSig {
    fn flags(&self) -> u8 {
        (self.camera as u8 * V_CAMERA) | (self.accept as u8 * V_ACCEPT) | (self.declined as u8 * V_DECLINED)
    }
    /// Envio autorizado: a minha camara ligada E o outro aceitou ver.
    #[cfg_attr(not(feature = "calls"), allow(dead_code))]
    fn may_send(&self) -> bool {
        self.camera && self.peer_accept
    }
    /// Rececao autorizada: aceitei E a camara dele esta ligada.
    #[cfg_attr(not(feature = "calls"), allow(dead_code))]
    fn may_receive(&self) -> bool {
        self.accept && self.peer_camera
    }
}

/// Ligacao direta desta chamada (ver o inicio do ficheiro).
#[derive(Default)]
struct P2p {
    /// Enviei "posso" (op 5): atendida e a regra cumprida deste lado.
    ready_sent: bool,
    /// O outro lado enviou "posso".
    peer_ready: bool,
    /// Os ultimos enderecos que enviei (ou desisti: sem enderecos).
    addrs: SentAddrs,
    /// Os ultimos enderecos do outro lado, e quantas listas ja enviou.
    peer_addrs: Option<Vec<SocketAddr>>,
    peer_lists: u8,
}

/// Os meus enderecos ja enviados ao outro lado: so se voltam a enviar se mudarem.
#[derive(Default)]
pub(crate) struct SentAddrs {
    last: Option<Vec<SocketAddr>>,
    #[cfg_attr(not(feature = "calls"), allow(dead_code))]
    lists: u8,
}

impl SentAddrs {
    /// `local` e outra lista e ainda se pode enviar? Se sim, fica como a ultima enviada (vazia:
    /// nao ha nada para enviar).
    #[cfg_attr(not(feature = "calls"), allow(dead_code))]
    pub(crate) fn changed(&mut self, local: &[SocketAddr]) -> bool {
        if self.lists >= MAX_ADDR_LISTS || self.last.as_deref() == Some(local) {
            return false;
        }
        self.last = Some(local.to_vec());
        if local.is_empty() {
            return false;
        }
        self.lists += 1;
        true
    }

    /// A regra deixou de se cumprir: nesta chamada nao sai mais nenhuma.
    fn stop(&mut self) {
        self.lists = MAX_ADDR_LISTS;
        self.last.get_or_insert_with(Vec::new);
    }
}

impl Call {
    /// Chamada atendida: as chaves vao para o motor de audio (se ja existir) ou ficam aqui.
    fn set_media(&mut self, media: MediaSession) {
        #[cfg(feature = "calls")]
        if let Some(a) = &self.audio {
            a.attach(media);
            return;
        }
        self.media = Some(media);
    }
}

#[derive(Default)]
pub(crate) struct Calls {
    cur: Option<Call>,
    /// O meu relay, quando nao e o principal (`call_set_relay`): vai nas minhas ofertas (e nas
    /// das pernas das chamadas de grupo).
    pub(crate) own_relay: Option<String>,
    events: VecDeque<CallEvent>,
    ended: VecDeque<[u8; 16]>,
    /// So para testes: faz de app antiga (nunca diz que tem video).
    #[cfg(test)]
    no_video_caps: bool,
}

impl Calls {
    /// Ha uma chamada (a tocar ou atendida)?
    pub(crate) fn in_call(&self) -> bool {
        self.cur.is_some()
    }

    /// O nucleo vai fechar: o motor da chamada para (ver `Drop for QtClient`).
    #[cfg(feature = "calls")]
    pub(crate) fn stop_media(&self) {
        if let Some(a) = self.cur.as_ref().and_then(|k| k.audio.as_ref()) {
            a.stop();
        }
    }

    /// Ja ha motor para a chamada `id`?
    #[cfg(feature = "calls")]
    pub(crate) fn has_engine(&self, id: &[u8; 16]) -> bool {
        self.cur.as_ref().is_some_and(|k| &k.id == id && k.audio.is_some())
    }

    fn push(&mut self, e: CallEvent) {
        if self.events.len() >= MAX_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(e);
    }
    fn remember_ended(&mut self, id: [u8; 16]) {
        if self.ended.len() >= MAX_ENDED {
            self.ended.pop_front();
        }
        self.ended.push_back(id);
    }
    /// A chamada a dois ATENDIDA com `peer` passa a chamada de grupo: acaba deste lado sem
    /// avisar o outro (ele recebe o convite do grupo e faz o mesmo). Fica no historico como
    /// uma chamada atendida. Devolve se havia essa chamada.
    /// A chamada a dois atendida com `peer` passa a chamada de grupo: acaba aqui, sem "desligou".
    /// Devolve o estado da minha camara nela (`None`: nao havia essa chamada). A nota no historico
    /// nao decide nada: a passagem faz-se mesmo que ela falhe.
    pub(crate) fn detach_for_group(&mut self, c: &st::rusqlite::Connection, peer: &str) -> Option<bool> {
        let k = self.cur.as_ref().filter(|k| k.state == State::Active && k.contact == peer)?;
        let camera = k.video.camera;
        let _ = note_answered_end(c, k);
        self.end_current(CallEndReason::Group);
        Some(camera)
    }

    /// Com quem e a chamada a dois atendida, se houver.
    pub(crate) fn active_peer(&self) -> Option<String> {
        self.cur.as_ref().filter(|k| k.state == State::Active).map(|k| k.contact.clone())
    }

    fn end_current(&mut self, reason: CallEndReason) {
        if let Some(call) = self.cur.take() {
            #[cfg(feature = "calls")]
            if let Some(a) = &call.audio {
                a.stop();
            }
            self.remember_ended(call.id);
            self.push(CallEvent::Ended { call_id: hex(&call.id), contact_id: call.contact, reason });
        }
    }
}

fn random<const N: usize>() -> Result<[u8; N], QtError> {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).map_err(|_| QtError::Crypto)?;
    Ok(b)
}

fn parse_call_id(s: &str) -> Result<[u8; 16], QtError> {
    unhex(s).and_then(|b| b.try_into().ok()).ok_or_else(|| bad("call_id"))
}

fn encode(op: u8, call_id: &[u8; 16], extra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HDR + 17 + extra.len());
    out.push(PAYLOAD_V1);
    out.push(T_CALL);
    out.extend_from_slice(call_id);
    out.extend_from_slice(&now_ms().to_be_bytes());
    out.push(op);
    out.extend_from_slice(call_id);
    out.extend_from_slice(extra);
    out
}

/// Nome de relay valido: a-z, 0-9 e -, de 1 a 32 (como em `/etc/qt/federacao.json`).
fn relay_name_ok(n: &[u8]) -> bool {
    (1..=32).contains(&n.len()) && n.iter().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// O que vem depois de `[32 offer_secret][2 pad]` na oferta: nada (`Some(None)`) ou
/// `[1 n][n nome]` (`Some(Some(nome))`). `None`: formato invalido (a oferta e ignorada).
fn offer_relay(tail: &[u8]) -> Option<Option<String>> {
    match tail {
        [] => Some(None),
        [n, name @ ..] if *n as usize == name.len() && relay_name_ok(name) => {
            Some(Some(String::from_utf8(name.to_vec()).ok()?))
        }
        _ => None,
    }
}

/// Uma oferta enviada a `sent_at` ainda pode tocar agora? Um relogio adiantado do
/// outro lado nao estica o prazo.
pub(crate) fn offer_fresh(sent_at: i64, now: i64) -> bool {
    sent_at.min(now) + OFFER_TTL_MS > now
}

/// Cifra uma mensagem de chamada para `cid` e poe-na na outbox. `wake`: a oferta e o
/// cancelamento antes de atender tocam a campainha marcada; o resto vai `silent`.
pub(crate) fn queue(client: &QtClient, c: &st::rusqlite::Connection, cid: &str, plain: &[u8], wake: Option<CallWake>) -> Result<OutboxItem, QtError> {
    queue_until(client, c, cid, plain, wake, now_ms() + SIGNAL_TTL_MS)
}

/// `expires_ms`: ate quando vale a pena enviar (0 = sem prazo).
fn queue_until(client: &QtClient, c: &st::rusqlite::Connection, cid: &str, plain: &[u8], wake: Option<CallWake>, expires_ms: i64) -> Result<OutboxItem, QtError> {
    let id = random::<16>()?;
    let blob = client.seal_with(c, cid, plain)?;
    let kind = match wake {
        Some(CallWake::Call) => hm::OUTBOX_CALL,
        Some(CallWake::CallEnd) => hm::OUTBOX_CALL_END,
        None => hm::OUTBOX_RECEIPT,
    };
    hm::outbox_put_expiring(c, &id, cid, kind, &blob, expires_ms)?;
    #[cfg(test)]
    crate::client::relock(&SENT_OPS).push((cid.to_string(), plain[HDR]));
    Ok(OutboxItem { outbox_id: hex(&id), contact_id: cid.to_string(), blob, silent: wake.is_none(), relay_id: None, wake })
}

/// O outro esta nos meus contactos (a lista que a app passa em `call_contacts_sync`)?
pub(crate) fn is_contact(c: &st::rusqlite::Connection, cid: &str) -> Result<bool, QtError> {
    Ok(st::kv_get(c, &format!("{KV_CONTACT}{cid}"))?.is_some())
}

/// Nos testes: acrescenta um contacto sem tocar nos outros.
#[cfg(test)]
pub(crate) fn mark_contact(c: &st::rusqlite::Connection, cid: &str) {
    st::kv_set(c, &format!("{KV_CONTACT}{cid}"), &[1]).unwrap();
}

/// A REGRA da ligacao direta, deste lado: o outro esta nos meus contactos, nao esta
/// bloqueado, e ha motor de audio nesta build. O outro lado aplica a mesma regra (so envia
/// "posso" se me tiver nos contactos): por isso so ha ligacao direta entre contactos MUTUOS.
fn p2p_allowed(c: &st::rusqlite::Connection, cid: &str) -> Result<bool, QtError> {
    Ok(cfg!(feature = "calls") && is_contact(c, cid)? && !is_blocked_in(c, cid)?)
}

/// O contacto deixou de cumprir a regra (apagado, bloqueado ou fora da lista): se houver uma
/// chamada com ele, o audio volta logo ao relay e os meus enderecos ja nao saem.
pub(crate) fn p2p_revoke(client: &QtClient, cid: &str) {
    let calls = crate::client::relock(&client.calls);
    if let Some(call) = calls.cur.as_ref().filter(|k| k.contact == cid) {
        #[cfg(feature = "calls")]
        if let Some(a) = &call.audio {
            a.p2p_disable();
        }
        #[cfg(not(feature = "calls"))]
        let _ = call;
    }
}

/// Contacto apagado: esquece tudo o que as chamadas guardam dele.
pub(crate) fn forget_contact(c: &st::rusqlite::Connection, cid: &str) -> Result<(), QtError> {
    for k in [KV_CONTACT, KV_DIRECT_OLD, KV_PEER_VIDEO, KV_CAPS_SENT] {
        st::kv_delete(c, &format!("{k}{cid}"))?;
    }
    Ok(())
}

/// Sessao nova com `cid` (reinstalou e recuperou a conta): ja nao sabe se tenho video.
pub(crate) fn forget_sent(c: &st::rusqlite::Connection, cid: &str) -> Result<(), QtError> {
    st::kv_delete(c, &format!("{KV_CAPS_SENT}{cid}"))?;
    Ok(())
}

/// O outro disse (`true`) ou deixou de mostrar (`false`) que tem video. Devolve se mudou.
fn set_peer_video(c: &st::rusqlite::Connection, cid: &str, video: bool) -> Result<bool, QtError> {
    let key = format!("{KV_PEER_VIDEO}{cid}");
    let had = st::kv_get(c, &key)?.is_some();
    if video && !had {
        st::kv_set(c, &key, &[1])?;
    } else if !video && had {
        st::kv_delete(c, &key)?;
    }
    Ok(had != video)
}

/// Uma chamada atendida acabou. Se durou e o outro nunca disse que tinha video, deixou de o
/// ter (o botao da videochamada desaparece).
fn note_answered_end(c: &st::rusqlite::Connection, call: &Call) -> Result<(), QtError> {
    if call.state == State::Active && !call.video.peer_caps && now_ms() - call.since >= NO_CAPS_AFTER_MS {
        set_peer_video(c, &call.contact, false)?;
    }
    Ok(())
}

/// Registo das mensagens de chamada postas na outbox (so testes): (contacto, op).
#[cfg(test)]
pub(crate) static SENT_OPS: std::sync::Mutex<Vec<(String, u8)>> = std::sync::Mutex::new(Vec::new());

#[cfg(any(feature = "calls", test))]
fn encode_addrs(addrs: &[SocketAddr]) -> Vec<u8> {
    let n = addrs.len().min(MAX_P2P_ADDRS);
    let mut out = Vec::with_capacity(1 + n * ADDR_BYTES);
    out.push(n as u8);
    for a in &addrs[..n] {
        out.extend_from_slice(&encode_addr(a));
    }
    out
}

fn decode_addrs(b: &[u8]) -> Option<Vec<SocketAddr>> {
    let n = *b.first()? as usize;
    if n == 0 || n > MAX_P2P_ADDRS || b.len() != 1 + n * ADDR_BYTES {
        return None;
    }
    b[1..].as_chunks::<ADDR_BYTES>().0.iter().map(|c| decode_addr(&c[..])).collect()
}

/// A chamada acabou de ficar atendida (de um lado ou do outro): se a regra deixar,
/// envia "posso" e liga a ligacao direta no motor.
fn p2p_on_answered(client: &QtClient, c: &st::rusqlite::Connection, call: &mut Call) -> Result<(), QtError> {
    if call.state != State::Active || call.p2p.ready_sent || !p2p_allowed(c, &call.contact)? {
        return Ok(());
    }
    queue(client, c, &call.contact.clone(), &encode(OP_P2P_READY, &call.id, &[]), None)?;
    call.p2p.ready_sent = true;
    #[cfg(feature = "calls")]
    if let Some(a) = &call.audio {
        a.p2p_enable();
    }
    Ok(())
}

/// Envia os meus enderecos quando os dois lados disseram "posso" e o motor ja os tem, e outra
/// vez se mudarem a meio.
fn p2p_send_addrs(client: &QtClient, c: &st::rusqlite::Connection, call: &mut Call) -> Result<(), QtError> {
    let p = &call.p2p;
    if call.state != State::Active || !p.ready_sent || !p.peer_ready || p.addrs.lists >= MAX_ADDR_LISTS {
        return Ok(());
    }
    // A regra outra vez: pode ter mudado a meio (ex.: "sempre pelo relay" ligada).
    if !p2p_allowed(c, &call.contact)? {
        call.p2p.addrs.stop();
        return Ok(());
    }
    #[cfg(feature = "calls")]
    {
        let Some(local) = call.audio.as_ref().and_then(|a| a.p2p_local_candidates()) else { return Ok(()) };
        if call.p2p.addrs.changed(&local) {
            queue(client, c, &call.contact.clone(), &encode(OP_P2P_ADDRS, &call.id, &encode_addrs(&local)), None)?;
        }
    }
    #[cfg(not(feature = "calls"))]
    let _ = client;
    Ok(())
}

/// Este telemovel faz video? So a build com a feature `video` o anuncia (a app tem de ter o
/// ecra do video: Android desde a 5b, iPhone desde a 0.9.50). Nos testes desta crate basta o motor (`calls`).
fn video_capable(calls: &Calls) -> bool {
    #[cfg(test)]
    if calls.no_video_caps {
        return false;
    }
    let _ = calls;
    cfg!(feature = "video") || (cfg!(test) && cfg!(feature = "calls"))
}

/// Atendida: diz ao outro que este telemovel tem video (uma vez por chamada).
fn video_on_answered(client: &QtClient, c: &st::rusqlite::Connection, call: &mut Call, capable: bool) -> Result<(), QtError> {
    if call.state != State::Active || call.video.caps_sent || !capable {
        return Ok(());
    }
    queue(client, c, &call.contact.clone(), &encode(OP_CAPS, &call.id, &[CAP_VIDEO | CAP_SEALED_V3]), None)?;
    call.video.caps_sent = true;
    Ok(())
}

/// Envia o meu estado do video (op 8) e passa ao motor o que pode sair e entrar.
fn video_send_state(client: &QtClient, c: &st::rusqlite::Connection, call: &mut Call) -> Result<OutboxItem, QtError> {
    call.video.seq_out = call.video.seq_out.wrapping_add(1);
    let mut extra = call.video.seq_out.to_be_bytes().to_vec();
    extra.push(call.video.flags());
    let item = queue(client, c, &call.contact.clone(), &encode(OP_VIDEO, &call.id, &extra), None)?;
    video_apply(call);
    Ok(item)
}

/// Passa ao motor de audio/video a autorizacao atual (envio e rececao).
fn video_apply(call: &Call) {
    #[cfg(feature = "calls")]
    if let Some(a) = &call.audio {
        a.video_authorize(call.video.may_send(), call.video.may_receive());
    }
    #[cfg(not(feature = "calls"))]
    let _ = call;
}

fn video_event(call: &Call) -> CallEvent {
    CallEvent::Video {
        call_id: hex(&call.id),
        supported: call.video.peer_caps,
        peer_camera: call.video.peer_camera,
        peer_accepts: call.video.peer_accept,
        peer_declined: call.video.peer_declined,
    }
}

fn derive_media(call: &Call, answer_secret: &[u8; 32]) -> Result<MediaSession, QtError> {
    let keys = CallKeys::derive(&call.offer_secret, answer_secret, &call.id, call.role);
    MediaSession::new(keys, call.pad as usize).map_err(|_| QtError::Crypto)
}

/// Tipo 11 recebido de `cid` (ja decifrado, dentro da transacao da rececao).
pub(crate) fn on_call(
    client: &QtClient,
    c: &st::rusqlite::Connection,
    cid: &str,
    body: &[u8],
    sent_at: i64,
) -> Result<ReceiveResult, QtError> {
    let no_change = ReceiveResult::NoChange { contact_id: cid.to_string() };
    if body.len() < 17 {
        return Ok(no_change);
    }
    let op = body[0];
    let call_id: [u8; 16] = body[1..17].try_into().map_err(|_| QtError::InvalidEnvelope)?;
    let rest = &body[17..];
    let mut calls = crate::client::relock(&client.calls);
    if calls.ended.contains(&call_id) {
        return Ok(no_change);
    }
    let now = now_ms();
    let is_current = calls.cur.as_ref().is_some_and(|k| k.id == call_id && k.contact == cid);

    match op {
        OP_OFFER => {
            if rest.len() < 34 || is_current {
                return Ok(no_change);
            }
            let Some(relay) = offer_relay(&rest[34..]) else { return Ok(no_change) };
            let offer_secret: [u8; 32] = rest[..32].try_into().map_err(|_| QtError::InvalidEnvelope)?;
            let pad = u16::from_be_bytes([rest[32], rest[33]]);
            if !(MIN_PAD..=MAX_PAD).contains(&(pad as usize)) {
                return Ok(no_change);
            }
            let id_hex = hex(&call_id);
            if !offer_fresh(sent_at, now) {
                calls.remember_ended(call_id);
                calls.push(CallEvent::Ended { call_id: id_hex, contact_id: cid.to_string(), reason: CallEndReason::Expired });
                return Ok(no_change);
            }
            // Ligamos os dois ao mesmo tempo um ao outro: fica a chamada com o call_id
            // menor (os dois lados decidem igual, sem trocar mensagens).
            let glare = calls.cur.as_ref().is_some_and(|k| k.state == State::Outgoing && k.contact == cid);
            // Quem nao esta nos meus contactos nao faz tocar nem ocupa a linha.
            if !glare && !is_contact(c, cid)? {
                calls.remember_ended(call_id);
                queue(client, c, cid, &encode(OP_HANGUP, &call_id, &[CallEndReason::Rejected.to_byte()]), None)?;
                return Ok(no_change);
            }
            if glare {
                let mine = calls.cur.as_ref().map(|k| k.id).unwrap_or_default();
                if mine < call_id {
                    calls.remember_ended(call_id);
                    return Ok(no_change);
                }
                if let Some(old) = calls.cur.take() {
                    #[cfg(feature = "calls")]
                    if let Some(a) = &old.audio {
                        a.stop();
                    }
                    if let Some(o) = old.offer_outbox {
                        hm::outbox_take(c, &o)?;
                    }
                    // A minha chamada da lugar a dele: a app troca o ecra para "a receber".
                    calls.remember_ended(old.id);
                    calls.push(CallEvent::Ended { call_id: hex(&old.id), contact_id: old.contact, reason: CallEndReason::Cancelled });
                }
            } else if calls.cur.is_some() || crate::client::relock(&client.group_calls).cur_any() {
                // Ja estou noutra chamada: "ocupado" e, do meu lado, chamada perdida.
                calls.remember_ended(call_id);
                queue(client, c, cid, &encode(OP_HANGUP, &call_id, &[CallEndReason::Busy.to_byte()]), None)?;
                calls.push(CallEvent::Ended { call_id: id_hex, contact_id: cid.to_string(), reason: CallEndReason::Busy });
                return Ok(no_change);
            }
            calls.cur = Some(Call {
                id: call_id,
                contact: cid.to_string(),
                state: State::Incoming,
                role: Role::Callee,
                room: RoomKeys::derive(&offer_secret, &call_id),
                offer_secret: Zeroizing::new(offer_secret),
                pad,
                since: now,
                offer_outbox: None,
                media: None,
                #[cfg(feature = "calls")]
                audio: None,
                p2p: P2p::default(),
                video: VideoSig::default(),
                relay,
                joins: Default::default(),
            });
            queue(client, c, cid, &encode(OP_RINGING, &call_id, &[]), None)?;
            calls.push(CallEvent::Incoming { call_id: id_hex, contact_id: cid.to_string() });
        }
        OP_RINGING if is_current && rest.is_empty() => {
            if calls.cur.as_ref().is_some_and(|k| k.state == State::Outgoing) {
                calls.push(CallEvent::Ringing { call_id: hex(&call_id) });
            }
        }
        OP_ANSWER if is_current && rest.len() == 32 => {
            let answer: [u8; 32] = rest.try_into().map_err(|_| QtError::InvalidEnvelope)?;
            let call = calls.cur.as_mut().ok_or(QtError::Storage)?;
            if call.state != State::Outgoing {
                return Ok(no_change);
            }
            let media = derive_media(call, &answer)?;
            call.set_media(media);
            call.state = State::Active;
            call.since = now;
            call.offer_outbox = None;
            p2p_on_answered(client, c, call)?;
            let capable = video_capable(&calls);
            let call = calls.cur.as_mut().ok_or(QtError::Storage)?;
            video_on_answered(client, c, call, capable)?;
            calls.push(CallEvent::Answered { call_id: hex(&call_id) });
        }
        OP_CAPS if rest.len() == 1 => {
            let video = rest[0] & CAP_VIDEO != 0;
            crate::peer_ids::set_opens_v3(c, cid, rest[0] & CAP_SEALED_V3 != 0)?;
            if !is_current {
                // Anuncio fora de uma chamada (ou uma op 7 atrasada): so guarda se tem video.
                return Ok(if set_peer_video(c, cid, video)? { ReceiveResult::Updated { contact_id: cid.to_string() } } else { no_change });
            }
            if video {
                set_peer_video(c, cid, true)?;
            }
            let capable = video_capable(&calls);
            let Some(call) = calls.cur.as_mut() else { return Ok(no_change) };
            match call.state {
                // Quem liga disse "videochamada" logo a seguir a oferta: "Videochamada de [Nome]".
                State::Incoming if call.role == Role::Callee && video && rest[0] & CAP_VIDEO_CALL != 0 => {
                    if !call.video.video_call {
                        call.video.video_call = true;
                        let ev = video_event(call);
                        calls.push(ev);
                    }
                }
                State::Active if video && !call.video.peer_caps => {
                    call.video.peer_caps = true;
                    // Videochamada minha: o pedido da camara (ligada desde o inicio) segue agora.
                    let request = call.video.video_call && call.role == Role::Caller && call.video.camera && call.video.seq_out == 0;
                    if request && capable {
                        video_send_state(client, c, call)?;
                    }
                    let ev = video_event(call);
                    calls.push(ev);
                }
                _ => {}
            }
        }
        OP_VIDEO if is_current && rest.len() == 3 => {
            let Some(call) = calls.cur.as_mut().filter(|k| k.state == State::Active && k.video.peer_caps) else {
                return Ok(no_change);
            };
            let seq = u16::from_be_bytes([rest[0], rest[1]]);
            // Mensagens fora de ordem: fica a mais recente.
            if call.video.peer_seq.is_some_and(|p| (seq.wrapping_sub(p) as i16) <= 0) {
                return Ok(no_change);
            }
            call.video.peer_seq = Some(seq);
            let f = rest[2];
            let camera = f & V_CAMERA != 0;
            // A camara dele voltou a ligar: e um pedido novo (a minha recusa antiga ja nao vale).
            if camera && !call.video.peer_camera {
                call.video.declined = false;
            }
            call.video.peer_camera = camera;
            call.video.peer_accept = f & V_ACCEPT != 0;
            call.video.peer_declined = f & V_DECLINED != 0;
            video_apply(call);
            let ev = video_event(call);
            calls.push(ev);
        }
        OP_P2P_READY if is_current && rest.is_empty() => {
            if let Some(call) = calls.cur.as_mut().filter(|k| k.state == State::Active) {
                call.p2p.peer_ready = true;
                p2p_send_addrs(client, c, call)?;
            }
        }
        OP_P2P_ADDRS if is_current => {
            let Some(call) = calls.cur.as_mut().filter(|k| k.state == State::Active) else { return Ok(no_change) };
            // So quem disse "posso" (e continua a cumprir a regra) aceita enderecos.
            if !call.p2p.ready_sent || call.p2p.peer_lists >= MAX_ADDR_LISTS || !p2p_allowed(c, cid)? {
                return Ok(no_change);
            }
            let Some(addrs) = decode_addrs(rest) else { return Ok(no_change) };
            call.p2p.peer_lists += 1;
            call.p2p.peer_ready = true;
            #[cfg(feature = "calls")]
            if let Some(a) = &call.audio {
                a.p2p_set_peer(addrs.clone());
            }
            call.p2p.peer_addrs = Some(addrs);
            p2p_send_addrs(client, c, call)?;
        }
        OP_HANGUP if is_current && rest.len() == 1 => {
            if let Some(reason) = CallEndReason::from_byte(rest[0]) {
                if let Some(call) = calls.cur.as_ref() {
                    note_answered_end(c, call)?;
                }
                calls.end_current(reason);
            }
        }
        _ => {}
    }
    Ok(no_change)
}

#[cfg(feature = "calls")]
use crate::call_audio::CallAudio;
#[cfg(feature = "calls")]
use std::sync::Arc;
#[cfg(feature = "calls")]
/// Arranca o motor para a chamada `id` (chamado por `QtClient::call_audio_start`).
pub(crate) fn start_for_call(
    calls: &mut Calls,
    id: [u8; 16],
    relay_url: &str,
    relay_public_key: &[u8],
) -> Result<Arc<CallAudio>, QtError> {
    let call = match calls.cur.as_mut() {
        Some(k) if k.id == id => k,
        _ => return Err(bad("call_id")),
    };
    if let Some(a) = &call.audio {
        return Ok(a.clone());
    }
    let cfg = crate::call_audio::engine_config(relay_url)?;
    let join = qt_call::engine::JoinTicket::numbered_from(relay_public_key, call.role, &call.room, call.joins.clone())
        .map_err(|_| bad("relay_public_key"))?;
    let engine = qt_call::engine::CallEngine::start_pending(cfg, call.room.clone(), join).map_err(|_| QtError::Crypto)?;
    let audio = CallAudio::new(engine);
    if let Some(media) = call.media.take() {
        audio.attach(media);
    }
    // Atendida antes de o motor existir: a ligacao direta ja tinha sido decidida.
    #[cfg(feature = "calls")]
    audio.video_authorize(call.video.may_send(), call.video.may_receive());
    if call.p2p.ready_sent {
        audio.p2p_enable();
        if let Some(peer) = &call.p2p.peer_addrs {
            audio.p2p_set_peer(peer.clone());
        }
    }
    call.audio = Some(audio.clone());
    Ok(audio)
}

#[uniffi::export]
impl QtClient {
    /// LIGAR a um contacto (com sessao, nao bloqueado). So uma chamada de cada vez.
    /// A oferta fica na outbox (como uma mensagem: toca a campainha) e vem em `item`
    /// para enviar logo ao relay.
    pub fn call_start(&self, contact_id: String) -> Result<CallStart, QtError> {
        self.start_call(contact_id, false)
    }

    /// VIDEOCHAMADA (botao da conversa): como `call_start`, com a minha camara ligada desde o
    /// inicio. Logo a seguir a oferta vai a op 7 "videochamada" (quem recebe ve "Videochamada
    /// de [Nome]"); depois de atender, o pedido da camara segue sozinho e o outro escolhe se ve.
    /// Nada do video sai antes de ele aceitar. So numa build com video.
    pub fn call_start_video(&self, contact_id: String) -> Result<CallStart, QtError> {
        self.start_call(contact_id, true)
    }
}

impl QtClient {
    fn start_call(&self, contact_id: String, video: bool) -> Result<CallStart, QtError> {
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        expire(self, &c, &mut calls)?;
        if calls.cur.is_some() || crate::client::relock(&self.group_calls).in_call() {
            return Err(bad("call_busy"));
        }
        if video && !video_capable(&calls) {
            return Err(bad("video_unsupported"));
        }
        if is_blocked_in(&c, &contact_id)? || st::load_session(&c, &contact_id)?.is_none() {
            return Err(bad("contact_id"));
        }
        let id = random::<16>()?;
        let offer_secret = Zeroizing::new(random::<32>()?);
        let mut extra = Zeroizing::new(offer_secret.to_vec());
        extra.extend_from_slice(&DEFAULT_PAD.to_be_bytes());
        let relay = calls.own_relay.clone();
        if let Some(n) = &relay {
            extra.push(n.len() as u8);
            extra.extend_from_slice(n.as_bytes());
        }
        let plain = Zeroizing::new(encode(OP_OFFER, &id, &extra));
        let tx = c.unchecked_transaction()?;
        let item = queue(self, &tx, &contact_id, &plain, Some(CallWake::Call))?;
        if video {
            // Depois da oferta (mesma ordem na outbox): sem campainha, so muda o texto do toque.
            queue(self, &tx, &contact_id, &encode(OP_CAPS, &id, &[CAP_VIDEO | CAP_VIDEO_CALL | CAP_SEALED_V3]), None)?;
        }
        tx.commit()?;
        let outbox_id = parse_call_id(&item.outbox_id)?;
        // A minha camara comeca ligada (e ligar a camara aceita o video do outro).
        let video_sig = VideoSig { video_call: video, camera: video, accept: video, ..VideoSig::default() };
        calls.cur = Some(Call {
            id,
            contact: contact_id,
            state: State::Outgoing,
            role: Role::Caller,
            room: RoomKeys::derive(&offer_secret, &id),
            offer_secret,
            pad: DEFAULT_PAD,
            since: now_ms(),
            offer_outbox: Some(outbox_id),
            media: None,
            #[cfg(feature = "calls")]
            audio: None,
            p2p: P2p::default(),
            video: video_sig,
            relay,
            joins: Default::default(),
        });
        Ok(CallStart { call_id: hex(&id), item })
    }
}

#[uniffi::export]
impl QtClient {

    /// ATENDER a chamada que esta a tocar. Devolve a resposta (ja na outbox) para
    /// enviar logo; a partir daqui `call_seal` / `call_open` funcionam.
    pub fn call_accept(&self, call_id: String) -> Result<OutboxItem, QtError> {
        let id = parse_call_id(&call_id)?;
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        expire(self, &c, &mut calls)?;
        let call = match calls.cur.as_mut() {
            Some(k) if k.id == id && k.state == State::Incoming => k,
            _ => return Err(bad("call_id")),
        };
        let answer = Zeroizing::new(random::<32>()?);
        let media = derive_media(call, &answer)?;
        let plain = Zeroizing::new(encode(OP_ANSWER, &id, &answer[..]));
        let tx = c.unchecked_transaction()?;
        let item = queue(self, &tx, &call.contact.clone(), &plain, None)?;
        call.set_media(media);
        call.state = State::Active;
        call.since = now_ms();
        // "Posso ligar direto" e "tenho video" vao para a outbox DEPOIS da resposta (a app
        // envia-os a seguir).
        p2p_on_answered(self, &tx, call)?;
        let capable = video_capable(&calls);
        if let Some(call) = calls.cur.as_mut() {
            video_on_answered(self, &tx, call, capable)?;
        }
        tx.commit()?;
        calls.push(CallEvent::Answered { call_id });
        Ok(item)
    }

    /// DESLIGAR, RECUSAR ou CANCELAR (o motivo sai do estado da chamada). Devolve o
    /// aviso para o outro lado, se houver (ja na outbox). Se a oferta ainda nao tinha
    /// saido do telemovel, e so retirada da outbox e nao se envia nada.
    pub fn call_hangup(&self, call_id: String) -> Result<Option<OutboxItem>, QtError> {
        let id = parse_call_id(&call_id)?;
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        let (state, contact, offer_outbox) = match calls.cur.as_ref() {
            Some(k) if k.id == id => (k.state, k.contact.clone(), k.offer_outbox),
            _ => return Ok(None),
        };
        let reason = match state {
            State::Outgoing => CallEndReason::Cancelled,
            State::Incoming => CallEndReason::Rejected,
            State::Active => CallEndReason::Hangup,
        };
        let tx = c.unchecked_transaction()?;
        let not_sent = match offer_outbox {
            Some(o) => hm::outbox_take(&tx, &o)?.is_some(),
            None => false,
        };
        let item = if not_sent || is_blocked_in(&tx, &contact)? {
            None
        } else {
            // Cancelar antes de atender: a campainha marcada faz parar o toque do outro lado.
            let wake = (state == State::Outgoing).then_some(CallWake::CallEnd);
            Some(queue(self, &tx, &contact, &encode(OP_HANGUP, &id, &[reason.to_byte()]), wake)?)
        };
        if let Some(call) = calls.cur.as_ref() {
            note_answered_end(&tx, call)?;
        }
        tx.commit()?;
        calls.end_current(reason);
        Ok(item)
    }

    /// Eventos das chamadas desde a ultima chamada a esta funcao (pela ordem em que
    /// aconteceram). Chamar depois de cada lote de `receive_sealed` e de segundo a
    /// segundo enquanto houver uma chamada: e aqui que expiram as chamadas sem
    /// resposta (o aviso "sem resposta" fica na outbox para enviar).
    pub fn call_events(&self) -> Result<Vec<CallEvent>, QtError> {
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        expire(self, &c, &mut calls)?;
        // Os meus enderecos ficam prontos uns instantes depois de atender: envia-os aqui.
        if let Some(call) = calls.cur.as_mut() {
            let tx = c.unchecked_transaction()?;
            p2p_send_addrs(self, &tx, call)?;
            tx.commit()?;
        }
        Ok(calls.events.drain(..).collect())
    }

    /// Ha uma chamada a decorrer (a tocar ou atendida)? Devolve o call_id.
    /// Federacao (fase 4): o relay desta conta, quando NAO e o principal da lista das apps
    /// (`None` = o principal). Vai nas ofertas: quem recebe usa o relay das chamadas de quem liga.
    /// Nome: a-z, 0-9 e -, ate 32.
    pub fn call_set_relay(&self, name: Option<String>) -> Result<(), QtError> {
        if let Some(n) = &name {
            if !relay_name_ok(n.as_bytes()) {
                return Err(bad("relay"));
            }
        }
        crate::client::relock(&self.calls).own_relay = name;
        Ok(())
    }

    /// Relay das chamadas a usar nesta chamada: o de quem liga (`None` = o principal da lista).
    pub fn call_relay(&self, call_id: String) -> Result<Option<String>, QtError> {
        let id = parse_call_id(&call_id)?;
        let calls = crate::client::relock(&self.calls);
        Ok(calls.cur.as_ref().filter(|k| k.id == id).and_then(|k| k.relay.clone()))
    }

    pub fn call_current(&self) -> Result<Option<String>, QtError> {
        let calls = crate::client::relock(&self.calls);
        Ok(calls.cur.as_ref().map(|k| hex(&k.id)))
    }

    /// O outro lado tem video (o botao da camara so aparece com isto)?
    pub fn call_video_supported(&self, call_id: String) -> Result<bool, QtError> {
        let id = parse_call_id(&call_id)?;
        let calls = crate::client::relock(&self.calls);
        Ok(calls.cur.as_ref().is_some_and(|k| k.id == id && k.state == State::Active && k.video.peer_caps && video_capable(&calls)))
    }

    /// E uma videochamada (quem liga comecou com a camara ligada)? Quem recebe mostra
    /// "Videochamada de [Nome]" a tocar.
    pub fn call_is_video(&self, call_id: String) -> Result<bool, QtError> {
        let id = parse_call_id(&call_id)?;
        let calls = crate::client::relock(&self.calls);
        Ok(calls.cur.as_ref().is_some_and(|k| k.id == id && k.video.video_call))
    }

    /// LIGAR ou DESLIGAR a minha camara. Ligar e um pedido ao outro lado ("[Nome] quer
    /// mostrar video"): nada sai antes de ele aceitar. Ligar tambem aceita o video dele.
    /// Devolve o aviso para o outro lado (ja na outbox) para enviar logo; `None` se nao ha
    /// nada a dizer (desligar a camara de uma videochamada a quem afinal nao tem video).
    pub fn call_video_set_camera(&self, call_id: String, on: bool) -> Result<Option<OutboxItem>, QtError> {
        let id = parse_call_id(&call_id)?;
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        let capable = video_capable(&calls);
        let call = match calls.cur.as_mut() {
            Some(k) if k.id == id && k.state != State::Incoming => k,
            _ => return Err(bad("call_id")),
        };
        if !on && (call.state != State::Active || !call.video.peer_caps) {
            // Videochamada a tocar, ou o outro afinal nao tem video: so desliga deste lado.
            call.video.camera = false;
            video_apply(call);
            return Ok(None);
        }
        if call.state != State::Active {
            return Err(bad("call_id"));
        }
        if !call.video.peer_caps || !capable {
            return Err(bad("video_unsupported"));
        }
        call.video.camera = on;
        if on {
            call.video.accept = true;
            call.video.declined = false;
            // Pedido novo: uma recusa antiga do outro ja nao vale.
            call.video.peer_declined = false;
        }
        let tx = c.unchecked_transaction()?;
        let item = video_send_state(self, &tx, call)?;
        tx.commit()?;
        Ok(Some(item))
    }

    /// RESPOSTA ao pedido de video do outro lado: ver, ver e ligar a minha camara, ou agora
    /// nao. Devolve o aviso para o outro lado (ja na outbox).
    pub fn call_video_respond(&self, call_id: String, response: VideoResponse) -> Result<OutboxItem, QtError> {
        let id = parse_call_id(&call_id)?;
        let c = self.lock()?;
        let mut calls = crate::client::relock(&self.calls);
        let call = match calls.cur.as_mut() {
            Some(k) if k.id == id && k.state == State::Active && k.video.peer_caps => k,
            _ => return Err(bad("call_id")),
        };
        match response {
            VideoResponse::View => {
                call.video.accept = true;
                call.video.declined = false;
            }
            VideoResponse::ViewAndCamera => {
                call.video.accept = true;
                call.video.declined = false;
                call.video.camera = true;
            }
            VideoResponse::NotNow => {
                call.video.accept = false;
                call.video.declined = true;
            }
        }
        let tx = c.unchecked_transaction()?;
        let item = video_send_state(self, &tx, call)?;
        tx.commit()?;
        Ok(item)
    }

    /// CONTACTOS para as chamadas: a lista guardada na app (com eles, se for mutuo, a chamada
    /// liga direto) e o anuncio "tenho video" a quem ainda nao o recebeu (uma vez por contacto,
    /// se esta build tem video). Chamar ao abrir e sempre que a lista mudar (como
    /// `presence_configure`). Quem sai da lista volta ao relay (tambem a meio de uma chamada).
    /// Devolve quantas mensagens ficaram na outbox.
    pub fn call_contacts_sync(&self, contact_ids: Vec<String>) -> Result<u32, QtError> {
        let wanted: std::collections::HashSet<String> =
            contact_ids.into_iter().filter(|cid| crate::client::contact_to_identity(cid).is_ok()).collect();
        let c = self.lock()?;
        let capable = video_capable(&crate::client::relock(&self.calls));
        let tx = c.unchecked_transaction()?;
        // Respostas da antiga janela de aviso (0005): ja nao contam para nada.
        tx.execute("DELETE FROM kv WHERE k LIKE ?1", [format!("{KV_DIRECT_OLD}%")])?;
        let old: Vec<String> = {
            let mut stmt = tx.prepare("SELECT k FROM kv WHERE k LIKE ?1")?;
            let rows = stmt.query_map([format!("{KV_CONTACT}%")], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?.into_iter().map(|k| k[KV_CONTACT.len()..].to_string()).collect()
        };
        let mut gone = Vec::new();
        for cid in old {
            if !wanted.contains(&cid) {
                st::kv_delete(&tx, &format!("{KV_CONTACT}{cid}"))?;
                gone.push(cid);
            }
        }
        let mut sorted: Vec<&String> = wanted.iter().collect();
        sorted.sort();
        let caps = if capable { CAP_VIDEO | CAP_SEALED_V3 } else { 0 };
        let mut n = 0;
        for cid in sorted {
            st::kv_set(&tx, &format!("{KV_CONTACT}{cid}"), &[1])?;
            // Anuncio: so builds com video (as outras nao tem nada a dizer), com sessao.
            let key = format!("{KV_CAPS_SENT}{cid}");
            if caps == 0 || st::kv_get(&tx, &key)?.as_deref() == Some(&[caps][..]) {
                continue;
            }
            if is_blocked_in(&tx, cid)? || st::load_session(&tx, cid)?.is_none() {
                continue;
            }
            // Fora de uma chamada: fica na outbox ate sair (so se anuncia uma vez).
            queue_until(self, &tx, cid, &encode(OP_CAPS, &CAPS_ANNOUNCE_ID, &[caps]), None, 0)?;
            st::kv_set(&tx, &key, &[caps])?;
            n += 1;
        }
        crate::groups::apply_invites(self, &tx)?;
        tx.commit()?;
        drop(c);
        for cid in gone {
            p2p_revoke(self, &cid);
        }
        Ok(n)
    }

    /// Contactos a quem se pode fazer uma videochamada (disseram que tem video). Vazio numa
    /// build sem video. O botao da videochamada so aparece para estes.
    pub fn call_video_contacts(&self) -> Result<Vec<String>, QtError> {
        let c = self.lock()?;
        if !video_capable(&crate::client::relock(&self.calls)) {
            return Ok(Vec::new());
        }
        let mut stmt = c.prepare("SELECT k FROM kv WHERE k LIKE ?1 ORDER BY k")?;
        let rows = stmt.query_map([format!("{KV_PEER_VIDEO}%")], |r| r.get::<_, String>(0))?;
        let keys = rows.collect::<Result<Vec<_>, _>>()?;
        let mut out = Vec::new();
        for k in keys {
            let cid = &k[KV_PEER_VIDEO.len()..];
            if is_contact(&c, cid)? && !is_blocked_in(&c, cid)? {
                out.push(cid.to_string());
            }
        }
        Ok(out)
    }

    /// Pedido para ENTRAR NA SALA do relay de chamadas (UDP 443 ou, se o UDP estiver
    /// bloqueado, a ligacao `wss://.../call`). Cifrado para a chave estatica do relay
    /// (`relay_public_key`, a do pin): o relay fica a saber a sala, nunca a conta. Pode
    /// ser usado logo ao ligar e enquanto toca. Chamar de novo a cada ~500 ms ate chegar a
    /// resposta (`call_join_ok`) e depois a cada 10 s enquanto nao houver audio: cada pedido
    /// leva um numero maior do que o anterior e o relay so aceita cada um uma vez.
    /// O motor de audio (`call_audio_start`) ja faz tudo isto sozinho.
    pub fn call_join_packet(&self, call_id: String, relay_public_key: Vec<u8>) -> Result<Vec<u8>, QtError> {
        let id = parse_call_id(&call_id)?;
        if relay_public_key.len() != 32 {
            return Err(bad("relay_public_key"));
        }
        let calls = crate::client::relock(&self.calls);
        let call = match calls.cur.as_ref() {
            Some(k) if k.id == id => k,
            _ => return Err(bad("call_id")),
        };
        let number = call.joins.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let payload = numbered_join_payload(call.role, &call.room, number);
        let msg = qt_transport::noise_n_seal(&relay_public_key, JOIN_PROLOGUE, &payload[..]).map_err(|_| QtError::Crypto)?;
        let mut out = Vec::with_capacity(1 + msg.len());
        out.push(JOIN_KIND);
        out.extend_from_slice(&msg);
        Ok(out)
    }

    /// Resposta do relay ao pedido de entrada. `None`: nao e a resposta desta sala
    /// (ignorar). `Some(true)`: o outro telemovel ja esta na sala.
    pub fn call_join_ok(&self, call_id: String, packet: Vec<u8>) -> Result<Option<bool>, QtError> {
        let id = parse_call_id(&call_id)?;
        let calls = crate::client::relock(&self.calls);
        match calls.cur.as_ref() {
            Some(k) if k.id == id => Ok(parse_join_ok(&k.room, &packet)),
            _ => Err(bad("call_id")),
        }
    }

    /// Cifra um frame de audio (pode ser vazio, para abrir a sala). Todos os pacotes
    /// da chamada tem o mesmo tamanho. So depois de atendida.
    pub fn call_seal(&self, call_id: String, frame: Vec<u8>) -> Result<Vec<u8>, QtError> {
        let id = parse_call_id(&call_id)?;
        let mut calls = crate::client::relock(&self.calls);
        match calls.cur.as_mut() {
            Some(Call { id: cur, media: Some(m), .. }) if *cur == id => m.seal(&frame).map_err(|_| bad("frame")),
            _ => Err(bad("call_id")),
        }
    }

    /// Decifra um pacote de audio do outro lado. `None`: pacote invalido, repetido ou
    /// de outra chamada (descartar sem mais nada).
    pub fn call_open(&self, call_id: String, packet: Vec<u8>) -> Result<Option<MediaFrame>, QtError> {
        let id = parse_call_id(&call_id)?;
        let mut calls = crate::client::relock(&self.calls);
        match calls.cur.as_mut() {
            Some(Call { id: cur, media: Some(m), .. }) if *cur == id => {
                Ok(m.open(&packet).ok().map(|(counter, frame)| MediaFrame { counter, frame }))
            }
            _ => Err(bad("call_id")),
        }
    }
}

/// Chamadas a tocar ha demasiado tempo: quem liga desiste (e avisa); quem recebe para
/// de tocar (chamada perdida).
fn expire(client: &QtClient, c: &st::rusqlite::Connection, calls: &mut Calls) -> Result<(), QtError> {
    let Some(call) = calls.cur.as_ref() else { return Ok(()) };
    if call.state == State::Active || now_ms() - call.since < RING_TIMEOUT_MS {
        return Ok(());
    }
    let (id, contact, state) = (call.id, call.contact.clone(), call.state);
    if state == State::Outgoing && !is_blocked_in(c, &contact)? {
        let tx = c.unchecked_transaction()?;
        queue(client, &tx, &contact, &encode(OP_HANGUP, &id, &[CallEndReason::NoAnswer.to_byte()]), Some(CallWake::CallEnd))?;
        tx.commit()?;
    }
    let reason = if state == State::Outgoing { CallEndReason::NoAnswer } else { CallEndReason::Cancelled };
    calls.end_current(reason);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oferta_atrasada_nao_toca() {
        let now = 1_000_000;
        assert!(offer_fresh(now - 1_000, now));
        assert!(!offer_fresh(now - OFFER_TTL_MS, now));
        // Relogio do outro lado adiantado: conta como enviada agora.
        assert!(offer_fresh(now + 600_000, now));
    }

    #[test]
    fn motivos_ida_e_volta() {
        for r in [
            CallEndReason::Hangup,
            CallEndReason::Rejected,
            CallEndReason::Busy,
            CallEndReason::NoAnswer,
            CallEndReason::Cancelled,
            CallEndReason::Expired,
        ] {
            assert_eq!(CallEndReason::from_byte(r.to_byte()), Some(r));
        }
        assert_eq!(CallEndReason::from_byte(0), None);
    }

    #[test]
    fn formato_dos_enderecos() {
        let a: Vec<SocketAddr> = vec!["85.1.2.3:40000".parse().unwrap(), "[2a01::5]:40000".parse().unwrap()];
        let b = encode_addrs(&a);
        assert_eq!(b.len(), 1 + 2 * ADDR_BYTES);
        assert_eq!(decode_addrs(&b), Some(a));
        assert_eq!(decode_addrs(&[0]), None, "lista vazia");
        assert_eq!(decode_addrs(&b[..b.len() - 1]), None, "cortada");
        let mut many = vec![6u8];
        many.extend(std::iter::repeat_n(encode_addr(&"1.2.3.4:5".parse().unwrap()), 6).flatten());
        assert_eq!(decode_addrs(&many), None, "mais de 5");
        // A mensagem inteira cabe no limite do tipo 11 (senao o outro lado ignorava-a).
        let full = encode(OP_P2P_ADDRS, &[1; 16], &encode_addrs(&vec!["1.2.3.4:5".parse().unwrap(); 9]));
        assert!(full.len() - HDR <= 128, "{}", full.len() - HDR);
        let mut bad = b.clone();
        bad[1] = 7;
        assert_eq!(decode_addrs(&bad), None, "familia desconhecida");
    }

    #[test]
    fn relay_na_oferta() {
        assert_eq!(offer_relay(&[]), Some(None));
        assert_eq!(offer_relay(b"\x07espanha"), Some(Some("espanha".into())));
        assert_eq!(offer_relay(b"\x08espanha"), None, "tamanho errado");
        assert_eq!(offer_relay(b"\x07Espanha"), None, "maiusculas");
        assert_eq!(offer_relay(&[0]), None, "vazio");
        assert!(relay_name_ok(&[b'a'; 32]) && !relay_name_ok(&[b'a'; 33]));
        // A oferta com o nome maior cabe no limite do tipo 11.
        let full = encode(OP_OFFER, &[1; 16], &[[1u8; 34].as_slice(), &[32], &[b'a'; 32]].concat());
        assert!(full.len() - HDR <= 128, "{}", full.len() - HDR);
    }

    #[test]
    fn formato_da_oferta() {
        let id = [7u8; 16];
        let p = encode(OP_OFFER, &id, &[1u8; 34]);
        assert_eq!((p[0], p[1], &p[2..18]), (PAYLOAD_V1, T_CALL, &id[..]));
        assert_eq!((p[HDR], &p[HDR + 1..HDR + 17], p.len()), (OP_OFFER, &id[..], HDR + 17 + 34));
    }
}

/// A regra da ligacao direta com dois telemoveis reais (QtClient + motor de audio), sem
/// relay: o audio so pode passar pelo caminho direto (127.0.0.1). `SENT_OPS` regista cada
/// mensagem de chamada posta na outbox: e por ele que se prova que nenhum endereco (op 6)
/// sai para quem nao e contacto mutuo, nem antes de atender.
#[cfg(all(test, feature = "calls"))]
mod p2p_tests {
    use super::*;
    use crate::call_audio::VideoPause;
    use crate::client::{peer_bundle_from_relay_bytes, PublicIdentity};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    struct Peer {
        c: Arc<QtClient>,
        id: PublicIdentity,
    }

    impl Peer {
        fn new(name: &str, key: u8) -> Peer {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let path = format!("/tmp/qt_p2p_{name}_{}_{n}.sqlite", std::process::id());
            let _ = std::fs::remove_file(&path);
            let c = QtClient::open(path, vec![key; 32]).unwrap();
            let id = c.create_identity().unwrap();
            Peer { c, id }
        }
        fn cid(&self) -> String {
            hex(&self.id.identity_public)
        }
        /// (enviei "posso", o outro disse "posso", enviei enderecos, recebi enderecos)
        fn state(&self) -> (bool, bool, bool, bool) {
            let calls = crate::client::relock(&self.c.calls);
            let p = &calls.cur.as_ref().expect("chamada").p2p;
            (p.ready_sent, p.peer_ready, p.addrs.last.is_some(), p.peer_addrs.is_some())
        }
        /// Guarda `other` nos contactos (e anuncia o video, que o outro recebe ja aqui).
        fn add(&self, other: &Peer) {
            self.c.call_contacts_sync(vec![other.cid()]).unwrap();
            deliver(self, other);
        }
        /// Ops de chamada que este telemovel pos na outbox para `other`.
        fn ops_to(&self, other: &Peer) -> Vec<u8> {
            relock_sent().iter().filter(|(cid, _)| *cid == other.cid()).map(|(_, op)| *op).collect()
        }
        fn allowed(&self, other: &Peer) -> bool {
            p2p_allowed(&self.c.lock().unwrap(), &other.cid()).unwrap()
        }
    }

    fn relock_sent() -> std::sync::MutexGuard<'static, Vec<(String, u8)>> {
        crate::client::relock(&SENT_OPS)
    }

    /// Contactos mutuos.
    fn friends(a: &Peer, b: &Peer) {
        a.add(b);
        b.add(a);
    }

    /// Entrega tudo o que `from` tem na outbox para `to`. Devolve quantas mensagens.
    fn deliver(from: &Peer, to: &Peer) -> usize {
        let items = from.c.outbox().unwrap();
        for item in &items {
            if item.contact_id == to.cid() {
                to.c.receive_sealed(item.blob.clone()).unwrap();
            }
            from.c.outbox_sent(item.outbox_id.clone()).unwrap();
        }
        items.len()
    }

    fn pair() -> (Peer, Peer) {
        let (a, b) = (Peer::new("a", 0xA1), Peer::new("b", 0xB2));
        let bundle = peer_bundle_from_relay_bytes(b.c.publishable_bundle().unwrap()).unwrap();
        a.c.start_session(b.id.public_id.clone(), bundle).unwrap();
        a.c.send_text(b.cid(), "ola".into()).unwrap();
        deliver(&a, &b);
        b.c.send_text(a.cid(), "ola!".into()).unwrap();
        deliver(&b, &a);
        (a, b)
    }

    struct Call {
        id: String,
        audio_a: Arc<crate::call_audio::CallAudio>,
        audio_b: Arc<crate::call_audio::CallAudio>,
    }

    /// A liga, B atende. Verifica que ANTES de atender nada de "posso" nem enderecos sai, e
    /// devolve quantas mensagens B enviou ao atender.
    fn call(a: &Peer, b: &Peer) -> (Call, usize) {
        call_with(a, b, || {})
    }

    /// Como `call`; `while_ringing` corre com o telemovel de B a tocar.
    fn call_with(a: &Peer, b: &Peer, while_ringing: impl FnOnce()) -> (Call, usize) {
        let (a0, b0) = (a.ops_to(b).len(), b.ops_to(a).len());
        let url = "ws://127.0.0.1:9".to_string(); // sem relay: so o caminho direto funciona
        let pin = qt_transport::generate_static_keypair().unwrap().public;
        let id = a.c.call_start(b.cid()).unwrap().call_id;
        let audio_a = a.c.call_audio_start(id.clone(), url.clone(), pin.clone()).unwrap();
        assert_eq!(deliver(a, b), 1, "so a oferta");
        assert!(matches!(b.c.call_events().unwrap()[0], CallEvent::Incoming { .. }));
        let audio_b = b.c.call_audio_start(id.clone(), url, pin).unwrap();
        while_ringing();
        // A tocar: nenhum lado disse "posso" nem tem enderecos para dar.
        std::thread::sleep(Duration::from_millis(1700));
        a.c.call_events().unwrap();
        b.c.call_events().unwrap();
        assert_eq!(deliver(b, a), 1, "so o \"a tocar\"");
        assert_eq!(a.state(), (false, false, false, false));
        assert_eq!(b.state(), (false, false, false, false));
        assert!(audio_a.p2p_local_candidates().is_none() && audio_b.p2p_local_candidates().is_none());
        // Antes de atender: A so enviou a oferta e B so o "a tocar".
        assert_eq!(a.ops_to(b)[a0..], [OP_OFFER], "antes de atender");
        assert_eq!(b.ops_to(a)[b0..], [OP_RINGING], "antes de atender");
        b.c.call_accept(id.clone()).unwrap();
        let sent_on_accept = deliver(b, a);
        (Call { id, audio_a, audio_b }, sent_on_accept)
    }

    /// Faz o que a app faz a cada segundo (eventos + outbox) durante `secs` ou ate `done`.
    fn run(a: &Peer, b: &Peer, secs: u64, mut done: impl FnMut() -> bool) -> bool {
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(secs) {
            a.c.call_events().unwrap();
            b.c.call_events().unwrap();
            deliver(a, b);
            deliver(b, a);
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        false
    }

    /// Contactos mutuos: direto logo na primeira chamada, sem janela nem opcao.
    #[test]
    fn contactos_mutuos_ligam_direto_logo_na_primeira_chamada() {
        let (a, b) = pair();
        friends(&a, &b);
        let (k, on_accept) = call(&a, &b);
        assert_eq!(on_accept, 3, "a resposta, o \"posso\" e o \"tenho video\"");
        let direct = run(&a, &b, 10, || k.audio_a.stats().direct && k.audio_b.stats().direct);
        assert!(direct, "A {:?} B {:?}", k.audio_a.stats(), k.audio_b.stats());
        assert_eq!(a.state(), (true, true, true, true));
        assert_eq!(b.state(), (true, true, true, true));
        assert_eq!(a.ops_to(&b).iter().filter(|&&op| op == OP_P2P_ADDRS).count(), 1, "uma vez por chamada");
        a.c.call_hangup(k.id).unwrap();
    }

    /// B nao tem A nos contactos (ou e uma app antiga, que nunca envia "posso" e ignora as ops
    /// 5 e 6): nenhum dos dois envia enderecos.
    #[test]
    fn so_um_lado_tem_o_outro_nos_contactos_nenhum_endereco_sai() {
        let (a, b) = pair();
        // A tem B nos contactos; B tira A da lista dele com o telemovel a tocar.
        friends(&a, &b);
        let (k, on_accept) = call_with(&a, &b, || {
            b.c.call_contacts_sync(vec![]).unwrap();
        });
        assert_eq!(on_accept, 2, "B so envia a resposta e o \"tenho video\"");
        run(&a, &b, 4, || false);
        assert_eq!(a.state(), (true, false, false, false), "A disse posso, mais nada");
        assert_eq!(b.state(), (false, true, false, false), "B ouviu, nao respondeu nem enviou enderecos");
        assert!(!a.ops_to(&b).contains(&OP_P2P_ADDRS) && !b.ops_to(&a).contains(&OP_P2P_ADDRS));
        assert!(!b.ops_to(&a).contains(&OP_P2P_READY));
        assert!(!k.audio_a.stats().direct && !k.audio_b.stats().direct);
        assert!(k.audio_b.p2p_local_candidates().is_none(), "B nem recolheu enderecos");
    }

    /// A rede de A muda a meio: A anuncia o endereco novo e a ligacao direta volta por ele.
    #[test]
    fn mudar_de_rede_a_meio_anuncia_o_endereco_novo() {
        let (a, b) = pair();
        friends(&a, &b);
        let (k, _) = call(&a, &b);
        let direct = || k.audio_a.stats().direct && k.audio_b.stats().direct;
        assert!(run(&a, &b, 10, direct));
        let sent = |p: &Peer, to: &Peer| p.ops_to(to).iter().filter(|&&op| op == OP_P2P_ADDRS).count();
        let addrs_of_a = || crate::client::relock(&b.c.calls).cur.as_ref().unwrap().p2p.peer_addrs.clone().unwrap();
        assert!(addrs_of_a().iter().all(|x| x.ip().to_string() == "127.0.0.1"));

        k.audio_a.test_change_address("127.0.0.2".parse().unwrap());
        assert!(run(&a, &b, 10, || sent(&a, &b) == 2), "A anuncia a lista nova");
        assert!(addrs_of_a().iter().all(|x| x.ip().to_string() == "127.0.0.2"), "{:?}", addrs_of_a());
        assert_eq!(sent(&b, &a), 1, "B nao mudou: nao repete a dele");
        // Direto outra vez, ja sem o caminho antigo (o socket fechou), e assim fica.
        assert!(run(&a, &b, 15, direct), "A {:?} B {:?}", k.audio_a.stats(), k.audio_b.stats());
        run(&a, &b, 4, || false);
        assert!(direct() && sent(&a, &b) == 2, "A {:?} B {:?}", k.audio_a.stats(), k.audio_b.stats());
    }

    /// Uma lista igual nao se repete, e ha um maximo por chamada.
    #[test]
    fn listas_de_enderecos_so_quando_mudam_e_com_teto() {
        let mut s = SentAddrs::default();
        let at = |p: u16| vec![SocketAddr::from(([10, 0, 0, 1], p))];
        assert!(!s.changed(&[]), "sem enderecos nao se envia nada");
        assert!(s.changed(&at(1)) && !s.changed(&at(1)) && s.changed(&at(2)) && s.changed(&at(1)));
        let more = (10..60).filter(|p| s.changed(&at(*p))).count();
        assert_eq!(3 + more, MAX_ADDR_LISTS as usize);
    }

    /// Bloquear ou apagar o contacto a meio de uma chamada direta: o audio volta ao relay.
    #[test]
    fn bloquear_ou_apagar_a_meio_volta_ao_relay() {
        for block in [true, false] {
            let (a, b) = pair();
            friends(&a, &b);
            let (k, _) = call(&a, &b);
            assert!(run(&a, &b, 10, || k.audio_a.stats().direct && k.audio_b.stats().direct));
            if block {
                b.c.block_contact(a.cid()).unwrap();
            } else {
                b.c.delete_contact(a.cid()).unwrap();
            }
            assert!(!b.allowed(&a));
            assert!(run(&a, &b, 2, || !k.audio_b.stats().direct), "bloquear: {block}");
        }
    }

    /// Sair da lista de contactos (a app passa a lista sem ele) tambem volta ao relay.
    #[test]
    fn sair_da_lista_volta_ao_relay() {
        let (a, b) = pair();
        friends(&a, &b);
        let (k, _) = call(&a, &b);
        assert!(run(&a, &b, 10, || k.audio_a.stats().direct && k.audio_b.stats().direct));
        a.c.call_contacts_sync(vec![]).unwrap();
        assert!(run(&a, &b, 2, || !k.audio_a.stats().direct));
        assert!(!a.allowed(&b));
    }

    #[test]
    fn regra_da_ligacao_direta() {
        let (a, b) = pair();
        assert!(!a.allowed(&b), "fora dos contactos");
        a.c.call_contacts_sync(vec![b.cid()]).unwrap();
        assert!(a.allowed(&b), "contacto: logo, sem perguntar nada");
        a.c.block_contact(b.cid()).unwrap();
        assert!(!a.allowed(&b), "bloqueado");
        a.c.unblock_contact(b.cid()).unwrap();
        assert!(a.allowed(&b));
        a.c.delete_contact(b.cid()).unwrap();
        assert!(!a.allowed(&b), "apagado");
    }

    /// A resposta guardada pela antiga janela de aviso (0005) e apagada e nao conta: um "Agora
    /// nao" antigo ja nao tira a ligacao direta, nem um OK antigo a da a quem nao e contacto.
    #[test]
    fn resposta_antiga_da_janela_e_apagada() {
        let (a, b) = pair();
        {
            let c = a.c.lock().unwrap();
            st::kv_set(&c, &format!("{KV_DIRECT_OLD}{}", b.cid()), &[0]).unwrap();
        }
        a.c.call_contacts_sync(vec![b.cid()]).unwrap();
        assert!(a.allowed(&b));
        let c = a.c.lock().unwrap();
        assert_eq!(st::kv_get(&c, &format!("{KV_DIRECT_OLD}{}", b.cid())).unwrap(), None);
    }

    // ------------------------------------------------------------------ video

    /// Chamada atendida e ja em ligacao direta (aqui nao ha relay), com eventos limpos.
    fn video_call(a: &Peer, b: &Peer) -> Call {
        friends(a, b);
        let (k, _) = call(a, b);
        assert!(run(a, b, 10, || k.audio_a.stats().direct && k.audio_b.stats().direct));
        k
    }

    /// O video so sai pela ligacao direta (0.9.53): com a maquina carregada (testes em paralelo)
    /// o direto pode demorar um instante a estar bom. Espera ate o video sair.
    fn sends(a: &Peer, b: &Peer, audio: &crate::call_audio::CallAudio) -> bool {
        run(a, b, 10, || audio.video_params().send)
    }

    fn video_events(p: &Peer) -> Vec<CallEvent> {
        p.c.call_events().unwrap().into_iter().filter(|e| matches!(e, CallEvent::Video { .. })).collect()
    }

    /// Codificador de teste: empurra imagens como a app (segue `send` e `keyframe_seq`).
    fn push_frames(audio: &crate::call_audio::CallAudio, n: usize) -> usize {
        let mut seq = None;
        let mut sent = 0;
        for i in 0..n {
            let p = audio.video_params();
            if p.send {
                let key = seq != Some(p.keyframe_seq);
                if audio.video_push(vec![i as u8; if key { 6000 } else { 1500 }], key, 90, 0) {
                    sent += 1;
                    if key {
                        seq = Some(p.keyframe_seq);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(33));
        }
        sent
    }

    fn pull_all(audio: &crate::call_audio::CallAudio, ms: u64) -> usize {
        let t = Instant::now();
        let mut got = 0;
        while t.elapsed() < Duration::from_millis(ms) {
            if audio.video_pull(50).is_some() {
                got += 1;
            }
        }
        got
    }

    #[test]
    fn video_so_sai_depois_de_quem_recebe_aceitar() {
        let (a, b) = pair();
        let k = video_call(&a, &b);
        // Os dois disseram que tem video: o botao da camara aparece.
        assert!(a.c.call_video_supported(k.id.clone()).unwrap() && b.c.call_video_supported(k.id.clone()).unwrap());
        // A liga a camara: e um pedido. Nada sai de A antes de B aceitar.
        a.c.call_video_set_camera(k.id.clone(), true).unwrap();
        assert!(!k.audio_a.video_params().send);
        assert!(!k.audio_a.video_push(vec![1; 5000], true, 0, 0), "nada sai antes de B aceitar");
        deliver(&a, &b);
        let ev = video_events(&b);
        assert!(
            ev.iter().any(|e| matches!(e, CallEvent::Video { supported: true, peer_camera: true, .. })),
            "B ve o pedido: {ev:?}"
        );
        // (A, ao ligar a camara, tambem aceita o video de B: peer_accepts do lado de B.)
        assert!(!k.audio_b.video_params().send, "B nao tem a camara ligada");
        // B escolhe "Ver": o video de A passa a sair e a chegar; o de B nao (camara desligada).
        b.c.call_video_respond(k.id.clone(), VideoResponse::View).unwrap();
        deliver(&b, &a);
        let ev = video_events(&a);
        assert!(ev.iter().any(|e| matches!(e, CallEvent::Video { peer_accepts: true, .. })), "{ev:?}");
        std::thread::scope(|sc| {
            sc.spawn(|| push_frames(&k.audio_a, 60));
            let got = pull_all(&k.audio_b, 2_500);
            assert!(got >= 40, "B so recebeu {got} imagens");
        });
        assert!(!k.audio_b.video_params().send && !k.audio_b.video_push(vec![1; 5000], true, 0, 0), "a camara de B esta desligada");
        // A desliga a camara: para de sair.
        a.c.call_video_set_camera(k.id.clone(), false).unwrap();
        assert!(!k.audio_a.video_push(vec![1; 5000], true, 0, 0));
        a.c.call_hangup(k.id).unwrap();
    }

    #[test]
    fn pausa_local_da_camara_nada_sai_nem_avisa_e_volta() {
        let (a, b) = pair();
        let k = video_call(&a, &b);
        a.c.call_video_set_camera(k.id.clone(), true).unwrap();
        deliver(&a, &b);
        b.c.call_video_respond(k.id.clone(), VideoResponse::View).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        b.c.call_events().unwrap();
        assert!(sends(&a, &b, &k.audio_a));
        // A app de A sai do ecra: nada sai e B nao recebe aviso nenhum.
        k.audio_a.video_hold(true);
        assert!(!k.audio_a.video_params().send);
        assert!(!k.audio_a.video_push(vec![1; 5000], true, 0, 0), "nada sai em pausa");
        assert_eq!(deliver(&a, &b), 0, "a pausa nao manda nada ao outro lado");
        assert!(video_events(&b).is_empty());
        // Uma autorizacao nova do nucleo (B volta a responder) nao tira a pausa.
        b.c.call_video_respond(k.id.clone(), VideoResponse::View).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        assert!(!k.audio_a.video_params().send, "a pausa fica ate a app a tirar");
        // A volta ao ecra: o video volta a sair e a chegar a B.
        k.audio_a.video_hold(false);
        assert!(sends(&a, &b, &k.audio_a));
        std::thread::scope(|sc| {
            sc.spawn(|| push_frames(&k.audio_a, 60));
            let got = pull_all(&k.audio_b, 2_500);
            assert!(got >= 40, "B so recebeu {got} imagens depois da pausa");
        });
        // A pausa nunca autoriza: com a camara desligada, tirar a pausa nao faz sair nada.
        a.c.call_video_set_camera(k.id.clone(), false).unwrap();
        k.audio_a.video_hold(true);
        k.audio_a.video_hold(false);
        assert!(!k.audio_a.video_params().send);
        assert!(!k.audio_a.video_push(vec![1; 5000], true, 0, 0));
        a.c.call_hangup(k.id).unwrap();
    }

    #[test]
    fn agora_nao_nada_chega_e_quem_pediu_fica_a_saber() {
        let (a, b) = pair();
        let k = video_call(&a, &b);
        a.c.call_video_set_camera(k.id.clone(), true).unwrap();
        deliver(&a, &b);
        b.c.call_video_respond(k.id.clone(), VideoResponse::NotNow).unwrap();
        deliver(&b, &a);
        let ev = video_events(&a);
        assert!(ev.iter().any(|e| matches!(e, CallEvent::Video { peer_declined: true, peer_accepts: false, .. })), "{ev:?}");
        assert!(!k.audio_a.video_push(vec![1; 5000], true, 0, 0));
        assert!(k.audio_b.video_pull(300).is_none());
        // A volta a ligar a camara mais tarde: e um pedido novo (a recusa antiga nao vale).
        a.c.call_video_set_camera(k.id.clone(), false).unwrap();
        a.c.call_video_set_camera(k.id.clone(), true).unwrap();
        deliver(&a, &b);
        let ev = video_events(&b);
        assert!(ev.iter().any(|e| matches!(e, CallEvent::Video { peer_camera: true, .. })), "{ev:?}");
        b.c.call_video_respond(k.id.clone(), VideoResponse::View).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        assert!(sends(&a, &b, &k.audio_a));
    }

    #[test]
    fn ligar_a_minha_camara_aceita_a_dele() {
        let (a, b) = pair();
        let k = video_call(&a, &b);
        a.c.call_video_set_camera(k.id.clone(), true).unwrap();
        deliver(&a, &b);
        b.c.call_video_respond(k.id.clone(), VideoResponse::ViewAndCamera).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        b.c.call_events().unwrap();
        assert!(sends(&a, &b, &k.audio_a) && sends(&a, &b, &k.audio_b), "os dois enviam");
        std::thread::scope(|sc| {
            sc.spawn(|| push_frames(&k.audio_a, 45));
            sc.spawn(|| push_frames(&k.audio_b, 45));
            sc.spawn(|| assert!(pull_all(&k.audio_a, 2_000) >= 25, "A ve B"));
            assert!(pull_all(&k.audio_b, 2_000) >= 25, "B ve A");
        });
    }

    /// App antiga do outro lado: nunca diz que tem video. Chamada so de voz, sem erro.
    #[test]
    fn app_antiga_chamada_so_de_voz() {
        let (a, b) = pair();
        crate::client::relock(&b.c.calls).no_video_caps = true;
        let k = video_call(&a, &b);
        run(&a, &b, 1, || false);
        assert!(!a.c.call_video_supported(k.id.clone()).unwrap(), "sem botao da camara");
        assert!(!b.c.call_video_supported(k.id.clone()).unwrap());
        assert!(matches!(a.c.call_video_set_camera(k.id.clone(), true), Err(QtError::InvalidInput { .. })));
        assert!(!k.audio_a.video_params().send);
        // A chamada de voz continua normal.
        assert!(k.audio_a.active() && k.audio_b.active());
        assert!(a.c.call_current().unwrap().is_some());
    }

    // ------------------------------------------------------------- videochamada e anuncio

    /// Botao da videochamada: quem recebe ve "Videochamada de [Nome]"; ao atender, o pedido da
    /// camara de quem ligou chega sozinho e quem atendeu escolhe se ve (como hoje). Nada do
    /// video sai antes disso.
    #[test]
    fn videochamada_quem_recebe_ve_e_escolhe() {
        let (a, b) = pair();
        friends(&a, &b);
        let url = "ws://127.0.0.1:9".to_string();
        let pin = qt_transport::generate_static_keypair().unwrap().public;
        let start = a.c.call_start_video(b.cid()).unwrap();
        let id = start.call_id;
        assert!(a.c.call_is_video(id.clone()).unwrap());
        let audio_a = a.c.call_audio_start(id.clone(), url.clone(), pin.clone()).unwrap();
        assert_eq!(deliver(&a, &b), 2, "a oferta e a op 7 \"videochamada\"");
        let ev = b.c.call_events().unwrap();
        assert!(matches!(ev[0], CallEvent::Incoming { .. }), "{ev:?}");
        assert!(ev.iter().any(|e| matches!(e, CallEvent::Video { .. })), "{ev:?}");
        assert!(b.c.call_is_video(id.clone()).unwrap(), "Videochamada de [Nome]");
        let audio_b = b.c.call_audio_start(id.clone(), url, pin).unwrap();
        // A tocar: a camara de A esta ligada so deste lado, nada sai.
        assert!(!audio_a.video_params().send && !audio_a.video_push(vec![1; 5000], true, 0, 0));
        b.c.call_accept(id.clone()).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        // A recebeu "tenho video" de B: o pedido da camara segue sozinho.
        assert!(a.ops_to(&b).contains(&OP_VIDEO));
        assert_eq!((audio_a.video_params().send, audio_a.video_params().paused), (false, None), "B ainda nao aceitou");
        deliver(&a, &b);
        let ev = b.c.call_events().unwrap();
        assert!(ev.iter().any(|e| matches!(e, CallEvent::Video { peer_camera: true, .. })), "B ve o pedido: {ev:?}");
        b.c.call_video_respond(id.clone(), VideoResponse::View).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        // B aceitou: o video de A fica autorizado. Aqui nao ha relay nem ligacao direta, e o video so
        // sai pelo direto (0.9.53): fica em pausa a espera dele.
        assert_eq!(audio_a.video_params().paused, Some(VideoPause::NoDirect), "B aceitou: o video de A espera pelo direto");
        assert!(!audio_b.video_params().send, "a camara de B continua desligada");
        a.c.call_hangup(id).unwrap();
    }

    /// Videochamada para quem afinal nao tem video (app antiga): so voz; desligar a camara
    /// funciona sem erro e nada e enviado.
    #[test]
    fn videochamada_para_quem_nao_tem_video_fica_so_voz() {
        let (a, b) = pair();
        crate::client::relock(&b.c.calls).no_video_caps = true;
        friends(&a, &b);
        let id = a.c.call_start_video(b.cid()).unwrap().call_id;
        deliver(&a, &b);
        b.c.call_events().unwrap();
        b.c.call_accept(id.clone()).unwrap();
        deliver(&b, &a);
        a.c.call_events().unwrap();
        assert!(!a.c.call_video_supported(id.clone()).unwrap());
        assert!(!a.ops_to(&b).contains(&OP_VIDEO), "sem pedido para quem nao tem video");
        assert!(a.c.call_video_set_camera(id.clone(), false).unwrap().is_none());
        a.c.call_hangup(id).unwrap();
    }

    /// "Tenho video" vai uma vez a cada contacto (de novo so com sessao nova); o botao da
    /// videochamada so aparece para contactos que o anunciaram. Uma build sem video nao anuncia.
    #[test]
    fn anuncio_do_video_uma_vez_por_contacto() {
        let (a, b) = pair();
        assert_eq!(a.c.call_contacts_sync(vec![b.cid()]).unwrap(), 1);
        assert_eq!(a.c.call_contacts_sync(vec![b.cid()]).unwrap(), 0, "ja anunciado");
        assert!(a.ops_to(&b).contains(&OP_CAPS));
        deliver(&a, &b);
        assert!(b.c.call_video_contacts().unwrap().is_empty(), "A ainda nao esta nos contactos de B");
        crate::client::relock(&b.c.calls).no_video_caps = true;
        assert_eq!(b.c.call_contacts_sync(vec![a.cid()]).unwrap(), 0, "sem video: nada a anunciar");
        assert!(b.c.call_video_contacts().unwrap().is_empty(), "sem video: sem botao");
        crate::client::relock(&b.c.calls).no_video_caps = false;
        assert_eq!(b.c.call_video_contacts().unwrap(), vec![a.cid()]);
        // A nunca recebeu o anuncio de B: sem botao do lado de A.
        assert!(a.c.call_video_contacts().unwrap().is_empty());
        // Sessao nova (B reinstalou): o anuncio volta a seguir.
        forget_sent(&a.c.lock().unwrap(), &b.cid()).unwrap();
        assert_eq!(a.c.call_contacts_sync(vec![b.cid()]).unwrap(), 1);
    }

    /// Conversas de antes da 1.4.0: o anuncio diz se a app abre envelopes fechados por inteiro. O das
    /// apps antigas so diz que tem video.
    #[test]
    fn anuncio_diz_que_envelopes_a_app_abre() {
        let (a, b) = pair();
        let opens = |p: &Peer, other: &Peer| crate::peer_ids::opens_v3(&p.c.lock().unwrap(), &other.cid()).unwrap();
        for (p, other) in [(&a, &b), (&b, &a)] {
            crate::peer_ids::set_opens_v3(&p.c.lock().unwrap(), &other.cid(), false).unwrap();
        }
        a.add(&b);
        assert!(opens(&b, &a) && !opens(&a, &b));
        let old = encode(OP_CAPS, &CAPS_ANNOUNCE_ID, &[CAP_VIDEO]);
        queue_until(&a.c, &a.c.lock().unwrap(), &b.cid(), &old, None, 0).unwrap();
        deliver(&a, &b);
        assert!(!opens(&b, &a));
    }

    /// Uma chamada atendida e longa sem "tenho video" do outro: ele deixou de ter video.
    #[test]
    fn sem_video_numa_chamada_longa_o_botao_desaparece() {
        let (a, b) = pair();
        a.add(&b);
        b.add(&a);
        assert_eq!(a.c.call_video_contacts().unwrap(), vec![b.cid()]);
        crate::client::relock(&b.c.calls).no_video_caps = true;
        let (k, _) = call(&a, &b);
        run(&a, &b, 1, || false);
        if let Some(cur) = crate::client::relock(&a.c.calls).cur.as_mut() {
            cur.since -= NO_CAPS_AFTER_MS;
        }
        a.c.call_hangup(k.id).unwrap();
        assert!(a.c.call_video_contacts().unwrap().is_empty());
    }
}
