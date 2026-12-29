//! Estado do relay. As contas e as mensagens a espera estao no disco, cifradas com SQLCipher
//! (`base.rs`: `contas.db` e `filas.db`); no Redis so fica o que e global ou curto: denuncias,
//! Comunidade, a contagem dos anexos, as ordens do operador ja vistas, as medalhas retiradas e o
//! interruptor do premium. As funcoes de cada parte estao aqui, em `backups.rs`, `replicas.rs`,
//! `remocao.rs`, `blobs.rs` e `ordens.rs`.
//!
//! Tudo o que e de uma conta tem um prazo (constantes abaixo): passado ele, e como se nao
//! existisse, e a limpeza de hora a hora (`manutencao.rs`) apaga-o.
//!
//! Continua "cego" quanto ao conteudo: os bundles e os `sealed_from`/`ciphertext` sao guardados
//! como bytes opacos, exatamente como recebidos.

use crate::base::{BaseConfig, Disco};
use crate::contas::{self, Dado, Id};
use crate::direta::{Confirmacao, Direta, Ocupada};
use crate::filas::{self, Marca};
use crate::limits::Diario;
use crate::protocol::UserId;
use redis::AsyncCommands;
use std::sync::Arc;
use thiserror::Error;

/// Limite de mensagens em fila por utilizador - mitigação simples de DoS
/// (encher a fila de alguém offline com lixo).
const MAX_QUEUED_MESSAGES_PER_USER: usize = 1000;

/// Prazo da fila de um utilizador: 30 dias, renovado a cada mensagem que entra. Consistente com
/// a politica de retencao descrita em docs/protocol-spec.md.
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

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("erro de ligação/comando Redis: {0}")]
    Redis(#[from] redis::RedisError),
    /// A base das contas ou das filas falhou: nunca se responde "nao existe" nestes casos.
    #[error("base de dados: {0}")]
    Base(String),
    #[error("fila do destinatário cheia")]
    QueueFull,
    #[error("o destinatário apagou a conta")]
    RecipientDeleted,
    /// Quem envia nao tem bundle no relay (nunca registou, ou expirou ha mais de
    /// 90 dias). Sem isto, chaves descartaveis (sem prova de trabalho) enchiam o relay.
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

/// A data em que a conta foi criada guarda-se so nos primeiros 30 dias. Sem ela, a conta conta
/// como antiga. Nunca sai do relay.
pub const AGE_MARK_SECONDS: i64 = 60 * 60 * 24 * 30;
/// Prazo do bundle de uma conta com menos de 24 horas. Na primeira vez que a app abrir depois
/// disso, passa a `BUNDLE_TTL_SECONDS`.
pub const NEW_BUNDLE_TTL_SECONDS: i64 = 60 * 60 * 24 * 7;
/// One-time prekeys guardadas de uma conta com menos de 24 horas.
pub const NEW_ACCOUNT_OTPKS: usize = 20;
/// Bytes em fila por destinatario.
pub const MAX_QUEUED_BYTES_PER_USER: i64 = 2 * 1024 * 1024;
/// Parte da fila (em mensagens e em bytes, de 100) e do total das filas ao dispor de quem envia com
/// menos de 7 dias. Vale tambem para `MAX_QUEUED_BYTES_NEW_ACCOUNT`.
const NEW_SENDER_QUEUE_PCT: i64 = 80;
/// Com todas as filas juntas acima desta parte do total (de 100), a fila de uma conta com menos de
/// 7 dias fica em `MAX_QUEUED_BYTES_NEW_ACCOUNT`.
const QUEUES_ROOMY_PCT: i64 = 25;
/// Bytes a espera de uma conta com menos de 7 dias quando as filas estao mais cheias.
pub const MAX_QUEUED_BYTES_NEW_ACCOUNT: i64 = 200 * 1024;
/// Prazo da fila de uma conta que nunca confirmou nenhuma mensagem.
const NEVER_READ_QUEUE_TTL_SECONDS: i64 = 60 * 60 * 24 * 7;
/// Vagas das denuncias e dos envios da Comunidade so para contas com mais de 30 dias.
const RESERVED_REPORTS: usize = 2_000;
const RESERVED_COMMUNITY: usize = 500;
/// Quanto tempo `filas.db` se lembra de um banimento (ou do fim dele), para o repor se for preciso
/// voltar a uma copia de `contas.db` (a copia nunca tem mais do que uns dias).
const BAN_MARK_SECONDS: i64 = 60 * 60 * 24 * 30;
/// A copia de uma conta banida fica este tempo, para o caso de o banimento ser levantado.
pub const BANNED_BACKUP_TTL_SECONDS: i64 = 60 * 60 * 24 * 30;

/// Copia de recuperacao: 90 dias, renovados quando a app abre (`renew_backup`).
pub const BACKUP_TTL_SECONDS: i64 = 60 * 60 * 24 * 90;
/// Partes de uma copia a meio do envio: 1 hora.
pub(crate) const BACKUP_STAGE_TTL_SECONDS: i64 = 60 * 60;

pub(crate) fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0)
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

/// As horas como vao para a base (ms).
pub(crate) fn agora() -> i64 {
    now_ms() as i64
}

/// O prazo que acaba daqui a `segundos`.
pub(crate) fn daqui_a(segundos: i64) -> i64 {
    agora().saturating_add(segundos.saturating_mul(1000))
}

pub(crate) const DIA_MS: i64 = 86_400_000;

/// O fim do dia (UTC) em que `ms` cai. O que ja e o fim de um dia fica igual.
pub(crate) fn fim_do_dia(ms: i64) -> i64 {
    ms.saturating_add(DIA_MS - 1).div_euclid(DIA_MS) * DIA_MS
}

/// O prazo de um dado de uma conta que acaba daqui a `segundos`: no fim desse dia. Assim a base
/// guarda os dias e nunca a que horas a app abriu.
pub(crate) fn dia_daqui_a(segundos: i64) -> i64 {
    fim_do_dia(daqui_a(segundos))
}

/// Como `dia_daqui_a`, para a copia de recuperacao. Entre relays os prazos viajam em segundos que
/// faltam: a hora de folga faz com que o fim de um dia chegue ao outro lado no mesmo dia.
pub(crate) fn dia_da_copia(segundos: i64) -> i64 {
    fim_do_dia(daqui_a(segundos).saturating_sub(RENOVAR_MS))
}

/// Uma renovacao que ganhe menos do que isto (ms) nao se grava.
pub(crate) const RENOVAR_MS: i64 = 60 * 60 * 1000;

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
    /// Copias de recuperacao em ficheiros (ver `backups.rs`); `None` = ficam em `contas.db`.
    pub(crate) backups: Option<crate::backups::Backups>,
    /// Contas e filas (ver `base.rs`).
    pub(crate) disco: Arc<Disco>,
    /// Anexos, denuncias e envios da Comunidade de cada conta hoje (so em memoria).
    pub(crate) diarios: crate::limits::Diarios,
    /// Ordens do operador, uma de cada vez (ver `ordens.rs`).
    pub(crate) ordens: tokio::sync::Mutex<()>,
}

impl Store {
    /// Para testes e demonstracoes: as contas e as filas ficam numa pasta temporaria.
    /// `redis_url` tipicamente `"redis://127.0.0.1:6379"`.
    pub fn new(redis_url: &str) -> Result<Self, StoreError> {
        Self::with_prefix(redis_url, "default")
    }

    /// Como `new`, com outro prefixo nas chaves do Redis.
    pub fn with_prefix(redis_url: &str, key_prefix: &str) -> Result<Self, StoreError> {
        let client = redis::Client::open(redis_url)?;
        Ok(Self::com(client, key_prefix, crate::base::temporaria(redis_url, key_prefix)?))
    }

    /// O relay: contas e filas em `cfg.dir`. No primeiro arranque traz para la as que estiverem no
    /// Redis (`mudanca.rs`). Um erro aqui diz porque e que o relay nao pode arrancar.
    pub async fn abrir(redis_url: &str, key_prefix: &str, cfg: BaseConfig) -> Result<Self, String> {
        let client = redis::Client::open(redis_url).map_err(|_| "URL do Redis invalido".to_string())?;
        let dir = cfg.dir.clone();
        let disco = crate::mudanca::abrir(&client, key_prefix, cfg).await.map_err(|e| crate::base::se_disco_cheio(e, &dir))?;
        Ok(Self::com(client, key_prefix, Arc::new(disco)))
    }

    fn com(client: redis::Client, key_prefix: &str, disco: Arc<Disco>) -> Self {
        Self {
            client,
            shared: tokio::sync::OnceCell::new(),
            key_prefix: key_prefix.to_string(),
            blobs: None,
            backups: None,
            disco,
            diarios: Default::default(),
            ordens: Default::default(),
        }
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

    /// Estado da conta ao autenticar: banida? registada (tem bundle)? criada quando (ms; 0 = conta
    /// antiga)? Nao le o bundle (~1,4 KB) so para saber se existe.
    pub async fn auth_state(&self, user_id: &str) -> Result<(bool, bool, u64), StoreError> {
        let id = Id::de(user_id);
        self.disco
            .contas
            .ler(move |c| {
                let agora = agora();
                let criada: Option<i64> = contas::ver(c, &id, Dado::Idade, agora)?;
                Ok((contas::banida(c, &id)?, contas::registada(c, &id, agora)?, criada.map_or(0, |em| em.min(agora) as u64)))
            })
            .await
    }

    /// A conta confirmou mensagens: a fila dela passa ao prazo normal.
    pub async fn mark_read(&self, user_id: &str) -> Result<(), StoreError> {
        self.desmarcar(user_id, Marca::Nunca).await?;
        self.renew_bundle(user_id).await
    }

    /// Tira a marca, se a conta a tiver (sem ela, nao ha nada para gravar).
    async fn desmarcar(&self, user_id: &str, marca: Marca) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        let i = id.clone();
        if self.disco.filas.ler(move |c| Ok(filas::marcada(c, &i, marca, agora())?)).await? {
            self.disco.filas.escrever(move |c| Ok(filas::desmarcar(c, &id, marca)?)).await?;
        }
        Ok(())
    }

    /// Conta em uso: bundle e one-time prekeys passam ao prazo normal.
    pub async fn renew_bundle(&self, user_id: &str) -> Result<(), StoreError> {
        let (id, prazo) = (Id::de(user_id), dia_daqui_a(BUNDLE_TTL_SECONDS as i64));
        let i = id.clone();
        if self.disco.contas.ler(move |c| Ok(contas::por_renovar(c, &i, agora(), prazo - RENOVAR_MS)?)).await? {
            self.disco.contas.escrever(move |c| Ok(contas::renovar(c, &id, agora(), prazo)?)).await?;
        }
        Ok(())
    }

    /// Ha pouco espaco no disco: este relay nao aceita contas novas (as que tem continuam).
    pub fn sem_espaco_para_contas(&self) -> bool {
        self.disco.sem_espaco()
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

    /// Registo completo (`RegisterPreKeyBundle`) numa so transacao: bundle com o prazo dele,
    /// desfaz uma eliminacao anterior, troca as one-time prekeys (se vierem) e le a ligacao a
    /// copia de recuperacao, para a renovar a seguir so se existir.
    /// Devolve o `lookup` da copia, se houver.
    pub async fn register_full(
        &self,
        user_id: &str,
        bundle_bytes: Vec<u8>,
        one_time_pre_keys: Option<&[Vec<u8>]>,
        new_account: NewAccount,
    ) -> Result<Option<String>, StoreError> {
        let _vez = self.disco.vez(user_id).await;
        // Primeiro as filas: uma conta com bundle nunca tem a marca de apagada.
        self.desmarcar(user_id, Marca::Apagada).await?;
        let id = Id::de(user_id);
        if new_account == NewAccount::Created {
            let i = id.clone();
            self.disco.filas.escrever(move |c| Ok(filas::marcar(c, &i, Marca::Nunca, dia_daqui_a(AGE_MARK_SECONDS))?)).await?;
        }
        let young = new_account != NewAccount::No;
        let prekeys = one_time_pre_keys.map(|keys| if young { keys[..keys.len().min(NEW_ACCOUNT_OTPKS)].to_vec() } else { keys.to_vec() });
        self.disco.registos.registou(&id);
        self.disco
            .contas
            .escrever(move |c| {
                let agora = agora();
                let prazo = dia_daqui_a(if young { NEW_BUNDLE_TTL_SECONDS } else { BUNDLE_TTL_SECONDS as i64 });
                match prekeys {
                    Some(p) => contas::trocar_prekeys(c, &id, &p, prazo)?,
                    // Telemovel novo (recuperacao) a registar sem lote (a app manda-o uma vez por
                    // dia e o registo que o levou pode ter ido a outro relay): as one-time prekeys
                    // que ca ficaram sao do telemovel antigo, e quem abrisse uma conversa com elas
                    // nao era lido.
                    None if contas::bundle(c, &id, agora)?.is_some_and(|a| outra_instalacao(&a, &bundle_bytes)) => {
                        contas::trocar_prekeys(c, &id, &[], prazo)?
                    }
                    None => {}
                }
                contas::guardar_bundle(c, &id, &bundle_bytes, prazo)?;
                contas::tirar(c, &id, Dado::Movida)?;
                crate::remocao::registo_agora(c, &id)?;
                if new_account == NewAccount::Created {
                    contas::guardar(c, &id, Dado::Idade, agora, daqui_a(AGE_MARK_SECONDS))?;
                }
                Ok(contas::ver::<Id>(c, &id, Dado::Copia, agora)?.map(|lookup| lookup.texto()))
            })
            .await
    }

    /// Guarda (ou renova) o bundle, com `BUNDLE_TTL_SECONDS`. Publicar um bundle
    /// tambem desfaz uma eliminacao anterior (a identidade esta viva).
    pub async fn register_bundle(&self, user_id: UserId, bundle_bytes: Vec<u8>) -> Result<(), StoreError> {
        let _vez = self.disco.vez(&user_id).await;
        self.desmarcar(&user_id, Marca::Apagada).await?;
        let id = Id::de(&user_id);
        self.disco
            .contas
            .escrever(move |c| Ok(contas::guardar_bundle(c, &id, &bundle_bytes, dia_daqui_a(BUNDLE_TTL_SECONDS as i64))?))
            .await
    }

    /// Apaga tudo o que o relay guarda deste utilizador: bundle, fila de mensagens, token
    /// de notificacoes e as contagens de hoje. Os anexos em si nao estao ligados a quem os
    /// enviou e apagam-se sozinhos em 24 horas. Fica so a marca de conta apagada, durante
    /// `DELETED_TTL_SECONDS`.
    /// Falso: nao havia nada desta conta neste relay, e nada fica gravado.
    pub async fn delete_account(&self, user_id: &str) -> Result<bool, StoreError> {
        let vez = self.disco.vez(user_id).await;
        let id = Id::de(user_id);
        let (i, j) = (id.clone(), id.clone());
        let existia = self.disco.contas.ler(move |c| Ok(contas::existe(c, &i, agora())?)).await?
            || self.disco.filas.ler(move |c| Ok(filas::existe(c, &j, agora())?)).await?;
        self.diarios.esquecer(user_id);
        if !existia {
            return Ok(false);
        }
        // Primeiro a marca: se isto parar a meio, o arranque seguinte acaba de apagar a conta.
        let disco = self.disco.clone();
        ate_ao_fim(async move {
            let _vez = vez;
            let i = id.clone();
            disco.registos.esquecer(&id);
            disco
                .filas
                .escrever(move |c| {
                    filas::esvaziar(c, &i)?;
                    filas::desmarcar(c, &i, Marca::Nunca)?;
                    Ok(filas::marcar(c, &i, Marca::Apagada, daqui_a(DELETED_TTL_SECONDS as i64))?)
                })
                .await?;
            disco.contas.escrever(move |c| Ok(contas::apagar(c, &id)?)).await
        })
        .await?;
        Ok(true)
    }

    /// Guarda (`Some`) ou apaga (`None`) o token de notificacoes do utilizador.
    ///
    /// Um telemovel so acorda por uma conta (0.9.23): se o mesmo token estava noutra conta
    /// (ex.: "Esqueci-me do codigo" apaga a conta so no telemovel e cria outra), essa conta
    /// deixa de o ter. Antes o telemovel continuava a tocar por chamadas para a conta antiga.
    pub async fn set_push_token(&self, user_id: &str, token: Option<&str>) -> Result<(), StoreError> {
        let (id, token) = (Id::de(user_id), token.map(str::to_string));
        let prazo = dia_daqui_a(PUSH_TTL_SECONDS as i64);
        // A app manda-o cada vez que se liga: quase sempre ja ca esta.
        let (i, t) = (id.clone(), token.clone());
        if self.disco.contas.ler(move |c| Ok(contas::token_certo(c, &i, t.as_deref(), agora(), prazo - RENOVAR_MS)?)).await? {
            return Ok(());
        }
        self.disco
            .contas
            .escrever(move |c| match token {
                Some(t) => Ok(contas::guardar_token(c, &id, &t, prazo)?),
                None => Ok(contas::tirar(c, &id, Dado::Token)?),
            })
            .await
    }

    pub async fn get_push_token(&self, user_id: &str) -> Result<Option<String>, StoreError> {
        self.disco.token(user_id).await
    }

    /// Substitui as one-time prekeys do utilizador (com o prazo do bundle).
    pub async fn replace_one_time_prekeys(&self, user_id: &str, keys: &[Vec<u8>]) -> Result<(), StoreError> {
        let (id, keys) = (Id::de(user_id), keys.to_vec());
        self.disco.contas.escrever(move |c| Ok(contas::trocar_prekeys(c, &id, &keys, dia_daqui_a(BUNDLE_TTL_SECONDS as i64))?)).await
    }

    /// Tira (e apaga) uma one-time prekey do utilizador, se houver. So sai daqui depois de estar
    /// apagada no disco: a mesma nunca e entregue duas vezes, nem que o relay morra a meio.
    pub async fn pop_one_time_prekey(&self, user_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.escrever(move |c| Ok(contas::tirar_prekey(c, &id, agora())?)).await
    }

    /// Quantas one-time prekeys restam (testes e estatisticas).
    pub async fn count_one_time_prekeys(&self, user_id: &str) -> Result<usize, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.ler(move |c| Ok(contas::contar_prekeys(c, &id, agora())?)).await
    }

    pub async fn get_bundle(&self, user_id: &str) -> Result<Option<Vec<u8>>, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.ler(move |c| Ok(contas::bundle(c, &id, agora())?)).await
    }

    /// A conta tem bundle publicado (passou a prova de trabalho e abriu a app nos
    /// ultimos 90 dias)? So estas contas podem escrever no relay alem do registo.
    pub async fn is_registered(&self, user_id: &str) -> Result<bool, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.ler(move |c| Ok(contas::registada(c, &id, agora())?)).await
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
    /// relay, quem chama ainda o tem para o passar a outro.
    pub async fn enqueue_seats(
        &self,
        from: Sender<'_>,
        to: &str,
        sealed_from: &[u8],
        ciphertext: &[u8],
        new_sender: bool,
    ) -> Result<u64, StoreError> {
        self.enqueue_inner(from, to, sealed_from.to_vec(), ciphertext.to_vec(), new_sender, None).await
    }

    /// Mensagem vinda de outro relay da federacao (`federation.rs`): quem envia esta registado
    /// LA (o outro relay ja verificou e aplicou os limites dele); aqui so o destinatario conta.
    pub async fn enqueue_from_peer(&self, to: UserId, sealed_from: Vec<u8>, ciphertext: Vec<u8>, new_sender: bool) -> Result<u64, StoreError> {
        self.enqueue_inner(Sender::Peer, &to, sealed_from, ciphertext, new_sender, None).await
    }

    /// Poe a mensagem na fila. As verificacoes (conta apagada, remetente e destinatario
    /// registados, fila cheia) e a escrita vao na mesma transacao: uma recusa nao grava nada. So
    /// responde com a mensagem ja no disco.
    pub async fn enqueue(
        &self,
        from: Sender<'_>,
        to: UserId,
        sealed_from: Vec<u8>,
        ciphertext: Vec<u8>,
    ) -> Result<u64, StoreError> {
        self.enqueue_inner(from, &to, sealed_from, ciphertext, false, None).await
    }

    /// Esta conta esta a enviar, ate se largar o que isto devolve (ver `direta.rs`).
    pub(crate) fn a_enviar(&self, user_id: &str) -> Ocupada {
        self.disco.direta.a_enviar(Id::de(user_id))
    }

    /// Como `enqueue_seats`, mas quem esta ligado recebe a mensagem sem ela passar pelo disco, se
    /// houver movimento que o justifique (`direta.rs`). `ja`: grava logo (envios seguidos e
    /// chamadas, que nao podem esperar umas pelas outras).
    pub(crate) async fn entregar(
        &self,
        from: Sender<'_>,
        to: &str,
        sealed_from: &[u8],
        ciphertext: &[u8],
        new_sender: bool,
        ja: bool,
    ) -> Result<Entrada, StoreError> {
        let direta = &self.disco.direta;
        let para = Id::de(to);
        let de_par = matches!(from, Sender::Peer);
        // Primeiro contar: `compensa` mede tambem o movimento.
        let pode = direta.compensa()
            && !ja
            && !matches!(from, Sender::Check(_))
            && self.disco.vazias.ver(&para).is_none()
            && crate::limits::UserSlot::any_registered(to)
            && crate::waiters::is_online(to);
        let estava = crate::waiters::is_waiting(to);
        let posta = if pode { direta.por(&para, sealed_from, ciphertext, de_par) } else { None };
        let Some(mut posta) = posta else {
            let id = self.enqueue_seats(from, to, sealed_from, ciphertext, new_sender).await?;
            return Ok(Entrada::NaFila { id, avisada: false });
        };
        crate::latency::queued(posta.id);
        crate::waiters::wake(to);
        if posta.confirmada().await || !posta.a_gravar() {
            return Ok(Entrada::Entregue);
        }
        let gravada = self.enqueue_inner(from, to, sealed_from.to_vec(), ciphertext.to_vec(), new_sender, Some(posta.id)).await;
        if direta.confirmada_a_gravar(posta.id) {
            if let Ok(id) = gravada {
                self.ack_messages(to, &[id]).await?;
            }
            return Ok(Entrada::Entregue);
        }
        Ok(Entrada::NaFila { id: gravada?, avisada: estava })
    }

    async fn enqueue_inner(
        &self,
        from: Sender<'_>,
        to: &str,
        sealed_from: Vec<u8>,
        ciphertext: Vec<u8>,
        new_sender: bool,
        em_memoria: Option<u64>,
    ) -> Result<u64, StoreError> {
        let parte = |tudo: i64| if new_sender { tudo.saturating_mul(NEW_SENDER_QUEUE_PCT) / 100 } else { tudo };
        let total = self.disco.cfg.max_filas_bytes.min(i64::MAX as u64) as i64;
        let limites = filas::Limites {
            mensagens: parte(MAX_QUEUED_MESSAGES_PER_USER as i64),
            bytes: parte(MAX_QUEUED_BYTES_PER_USER),
            total: parte(total),
            bytes_conta_nova: parte(MAX_QUEUED_BYTES_NEW_ACCOUNT),
            folga: total / 100 * QUEUES_ROOMY_PCT,
        };
        let de = match from {
            Sender::Check(f) => Some(Id::de(f)),
            _ => None,
        };
        let para = Id::de(to);
        let prazos = (QUEUE_TTL_SECONDS * 1000, NEVER_READ_QUEUE_TTL_SECONDS * 1000);
        // O id (interno da fila) serve so para confirmar e para medir o tempo de entrega
        // (latency.rs).
        let (vazias, chegou, direta) = (self.disco.vazias.clone(), para.clone(), self.disco.direta.clone());
        self.disco
            .filas
            .escrever_e(
                move |c| filas::por(c, c.contas()?, de.as_ref(), &para, &sealed_from, &ciphertext, limites, agora(), prazos),
                move |r| {
                    vazias.entrou(&chegou);
                    if let Some(id) = em_memoria {
                        direta.gravada(id, r.as_ref().ok().copied());
                    }
                },
            )
            .await
    }

    /// Devolve (SEM apagar) as proximas mensagens da fila, ate `max_bytes`
    /// estimados de payload (para caber num frame Noise).
    pub async fn peek_messages(
        &self,
        user_id: &str,
        max_bytes: usize,
    ) -> Result<Vec<QueuedMessage>, StoreError> {
        let id = Id::de(user_id);
        // Primeiro as que estao so em memoria: quem as enviou esta a espera. So la entram com a
        // fila vazia, por isso nunca passam a frente das que ja ca estavam.
        let diretas = self.disco.direta.proximas(&id, max_bytes);
        if !diretas.is_empty() {
            return Ok(diretas);
        }
        // Quase sempre nao ha nada: so se vai ao disco quando pode haver.
        let Some(entradas) = self.disco.vazias.ver(&id) else { return Ok(Vec::new()) };
        let de = id.clone();
        let proximas = self.disco.filas.ler(move |c| Ok(filas::proximas(c, &de, max_bytes, agora())?)).await?;
        if proximas.is_empty() {
            self.disco.vazias.li_vazia(id, entradas);
        }
        Ok(proximas)
    }

    /// Apaga da fila as mensagens confirmadas (por id). So as que estejam no inicio, ate onde uma
    /// entrega chega, e nunca procura na fila inteira: o que ja foi entregue esta sempre ai,
    /// porque a fila so perde mensagens do inicio. Um id desconhecido e ignorado.
    pub async fn ack_messages(&self, user_id: &str, ids: &[u64]) -> Result<usize, StoreError> {
        Ok(self.ack_messages_ids(user_id, ids).await?.len())
    }

    /// Como `ack_messages`, mas devolve os ids que sairam mesmo da fila (para a
    /// medicao do tempo de entrega nao contar ids repetidos ou alheios).
    pub async fn ack_messages_ids(&self, user_id: &str, ids: &[u64]) -> Result<Vec<u64>, StoreError> {
        self.ack_known(user_id, ids, &mut Vec::new()).await
    }

    /// Confirmacao com os ids que esta ligacao acabou de entregar (`known`): esses apagam-se sem
    /// ver onde estao na fila, e saem de `known`. Os outros seguem as regras de `ack_messages`.
    /// Duas confirmacoes do mesmo id (ex.: uma ligacao antiga e a nova) so o tiram uma vez.
    pub async fn ack_known(&self, user_id: &str, ids: &[u64], known: &mut Vec<u64>) -> Result<Vec<u64>, StoreError> {
        let conta = Id::de(user_id);
        let mut seen = std::collections::HashSet::new();
        let (mut entregues, mut outras, mut diretas) = (Vec::new(), Vec::new(), Vec::new());
        for &id in ids {
            if !seen.insert(id) {
                continue;
            }
            if Direta::e_daqui(id) {
                known.retain(|k| *k != id);
                match self.disco.direta.confirmar(&conta, id) {
                    Confirmacao::Saiu => diretas.push(id),
                    Confirmacao::NaFila(id) => entregues.push(id),
                    Confirmacao::Desconhecida => {}
                }
                continue;
            }
            match known.iter().position(|k| *k == id) {
                Some(i) => entregues.push(known.swap_remove(i)),
                None => outras.push(id),
            }
        }
        if known.is_empty() {
            *known = Vec::new();
        }
        if entregues.is_empty() && outras.is_empty() {
            return Ok(diretas);
        }
        let id = conta;
        let (vazias, de) = (self.disco.vazias.clone(), id.clone());
        let (mut sairam, _) = self
            .disco
            .filas
            .escrever_e(
                move |c| Ok(filas::confirmar(c, &id, &entregues, &outras, agora())?),
                move |r| {
                    if matches!(r, Ok((_, true))) {
                        vazias.ficou_vazia(de);
                    }
                },
            )
            .await?;
        sairam.append(&mut diretas);
        Ok(sairam)
    }
}

/// O que aconteceu a uma mensagem aceite.
pub(crate) enum Entrada {
    /// O destinatario ja a confirmou.
    Entregue,
    /// Esta na fila. `avisada`: o destinatario estava a espera e ja lhe foi enviada.
    NaFila { id: u64, avisada: bool },
}

/// Um trabalho nos dois ficheiros vai ate ao fim, mesmo que quem o pediu feche a ligacao a meio.
async fn ate_ao_fim<T: Send + 'static>(trabalho: impl std::future::Future<Output = Result<T, StoreError>> + Send + 'static) -> Result<T, StoreError> {
    tokio::spawn(trabalho).await.unwrap_or_else(|_| Err(StoreError::Base("trabalho interrompido".into())))
}

impl Disco {
    pub(crate) async fn token(&self, user_id: &str) -> Result<Option<String>, StoreError> {
        let id = Id::de(user_id);
        self.contas.ler(move |c| Ok(contas::ver(c, &id, Dado::Token, agora())?)).await
    }

    /// A Google ou a Apple dizem que este token ja nao serve.
    pub(crate) async fn token_morto(&self, user_id: &str, token: String) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.contas
            .escrever(move |c| {
                if contas::ver(c, &id, Dado::Token, agora())?.as_ref() == Some(&token) {
                    contas::tirar(c, &id, Dado::Token)?;
                }
                Ok(())
            })
            .await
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
// As contas banidas estao em `contas.db` (sem prazo).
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
        self.por_ou_tirar_banimento(user_id, true).await
    }

    pub async fn unban(&self, user_id: &str) -> Result<(), StoreError> {
        self.por_ou_tirar_banimento(user_id, false).await
    }

    async fn por_ou_tirar_banimento(&self, user_id: &str, banir: bool) -> Result<(), StoreError> {
        let vez = self.disco.vez(user_id).await;
        let (disco, id) = (self.disco.clone(), Id::de(user_id));
        ate_ao_fim(async move {
            let _vez = vez;
            let i = id.clone();
            disco.contas.escrever(move |c| Ok(if banir { contas::banir(c, &i) } else { contas::levantar(c, &i) }?)).await?;
            // Se isto parar a meio, o arranque seguinte deita fora a fila das banidas.
            disco
                .filas
                .escrever(move |c| {
                    if banir {
                        filas::esvaziar(c, &id)?;
                    }
                    let (sim, nao) = if banir { (Marca::Banida, Marca::Levantada) } else { (Marca::Levantada, Marca::Banida) };
                    filas::desmarcar(c, &id, nao)?;
                    Ok(filas::marcar(c, &id, sim, daqui_a(BAN_MARK_SECONDS))?)
                })
                .await
        })
        .await
    }

    pub async fn is_banned(&self, user_id: &str) -> Result<bool, StoreError> {
        let id = Id::de(user_id);
        self.disco.contas.ler(move |c| Ok(contas::banida(c, &id)?)).await
    }

    pub async fn list_bans(&self) -> Result<Vec<String>, StoreError> {
        self.disco.contas.ler(|c| Ok(contas::banidas(c)?.iter().map(Id::texto).collect())).await
    }
}

// ------------------------------------------------------------ copia de recuperacao
//
// Bytes cifrados pela app (o relay nao os le). O conteudo fica num ficheiro (`backups.rs`) e aqui
// so o indice (`contas::Copia`: geracao, partes, dona e prazo). As partes a meio do envio, e as
// copias de um relay sem a pasta das copias, ficam em `copia_parte`. De cada conta guarda-se
// tambem o lookup da copia dela, quando mudou (entre relays fica a mais recente, replicas.rs) e
// qual e que esta a meio do envio.

/// De onde vem uma copia que esta a ser gravada.
#[derive(Debug, Clone, Copy)]
enum Carimbo {
    /// Da app, neste relay: conta como alteracao de agora, por 90 dias.
    App,
    /// De outro relay, com a hora e o prazo dele.
    Replica { at: u64, ttl: i64 },
}

impl Store {
    /// O indice de uma copia.
    pub(crate) async fn copia(&self, lookup: &str) -> Result<Option<contas::Copia>, StoreError> {
        let lookup = Id::de(lookup);
        self.disco.contas.ler(move |c| Ok(contas::copia(c, &lookup, agora())?)).await
    }

    /// O lookup da copia desta conta.
    pub(crate) async fn lookup_de(&self, owner: &str) -> Result<Option<String>, StoreError> {
        let id = Id::de(owner);
        self.disco.contas.ler(move |c| Ok(contas::ver::<Id>(c, &id, Dado::Copia, agora())?.map(|l| l.texto()))).await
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
        let (dona, l, g) = (Id::de(owner), Id::de(lookup), generation.to_string());
        self.disco.contas.escrever(move |c| guardar_a_meio(c, &dona, &l, &g, part, &data)).await?;
        if part + 1 != parts {
            return Ok(());
        }
        let mut turn = match &self.backups {
            Some(b) => Some(b.turn().await),
            None => None,
        };
        // Dentro da nossa vez: uma copia de outro relay nunca passa por cima de algo mais recente.
        // Ultima parte: confirma que chegaram todas antes de trocar.
        let (dona, l, g) = (Id::de(owner), Id::de(lookup), generation.to_string());
        let chunks = self
            .disco
            .contas
            .ler(move |c| {
                if let Carimbo::Replica { at, .. } = carimbo {
                    if contas::ver::<i64>(c, &dona, Dado::CopiaEm, agora())?.is_some_and(|local| local as u64 > at) {
                        return Ok(None);
                    }
                }
                contas::partes(c, &l, &g, parts, agora())?.map(Some).ok_or(StoreError::BackupIncomplete)
            })
            .await?;
        let Some(chunks) = chunks else { return Ok(()) };
        // No disco antes de trocar: se falhar, a copia anterior fica como estava e a app volta a
        // tentar.
        if let (Some(b), Some(t)) = (&self.backups, turn.take()) {
            turn = Some(b.write(t, lookup, chunks).await?);
        }
        let ttl = match carimbo {
            Carimbo::App => BACKUP_TTL_SECONDS,
            Carimbo::Replica { ttl, .. } => ttl,
        };
        let (dona, l, g, em_ficheiro) = (Id::de(owner), Id::de(lookup), generation.to_string(), self.backups.is_some());
        let previous_lookup = self
            .disco
            .contas
            .escrever(move |c| {
                let (agora, prazo) = (agora(), dia_da_copia(ttl));
                match contas::copia(c, &l, agora)? {
                    Some(old) if old.geracao != g => contas::tirar_partes(c, &l, &old.geracao)?,
                    _ => {}
                }
                match carimbo {
                    Carimbo::App => crate::replicas::copia_mudou(c, &dona, prazo)?,
                    Carimbo::Replica { at, .. } => contas::guardar(c, &dona, Dado::CopiaEm, at as i64, prazo)?,
                }
                if em_ficheiro {
                    contas::tirar_partes(c, &l, &g)?;
                } else {
                    contas::prazo_das_partes(c, &l, &g, prazo)?;
                }
                contas::guardar_copia(c, &l, &contas::Copia { geracao: g, partes: parts, dona: Some(dona.clone()), expira: prazo })?;
                contas::tirar(c, &dona, Dado::Envio)?;
                let previous: Option<Id> = contas::ver(c, &dona, Dado::Copia, agora)?;
                contas::guardar(c, &dona, Dado::Copia, &l, prazo)?;
                Ok(previous.filter(|p| *p != l).map(|p| p.texto()))
            })
            .await?;
        // O ficheiro "envelhece" o que ja passou do prazo, para a limpeza o apagar na altura.
        if let (Some(b), true) = (&self.backups, ttl < BACKUP_TTL_SECONDS) {
            b.datar(lookup, dia_da_copia(ttl)).await?;
        }
        drop(turn);
        // Palavras novas: a copia das palavras antigas desta conta deixa de servir.
        if let Some(prev) = previous_lookup {
            self.delete_backup_lookup(&prev, owner).await?;
        }
        Ok(())
    }

    /// Uma parte da copia atual: `(partes, dados)`. `None` so quando nao ha mesmo copia: com
    /// indice e sem dados e um erro.
    pub async fn backup_get(&self, lookup: &str, part: u32) -> Result<Option<(u32, Vec<u8>)>, StoreError> {
        let l = Id::de(lookup);
        let na_base = self
            .disco
            .contas
            .ler(move |c| {
                let agora = agora();
                let Some(copia) = contas::copia(c, &l, agora)? else { return Ok(None) };
                let dados = if part < copia.partes { contas::parte(c, &l, &copia.geracao, part, agora)? } else { None };
                Ok(Some((copia.partes, dados)))
            })
            .await?;
        // Primeiro a base: copias que ainda nao passaram para um ficheiro.
        let parts = match na_base {
            None => return Ok(None),
            Some((parts, Some(dados))) => return Ok(Some((parts, dados))),
            Some((parts, None)) => parts,
        };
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

    async fn delete_backup_lookup(&self, lookup: &str, owner: &str) -> Result<(), StoreError> {
        if self.copia(lookup).await?.is_none_or(|c| c.dona != Some(Id::de(owner))) {
            return Ok(());
        }
        // O ficheiro primeiro: se falhar, o indice fica e pode tentar-se outra vez.
        let _turn = match &self.backups {
            Some(b) => Some(b.remove(b.turn().await, lookup).await?),
            None => None,
        };
        let l = Id::de(lookup);
        self.disco.contas.escrever(move |c| Ok(contas::tirar_copia(c, &l)?)).await
    }

    /// Apaga a copia desta conta (pedido da app, conta apagada ou banida).
    /// Falso: nao havia copia, e nada fica gravado.
    pub async fn delete_backup(&self, owner: &str) -> Result<bool, StoreError> {
        if self.lookup_de(owner).await?.is_none() {
            return Ok(false);
        }
        // Fica a marca de apagada, para os outros relays a apagarem tambem.
        self.bk_bump(owner, BACKUP_TTL_SECONDS).await?;
        self.delete_backup_files(owner).await?;
        Ok(true)
    }

    pub(crate) async fn delete_backup_files(&self, owner: &str) -> Result<(), StoreError> {
        if let Some(l) = self.lookup_de(owner).await? {
            self.delete_backup_lookup(&l, owner).await?;
        }
        let id = Id::de(owner);
        self.disco.contas.escrever(move |c| Ok(contas::tirar(c, &id, Dado::Copia)?)).await
    }

    /// A app abriu (registou o bundle): a copia desta conta fica mais 90 dias.
    pub async fn renew_backup(&self, owner: &str) -> Result<(), StoreError> {
        let Some(lookup) = self.lookup_de(owner).await? else { return Ok(()) };
        self.renew_backup_of(owner, &lookup).await
    }

    /// Como `renew_backup`, com o `lookup` ja lido (o registo le-o na mesma transacao).
    pub async fn renew_backup_of(&self, owner: &str, lookup: &str) -> Result<(), StoreError> {
        self.backup_expire_in(owner, lookup, BACKUP_TTL_SECONDS).await
    }

    /// Conta banida: a copia fica mais `BANNED_BACKUP_TTL_SECONDS` e depois sai sozinha. Se o
    /// banimento for levantado, o proximo registo volta a renova-la.
    pub async fn expire_backup_of_banned(&self, owner: &str) -> Result<(), StoreError> {
        let Some(lookup) = self.lookup_de(owner).await? else { return Ok(()) };
        self.bk_bump(owner, BANNED_BACKUP_TTL_SECONDS).await?;
        self.backup_expire_in(owner, &lookup, BANNED_BACKUP_TTL_SECONDS).await
    }

    pub(crate) async fn backup_expire_in(&self, owner: &str, lookup: &str, ttl: i64) -> Result<(), StoreError> {
        let (id, l) = (Id::de(owner), Id::de(lookup));
        let ha_copia = self
            .disco
            .contas
            .escrever(move |c| {
                let (agora, prazo) = (agora(), dia_da_copia(ttl));
                let Some(copia) = contas::copia(c, &l, agora)? else { return Ok(false) };
                contas::prolongar(c, &id, Dado::Copia, agora, prazo)?;
                contas::prolongar(c, &id, Dado::CopiaEm, agora, prazo)?;
                if (copia.expira - prazo).abs() > RENOVAR_MS {
                    contas::prazo_das_partes(c, &l, &copia.geracao, prazo)?;
                    contas::guardar_copia(c, &l, &contas::Copia { expira: prazo, ..copia })?;
                }
                Ok(true)
            })
            .await?;
        if let (true, Some(b)) = (ha_copia, &self.backups) {
            if ttl > BACKUP_TTL_SECONDS - 86_400 {
                // App aberta: uma copia que ainda esteja na base passa para um ficheiro. A data do
                // ficheiro acerta-a a limpeza, no dia seguinte (`sweep_backups`).
                self.backup_move(b, lookup).await?;
            } else {
                // Banida: o ficheiro envelhece, para a limpeza o apagar quando o indice expirar.
                b.datar(lookup, dia_da_copia(ttl)).await?;
            }
        }
        Ok(())
    }
}

/// Guarda uma parte por 1 hora, se a copia nao for de outra conta. Uma so copia a meio por conta:
/// a anterior que ficou por acabar sai aqui.
fn guardar_a_meio(c: &rusqlite::Connection, dona: &Id, lookup: &Id, geracao: &str, parte: u32, dados: &[u8]) -> Result<(), StoreError> {
    let (agora, prazo) = (agora(), daqui_a(BACKUP_STAGE_TTL_SECONDS));
    if contas::copia(c, lookup, agora)?.and_then(|k| k.dona).is_some_and(|d| d != *dona) {
        return Err(StoreError::BackupNotOwner);
    }
    let envio = format!("{}:{geracao}", lookup.texto());
    let anterior: Option<String> = contas::ver(c, dona, Dado::Envio, agora)?;
    if anterior.as_ref() != Some(&envio) {
        if let Some((l, g)) = anterior.as_deref().and_then(|a| a.split_once(':')) {
            // A copia ja publicada nunca sai daqui.
            let l = Id::de(l);
            if contas::copia(c, &l, agora)?.is_none_or(|k| k.geracao != g) {
                contas::tirar_partes(c, &l, g)?;
            }
        }
        contas::guardar(c, dona, Dado::Envio, &envio, prazo)?;
    }
    Ok(contas::guardar_parte(c, lookup, geracao, parte, dados, prazo)?)
}

// ------------------------------------------------------------ premium
//
// Ate quando cada conta tem premium esta em `contas.db` (a linha sai 30 dias depois do fim). No
// Redis fica o interruptor:
//   {p}:premium_enforce     "1" = bloqueio ligado (0.9.21); ausente = desligado
//   {p}:premium_enforce_at  quando o operador decidiu (ms)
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
    pub async fn premium_allows(&self, user_id: &str) -> Result<bool, StoreError> {
        Ok(!self.premium_enforced().await? || self.premium_until(user_id).await? > now_ms())
    }

    pub async fn premium_until(&self, user_id: &str) -> Result<u64, StoreError> {
        let id = Id::de(user_id);
        Ok(self.disco.contas.ler(move |c| Ok(contas::premium(c, &id, agora())?)).await?.unwrap_or(0))
    }

    /// Da premium ate `until_ms` (0 tira).
    pub async fn set_premium(&self, user_id: &str, until_ms: u64) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco
            .contas
            .escrever(move |c| match until_ms {
                0 => Ok(contas::tirar_premium(c, &id)?),
                ate => {
                    let expira = i64::try_from(ate.max(now_ms())).unwrap_or(i64::MAX).saturating_add(30 * 86_400 * 1000);
                    Ok(contas::guardar_premium(c, &id, ate, expira)?)
                }
            })
            .await
    }

    pub async fn list_premium(&self) -> Result<Vec<crate::protocol::PremiumEntry>, StoreError> {
        let lista = self.disco.contas.ler(|c| Ok(contas::todos_premium(c, agora())?)).await?;
        Ok(lista.iter().map(|(id, until_ms)| crate::protocol::PremiumEntry { user_id: id.texto(), until_ms: *until_ms }).collect())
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
    /// Conta deste relay por verificar: ve-se se tem bundle na mesma transacao da escrita.
    Check(&'a str),
    /// Conta deste relay ja verificada nesta ligacao (na autenticacao ou no registo).
    Registered,
    /// Outro relay da federacao: ja verificou o remetente do lado dele.
    Peer,
}

/// Federacao (fase 1, `federation.rs`): o que este relay sabe de uma conta.
impl Store {
    /// Estado de uma conta NESTE relay, para responder a outro relay.
    pub async fn fed_estado(&self, user_id: &str) -> Result<crate::federation::Estado, StoreError> {
        use crate::federation::Estado;
        let id = Id::de(user_id);
        let i = id.clone();
        let (banida, tenho, por_verificar) = self
            .disco
            .contas
            .ler(move |c| {
                let agora = agora();
                Ok((contas::banida(c, &i)?, contas::registada(c, &i, agora)?, contas::ver::<i64>(c, &i, Dado::PorVerificar, agora)?.is_some()))
            })
            .await?;
        Ok(match (banida, tenho, por_verificar) {
            (true, _, _) => Estado::Banida,
            (_, true, true) => Estado::TenhoPorVerificar,
            (_, true, false) => Estado::Tenho,
            _ if self.disco.filas.ler(move |c| Ok(filas::marcada(c, &id, Marca::Apagada, agora())?)).await? => Estado::Apagada,
            _ => Estado::NaoTenho,
        })
    }

    /// Conta registada sem resposta de algum relay (opcao A1): fica para verificar
    /// quando ele voltar. A marca dura o mesmo que o bundle.
    pub async fn fed_marcar_por_verificar(&self, user_id: &str) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco
            .contas
            .escrever(move |c| {
                contas::guardar(c, &id, Dado::PorVerificar, 1, dia_daqui_a(BUNDLE_TTL_SECONDS as i64))?;
                Ok(contas::lista_por(c, contas::VERIFICAR, &id)?)
            })
            .await
    }

    /// As primeiras `max` contas por verificar.
    pub async fn fed_por_verificar(&self, max: usize) -> Result<Vec<String>, StoreError> {
        self.lista(contas::VERIFICAR, max).await
    }

    pub(crate) async fn lista(&self, qual: &'static str, max: usize) -> Result<Vec<String>, StoreError> {
        self.disco.contas.ler(move |c| Ok(contas::lista_ver(c, qual, max.max(1))?.iter().map(Id::texto).collect())).await
    }

    /// Verificada: nenhum outro relay tem a conta.
    pub async fn fed_verificado(&self, user_id: &str) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco
            .contas
            .escrever(move |c| {
                contas::tirar(c, &id, Dado::PorVerificar)?;
                Ok(contas::lista_tirar(c, contas::VERIFICAR, &id)?)
            })
            .await
    }

    /// Deita fora as mensagens por entregar a uma conta (banida noutro relay).
    pub async fn esvaziar_fila(&self, user_id: &str) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco.filas.escrever(move |c| Ok(filas::esvaziar(c, &id)?)).await
    }

    /// A conta ja estava noutro relay: este deixa de a ter (bundle, one-time prekeys e
    /// campainha). A fila fica (expira sozinha; a fase 2 encaminha-a). Sem marca de conta
    /// apagada: a conta continua viva, so que no outro relay.
    pub async fn fed_largar(&self, user_id: &str) -> Result<(), StoreError> {
        let id = Id::de(user_id);
        self.disco
            .contas
            .escrever(move |c| {
                contas::largar(c, &id)?;
                contas::tirar(c, &id, Dado::PorVerificar)?;
                Ok(contas::lista_tirar(c, contas::VERIFICAR, &id)?)
            })
            .await
    }
}
