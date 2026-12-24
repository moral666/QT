//! qt_server
//!
//! Servidor/relay: recebe mensagens ja cifradas (Double Ratchet, de
//! `core/`), guarda-as em fila, e entrega-as ao destinatario - sem nunca
//! conseguir ler o conteudo. Tambem serve como diretorio de pre-keys
//! publicas para permitir handshakes assincronos (destinatario offline).
//!
//! NOTA DE ARQUITETURA: esta implementacao vive no mesmo workspace que
//! `core/` e `transport/` por conveniencia de desenvolvimento/testes.
//! Conforme decidido em CONTRIBUTING.md, antes de um deployment real este
//! crate deve ser extraido para um repositorio separado
//! (`secure-messenger-server`), ja que quem so quer fazer self-host do
//! servidor nao precisa clonar os clientes.

pub mod backups;
pub mod blobs;
pub mod call_relay;
pub mod client;
pub mod connection;
pub mod federation;
pub mod latency;
pub mod limits;
pub mod ordens;
pub mod protocol;
pub mod remocao;
pub mod replicas;
pub mod apns;
pub mod push;
pub mod stats;
pub mod store;
pub mod waiters;

pub use connection::{handle_connection, handle_connection_with, ServerConfig};
pub use backups::BackupConfig;
pub use blobs::BlobConfig;
pub use store::Store;
