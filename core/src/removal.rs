//! Prova de que foi o dono a apagar a conta, ou a copia de recuperacao (24/12/2026).
//!
//! O ID de uma conta e a chave publica Ed25519 dela: qualquer relay confirma a assinatura sem
//! conhecer a conta. O relay onde se fez o pedido passa a prova aos outros, que so com ela
//! apagam a conta ou a copia de uma conta registada neles.
//!
//! ASSINADO: `CONTEXT || [1 tipo] || [32 conta] || [8 hora BE, ms]`, com a chave da conta.

use crate::primitives::{verify_signature, SigningKeyPair};
use ed25519_dalek::{Signature, VerifyingKey};

/// Dominio da assinatura: nunca serve para mais nada.
pub const CONTEXT: &[u8] = b"SEALER-ACCOUNT-REMOVAL-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Removal {
    /// A conta toda (e a copia com ela).
    Account = 1,
    /// So a copia de recuperacao.
    Backup = 2,
}

fn message(what: Removal, account: &[u8; 32], at_ms: u64) -> Vec<u8> {
    let mut m = Vec::with_capacity(CONTEXT.len() + 1 + 32 + 8);
    m.extend_from_slice(CONTEXT);
    m.push(what as u8);
    m.extend_from_slice(account);
    m.extend_from_slice(&at_ms.to_be_bytes());
    m
}

/// `account`: a chave de assinatura da conta (a mesma com que se autentica no relay).
pub fn sign(what: Removal, account: &SigningKeyPair, at_ms: u64) -> [u8; 64] {
    account.sign(&message(what, account.verifying_key.as_bytes(), at_ms)).to_bytes()
}

pub fn verify(what: Removal, account: &[u8; 32], at_ms: u64, sig: &[u8; 64]) -> bool {
    VerifyingKey::from_bytes(account)
        .is_ok_and(|k| verify_signature(&k, &message(what, account, at_ms), &Signature::from_bytes(sig)).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn so_vale_para_a_conta_o_tipo_e_a_hora_assinados() {
        let (a, b) = (SigningKeyPair::generate(), SigningKeyPair::generate());
        let (id, outro) = (a.verifying_key.to_bytes(), b.verifying_key.to_bytes());
        let sig = sign(Removal::Account, &a, 1000);
        assert!(verify(Removal::Account, &id, 1000, &sig));
        assert!(!verify(Removal::Backup, &id, 1000, &sig));
        assert!(!verify(Removal::Account, &id, 1001, &sig));
        assert!(!verify(Removal::Account, &outro, 1000, &sig));
    }
}
