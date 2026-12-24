//! Prova de que foi o dono a apagar a conta ou a copia (24/12/2026, ver `qt_core::removal`).
//!
//! O relay onde o dono faz o pedido guarda a prova e passa-a aos pares com `ApagarCopia`. Uma
//! conta registada num relay, e a copia dela, so saem de la a pedido de um par com esta prova, e
//! so se o registo for anterior a ela. Chaves:
//!   {p}:prova:{conta}  a prova do ultimo pedido, 30 dias (sai quando a conta se regista)
//!   {p}:regem:{conta}  quando a conta se registou neste relay pela ultima vez (ms)

use crate::store::{now_ms, Store, StoreError, BUNDLE_TTL_SECONDS, DELETED_TTL_SECONDS};
use qt_core::removal::{verify, Removal};
use redis::AsyncCommands;
use serde::{Deserialize, Serialize};

/// Diferenca aceite entre o relogio do telemovel e o do relay.
const FOLGA_MS: u64 = 10 * 60 * 1000;
/// Um par que esteve em baixo recebe a prova mais tarde: vale tanto como um registo.
const VALIDADE_MS: u64 = BUNDLE_TTL_SECONDS * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prova {
    /// A conta toda, ou so a copia.
    pub conta: bool,
    pub at_ms: u64,
    /// Assinatura Ed25519 da conta, 128 hex.
    pub sig: String,
}

/// A prova guardada, com a hora (do relay) do pedido.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProvaGuardada {
    pub prova: Prova,
    pub recebida_ms: u64,
}

impl Prova {
    fn assinada(&self, owner: &str) -> bool {
        let what = if self.conta { Removal::Account } else { Removal::Backup };
        match (crate::ordens::conta(owner), crate::ordens::assinatura(&self.sig)) {
            (Some(id), Some(sig)) => verify(what, &id, self.at_ms, &sig),
            _ => false,
        }
    }

    /// Pedido feito agora pelo dono neste relay. `None`: sem prova, ou uma que nao serve (hora
    /// do telemovel errada): o pedido segue sem ela, como o de uma app antiga.
    pub fn do_dono(owner: &str, conta: bool, at_ms: Option<u64>, sig: Option<String>) -> Option<Self> {
        let p = Prova { conta, at_ms: at_ms?, sig: sig? };
        (p.at_ms.abs_diff(now_ms()) <= FOLGA_MS && p.assinada(owner)).then_some(p)
    }

    /// Prova passada por um par.
    pub fn vale_de_um_par(&self, owner: &str) -> bool {
        let agora = now_ms();
        self.at_ms <= agora + FOLGA_MS && self.at_ms.saturating_add(VALIDADE_MS) >= agora && self.assinada(owner)
    }
}

impl Store {
    fn prova_key(&self, user_id: &str) -> String {
        format!("{}:prova:{user_id}", self.key_prefix)
    }

    pub(crate) fn regem_key(&self, user_id: &str) -> String {
        format!("{}:regem:{user_id}", self.key_prefix)
    }

    pub async fn guardar_prova(&self, user_id: &str, prova: Prova) -> Result<(), StoreError> {
        let guardada = ProvaGuardada { prova, recebida_ms: now_ms() };
        let mut conn = self.connection().await?;
        let key = self.prova_key(user_id);
        redis::pipe()
            .set(&key, serde_json::to_string(&guardada).unwrap_or_default())
            .ignore()
            .expire(&key, DELETED_TTL_SECONDS as i64)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn prova(&self, user_id: &str) -> Result<Option<ProvaGuardada>, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<String> = conn.get(self.prova_key(user_id)).await?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// A conta registou-se agora: a prova de um pedido anterior deixa de servir.
    pub(crate) fn registo_agora(&self, pipe: &mut redis::Pipeline, user_id: &str) {
        let key = self.regem_key(user_id);
        pipe.del(self.prova_key(user_id)).ignore();
        pipe.set(&key, now_ms()).ignore().expire(&key, BUNDLE_TTL_SECONDS as i64 + 86_400).ignore();
    }

    /// Quando a conta se registou aqui pela ultima vez (ms). Registos anteriores a esta versao:
    /// a idade da conta, ou 0 se for antiga.
    pub async fn registada_em(&self, user_id: &str) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        if let Some(em) = conn.get::<_, Option<u64>>(self.regem_key(user_id)).await? {
            return Ok(em);
        }
        drop(conn);
        Ok(self.auth_state(user_id).await?.2)
    }
}
