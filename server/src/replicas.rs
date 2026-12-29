//! Copias de recuperacao nos dois relays (e o que e preciso para uma conta recuperada noutro
//! relay voltar a casa sem perder mensagens).
//!
//! Cada conta tem em cada relay um destes estados: uma copia, uma marca de "apagada" ou nada.
//! A hora da ultima alteracao diz quando mudou; entre relays fica sempre a alteracao mais recente,
//! por isso uma copia velha nunca passa por cima de uma nova nem volta depois de apagada.
//! O relay onde a conta esta poe-na na fila de cada par; a federacao esvazia a fila quando o par
//! responde. Tudo isto esta em `contas.db` (contas.rs): `Dado::CopiaEm`, `Dado::Movida` e as listas
//! `copia:{par}` e `encaminhar`.

use crate::contas::{self, Dado, Id};
use crate::store::{agora, dia_da_copia, dia_daqui_a, Store, StoreError, BACKUP_TTL_SECONDS};

/// Estado da copia de uma conta neste relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EstadoCopia {
    /// Ultima alteracao (ms); 0: copia anterior a esta versao, ou nunca houve nada.
    pub at: u64,
    pub copia: Option<CopiaAtual>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiaAtual {
    pub lookup: String,
    pub generation: String,
    pub parts: u32,
    /// Segundos que ainda dura.
    pub ttl: i64,
}

/// Alteracao feita neste relay: hora nova, sempre maior que a anterior (os relogios dos relays
/// podem diferir uns milissegundos).
pub(crate) fn copia_mudou(c: &rusqlite::Connection, dona: &Id, prazo: i64) -> rusqlite::Result<()> {
    let antes: Option<i64> = contas::ver(c, dona, Dado::CopiaEm, agora())?;
    contas::guardar(c, dona, Dado::CopiaEm, agora().max(antes.unwrap_or(0).saturating_add(1)), prazo)
}

impl Store {
    pub(crate) async fn bk_bump(&self, owner: &str, ttl: i64) -> Result<(), StoreError> {
        let id = Id::de(owner);
        self.disco.contas.escrever(move |c| Ok(copia_mudou(c, &id, dia_da_copia(ttl))?)).await
    }

    pub(crate) async fn bk_set_at(&self, owner: &str, at: u64, ttl: i64) -> Result<(), StoreError> {
        let id = Id::de(owner);
        self.disco.contas.escrever(move |c| Ok(contas::guardar(c, &id, Dado::CopiaEm, at as i64, dia_da_copia(ttl.max(1)))?)).await
    }

    pub async fn backup_state(&self, owner: &str) -> Result<EstadoCopia, StoreError> {
        let id = Id::de(owner);
        self.disco
            .contas
            .ler(move |c| {
                let agora = agora();
                let at: Option<i64> = contas::ver(c, &id, Dado::CopiaEm, agora)?;
                let mut copia = None;
                if let Some(lookup) = contas::ver::<Id>(c, &id, Dado::Copia, agora)? {
                    if let Some(k) = contas::copia(c, &lookup, agora)? {
                        // Arredondado ao segundo.
                        let ttl = (k.expira - agora + 500) / 1000;
                        if ttl > 0 {
                            copia = Some(CopiaAtual { lookup: lookup.texto(), generation: k.geracao, parts: k.partes, ttl });
                        }
                    }
                }
                Ok(EstadoCopia { at: at.unwrap_or(0) as u64, copia })
            })
            .await
    }

    /// Todas as partes de uma geracao. `None`: entretanto mudou (a conta volta a fila).
    pub async fn backup_all_parts(&self, copia: &CopiaAtual) -> Result<Option<Vec<Vec<u8>>>, StoreError> {
        let mut out = Vec::with_capacity(copia.parts as usize);
        for i in 0..copia.parts {
            match self.backup_get(&copia.lookup, i).await? {
                Some((n, data)) if n == copia.parts => out.push(data),
                _ => return Ok(None),
            }
        }
        let same = self.copia(&copia.lookup).await?.is_some_and(|k| k.geracao == copia.generation);
        Ok(same.then_some(out))
    }

    /// Outro relay tem esta geracao desde `at`, por mais `ttl` segundos. Verdadeiro: faltam os
    /// dados. Falso: ja a temos (fica com o prazo certo) ou temos algo mais recente.
    pub async fn replica_check(
        &self,
        owner: &str,
        lookup: &str,
        generation: &str,
        at: u64,
        ttl: i64,
    ) -> Result<bool, StoreError> {
        let local = self.backup_state(owner).await?;
        if local.at > at {
            return Ok(false);
        }
        match &local.copia {
            Some(c) if c.lookup == lookup && c.generation == generation => {
                // Alteracao mais recente (ex.: banida): o prazo dela. A mesma, ou a de uma conta
                // registada aqui: o maior.
                let ttl = if at > local.at && !self.is_registered(owner).await? { ttl } else { ttl.max(c.ttl) };
                self.backup_expire_in(owner, lookup, ttl).await?;
                self.bk_set_at(owner, at, ttl).await?;
                Ok(false)
            }
            // Apagada aqui ao mesmo tempo ou depois.
            None if at != 0 && local.at == at => Ok(false),
            _ => Ok(true),
        }
    }

    /// Apagada noutro relay em `at`.
    pub async fn replica_delete(&self, owner: &str, at: u64) -> Result<(), StoreError> {
        if self.backup_state(owner).await?.at > at {
            return Ok(());
        }
        // A marca primeiro: uma copia mais velha que chegue entretanto ja nao entra.
        self.bk_set_at(owner, at, BACKUP_TTL_SECONDS).await?;
        self.delete_backup_files(owner).await
    }

    // ----- Fila de cada par -----

    /// A copia desta conta tem de ser confirmada em `par` (uma so vez na fila).
    pub async fn bk_sync_add(&self, par: &str, owner: &str) -> Result<(), StoreError> {
        let (lista, id) = (contas::lista_do_par(par), Id::de(owner));
        self.disco.contas.escrever(move |c| Ok(contas::lista_por(c, &lista, &id)?)).await
    }

    pub async fn bk_sync_take(&self, par: &str) -> Result<Option<String>, StoreError> {
        let lista = contas::lista_do_par(par);
        self.disco
            .contas
            .escrever(move |c| {
                let Some(id) = contas::lista_ver(c, &lista, 1)?.pop() else { return Ok(None) };
                contas::lista_tirar(c, &lista, &id)?;
                Ok(Some(id.texto()))
            })
            .await
    }

    pub async fn bk_sync_len(&self, par: &str) -> Result<usize, StoreError> {
        let lista = contas::lista_do_par(par);
        self.disco.contas.ler(move |c| Ok(contas::lista_contar(c, &lista)?)).await
    }

    /// Contas com copia num ficheiro cujo nome comeca por `prefixo` (dois hex).
    pub async fn backup_owners(&self, prefixo: u8) -> Result<Vec<String>, StoreError> {
        let Some(backups) = &self.backups else { return Ok(Vec::new()) };
        let lookups = backups.list(prefixo).await?;
        self.disco
            .contas
            .ler(move |c| {
                let mut out = Vec::with_capacity(lookups.len());
                for lookup in lookups {
                    out.extend(contas::copia(c, &Id::de(&lookup), agora())?.and_then(|k| k.dona).map(|d| d.texto()));
                }
                Ok(out)
            })
            .await
    }

    // ----- Contas que voltam ao relay delas -----

    /// A conta afinal e do relay `casa`: guarda isso e poe as mensagens dela por encaminhar.
    pub async fn fed_marcar_movida(&self, user_id: &str, casa: &str) -> Result<(), StoreError> {
        let (id, casa) = (Id::de(user_id), casa.to_string());
        self.disco
            .contas
            .escrever(move |c| {
                contas::guardar(c, &id, Dado::Movida, &casa, dia_daqui_a(crate::store::BUNDLE_TTL_SECONDS as i64))?;
                Ok(contas::lista_por(c, contas::ENCAMINHAR, &id)?)
            })
            .await
    }

    pub async fn fed_movida(&self, user_id: &str) -> Result<Option<String>, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.ler(move |c| Ok(contas::ver(c, &id, Dado::Movida, agora())?)).await
    }

    pub async fn fed_por_encaminhar(&self, max: usize) -> Result<Vec<String>, StoreError> {
        self.lista(contas::ENCAMINHAR, max).await
    }

    pub async fn fed_encaminhada(&self, user_id: &str) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.escrever(move |c| Ok(contas::lista_tirar(c, contas::ENCAMINHAR, &id)?)).await
    }
}
