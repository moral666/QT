//! Estado do servidor/relay, agora persistido em REDIS de verdade (em vez
//! de HashMap em memória) - sobrevive a reinícios do processo, e as filas
//! de mensagens têm TTL automático (o Redis apaga-as sozinho se ninguém as
//! for buscar dentro do prazo, evitando acumulação indefinida de contas
//! abandonadas).
//!
//! Continua "cego" quanto ao conteúdo: os bundles e os `sealed_from`/
//! `ciphertext` são guardados como bytes opacos, exatamente como recebidos.
//!
//! Formato de cada entrada da fila: ver `encode_entry` (id + sealed_from + ciphertext).
//! Escolhido deliberadamente sem serde/JSON para evitar overhead e
//! dependências extra - é só concatenação de bytes com um prefixo de tamanho.

use crate::limits::Diario;
use crate::protocol::UserId;
use redis::AsyncCommands;
use thiserror::Error;

/// Limite de mensagens em fila por utilizador - mitigação simples de DoS
/// (encher a fila de alguém offline com lixo).
const MAX_QUEUED_MESSAGES_PER_USER: usize = 1000;

/// TTL da fila de um utilizador: 30 dias sem ser levantada, o Redis apaga-a
/// sozinha. Consistente com a política de retenção descrita em
/// docs/protocol-spec.md.
pub const QUEUE_TTL_SECONDS: i64 = 60 * 60 * 24 * 30;

/// TTL do bundle de pre-keys: as apps voltam a publica-lo sempre que abrem
/// (arranque ou desbloqueio), por isso so expira para quem nao abre a app ha 90 dias (ou a
/// desinstalou sem apagar a conta). Antes nao expirava nunca.
pub const BUNDLE_TTL_SECONDS: u64 = 60 * 60 * 24 * 90;

/// TTL do token de notificacoes (FCM): como o bundle, renovado sempre que a app abre.
pub const PUSH_TTL_SECONDS: u64 = BUNDLE_TTL_SECONDS;

/// Quanto tempo o relay se lembra de que uma conta foi apagada (para recusar
/// mensagens para ela, em vez de as guardar 30 dias sem ninguem as ir buscar).
/// So guarda o `user_id` (a chave publica), nada mais, e so de contas que existiram aqui.
pub const DELETED_TTL_SECONDS: u64 = 60 * 60 * 24 * 30;

/// Denuncias (cifradas para o operador): apagadas sozinhas ao fim de 30 dias.
pub const REPORT_TTL_SECONDS: u64 = 60 * 60 * 24 * 30;
/// Denuncias por conta e por dia (contra quem quer encher o relay de denuncias).
pub const MAX_REPORTS_PER_DAY: u64 = 10;
/// Denuncias guardadas ao mesmo tempo, no maximo (o operador apaga as tratadas).
pub const MAX_REPORTS_STORED: usize = 5_000;

/// Comunidade (0.9.52): a lista (indice e fotos) fica 8 dias: a atualizacao e semanal e um dia
/// de folga evita que a lista desapareca se a atualizacao se atrasar umas horas.
pub const COMMUNITY_TTL_SECONDS: u64 = 60 * 60 * 24 * 8;
/// Envios da Comunidade (fotos seladas para o operador): 30 dias, como as denuncias.
pub const COMMUNITY_SUB_TTL_SECONDS: u64 = 60 * 60 * 24 * 30;
/// Envios por conta e por dia (a app envia so quando a foto ou a medalha muda).
pub const MAX_COMMUNITY_SUBMITS_PER_DAY: u64 = 3;
/// Envios guardados ao mesmo tempo, no maximo (o operador apaga os tratados).
pub const MAX_COMMUNITY_STORED: usize = 2_000;

/// Ids das mensagens reservados de uma vez (`INCRBY seq`): um pedido ao Redis por cada
/// `ID_BLOCK` mensagens em vez de um `INCR` por mensagem. Os ids so tem de ser unicos (as
/// apps so os usam para confirmar); depois de um reinicio fica um buraco, nada mais.
const ID_BLOCK: u64 = 1000;

/// Entradas lidas do Redis por pedido de mensagens: primeiro estas...
const PEEK_FIRST: isize = 16;
/// ...e, se couberem todas na pagina, ate este total (o limite de sempre).
const PEEK_MAX: isize = 100;
/// Ate onde se procura uma mensagem confirmada por uma ligacao que nao a recebeu: a maior pagina
/// que o relay le de uma vez (a dos envios para outro relay; a das apps e mais pequena).
const ACK_WINDOW_BYTES: usize = 60_000;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("erro de ligação/comando Redis: {0}")]
    Redis(#[from] redis::RedisError),
    #[error("fila do destinatário cheia")]
    QueueFull,
    #[error("o destinatário apagou a conta")]
    RecipientDeleted,
    /// Quem envia nao tem bundle no relay (nunca registou, ou expirou ha mais de
    /// 90 dias). Sem isto, chaves descartaveis (sem prova de trabalho) enchiam o Redis.
    #[error("o remetente nao tem conta registada")]
    SenderNotRegistered,
    /// O destinatario nao tem bundle: o ID nunca existiu (ou expirou). Sem isto,
    /// qualquer conta enchia filas de IDs inventados (1000 mensagens cada, 30 dias).
    #[error("destinatário desconhecido")]
    RecipientUnknown,
    /// A conta ja fez `MAX_REPORTS_PER_DAY` denuncias hoje.
    #[error("limite diario de denuncias")]
    ReportLimit,
    /// Ha `MAX_REPORTS_STORED` denuncias por tratar.
    #[error("demasiadas denuncias guardadas")]
    ReportsFull,
    /// A conta ja fez `MAX_COMMUNITY_SUBMITS_PER_DAY` envios da Comunidade hoje.
    #[error("limite diario de envios da comunidade")]
    CommunityLimit,
    /// Ha `MAX_COMMUNITY_STORED` envios por tratar.
    #[error("demasiados envios da comunidade guardados")]
    CommunityFull,
    /// A copia de recuperacao pertence a outra conta.
    #[error("copia de outra conta")]
    BackupNotOwner,
    /// Faltam partes da copia (a ultima chegou antes das outras).
    #[error("copia incompleta")]
    BackupIncomplete,
    /// Falha a ler ou a gravar a copia no disco, ou o indice diz que ha copia e os dados faltam.
    /// Nunca se responde "nao ha copia" nestes casos.
    #[error("copia: erro de disco: {0}")]
    BackupDisk(std::io::Error),
}

/// Marca da idade da conta (`{p}:idade:{conta}`): existe nos primeiros 30 dias. Sem marca, a conta
/// conta como antiga. So da a idade aproximada; nunca sai do relay.
pub const AGE_MARK_SECONDS: i64 = 60 * 60 * 24 * 30;
/// Prazo do bundle de uma conta com menos de 24 horas. Na primeira vez que a app abrir depois
/// disso, passa a `BUNDLE_TTL_SECONDS`.
pub const NEW_BUNDLE_TTL_SECONDS: i64 = 60 * 60 * 24 * 7;
/// One-time prekeys guardadas de uma conta com menos de 24 horas.
pub const NEW_ACCOUNT_OTPKS: usize = 20;
/// Bytes em fila por destinatario.
pub const MAX_QUEUED_BYTES_PER_USER: i64 = 2 * 1024 * 1024;
/// Parte da fila (em mensagens e em bytes, de 100) ao dispor de contas com menos de 7 dias.
const NEW_SENDER_QUEUE_PCT: i64 = 80;
/// Prazo da fila de uma conta que nunca confirmou nenhuma mensagem.
const NEVER_READ_QUEUE_TTL_SECONDS: i64 = 60 * 60 * 24 * 7;
/// Vagas das denuncias e dos envios da Comunidade so para contas com mais de 30 dias.
const RESERVED_REPORTS: usize = 2_000;
const RESERVED_COMMUNITY: usize = 500;
/// A copia de uma conta banida fica este tempo, para o caso de o banimento ser levantado.
pub const BANNED_BACKUP_TTL_SECONDS: i64 = 60 * 60 * 24 * 30;

/// Copia de recuperacao: 90 dias, renovados quando a app abre (`renew_backup`).
pub const BACKUP_TTL_SECONDS: i64 = 60 * 60 * 24 * 90;
/// Partes de uma copia a meio do envio: 1 hora.
const BACKUP_STAGE_TTL_SECONDS: i64 = 60 * 60;

pub(crate) fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// O bundle novo vem de outra instalacao da app? O mesmo telemovel, ao trocar a signed
/// pre-key, sobe-lhe o numero; um telemovel novo recomeca a contagem.
fn outra_instalacao(anterior: &[u8], novo: &[u8]) -> bool {
    use qt_core::identity::parse_bundle_v4;
    match (parse_bundle_v4(anterior), parse_bundle_v4(novo)) {
        (Ok(a), Ok(n)) => n.signed_pre_key != a.signed_pre_key && n.signed_pre_key_id <= a.signed_pre_key_id,
        _ => false,
    }
}

pub struct Store {
    client: redis::Client,
    /// Uma unica ligacao ao Redis, partilhada por todos os pedidos (os clones
    /// sao baratos e multiplexam na mesma ligacao). Criada no primeiro pedido;
    /// se o Redis reiniciar, volta a ligar sozinha.
    shared: tokio::sync::OnceCell<redis::aio::ConnectionManager>,
    /// Prefixo de namespace para as chaves Redis - permite que múltiplas
    /// instâncias (ex.: testes em paralelo) partilhem o mesmo servidor
    /// Redis sem colidirem entre si.
    pub(crate) key_prefix: String,
    /// Anexos no disco (ver `blobs.rs`); `None` = desativados.
    pub(crate) blobs: Option<crate::blobs::Blobs>,
    /// Copias de recuperacao no disco (ver `backups.rs`); `None` = ficam no Redis.
    pub(crate) backups: Option<crate::backups::Backups>,
    /// Bloco de ids reservado no Redis: (proximo, fim exclusivo). Ver `ID_BLOCK`.
    ids: tokio::sync::Mutex<(u64, u64)>,
    /// Anexos, denuncias e envios da Comunidade de cada conta hoje (so em memoria).
    pub(crate) diarios: crate::limits::Diarios,
    /// Ordens do operador, uma de cada vez (ver `ordens.rs`).
    pub(crate) ordens: tokio::sync::Mutex<()>,
}

impl Store {
    /// `redis_url` tipicamente `"redis://127.0.0.1:6379"`.
    pub fn new(redis_url: &str) -> Result<Self, StoreError> {
        Self::with_prefix(redis_url, "default")
    }

    pub fn with_prefix(redis_url: &str, key_prefix: &str) -> Result<Self, StoreError> {
        let client = redis::Client::open(redis_url)?;
        Ok(Self {
            client,
            shared: tokio::sync::OnceCell::new(),
            key_prefix: key_prefix.to_string(),
            blobs: None,
            backups: None,
            ids: tokio::sync::Mutex::new((0, 0)),
            diarios: Default::default(),
            ordens: Default::default(),
        })
    }

    /// Ativa os anexos, guardados em `cfg.dir` (criada com permissoes 0700).
    pub fn enable_blobs(&mut self, cfg: crate::blobs::BlobConfig) -> std::io::Result<()> {
        self.blobs = Some(crate::blobs::Blobs::new(cfg)?);
        Ok(())
    }

    pub fn blobs_enabled(&self) -> bool {
        self.blobs.is_some()
    }

    /// Passa a guardar as copias de recuperacao no disco, em `cfg.dir` (ver `backups.rs`).
    pub fn enable_backups(&mut self, cfg: crate::backups::BackupConfig) -> std::io::Result<()> {
        self.backups = Some(crate::backups::Backups::new(cfg)?);
        Ok(())
    }

    pub fn backups_on_disk(&self) -> bool {
        self.backups.is_some()
    }

    /// Antes abria uma ligacao TCP nova ao Redis em CADA pedido; com 10 000
    /// ligacoes a pedir mensagens de 3 em 3 s, reutilizar uma so ligacao baixou
    /// o CPU (relay + Redis) em cerca de 58% (ver docs/performance.md).
    pub(crate) async fn connection(&self) -> Result<redis::aio::ConnectionManager, StoreError> {
        let manager = self
            .shared
            .get_or_try_init(|| redis::aio::ConnectionManager::new(self.client.clone()))
            .await?;
        Ok(manager.clone())
    }

    fn deleted_key(&self, user_id: &str) -> String {
        format!("{}:deleted:{}", self.key_prefix, user_id)
    }

    fn bundle_key(&self, user_id: &str) -> String {
        format!("{}:bundle:{}", self.key_prefix, user_id)
    }

    /// Id novo para uma mensagem: do bloco reservado; so quando o bloco acaba vai ao
    /// Redis (`INCRBY seq ID_BLOCK`). Os ids continuam a crescer: um bloco novo vem
    /// sempre acima dos anteriores, tambem depois de reiniciar.
    async fn next_id(&self, conn: &mut redis::aio::ConnectionManager) -> Result<u64, StoreError> {
        let mut block = self.ids.lock().await;
        if block.0 >= block.1 {
            let top: u64 = conn.incr(format!("{}:seq", self.key_prefix), ID_BLOCK).await?;
            *block = (top + 1 - ID_BLOCK, top + 1);
        }
        let id = block.0;
        block.0 += 1;
        Ok(id)
    }

    fn age_key(&self, user_id: &str) -> String {
        format!("{}:idade:{}", self.key_prefix, user_id)
    }

    /// Conta que ainda nao confirmou nenhuma mensagem (a fila dela dura menos).
    fn never_read_key(&self, user_id: &str) -> String {
        format!("{}:nunca:{}", self.key_prefix, user_id)
    }

    fn queue_bytes_key(&self, user_id: &str) -> String {
        format!("{}:qbytes:{}", self.key_prefix, user_id)
    }

    /// Estado da conta ao autenticar, num so pedido: banida? registada (tem bundle)? criada
    /// quando (ms; 0 = conta antiga)? `EXISTS` em vez de `GET`: nao le o bundle (~1,4 KB) so para
    /// saber se existe.
    pub async fn auth_state(&self, user_id: &str) -> Result<(bool, bool, u64), StoreError> {
        let mut conn = self.connection().await?;
        let (ban, registered, age_ttl): (Option<Vec<u8>>, bool, i64) = redis::pipe()
            .get(format!("{}:ban:{}", self.key_prefix, user_id))
            .exists(self.bundle_key(user_id))
            .ttl(self.age_key(user_id))
            .query_async(&mut conn)
            .await?;
        let created = if age_ttl > 0 {
            now_ms().saturating_sub((AGE_MARK_SECONDS - age_ttl.min(AGE_MARK_SECONDS)) as u64 * 1000)
        } else {
            0
        };
        Ok((ban.is_some(), registered, created))
    }

    /// A conta confirmou mensagens: a fila dela passa ao prazo normal.
    pub async fn mark_read(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        conn.del::<_, ()>(self.never_read_key(user_id)).await?;
        drop(conn);
        self.renew_bundle(user_id).await
    }

    /// Conta em uso: bundle e one-time prekeys passam ao prazo normal.
    pub async fn renew_bundle(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        redis::pipe()
            .expire(self.bundle_key(user_id), BUNDLE_TTL_SECONDS as i64)
            .ignore()
            .expire(format!("{}:otpk:{}", self.key_prefix, user_id), BUNDLE_TTL_SECONDS as i64)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Memoria do Redis em percentagem de `maxmemory` (0 se nao houver limite). Precisa de `INFO`.
    /// Uma resposta sem a memoria usada e um erro, nunca 0.
    pub async fn redis_memory_pct(&self) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let info: String = redis::cmd("INFO").arg("memory").query_async(&mut conn).await?;
        let value = |name: &str| {
            info.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')?.trim().parse::<u64>().ok())
        };
        match (value("used_memory"), value("maxmemory")) {
            (Some(used), Some(max)) if max > 0 => Ok(used.saturating_mul(100) / max),
            (Some(_), Some(_)) => Ok(0),
            _ => Err(StoreError::Redis((redis::ErrorKind::TypeError, "INFO sem a memoria usada").into())),
        }
    }

    /// Denuncias guardadas.
    pub async fn reports_stored(&self) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.llen(format!("{}:reports", self.key_prefix)).await?)
    }

    /// Registo completo (`RegisterPreKeyBundle`) numa so transacao (MULTI/EXEC): bundle
    /// com TTL, desfaz uma eliminacao anterior, troca as one-time prekeys (se vierem) e le
    /// a ligacao a copia de recuperacao (`bkof`), para a renovar a seguir so se existir.
    /// Devolve o `lookup` da copia, se houver.
    pub async fn register_full(
        &self,
        user_id: &str,
        bundle_bytes: Vec<u8>,
        one_time_pre_keys: Option<&[Vec<u8>]>,
        new_account: NewAccount,
    ) -> Result<Option<String>, StoreError> {
        let mut conn = self.connection().await?;
        let key = self.bundle_key(user_id);
        let young = new_account != NewAccount::No;
        let ttl = if young { NEW_BUNDLE_TTL_SECONDS } else { BUNDLE_TTL_SECONDS as i64 };
        // Telemovel novo (recuperacao) a registar sem lote (a app manda-o uma vez por dia e o
        // registo que o levou pode ter ido a outro relay): as one-time prekeys que ca ficaram
        // sao do telemovel antigo, e quem abrisse uma conversa com elas nao era lido.
        let velhas = match one_time_pre_keys {
            None => {
                let anterior: Option<Vec<u8>> = conn.get(&key).await?;
                anterior.is_some_and(|a| outra_instalacao(&a, &bundle_bytes))
            }
            Some(_) => false,
        };
        let mut pipe = redis::pipe();
        pipe.atomic();
        if velhas {
            pipe.del(format!("{}:otpk:{}", self.key_prefix, user_id)).ignore();
        }
        pipe.set(&key, bundle_bytes).ignore();
        pipe.expire(&key, ttl).ignore();
        pipe.del(self.deleted_key(user_id)).ignore();
        pipe.del(self.fed_movida_key(user_id)).ignore();
        self.registo_agora(&mut pipe, user_id);
        if new_account == NewAccount::Created {
            for k in [self.age_key(user_id), self.never_read_key(user_id)] {
                pipe.set(&k, 1u8).ignore().expire(&k, AGE_MARK_SECONDS).ignore();
            }
        }
        if let Some(keys) = one_time_pre_keys {
            let keys = if young { &keys[..keys.len().min(NEW_ACCOUNT_OTPKS)] } else { keys };
            let otpk = format!("{}:otpk:{}", self.key_prefix, user_id);
            pipe.del(&otpk).ignore();
            if !keys.is_empty() {
                pipe.rpush(&otpk, keys).ignore().expire(&otpk, ttl).ignore();
            }
        }
        pipe.get(format!("{}:bkof:{user_id}", self.key_prefix));
        let (lookup,): (Option<String>,) = pipe.query_async(&mut conn).await?;
        Ok(lookup)
    }

    /// Guarda (ou renova) o bundle, com `BUNDLE_TTL_SECONDS`. Publicar um bundle
    /// tambem desfaz uma eliminacao anterior (a identidade esta viva).
    pub async fn register_bundle(&self, user_id: UserId, bundle_bytes: Vec<u8>) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:bundle:{}", self.key_prefix, user_id);
        // So comandos permitidos pelo ACL do relay (deploy/redis/qt-redis.conf):
        // SET + EXPIRE em vez de SETEX.
        redis::pipe()
            .set(&key, bundle_bytes)
            .ignore()
            .expire(&key, BUNDLE_TTL_SECONDS as i64)
            .ignore()
            .del(self.deleted_key(&user_id))
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Apaga tudo o que o relay guarda deste utilizador: bundle, fila de mensagens, token
    /// de notificacoes (e de quem ele e) e as contagens de hoje. Os anexos em si nao estao
    /// ligados a quem os enviou e apagam-se sozinhos em 24 horas. Fica so a marca de conta
    /// apagada, durante `DELETED_TTL_SECONDS`.
    /// Falso: nao havia nada desta conta neste relay, e nada fica gravado.
    pub async fn delete_account(&self, user_id: &str) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let keys = [
            format!("{p}:bundle:{user_id}"),
            format!("{p}:otpk:{user_id}"),
            format!("{p}:queue:{user_id}"),
            self.queue_bytes_key(user_id),
            self.age_key(user_id),
            self.never_read_key(user_id),
            format!("{p}:push:{user_id}"),
        ];
        let mut check = redis::pipe();
        for k in &keys {
            check.exists(k);
        }
        let found: Vec<bool> = check.query_async(&mut conn).await?;
        self.diarios.esquecer(user_id);
        if !found.contains(&true) {
            return Ok(false);
        }
        self.set_push_token(user_id, None).await?;
        let mut pipe = redis::pipe();
        for k in &keys {
            pipe.del(k).ignore();
        }
        pipe.del(self.regem_key(user_id))
            .ignore()
            .set(self.deleted_key(user_id), 1u8)
            .ignore()
            .expire(self.deleted_key(user_id), DELETED_TTL_SECONDS as i64)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(true)
    }

    /// Chave "de quem e este token" (o token so aparece como SHA-256).
    fn push_owner_key(&self, token: &str) -> String {
        use sha2::{Digest, Sha256};
        let h = Sha256::digest(token.as_bytes());
        let hex: String = h.iter().map(|b| format!("{b:02x}")).collect();
        format!("{}:pushowner:{hex}", self.key_prefix)
    }

    /// Guarda (`Some`) ou apaga (`None`) o token de notificacoes do utilizador.
    ///
    /// Um telemovel so acorda por uma conta (0.9.23): se o mesmo token estava noutra conta
    /// (ex.: "Esqueci-me do codigo" apaga a conta so no telemovel e cria outra), essa conta
    /// deixa de o ter. Antes o telemovel continuava a tocar por chamadas para a conta antiga.
    pub async fn set_push_token(&self, user_id: &str, token: Option<&str>) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let key = format!("{p}:push:{user_id}");
        match token {
            Some(t) => {
                let owner_key = self.push_owner_key(t);
                let mut pipe = redis::pipe();
                let prev: Option<String> = conn.get(&owner_key).await?;
                if let Some(prev) = prev.filter(|u| u != user_id) {
                    // So se essa conta ainda tiver este token (pode ja estar noutro telemovel).
                    let prev_key = format!("{p}:push:{prev}");
                    let cur: Option<String> = conn.get(&prev_key).await?;
                    if cur.as_deref() == Some(t) {
                        pipe.del(&prev_key).ignore();
                    }
                }
                pipe.set(&key, t)
                    .ignore()
                    .expire(&key, PUSH_TTL_SECONDS as i64)
                    .ignore()
                    .set(&owner_key, user_id)
                    .ignore()
                    .expire(&owner_key, PUSH_TTL_SECONDS as i64)
                    .ignore()
                    .query_async::<_, ()>(&mut conn)
                    .await?
            }
            None => {
                let cur: Option<String> = conn.get(&key).await?;
                let mut pipe = redis::pipe();
                if let Some(cur) = cur {
                    let owner_key = self.push_owner_key(&cur);
                    let owner: Option<String> = conn.get(&owner_key).await?;
                    if owner.as_deref() == Some(user_id) {
                        pipe.del(&owner_key).ignore();
                    }
                }
                pipe.del(&key).ignore().query_async::<_, ()>(&mut conn).await?
            }
        }
        Ok(())
    }

    pub async fn get_push_token(&self, user_id: &str) -> Result<Option<String>, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.get(format!("{}:push:{}", self.key_prefix, user_id)).await?)
    }

    /// Substitui as one-time prekeys do utilizador (lista no Redis, com o TTL do bundle).
    pub async fn replace_one_time_prekeys(&self, user_id: &str, keys: &[Vec<u8>]) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:otpk:{}", self.key_prefix, user_id);
        let mut pipe = redis::pipe();
        pipe.atomic().del(&key).ignore();
        if !keys.is_empty() {
            pipe.rpush(&key, keys).ignore().expire(&key, BUNDLE_TTL_SECONDS as i64).ignore();
        }
        pipe.query_async::<_, ()>(&mut conn).await?;
        Ok(())
    }

    /// Tira (e apaga) uma one-time prekey do utilizador, se houver. LPOP e atomico:
    /// dois pedidos ao mesmo tempo nunca recebem a mesma.
    pub async fn pop_one_time_prekey(&self, user_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.lpop(format!("{}:otpk:{}", self.key_prefix, user_id), None).await?)
    }

    /// Quantas one-time prekeys restam (testes e estatisticas).
    pub async fn count_one_time_prekeys(&self, user_id: &str) -> Result<usize, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.llen(format!("{}:otpk:{}", self.key_prefix, user_id)).await?)
    }

    pub async fn get_bundle(&self, user_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:bundle:{}", self.key_prefix, user_id);
        let value: Option<Vec<u8>> = conn.get(key).await?;
        Ok(value)
    }

    /// A conta tem bundle publicado (passou a prova de trabalho e abriu a app nos
    /// ultimos 90 dias)? So estas contas podem escrever no relay alem do registo.
    /// `EXISTS` em vez de ler o bundle (~1,4 KB) so para saber se existe.
    pub async fn is_registered(&self, user_id: &str) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.exists(self.bundle_key(user_id)).await?)
    }

    /// Poe uma mensagem na fila de `to`. So entre contas registadas: `from` (quem
    /// esta autenticado na ligacao) e `to` tem de ter bundle no relay.
    pub async fn enqueue_message(
        &self,
        from: &str,
        to: UserId,
        sealed_from: Vec<u8>,
        ciphertext: Vec<u8>,
    ) -> Result<u64, StoreError> {
        self.enqueue(Sender::Check(from), to, sealed_from, ciphertext).await
    }

    /// Como `enqueue`. `new_sender`: conta com menos de 7 dias, que nao usa a parte final da fila
    /// (fica para quem ja escrevia antes). Nao fica com o conteudo: se a conta nao estiver neste
    /// relay, quem chama ainda o tem para o passar a outro, sem copias.
    pub async fn enqueue_seats(
        &self,
        from: Sender<'_>,
        to: &str,
        sealed_from: &[u8],
        ciphertext: &[u8],
        new_sender: bool,
    ) -> Result<u64, StoreError> {
        self.enqueue_inner(from, to, sealed_from, ciphertext, new_sender).await
    }

    /// Mensagem vinda de outro relay da federacao (`federation.rs`): quem envia esta registado
    /// LA (o outro relay ja verificou e aplicou os limites dele); aqui so o destinatario conta.
    pub async fn enqueue_from_peer(&self, to: UserId, sealed_from: Vec<u8>, ciphertext: Vec<u8>, new_sender: bool) -> Result<u64, StoreError> {
        self.enqueue_inner(Sender::Peer, &to, &sealed_from, &ciphertext, new_sender).await
    }

    /// Poe a mensagem na fila numa so ida ao Redis: as verificacoes (conta apagada,
    /// destinatario e remetente registados, fila cheia) vao no MESMO pedido que a escrita
    /// (RPUSH + EXPIRE), e se alguma falhar a entrada e retirada a seguir (LREM). Antes eram
    /// dois pedidos seguidos (verificar, depois escrever) e um `INCR` por mensagem.
    ///
    /// Escrever antes de verificar e seguro: uma conta apagada ou desconhecida nao tem
    /// ninguem a ler a fila, e numa fila cheia a entrada fica depois da posicao 1000, onde a
    /// entrega (que le no maximo 100) nao chega. Se a fila nao existia, o LREM deixa-a vazia e
    /// o Redis apaga-a: nao fica nada. Se ja existia (bundle expirado, conta levada para outro
    /// relay pela federacao, fila cheia), o desfazer repoe o prazo que ela tinha (`TTL` lido no
    /// mesmo pedido), para uma recusa nunca prolongar a vida de uma fila velha.
    /// So comandos do ACL do relay: LLEN, EXISTS, TTL, RPUSH, EXPIRE, LREM.
    pub async fn enqueue(
        &self,
        from: Sender<'_>,
        to: UserId,
        sealed_from: Vec<u8>,
        ciphertext: Vec<u8>,
    ) -> Result<u64, StoreError> {
        self.enqueue_inner(from, &to, &sealed_from, &ciphertext, false).await
    }

    async fn enqueue_inner(
        &self,
        from: Sender<'_>,
        to: &str,
        sealed_from: &[u8],
        ciphertext: &[u8],
        new_sender: bool,
    ) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:queue:{}", self.key_prefix, to);
        let id = self.next_id(&mut conn).await?;
        let entry = encode_entry(id, sealed_from, ciphertext);
        let bytes_key = self.queue_bytes_key(to);
        let entry_len = entry.len() as i64;
        let (max_msgs, max_bytes) = if new_sender {
            (MAX_QUEUED_MESSAGES_PER_USER as i64 * NEW_SENDER_QUEUE_PCT / 100, MAX_QUEUED_BYTES_PER_USER * NEW_SENDER_QUEUE_PCT / 100)
        } else {
            (MAX_QUEUED_MESSAGES_PER_USER as i64, MAX_QUEUED_BYTES_PER_USER)
        };

        let mut pipe = redis::pipe();
        pipe.llen(&key).exists(self.deleted_key(to)).exists(self.bundle_key(to)).ttl(&key);
        if let Sender::Check(f) = from {
            pipe.exists(self.bundle_key(f));
        }
        pipe.rpush(&key, &entry).expire(&key, QUEUE_TTL_SECONDS).ignore();
        pipe.incr(&bytes_key, entry_len).expire(&bytes_key, QUEUE_TTL_SECONDS).ignore();
        pipe.exists(self.never_read_key(to));
        let v: Vec<redis::Value> = pipe.query_async(&mut conn).await?;
        let at = |i: usize| v.get(i).ok_or_else(|| redis::RedisError::from((redis::ErrorKind::TypeError, "resposta curta")));
        let len_before: usize = redis::from_redis_value(at(0)?)?;
        let deleted: bool = redis::from_redis_value(at(1)?)?;
        let to_registered: bool = redis::from_redis_value(at(2)?)?;
        let ttl_before: i64 = redis::from_redis_value(at(3)?)?;
        let (from_registered, tail): (Option<bool>, usize) = match from {
            Sender::Check(_) => (Some(redis::from_redis_value(at(4)?)?), 5),
            _ => (None, 4),
        };
        let len_after: usize = redis::from_redis_value(at(tail)?)?;
        let bytes_after: i64 = redis::from_redis_value(at(tail + 1)?)?;
        let never_read: bool = redis::from_redis_value(at(tail + 2)?)?;

        // Por esta ordem: "apagou a conta" continua a ser a resposta para quem apagou
        // (a app mostra um aviso), mesmo que o bundle ja nao exista.
        let refused = if deleted {
            Some(StoreError::RecipientDeleted)
        } else if from_registered == Some(false) {
            Some(StoreError::SenderNotRegistered)
        } else if !to_registered {
            Some(StoreError::RecipientUnknown)
        } else if len_before as i64 >= max_msgs || (len_before > 0 && bytes_after > max_bytes) {
            Some(StoreError::QueueFull)
        } else {
            None
        };
        if let Some(e) = refused {
            let mut undo = redis::pipe();
            undo.lrem(&key, 1, &entry).ignore();
            // Nada deste pedido fica no Redis, nem o contador de uma fila que nao existe.
            if bytes_after <= entry_len {
                undo.del(&bytes_key).ignore();
            } else {
                undo.decr(&bytes_key, entry_len).ignore();
            }
            if len_after > 1 && ttl_before > 0 {
                undo.expire(&key, ttl_before).ignore();
            }
            undo.query_async::<_, ()>(&mut conn).await?;
            return Err(e);
        }
        // Fila vazia: o contador recomeca aqui (uma fila que expirou nao o acertou).
        // Conta que nunca confirmou nada: a fila dura menos.
        if (len_before == 0 && bytes_after != entry_len) || never_read {
            let mut fix = redis::pipe();
            if len_before == 0 && bytes_after != entry_len {
                fix.set(&bytes_key, entry_len).ignore().expire(&bytes_key, QUEUE_TTL_SECONDS).ignore();
            }
            if never_read {
                fix.expire(&key, NEVER_READ_QUEUE_TTL_SECONDS).ignore();
                fix.expire(&bytes_key, NEVER_READ_QUEUE_TTL_SECONDS).ignore();
            }
            fix.query_async::<_, ()>(&mut conn).await?;
        }
        // O id (interno da fila) serve so para confirmar e para medir o tempo de entrega
        // (latency.rs).
        Ok(id)
    }

    /// Devolve (SEM apagar) as proximas mensagens da fila, ate `max_bytes`
    /// estimados de payload (para caber num frame Noise). Entradas corrompidas
    /// sao descartadas em vez de provocarem panic.
    pub async fn peek_messages(
        &self,
        user_id: &str,
        max_bytes: usize,
    ) -> Result<Vec<QueuedMessage>, StoreError> {
        Ok(self.peek_messages_raw(user_id, max_bytes).await?.into_iter().map(|(m, _)| m).collect())
    }

    /// Como `peek_messages`, com cada entrada tambem em bruto (como esta no Redis): a
    /// ligacao guarda-as para a confirmacao apagar sem voltar a ler a fila (`ack_known`).
    pub async fn peek_messages_raw(
        &self,
        user_id: &str,
        max_bytes: usize,
    ) -> Result<Vec<(QueuedMessage, Vec<u8>)>, StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:queue:{}", self.key_prefix, user_id);
        let mut out = Vec::new();
        let mut budget = 0usize;
        // Primeiro so as 16 primeiras entradas: com mensagens grandes, so 1 a 3 cabem
        // numa pagina e ler 100 do Redis era desperdicio. So se couberem todas e que
        // le as seguintes (ate 100, como antes).
        let mut from = 0isize;
        for to in [PEEK_FIRST - 1, PEEK_MAX - 1] {
            let raw_entries: Vec<Vec<u8>> = conn.lrange(&key, from, to).await?;
            let got = raw_entries.len();
            for raw in raw_entries {
                match decode_entry(&raw) {
                    Some(m) => {
                        // JSON serializa cada byte como ate 4 caracteres.
                        let est = (m.sealed_from.len() + m.ciphertext.len()) * 4 + 64;
                        if !out.is_empty() && budget + est > max_bytes {
                            return Ok(out);
                        }
                        budget += est;
                        out.push((m, raw));
                    }
                    None => {
                        conn.lrem::<_, _, ()>(&key, 1, raw).await?;
                    }
                }
            }
            if got < (to - from + 1) as usize {
                break; // nao ha mais entradas
            }
            from = to + 1;
        }
        Ok(out)
    }

    /// Apaga da fila as mensagens confirmadas (por id).
    ///
    /// O cliente confirma o que acabou de ler, que esta no INICIO da fila: le so
    /// essas entradas (antes lia a fila inteira a cada confirmacao, o que ficava
    /// mais lento quanto maior a fila) e apaga-as todas num so pedido ao Redis.
    /// So se alguma nao estiver logo no inicio e que procura no que cabe numa pagina
    /// (`ACK_WINDOW_BYTES`), e nunca na fila inteira: o que ja foi entregue esta sempre ai,
    /// porque a fila so perde mensagens do inicio. Um id desconhecido e ignorado.
    /// LREM apaga a entrada exata: duas confirmacoes ao mesmo tempo (ex.: uma
    /// ligacao antiga e a nova) nunca apagam mensagens por confirmar.
    pub async fn ack_messages(&self, user_id: &str, ids: &[u64]) -> Result<usize, StoreError> {
        Ok(self.ack_messages_ids(user_id, ids).await?.len())
    }

    /// Confirmacao com as entradas que esta ligacao acabou de entregar (`known`, de
    /// `peek_messages_raw`): LREM pelo valor exato, num so pedido, sem ler a fila antes.
    /// Os ids que nao estiverem em `known` seguem o caminho de sempre (`ack_messages_ids`).
    /// As entradas confirmadas saem de `known`. Como no LREM de sempre, duas ligacoes da
    /// mesma conta a confirmar o mesmo id so o tiram uma vez.
    pub async fn ack_known(
        &self,
        user_id: &str,
        ids: &[u64],
        known: &mut Vec<(u64, Vec<u8>)>,
    ) -> Result<Vec<u64>, StoreError> {
        let mut seen = std::collections::HashSet::new();
        let (mut cached, mut rest) = (Vec::new(), Vec::new());
        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            match known.iter().position(|(k, _)| *k == id) {
                Some(i) => cached.push(known.swap_remove(i)),
                None => rest.push(id),
            }
        }
        if known.is_empty() {
            *known = Vec::new();
        }
        let mut out = Vec::new();
        if !cached.is_empty() {
            let mut conn = self.connection().await?;
            let key = format!("{}:queue:{}", self.key_prefix, user_id);
            let mut pipe = redis::pipe();
            for (_, raw) in &cached {
                pipe.lrem(&key, 1, raw);
            }
            let total: i64 = cached.iter().map(|(_, raw)| raw.len() as i64).sum();
            let bytes_key = self.queue_bytes_key(user_id);
            pipe.decr(&bytes_key, total).ignore().expire(&bytes_key, QUEUE_TTL_SECONDS).ignore();
            let removed: Vec<usize> = pipe.query_async(&mut conn).await?;
            out.extend(cached.iter().zip(removed).filter(|(_, n)| *n > 0).map(|((id, _), _)| *id));
        }
        if !rest.is_empty() {
            out.extend(self.ack_messages_ids(user_id, &rest).await?);
        }
        Ok(out)
    }


    /// Como `ack_messages`, mas devolve os ids que sairam mesmo da fila (para a
    /// medicao do tempo de entrega nao contar ids repetidos ou alheios).
    pub async fn ack_messages_ids(&self, user_id: &str, ids: &[u64]) -> Result<Vec<u64>, StoreError> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.connection().await?;
        let key = format!("{}:queue:{}", self.key_prefix, user_id);
        let mut wanted: std::collections::HashSet<u64> = ids.iter().copied().collect();
        let mut pipe = redis::pipe();
        let mut pending = 0usize;
        let mut freed = 0i64;
        let mut order: Vec<u64> = Vec::new();
        let first = wanted.len();
        let head: Vec<Vec<u8>> = conn.lrange(&key, 0, first as isize - 1).await?;
        let scanned = head.len();
        for raw in head {
            if let Some(m) = decode_entry(&raw) {
                if wanted.remove(&m.id) {
                    freed += raw.len() as i64;
                    pipe.lrem(&key, 1, raw);
                    pending += 1;
                    order.push(m.id);
                }
            }
        }
        // A fila tem mais entradas para la das que lemos: procura as que faltam, so ate onde uma
        // entrega chega.
        if !wanted.is_empty() && scanned == first {
            for (m, raw) in self.peek_messages_raw(user_id, ACK_WINDOW_BYTES).await? {
                if wanted.remove(&m.id) {
                    freed += raw.len() as i64;
                    pipe.lrem(&key, 1, raw);
                    pending += 1;
                    order.push(m.id);
                }
            }
        }
        if pending == 0 {
            return Ok(Vec::new());
        }
        let bytes_key = self.queue_bytes_key(user_id);
        pipe.decr(&bytes_key, freed).ignore().expire(&bytes_key, QUEUE_TTL_SECONDS).ignore();
        let removed: Vec<usize> = pipe.query_async(&mut conn).await?;
        Ok(order.into_iter().zip(removed).filter(|(_, n)| *n > 0).map(|(id, _)| id).collect())
    }
}

// ------------------------------------------------------------ comunidade (0.9.52)
//
// Chaves (so comandos que o ACL do relay ja permitia):
//   {p}:csub:{id}               [8 recebido_em ms BE][envio selado], TTL 30 dias
//   {p}:csubs                   lista dos ids (os que expiraram saem ao listar)
//   {p}:csub_seq                contador dos ids
//   {p}:cver                    numero da lista atual, TTL 8 dias
//   {p}:cindex                  indice cifrado, TTL 8 dias
//   {p}:brevoked                medalhas retiradas, lista assinada pelo emissor, sem TTL
//   {p}:cphoto:{hash}           foto cifrada, TTL 8 dias (renovado em cada lista que a usa;
//                               as que saem da lista expiram sozinhas)
impl Store {
    /// Guarda um envio da Comunidade (bytes opacos). Devolve o id.
    pub async fn submit_community(&self, sender: &str, sealed: Vec<u8>, old_account: bool) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        // Quem enviou so se conta em memoria (`limits::Diarios`): nada no Redis liga a conta ao envio.
        if !self.diarios.gastar(Diario::Comunidade, sender, 1, MAX_COMMUNITY_SUBMITS_PER_DAY) {
            return Err(StoreError::CommunityLimit);
        }
        let stored: usize = conn.llen(format!("{p}:csubs")).await?;
        if stored >= if old_account { MAX_COMMUNITY_STORED } else { MAX_COMMUNITY_STORED - RESERVED_COMMUNITY } {
            return Err(StoreError::CommunityFull);
        }
        let id: u64 = conn.incr(format!("{p}:csub_seq"), 1u64).await?;
        let key = format!("{p}:csub:{id}");
        let mut value = now_ms().to_be_bytes().to_vec();
        value.extend_from_slice(&sealed);
        redis::pipe()
            .set(&key, value)
            .ignore()
            .expire(&key, COMMUNITY_SUB_TTL_SECONDS as i64)
            .ignore()
            .rpush(format!("{p}:csubs"), id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(id)
    }

    /// Envios com id maior do que `after`, ate `max_bytes` estimados. `more`: ha mais.
    pub async fn list_community(
        &self,
        after: u64,
        max_bytes: usize,
    ) -> Result<(Vec<(u64, u64, Vec<u8>)>, bool), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let list = format!("{p}:csubs");
        let ids: Vec<u64> = conn.lrange(&list, 0, -1).await?;
        let mut out = Vec::new();
        let mut budget = 0usize;
        for id in ids.into_iter().filter(|id| *id > after) {
            let raw: Option<Vec<u8>> = conn.get(format!("{p}:csub:{id}")).await?;
            let Some(raw) = raw.filter(|r| r.len() > 8) else {
                conn.lrem::<_, _, ()>(&list, 0, id).await?;
                continue;
            };
            let est = raw.len().div_ceil(3) * 4 + 96; // base64 + JSON
            if !out.is_empty() && budget + est > max_bytes {
                return Ok((out, true));
            }
            budget += est;
            let at = u64::from_be_bytes(raw[..8].try_into().unwrap_or_default());
            out.push((id, at, raw[8..].to_vec()));
        }
        Ok((out, false))
    }

    pub async fn delete_community(&self, id: u64) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        redis::pipe()
            .del(format!("{p}:csub:{id}"))
            .ignore()
            .lrem(format!("{p}:csubs"), 0, id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Numero da lista atual (0 = sem lista).
    pub async fn community_version(&self) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<u64> = conn.get(format!("{}:cver", self.key_prefix)).await?;
        Ok(v.unwrap_or(0))
    }

    /// O indice atual e o seu numero (`None` = sem lista).
    pub async fn community_index(&self) -> Result<Option<(u64, Vec<u8>)>, StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let (v, data): (Option<u64>, Option<Vec<u8>>) =
            redis::pipe().get(format!("{p}:cver")).get(format!("{p}:cindex")).query_async(&mut conn).await?;
        Ok(match (v, data) {
            (Some(v), Some(d)) if v > 0 && !d.is_empty() => Some((v, d)),
            _ => None,
        })
    }

    async fn badge_revoked_stored(&self) -> Result<Option<(u64, Vec<u8>)>, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<Vec<u8>> = conn.get(format!("{}:brevoked", self.key_prefix)).await?;
        Ok(v.and_then(|b| Some((qt_core::badge_revoked::RevokedList::parse(&b)?.number, b))))
    }

    /// A lista de medalhas retiradas, se o numero dela for maior do que `have`.
    pub async fn badge_revoked(&self, have: u64) -> Result<Option<Vec<u8>>, StoreError> {
        Ok(self.badge_revoked_stored().await?.filter(|(n, _)| *n > have).map(|(_, b)| b))
    }

    /// Falso: ja ha uma mais recente (ou outra com o mesmo numero), e fica essa.
    pub async fn badge_revoked_publish(&self, number: u64, list: Vec<u8>) -> Result<bool, StoreError> {
        let _vez = self.ordens.lock().await;
        if let Some((n, atual)) = self.badge_revoked_stored().await? {
            if n >= number {
                return Ok(n == number && atual == list);
            }
        }
        let mut conn = self.connection().await?;
        conn.set::<_, _, ()>(format!("{}:brevoked", self.key_prefix), list).await?;
        Ok(true)
    }

    /// Uma foto da lista (`None` = nao ha).
    pub async fn community_photo(&self, hash: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.get(format!("{}:cphoto:{hash}", self.key_prefix)).await?)
    }

    /// Mais 8 dias para estas fotos. Devolve as que o relay nao tem.
    pub async fn community_keep(&self, hashes: &[String]) -> Result<Vec<String>, StoreError> {
        if hashes.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let mut pipe = redis::pipe();
        for h in hashes {
            pipe.expire(format!("{p}:cphoto:{h}"), COMMUNITY_TTL_SECONDS as i64);
        }
        let kept: Vec<bool> = pipe.query_async(&mut conn).await?;
        Ok(hashes.iter().zip(kept).filter(|(_, k)| !k).map(|(h, _)| h.clone()).collect())
    }

    pub async fn community_put_photo(&self, hash: &str, data: Vec<u8>) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:cphoto:{hash}", self.key_prefix);
        redis::pipe()
            .set(&key, data)
            .ignore()
            .expire(&key, COMMUNITY_TTL_SECONDS as i64)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// A lista nova: indice e numero juntos (uma transacao), 8 dias.
    pub async fn community_publish(&self, version: u64, index: Vec<u8>) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let ttl = COMMUNITY_TTL_SECONDS as i64;
        redis::pipe()
            .atomic()
            .set(format!("{p}:cindex"), index)
            .ignore()
            .expire(format!("{p}:cindex"), ttl)
            .ignore()
            .set(format!("{p}:cver"), version)
            .ignore()
            .expire(format!("{p}:cver"), ttl)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }
}

// ------------------------------------------------------------ denuncias e banimentos
//
// Chaves (so comandos permitidos pelo ACL do relay):
//   {p}:report:{id}            [8 recebida_em ms BE][denuncia cifrada], TTL 30 dias
//   {p}:reports                lista dos ids (os que expiraram saem ao listar)
//   {p}:report_seq             contador dos ids
//   {p}:ban:{conta}            conta banida (sem TTL)
//   {p}:bans                   lista das contas banidas
impl Store {
    /// Guarda uma denuncia (bytes opacos). Devolve o id.
    pub async fn submit_report(&self, reporter: &str, sealed: Vec<u8>, old_account: bool) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        // Quem denuncia so se conta em memoria (`limits::Diarios`): nada no Redis o liga a denuncia.
        if !self.diarios.gastar(Diario::Denuncias, reporter, 1, MAX_REPORTS_PER_DAY) {
            return Err(StoreError::ReportLimit);
        }
        let stored: usize = conn.llen(format!("{p}:reports")).await?;
        if stored >= if old_account { MAX_REPORTS_STORED } else { MAX_REPORTS_STORED - RESERVED_REPORTS } {
            return Err(StoreError::ReportsFull);
        }
        let id: u64 = conn.incr(format!("{p}:report_seq"), 1u64).await?;
        let key = format!("{p}:report:{id}");
        let mut value = now_ms().to_be_bytes().to_vec();
        value.extend_from_slice(&sealed);
        redis::pipe()
            .set(&key, value)
            .ignore()
            .expire(&key, REPORT_TTL_SECONDS as i64)
            .ignore()
            .rpush(format!("{p}:reports"), id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(id)
    }

    /// Denuncias com id maior do que `after`, ate `max_bytes` estimados. `more`: ha mais.
    pub async fn list_reports(
        &self,
        after: u64,
        max_bytes: usize,
    ) -> Result<(Vec<crate::protocol::StoredReport>, bool), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let list = format!("{p}:reports");
        let ids: Vec<u64> = conn.lrange(&list, 0, -1).await?;
        let mut out = Vec::new();
        let mut budget = 0usize;
        for id in ids.into_iter().filter(|id| *id > after) {
            let raw: Option<Vec<u8>> = conn.get(format!("{p}:report:{id}")).await?;
            let Some(raw) = raw.filter(|r| r.len() > 8) else {
                // Expirou (30 dias) ou estragada: sai da lista.
                conn.lrem::<_, _, ()>(&list, 0, id).await?;
                continue;
            };
            let est = raw.len() * 4 + 64; // JSON: ate 4 caracteres por byte
            if !out.is_empty() && budget + est > max_bytes {
                return Ok((out, true));
            }
            budget += est;
            out.push(crate::protocol::StoredReport {
                id,
                received_at_ms: u64::from_be_bytes(raw[..8].try_into().unwrap_or_default()),
                sealed: raw[8..].to_vec(),
            });
        }
        Ok((out, false))
    }

    pub async fn delete_report(&self, id: u64) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        redis::pipe()
            .del(format!("{p}:report:{id}"))
            .ignore()
            .lrem(format!("{p}:reports"), 0, id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Bane a conta: apaga o bundle, as one-time prekeys, a fila e a campainha, e marca-a.
    pub async fn ban(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        redis::pipe()
            .del(format!("{p}:bundle:{user_id}"))
            .ignore()
            .del(format!("{p}:otpk:{user_id}"))
            .ignore()
            .del(format!("{p}:queue:{user_id}"))
            .ignore()
            .del(self.queue_bytes_key(user_id))
            .ignore()
            .del(format!("{p}:push:{user_id}"))
            .ignore()
            .set(format!("{p}:ban:{user_id}"), 1u8)
            .ignore()
            .lrem(format!("{p}:bans"), 0, user_id)
            .ignore()
            .rpush(format!("{p}:bans"), user_id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn unban(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        redis::pipe()
            .del(format!("{p}:ban:{user_id}"))
            .ignore()
            .lrem(format!("{p}:bans"), 0, user_id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    pub async fn is_banned(&self, user_id: &str) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<Vec<u8>> = conn.get(format!("{}:ban:{}", self.key_prefix, user_id)).await?;
        Ok(v.is_some())
    }

    pub async fn list_bans(&self) -> Result<Vec<String>, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.lrange(format!("{}:bans", self.key_prefix), 0, -1).await?)
    }
}

// ------------------------------------------------------------ copia de recuperacao
//
// Bytes cifrados pela app (o relay nao os le). Com as copias no disco (`backups.rs`) o conteudo
// fica num ficheiro e aqui so o indice; `bkpart` serve as partes a meio do envio e as copias
// ainda por mover. Chaves:
//   {p}:bkhead:{lookup}               "{geracao}:{partes}" da copia atual
//   {p}:bkpart:{lookup}:{geracao}:{i} uma parte
//   {p}:bkown:{lookup}                a conta dona (so ela substitui a copia)
//   {p}:bkof:{conta}                  o lookup da copia desta conta (para a apagar com ela)
//   {p}:bkat:{conta}                  quando mudou (entre relays fica a mais recente, replicas.rs)

/// De onde vem uma copia que esta a ser gravada.
#[derive(Debug, Clone, Copy)]
enum Carimbo {
    /// Da app, neste relay: conta como alteracao de agora, por 90 dias.
    App,
    /// De outro relay, com a hora e o prazo dele.
    Replica { at: u64, ttl: i64 },
}

impl Store {
    pub(crate) fn bk_keys(&self, lookup: &str) -> (String, String) {
        let p = &self.key_prefix;
        (format!("{p}:bkhead:{lookup}"), format!("{p}:bkown:{lookup}"))
    }

    pub(crate) fn bk_part(&self, lookup: &str, generation: &str, i: u32) -> String {
        format!("{}:bkpart:{lookup}:{generation}:{i}", self.key_prefix)
    }

    pub(crate) async fn bk_head(&self, conn: &mut redis::aio::ConnectionManager, lookup: &str) -> Result<Option<(String, u32)>, StoreError> {
        let head: Option<String> = conn.get(self.bk_keys(lookup).0).await?;
        Ok(head.and_then(|h| {
            let (g, n) = h.split_once(':')?;
            Some((g.to_string(), n.parse().ok()?))
        }))
    }

    /// Guarda uma parte; na ultima, troca a copia atual pela nova.
    pub async fn backup_put(
        &self,
        owner: &str,
        lookup: &str,
        generation: &str,
        part: u32,
        parts: u32,
        data: Vec<u8>,
    ) -> Result<(), StoreError> {
        self.backup_put_from(owner, lookup, generation, part, parts, data, Carimbo::App).await
    }

    /// Como `backup_put`, para uma copia que vem de outro relay. Se aqui ja houver uma
    /// alteracao mais recente, a que chega e ignorada.
    #[allow(clippy::too_many_arguments)]
    pub async fn replica_put(
        &self,
        owner: &str,
        lookup: &str,
        generation: &str,
        part: u32,
        parts: u32,
        data: Vec<u8>,
        at: u64,
        ttl: i64,
    ) -> Result<(), StoreError> {
        let ttl = ttl.clamp(1, BACKUP_TTL_SECONDS);
        self.backup_put_from(owner, lookup, generation, part, parts, data, Carimbo::Replica { at, ttl }).await
    }

    #[allow(clippy::too_many_arguments)]
    async fn backup_put_from(
        &self,
        owner: &str,
        lookup: &str,
        generation: &str,
        part: u32,
        parts: u32,
        data: Vec<u8>,
        carimbo: Carimbo,
    ) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let (head_key, own_key) = self.bk_keys(lookup);
        let current_owner: Option<String> = conn.get(&own_key).await?;
        if current_owner.as_deref().is_some_and(|o| o != owner) {
            return Err(StoreError::BackupNotOwner);
        }
        // Uma so copia a meio por conta: a anterior que ficou por acabar sai aqui.
        let stage_key = format!("{}:bkstage:{owner}", self.key_prefix);
        let stage = format!("{lookup}:{generation}");
        let previous: Option<String> = conn.get(&stage_key).await?;
        if previous.as_deref() != Some(stage.as_str()) {
            let mut pipe = redis::pipe();
            if let Some((l, g)) = previous.as_deref().and_then(|p| p.split_once(':')) {
                // A copia ja publicada nunca sai daqui.
                if self.bk_head(&mut conn, l).await?.is_none_or(|(head, _)| head != g) {
                    for i in 0..crate::protocol::BACKUP_PARTS_MAX {
                        pipe.del(self.bk_part(l, g, i)).ignore();
                    }
                }
            }
            pipe.set(&stage_key, &stage).ignore().expire(&stage_key, BACKUP_STAGE_TTL_SECONDS).ignore();
            pipe.query_async::<_, ()>(&mut conn).await?;
        }
        let key = self.bk_part(lookup, generation, part);
        redis::pipe()
            .set(&key, data)
            .ignore()
            .expire(&key, BACKUP_STAGE_TTL_SECONDS)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        if part + 1 != parts {
            return Ok(());
        }
        let mut turn = match &self.backups {
            Some(b) => Some(b.turn().await),
            None => None,
        };
        // Dentro da nossa vez: uma copia de outro relay nunca passa por cima de algo mais recente.
        if let Carimbo::Replica { at, .. } = carimbo {
            let local: Option<u64> = conn.get(self.bk_at_key(owner)).await?;
            if local.is_some_and(|l| l > at) {
                return Ok(());
            }
        }
        // Ultima parte: confirma que chegaram todas antes de trocar.
        let mut chunks = Vec::with_capacity(parts as usize);
        for i in 0..parts {
            let v: Option<Vec<u8>> = conn.get(self.bk_part(lookup, generation, i)).await?;
            chunks.push(v.ok_or(StoreError::BackupIncomplete)?);
        }
        // No disco antes de trocar: se falhar, a copia anterior fica como estava e a app volta a
        // tentar.
        if let (Some(b), Some(t)) = (&self.backups, turn.take()) {
            turn = Some(b.write(t, lookup, chunks).await?);
        }
        let old = self.bk_head(&mut conn, lookup).await?;
        let of_key = format!("{}:bkof:{owner}", self.key_prefix);
        let previous_lookup: Option<String> = conn.get(&of_key).await?;
        let ttl = match carimbo {
            Carimbo::App => BACKUP_TTL_SECONDS,
            Carimbo::Replica { ttl, .. } => ttl,
        };
        match carimbo {
            Carimbo::App => {
                self.bk_bump(owner, ttl).await?;
            }
            Carimbo::Replica { at, .. } => self.bk_set_at(owner, at, ttl).await?,
        }
        let mut pipe = redis::pipe();
        pipe.set(&head_key, format!("{generation}:{parts}")).ignore().expire(&head_key, ttl).ignore();
        pipe.set(&own_key, owner).ignore().expire(&own_key, ttl).ignore();
        pipe.set(&of_key, lookup).ignore().expire(&of_key, ttl).ignore();
        pipe.del(&stage_key).ignore();
        for i in 0..parts {
            let key = self.bk_part(lookup, generation, i);
            if self.backups.is_some() {
                pipe.del(key).ignore();
            } else {
                pipe.expire(key, ttl).ignore();
            }
        }
        if let Some((g, n)) = old.filter(|(g, _)| g != generation) {
            for i in 0..n {
                pipe.del(self.bk_part(lookup, &g, i)).ignore();
            }
        }
        pipe.query_async::<_, ()>(&mut conn).await?;
        // O ficheiro "envelhece" o que ja passou do prazo, para a limpeza o apagar na altura.
        if let (Some(b), true) = (&self.backups, ttl < BACKUP_TTL_SECONDS) {
            b.set_age(lookup, std::time::Duration::from_secs((BACKUP_TTL_SECONDS - ttl) as u64)).await?;
        }
        drop(turn);
        // Palavras novas: a copia das palavras antigas desta conta deixa de servir.
        if let Some(prev) = previous_lookup.filter(|l| l != lookup) {
            self.delete_backup_lookup(&mut conn, &prev, owner).await?;
        }
        Ok(())
    }

    /// Uma parte da copia atual: `(partes, dados)`. `None` so quando nao ha mesmo copia: com
    /// indice e sem dados e um erro.
    pub async fn backup_get(&self, lookup: &str, part: u32) -> Result<Option<(u32, Vec<u8>)>, StoreError> {
        let mut conn = self.connection().await?;
        let Some((generation, parts)) = self.bk_head(&mut conn, lookup).await? else { return Ok(None) };
        // Primeiro o Redis: copias ainda por mover (ou gravadas por um relay da versao anterior).
        if part < parts {
            let data: Option<Vec<u8>> = conn.get(self.bk_part(lookup, &generation, part)).await?;
            if let Some(d) = data {
                return Ok(Some((parts, d)));
            }
        }
        if let Some(b) = &self.backups {
            if let Some(mut chunks) = b.read(lookup).await? {
                let n = chunks.len() as u32;
                return Ok((part < n).then(|| (n, chunks.swap_remove(part as usize))));
            }
        }
        if part >= parts {
            return Ok(None);
        }
        eprintln!("copias de recuperacao: ha indice mas faltam os dados");
        Err(StoreError::BackupDisk(std::io::Error::new(std::io::ErrorKind::NotFound, "copia em falta")))
    }

    async fn delete_backup_lookup(
        &self,
        conn: &mut redis::aio::ConnectionManager,
        lookup: &str,
        owner: &str,
    ) -> Result<(), StoreError> {
        let (head_key, own_key) = self.bk_keys(lookup);
        let current_owner: Option<String> = conn.get(&own_key).await?;
        if current_owner.as_deref() != Some(owner) {
            return Ok(());
        }
        // O ficheiro primeiro: se falhar, o indice fica e pode tentar-se outra vez.
        let _turn = match &self.backups {
            Some(b) => Some(b.remove(b.turn().await, lookup).await?),
            None => None,
        };
        let head = self.bk_head(conn, lookup).await?;
        let mut pipe = redis::pipe();
        pipe.del(&head_key).ignore().del(&own_key).ignore();
        if let Some((g, n)) = head {
            for i in 0..n {
                pipe.del(self.bk_part(lookup, &g, i)).ignore();
            }
        }
        pipe.query_async::<_, ()>(conn).await?;
        Ok(())
    }

    /// Apaga a copia desta conta (pedido da app, conta apagada ou banida).
    /// Falso: nao havia copia, e nada fica gravado.
    pub async fn delete_backup(&self, owner: &str) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        if !conn.exists::<_, bool>(format!("{}:bkof:{owner}", self.key_prefix)).await? {
            return Ok(false);
        }
        // Fica a marca de apagada, para os outros relays a apagarem tambem.
        self.bk_bump(owner, BACKUP_TTL_SECONDS).await?;
        self.delete_backup_files(owner).await?;
        Ok(true)
    }

    pub(crate) async fn delete_backup_files(&self, owner: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let of_key = format!("{}:bkof:{owner}", self.key_prefix);
        let lookup: Option<String> = conn.get(&of_key).await?;
        if let Some(l) = lookup {
            self.delete_backup_lookup(&mut conn, &l, owner).await?;
        }
        conn.del::<_, ()>(&of_key).await?;
        Ok(())
    }

    /// A app abriu (registou o bundle): a copia desta conta fica mais 90 dias.
    pub async fn renew_backup(&self, owner: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let of_key = format!("{}:bkof:{owner}", self.key_prefix);
        let Some(lookup) = conn.get::<_, Option<String>>(&of_key).await? else { return Ok(()) };
        self.renew_backup_of(owner, &lookup).await
    }

    /// Como `renew_backup`, com o `lookup` ja lido (o registo le-o na mesma transacao).
    pub async fn renew_backup_of(&self, owner: &str, lookup: &str) -> Result<(), StoreError> {
        self.backup_expire_in(owner, lookup, BACKUP_TTL_SECONDS).await
    }

    /// Conta banida: a copia fica mais `BANNED_BACKUP_TTL_SECONDS` e depois sai sozinha. Se o
    /// banimento for levantado, o proximo registo volta a renova-la.
    pub async fn expire_backup_of_banned(&self, owner: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let of_key = format!("{}:bkof:{owner}", self.key_prefix);
        let Some(lookup) = conn.get::<_, Option<String>>(&of_key).await? else { return Ok(()) };
        self.bk_bump(owner, BANNED_BACKUP_TTL_SECONDS).await?;
        self.backup_expire_in(owner, &lookup, BANNED_BACKUP_TTL_SECONDS).await
    }

    pub(crate) async fn backup_expire_in(&self, owner: &str, lookup: &str, ttl: i64) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let of_key = format!("{}:bkof:{owner}", self.key_prefix);
        let lookup = lookup.to_string();
        let Some((generation, parts)) = self.bk_head(&mut conn, &lookup).await? else { return Ok(()) };
        let (head_key, own_key) = self.bk_keys(&lookup);
        let mut pipe = redis::pipe();
        for k in [&of_key, &head_key, &own_key, &self.bk_at_key(owner)] {
            pipe.expire(k, ttl).ignore();
        }
        for i in 0..parts {
            pipe.expire(self.bk_part(&lookup, &generation, i), ttl).ignore();
        }
        pipe.query_async::<_, ()>(&mut conn).await?;
        if let Some(b) = &self.backups {
            if ttl == BACKUP_TTL_SECONDS {
                // App aberta: a copia que ainda esta no Redis passa para o disco.
                self.backup_move_or_touch(b, &mut conn, &lookup).await?;
            } else {
                // Banida: o ficheiro envelhece, para a limpeza o apagar quando o indice expirar.
                b.set_age(&lookup, std::time::Duration::from_secs((BACKUP_TTL_SECONDS - ttl).max(0) as u64)).await?;
            }
        }
        Ok(())
    }
}

// ------------------------------------------------------------ premium
//
//   {p}:premium:{conta}  ate quando (ms desde 1970, texto); expira sozinho 30 dias depois
//   {p}:premiums         lista das contas (as que expiraram saem ao listar)
//   {p}:premium_enforce  "1" = bloqueio ligado (0.9.21); ausente = desligado
impl Store {
    pub async fn premium_enforced(&self) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<String> = conn.get(format!("{}:premium_enforce", self.key_prefix)).await?;
        Ok(v.as_deref() == Some("1"))
    }

    pub async fn set_premium_enforced(&self, on: bool) -> Result<(), StoreError> {
        self.set_premium_enforced_at(on, now_ms()).await
    }

    /// `at`: quando o operador decidiu (ms). Entre relays fica a decisao mais recente.
    pub async fn set_premium_enforced_at(&self, on: bool, at: u64) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:premium_enforce", self.key_prefix);
        if on {
            conn.set::<_, _, ()>(&key, "1").await?;
        } else {
            conn.del::<_, ()>(&key).await?;
        }
        conn.set::<_, _, ()>(format!("{key}_at"), at).await?;
        Ok(())
    }

    /// O bloqueio e a hora da ultima decisao (0 = decidido antes de a hora ser guardada).
    pub async fn premium_enforce_state(&self) -> Result<(bool, u64), StoreError> {
        let mut conn = self.connection().await?;
        let key = format!("{}:premium_enforce", self.key_prefix);
        let (v, at): (Option<String>, Option<u64>) = redis::pipe().get(&key).get(format!("{key}_at")).query_async(&mut conn).await?;
        Ok((v.as_deref() == Some("1"), at.unwrap_or(0)))
    }

    /// A acao paga pode seguir: bloqueio desligado, ou premium dentro do prazo.
    /// Num so pedido: o bloqueio esta ligado? ate quando e premium esta conta?
    pub async fn premium_allows(&self, user_id: &str) -> Result<bool, StoreError> {
        let mut conn = self.connection().await?;
        let (enforce, until): (Option<String>, Option<String>) = redis::pipe()
            .get(format!("{}:premium_enforce", self.key_prefix))
            .get(format!("{}:premium:{user_id}", self.key_prefix))
            .query_async(&mut conn)
            .await?;
        if enforce.as_deref() != Some("1") {
            return Ok(true);
        }
        Ok(until.and_then(|s| s.parse::<u64>().ok()).unwrap_or(0) > now_ms())
    }

    pub async fn premium_until(&self, user_id: &str) -> Result<u64, StoreError> {
        let mut conn = self.connection().await?;
        let v: Option<String> = conn.get(format!("{}:premium:{user_id}", self.key_prefix)).await?;
        Ok(v.and_then(|s| s.parse().ok()).unwrap_or(0))
    }

    /// Da premium ate `until_ms` (0 tira).
    pub async fn set_premium(&self, user_id: &str, until_ms: u64) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        let key = format!("{p}:premium:{user_id}");
        let list = format!("{p}:premiums");
        let mut pipe = redis::pipe();
        pipe.lrem(&list, 0, user_id).ignore();
        if until_ms == 0 {
            pipe.del(&key).ignore();
        } else {
            // Expira sozinho 30 dias depois do fim (sem fim: o Redis aceita ate ~292 milhoes de anos).
            let ttl = (until_ms.saturating_sub(now_ms()) / 1000).saturating_add(30 * 86_400).min(i64::MAX as u64) as i64;
            pipe.set(&key, until_ms.to_string()).ignore().expire(&key, ttl.max(1)).ignore().rpush(&list, user_id).ignore();
        }
        pipe.query_async::<_, ()>(&mut conn).await?;
        Ok(())
    }

    pub async fn list_premium(&self) -> Result<Vec<crate::protocol::PremiumEntry>, StoreError> {
        let mut conn = self.connection().await?;
        let list = format!("{}:premiums", self.key_prefix);
        let ids: Vec<String> = conn.lrange(&list, 0, -1).await?;
        let mut out = Vec::new();
        for id in ids {
            let until = self.premium_until(&id).await?;
            if until == 0 {
                conn.lrem::<_, _, ()>(&list, 0, &id).await?;
            } else {
                out.push(crate::protocol::PremiumEntry { user_id: id, until_ms: until });
            }
        }
        Ok(out)
    }
}

#[derive(Debug, Clone)]
pub struct QueuedMessage {
    pub id: u64,
    pub sealed_from: Vec<u8>,
    pub ciphertext: Vec<u8>,
}

/// Idade da conta num registo (`Store::register_full`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NewAccount {
    /// Conta antiga.
    No,
    /// Criada nas ultimas 24 horas.
    Young,
    /// Criada agora.
    Created,
}

/// Quem envia uma mensagem (`Store::enqueue`), para as verificacoes da fila.
#[derive(Debug, Clone, Copy)]
pub enum Sender<'a> {
    /// Conta deste relay por verificar: `EXISTS` do bundle no mesmo pedido da escrita.
    Check(&'a str),
    /// Conta deste relay ja verificada nesta ligacao (na autenticacao ou no registo).
    Registered,
    /// Outro relay da federacao: ja verificou o remetente do lado dele.
    Peer,
}

/// Formato: [8 id BE][4 len(sealed_from) BE][sealed_from][ciphertext]
fn encode_entry(id: u64, sealed_from: &[u8], ciphertext: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(12 + sealed_from.len() + ciphertext.len());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(sealed_from.len() as u32).to_be_bytes());
    out.extend_from_slice(sealed_from);
    out.extend_from_slice(ciphertext);
    out
}

fn decode_entry(bytes: &[u8]) -> Option<QueuedMessage> {
    if bytes.len() < 12 {
        return None;
    }
    let id = u64::from_be_bytes(bytes[0..8].try_into().ok()?);
    let len = u32::from_be_bytes(bytes[8..12].try_into().ok()?) as usize;
    let end = 12usize.checked_add(len)?;
    if bytes.len() < end {
        return None;
    }
    Some(QueuedMessage { id, sealed_from: bytes[12..end].to_vec(), ciphertext: bytes[end..].to_vec() })
}

/// Federacao (fase 1, `federation.rs`): o que este relay sabe de uma conta.
impl Store {
    fn fed_pv_key(&self, user_id: &str) -> String {
        format!("{}:fed:pv:{user_id}", self.key_prefix)
    }

    fn fed_pv_list(&self) -> String {
        format!("{}:fed:verificar", self.key_prefix)
    }

    /// Estado de uma conta NESTE relay, para responder a outro relay. Uma ida ao Redis.
    pub async fn fed_estado(&self, user_id: &str) -> Result<crate::federation::Estado, StoreError> {
        use crate::federation::Estado;
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        type Linha = (Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>, Option<Vec<u8>>);
        let (bundle, pv, ban, deleted): Linha = redis::pipe()
            .get(format!("{p}:bundle:{user_id}"))
            .get(self.fed_pv_key(user_id))
            .get(format!("{p}:ban:{user_id}"))
            .get(self.deleted_key(user_id))
            .query_async(&mut conn)
            .await?;
        Ok(match (bundle.is_some(), pv.is_some(), ban.is_some(), deleted.is_some()) {
            (_, _, true, _) => Estado::Banida,
            (true, true, _, _) => Estado::TenhoPorVerificar,
            (true, false, _, _) => Estado::Tenho,
            (false, _, _, true) => Estado::Apagada,
            _ => Estado::NaoTenho,
        })
    }

    /// Conta registada sem resposta de algum relay (opcao A1): fica para verificar
    /// quando ele voltar. A marca dura o mesmo que o bundle.
    pub async fn fed_marcar_por_verificar(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        let (key, list) = (self.fed_pv_key(user_id), self.fed_pv_list());
        redis::pipe()
            .set(&key, 1u8)
            .ignore()
            .expire(&key, BUNDLE_TTL_SECONDS as i64)
            .ignore()
            .lrem(&list, 0, user_id)
            .ignore()
            .rpush(&list, user_id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// As primeiras `max` contas por verificar.
    pub async fn fed_por_verificar(&self, max: usize) -> Result<Vec<String>, StoreError> {
        let mut conn = self.connection().await?;
        Ok(conn.lrange(self.fed_pv_list(), 0, max.max(1) as isize - 1).await?)
    }

    /// Verificada: nenhum outro relay tem a conta.
    pub async fn fed_verificado(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        redis::pipe()
            .del(self.fed_pv_key(user_id))
            .ignore()
            .lrem(self.fed_pv_list(), 0, user_id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }

    /// Deita fora as mensagens por entregar a uma conta (banida noutro relay).
    pub async fn esvaziar_fila(&self, user_id: &str) -> Result<(), StoreError> {
        let mut conn = self.connection().await?;
        conn.del::<_, ()>(&[format!("{}:queue:{user_id}", self.key_prefix), self.queue_bytes_key(user_id)]).await?;
        Ok(())
    }

    /// A conta ja estava noutro relay: este deixa de a ter (bundle, one-time prekeys e
    /// campainha). A fila fica (expira sozinha; a fase 2 encaminha-a). Sem marca de conta
    /// apagada: a conta continua viva, so que no outro relay.
    pub async fn fed_largar(&self, user_id: &str) -> Result<(), StoreError> {
        self.set_push_token(user_id, None).await?;
        let mut conn = self.connection().await?;
        let p = &self.key_prefix;
        redis::pipe()
            .del(format!("{p}:bundle:{user_id}"))
            .ignore()
            .del(format!("{p}:otpk:{user_id}"))
            .ignore()
            .del(self.fed_pv_key(user_id))
            .ignore()
            .lrem(self.fed_pv_list(), 0, user_id)
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await?;
        Ok(())
    }
}
