//! Primitivas criptograficas de baixo nivel.
//!
//! Toda a criptografia "de verdade" fica isolada aqui. O resto do core
//! (x3dh.rs, ratchet.rs) so deve chamar estas funcoes, nunca implementar
//! operacoes criptograficas diretamente. Isto facilita auditoria: um revisor
//! externo foca-se sobretudo neste ficheiro e no ratchet.rs.

use chacha20poly1305::{
    aead::{Aead, KeyInit, Payload},
    ChaCha20Poly1305, Key, Nonce,
};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use hkdf::Hkdf;
use rand_core::{OsRng, RngCore};
use sha2::Sha256;
use thiserror::Error;
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

#[derive(Debug, Error)]
pub enum CryptoError {
    #[error("falha na decifragem: dados corrompidos ou chave errada")]
    DecryptionFailed,
    #[error("tamanho de nonce/ciphertext invalido")]
    InvalidLength,
    #[error("assinatura invalida: a pre-key pode ter sido adulterada/substituida")]
    SignatureInvalid,
    #[error("falha ao cifrar (entrada demasiado grande)")]
    EncryptionFailed,
    #[error("chave publica X25519 sem contribuicao (ordem pequena)")]
    WeakPublicKey,
}

/// Par de chaves Ed25519 usado para ASSINAR (nao para DH). E a chave de
/// identidade "de longo prazo" que assina a signed pre-key publicada no
/// servidor, permitindo a quem inicia um handshake verificar que a pre-key
/// realmente pertence a quem diz pertencer (protege contra um servidor
/// malicioso substituir a pre-key por uma sua).
pub struct SigningKeyPair {
    signing_key: SigningKey,
    pub verifying_key: VerifyingKey,
}

impl SigningKeyPair {
    pub fn generate() -> Self {
        let signing_key = SigningKey::generate(&mut OsRng);
        let verifying_key = signing_key.verifying_key();
        Self { signing_key, verifying_key }
    }

    pub fn sign(&self, message: &[u8]) -> Signature {
        self.signing_key.sign(message)
    }

    /// Bytes da chave privada, para persistencia local (ver storage/). O
    /// chamador e responsavel por cifrar isto em repouso.
    pub fn to_bytes(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    /// Reconstroi a partir dos bytes produzidos por `to_bytes`.
    pub fn from_bytes(bytes: &[u8; 32]) -> Self {
        let signing_key = SigningKey::from_bytes(bytes);
        let verifying_key = signing_key.verifying_key();
        Self { signing_key, verifying_key }
    }
}

/// Verifica uma assinatura Ed25519. Deve ser chamado SEMPRE antes de usar
/// uma signed pre-key recebida do servidor.
pub fn verify_signature(
    verifying_key: &VerifyingKey,
    message: &[u8],
    signature: &Signature,
) -> Result<(), CryptoError> {
    // verify_strict (e nao verify): rejeita chaves publicas fracas (de ordem
    // pequena) e assinaturas nao canonicas/maleaveis. As chaves e assinaturas
    // geradas normalmente pelo ed25519-dalek passam sempre.
    verifying_key
        .verify_strict(message, signature)
        .map_err(|_| CryptoError::SignatureInvalid)
}

/// Par de chaves X25519 para operacoes Diffie-Hellman.
#[derive(Clone)]
pub struct DhKeyPair {
    pub private: StaticSecret,
    pub public: PublicKey,
}

impl DhKeyPair {
    pub fn generate() -> Self {
        let private = StaticSecret::random_from_rng(OsRng);
        let public = PublicKey::from(&private);
        Self { private, public }
    }
}

/// Diffie-Hellman sobre X25519. Recusa as chaves publicas de ordem pequena, cujo resultado nao
/// depende da chave privada: quem recebe uma destas nao chega a ter um segredo partilhado.
pub fn dh(private: &StaticSecret, public: &PublicKey) -> Result<[u8; 32], CryptoError> {
    let shared = private.diffie_hellman(public);
    if !shared.was_contributory() {
        return Err(CryptoError::WeakPublicKey);
    }
    Ok(shared.to_bytes())
}

/// HKDF-SHA256 generico: deriva `length` bytes a partir de `ikm`, com `salt` e `info`.
///
/// INVARIANTE (por isso e `pub(crate)`): `length` e sempre uma constante do
/// proprio crate (32 ou 64) e HKDF-SHA256 aceita ate 255*32 = 8160 bytes, logo
/// `expand` nunca falha. Nunca recebe comprimentos vindos de input externo.
pub(crate) fn hkdf_derive(ikm: &[u8], salt: &[u8], info: &[u8], length: usize) -> Vec<u8> {
    debug_assert!(length <= 255 * 32);
    let hk = Hkdf::<Sha256>::new(Some(salt), ikm);
    let mut okm = vec![0u8; length];
    // Em vez de panic, um (impossivel) erro deixaria `okm` a zeros; para
    // nunca devolver material de chave fraco, devolve-se vazio e os
    // chamadores falham o handshake por tamanho incorreto.
    if hk.expand(info, &mut okm).is_err() {
        return Vec::new();
    }
    okm
}

/// Deriva (novo root key, nova chain key) a partir do root key atual e de uma saida DH.
/// Usado no passo de "DH ratchet" do Double Ratchet.
pub fn kdf_root_key(root_key: &[u8; 32], dh_output: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    // Zeroizing: o Vec intermedio (root key + chain key novas) e zerado ao sair.
    let okm = zeroize::Zeroizing::new(hkdf_derive(dh_output, root_key, b"DoubleRatchet_RootKDF_v1", 64));
    let mut new_root = [0u8; 32];
    let mut chain_key = [0u8; 32];
    new_root.copy_from_slice(&okm[0..32]);
    chain_key.copy_from_slice(&okm[32..64]);
    (new_root, chain_key)
}

/// Deriva (message key, proxima chain key) a partir da chain key atual.
/// Usado a cada mensagem enviada/recebida ("symmetric-key ratchet").
pub fn kdf_chain_key(chain_key: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
    // Zeroizing: as copias intermedias (Vec) sao zeradas ao sair.
    let message_key = zeroize::Zeroizing::new(hkdf_derive(chain_key, &[], b"DoubleRatchet_MsgKey_v1", 32));
    let next_chain_key = zeroize::Zeroizing::new(hkdf_derive(chain_key, &[], b"DoubleRatchet_ChainKey_v1", 32));
    let mut mk = [0u8; 32];
    let mut nck = [0u8; 32];
    mk.copy_from_slice(&message_key);
    nck.copy_from_slice(&next_chain_key);
    (mk, nck)
}

/// Cifra com ChaCha20-Poly1305 (AEAD). Nonce aleatorio, prefixado ao ciphertext.
/// `aad` (associated data) deve incluir o header da mensagem (chave DH publica +
/// numero da mensagem) para vincular criptograficamente o header ao conteudo,
/// prevenindo adulteracao do header por um atacante na rede.
pub fn aead_encrypt(key: &[u8; 32], plaintext: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let mut nonce_bytes = [0u8; 12];
    OsRng.fill_bytes(&mut nonce_bytes);
    let nonce = Nonce::from_slice(&nonce_bytes);

    let ciphertext = cipher
        .encrypt(nonce, Payload { msg: plaintext, aad })
        .map_err(|_| CryptoError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(12 + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

pub fn aead_decrypt(key: &[u8; 32], blob: &[u8], aad: &[u8]) -> Result<Vec<u8>, CryptoError> {
    if blob.len() < 12 {
        return Err(CryptoError::InvalidLength);
    }
    let (nonce_bytes, ciphertext) = blob.split_at(12);
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    let nonce = Nonce::from_slice(nonce_bytes);

    cipher
        .decrypt(nonce, Payload { msg: ciphertext, aad })
        .map_err(|_| CryptoError::DecryptionFailed)
}

/// Wrapper que zera a memoria ao sair de escopo - importante para chaves de
/// mensagem individuais, que devem ser destruidas imediatamente apos uso
/// (garante forward secrecy real, nao so "teorica").
#[derive(Zeroize)]
#[zeroize(drop)]
pub struct EphemeralKey(pub [u8; 32]);

#[cfg(test)]
mod tests {
    use super::hkdf_derive;

    /// Os vetores do Wycheproof, ate 64 bytes de resultado (o maximo que o nucleo pede).
    #[test]
    fn hkdf_sha256_com_os_vetores_do_wycheproof() {
        let b = |campo: &str| hex::decode(campo.trim_matches('-')).unwrap();
        for linha in include_str!("../tests/vetores/hkdf_sha256.txt").lines().filter(|l| !l.starts_with('#')) {
            let l: Vec<&str> = linha.split(' ').collect();
            let esperado = b(l[3]);
            assert_eq!(hkdf_derive(&b(l[0]), &b(l[1]), &b(l[2]), esperado.len()), esperado, "{linha}");
        }
    }
}
