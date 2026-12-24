//! Ordens do operador que valem noutro relay (24/12/2026, ver `qt_core::order`).
//!
//! O operador fala com um relay; as contas, os premium e o bloqueio podem estar noutro. A ordem
//! vem assinada do PC dele e passa de relay para relay tal e qual: cada um confirma-a com o seu
//! `/etc/qt/operator.pub`, tambem a que vem de um par. Um relay sem essa chave recusa todas.
//!
//! Uma ordem repetida, ou mais antiga do que a ultima, e recusada. Chaves:
//!   {p}:ordem:ban:{conta}       hora da ultima ordem de banir ou desbanir
//!   {p}:ordem:premium:{conta}   hora da ultima ordem de premium
//!   {p}:premium_enforce_ordem   a ultima ordem de bloqueio premium, assinada (trocada ao ligar)

use crate::federation::{Federacao, Onde, Resposta};
use crate::protocol::{is_valid_user_id, OrderFailure, PremiumEntry, ServerMessage, SignedOrder, UserId};
use crate::store::{now_ms, Store, StoreError};
use qt_core::order::{Order, OrderKind};
use redis::AsyncCommands;

pub const SEM_OPERADOR: &str = "este relay nao tem a chave do operador";
pub const INVALIDA: &str = "ordem sem assinatura valida do operador";
pub const FORA_DE_PRAZO: &str = "ordem fora de prazo: confirma a hora do computador";
pub const REPETIDA: &str = "ordem repetida, ou mais antiga do que a ultima";
/// Pedido de um par num formato antigo, sem a assinatura do operador.
pub const SEM_ASSINATURA: &str = "falta a assinatura do operador";
/// O par ainda nao sabe ler ordens assinadas (relay por atualizar).
pub const PAR_ANTIGO: &str = "ainda nao conhece ordens assinadas: falta atualizar esse relay";
pub const SEM_RESPOSTA: &str = "sem resposta";
/// Pedido antigo (sem ordem assinada) para uma conta que esta noutro relay.
pub const FERRAMENTA_ANTIGA: &str = "a conta esta noutro relay: atualiza a ferramenta do operador";

/// Quanto dura a hora da ultima ordem de cada conta. Muito mais do que o prazo de uma ordem.
const MARCA_TTL: i64 = 3600;

/// O que ficou feito neste relay.
#[derive(Debug)]
pub enum Feita {
    Feito,
    Banidas(Vec<UserId>),
    Premium(Vec<PremiumEntry>),
}

fn bytes<const N: usize>(hex: &str) -> Option<[u8; N]> {
    if hex.len() != 2 * N || !hex.is_ascii() {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(out)
}

/// A assinatura (hex) de uma prova do dono da conta ou de uma ordem.
pub(crate) fn assinatura(hex: &str) -> Option<[u8; 64]> {
    bytes(hex)
}

pub(crate) fn conta(id: &str) -> Option<[u8; 32]> {
    bytes(id)
}

/// Confirma a ordem com a chave do operador deste relay. Nao ve o prazo.
fn abrir(operador: Option<&str>, o: &SignedOrder) -> Result<Order, &'static str> {
    let chave: [u8; 32] = operador.and_then(|k| bytes(&k.trim().to_ascii_lowercase())).ok_or(SEM_OPERADOR)?;
    let kind = OrderKind::from_u8(o.kind).ok_or(INVALIDA)?;
    let account = match kind.has_account() {
        true if is_valid_user_id(&o.user_id) => conta(&o.user_id).ok_or(INVALIDA)?,
        false if o.user_id.is_empty() => [0u8; 32],
        _ => return Err(INVALIDA),
    };
    let ordem = Order { kind, account, value: o.value, at_ms: o.at_ms };
    let sig = assinatura(&o.sig).ok_or(INVALIDA)?;
    if !ordem.verify(&chave, &sig) {
        return Err(INVALIDA);
    }
    Ok(ordem)
}

/// Confirma a ordem e o prazo dela.
pub fn confirmar(operador: Option<&str>, o: &SignedOrder) -> Result<Order, &'static str> {
    let ordem = abrir(operador, o)?;
    if !ordem.fresh(now_ms()) {
        return Err(FORA_DE_PRAZO);
    }
    Ok(ordem)
}

/// Grupo das ordens que contam juntas para a mesma conta.
fn grupo(kind: OrderKind) -> Option<&'static str> {
    match kind {
        OrderKind::Ban | OrderKind::Unban => Some("ban"),
        OrderKind::Premium => Some("premium"),
        _ => None,
    }
}

fn interno(e: StoreError) -> String {
    eprintln!("ordem do operador: {e}");
    "erro interno".into()
}

impl Store {
    fn ordem_key(&self, grupo: &str, user_id: &str) -> String {
        format!("{}:ordem:{grupo}:{user_id}", self.key_prefix)
    }

    /// Falso se ja houve uma ordem igual ou mais recente. Chamar com `Store::ordens` fechado.
    async fn ordem_marcar(&self, grupo: &str, user_id: &str, at: u64) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        let key = self.ordem_key(grupo, user_id);
        let ultima: Option<u64> = conn.get(&key).await?;
        if ultima.is_some_and(|u| at <= u) {
            return Ok(false);
        }
        redis::pipe().set(&key, at).ignore().expire(&key, MARCA_TTL).ignore().query_async::<_, ()>(&mut conn).await?;
        Ok(true)
    }

    fn enforce_ordem_key(&self) -> String {
        format!("{}:premium_enforce_ordem", self.key_prefix)
    }

    /// A ultima ordem assinada do bloqueio premium.
    pub async fn premium_enforce_order(&self) -> Result<Option<SignedOrder>, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<String> = conn.get(self.enforce_ordem_key()).await?;
        Ok(v.and_then(|s| serde_json::from_str(&s).ok()))
    }

    /// Fica com esta ordem do bloqueio, se for mais recente do que a decisao que ca esta.
    async fn enforce_cumprir(&self, o: &SignedOrder) -> Result<bool, StoreError> {
        if o.at_ms <= self.premium_enforce_state().await?.1 {
            return Ok(false);
        }
        self.set_premium_enforced_at(o.value == 1, o.at_ms).await?;
        let mut conn = self.connection().await?;
        conn.set::<_, _, ()>(self.enforce_ordem_key(), serde_json::to_string(o).unwrap_or_default()).await?;
        Ok(true)
    }
}

/// Bane neste relay: a conta, a copia dela e as ligacoes abertas.
async fn banir(store: &Store, fed: Option<&Federacao>, id: &str) -> Result<(), StoreError> {
    store.ban(id).await?;
    let _ = store.expire_backup_of_banned(id).await;
    if let Some(fed) = fed {
        fed.copia_mudou(id).await;
    }
    crate::limits::UserSlot::close_all(id);
    crate::stats::inc(&crate::stats::STATS.bans);
    Ok(())
}

/// Cumpre neste relay uma ordem ja confirmada. O erro e o motivo, para quem a mandou.
pub async fn cumprir(store: &Store, fed: Option<&Federacao>, o: &SignedOrder, ordem: &Order) -> Result<Feita, String> {
    // Uma de cada vez: a mais recente e a ultima a ser cumprida.
    let _vez = store.ordens.lock().await;
    let id = o.user_id.as_str();
    if let Some(g) = grupo(ordem.kind) {
        if !store.ordem_marcar(g, id, ordem.at_ms).await.map_err(interno)? {
            return Err(REPETIDA.into());
        }
    }
    match ordem.kind {
        OrderKind::Ban => banir(store, fed, id).await.map_err(interno)?,
        OrderKind::Unban => store.unban(id).await.map_err(interno)?,
        OrderKind::Premium => store.set_premium(id, ordem.value).await.map_err(interno)?,
        OrderKind::PremiumEnforce if ordem.value <= 1 => {
            if !store.enforce_cumprir(o).await.map_err(interno)? {
                return Err(REPETIDA.into());
            }
        }
        OrderKind::PremiumEnforce => return Err(INVALIDA.into()),
        OrderKind::ListBans => return store.list_bans().await.map(Feita::Banidas).map_err(interno),
        OrderKind::ListPremium => return store.list_premium().await.map(Feita::Premium).map_err(interno),
    }
    Ok(Feita::Feito)
}

/// Pedido direto do operador a este relay, sem ordem assinada: vale aqui. Conta como uma ordem
/// dada agora, para uma mais antiga nao a desfazer.
pub async fn direta(store: &Store, fed: Option<&Federacao>, kind: OrderKind, id: &str, value: u64) -> Result<(), StoreError> {
    let _vez = store.ordens.lock().await;
    if let Some(g) = grupo(kind) {
        store.ordem_marcar(g, id, now_ms()).await?;
    }
    match kind {
        OrderKind::Ban => banir(store, fed, id).await,
        OrderKind::Unban => store.unban(id).await,
        OrderKind::Premium => store.set_premium(id, value).await,
        OrderKind::PremiumEnforce => store.set_premium_enforced_at(value == 1, now_ms()).await,
        OrderKind::ListBans | OrderKind::ListPremium => Ok(()),
    }
}

/// Ordem do bloqueio premium vinda de um par ao ligar: sem limite de idade, mas confirmada e
/// nunca com hora no futuro. Verdadeiro: era mais recente e ficou.
pub async fn acertar_bloqueio(store: &Store, operador: Option<&str>, o: &SignedOrder) -> Result<bool, String> {
    let ordem = abrir(operador, o)?;
    if ordem.kind != OrderKind::PremiumEnforce || ordem.value > 1 {
        return Err(INVALIDA.into());
    }
    if ordem.at_ms > now_ms() + qt_core::order::MAX_AGE_MS {
        return Err(FORA_DE_PRAZO.into());
    }
    let _vez = store.ordens.lock().await;
    store.enforce_cumprir(o).await.map_err(interno)
}

/// Ordem recebida do operador: cumpre-a aqui e passa-a aos relays a que diz respeito.
pub async fn do_operador(store: &Store, fed: Option<&Federacao>, operador: Option<&str>, o: SignedOrder) -> ServerMessage {
    let erro = |motivo: &str| ServerMessage::Error { reason: motivo.to_string() };
    let ordem = match confirmar(operador, &o) {
        Ok(ordem) => ordem,
        Err(m) => return erro(m),
    };
    let id = o.user_id.as_str();
    if ordem.kind == OrderKind::Ban && operador == Some(id) {
        return erro("user_id invalido");
    }
    // Uma conta so num relay: a ordem vai para o dela. Sem certezas (um relay em baixo), fica
    // aqui e tenta-se em todos: o operador sabe quais faltam.
    let mut todos = true;
    if let (Some(fed), OrderKind::Ban | OrderKind::Premium) = (fed, ordem.kind) {
        let aqui = match store.is_registered(id).await {
            Ok(r) => r,
            Err(e) => return erro(&interno(e)),
        };
        // Pergunta sempre aos pares: o que se sabia da conta pode ter mudado ha pouco.
        fed.esquecer(id);
        match if aqui { Onde::Aqui } else { fed.onde_esta(id).await } {
            Onde::Par(nome) => {
                let r = fed.passar_ordem(&nome, &o).await;
                fed.esquecer(id);
                return match r {
                    Ok(_) => ServerMessage::AdminDone { result: Box::new(ServerMessage::Ack), failed: Vec::new() },
                    Err(m) => erro(&format!("a conta esta no relay {nome}, que nao cumpriu a ordem: {m}")),
                };
            }
            Onde::Incerto => {}
            _ => todos = false,
        }
    }
    let feita = match cumprir(store, fed, &o, &ordem).await {
        Ok(f) => f,
        Err(m) => return erro(&m),
    };
    let respostas = match fed {
        Some(fed) if todos => fed.passar_ordem_a_todos(&o).await,
        _ => Vec::new(),
    };
    let mut failed = Vec::new();
    let (mut banidas, mut premium, mut confirmados) = (Vec::new(), Vec::new(), 0);
    for (relay, r) in respostas {
        match r {
            Ok(r) => {
                confirmados += 1;
                match r {
                    Resposta::ListaBanidas { ids } => banidas.extend(ids.into_iter().filter(|i| is_valid_user_id(i))),
                    Resposta::ListaPremium { entries } => {
                        premium.extend(entries.into_iter().filter(|e| is_valid_user_id(&e.user_id)))
                    }
                    _ => {}
                }
            }
            Err(reason) => failed.push(OrderFailure { relay, reason }),
        }
    }
    let result = match feita {
        Feita::Banidas(mut ids) => {
            ids.extend(banidas);
            ids.sort();
            ids.dedup();
            ServerMessage::Bans { user_ids: ids }
        }
        Feita::Premium(mut entries) => {
            entries.extend(premium);
            entries.sort_by(|a, b| a.user_id.cmp(&b.user_id));
            entries.dedup_by(|a, b| a.user_id == b.user_id);
            ServerMessage::PremiumList { entries }
        }
        Feita::Feito if ordem.kind == OrderKind::PremiumEnforce => ServerMessage::PremiumEnforce {
            on: ordem.value == 1,
            pares: fed.map_or(0, |f| f.pares().len()) as u32,
            confirmados,
        },
        Feita::Feito => ServerMessage::Ack,
    };
    ServerMessage::AdminDone { result: Box::new(result), failed }
}
