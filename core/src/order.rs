//! Ordens do operador que passam de um relay para outro (24/12/2026).
//!
//! O operador fala com um relay so; o que vale para contas ou para todos noutro relay vai numa
//! ordem assinada por ele no PC (`cargo run --example denuncias`). O relay que a recebe passa-a
//! tal e qual, e cada relay confirma-a com o seu `/etc/qt/operator.pub` antes de a cumprir.
//!
//! ASSINADO: `CONTEXT || [1 tipo] || [32 conta, ou zeros] || [8 valor BE] || [8 hora BE, ms]`,
//! com a chave Ed25519 do operador (`report::operator_signing_private`).

use crate::primitives::{verify_signature, SigningKeyPair};
use crate::report::operator_signing_private;
use ed25519_dalek::{Signature, VerifyingKey};

/// Dominio da assinatura: nunca serve para mais nada.
pub const CONTEXT: &[u8] = b"SEALER-OPERATOR-ORDER-v1";
/// Uma ordem com mais do que isto, para tras ou para a frente, e recusada.
pub const MAX_AGE_MS: u64 = 10 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum OrderKind {
    Ban = 1,
    Unban = 2,
    /// `value`: ate quando (ms desde 1970); 0 tira.
    Premium = 3,
    /// Bloqueio premium para todos. `value`: 1 liga, 0 desliga.
    PremiumEnforce = 4,
    ListBans = 5,
    ListPremium = 6,
}

impl OrderKind {
    pub fn from_u8(n: u8) -> Option<Self> {
        Some(match n {
            1 => Self::Ban,
            2 => Self::Unban,
            3 => Self::Premium,
            4 => Self::PremiumEnforce,
            5 => Self::ListBans,
            6 => Self::ListPremium,
            _ => return None,
        })
    }

    /// A ordem e para uma conta?
    pub fn has_account(self) -> bool {
        matches!(self, Self::Ban | Self::Unban | Self::Premium)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Order {
    pub kind: OrderKind,
    /// O ID da conta (a chave publica Ed25519 dela); zeros nas ordens sem conta.
    pub account: [u8; 32],
    pub value: u64,
    /// Quando o operador a deu (ms desde 1970).
    pub at_ms: u64,
}

impl Order {
    fn message(&self) -> Vec<u8> {
        let mut m = Vec::with_capacity(CONTEXT.len() + 1 + 32 + 8 + 8);
        m.extend_from_slice(CONTEXT);
        m.push(self.kind as u8);
        m.extend_from_slice(&self.account);
        m.extend_from_slice(&self.value.to_be_bytes());
        m.extend_from_slice(&self.at_ms.to_be_bytes());
        m
    }

    /// So a ferramenta do operador (`seed`: a semente dele).
    pub fn sign(&self, seed: &[u8; 32]) -> [u8; 64] {
        SigningKeyPair::from_bytes(&operator_signing_private(seed)).sign(&self.message()).to_bytes()
    }

    /// `operator`: a chave publica Ed25519 do operador.
    pub fn verify(&self, operator: &[u8; 32], sig: &[u8; 64]) -> bool {
        VerifyingKey::from_bytes(operator)
            .is_ok_and(|k| verify_signature(&k, &self.message(), &Signature::from_bytes(sig)).is_ok())
    }

    /// A hora da ordem esta dentro do prazo, para tras e para a frente?
    pub fn fresh(&self, now_ms: u64) -> bool {
        self.at_ms.abs_diff(now_ms) <= MAX_AGE_MS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::report::operator_signing_public;

    fn ordem() -> Order {
        Order { kind: OrderKind::Ban, account: [7; 32], value: 0, at_ms: 1_800_000_000_000 }
    }

    #[test]
    fn so_vale_assinada_pelo_operador_e_sem_mudancas() {
        let (seed, outra) = ([1u8; 32], [2u8; 32]);
        let publica = operator_signing_public(&seed);
        let o = ordem();
        let sig = o.sign(&seed);
        assert!(o.verify(&publica, &sig));
        assert!(!o.verify(&operator_signing_public(&outra), &sig));
        for mudada in [
            Order { kind: OrderKind::Unban, ..o },
            Order { account: [8; 32], ..o },
            Order { value: 1, ..o },
            Order { at_ms: o.at_ms + 1, ..o },
        ] {
            assert!(!mudada.verify(&publica, &sig));
        }
    }

    #[test]
    fn prazo_de_dez_minutos_para_os_dois_lados() {
        let o = ordem();
        assert!(o.fresh(o.at_ms) && o.fresh(o.at_ms + MAX_AGE_MS) && o.fresh(o.at_ms - MAX_AGE_MS));
        assert!(!o.fresh(o.at_ms + MAX_AGE_MS + 1) && !o.fresh(o.at_ms - MAX_AGE_MS - 1));
    }

    #[test]
    fn numeros_dos_tipos_nao_mudam() {
        for n in 0..=255u8 {
            assert_eq!(OrderKind::from_u8(n).map(|k| k as u8), (1..=6).contains(&n).then_some(n));
        }
    }
}
