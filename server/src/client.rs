//! Cliente do relay com RECONNECT, timeouts e deteccao de sessao invalida.
//!
//! O estado criptografico (ratchet, prekeys, dedup) vive no storage do
//! `QtClient`, NAO nesta ligacao: perder a ligacao nunca perde estado
//! criptografico. Cada reconnect faz um handshake Noise novo + autenticacao.
//!
//! Semantica de retry: um pedido que falha por rede e repetido numa ligacao
//! nova ate `max_retries`. Como a entrega e at-least-once, um `SendMessage`
//! pode chegar duplicado - o destinatario descarta duplicados (replay
//! protection do `QtClient::decrypt`).

use crate::protocol::*;
use qt_core::order::OrderKind;
use qt_core::primitives::SigningKeyPair;
use qt_transport::ws_transport::{self, ClientOptions, ClientWsStream, TransportError};
use qt_transport::NoiseTransport;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub connect_timeout: Duration,
    pub request_timeout: Duration,
    pub max_retries: u32,
    pub backoff_base: Duration,
    /// Pinning da chave estatica Noise do relay (recomendado em producao).
    pub expected_server_static: Option<Vec<u8>>,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            connect_timeout: Duration::from_secs(10),
            request_timeout: Duration::from_secs(15),
            max_retries: 3,
            backoff_base: Duration::from_millis(200),
            expected_server_static: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum RelayError {
    #[error("relay indisponivel")]
    Unavailable,
    #[error("timeout")]
    Timeout,
    /// A chave do relay nao corresponde ao pin: NAO repetir (possivel MITM).
    #[error("sessao invalida: identidade do relay inesperada")]
    SessionInvalid,
    /// URL sem TLS para um destino remoto: configuracao errada, NAO repetir.
    #[error("URL recusado: usa wss://")]
    InsecureUrl,
    #[error("autenticacao rejeitada pelo relay")]
    AuthRejected,
    #[error("rejeitado pelo relay: {0}")]
    Rejected(String),
    #[error("resposta inesperada do relay")]
    Protocol,
}

struct Conn {
    ws: ClientWsStream,
    noise: NoiseTransport,
}

/// Resultado de `RelayClient::operator_order`.
#[derive(Debug)]
pub struct OrderOutcome {
    /// A resposta do pedido equivalente (`Ack`, `Bans`, `PremiumList` ou `PremiumEnforce`).
    pub result: ServerMessage,
    /// Relays onde a ordem nao ficou cumprida.
    pub failed: Vec<OrderFailure>,
    /// O relay ainda nao conhece ordens assinadas: a ordem pode valer so nele.
    pub only_here: bool,
}

pub struct RelayClient {
    url: String,
    noise_private: Vec<u8>,
    signing: SigningKeyPair,
    cfg: RelayConfig,
    conn: Option<Conn>,
    user_id: UserId,
}

impl RelayClient {
    /// Liga, faz o handshake Noise e autentica. `signing_private` e a chave
    /// Ed25519 da identidade (o `user_id` no relay e `hex(signing_public)`).
    pub async fn connect(
        url: &str,
        noise_private: Vec<u8>,
        signing_private: [u8; 32],
        cfg: RelayConfig,
    ) -> Result<Self, RelayError> {
        let signing = SigningKeyPair::from_bytes(&signing_private);
        let user_id = user_id_from_signing_public(&signing.verifying_key.to_bytes());
        let mut c = RelayClient { url: url.to_string(), noise_private, signing, cfg, conn: None, user_id };
        c.ensure_connected().await?;
        Ok(c)
    }

    pub fn user_id(&self) -> &str {
        &self.user_id
    }

    pub fn is_connected(&self) -> bool {
        self.conn.is_some()
    }

    async fn ensure_connected(&mut self) -> Result<(), RelayError> {
        if self.conn.is_some() {
            return Ok(());
        }
        let opts = ClientOptions {
            connect_timeout: self.cfg.connect_timeout,
            expected_server_static: self.cfg.expected_server_static.clone(),
        };
        let (mut ws, mut noise) = ws_transport::client_connect_with(&self.url, &self.noise_private, &opts)
            .await
            .map_err(|e| match e {
                TransportError::ServerKeyMismatch => RelayError::SessionInvalid,
                TransportError::Timeout => RelayError::Timeout,
                TransportError::InsecureUrl | TransportError::TlsNotCompiled => RelayError::InsecureUrl,
                _ => RelayError::Unavailable,
            })?;
        // Autenticacao ligada ao hash do handshake desta sessao.
        let mut msg = AUTH_CONTEXT.to_vec();
        msg.extend_from_slice(noise.handshake_hash());
        let sig = self.signing.sign(&msg);
        let auth = ClientMessage::Authenticate {
            signing_public: self.signing.verifying_key.to_bytes().to_vec(),
            signature: sig.to_bytes().to_vec(),
        };
        let resp = Self::roundtrip(&mut ws, &mut noise, &auth, self.cfg.request_timeout).await?;
        match resp {
            ServerMessage::Ack => {
                self.conn = Some(Conn { ws, noise });
                Ok(())
            }
            ServerMessage::Error { .. } => Err(RelayError::AuthRejected),
            _ => Err(RelayError::Protocol),
        }
    }

    async fn roundtrip(
        ws: &mut ClientWsStream,
        noise: &mut NoiseTransport,
        msg: &ClientMessage,
        timeout: Duration,
    ) -> Result<ServerMessage, RelayError> {
        let bytes = serialize_client_message(msg);
        ws_transport::send_encrypted(ws, noise, &bytes).await.map_err(|_| RelayError::Unavailable)?;
        let resp = ws_transport::receive_encrypted_timeout(ws, noise, timeout).await.map_err(|e| match e {
            TransportError::Timeout => RelayError::Timeout,
            _ => RelayError::Unavailable,
        })?;
        deserialize_server_message(&resp).map_err(|_| RelayError::Protocol)
    }

    /// Envia um pedido com reconnect automatico + backoff exponencial.
    /// `ServerMessage::Error` e devolvido como `Ok` (o relay respondeu).
    pub async fn request(&mut self, msg: ClientMessage) -> Result<ServerMessage, RelayError> {
        let timeout = self.cfg.request_timeout;
        self.request_with_timeout(msg, timeout).await
    }

    /// Como `request`, com outro tempo maximo de resposta (ex.: `WaitMessages`).
    pub async fn request_with_timeout(&mut self, msg: ClientMessage, timeout: Duration) -> Result<ServerMessage, RelayError> {
        let mut last = RelayError::Unavailable;
        for attempt in 0..=self.cfg.max_retries {
            if attempt > 0 {
                let delay = self.cfg.backoff_base * 2u32.pow((attempt - 1).min(6));
                tokio::time::sleep(delay).await;
            }
            match self.ensure_connected().await {
                Ok(()) => {}
                // Erros definitivos: nao insistir.
                Err(e @ (RelayError::SessionInvalid | RelayError::InsecureUrl | RelayError::AuthRejected | RelayError::Protocol)) => return Err(e),
                Err(e) => {
                    last = e;
                    continue;
                }
            }
            let Some(conn) = self.conn.as_mut() else { continue };
            match Self::roundtrip(&mut conn.ws, &mut conn.noise, &msg, timeout).await {
                Ok(r) => return Ok(r),
                Err(RelayError::Protocol) => {
                    self.conn = None;
                    return Err(RelayError::Protocol);
                }
                Err(e) => {
                    // Apos qualquer falha o canal Noise pode ter ficado
                    // dessincronizado (resposta tardia): descartar e re-ligar.
                    self.conn = None;
                    last = e;
                }
            }
        }
        Err(last)
    }

    fn expect_ack(r: ServerMessage) -> Result<(), RelayError> {
        match r {
            ServerMessage::Ack => Ok(()),
            ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
            _ => Err(RelayError::Protocol),
        }
    }

    pub async fn register_bundle(&mut self, bundle_bytes: Vec<u8>) -> Result<(), RelayError> {
        let uid = self.user_id.clone();
        // Prova de trabalho (exigida a contas novas): calculada aqui, com a chave da conta.
        let key = self.signing.verifying_key.to_bytes();
        let pow = qt_core::pow::pow_solve(&key, qt_core::pow::POW_BITS);
        let pow_light = pow.and_then(|n| qt_core::pow::pow_light_solve(&key, n, qt_core::pow::POW_LIGHT_BITS));
        Self::expect_ack(
            self.request(ClientMessage::RegisterPreKeyBundle { user_id: uid, bundle_bytes, pow, pow_light, pow_max: None, one_time_pre_keys: None })
                .await?,
        )
    }

    pub async fn fetch_bundle(&mut self, user_id: &str) -> Result<Option<Vec<u8>>, RelayError> {
        match self.request(ClientMessage::FetchPreKeyBundle { user_id: user_id.to_string() }).await? {
            ServerMessage::PreKeyBundle { bundle_bytes, .. } => Ok(Some(bundle_bytes)),
            ServerMessage::PreKeyBundleNotFound => Ok(None),
            ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
            _ => Err(RelayError::Protocol),
        }
    }

    pub async fn send_message(&mut self, to: &str, sealed_from: Vec<u8>, ciphertext: Vec<u8>) -> Result<(), RelayError> {
        Self::expect_ack(self.request(ClientMessage::SendMessage { to: to.to_string(), sealed_from, ciphertext, silent: false, wake: None }).await?)
    }

    /// Proxima pagina de mensagens (sem as apagar do relay). Processar,
    /// persistir e so depois chamar `ack`.
    pub async fn fetch_messages(&mut self) -> Result<Vec<DeliveredMessage>, RelayError> {
        let uid = self.user_id.clone();
        match self.request(ClientMessage::FetchMessages { user_id: uid }).await? {
            ServerMessage::Messages { messages } => Ok(messages),
            ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
            _ => Err(RelayError::Protocol),
        }
    }

    /// Como `fetch_messages`, mas espera ate `timeout_secs` se a fila estiver vazia:
    /// devolve logo que chegue uma mensagem (entrega imediata). Usar numa ligacao
    /// so para isto, porque fica ocupada durante a espera.
    pub async fn wait_messages(&mut self, timeout_secs: u64) -> Result<Vec<DeliveredMessage>, RelayError> {
        let uid = self.user_id.clone();
        let timeout = Duration::from_secs(timeout_secs + 10);
        match self.request_with_timeout(ClientMessage::WaitMessages { user_id: uid, timeout_secs }, timeout).await? {
            ServerMessage::Messages { messages } => Ok(messages),
            ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
            _ => Err(RelayError::Protocol),
        }
    }

    /// Apaga a conta deste utilizador no relay (bundle, fila e contagem de anexos).
    pub async fn delete_account(&mut self) -> Result<(), RelayError> {
        let at = crate::store::now_ms();
        let sig = qt_core::removal::sign(qt_core::removal::Removal::Account, &self.signing, at);
        let pedido = ClientMessage::DeleteAccount {
            user_id: self.user_id.clone(),
            at_ms: Some(at),
            sig: Some(sig.iter().map(|b| format!("{b:02x}")).collect()),
        };
        Self::expect_ack(self.request(pedido).await?)
    }

    /// OPERADOR: assina uma ordem neste computador, com a hora de agora, e manda-a ao relay, que
    /// a passa aos outros. Um relay por atualizar so aceita o pedido antigo (`only_here`).
    pub async fn operator_order(
        &mut self,
        seed: &[u8; 32],
        kind: OrderKind,
        user_id: &str,
        value: u64,
    ) -> Result<OrderOutcome, RelayError> {
        let order = SignedOrder::sign(seed, kind, user_id, value, crate::store::now_ms()).ok_or(RelayError::Protocol)?;
        match self.request(ClientMessage::AdminOrder { order }).await? {
            ServerMessage::AdminDone { result, failed } => Ok(OrderOutcome { result: *result, failed, only_here: false }),
            ServerMessage::Error { reason } if reason == UNKNOWN_REQUEST => {
                let user_id = user_id.to_string();
                let antigo = match kind {
                    OrderKind::Ban => ClientMessage::AdminBan { user_id },
                    OrderKind::Unban => ClientMessage::AdminUnban { user_id },
                    OrderKind::Premium => ClientMessage::AdminGrantPremium { user_id, until_ms: value },
                    OrderKind::PremiumEnforce => ClientMessage::AdminPremiumEnforce { on: Some(value == 1) },
                    OrderKind::ListBans => ClientMessage::AdminListBans,
                    OrderKind::ListPremium => ClientMessage::AdminListPremium,
                };
                match self.request(antigo).await? {
                    ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
                    result => Ok(OrderOutcome { result, failed: Vec::new(), only_here: true }),
                }
            }
            ServerMessage::Error { reason } => Err(RelayError::Rejected(reason)),
            _ => Err(RelayError::Protocol),
        }
    }

    pub async fn ack(&mut self, ids: Vec<u64>) -> Result<(), RelayError> {
        let uid = self.user_id.clone();
        Self::expect_ack(self.request(ClientMessage::AckMessages { user_id: uid, ids }).await?)
    }

    /// Encerramento limpo (frame Close). Pode voltar a usar-se `request`
    /// depois: re-liga automaticamente.
    pub async fn close(&mut self) {
        if let Some(mut c) = self.conn.take() {
            ws_transport::close_gracefully(&mut c.ws).await;
        }
    }
}

/// Conveniencia: liga (chave Noise efemera), autentica com `signing_private`,
/// envia UM pedido e fecha. Sem retries. Util para testes e ferramentas.
pub async fn one_shot(
    url: &str,
    signing_private: [u8; 32],
    msg: ClientMessage,
) -> Result<ServerMessage, RelayError> {
    let noise = qt_transport::generate_static_keypair().map_err(|_| RelayError::Protocol)?;
    let cfg = RelayConfig { max_retries: 0, ..RelayConfig::default() };
    let mut c = RelayClient::connect(url, noise.private, signing_private, cfg).await?;
    let r = c.request(msg).await;
    c.close().await;
    r
}
