//! qt_server
//!
//! O relay: recebe mensagens ja cifradas, guarda-as em fila e entrega-as ao destinatario, sem nunca
//! conseguir ler o conteudo. Serve tambem os bundles de chaves publicas, para se poder escrever a quem
//! esta desligado, e guarda os anexos cifrados. Ha dois programas: `relay_server` (mensagens) e
//! `call_relay` (chamadas de voz).
//!
//! Tudo o que um cliente pede passa por `connection.rs`, com a conta ja autenticada pela assinatura
//! dela. As contas e as filas estao no disco (`base.rs`, `contas.rs`, `filas.rs`), cifradas, e a
//! resposta so sai depois de a escrita la estar. Protocolo: docs/protocol-spec.md, secoes 11 e
//! seguintes. Instalacao: docs/deploy-wss.md.

pub mod backups;
pub mod base;
pub mod blobs;
pub mod call_relay;
pub mod client;
pub mod connection;
mod contas;
pub mod faixa;
pub mod federation;
mod filas;
pub mod latency;
pub mod limits;
pub mod manutencao;
mod mudanca;
pub mod ordens;
pub mod protocol;
pub mod relogio;
pub mod remocao;
pub mod replicas;
pub mod apns;
pub mod push;
pub mod stats;
pub mod store;
mod vazias;
mod direta;
pub mod waiters;

pub use connection::{handle_connection, handle_connection_with, ServerConfig};
pub use backups::BackupConfig;
pub use base::{BaseConfig, Chave};
pub use mudanca::voltar_ao_redis;
pub use blobs::BlobConfig;
pub use relogio::Relogio;
pub use store::Store;
