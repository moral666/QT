//! Trata uma ligacao de cliente: handshake Noise (via `transport/`),
//! AUTENTICACAO obrigatoria (assinatura Ed25519 ligada ao hash do handshake)
//! e depois o loop de `ClientMessage`s -> `ServerMessage`s, sempre dentro do
//! canal Noise.
//!
//! Garantias deste modulo:
//! - nenhuma operacao sobre filas/bundles sem autenticacao previa;
//! - um utilizador so le/apaga a PROPRIA fila e so regista o PROPRIO bundle;
//! - timeouts de handshake, autenticacao e inatividade;
//! - limites de tamanho por campo; `user_id` validado (64 hex);
//! - erros enviados ao cliente sao genericos (nunca detalhes da base nem do Redis).
//! - qualquer frame que nao decifre (corrompido/repetido/fora de ordem)
//!   encerra a sessao.

use crate::protocol::{
    deserialize_client_message, is_valid_user_id, serialize_server_message,
    user_id_from_signing_public, ClientMessage, DeliveredMessage, ServerMessage, AUTH_CONTEXT,
};
use crate::blobs::{b64, BlobError, Remetente};
use crate::stats::{self, STATS};
use base64::Engine;
use crate::remocao::Prova;
use crate::store::{Store, StoreError};
use ed25519_dalek::{Signature, VerifyingKey};
use qt_core::order::OrderKind;
use qt_core::primitives::verify_signature;
use qt_transport::ws_transport::{self, TransportError};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::net::TcpStream;

/// Maximo de payload estimado (JSON) por resposta `Messages` - cabe num frame Noise.
const MAX_PAGE_BYTES: usize = 40_000;
pub const MAX_SEALED_FROM: usize = 1024;
pub const MAX_CIPHERTEXT: usize = 14_000;
pub const MAX_BUNDLE: usize = 24_000;
pub const MAX_ACK_IDS: usize = 200;
/// Idades das contas, em segundos.
const DAY: u64 = 24 * 3600;
const WEEK: u64 = 7 * DAY;
const MONTH: u64 = 30 * DAY;
/// Provas de trabalho erradas numa ligacao antes de ela fechar.
const MAX_WRONG_POW: u8 = 3;
/// Verificacoes de prova de trabalho ao mesmo tempo, em todo o relay.
const POW_AT_ONCE: usize = 2;
/// Quanto espera uma prova pela vaga.
const POW_WAIT: Duration = Duration::from_secs(2);

fn pow_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| tokio::sync::Semaphore::new(POW_AT_ONCE))
}

/// O mesmo para as provas das apps antigas: uma de cada vez, fora das vagas das novas.
fn old_pow_slots() -> &'static tokio::sync::Semaphore {
    static SLOTS: OnceLock<tokio::sync::Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| tokio::sync::Semaphore::new(1))
}

const MB: u64 = 1024 * 1024;

#[derive(Debug, Clone)]
pub struct ServerConfig {
    pub handshake_timeout: Duration,
    pub auth_timeout: Duration,
    pub idle_timeout: Duration,
    /// Ligacoes por autenticar ao mesmo tempo, em todo o relay (0 = sem limite).
    pub max_unauthenticated: usize,
    /// Ligacoes autenticadas por conta; acima disto fecha-se a mais antiga (0 = sem limite).
    pub max_connections_per_user: usize,
    /// Exigir prova de trabalho (`qt_core::pow`) ao primeiro bundle de uma conta.
    pub require_pow: bool,
    /// Envelopes enviados por conta (`SendMessage`).
    pub send_rate: crate::limits::Rate,
    /// O mesmo nas primeiras 24 horas da conta.
    pub send_rate_new: crate::limits::Rate,
    /// Bytes postos em filas por conta, por dia.
    pub send_bytes: crate::limits::DailyRate,
    pub send_bytes_new: crate::limits::DailyRate,
    /// Bytes de copias de recuperacao por conta, por dia.
    pub backup_bytes: crate::limits::DailyRate,
    pub backup_bytes_new: crate::limits::DailyRate,
    /// Bytes por segundo enviados em cada ligacao (0 = sem limite).
    pub egress_per_sec: u64,
    /// Bytes enviados a cada conta, por dia.
    pub egress_bytes: crate::limits::DailyRate,
    pub egress_bytes_new: crate::limits::DailyRate,
    /// Paginas de mensagens entregues por conta. Acima disto, a resposta demora mais.
    pub fetch_rate: crate::limits::Rate,
    /// `RegisterPreKeyBundle` por conta.
    pub register_rate: crate::limits::Rate,
    /// Provas de trabalho verificadas em todo o relay.
    pub pow_rate: crate::limits::Rate,
    /// O mesmo para as apps antigas (sem prova leve): quota a parte, mais pequena.
    pub pow_rate_old: crate::limits::Rate,
    /// Contas novas em todo o relay.
    pub new_accounts: crate::limits::Rate,
    /// A segunda faixa de contas novas, com uma prova maior (`faixa.rs`).
    pub faixa: Arc<crate::faixa::Faixa>,
    /// `RegisterPushToken` por conta.
    pub push_token_rate: crate::limits::Rate,
    /// Ligacoes autenticadas sem conta neste relay, no total (0 = sem limites para elas).
    pub max_unregistered: usize,
    /// Tempo de inatividade de uma ligacao sem conta.
    pub unregistered_idle: Duration,
    /// Tempo maximo de uma ligacao sem conta.
    pub unregistered_life: Duration,
    /// Pedidos por ligacao sem conta.
    pub unregistered_requests: u32,
    /// Anexos novos por hora de uma conta sem premium, ou nos primeiros 7 dias (0 = sem limite).
    pub free_blobs_per_hour: u32,
    /// O mesmo para todas as outras contas, tambem com o bloqueio premium desligado.
    pub blobs_per_hour: u32,
    /// Confirmacoes de mensagens que a ligacao nao recebeu, por conta (`AckMessages`).
    pub ack_lookup_rate: crate::limits::Rate,
    /// Perguntas a outro relay por anexos que ainda nao conhece, por conta.
    pub fed_lookup_rate: crate::limits::Rate,
    /// One-time prekeys entregues de uma conta, por hora (0 = sem limite).
    pub otpks_per_hour: u32,
    /// Pedidos de bundle por conta (`FetchPreKeyBundle`).
    pub fetch_bundle_rate: crate::limits::Rate,
    /// Partes de copias de recuperacao enviadas ou pedidas por conta (`BackupPut`, `BackupGet`).
    pub backup_rate: crate::limits::Rate,
    /// Conta do operador (`hex` da chave Ed25519 de `/etc/qt/operator.pub`): so ela faz
    /// pedidos `Admin*` (denuncias e banimentos). `None` = desligados.
    pub operator: Option<String>,
    /// Federacao de relays (`federation.rs`): `None` = relay sozinho.
    pub federacao: Option<Arc<crate::federation::Federacao>>,
    /// Aceita contas novas (`RELAY_NOVAS_CONTAS=0` desliga: relay cheio, decidido pelo operador).
    /// As contas que ja tem continuam a renovar o registo.
    pub novas_contas: bool,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            // 5 + 5 s (antes 10 + 10): as apps fazem os dois em menos de 1 s, e uma
            // ligacao que nunca se autentica ocupa a vaga menos tempo.
            handshake_timeout: Duration::from_secs(5),
            auth_timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(300),
            max_unauthenticated: 2000,
            max_connections_per_user: 8,
            require_pow: true,
            // 300 seguidos e 300 por minuto: chega para conversas e grupos muito ativos
            // (e para avisar todos os contactos ao abrir a app), nao para spam em massa.
            send_rate: crate::limits::Rate { burst: 300, per_minute: 300 },
            send_rate_new: crate::limits::Rate { burst: 60, per_minute: 60 },
            send_bytes: crate::limits::DailyRate { per_day: 20 * MB },
            send_bytes_new: crate::limits::DailyRate { per_day: 5 * MB },
            backup_bytes: crate::limits::DailyRate { per_day: 3 * MB },
            backup_bytes_new: crate::limits::DailyRate { per_day: 400 * 1024 },
            egress_per_sec: 2 * MB,
            egress_bytes: crate::limits::DailyRate { per_day: 2048 * MB },
            egress_bytes_new: crate::limits::DailyRate { per_day: 200 * MB },
            fetch_rate: crate::limits::Rate { burst: 120, per_minute: 240 },
            register_rate: crate::limits::Rate { burst: 20, per_minute: 10 },
            pow_rate: crate::limits::Rate { burst: 120, per_minute: 600 },
            pow_rate_old: crate::limits::Rate { burst: 30, per_minute: 150 },
            new_accounts: crate::limits::Rate { burst: 300, per_minute: 30 },
            faixa: Arc::default(),
            // A app manda o token cada vez que se liga.
            push_token_rate: crate::limits::Rate { burst: 20, per_minute: 10 },
            max_unregistered: 2000,
            unregistered_idle: Duration::from_secs(30),
            unregistered_life: Duration::from_secs(120),
            unregistered_requests: 200,
            free_blobs_per_hour: 60,
            blobs_per_hour: 300,
            // As apps confirmam o que acabaram de receber na mesma ligacao: isto so acontece
            // quando ela cai entre receber e confirmar.
            ack_lookup_rate: crate::limits::Rate { burst: 30, per_minute: 30 },
            fed_lookup_rate: crate::limits::Rate { burst: 60, per_minute: 120 },
            otpks_per_hour: crate::federation::OTPKS_POR_HORA,
            fetch_bundle_rate: crate::limits::Rate { burst: 60, per_minute: 60 },
            // Uma copia tem ate 8 partes: chega para refazer a copia algumas vezes por minuto.
            backup_rate: crate::limits::Rate { burst: 40, per_minute: 20 },
            operator: None,
            federacao: None,
            novas_contas: true,
        }
    }
}

#[derive(Debug, Error)]
pub enum ConnectionError {
    #[error("erro de transporte: {0}")]
    Transport(#[from] TransportError),
    #[error("autenticacao falhou")]
    AuthFailed,
    #[error("demasiadas ligacoes por autenticar")]
    Busy,
}

pub async fn handle_connection(
    tcp_stream: TcpStream,
    store: Arc<Store>,
    server_static_private: Vec<u8>,
) -> Result<(), ConnectionError> {
    handle_connection_with(tcp_stream, store, server_static_private, &ServerConfig::default()).await
}

pub async fn handle_connection_with(
    tcp_stream: TcpStream,
    store: Arc<Store>,
    server_static_private: Vec<u8>,
    cfg: &ServerConfig,
) -> Result<(), ConnectionError> {
    // Sem o algoritmo de Nagle: as respostas sao pequenas e seguidas (ex.: um
    // `BlobStatus` por cada bloco de um anexo) e o Nagle segurava cada uma a espera
    // do ACK do cliente. Com ele, enviar 25 MB demorava ~9x mais (docs/performance.md).
    let _ = tcp_stream.set_nodelay(true);
    // Vaga de "por autenticar": libertada logo que a autenticacao passa (ou a ligacao cai).
    let Some(unauthenticated) = crate::limits::UnauthenticatedSlot::try_acquire(cfg.max_unauthenticated) else {
        stats::inc(&STATS.rejected_unauthenticated);
        return Err(ConnectionError::Busy);
    };
    let (mut ws, mut noise) =
        match ws_transport::server_accept_with(tcp_stream, &server_static_private, cfg.handshake_timeout).await {
            Ok(x) => x,
            Err(e) => {
                stats::inc(&STATS.handshake_failed);
                return Err(e.into());
            }
        };

    // ---------- Autenticacao obrigatoria (1.a mensagem) ----------
    let first = ws_transport::receive_encrypted_timeout(&mut ws, &mut noise, cfg.auth_timeout).await?;
    let user_id = match deserialize_client_message(&first) {
        Ok(ClientMessage::Authenticate { signing_public, signature }) => {
            match verify_auth(&signing_public, &signature, noise.handshake_hash()) {
                true => user_id_from_signing_public(&signing_public),
                false => {
                    stats::inc(&STATS.auth_failed);
                    reply(&mut ws, &mut noise, &err("autenticacao invalida")).await?;
                    ws_transport::close_gracefully(&mut ws).await;
                    return Err(ConnectionError::AuthFailed);
                }
            }
        }
        _ => {
            stats::inc(&STATS.auth_failed);
            reply(&mut ws, &mut noise, &err("autenticacao necessaria")).await?;
            ws_transport::close_gracefully(&mut ws).await;
            return Err(ConnectionError::AuthFailed);
        }
    };
    // Conta banida pelo operador: recusada. No mesmo pedido: a conta tem bundle? (marca da
    // ligacao, para o `SendMessage` nao o verificar a cada mensagem nem o registo voltar a
    // perguntar se esta banida).
    let estado = async {
        let estado = store.auth_state(&user_id).await?;
        // Sem conta aqui porque afinal era de outro relay (recuperada com esse em baixo): a espera
        // de mensagens responde logo com o nome dele, para a app mudar.
        let movida = match &cfg.federacao {
            Some(_) if !estado.1 => store.fed_movida(&user_id).await?,
            _ => None,
        };
        Ok::<_, StoreError>((estado, movida))
    };
    let ((banned, registered, created_ms), movida) = match estado.await {
        Ok(e) => e,
        // A base falhou: fecha sem responder e a app volta a ligar daqui a pouco. Um erro aqui era
        // definitivo para ela, e "sem conta" nao era verdade.
        Err(_) => {
            stats::inc(&STATS.internal_errors);
            ws_transport::close_gracefully(&mut ws).await;
            return Ok(());
        }
    };
    if banned {
        stats::inc(&STATS.auth_failed);
        reply(&mut ws, &mut noise, &err(crate::protocol::BANNED)).await?;
        ws_transport::close_gracefully(&mut ws).await;
        return Err(ConnectionError::AuthFailed);
    }
    stats::inc(&STATS.auth_ok);
    drop(unauthenticated);
    // No maximo `max_connections_per_user` por conta: as mais antigas fecham.
    let (slot, closed) = crate::limits::UserSlot::register(&user_id, cfg.max_connections_per_user);
    slot.set_registered(registered);
    slot.set_created_ms(created_ms);
    stats::add(&STATS.closed_oldest, closed as u64);
    // Sem conta aqui (a registar-se ou a buscar a copia): grupo proprio, mais pequeno e com menos
    // tempo. O operador nao tem conta nem precisa de ter.
    let limited = !registered && cfg.max_unregistered > 0 && cfg.operator.as_deref() != Some(user_id.as_str());
    let mut unregistered = None;
    if limited {
        match crate::limits::UnregisteredSlot::try_acquire(cfg.max_unregistered, slot.close_handle()) {
            Some(s) => unregistered = Some(s),
            None => {
                stats::inc(&STATS.unregistered_closed);
                ws_transport::close_gracefully(&mut ws).await;
                return Ok(());
            }
        }
    }
    // Conta que passou das 24 horas e voltou: o bundle fica com o prazo normal.
    if registered && created_ms != 0 && !slot.younger_than(DAY) {
        let _ = store.renew_bundle(&user_id).await;
    }
    reply(&mut ws, &mut noise, &ServerMessage::Ack).await?;

    // ---------- Loop principal ----------
    // Pedido que chegou a meio de uma espera (WaitMessages): tratado a seguir.
    let mut pending: Option<Vec<u8>> = None;
    let mut session = Session {
        slot: &slot,
        delivered: Vec::new(),
        last_send: None,
        probe: IdaProbe::default(),
        pow_wrong: 0,
        close: false,
        read: false,
        unregistered_left: cfg.unregistered_requests,
        movida,
        out_tokens: cfg.egress_per_sec as f64,
        out_at: Instant::now(),
    };
    let main_loop = async {
        loop {
            // Acabou de se registar: passa a ser uma ligacao normal.
            if unregistered.is_some() && slot.registered() {
                unregistered = None;
            }
            let idle = if unregistered.is_some() { cfg.unregistered_idle } else { cfg.idle_timeout };
            let payload = match pending.take() {
                Some(p) => p,
                None => match next_request(&mut ws, &mut noise, idle, &mut session.probe).await {
                    Some(p) => p,
                    // Fecho normal, timeout de inatividade ou frame invalido: encerra a sessao.
                    None => break,
                },
            };
            if unregistered.is_some() {
                if session.unregistered_left == 0 {
                    stats::inc(&STATS.unregistered_closed);
                    break;
                }
                session.unregistered_left -= 1;
            }
            let mut sent_message = false;
            let response = match deserialize_client_message(&payload) {
                Ok(ClientMessage::WaitMessages { user_id: asked, timeout_secs }) => {
                    match wait_messages(&store, &user_id, &asked, timeout_secs, &mut ws, &mut noise, &mut session).await {
                        WaitEnd::Reply(r) => r,
                        WaitEnd::ReplyThen(r, next) => {
                            pending = Some(next);
                            r
                        }
                        WaitEnd::Closed => break,
                    }
                }
                Ok(m) => {
                    sent_message = matches!(m, ClientMessage::SendMessage { .. });
                    handle_client_message(&store, &user_id, m, cfg, &mut session).await
                }
                Err(_) => {
                    stats::inc(&STATS.invalid_requests);
                    err(crate::protocol::UNKNOWN_REQUEST)
                }
            };
            // Muitas paginas seguidas: esta demora mais a sair.
            if matches!(&response, ServerMessage::Messages { messages } if !messages.is_empty())
                && !crate::limits::allow(crate::limits::Limited::Fetch, &user_id, cfg.fetch_rate)
            {
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            let bytes = serialize_server_message(&response);
            session.pace(bytes.len(), cfg, &user_id).await;
            if ws_transport::send_encrypted(&mut ws, &mut noise, &bytes).await.is_err() {
                break;
            }
            if session.close {
                break;
            }
            // Acabou de enviar uma mensagem: mede a ida e volta ate este telemovel.
            if sent_message && matches!(response, ServerMessage::Ack) {
                if let Some(ping) = session.probe.start() {
                    if ws_transport::send_ping(&mut ws, ping).await.is_err() {
                        break;
                    }
                }
            }
        }
    };
    // Ligacao sem conta: tempo maximo.
    let life_end = async {
        tokio::time::sleep(cfg.unregistered_life).await;
        if !limited || slot.registered() {
            std::future::pending::<()>().await;
        }
        stats::inc(&STATS.unregistered_closed);
    };
    // Termina com o loop ou quando uma ligacao mais nova da mesma conta ocupa a vaga.
    tokio::select! {
        _ = main_loop => {}
        _ = slot.must_close() => {}
        _ = life_end => {}
    }
    ws_transport::close_gracefully(&mut ws).await;
    drop(slot);
    Ok(())
}

/// Mede o tempo de ida do telemovel ate ao relay: logo depois de aceitar uma
/// mensagem (`SendMessage`), o relay manda um ping nesta ligacao e espera pelo
/// pong. A ida e metade dessa ida e volta (ver `latency::ida_sample`). Um ping de
/// cada vez por ligacao; o conteudo e so um contador, para reconhecer o pong.
#[derive(Default)]
struct IdaProbe {
    counter: u64,
    sent: Option<(u64, std::time::Instant)>,
}

impl IdaProbe {
    /// Conteudo do ping a enviar, ou `None` se ainda ha um a espera de resposta.
    fn start(&mut self) -> Option<Vec<u8>> {
        let now = std::time::Instant::now();
        if let Some((_, at)) = self.sent {
            if now.duration_since(at) < crate::latency::MAX_ROUND_TRIP {
                return None;
            }
        }
        self.counter += 1;
        self.sent = Some((self.counter, now));
        Some(format!("qt-ida-{}", self.counter).into_bytes())
    }

    /// Chegou um pong: se for o do nosso ping, conta a ida e volta.
    fn pong(&mut self, payload: &[u8]) {
        if let Some((n, at)) = self.sent {
            if payload == format!("qt-ida-{n}").as_bytes() {
                self.sent = None;
                crate::latency::ida_sample(at.elapsed());
            }
        }
    }
}

/// Proximo pedido do cliente (ja decifrado). Pelo caminho responde a pings e
/// regista pongs. `None`: fecho, frame invalido ou `idle` sem pedidos.
async fn next_request(
    ws: &mut ws_transport::ServerWsStream,
    noise: &mut qt_transport::NoiseTransport,
    idle: Duration,
    probe: &mut IdaProbe,
) -> Option<Vec<u8>> {
    let deadline = tokio::time::Instant::now() + idle;
    loop {
        match tokio::time::timeout_at(deadline, ws_transport::next_incoming(ws)).await {
            Ok(ws_transport::Incoming::Data(frame)) => return noise.decrypt(&frame).ok(),
            Ok(ws_transport::Incoming::Pong(p)) => probe.pong(&p),
            Ok(ws_transport::Incoming::Control) => {}
            Ok(ws_transport::Incoming::Closed) | Err(_) => return None,
        }
    }
}

fn signing_public_of(user_id: &str) -> Option<[u8; 32]> {
    if !is_valid_user_id(user_id) {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&user_id[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

fn verify_auth(signing_public: &[u8], signature: &[u8], handshake_hash: &[u8]) -> bool {
    let Ok(pk): Result<[u8; 32], _> = signing_public.try_into() else { return false };
    let Ok(sig): Result<[u8; 64], _> = signature.try_into() else { return false };
    let Ok(vk) = VerifyingKey::from_bytes(&pk) else { return false };
    let mut msg = AUTH_CONTEXT.to_vec();
    msg.extend_from_slice(handshake_hash);
    verify_signature(&vk, &msg, &Signature::from_bytes(&sig)).is_ok()
}

async fn reply(
    ws: &mut ws_transport::ServerWsStream,
    noise: &mut qt_transport::NoiseTransport,
    msg: &ServerMessage,
) -> Result<(), TransportError> {
    let bytes = serialize_server_message(msg);
    ws_transport::send_encrypted(ws, noise, &bytes).await
}

fn err(reason: &str) -> ServerMessage {
    ServerMessage::Error { reason: reason.to_string() }
}

enum WaitEnd {
    /// Responder e continuar a ler a ligacao.
    Reply(ServerMessage),
    /// Responder e depois tratar este pedido, que chegou a meio da espera (ja decifrado).
    ReplyThen(ServerMessage, Vec<u8>),
    /// A ligacao fechou (ou mandou um frame invalido) durante a espera.
    Closed,
}

/// `WaitMessages`: devolve a fila; se estiver vazia, espera ate chegar uma mensagem
/// para este utilizador ou ate `timeout_secs` (no maximo `waiters::MAX_WAIT_SECS`).
/// Durante a espera continua a ler a ligacao: responde logo a pings (a app Android
/// fecha a ligacao se o pong demorar) e, se chegar outro pedido, acaba a espera.
async fn wait_messages(
    store: &Store,
    me: &str,
    user_id: &str,
    timeout_secs: u64,
    ws: &mut ws_transport::ServerWsStream,
    noise: &mut qt_transport::NoiseTransport,
    session: &mut Session<'_>,
) -> WaitEnd {
    if user_id != me {
        return WaitEnd::Reply(err("so podes ler a tua propria fila"));
    }
    stats::inc(&STATS.wait_requests);
    let wait = Duration::from_secs(timeout_secs.min(crate::waiters::MAX_WAIT_SECS));
    // Regista a espera ANTES de olhar para a fila: uma mensagem que chegue entre o
    // "fila vazia" e o inicio da espera acorda-nos na mesma (nao fica 25 s parada).
    let waiter = crate::waiters::Waiter::register(me);
    let notified = waiter.notify().notified();
    tokio::pin!(notified);
    notified.as_mut().enable();
    match store.peek_messages(user_id, MAX_PAGE_BYTES).await {
        Ok(raw) if !raw.is_empty() => return WaitEnd::Reply(session.page(raw)),
        Ok(raw) => {
            if let Some(casa) = &session.movida {
                return WaitEnd::Reply(err(&crate::protocol::elsewhere(Some(casa))));
            }
            if wait.is_zero() {
                return WaitEnd::Reply(session.page(raw));
            }
        }
        Err(e) => return WaitEnd::Reply(internal(e)),
    }
    stats::inc(&STATS.waits);
    let deadline = tokio::time::sleep(wait);
    tokio::pin!(deadline);
    let mut next = None;
    loop {
        tokio::select! {
            _ = &mut notified => break,
            _ = &mut deadline => break,
            incoming = ws_transport::next_incoming(ws) => match incoming {
                ws_transport::Incoming::Control => continue,
                ws_transport::Incoming::Pong(p) => session.probe.pong(&p),
                ws_transport::Incoming::Data(frame) => match noise.decrypt(&frame) {
                    Ok(p) => {
                        next = Some(p);
                        break;
                    }
                    Err(_) => return WaitEnd::Closed,
                },
                ws_transport::Incoming::Closed => return WaitEnd::Closed,
            },
        }
    }
    let reply = match store.peek_messages(user_id, MAX_PAGE_BYTES).await {
        Ok(raw) => session.page(raw),
        Err(e) => internal(e),
    };
    match next {
        Some(p) => WaitEnd::ReplyThen(reply, p),
        None => WaitEnd::Reply(reply),
    }
}

/// Estado de uma ligacao autenticada usado pelos pedidos.
struct Session<'a> {
    slot: &'a crate::limits::UserSlot,
    /// Ids da ultima pagina entregue: a confirmacao apaga-os logo (`Store::ack_known`), sem ver
    /// onde estao na fila. Vazia (sem memoria) quando nao ha nada por confirmar.
    delivered: Vec<u64>,
    /// Ultima mensagem enviada por esta ligacao.
    last_send: Option<Instant>,
    /// Medicao do tempo de ida ate este telemovel (`IdaProbe`).
    probe: IdaProbe,
    /// Provas de trabalho erradas nesta ligacao.
    pow_wrong: u8,
    /// Fechar a ligacao depois desta resposta.
    close: bool,
    /// Ja confirmou mensagens nesta ligacao.
    read: bool,
    /// Pedidos que uma ligacao sem conta ainda pode fazer.
    unregistered_left: u32,
    /// A conta foi daqui para o relay com este nome (`fed:movida`).
    movida: Option<String>,
    /// Balde de bytes de saida desta ligacao.
    out_tokens: f64,
    out_at: Instant,
}

impl Session<'_> {
    /// Conta os bytes que vao sair e espera o que for preciso para nao passar do ritmo da ligacao.
    async fn pace(&mut self, len: usize, cfg: &ServerConfig, me: &str) {
        stats::add(&STATS.egress_bytes, len as u64);
        crate::limits::charge_daily(crate::limits::Limited::Egress, me, self.egress_rate(cfg), len as u64);
        if cfg.egress_per_sec == 0 {
            return;
        }
        let rate = cfg.egress_per_sec as f64;
        let now = Instant::now();
        self.out_tokens = (self.out_tokens + now.duration_since(self.out_at).as_secs_f64() * rate).min(rate);
        self.out_at = now;
        self.out_tokens -= len as f64;
        if self.out_tokens < 0.0 {
            tokio::time::sleep(Duration::from_secs_f64(-self.out_tokens / rate)).await;
        }
    }

    fn egress_rate(&self, cfg: &ServerConfig) -> crate::limits::DailyRate {
        if self.slot.younger_than(DAY) {
            cfg.egress_bytes_new
        } else {
            cfg.egress_bytes
        }
    }

    /// Esta conta ainda pode descarregar anexos e dados da Comunidade hoje?
    fn egress_left(&self, cfg: &ServerConfig, me: &str) -> bool {
        crate::limits::charge_daily(crate::limits::Limited::Egress, me, self.egress_rate(cfg), 0)
    }

    /// Resposta `Messages` com a pagina; os ids ficam guardados para a confirmacao.
    fn page(&mut self, page: Vec<crate::store::QueuedMessage>) -> ServerMessage {
        self.delivered = page.iter().map(|m| m.id).collect();
        messages(page)
    }

    /// A conta desta ligacao tem bundle? Usa a marca da ligacao e so pergunta a base
    /// quando ela nao esta posta; um sim fica guardado, com a idade da conta.
    async fn registered(&self, store: &Store, me: &str) -> Result<bool, StoreError> {
        if self.slot.registered() {
            return Ok(true);
        }
        // A conta foi registada noutra ligacao depois de esta abrir: a idade le-se agora, para
        // valerem os limites das contas novas.
        let (_, yes, created_ms) = store.auth_state(me).await?;
        if yes {
            self.slot.set_created_ms(created_ms);
            self.slot.set_registered(true);
        }
        Ok(yes)
    }
}

/// Resposta `Messages` (de `FetchMessages` ou `WaitMessages`).
fn messages(raw: Vec<crate::store::QueuedMessage>) -> ServerMessage {
    stats::inc(&STATS.fetches);
    stats::add(&STATS.delivered, raw.len() as u64);
    ServerMessage::Messages {
        messages: raw
            .into_iter()
            .map(|m| DeliveredMessage { id: m.id, sealed_from: m.sealed_from, ciphertext: m.ciphertext })
            .collect(),
    }
}

/// Resposta a uma mensagem passada a outro relay. `None`: a conta nao esta em nenhum.
fn entregue_noutro(r: crate::federation::Entrega) -> Option<ServerMessage> {
    match r {
        crate::federation::Entrega::Entregue => {
            stats::inc(&STATS.sends);
            stats::inc(&STATS.fed_out);
            Some(ServerMessage::Ack)
        }
        crate::federation::Entrega::Recusado(motivo) => {
            if motivo == crate::protocol::FED_UNAVAILABLE {
                stats::inc(&STATS.fed_unavailable);
            }
            Some(err(&motivo))
        }
        crate::federation::Entrega::NaoEsta => None,
    }
}

/// Erros internos nunca chegam ao cliente em detalhe.
fn internal(_e: StoreError) -> ServerMessage {
    stats::inc(&STATS.internal_errors);
    err("erro interno")
}

async fn handle_client_message(
    store: &Store,
    me: &str,
    msg: ClientMessage,
    cfg: &ServerConfig,
    session: &mut Session<'_>,
) -> ServerMessage {
    // Estes so com conta neste relay. O operador nao tem conta.
    let needs_account = matches!(
        msg,
        ClientMessage::FetchPreKeyBundle { .. }
            | ClientMessage::BlobGet { .. }
            | ClientMessage::BlobInfo { .. }
            | ClientMessage::BlobPut { .. }
            | ClientMessage::BlobDelete { .. }
            | ClientMessage::CommunityVersion
            | ClientMessage::CommunityIndex
            | ClientMessage::CommunityPhotos { .. }
    );
    if needs_account && cfg.operator.as_deref() != Some(me) {
        match session.registered(store, me).await {
            Ok(true) => {}
            Ok(false) => {
                stats::inc(&STATS.not_registered);
                return err(crate::protocol::NOT_REGISTERED);
            }
            Err(e) => return internal(e),
        }
    }
    // Os limites destes dependem da idade da conta: numa ligacao aberta antes do registo, ela
    // le-se antes de os aplicar. Quem nao tem conta e recusado mais abaixo, como sempre.
    let needs_age = matches!(
        msg,
        ClientMessage::SendMessage { .. }
            | ClientMessage::RegisterPreKeyBundle { .. }
            | ClientMessage::BlobCreate { .. }
            | ClientMessage::BackupPut { .. }
    );
    if needs_age {
        if let Err(e) = session.registered(store, me).await {
            return internal(e);
        }
    }
    let young = session.slot.younger_than(DAY);
    match msg {
        ClientMessage::Authenticate { .. } => err("ja autenticado"),
        ClientMessage::RegisterPreKeyBundle { user_id, bundle_bytes, pow, pow_light, pow_max, one_time_pre_keys } => {
            if user_id != me {
                return err("so podes registar o teu proprio bundle");
            }
            if !crate::limits::allow(crate::limits::Limited::Register, me, cfg.register_rate) {
                stats::limitado(&STATS.limited_register);
                return err(crate::protocol::RATE_LIMITED);
            }
            if bundle_bytes.is_empty() || bundle_bytes.len() > MAX_BUNDLE {
                return err("bundle com tamanho invalido");
            }
            // O bundle tem de pertencer a identidade AUTENTICADA: a chave Ed25519
            // embebida e a da ligacao, e a assinatura (que cobre a identidade
            // X25519, a signed pre-key e a prekey ML-KEM) tem de validar.
            let Some(signing) = signing_public_of(me) else { return err("identidade invalida") };
            if let Err(e) = qt_core::identity::verify_published_bundle(&bundle_bytes, &signing) {
                return err(match e {
                    qt_core::identity::IdentityError::WrongOwner => "o bundle nao pertence a esta identidade",
                    qt_core::identity::IdentityError::BadSignature => "assinatura do bundle invalida",
                    qt_core::identity::IdentityError::BadFormat => "bundle com formato invalido",
                });
            }
            if let Some(keys) = &one_time_pre_keys {
                if keys.len() > crate::protocol::MAX_OTPKS
                    || keys.iter().any(|k| k.len() != crate::protocol::OTPK_LEN || k[..4] == [0; 4])
                {
                    return err("one-time prekeys invalidas");
                }
            }
            // Banida: ja visto na autenticacao (banir fecha as ligacoes da conta, por isso
            // continua valido). Conta nova (ou que expirou): so com prova de trabalho valida.
            // A marca da ligacao diz se ja tem bundle; sem ela, pergunta-se a base (sem ler o bundle).
            let nova = match session.registered(store, me).await {
                Ok(yes) => !yes,
                Err(e) => return internal(e),
            };
            // Sem lugar para mais contas nenhumas, em nenhuma das faixas.
            let fechado = nova && (!cfg.novas_contas || store.sem_espaco_para_contas() || crate::limits::redis_tight());
            // A prova chega para a segunda faixa (`faixa.rs`)?
            let mut maior = false;
            if nova && cfg.require_pow {
                match check_pow(signing, pow, pow_light, pow_max, cfg).await {
                    PowCheck::Valid => {}
                    PowCheck::Bigger => maior = true,
                    PowCheck::Busy { maior } => {
                        stats::inc(&STATS.pow_limited);
                        return sem_vaga(cfg, pow_max.filter(|_| !fechado && !maior));
                    }
                    PowCheck::Wrong => {
                        stats::inc(&STATS.pow_rejected);
                        session.pow_wrong += 1;
                        session.close = session.pow_wrong >= MAX_WRONG_POW;
                        return err(crate::protocol::POW_REQUIRED);
                    }
                }
            }
            // Conta recuperada com o relay dela em baixo: a copia esta aqui, por isso nao e uma
            // conta nova para o teto nem para os limites das primeiras 24 horas.
            let recuperada = match nova {
                true => match store.backup_state(me).await {
                    Ok(e) => e.copia.is_some(),
                    Err(e) => return internal(e),
                },
                false => false,
            };
            // Teto de contas novas por relay, ou pouco espaco no disco: quem chega passa ao relay
            // seguinte da lista.
            let normal = || crate::limits::allow(crate::limits::Limited::NewAccount, "*", cfg.new_accounts);
            let cap = nova && !recuperada && cfg.novas_contas && (fechado || !((maior && cfg.faixa.conta()) || normal()));
            if cap {
                stats::inc(&STATS.accounts_new_refused);
            }
            // Relay fechado a contas novas (operador): se a conta ja existir noutro relay, diz
            // qual (sem reservar nada, para o registo la nao encontrar uma reserva daqui).
            if nova && !recuperada && (cap || !cfg.novas_contas) {
                if let Some(fed) = &cfg.federacao {
                    if let crate::federation::Onde::Par(n) = fed.onde_esta(me).await {
                        return err(&crate::protocol::elsewhere(Some(&n)));
                    }
                }
                return sem_vaga(cfg, pow_max.filter(|_| !fechado && !maior));
            }
            // Federacao: uma conta so existe num relay. So contas novas perguntam aos outros;
            // renovar o bundle (cada vez que a app abre) nao gasta nenhum pedido.
            let mut por_verificar = false;
            let fed = cfg.federacao.as_ref().filter(|_| nova);
            if let Some(fed) = fed {
                match fed.reservar(me).await {
                    crate::federation::Reserva::Livre { por_verificar: pv } => por_verificar = pv,
                    crate::federation::Reserva::NoutroRelay(n) => return err(&crate::protocol::elsewhere(n.as_deref())),
                    crate::federation::Reserva::Banida => return err(crate::protocol::BANNED),
                }
            }
            // Bundle, fim de uma eliminacao anterior e one-time prekeys numa so transacao.
            let age = match (nova && !recuperada, young) {
                (true, _) => crate::store::NewAccount::Created,
                (false, true) => crate::store::NewAccount::Young,
                (false, false) => crate::store::NewAccount::No,
            };
            // Algum relay nao respondeu: fica para verificar quando ele voltar (A1). Antes do
            // registo, para nunca haver aqui uma conta por verificar sem essa marca.
            let marcada = if por_verificar { store.fed_marcar_por_verificar(me).await } else { Ok(()) };
            let registo = match marcada {
                Ok(()) => store.register_full(me, bundle_bytes, one_time_pre_keys.as_deref(), age).await,
                Err(e) => Err(e),
            };
            if let Some(fed) = fed {
                fed.libertar(me);
            }
            match registo {
                Ok(backup) => {
                    session.slot.set_registered(true);
                    session.movida = None;
                    if let Some(fed) = &cfg.federacao {
                        fed.esquecer(me);
                    }
                    stats::inc(&STATS.bundles_registered);
                    if nova && !recuperada {
                        session.slot.set_created_ms(crate::store::now_ms());
                        stats::inc(&STATS.accounts_new);
                    }
                    // A app abriu: a copia de recuperacao (se houver) fica mais 90 dias.
                    if let Some(lookup) = backup {
                        let _ = store.renew_backup_of(me, &lookup).await;
                        if let Some(fed) = &cfg.federacao {
                            fed.copia_renovada(me).await;
                        }
                    }
                    ServerMessage::Ack
                }
                Err(e) => internal(e),
            }
        }
        ClientMessage::FetchPreKeyBundle { user_id } => {
            if !is_valid_user_id(&user_id) {
                return err("user_id invalido");
            }
            // Cada pedido gasta uma one-time prekey do contacto: sem limite, alguem
            // podia esvazia-las de proposito.
            if !crate::limits::allow(crate::limits::Limited::FetchBundle, me, cfg.fetch_bundle_rate) {
                stats::limitado(&STATS.limited_bundle);
                return err(crate::protocol::RATE_LIMITED);
            }
            match store.get_bundle(&user_id).await {
                Ok(Some(bundle_bytes)) => {
                    stats::inc(&STATS.bundles_fetched);
                    // Por alvo: quem pede muitas vezes o bundle de alguem nao lhe gasta as prekeys.
                    let one_time_pre_key = if crate::limits::allow_per_hour(crate::limits::Limited::Otpk, &user_id, cfg.otpks_per_hour) {
                        match store.pop_one_time_prekey(&user_id).await {
                            Ok(k) => k.filter(|k| k.len() == crate::protocol::OTPK_LEN),
                            Err(e) => return internal(e),
                        }
                    } else {
                        None
                    };
                    if one_time_pre_key.is_some() {
                        stats::inc(&STATS.otpks_served);
                    }
                    ServerMessage::PreKeyBundle { bundle_bytes, one_time_pre_key }
                }
                Ok(None) => {
                    // Federacao (fase 2): a conta pode estar noutro relay.
                    if let Some(fed) = &cfg.federacao {
                        if let Some(r) = fed.pedir_bundle(&user_id).await {
                            stats::inc(&STATS.fed_lookups);
                            stats::inc(&STATS.bundles_fetched);
                            return r;
                        }
                    }
                    stats::inc(&STATS.bundles_not_found);
                    ServerMessage::PreKeyBundleNotFound
                }
                Err(e) => internal(e),
            }
        }
        ClientMessage::SendMessage { to, sealed_from, ciphertext, silent, wake } => {
            if !is_valid_user_id(&to) {
                return err("destinatario invalido");
            }
            if sealed_from.len() > MAX_SEALED_FROM || ciphertext.is_empty() || ciphertext.len() > MAX_CIPHERTEXT {
                return err("mensagem com tamanho invalido");
            }
            let (rate, bytes) = if young { (cfg.send_rate_new, cfg.send_bytes_new) } else { (cfg.send_rate, cfg.send_bytes) };
            if !crate::limits::allow(crate::limits::Limited::Send, me, rate)
                || !crate::limits::allow_daily(crate::limits::Limited::SendBytes, me, bytes, ciphertext.len() as u64)
                || (young && crate::limits::redis_tight())
            {
                stats::limitado(if young { &STATS.limited_send_new } else { &STATS.limited_send });
                return err(crate::protocol::RATE_LIMITED);
            }
            // Fazer chamadas e pago (0.9.21): a oferta vai com a campainha marcada.
            if wake == Some(crate::protocol::WakeKind::Call) {
                match store.premium_allows(me).await {
                    Ok(true) => {}
                    Ok(false) => return err(crate::protocol::PREMIUM_REQUIRED),
                    Err(e) => return internal(e),
                }
            }
            // Remetente ja visto com bundle nesta ligacao: nao e verificado outra vez.
            let sender = match session.slot.registered() {
                true => crate::store::Sender::Registered,
                false => crate::store::Sender::Check(me),
            };
            let new_sender = session.slot.younger_than(WEEK);
            // Envios seguidos (ex.: um grupo) nao esperam que cada um confirme.
            let ja = wake.is_some() || session.last_send.replace(Instant::now()).is_some_and(|t| t.elapsed() < Duration::from_secs(1));
            let _a_enviar = store.a_enviar(me);
            let mensagem = crate::federation::Mensagem {
                sealed_from: &sealed_from,
                ciphertext: &ciphertext,
                silent,
                wake,
                jovem: new_sender,
                ja,
            };
            // Ja se sabe que o destinatario esta noutro relay: vai logo para la.
            if let (Some(fed), crate::store::Sender::Registered) = (&cfg.federacao, sender) {
                if let Some(r) = fed.entregar_conhecida(&to, &mensagem).await.and_then(entregue_noutro) {
                    return r;
                }
            }
            let local = store.entregar(sender, &to, &sealed_from, &ciphertext, new_sender, ja).await;
            // Federacao (fase 2): destinatario que nao esta neste relay (ou que apagou a conta
            // AQUI e pode existir noutro). So para quem esta registado neste relay.
            if let (Some(fed), Err(StoreError::RecipientUnknown | StoreError::RecipientDeleted)) = (&cfg.federacao, &local) {
                if matches!(local, Err(StoreError::RecipientUnknown)) || matches!(session.registered(store, me).await, Ok(true)) {
                    if let Some(r) = entregue_noutro(fed.entregar(&to, &mensagem).await) {
                        return r;
                    }
                }
            }
            match local {
                Ok(crate::store::Entrada::Entregue) => {
                    stats::inc(&STATS.sends);
                    ServerMessage::Ack
                }
                Ok(crate::store::Entrada::NaFila { id, avisada }) => {
                    stats::inc(&STATS.sends);
                    // Tempo de entrega: so conta se o destinatario estava ligado (app
                    // aberta). Com a app fechada mediria quanto tempo a pessoa demorou
                    // a abri-la, nao quanto o servico demorou a entregar.
                    if crate::waiters::is_online(&to) {
                        crate::latency::queued(id);
                    }
                    // Entrega imediata: acorda o destinatario se estiver a espera (WaitMessages).
                    crate::waiters::wake(&to);
                    // App fechada (ninguem a espera): campainha pela Google (FCM), vazia.
                    // Recibos, reacoes e presenca (`silent`) nao tocam. Chamadas: campainha marcada.
                    if (!silent || wake.is_some()) && !avisada {
                        crate::push::after_enqueue(store, &to, wake).await;
                    }
                    ServerMessage::Ack
                }
                Err(StoreError::QueueFull) => {
                    stats::inc(&STATS.queue_full);
                    err("fila do destinatario cheia")
                }
                Err(StoreError::RecipientDeleted) => err(crate::protocol::RECIPIENT_DELETED),
                Err(StoreError::SenderNotRegistered) => {
                    stats::inc(&STATS.not_registered);
                    match &session.movida {
                        Some(casa) => err(&crate::protocol::elsewhere(Some(casa))),
                        None => err(crate::protocol::NOT_REGISTERED),
                    }
                }
                Err(StoreError::RecipientUnknown) => {
                    stats::inc(&STATS.recipient_unknown);
                    err(crate::protocol::RECIPIENT_UNKNOWN)
                }
                Err(e) => internal(e),
            }
        }
        ClientMessage::DeleteAccount { user_id, at_ms, sig } => {
            if user_id != me {
                return err("so podes apagar a tua propria conta");
            }
            // Uma falha a meio responde com erro, e a app volta a pedir: so se diz que esta apagada
            // com tudo apagado.
            let apagada = async {
                store.set_premium(&user_id, 0).await?;
                let existia = store.delete_account(&user_id).await?;
                crate::limits::UserSlot::forget_registered(&user_id);
                Ok((existia, store.delete_backup(&user_id).await?))
            };
            match apagada.await {
                Ok((existia, tinha_copia)) => {
                    // Com a assinatura da conta, ela sai tambem do relay onde esteja registada.
                    let prova = Prova::do_dono(&user_id, true, at_ms, sig).filter(|_| existia || tinha_copia);
                    pedir_aos_pares(store, cfg, &user_id, prova, tinha_copia).await;
                    if existia {
                        stats::inc(&STATS.accounts_deleted);
                    }
                    ServerMessage::Ack
                }
                Err(e) => internal(e),
            }
        }
        ClientMessage::RegisterPushToken { user_id, token } => {
            if user_id != me {
                return err("so podes registar o teu proprio token");
            }
            if !token.is_empty() && !crate::protocol::is_valid_push_token(&token) {
                return err("token invalido");
            }
            // Desligar as notificacoes (token vazio) nunca se recusa.
            if !token.is_empty() && !crate::limits::allow(crate::limits::Limited::PushToken, me, cfg.push_token_rate) {
                stats::inc(&STATS.rate_limited);
                return err(crate::protocol::RATE_LIMITED);
            }
            // Guardar um token (ate 4 KB, 90 dias) so com conta registada: chaves
            // descartaveis enchiam o relay. Apagar (token vazio) e sempre permitido.
            if !token.is_empty() {
                match session.registered(store, me).await {
                    Ok(true) => {}
                    Ok(false) => {
                        stats::inc(&STATS.not_registered);
                        return err(crate::protocol::NOT_REGISTERED);
                    }
                    Err(e) => return internal(e),
                }
            }
            match store.set_push_token(&user_id, (!token.is_empty()).then_some(token.as_str())).await {
                Ok(()) => {
                    stats::inc(&STATS.push_registered);
                    ServerMessage::Ack
                }
                Err(e) => internal(e),
            }
        }
        ClientMessage::FetchMessages { user_id } => {
            if user_id != me {
                return err("so podes ler a tua propria fila");
            }
            match store.peek_messages(&user_id, MAX_PAGE_BYTES).await {
                Ok(raw) => session.page(raw),
                Err(e) => internal(e),
            }
        }
        // Tratado no loop da ligacao (precisa dela para responder a pings durante a espera).
        ClientMessage::WaitMessages { user_id, .. } => {
            if user_id != me {
                return err("so podes ler a tua propria fila");
            }
            match store.peek_messages(&user_id, MAX_PAGE_BYTES).await {
                Ok(raw) => session.page(raw),
                Err(e) => internal(e),
            }
        }
        ClientMessage::AckMessages { user_id, mut ids } => {
            if user_id != me {
                return err("so podes confirmar a tua propria fila");
            }
            if ids.len() > MAX_ACK_IDS {
                return err("demasiados ids");
            }
            // Ids que esta ligacao nao recebeu obrigam a ler o inicio da fila: poucas vezes por
            // minuto. Acima disso confirma so os que recebeu (os outros voltam a ser entregues).
            let recebido = |id: &u64| session.delivered.contains(id);
            let limitado = !ids.iter().all(recebido)
                && !crate::limits::allow(crate::limits::Limited::AckLookup, me, cfg.ack_lookup_rate);
            if limitado {
                ids.retain(recebido);
                stats::limitado(&STATS.limited_ack);
            }
            match store.ack_known(&user_id, &ids, &mut session.delivered).await {
                Ok(removed) => {
                    stats::add(&STATS.acked, removed.len() as u64);
                    crate::latency::acked(&removed);
                    // Primeira confirmacao de uma conta recente: esta em uso.
                    if !session.read && !removed.is_empty() && session.slot.younger_than(MONTH) {
                        session.read = true;
                        let _ = store.mark_read(me).await;
                    }
                    if limitado {
                        return err(crate::protocol::RATE_LIMITED);
                    }
                    ServerMessage::Ack
                }
                Err(e) => internal(e),
            }
        }
        // Anexo novo so com conta registada: chaves descartaveis contornavam a quota
        // diaria por conta e enchiam o espaco dos anexos (2 GB) para toda a gente.
        ClientMessage::BlobCreate { size } => match session.registered(store, me).await {
            Ok(false) => {
                stats::inc(&STATS.not_registered);
                err(crate::protocol::NOT_REGISTERED)
            }
            Err(e) => internal(e),
            // Enviar fotos, GIFs e ficheiros e pago (0.9.21); receber continua gratis. Desde a
            // 0.9.73 as mensagens de voz sao gratis: ate `FREE_BLOB_MAX` nao se pede premium.
            Ok(true) => match store.premium_allows(me).await {
                Err(e) => internal(e),
                Ok(false) if size > crate::protocol::FREE_BLOB_MAX => err(crate::protocol::PREMIUM_REQUIRED),
                Ok(premium) => {
                    // Sem premium: limites proprios, para o espaco nunca faltar a quem paga. Com o
                    // bloqueio desligado `premium` e verdadeiro para todos: conta so a idade.
                    let quem = match premium {
                        false => Remetente::SemPremium,
                        true if young => Remetente::PrimeiroDia,
                        true if session.slot.younger_than(WEEK) => Remetente::PrimeiraSemana,
                        true => Remetente::Normal,
                    };
                    let por_hora = if quem == Remetente::Normal { cfg.blobs_per_hour } else { cfg.free_blobs_per_hour };
                    if !crate::limits::allow_per_hour(crate::limits::Limited::BlobCreate, me, por_hora) {
                        stats::limitado(&STATS.limited_blob);
                        return err(crate::protocol::RATE_LIMITED);
                    }
                    match store.blob_create_as(me, size, quem).await {
                        Ok((blob_id, token)) => {
                            stats::inc(&STATS.blob_uploads);
                            ServerMessage::BlobCreated { blob_id, token }
                        }
                        Err(e) => blob_err(e),
                    }
                }
            },
        },
        ClientMessage::BlobPut { blob_id, token, offset, data } => {
            match store.blob_put(&blob_id, &token, offset, &data).await {
                Ok(s) => ServerMessage::BlobStatus { size: s.size, received: s.received, complete: s.complete },
                Err(e) => blob_err(e),
            }
        }
        // Federacao (fase 2): um anexo que nao esta aqui pode estar no relay de quem o enviou.
        ClientMessage::BlobInfo { blob_id } => match store.blob_info(&blob_id).await {
            Ok(s) => ServerMessage::BlobStatus { size: s.size, received: s.received, complete: s.complete },
            Err(BlobError::NotFound) if cfg.federacao.is_some() => {
                let fed = cfg.federacao.as_ref().unwrap();
                if !fed_lookup_allowed(fed, &blob_id, me, cfg) {
                    return err(crate::protocol::RATE_LIMITED);
                }
                fed.info_anexo(&blob_id).await.unwrap_or(ServerMessage::BlobNotFound)
            }
            Err(e) => blob_err(e),
        },
        ClientMessage::BlobGet { blob_id, offset } => {
            if !session.egress_left(cfg, me) {
                stats::limitado(&STATS.limited_blob);
                return err(crate::protocol::RATE_LIMITED);
            }
            match store.blob_get(&blob_id, offset).await {
                Ok((size, data)) => {
                    if offset == 0 {
                        stats::inc(&STATS.blob_downloads);
                    }
                    ServerMessage::BlobData { offset, size, data: b64().encode(data) }
                }
                Err(BlobError::NotFound) if cfg.federacao.is_some() => {
                    let fed = cfg.federacao.as_ref().unwrap();
                    if !fed_lookup_allowed(fed, &blob_id, me, cfg) {
                        return err(crate::protocol::RATE_LIMITED);
                    }
                    match fed.ler_anexo(&blob_id, offset).await {
                        Some(r) => {
                            if offset == 0 {
                                stats::inc(&STATS.blob_downloads);
                                stats::inc(&STATS.fed_lookups);
                            }
                            r
                        }
                        None => ServerMessage::BlobNotFound,
                    }
                }
                Err(e) => blob_err(e),
            }
        }
        ClientMessage::BlobDelete { blob_id } => {
            if let Some(fed) = &cfg.federacao {
                if matches!(store.blob_info(&blob_id).await, Err(BlobError::NotFound)) {
                    if !fed_lookup_allowed(fed, &blob_id, me, cfg) {
                        return err(crate::protocol::RATE_LIMITED);
                    }
                    fed.apagar_anexo(&blob_id).await;
                    return ServerMessage::Ack;
                }
            }
            match store.blob_delete(&blob_id).await {
                Ok(()) => ServerMessage::Ack,
                Err(e) => blob_err(e),
            }
        }
        ClientMessage::SubmitReport { sealed } => {
            let len_ok = sealed.len() > 1 + 32 + 16 + 4 && sealed.len() <= qt_core::report::MAX_SEALED;
            if !len_ok || sealed[0] != qt_core::report::VERSION {
                return err("denuncia invalida");
            }
            match session.registered(store, me).await {
                Ok(true) => {}
                Ok(false) => {
                    stats::inc(&STATS.not_registered);
                    return err(crate::protocol::NOT_REGISTERED);
                }
                Err(e) => return internal(e),
            }
            // Conta com menos de 7 dias: fica sem efeito.
            if session.slot.younger_than(WEEK) {
                return ServerMessage::Ack;
            }
            match store.submit_report(me, sealed, !session.slot.younger_than(MONTH)).await {
                Ok(_) => {
                    stats::inc(&STATS.reports);
                    ServerMessage::Ack
                }
                Err(StoreError::ReportLimit) => err(crate::protocol::REPORT_LIMIT),
                Err(StoreError::ReportsFull) => err("demasiadas denuncias, tenta mais tarde"),
                Err(e) => internal(e),
            }
        }
        // ----- Comunidade (0.9.52) -----
        ClientMessage::CommunitySubmit { sealed } => {
            let Ok(sealed) = b64().decode(&sealed) else { return err("envio invalido") };
            let len_ok = sealed.len() > 1 + 32 + 16 + 4 && sealed.len() <= qt_core::community::MAX_SUBMISSION;
            if !len_ok || sealed[0] != qt_core::report::VERSION {
                return err("envio invalido");
            }
            match session.registered(store, me).await {
                Ok(true) => {}
                Ok(false) => {
                    stats::inc(&STATS.not_registered);
                    return err(crate::protocol::NOT_REGISTERED);
                }
                Err(e) => return internal(e),
            }
            if session.slot.younger_than(WEEK) {
                return ServerMessage::Ack;
            }
            match store.submit_community(me, sealed, !session.slot.younger_than(MONTH)).await {
                Ok(_) => ServerMessage::Ack,
                Err(StoreError::CommunityLimit) => err(crate::protocol::COMMUNITY_LIMIT),
                Err(StoreError::CommunityFull) => err("demasiados envios, tenta mais tarde"),
                Err(e) => internal(e),
            }
        }
        ClientMessage::CommunityVersion => match store.community_version().await {
            Ok(version) => ServerMessage::CommunityVersion { version },
            Err(e) => internal(e),
        },
        ClientMessage::CommunityIndex => {
            if !session.egress_left(cfg, me) {
                stats::limitado(&STATS.limited_community);
                return err(crate::protocol::RATE_LIMITED);
            }
            match store.community_index().await {
                Ok(Some((version, data))) => ServerMessage::CommunityIndex { version, data: b64().encode(data) },
                Ok(None) => ServerMessage::CommunityNone,
                Err(e) => internal(e),
            }
        }
        ClientMessage::CommunityPhotos { hashes } => {
            if hashes.len() > crate::protocol::MAX_COMMUNITY_PHOTOS_PER_REQUEST
                || !hashes.iter().all(|h| crate::protocol::is_hex_of_len(h, 64))
            {
                return err("pedido invalido");
            }
            if !session.egress_left(cfg, me) {
                stats::limitado(&STATS.limited_community);
                return err(crate::protocol::RATE_LIMITED);
            }
            let mut photos = Vec::new();
            let mut budget = 0usize;
            for h in hashes {
                let data = match store.community_photo(&h).await {
                    Ok(Some(d)) => b64().encode(d),
                    Ok(None) => continue,
                    Err(e) => return internal(e),
                };
                // Uma pagina por resposta: a app pede as que faltarem a seguir.
                if !photos.is_empty() && budget + data.len() + 96 > MAX_PAGE_BYTES {
                    break;
                }
                budget += data.len() + 96;
                photos.push(crate::protocol::CommunityPhoto { hash: h, data });
            }
            ServerMessage::CommunityPhotos { photos }
        }
        ClientMessage::AdminListReports { .. }
        | ClientMessage::AdminListCommunity { .. }
        | ClientMessage::AdminDeleteCommunity { .. }
        | ClientMessage::AdminCommunityKeep { .. }
        | ClientMessage::AdminCommunityPhoto { .. }
        | ClientMessage::AdminCommunityPublish { .. }
        | ClientMessage::AdminGrantPremium { .. }
        | ClientMessage::AdminListPremium
        | ClientMessage::AdminPremiumEnforce { .. }
        | ClientMessage::AdminDeleteReport { .. }
        | ClientMessage::AdminBan { .. }
        | ClientMessage::AdminUnban { .. }
        | ClientMessage::AdminListBans
        | ClientMessage::AdminOnline
        | ClientMessage::AdminOrder { .. }
        | ClientMessage::AdminBadgeRevoked { .. }
            if cfg.operator.as_deref() != Some(me) =>
        {
            err(crate::protocol::NOT_OPERATOR)
        }
        ClientMessage::AdminListReports { after } => match store.list_reports(after, MAX_PAGE_BYTES).await {
            Ok((reports, more)) => ServerMessage::Reports { reports, more },
            Err(e) => internal(e),
        },
        ClientMessage::AdminDeleteReport { id } => match store.delete_report(id).await {
            Ok(()) => ServerMessage::Ack,
            Err(e) => internal(e),
        },
        ClientMessage::AdminListCommunity { after } => match store.list_community(after, MAX_PAGE_BYTES).await {
            Ok((items, more)) => ServerMessage::CommunitySubmissions {
                items: items
                    .into_iter()
                    .map(|(id, received_at_ms, sealed)| crate::protocol::StoredSubmission {
                        id,
                        received_at_ms,
                        sealed: b64().encode(sealed),
                    })
                    .collect(),
                more,
            },
            Err(e) => internal(e),
        },
        ClientMessage::AdminDeleteCommunity { id } => match store.delete_community(id).await {
            Ok(()) => ServerMessage::Ack,
            Err(e) => internal(e),
        },
        ClientMessage::AdminCommunityKeep { hashes } => {
            if hashes.len() > crate::protocol::MAX_COMMUNITY_KEEP
                || !hashes.iter().all(|h| crate::protocol::is_hex_of_len(h, 64))
            {
                return err("pedido invalido");
            }
            match store.community_keep(&hashes).await {
                Ok(hashes) => ServerMessage::CommunityMissing { hashes },
                Err(e) => internal(e),
            }
        }
        ClientMessage::AdminCommunityPhoto { hash, data } => {
            let Ok(data) = b64().decode(&data) else { return err("foto invalida") };
            let hex: String = qt_core::community::photo_hash(&data).iter().map(|b| format!("{b:02x}")).collect();
            if data.len() > qt_core::community::MAX_PHOTO_BLOB || hex != hash {
                return err("foto invalida");
            }
            match store.community_put_photo(&hash, data).await {
                Ok(()) => ServerMessage::Ack,
                Err(e) => internal(e),
            }
        }
        ClientMessage::AdminCommunityPublish { version, index } => {
            let Ok(index) = b64().decode(&index) else { return err("lista invalida") };
            if version == 0 || index.is_empty() || index.len() > qt_core::community::MAX_INDEX_BLOB {
                return err("lista invalida");
            }
            match store.community_publish(version, index).await {
                Ok(()) => ServerMessage::Ack,
                Err(e) => internal(e),
            }
        }
        ClientMessage::AdminOrder { order } => {
            crate::ordens::do_operador(store, cfg.federacao.as_deref(), cfg.operator.as_deref(), order).await
        }
        ClientMessage::BadgeRevoked { have } => {
            if !session.egress_left(cfg, me) {
                stats::limitado(&STATS.limited_community);
                return err(crate::protocol::RATE_LIMITED);
            }
            match store.badge_revoked(have).await {
                Ok(Some(list)) => ServerMessage::BadgeRevokedList { data: b64().encode(list) },
                Ok(None) => ServerMessage::BadgeRevokedNone,
                Err(e) => internal(e),
            }
        }
        ClientMessage::AdminBadgeRevoked { data } => {
            // O relay nao conhece o emissor: ve o formato e o numero; quem confirma a assinatura
            // sao as apps.
            let Some((list, bytes)) =
                b64().decode(&data).ok().and_then(|b| Some((qt_core::badge_revoked::RevokedList::parse(&b)?, b)))
            else {
                return err("lista invalida");
            };
            match store.badge_revoked_publish(list.number, bytes).await {
                Ok(true) => ServerMessage::Ack,
                Ok(false) => err(crate::protocol::BADGE_REVOKED_OLD),
                Err(e) => internal(e),
            }
        }
        // Os pedidos abaixo, sem ordem assinada, valem so neste relay (ver `ordens.rs`).
        ClientMessage::AdminBan { user_id } => {
            if !is_valid_user_id(&user_id) || user_id == me {
                return err("user_id invalido");
            }
            admin_direto(store, cfg, OrderKind::Ban, &user_id, 0).await
        }
        ClientMessage::AdminUnban { user_id } => {
            if !is_valid_user_id(&user_id) {
                return err("user_id invalido");
            }
            match crate::ordens::direta(store, cfg.federacao.as_deref(), OrderKind::Unban, &user_id, 0).await {
                Ok(()) => {}
                Err(e) => return internal(e),
            }
            // Pode continuar banida noutro relay: aqui ja nao, mas o operador fica a saber.
            match &cfg.federacao {
                Some(fed) if fed.banida_noutro(&user_id).await => {
                    err("desbanida so neste relay: atualiza a ferramenta do operador para os outros")
                }
                _ => ServerMessage::Ack,
            }
        }
        ClientMessage::AdminOnline => {
            let mut users = crate::limits::UserSlot::users_online(Some(me)) as u64;
            // Federacao: a soma de todos os relays que responderem.
            if let Some(fed) = &cfg.federacao {
                users = users.saturating_add(fed.online_nos_pares().await);
            }
            ServerMessage::Online { users }
        }
        ClientMessage::AdminListBans => match store.list_bans().await {
            Ok(user_ids) => ServerMessage::Bans { user_ids },
            Err(e) => internal(e),
        },
        ClientMessage::BackupPut { lookup, generation, part, parts, data } => {
            use crate::protocol::{is_hex_of_len, BACKUP_PARTS_MAX, BACKUP_PART_MAX};
            if !is_hex_of_len(&lookup, 64) || !is_hex_of_len(&generation, 16) || parts == 0 || parts > BACKUP_PARTS_MAX || part >= parts {
                return err("copia invalida");
            }
            if data.len() > BACKUP_PART_MAX.div_ceil(3) * 4 {
                return err("copia invalida");
            }
            let Ok(bytes) = b64().decode(&data) else { return err("copia invalida") };
            if bytes.is_empty() || bytes.len() > BACKUP_PART_MAX {
                return err("copia invalida");
            }
            let daily = if young { cfg.backup_bytes_new } else { cfg.backup_bytes };
            if !crate::limits::allow(crate::limits::Limited::Backup, me, cfg.backup_rate)
                || !crate::limits::allow_daily(crate::limits::Limited::BackupBytes, me, daily, bytes.len() as u64)
                || (young && crate::limits::redis_tight())
            {
                stats::limitado(&STATS.limited_backup);
                return err(crate::protocol::RATE_LIMITED);
            }
            match session.registered(store, me).await {
                Ok(true) => {}
                Ok(false) => {
                    stats::inc(&STATS.not_registered);
                    return err(crate::protocol::NOT_REGISTERED);
                }
                Err(e) => return internal(e),
            }
            match store.backup_put(me, &lookup, &generation, part, parts, bytes).await {
                Ok(()) => {
                    if part + 1 == parts {
                        stats::inc(&STATS.backups_saved);
                        if let Some(fed) = &cfg.federacao {
                            fed.copia_mudou(me).await;
                        }
                    }
                    ServerMessage::Ack
                }
                Err(StoreError::BackupNotOwner) => err(crate::protocol::BACKUP_NOT_OWNER),
                Err(StoreError::BackupIncomplete) => err("copia incompleta"),
                Err(e) => internal(e),
            }
        }
        ClientMessage::BackupGet { lookup, part } => {
            if !crate::protocol::is_hex_of_len(&lookup, 64) {
                return err("copia invalida");
            }
            if !crate::limits::allow(crate::limits::Limited::Backup, me, cfg.backup_rate) {
                stats::limitado(&STATS.limited_backup);
                return err(crate::protocol::RATE_LIMITED);
            }
            match store.backup_get(&lookup, part).await {
                Ok(Some((parts, data))) => {
                    if part == 0 {
                        stats::inc(&STATS.backups_restored);
                    }
                    ServerMessage::BackupPart { part, parts, data: b64().encode(data) }
                }
                Ok(None) => {
                    // Federacao (fase 2): a copia pode estar no relay da conta.
                    if let Some(fed) = &cfg.federacao {
                        if let Some(r) = fed.ler_copia(&lookup, part).await {
                            if part == 0 && matches!(r, ServerMessage::BackupPart { .. }) {
                                stats::inc(&STATS.backups_restored);
                                stats::inc(&STATS.fed_lookups);
                            }
                            return r;
                        }
                    }
                    ServerMessage::BackupNotFound
                }
                // A copia daqui nao se le: o outro relay pode ter uma boa.
                Err(e) => {
                    if let Some(fed) = &cfg.federacao {
                        if let Some(r @ ServerMessage::BackupPart { .. }) = fed.ler_copia(&lookup, part).await {
                            return r;
                        }
                    }
                    internal(e)
                }
            }
        }
        ClientMessage::BackupDelete => match store.delete_backup(me).await {
            Ok(havia) => {
                pedir_aos_pares(store, cfg, me, None, havia).await;
                ServerMessage::Ack
            }
            Err(e) => internal(e),
        },
        ClientMessage::BackupDeleteSigned { at_ms, sig } => match store.delete_backup(me).await {
            Ok(havia) => {
                let prova = Prova::do_dono(me, false, Some(at_ms), Some(sig)).filter(|_| havia);
                pedir_aos_pares(store, cfg, me, prova, havia).await;
                ServerMessage::Ack
            }
            Err(e) => internal(e),
        },
        ClientMessage::PremiumStatus => match (store.premium_until(me).await, store.premium_enforced().await) {
            (Ok(until_ms), Ok(enforced)) => ServerMessage::Premium { until_ms, enforced, active: until_ms > crate::store::now_ms() },
            (Err(e), _) | (_, Err(e)) => internal(e),
        },
        ClientMessage::AdminPremiumEnforce { on } => {
            let pares = cfg.federacao.as_ref().map_or(0, |f| f.pares().len()) as u32;
            if let Some(on) = on {
                if let Err(e) = crate::ordens::direta(store, None, OrderKind::PremiumEnforce, "", on as u64).await {
                    return internal(e);
                }
            }
            match store.premium_enforced().await {
                Ok(on) => ServerMessage::PremiumEnforce { on, pares, confirmados: 0 },
                Err(e) => internal(e),
            }
        }
        ClientMessage::AdminGrantPremium { user_id, until_ms } => {
            if !is_valid_user_id(&user_id) {
                return err("user_id invalido");
            }
            admin_direto(store, cfg, OrderKind::Premium, &user_id, until_ms).await
        }
        ClientMessage::AdminListPremium => match store.list_premium().await {
            Ok(entries) => ServerMessage::PremiumList { entries },
            Err(e) => internal(e),
        },
        // Apps antigas (0.9.37 a 0.9.52): as fichas do video acabaram. O erro que elas ja tratam.
        ClientMessage::IssueFichas { .. } => err(crate::protocol::FICHAS_OFF),
    }
}

enum PowCheck {
    Valid,
    /// Chega para a segunda faixa (`faixa.rs`).
    Bigger,
    Wrong,
    /// Demasiadas provas a verificar ao mesmo tempo em todo o relay. `maior`: vinha com a prova
    /// leve da segunda faixa.
    Busy { maior: bool },
}

/// Nao ha lugar para esta conta nova. `pow_max`: o que a app aceita fazer para entrar pela segunda
/// faixa; sem ele (ou se nao chegar), passa ao relay seguinte da lista.
fn sem_vaga(cfg: &ServerConfig, pow_max: Option<u32>) -> ServerMessage {
    match pow_max.and_then(|max| cfg.faixa.pedir(max)) {
        Some(bits) => err(&crate::protocol::bigger_pow(bits)),
        None => err(crate::protocol::NO_NEW_ACCOUNTS),
    }
}

/// Espera um pouco pela vaga (a quota ja diz quantas podem esperar).
async fn vaga(slots: &tokio::sync::Semaphore) -> Option<tokio::sync::SemaphorePermit<'_>> {
    tokio::time::timeout(POW_WAIT, slots.acquire()).await.ok().and_then(Result::ok)
}

/// Provas leves certas cuja prova principal estava errada (parte do hash delas): repetidas, ja
/// nao gastam nada. So em memoria; enche e recomeca.
const MAX_FAILED_POW: usize = 4096;

fn failed_pow() -> std::sync::MutexGuard<'static, std::collections::HashSet<[u8; 16]>> {
    static FAILED: OnceLock<std::sync::Mutex<std::collections::HashSet<[u8; 16]>>> = OnceLock::new();
    FAILED.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

/// Verifica a prova de trabalho fora das threads do relay, poucas de cada vez. Primeiro a prova
/// leve (um SHA-256): errada, acaba aqui sem gastar a quota. Sem ela (apps antigas), uma quota e
/// uma vaga so delas.
///
/// Com `pow_max` e a prova leve da segunda faixa, usa a quota e a vaga dessa faixa; se estiverem
/// ocupadas, as normais. Quem diz em que faixa a conta entra sao os bits da prova principal: uma
/// prova normal cuja prova leve calhe a ter mais bits continua a ser normal.
async fn check_pow(signing: [u8; 32], pow: Option<u64>, light: Option<u64>, pow_max: Option<u32>, cfg: &ServerConfig) -> PowCheck {
    use crate::limits::{allow, Limited};
    let Some(nonce) = pow else { return PowCheck::Wrong };
    let leve = |bits| qt_core::pow::pow_light_verify(&signing, nonce, light?, bits);
    let mut light_id = None;
    if light.is_some() {
        let Some(h) = leve(qt_core::pow::POW_LIGHT_BITS) else { return PowCheck::Wrong };
        let mut id = [0u8; 16];
        id.copy_from_slice(&h[16..]);
        if failed_pow().contains(&id) {
            return PowCheck::Wrong;
        }
        light_id = Some(id);
    }
    let maior = pow_max.is_some() && leve(crate::protocol::BIGGER_POW_LIGHT_BITS).is_some();
    let mut slot = None;
    if maior && cfg.faixa.verificar() {
        slot = vaga(&cfg.faixa.vaga).await;
    }
    if slot.is_none() {
        let (quota, rate, slots) = match light {
            Some(_) => (Limited::Pow, cfg.pow_rate, pow_slots()),
            None => (Limited::PowOld, cfg.pow_rate_old, old_pow_slots()),
        };
        if allow(quota, "*", rate) {
            slot = vaga(slots).await;
        }
    }
    if slot.is_none() {
        return PowCheck::Busy { maior };
    }
    match tokio::task::spawn_blocking(move || qt_core::pow::pow_bits(&signing, nonce)).await {
        Ok(Some(bits)) if maior && cfg.faixa.serve(bits) => PowCheck::Bigger,
        Ok(Some(qt_core::pow::POW_BITS..)) => PowCheck::Valid,
        Ok(_) => {
            if let Some(id) = light_id {
                let mut failed = failed_pow();
                if failed.len() >= MAX_FAILED_POW {
                    failed.clear();
                }
                failed.insert(id);
            }
            PowCheck::Wrong
        }
        Err(_) => PowCheck::Wrong,
    }
}

/// Esta conta pode perguntar aos outros relays por este anexo? Respostas ja em memoria sao gratis.
fn fed_lookup_allowed(fed: &crate::federation::Federacao, blob_id: &str, me: &str, cfg: &ServerConfig) -> bool {
    if fed.anexo_conhecido(blob_id) || crate::limits::allow(crate::limits::Limited::FedLookup, me, cfg.fed_lookup_rate) {
        return true;
    }
    stats::limitado(&STATS.limited_blob);
    false
}

/// O dono apagou a conta ou a copia neste relay: avisa os outros, se houver que apagar la. A
/// prova fica guardada para os que estiverem em baixo.
async fn pedir_aos_pares(store: &Store, cfg: &ServerConfig, user_id: &str, prova: Option<Prova>, havia_copia: bool) {
    let Some(fed) = &cfg.federacao else { return };
    let assinado = match prova {
        Some(p) => store.guardar_prova(user_id, p).await.is_ok(),
        None => false,
    };
    if assinado || havia_copia {
        fed.copia_mudou(user_id).await;
    }
}

/// Pedido do operador para uma conta, sem ordem assinada: vale neste relay. Se a conta vive
/// noutro, so uma ordem assinada la chega.
async fn admin_direto(store: &Store, cfg: &ServerConfig, kind: OrderKind, user_id: &str, value: u64) -> ServerMessage {
    let fed = cfg.federacao.as_deref();
    if let Some(fed) = fed {
        if matches!(store.is_registered(user_id).await, Ok(false)) && matches!(fed.onde_esta(user_id).await, crate::federation::Onde::Par(_)) {
            return err(crate::ordens::FERRAMENTA_ANTIGA);
        }
    }
    match crate::ordens::direta(store, fed, kind, user_id, value).await {
        Ok(()) => ServerMessage::Ack,
        Err(e) => internal(e),
    }
}

/// Erros dos anexos: mensagens curtas, sem detalhes internos.
fn blob_err(e: BlobError) -> ServerMessage {
    match e {
        BlobError::NotFound => ServerMessage::BlobNotFound,
        BlobError::Io(_) | BlobError::Store(_) => {
            stats::inc(&STATS.internal_errors);
            err("erro interno")
        }
        other => err(&other.to_string()),
    }
}
