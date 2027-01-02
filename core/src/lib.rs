//! qt_core
//!
//! O nucleo criptografico das apps Android e iPhone (pela camada `ffi/`) e do relay. A cifra das
//! mensagens, das chamadas e da conta vive toda aqui, para se poder rever num so lugar; as apps so
//! guardam a chave da base de dados no cofre do telemovel (Keystore ou Keychain).
//!
//! - `pqxdh`: inicio de sessao, X25519 e ML-KEM-768. E o que as apps usam.
//! - `ratchet`: Double Ratchet, uma chave por mensagem.
//! - `sealed_sender`: fecha o envelope para o destinatario, com o remetente la dentro.
//! - `identity`: bundle assinado, dados associados da sessao e numero de seguranca.
//! - `primitives`: as unicas chamadas as bibliotecas de criptografia (X25519, Ed25519, HKDF, AEAD).
//! - `call`: cifra das chamadas. `recovery`: copia da conta. `pow`: prova de trabalho das contas novas.
//! - `report`, `community`, `badge`, `order`, `removal`: denuncias, Comunidade, medalhas, ordens do
//!   operador e apagar a conta, cada uma cifrada ou assinada.
//! - `x3dh`: o aperto de mao classico, para os testes e a demonstracao no terminal.
//!
//! Os formatos, byte a byte, estao em docs/protocol-spec.md. O que esta protegido, e o que nao esta,
//! em docs/threat-model.md.

pub mod badge;
pub mod badge_revoked;
pub mod call;
pub mod community;
pub mod identity;
pub mod order;
pub mod pow;
pub mod primitives;
pub mod x3dh;
pub mod ratchet;
pub mod recovery;
pub mod removal;
pub mod report;
pub mod sealed_sender;

#[cfg(feature = "pq")]
pub mod pqxdh;

pub use primitives::{CryptoError, DhKeyPair, SigningKeyPair};
pub use ratchet::{EncryptedMessage, RatchetError, RatchetState};
pub use sealed_sender::{
    open_envelope, seal_envelope, seal_sender_identity, seal_sender_identity_bound, unseal_sender_identity,
    unseal_sender_identity_bound,
};
pub use x3dh::{sign_pre_key, x3dh_initiate, x3dh_respond, PreKeyBundle, X3dhError, X3dhInitResult};
