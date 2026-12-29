//! Anexos (imagens e GIFs) guardados no disco do relay, no maximo 24 horas.
//!
//! O relay continua cego: o ficheiro chega JA CIFRADO pelo telemovel de quem
//! envia, com uma chave aleatoria que so viaja dentro de uma mensagem do Double
//! Ratchet. O relay guarda bytes opacos e so sabe o tamanho (arredondado pelo
//! cliente para esconder o valor exato) e quando foi enviado e descarregado.
//!
//! Fluxo:
//!   1. `BlobCreate { size }`  -> `BlobCreated { blob_id, token }` (id e token aleatorios)
//!   2. `BlobPut { blob_id, token, offset, data }`, por ordem, ate `size` bytes.
//!      Repetir um bloco ja recebido e inofensivo (retomar depois de uma falha
//!      de rede); `BlobInfo` diz quantos bytes ja chegaram.
//!   3. O destinatario faz `BlobGet { blob_id, offset }` ate ao fim e depois
//!      `BlobDelete { blob_id }`. O ficheiro e apagado logo.
//!      Um envio tem 2 horas no maximo (`MAX_UPLOAD`) e perde o lugar com 15
//!      minutos parado (`UNFINISHED_TTL`).
//!   4. O que ninguem descarregar e apagado ao fim de 24 horas (TTL no Redis e
//!      limpeza periodica do disco, `sweep_blobs`).
//!
//! Privacidade: o `blob_id` e uma capacidade de 128 bits (quem o conhece pode ler
//! e apagar). O relay NAO guarda quem criou cada ficheiro: so o hash do token de
//! escrita. Para limitar abusos conta, so em memoria, quantos bytes cada utilizador
//! enviou hoje (`limits::Diarios`), sem ligacao aos ficheiros.

use crate::limits::Diario;
use crate::relogio::Relogio;
use crate::store::{Store, StoreError};
use base64::Engine;
use redis::AsyncCommands;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use thiserror::Error;

/// Bytes de ficheiro por pedido/resposta. Em base64 dentro do JSON fica com
/// ~55 KB, o que cabe numa mensagem Noise (65 535 bytes).
pub const BLOB_CHUNK: usize = 40 * 1024;
/// Maior ficheiro aceite: 25 MiB de imagem + arredondamento + etiquetas AEAD.
pub const MAX_BLOB_BYTES: u64 = 27 * 1024 * 1024;
/// Um envio parado ha mais disto deixa de ter lugar reservado.
pub const UNFINISHED_TTL: Duration = Duration::from_secs(15 * 60);
/// Um envio tem de acabar dentro deste tempo, contado desde que foi criado.
pub const MAX_UPLOAD: Duration = Duration::from_secs(2 * 60 * 60);
/// Um anexo pode ser descarregado ate perfazer este numero de vezes o seu tamanho (grupo de 10
/// com repeticoes de blocos).
pub const MAX_DOWNLOADS: u64 = 15;

#[derive(Clone, Debug)]
pub struct BlobConfig {
    /// Pasta dos ficheiros (so o relay le e escreve, 0700).
    pub dir: PathBuf,
    /// Quanto tempo um ficheiro espera para ser descarregado (24 h).
    pub ttl: Duration,
    /// Espaco maximo ocupado por anexos no disco.
    pub max_total_bytes: u64,
    /// Bytes que cada utilizador pode enviar por dia (anti-abuso).
    pub max_user_bytes_per_day: u64,
    /// O mesmo para contas sem premium ou com menos de 7 dias.
    pub max_free_user_bytes_per_day: u64,
    /// Parte de `max_total_bytes` (em %) que as contas sem premium ou com menos de 24 horas podem
    /// ocupar.
    pub free_share_pct: u64,
    /// O mesmo para todas as contas com menos de 7 dias juntas (nunca menos do que `free_share_pct`).
    pub recent_share_pct: u64,
    /// Espaco que fica sempre livre no disco (para o sistema, o Redis e os registos):
    /// abaixo disto, o relay recusa anexos novos mesmo sem chegar a `max_total_bytes`.
    pub min_free_bytes: u64,
    /// Folga da limpeza: um ficheiro sem registo no Redis so e apagado depois
    /// disto (o registo e criado logo a seguir ao ficheiro), e um ficheiro so e
    /// apagado por idade depois de `ttl + grace`.
    pub grace: Duration,
    /// As horas (os testes adiantam-nas).
    pub relogio: Relogio,
}

impl BlobConfig {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self {
            dir: dir.into(),
            ttl: Duration::from_secs(24 * 60 * 60),
            max_total_bytes: 2 * 1024 * 1024 * 1024,
            max_user_bytes_per_day: 1024 * 1024 * 1024,
            max_free_user_bytes_per_day: 20 * 1024 * 1024,
            free_share_pct: 25,
            recent_share_pct: 75,
            grace: Duration::from_secs(600),
            min_free_bytes: 1024 * 1024 * 1024,
            relogio: Relogio::default(),
        }
    }
}

pub(crate) struct Blobs {
    cfg: BlobConfig,
    /// Espaco reservado no disco, ficheiro a ficheiro. `sweep_blobs` acerta-o com o disco.
    espaco: Mutex<Espaco>,
    /// Bytes ja entregues de cada anexo (so em memoria).
    served: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    /// As escritas sao curtas (40 KB); uma de cada vez evita dois pedidos a
    /// escrever no mesmo ficheiro ao mesmo tempo.
    write_lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Debug, Error)]
pub enum BlobError {
    #[error("anexos desativados neste relay")]
    Disabled,
    #[error("tamanho invalido")]
    BadSize,
    #[error("sem espaco para anexos")]
    NoSpace,
    #[error("limite diario de anexos atingido")]
    Quota,
    #[error("anexo inexistente ou expirado")]
    NotFound,
    #[error("sem permissao")]
    Forbidden,
    #[error("posicao invalida")]
    BadOffset,
    #[error("anexo ainda incompleto")]
    Incomplete,
    #[error("pedido invalido")]
    BadRequest,
    #[error("erro de disco")]
    Io(#[from] std::io::Error),
    #[error("erro interno: {0}")]
    Store(#[from] StoreError),
}

impl From<redis::RedisError> for BlobError {
    fn from(e: redis::RedisError) -> Self {
        BlobError::Store(StoreError::Redis(e))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlobStatus {
    pub size: u64,
    pub received: u64,
    pub complete: bool,
}

pub fn is_valid_blob_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn random_hex16() -> String {
    let mut b = [0u8; 16];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn token_hash(token: &str) -> String {
    Sha256::digest(token.as_bytes()).iter().map(|x| format!("{x:02x}")).collect()
}

/// Comparacao sem atalhos (o tempo nao depende de onde os textos diferem).
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

impl Blobs {
    pub(crate) fn new(cfg: BlobConfig) -> std::io::Result<Self> {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&cfg.dir)?;
        Ok(Self {
            cfg,
            espaco: Default::default(),
            served: Default::default(),
            write_lock: Default::default(),
        })
    }

    fn path(&self, id: &str) -> PathBuf {
        self.cfg.dir.join(id)
    }

    fn espaco(&self) -> std::sync::MutexGuard<'_, Espaco> {
        self.espaco.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Conta `bytes` entregues do anexo. `false`: ja passou do limite de descargas.
    fn serve(&self, id: &str, size: u64, bytes: u64) -> bool {
        let mut served = self.served.lock().unwrap_or_else(|e| e.into_inner());
        let total = served.entry(id.to_string()).or_insert(0);
        if *total >= size.saturating_mul(MAX_DOWNLOADS) {
            return false;
        }
        *total += bytes;
        true
    }

    fn forget_served(&self, id: &str) {
        self.served.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }
}

/// Os limites que se aplicam a quem envia um anexo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Remetente {
    /// Conta com 7 dias ou mais.
    Normal,
    /// Sem premium, com o bloqueio ligado.
    SemPremium,
    /// Conta com menos de 24 horas.
    PrimeiroDia,
    /// Conta com menos de 7 dias.
    PrimeiraSemana,
}

/// Em que soma conta o espaco de um anexo, alem do total.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Parte {
    Nenhuma,
    /// Contas sem premium ou com menos de 24 horas.
    Pequena,
    /// Contas entre 24 horas e 7 dias.
    Media,
}

impl Parte {
    fn de(r: Remetente) -> Self {
        match r {
            Remetente::Normal => Parte::Nenhuma,
            Remetente::SemPremium | Remetente::PrimeiroDia => Parte::Pequena,
            Remetente::PrimeiraSemana => Parte::Media,
        }
    }

    /// Como fica no campo `free` do registo. A versao anterior so conhece o "1": para ela, o "2" e um
    /// anexo normal.
    fn texto(self) -> &'static str {
        match self {
            Parte::Nenhuma => "0",
            Parte::Pequena => "1",
            Parte::Media => "2",
        }
    }

    fn ler(texto: Option<&str>) -> Self {
        match texto {
            Some("1") => Parte::Pequena,
            Some("2") => Parte::Media,
            _ => Parte::Nenhuma,
        }
    }
}

/// O lugar de um ficheiro no disco.
#[derive(Clone, Copy)]
struct Reserva {
    /// Tamanho declarado.
    size: u64,
    parte: Parte,
    /// Bytes que ja estao no disco.
    chegou: u64,
    /// Ate quando o envio tem de acabar (ms); `None`: ja acabou.
    prazo: Option<u64>,
}

/// Os limites do espaco para um anexo novo.
struct Limites {
    max: u64,
    /// Para a parte pequena sozinha (`None`: nao se aplica a este anexo).
    max_pequena: Option<u64>,
    /// Para a pequena e a media juntas (`None`: nao se aplica a este anexo).
    max_media: Option<u64>,
    /// O que se pode ainda ocupar no disco (`None`: nao se sabe).
    livre: Option<u64>,
}

/// As reservas e as somas. Cada ficheiro entra e sai uma so vez, sempre com o trinco fechado:
/// largar um anexo enquanto a limpeza corre nunca desacerta a conta.
#[derive(Default)]
struct Espaco {
    reservas: std::collections::HashMap<String, Reserva>,
    total: u64,
    /// As partes de `total` com limite proprio (ver `Parte`).
    pequena: u64,
    media: u64,
    /// A parte de `total` que ainda nao chegou ao disco.
    por_chegar: u64,
}

impl Espaco {
    /// `false`: nao cabe (nada fica reservado). No disco conta tambem o que ja foi prometido a
    /// outros envios e ainda nao chegou.
    fn reservar(&mut self, id: &str, r: Reserva, l: &Limites) -> bool {
        if self.total.saturating_add(r.size) > l.max
            || l.max_pequena.is_some_and(|max| self.pequena.saturating_add(r.size) > max)
            || l.max_media.is_some_and(|max| (self.pequena + self.media).saturating_add(r.size) > max)
            || l.livre.is_some_and(|livre| self.por_chegar.saturating_add(r.size) > livre)
        {
            return false;
        }
        self.por(id, r);
        true
    }

    fn soma(&mut self, parte: Parte) -> Option<&mut u64> {
        match parte {
            Parte::Nenhuma => None,
            Parte::Pequena => Some(&mut self.pequena),
            Parte::Media => Some(&mut self.media),
        }
    }

    fn por(&mut self, id: &str, r: Reserva) {
        self.largar(id);
        self.total += r.size;
        self.por_chegar += r.size.saturating_sub(r.chegou);
        if let Some(soma) = self.soma(r.parte) {
            *soma += r.size;
        }
        self.reservas.insert(id.to_string(), r);
    }

    fn largar(&mut self, id: &str) {
        if let Some(r) = self.reservas.remove(id) {
            self.total -= r.size;
            self.por_chegar -= r.size.saturating_sub(r.chegou);
            if let Some(soma) = self.soma(r.parte) {
                *soma -= r.size;
            }
        }
    }

    /// Chegaram mais bytes de um ficheiro que ainda tem lugar.
    fn chegou(&mut self, id: &str, bytes: u64, prazo: Option<u64>) {
        if let Some(r) = self.reservas.get(id).copied() {
            self.por(id, Reserva { chegou: bytes, prazo, ..r });
        }
    }

    fn fora_do_prazo(&self, id: &str, agora: u64) -> bool {
        self.reservas.get(id).and_then(|r| r.prazo).is_some_and(|p| p <= agora)
    }
}

struct Meta {
    size: u64,
    token_hash: String,
    complete: bool,
    /// Quando o envio foi criado (ms); `None` nos que ja estavam a meio antes de isto se guardar.
    desde: Option<u64>,
}

/// Ate quando um envio criado em `desde` tem de acabar.
fn prazo(desde: u64) -> u64 {
    desde.saturating_add(MAX_UPLOAD.as_millis() as u64)
}

impl Store {
    fn blobs(&self) -> Result<&Blobs, BlobError> {
        self.blobs.as_ref().ok_or(BlobError::Disabled)
    }

    /// Bytes reservados para anexos neste momento.
    pub fn blobs_reserved(&self) -> u64 {
        self.blobs.as_ref().map_or(0, |b| b.espaco().total)
    }

    fn blob_key(&self, id: &str) -> String {
        format!("{}:blob:{}", self.key_prefix, id)
    }

    async fn blob_meta(&self, id: &str) -> Result<Meta, BlobError> {
        if !is_valid_blob_id(id) {
            return Err(BlobError::BadRequest);
        }
        let mut conn = self.connection().await?;
        let m: std::collections::HashMap<String, String> = conn.hgetall(self.blob_key(id)).await?;
        let size = m.get("size").and_then(|s| s.parse().ok()).ok_or(BlobError::NotFound)?;
        Ok(Meta {
            size,
            token_hash: m.get("token").cloned().unwrap_or_default(),
            complete: m.get("complete").map(|v| v == "1").unwrap_or(false),
            desde: m.get("desde").and_then(|s| s.parse().ok()),
        })
    }

    /// Segundos que o registo de um envio por acabar ainda dura sem receber nada.
    fn blob_espera(&self, blobs: &Blobs, prazo: u64) -> i64 {
        let resto = Duration::from_millis(prazo.saturating_sub(blobs.cfg.relogio.agora_ms()));
        blobs.cfg.ttl.min(UNFINISHED_TTL).min(resto).as_secs().max(1) as i64
    }

    /// Reserva espaco para um ficheiro de `size` bytes enviado por `owner`.
    pub async fn blob_create(&self, owner: &str, size: u64) -> Result<(String, String), BlobError> {
        self.blob_create_as(owner, size, Remetente::Normal).await
    }

    /// Como `blob_create`, com a quota e o espaco de quem envia.
    pub async fn blob_create_as(&self, owner: &str, size: u64, quem: Remetente) -> Result<(String, String), BlobError> {
        let blobs = self.blobs()?;
        if size == 0 || size > MAX_BLOB_BYTES {
            return Err(BlobError::BadSize);
        }
        let parte_de = |pct: u64| blobs.cfg.max_total_bytes / 100 * pct;
        let pequena = blobs.cfg.free_share_pct;
        let limites = Limites {
            max: blobs.cfg.max_total_bytes,
            max_pequena: matches!(quem, Remetente::SemPremium | Remetente::PrimeiroDia).then(|| parte_de(pequena)),
            // Tambem no primeiro dia: o resto do espaco fica sempre para contas com mais de 7 dias.
            max_media: matches!(quem, Remetente::PrimeiroDia | Remetente::PrimeiraSemana).then(|| parte_de(blobs.cfg.recent_share_pct.max(pequena))),
            livre: free_bytes(&blobs.cfg.dir).map(|b| b.saturating_sub(blobs.cfg.min_free_bytes)),
        };
        if limites.livre.is_some_and(|livre| livre < size) {
            return Err(BlobError::NoSpace);
        }
        let mut conn = self.connection().await?;
        let max_dia = match quem {
            Remetente::Normal => blobs.cfg.max_user_bytes_per_day,
            Remetente::SemPremium | Remetente::PrimeiroDia => blobs.cfg.max_free_user_bytes_per_day,
            // Nunca mais do que depois dos 7 dias.
            Remetente::PrimeiraSemana => blobs.cfg.max_free_user_bytes_per_day.min(blobs.cfg.max_user_bytes_per_day),
        };
        let parte = Parte::de(quem);
        if !self.diarios.gastar(Diario::Anexos, owner, size, max_dia) {
            return Err(BlobError::Quota);
        }
        let id = random_hex16();
        let token = random_hex16();
        let path = blobs.path(&id);
        let desfazer = |e: BlobError| {
            apagado(&path);
            blobs.espaco().largar(&id);
            self.diarios.devolver(Diario::Anexos, owner, size);
            e
        };
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        // O ficheiro antes da reserva: uma reserva sem ficheiro e sempre uma sobra (`sweep_blobs`).
        opts.open(&path).map_err(|e| desfazer(e.into()))?;
        let desde = blobs.cfg.relogio.agora_ms();
        if !blobs.espaco().reservar(&id, Reserva { size, parte, chegou: 0, prazo: Some(prazo(desde)) }, &limites) {
            return Err(desfazer(BlobError::NoSpace));
        }
        let key = self.blob_key(&id);
        redis::pipe()
            .hset_multiple(
                &key,
                &[
                    ("size", size.to_string()),
                    ("token", token_hash(&token)),
                    ("complete", "0".to_string()),
                    ("free", parte.texto().to_string()),
                    ("desde", desde.to_string()),
                ],
            )
            .ignore()
            .expire(&key, self.blob_espera(blobs, prazo(desde)))
            .ignore()
            .query_async::<_, ()>(&mut conn)
            .await
            .map_err(|e| desfazer(e.into()))?;
        Ok((id, token))
    }

    /// Acrescenta um bloco. Tem de comecar onde o ficheiro acaba; um bloco que
    /// ja tinha chegado (reenvio depois de uma falha) e aceite sem mudar nada. Passado o prazo do
    /// envio, e como se o anexo ja nao existisse.
    pub async fn blob_put(&self, id: &str, token: &str, offset: u64, data_b64: &str) -> Result<BlobStatus, BlobError> {
        let blobs = self.blobs()?;
        let meta = self.blob_meta(id).await?;
        if !same(&token_hash(token), &meta.token_hash) {
            return Err(BlobError::Forbidden);
        }
        // Um envio que ja estava a meio quando o relay foi atualizado conta desde agora.
        let agora = blobs.cfg.relogio.agora_ms();
        let ate = prazo(meta.desde.unwrap_or(agora));
        if !meta.complete && ate <= agora {
            return Err(BlobError::NotFound);
        }
        if data_b64.len() > BLOB_CHUNK.div_ceil(3) * 4 {
            return Err(BlobError::BadSize);
        }
        let data = b64().decode(data_b64).map_err(|_| BlobError::BadRequest)?;
        if data.is_empty() || data.len() > BLOB_CHUNK {
            return Err(BlobError::BadSize);
        }
        let end = offset.checked_add(data.len() as u64).ok_or(BlobError::BadOffset)?;
        if end > meta.size {
            return Err(BlobError::BadSize);
        }
        // Fora das threads do relay: o `sync_all` de um ficheiro grande pode demorar. O trinco vai
        // com a tarefa, que acaba mesmo que a ligacao caia a meio.
        let trinco = blobs.write_lock.clone().lock_owned().await;
        let (path, size) = (blobs.path(id), meta.size);
        let (_trinco, escrita) = tokio::task::spawn_blocking(move || {
            let r = acrescentar(&path, offset, &data, size);
            (trinco, r)
        })
        .await
        .map_err(|_| tarefa())?;
        let (received, escreveu) = escrita?;
        let complete = received == size;
        blobs.espaco().chegou(id, received, (!complete).then_some(ate));
        let mut conn = self.connection().await?;
        let key = self.blob_key(id);
        if complete && (escreveu || !meta.complete) {
            // Acabou de chegar: fica o prazo inteiro a espera de quem o descarregue.
            redis::pipe()
                .hset_multiple(&key, &[("complete", "1"), ("desde", "0")])
                .ignore()
                .expire(&key, blobs.cfg.ttl.as_secs() as i64)
                .ignore()
                .query_async::<_, ()>(&mut conn)
                .await?;
        } else if escreveu {
            let mut p = redis::pipe();
            if meta.desde.is_none() {
                p.hset(&key, "desde", agora).ignore();
            }
            p.expire(&key, self.blob_espera(blobs, ate)).ignore().query_async::<_, ()>(&mut conn).await?;
        }
        Ok(BlobStatus { size, received, complete })
    }

    /// Quantos bytes ja chegaram (para retomar um envio interrompido).
    pub async fn blob_info(&self, id: &str) -> Result<BlobStatus, BlobError> {
        let blobs = self.blobs()?;
        let meta = self.blob_meta(id).await?;
        if !meta.complete && meta.desde.is_some_and(|d| prazo(d) <= blobs.cfg.relogio.agora_ms()) {
            return Err(BlobError::NotFound);
        }
        let path = blobs.path(id);
        let received = tokio::task::spawn_blocking(move || std::fs::metadata(path).map(|m| m.len()))
            .await
            .map_err(|_| tarefa())?
            .map_err(|_| BlobError::NotFound)?;
        Ok(BlobStatus { size: meta.size, received, complete: meta.complete && received == meta.size })
    }

    /// Um bloco de um ficheiro completo, a partir de `offset`.
    pub async fn blob_get(&self, id: &str, offset: u64) -> Result<(u64, Vec<u8>), BlobError> {
        let blobs = self.blobs()?;
        let meta = self.blob_meta(id).await?;
        if !meta.complete {
            return Err(BlobError::Incomplete);
        }
        if offset >= meta.size {
            return Err(BlobError::BadOffset);
        }
        let len = (meta.size - offset).min(BLOB_CHUNK as u64) as usize;
        if !blobs.serve(id, meta.size, len as u64) {
            return Err(BlobError::NotFound);
        }
        let path = blobs.path(id);
        let data = tokio::task::spawn_blocking(move || -> std::io::Result<Vec<u8>> {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(path)?;
            f.seek(SeekFrom::Start(offset))?;
            let mut buf = vec![0u8; len];
            f.read_exact(&mut buf)?;
            Ok(buf)
        })
        .await
        .map_err(|_| tarefa())?
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { BlobError::NotFound } else { BlobError::Io(e) })?;
        Ok((meta.size, data))
    }

    /// Apaga ja o ficheiro (o destinatario ja o tem). Apagar um que ja nao
    /// existe nao e erro.
    pub async fn blob_delete(&self, id: &str) -> Result<(), BlobError> {
        let blobs = self.blobs()?;
        if !is_valid_blob_id(id) {
            return Err(BlobError::BadRequest);
        }
        let mut conn = self.connection().await?;
        conn.del::<_, ()>(self.blob_key(id)).await?;
        blobs.forget_served(id);
        // O ficheiro antes do espaco: a limpeza so conta ficheiros que ainda existem.
        if apagado(&blobs.path(id)) {
            blobs.espaco().largar(id);
        }
        Ok(())
    }

    /// Apaga um envio que nao acabou dentro do prazo. `false`: afinal acabou (ou nao se apagou).
    async fn blob_fora_do_prazo(&self, blobs: &Blobs, id: &str) -> Result<bool, BlobError> {
        // Com o trinco da escrita: o ultimo bloco pode estar a chegar neste momento.
        let _trinco = blobs.write_lock.lock().await;
        let mut conn = self.connection().await?;
        let key = self.blob_key(id);
        let acabou: Option<String> = conn.hget(&key, "complete").await?;
        if acabou.as_deref() == Some("1") || !apagado(&blobs.path(id)) {
            return Ok(false);
        }
        blobs.espaco().largar(id);
        conn.del::<_, ()>(&key).await?;
        Ok(true)
    }

    /// Um envio por acabar sem hora de inicio passa a te-la. O prazo do registo fica como estava.
    async fn blob_marcar_inicio(&self, blobs: &Blobs, id: &str, agora: u64) -> Result<(), BlobError> {
        let _trinco = blobs.write_lock.lock().await;
        let mut conn = self.connection().await?;
        let key = self.blob_key(id);
        let (acabou, desde, ttl): (Option<String>, Option<u64>, i64) =
            redis::pipe().hget(&key, "complete").hget(&key, "desde").ttl(&key).query_async(&mut conn).await?;
        if acabou.as_deref() == Some("0") && desde.is_none() && ttl > 0 {
            redis::pipe().hset(&key, "desde", agora).ignore().expire(&key, ttl).ignore().query_async::<_, ()>(&mut conn).await?;
        }
        Ok(())
    }

    /// Limpeza periodica: apaga ficheiros expirados, sem registo no Redis ou de envios que nao
    /// acabaram a tempo, e acerta o espaco ocupado com o disco. Devolve (ficheiros apagados, bytes reservados).
    pub async fn sweep_blobs(&self) -> Result<(u64, u64), BlobError> {
        let blobs = self.blobs()?;
        // Reservas anteriores a listagem: as que ja nao tiverem ficheiro saem no fim.
        let antes: Vec<String> = blobs.espaco().reservas.keys().cloned().collect();
        let agora = blobs.cfg.relogio.agora_ms();
        let entries: Vec<(String, PathBuf, Duration, u64)> = {
            let mut v = Vec::new();
            for e in std::fs::read_dir(&blobs.cfg.dir)? {
                let e = e?;
                let name = e.file_name().to_string_lossy().into_owned();
                if !is_valid_blob_id(&name) {
                    continue; // nao e nosso: nao mexe
                }
                let (age, len) = e.metadata().map(|m| (idade(&m, agora), m.len())).unwrap_or_default();
                v.push((name, e.path(), age, len));
            }
            v
        };
        let mut conn = self.connection().await?;
        let mut removed = 0u64;
        let mut alive = std::collections::HashSet::new();
        for (id, path, age, len) in entries {
            let key = self.blob_key(&id);
            let (size, free, complete, desde): (Option<u64>, Option<String>, Option<String>, Option<u64>) = redis::pipe()
                .hget(&key, "size")
                .hget(&key, "free")
                .hget(&key, "complete")
                .hget(&key, "desde")
                .query_async(&mut conn)
                .await?;
            let por_acabar = size.is_some() && complete.as_deref() != Some("1");
            // Ja estava a meio antes de se guardar quando comecou: conta desde agora.
            if por_acabar && desde.is_none() {
                self.blob_marcar_inicio(blobs, &id, agora).await?;
            }
            let ate = por_acabar.then(|| prazo(desde.unwrap_or(agora)));
            if (ate.is_some_and(|p| p <= agora) || blobs.espaco().fora_do_prazo(&id, agora)) && self.blob_fora_do_prazo(blobs, &id).await? {
                removed += 1;
                continue;
            }
            let too_old = age > blobs.cfg.ttl + blobs.cfg.grace;
            let orphan = size.is_none() && age >= blobs.cfg.grace;
            if too_old || orphan {
                if apagado(&path) {
                    removed += 1;
                    blobs.espaco().largar(&id);
                }
                let _: u64 = conn.del(&key).await?;
            } else {
                if let Some(size) = size {
                    // So falta aqui o que ja ca estava quando o relay arrancou.
                    let mut espaco = blobs.espaco();
                    if !espaco.reservas.contains_key(&id) && path.exists() {
                        espaco.por(&id, Reserva { size, parte: Parte::ler(free.as_deref()), chegou: len.min(size), prazo: ate });
                    }
                }
                alive.insert(id);
            }
        }
        for id in antes.iter().filter(|id| !alive.contains(*id)) {
            if !blobs.path(id).exists() {
                blobs.espaco().largar(id);
            }
        }
        let used = blobs.espaco().total;
        blobs.served.lock().unwrap_or_else(|e| e.into_inner()).retain(|id, _| alive.contains(id));
        Ok((removed, used))
    }
}

/// Espaco livre no disco onde esta `dir` (o que um processo sem privilegios pode usar).
#[cfg(unix)]
pub(crate) fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` so escreve na estrutura que lhe passamos; o caminho e uma
    // string C valida que vive ate ao fim da chamada.
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut s) } != 0 {
        return None;
    }
    Some((s.f_bavail as u64).saturating_mul(s.f_frsize as u64))
}

#[cfg(not(unix))]
pub(crate) fn free_bytes(_dir: &Path) -> Option<u64> {
    None
}

/// Apaga o ficheiro. Verdadeiro se ja nao existe.
fn apagado(path: &Path) -> bool {
    match std::fs::remove_file(path) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    }
}

/// Ha quanto tempo nao se escreve no ficheiro.
fn idade(m: &std::fs::Metadata, agora_ms: u64) -> Duration {
    let mudou = m.modified().ok().and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
    mudou.and_then(|t| Duration::from_millis(agora_ms).checked_sub(t)).unwrap_or_default()
}

fn tarefa() -> BlobError {
    BlobError::Io(std::io::Error::other("tarefa"))
}

/// Acrescenta `data` ao ficheiro, que tem de acabar em `offset`. Devolve quantos bytes ficaram e
/// se escreveu alguma coisa (um bloco que ja tinha chegado nao muda nada).
fn acrescentar(path: &Path, offset: u64, data: &[u8], size: u64) -> Result<(u64, bool), BlobError> {
    use std::io::Write;
    let current = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(BlobError::NotFound),
        Err(e) => return Err(e.into()),
    };
    let end = offset + data.len() as u64;
    if end <= current {
        return Ok((current, false));
    }
    if offset != current {
        return Err(BlobError::BadOffset);
    }
    let mut f = std::fs::OpenOptions::new().append(true).open(path)?;
    f.write_all(data)?;
    if end == size {
        f.sync_all()?;
    }
    Ok((end, true))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn espaco_livre_do_disco() {
        let free = free_bytes(&std::env::temp_dir());
        assert!(free.is_some_and(|f| f > 0), "{free:?}");
        assert!(free_bytes(Path::new("/nao/existe/mesmo")).is_none());
    }

    #[test]
    fn ids_e_comparacao() {
        assert!(is_valid_blob_id(&random_hex16()));
        assert!(!is_valid_blob_id("../../etc/passwd"));
        assert!(!is_valid_blob_id(&"A".repeat(32)));
        assert!(same("abc", "abc") && !same("abc", "abd") && !same("abc", "ab"));
        // Um bloco inteiro em base64 cabe numa mensagem Noise, com o JSON a volta.
        let json = format!(
            r#"{{"BlobPut":{{"blob_id":"{}","token":"{}","offset":28311552,"data":"{}"}}}}"#,
            "a".repeat(32),
            "b".repeat(32),
            b64().encode(vec![0u8; BLOB_CHUNK])
        );
        assert!(json.len() < 65_535 - 16, "{}", json.len());
    }
}
