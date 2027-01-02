#![allow(dead_code)]
//! Utilitarios de teste: relay real em localhost que se pode MATAR e
//! REINICIAR na mesma porta (simula perda de rede / relay indisponivel).

pub mod antes;
pub mod guardado;
pub mod processo;

use qt_server::{handle_connection_with, ServerConfig, Store};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

pub struct TestRelay {
    pub url: String,
    pub port: u16,
    pub prefix: String,
    pub static_private: Vec<u8>,
    pub static_public: Vec<u8>,
    pub blobs: Option<qt_server::BlobConfig>,
    handle: Option<JoinHandle<()>>,
}

impl TestRelay {
    pub async fn start(cfg: ServerConfig) -> Self {
        Self::start_with(cfg, None).await
    }

    /// Relay com anexos ativos, guardados em `blobs.dir`.
    pub async fn start_with_blobs(cfg: ServerConfig, blobs: qt_server::BlobConfig) -> Self {
        Self::start_with(cfg, Some(blobs)).await
    }

    async fn start_with(cfg: ServerConfig, blobs: Option<qt_server::BlobConfig>) -> Self {
        let keys = qt_transport::generate_static_keypair().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let prefix = format!("t-{}-{}", std::process::id(), port);
        let mut r = Self::spawn(listener, port, prefix, keys.private, keys.public, cfg, blobs.clone());
        r.blobs = blobs;
        r
    }

    /// Reinicia o relay na MESMA porta, com as mesmas chaves, a mesma base e o mesmo Redis.
    pub async fn restart(&mut self, cfg: ServerConfig) {
        self.kill();
        let mut listener = None;
        for _ in 0..50 {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", self.port)).await {
                listener = Some(l);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let l = listener.expect("nao consegui reabrir a porta");
        let mut new = Self::spawn(
            l, self.port, self.prefix.clone(), self.static_private.clone(), self.static_public.clone(), cfg, self.blobs.clone(),
        );
        self.handle = new.handle.take();
    }

    fn spawn(
        listener: TcpListener,
        port: u16,
        prefix: String,
        private: Vec<u8>,
        public: Vec<u8>,
        cfg: ServerConfig,
        blobs: Option<qt_server::BlobConfig>,
    ) -> Self {
        let mut store = Store::with_prefix("redis://127.0.0.1:6379", &prefix).unwrap();
        if let Some(b) = blobs {
            store.enable_blobs(b).unwrap();
        }
        // Como em producao: copias de recuperacao no disco (a pasta segue o prefixo, por isso
        // sobrevive a `restart`).
        enable_test_backups(&mut store, &prefix);
        let store = Arc::new(store);
        let key = private.clone();
        let handle = tokio::spawn(async move {
            // JoinSet: ao abortar esta tarefa, todas as ligacoes sao abortadas.
            let mut conns = JoinSet::new();
            loop {
                let (tcp, _) = match listener.accept().await {
                    Ok(x) => x,
                    Err(_) => break,
                };
                let (store, key, cfg) = (store.clone(), key.clone(), cfg.clone());
                conns.spawn(async move {
                    let _ = handle_connection_with(tcp, store, key, &cfg).await;
                });
            }
        });
        TestRelay {
            url: format!("ws://127.0.0.1:{port}"),
            port,
            prefix,
            static_private: private,
            static_public: public,
            blobs: None,
            handle: Some(handle),
        }
    }

    pub fn kill(&mut self) {
        if let Some(h) = self.handle.take() {
            h.abort();
        }
    }
}

impl Drop for TestRelay {
    fn drop(&mut self) {
        self.kill();
    }
}

pub fn test_backup_dir(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("qt-copias-{prefix}"))
}

pub fn enable_test_backups(store: &mut Store, prefix: &str) {
    let mut cfg = qt_server::BackupConfig::new(test_backup_dir(prefix));
    cfg.min_free_bytes = 0;
    store.enable_backups(cfg).unwrap();
}

pub fn fast_cfg() -> ServerConfig {
    ServerConfig {
        handshake_timeout: std::time::Duration::from_secs(5),
        auth_timeout: std::time::Duration::from_secs(5),
        idle_timeout: std::time::Duration::from_secs(60),
        ..ServerConfig::default()
    }
}

/// Bundle VALIDO (assinado) para a identidade de `signing`; `tag` varia o conteudo.
pub fn valid_bundle(signing: &qt_core::primitives::SigningKeyPair, tag: u8) -> Vec<u8> {
    let id = qt_core::primitives::DhKeyPair::generate();
    let spk = qt_core::primitives::DhKeyPair::generate();
    let pq = [tag; qt_core::identity::PQ_PUBLIC_KEY_BYTES];
    qt_core::identity::encode_bundle_v4(&id.public, signing, 1, &spk.public, 1, 1, &pq).unwrap()
}

/// Da um bundle a `user_id` diretamente na base do relay de teste (sem prova de
/// trabalho). Desde 22/10/2026 so contas registadas escrevem no relay (mensagens,
/// tokens, anexos); os testes cujo assunto nao e o registo usam isto.
#[allow(dead_code)]
pub async fn registar(relay: &TestRelay, user_id: &str) {
    let s = qt_server::Store::with_prefix("redis://127.0.0.1:6379", &relay.prefix).unwrap();
    s.register_bundle(user_id.to_string(), vec![0xB0]).await.unwrap();
}

/// Para os testes do que se passa num so dia (UTC): a menos de um minuto da meia-noite, espera por
/// ela.
#[allow(dead_code)]
pub async fn longe_da_meia_noite() {
    let agora = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let falta = 86_400 - agora % 86_400;
    if falta < 60 {
        tokio::time::sleep(std::time::Duration::from_secs(falta + 1)).await;
    }
}
