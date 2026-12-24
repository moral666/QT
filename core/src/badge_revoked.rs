//! Medalhas retiradas ou substituidas (24/12/2026).
//!
//! Um certificado de medalha (`badge.rs`) nao expira. Esta lista, assinada pelo emissor, diz
//! quais os que deixaram de valer: so o resumo SHA-256 de cada um, sem nomes nem IDs. E um
//! documento a parte da Comunidade; sem lista, tudo funciona como antes.
//!
//! FORMATO: `[1 versao=1][8 numero BE][8 hora BE, ms][4 quantos BE][32 resumo]*[64 assinatura]`,
//! com os resumos por ordem crescente e sem repetidos. O numero cresce a cada lista nova.

use crate::badge::{issue, issuer_public};
use crate::primitives::{verify_signature, SigningKeyPair};
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Dominio da assinatura: nunca serve para mais nada.
pub const CONTEXT: &[u8] = b"SEALER-BADGE-REVOKED-v1";
pub const VERSION: u8 = 1;
/// Resumos numa lista, no maximo (cabe numa resposta do relay, em base64).
pub const MAX_ENTRIES: usize = 1200;
const HEADER: usize = 1 + 8 + 8 + 4;
/// Maior lista.
pub const MAX_LEN: usize = HEADER + MAX_ENTRIES * 32 + 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedList {
    pub number: u64,
    pub at_ms: u64,
    /// Por ordem crescente.
    hashes: Vec<[u8; 32]>,
}

/// O resumo de um certificado, como vai na lista.
pub fn cert_hash(cert: &[u8]) -> [u8; 32] {
    Sha256::digest(cert).into()
}

impl RevokedList {
    pub fn new(number: u64, at_ms: u64, mut hashes: Vec<[u8; 32]>) -> Self {
        hashes.sort_unstable();
        hashes.dedup();
        RevokedList { number, at_ms, hashes }
    }

    /// A lista que sai do registo do emissor: `issued` sao os certificados que ele emitiu
    /// (membro, medalha e data). De cada membro so vale o mais recente, tambem quando e o de
    /// "nenhuma medalha". Se nada mudou desde `previous`, devolve essa.
    pub fn from_registry(issuer_seed: &[u8; 32], issued: &[([u8; 32], u8, i64)], previous: Option<&Self>, now_ms: u64) -> Self {
        let mut newest: HashMap<[u8; 32], i64> = HashMap::new();
        for (member, _, at) in issued {
            let n = newest.entry(*member).or_insert(*at);
            *n = (*n).max(*at);
        }
        let hashes = issued
            .iter()
            .filter(|(member, _, at)| *at < newest[member])
            .map(|(member, badge, at)| cert_hash(&issue(issuer_seed, member, *badge, *at)))
            .collect();
        let number = previous.map_or(0, |p| p.number + 1).max(now_ms / 1000);
        let list = RevokedList::new(number, now_ms, hashes);
        match previous {
            Some(p) if p.hashes == list.hashes => p.clone(),
            _ => list,
        }
    }

    pub fn hashes(&self) -> &[[u8; 32]] {
        &self.hashes
    }

    pub fn contains(&self, cert: &[u8]) -> bool {
        self.hashes.binary_search(&cert_hash(cert)).is_ok()
    }

    /// Assina com a semente do emissor (so no PC dele). `None`: demasiados resumos.
    pub fn sign(&self, issuer_seed: &[u8; 32]) -> Option<Vec<u8>> {
        if self.hashes.len() > MAX_ENTRIES {
            return None;
        }
        let mut out = Vec::with_capacity(HEADER + self.hashes.len() * 32 + 64);
        out.push(VERSION);
        out.extend_from_slice(&self.number.to_be_bytes());
        out.extend_from_slice(&self.at_ms.to_be_bytes());
        out.extend_from_slice(&(self.hashes.len() as u32).to_be_bytes());
        for h in &self.hashes {
            out.extend_from_slice(h);
        }
        let sig = SigningKeyPair::from_bytes(issuer_seed).sign(&[CONTEXT, &out].concat());
        out.extend_from_slice(&sig.to_bytes());
        debug_assert!(Self::open(&issuer_public(issuer_seed), &out).is_some());
        Some(out)
    }

    /// Le a lista sem confirmar a assinatura (o relay, que nao conhece o emissor). `None`:
    /// formato errado.
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        if bytes.len() < HEADER + 64 || bytes.len() > MAX_LEN || bytes[0] != VERSION {
            return None;
        }
        let u64_at = |i: usize| Some(u64::from_be_bytes(bytes.get(i..i + 8)?.try_into().ok()?));
        let (number, at_ms) = (u64_at(1)?, u64_at(9)?);
        let n = u32::from_be_bytes(bytes[17..HEADER].try_into().ok()?) as usize;
        if n > MAX_ENTRIES || bytes.len() != HEADER + n * 32 + 64 {
            return None;
        }
        let hashes: Vec<[u8; 32]> =
            bytes[HEADER..HEADER + n * 32].chunks_exact(32).map(|c| c.try_into().expect("32 bytes")).collect();
        hashes.windows(2).all(|w| w[0] < w[1]).then_some(RevokedList { number, at_ms, hashes })
    }

    /// Confirma a assinatura do emissor e le a lista.
    pub fn open(issuer: &[u8; 32], bytes: &[u8]) -> Option<Self> {
        let list = Self::parse(bytes)?;
        let (body, sig) = bytes.split_at(bytes.len() - 64);
        let key = VerifyingKey::from_bytes(issuer).ok()?;
        verify_signature(&key, &[CONTEXT, body].concat(), &Signature::from_bytes(sig.try_into().ok()?)).ok()?;
        Some(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [9; 32];

    fn lista(n: usize) -> RevokedList {
        RevokedList::new(3, 1_800_000_000_000, (0..n).map(|i| cert_hash(&i.to_be_bytes())).collect())
    }

    #[test]
    fn assina_le_e_encontra() {
        for n in [0, 1, 40, MAX_ENTRIES] {
            let l = lista(n);
            let b = l.sign(&SEED).unwrap();
            assert!(b.len() <= MAX_LEN);
            assert_eq!(RevokedList::open(&issuer_public(&SEED), &b).unwrap(), l);
            assert_eq!(l.contains(&0usize.to_be_bytes()), n > 0);
            assert!(!l.contains(b"outro"));
        }
        assert!(lista(MAX_ENTRIES + 1).sign(&SEED).is_none());
    }

    #[test]
    fn do_registo_so_fica_o_certificado_mais_recente_de_cada_membro() {
        let (a, b, c) = ([1; 32], [2; 32], [3; 32]);
        // a: trocou de medalha; b: ficou sem ela; c: so tem uma.
        let registo = [(a, 4, 10), (a, 3, 20), (b, 1, 10), (b, 0, 30), (c, 2, 5)];
        let l = RevokedList::from_registry(&SEED, &registo, None, 1_800_000_000_000);
        let fora = |m: &[u8; 32], badge, at| l.contains(&issue(&SEED, m, badge, at));
        assert_eq!(l.hashes().len(), 2);
        assert!(fora(&a, 4, 10) && fora(&b, 1, 10));
        assert!(!fora(&a, 3, 20) && !fora(&b, 0, 30) && !fora(&c, 2, 5));
        // Sem mudancas fica a mesma lista; com uma nova, o numero sobe mesmo com o relogio atras.
        assert_eq!(RevokedList::from_registry(&SEED, &registo, Some(&l), 1_900_000_000_000), l);
        let mais = [registo.as_slice(), &[(c, 0, 40)]].concat();
        let n = RevokedList::from_registry(&SEED, &mais, Some(&l), 1000);
        assert!(n.number > l.number && n.hashes().len() == 3);
    }

    #[test]
    fn recusa_outro_emissor_e_bytes_mudados() {
        let b = lista(3).sign(&SEED).unwrap();
        assert!(RevokedList::open(&issuer_public(&[8; 32]), &b).is_none());
        for i in 0..b.len() {
            let mut m = b.clone();
            m[i] ^= 1;
            assert!(RevokedList::open(&issuer_public(&SEED), &m).is_none(), "byte {i}");
        }
        assert!(RevokedList::open(&issuer_public(&SEED), &b[..b.len() - 1]).is_none());
        assert!(RevokedList::parse(&[]).is_none());
    }
}
