//! Prova de que foi o dono a apagar a conta ou a copia (24/12/2026, ver `qt_core::removal`).
//!
//! O relay onde o dono faz o pedido guarda a prova e passa-a aos pares com `ApagarCopia`. Uma
//! conta registada num relay, e a copia dela, so saem de la a pedido de um par com esta prova, e
//! so se o registo for anterior a ela. Em `contas.db` ficam a prova do ultimo pedido, 30 dias
//! (sai quando a conta se regista), e o dia em que a conta se registou neste relay pela ultima
//! vez. A hora desse registo esta so em memoria (`Registos`).

use crate::contas::{self, Dado, Id};
use crate::store::{agora, daqui_a, dia_daqui_a, fim_do_dia, now_ms, Store, StoreError, BUNDLE_TTL_SECONDS, DELETED_TTL_SECONDS};
use qt_core::removal::{verify, Removal};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Mutex;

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

/// A que horas cada conta se registou, nas ultimas 48 horas. So em memoria: no disco fica o fim do
/// dia, e com ele um pedido para apagar feito nesse mesmo dia nao se sabe se veio antes ou depois
/// do registo.
///
/// Quando o relay arranca nao sabe nenhuma, mas sabe quando se escreveu pela ultima vez na base:
/// os registos que la estao sao todos anteriores. Um pedido feito com o relay parado e por isso
/// mais recente do que eles. Nos outros casos fica o fim do dia, e a conta nao se apaga.
pub(crate) struct Registos(Mutex<Horas>);

struct Horas {
    contas: HashMap<Id, i64>,
    /// Os registos que nao estao em `contas` sao anteriores a esta hora.
    antes_de: i64,
    limpo_em: i64,
}

const HORAS_EM_MEMORIA_MS: i64 = 48 * 60 * 60 * 1000;
/// Depois de um corte de energia, a data de um ficheiro pode estar atrasada uns segundos.
const FOLGA_DA_ESCRITA_MS: i64 = 2 * 60 * 1000;

impl Registos {
    /// `ultima_escrita`: na base, antes deste arranque.
    pub(crate) fn novos(ultima_escrita: Option<i64>) -> Self {
        let agora = agora();
        let antes_de = ultima_escrita.map_or(agora, |e| e.saturating_add(FOLGA_DA_ESCRITA_MS).min(agora));
        Self(Mutex::new(Horas { contas: HashMap::new(), antes_de, limpo_em: agora }))
    }

    fn horas(&self) -> std::sync::MutexGuard<'_, Horas> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A conta vai registar-se agora. Chama-se antes de gravar: quem ler a base ja encontra a hora.
    pub(crate) fn registou(&self, id: &Id) {
        let agora = agora();
        let mut h = self.horas();
        if h.limpo_em + 60 * 60 * 1000 < agora {
            h.contas.retain(|_, em| *em + HORAS_EM_MEMORIA_MS > agora);
            h.antes_de = h.antes_de.max(agora - HORAS_EM_MEMORIA_MS);
            h.limpo_em = agora;
        }
        h.contas.insert(id.clone(), agora);
    }

    pub(crate) fn esquecer(&self, id: &Id) {
        self.horas().contas.remove(id);
    }

    /// O mais tarde que a conta se pode ter registado, com o que esta na base.
    fn ate(&self, id: &Id, no_disco: i64) -> i64 {
        let h = self.horas();
        h.contas.get(id).copied().unwrap_or(h.antes_de).min(no_disco)
    }
}

/// A conta registou-se agora: a prova de um pedido anterior deixa de servir.
pub(crate) fn registo_agora(c: &rusqlite::Connection, id: &Id) -> rusqlite::Result<()> {
    contas::tirar(c, id, Dado::Prova)?;
    contas::guardar(c, id, Dado::Registada, fim_do_dia(agora()), dia_daqui_a(BUNDLE_TTL_SECONDS as i64 + 86_400))
}

impl Store {
    pub async fn guardar_prova(&self, user_id: &str, prova: Prova) -> Result<(), StoreError> {
        let guardada = ProvaGuardada { prova, recebida_ms: now_ms() };
        let (id, json) = (Id::de(user_id), serde_json::to_string(&guardada).unwrap_or_default());
        self.disco.contas.escrever(move |c| Ok(contas::guardar(c, &id, Dado::Prova, &json, daqui_a(DELETED_TTL_SECONDS as i64))?)).await
    }

    pub async fn prova(&self, user_id: &str) -> Result<Option<ProvaGuardada>, StoreError> {
        let id = Id::de(user_id);
        let v: Option<String> = self.disco.contas.ler(move |c| Ok(contas::ver(c, &id, Dado::Prova, agora())?)).await?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Quando a conta se registou aqui pela ultima vez (ms): a hora certa, ou, se ja nao se souber,
    /// a hora mais tarde que pode ter sido (ver `Registos`). Registos anteriores a 25/12/2026: a
    /// idade da conta, ou 0 se for antiga.
    pub async fn registada_em(&self, user_id: &str) -> Result<u64, StoreError> {
        let id = Id::de(user_id);
        let i = id.clone();
        let em: Option<i64> = self.disco.contas.ler(move |c| Ok(contas::ver(c, &i, Dado::Registada, agora())?)).await?;
        match em {
            Some(em) => Ok(self.disco.registos.ate(&id, em) as u64),
            None => Ok(self.auth_state(user_id).await?.2),
        }
    }

    /// So para os testes: como se o relay tivesse parado em `parou_ms` e arrancado agora.
    #[doc(hidden)]
    pub fn reiniciado_de_teste(&self, parou_ms: u64) {
        let novos = Registos::novos(Some(parou_ms as i64));
        *self.disco.registos.horas() = novos.0.into_inner().unwrap();
    }
}
