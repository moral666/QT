//! Sealed sender: esconde a identidade do REMETENTE do servidor/relay.
//! O servidor continua a saber o DESTINATARIO (precisa disso para rotear
//! a mensagem para a fila certa), mas nao consegue saber quem a enviou -
//! so o destinatario, que tem a chave privada de identidade correspondente,
//! consegue "abrir o envelope" e descobrir o remetente.
//!
//! Tecnica: cifra anonima (ECIES-like) contra a chave publica de
//! identidade do destinatario. O remetente gera um par de chaves EFEMERO
//! por mensagem, faz DH com a chave publica do destinatario, deriva uma
//! chave simetrica via HKDF, e cifra a sua propria chave de identidade
//! publica com ChaCha20-Poly1305. So quem tem a chave privada
//! correspondente ao destinatario consegue reproduzir o DH e decifrar.
//!
//! Isto e independente do Double Ratchet (`ratchet.rs`) - o servidor nunca
//! viu o conteudo da mensagem de qualquer forma; isto tapa o campo que
//! ainda estava em texto simples no protocolo do servidor (`from`).
//!
//! Ha duas caixas: a que fecha so a identidade (`seal_sender_identity_bound`,
//! apps ate a 1.3.0) e a que fecha o envelope inteiro (`seal_envelope`, desde a
//! 1.4.0), para os cabecalhos tambem nao ficarem a vista.

use crate::primitives::{aead_decrypt, aead_encrypt, dh, hkdf_derive, CryptoError, DhKeyPair};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroizing;

/// Cifra a identidade publica do remetente para que so o dono de
/// `recipient_identity_pub` a consiga ler. `sender_identity_pub` e tipicamente
/// a chave de identidade X25519 do remetente (a mesma usada no X3DH).
///
/// Formato do envelope: [32 bytes ephemeral_public][resto = AEAD(ciphertext)]
pub fn seal_sender_identity(
    sender_identity_pub: &PublicKey,
    recipient_identity_pub: &PublicKey,
) -> Result<Vec<u8>, CryptoError> {
    seal_sender_identity_bound(sender_identity_pub, recipient_identity_pub, &[])
}

/// Como `seal_sender_identity`, mas liga a caixa a um `binding` (ex.: hash do
/// envelope Double Ratchet que a acompanha). A caixa deixa de poder ser
/// destacada e reutilizada com outro envelope. A identidade selada e so uma
/// PISTA para escolher a sessao: quem autentica o remetente e a sessao.
pub fn seal_sender_identity_bound(
    sender_identity_pub: &PublicKey,
    recipient_identity_pub: &PublicKey,
    binding: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let ephemeral = DhKeyPair::generate();
    let key = box_key(&ephemeral.private, recipient_identity_pub, &[], b"SealedSender_v1")?;

    // O ephemeral_public serve de AAD - vincula o envelope a esta chave
    // efemera especifica, impedindo que um atacante troque o cabecalho.
    let mut aad = ephemeral.public.as_bytes().to_vec();
    aad.extend_from_slice(binding);
    let ciphertext = aead_encrypt(&key, sender_identity_pub.as_bytes(), &aad)?;

    let mut out = Vec::with_capacity(32 + ciphertext.len());
    out.extend_from_slice(ephemeral.public.as_bytes());
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Chave da caixa. O segredo e os passos intermedios sao zerados ao sair.
fn box_key(private: &StaticSecret, public: &PublicKey, salt: &[u8], info: &[u8]) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
    let shared_secret = Zeroizing::new(dh(private, public)?);
    let key_material = Zeroizing::new(hkdf_derive(&shared_secret[..], salt, info, 32));
    let mut key = Zeroizing::new([0u8; 32]);
    key.copy_from_slice(&key_material);
    Ok(key)
}

/// Abre o envelope, devolvendo a chave publica de identidade do remetente.
/// So funciona com a chave privada de identidade correta do destinatario.
pub fn unseal_sender_identity(
    my_identity: &DhKeyPair,
    envelope: &[u8],
) -> Result<PublicKey, CryptoError> {
    unseal_sender_identity_bound(my_identity, envelope, &[])
}

/// Contraparte de `seal_sender_identity_bound`: o `binding` tem de coincidir.
pub fn unseal_sender_identity_bound(
    my_identity: &DhKeyPair,
    envelope: &[u8],
    binding: &[u8],
) -> Result<PublicKey, CryptoError> {
    if envelope.len() < 32 {
        return Err(CryptoError::InvalidLength);
    }
    let ephemeral_pub_bytes: [u8; 32] =
        envelope[0..32].try_into().map_err(|_| CryptoError::InvalidLength)?;
    let ephemeral_pub = PublicKey::from(ephemeral_pub_bytes);
    let ciphertext = &envelope[32..];

    let key = box_key(&my_identity.private, &ephemeral_pub, &[], b"SealedSender_v1")?;

    let mut aad = ephemeral_pub_bytes.to_vec();
    aad.extend_from_slice(binding);
    let plaintext = aead_decrypt(&key, ciphertext, &aad)?;
    let sender_bytes: [u8; 32] =
        plaintext.try_into().map_err(|_| CryptoError::InvalidLength)?;
    Ok(PublicKey::from(sender_bytes))
}

const ENVELOPE_INFO: &[u8] = b"QT-SEALED-ENVELOPE-v3";

/// Fecha o envelope inteiro para o destinatario, com a identidade do remetente la dentro. Quem
/// guarda ou transporta a mensagem deixa de ver os cabecalhos do ratchet e do aperto de mao, com os
/// quais conseguia juntar as mensagens da mesma conversa, conta-las e saber quando comeca uma nova.
/// Como na outra caixa, a identidade e so uma pista: quem autentica o remetente e a sessao.
///
/// Formato: [32 efemera][AEAD(32 identidade do remetente || envelope)]
pub fn seal_envelope(
    sender_identity_pub: &PublicKey,
    recipient_identity_pub: &PublicKey,
    envelope: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let ephemeral = DhKeyPair::generate();
    // As duas chaves publicas entram na derivacao e nos dados autenticados: a caixa so abre para este
    // destinatario e com esta chave efemera.
    let keys = [ephemeral.public.to_bytes(), recipient_identity_pub.to_bytes()].concat();
    let key = box_key(&ephemeral.private, recipient_identity_pub, &keys, ENVELOPE_INFO)?;
    let plain = [&sender_identity_pub.as_bytes()[..], envelope].concat();
    Ok([&ephemeral.public.as_bytes()[..], &aead_encrypt(&key, &plain, &keys)?].concat())
}

/// Abre a caixa de `seal_envelope`: a identidade do remetente (por confirmar) e o envelope.
pub fn open_envelope(my_identity: &DhKeyPair, sealed: &[u8]) -> Result<(PublicKey, Vec<u8>), CryptoError> {
    let (ephemeral, ciphertext) = sealed.split_first_chunk::<32>().ok_or(CryptoError::InvalidLength)?;
    let keys = [*ephemeral, my_identity.public.to_bytes()].concat();
    let key = box_key(&my_identity.private, &PublicKey::from(*ephemeral), &keys, ENVELOPE_INFO)?;
    let mut plain = aead_decrypt(&key, ciphertext, &keys)?;
    let sender = *plain.first_chunk::<32>().ok_or(CryptoError::InvalidLength)?;
    plain.drain(..32);
    Ok((PublicKey::from(sender), plain))
}
