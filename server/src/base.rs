//! A base de dados do relay no disco: dois ficheiros SQLCipher (a mesma versao das apps) em
//! `/var/lib/qt/dados`, cifrados com a chave de `/etc/qt/contas-chave`:
//!   * `contas.db` (contas.rs): as contas e o que lhes pertence;
//!   * `filas.db` (filas.rs): as mensagens a espera e as marcas de conta apagada.
//!
//! Aqui esta o que os dois tem em comum: a chave, abrir, escrever e ler. Regras:
//!   * cada ficheiro tem um so escritor, numa thread propria. Junta os pedidos que chegarem em
//!     2 ms (ate 200) numa transacao e so responde depois do COMMIT, ja com o fsync feito;
//!   * um pedido que falhe desfaz-se sem levar os outros; se o COMMIT falhar, falham todos;
//!   * as leituras vao por outras ligacoes, fora das threads do tokio;
//!   * um erro da base e sempre um erro, nunca "nao existe".

use crate::store::StoreError;
use crate::direta::Direta;
use crate::vazias::Vazias;
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

/// Quanto o escritor espera por mais pedidos, para irem na mesma transacao (e no mesmo fsync)...
const ESPERA_DO_GRUPO: Duration = Duration::from_millis(2);
/// ...a partir de quantos pedidos por segundo espera mais (`BaseConfig::espera_do_grupo`)...
const MUITOS_PEDIDOS: u32 = 100;
/// ...e quantos junta, no maximo.
const MAX_GRUPO: usize = 200;
/// Paginas no WAL a partir das quais se passam para o ficheiro principal (16 MB).
const WAL_PAGINAS: u64 = 4000;
/// O WAL e cortado a este tamanho quando recomeca do inicio.
const WAL_MAX_BYTES: i64 = 32 * 1024 * 1024;
/// Um aviso por minuto e por ficheiro, no maximo, quando a base falha.
const AVISO_CADA_SECS: u64 = 60;

/// Memoria de cada ligacao, em KB. Ao todo, 64 MB no maximo: 40 das contas, 20 das filas e 4 da
/// manutencao (limpeza, copia diaria e verificacao, uma de cada vez).
const MEM_CONTAS_ESCRITOR: i64 = 16 * 1024;
const MEM_CONTAS_LEITOR: i64 = 8 * 1024;
/// A ligacao so de leitura a `contas.db` que o escritor das filas usa (quem tem conta aqui).
const MEM_CONTAS_DAS_FILAS: i64 = 7 * 1024;
const MEM_FILAS_ESCRITOR: i64 = 12 * 1024;
const MEM_FILAS_LEITOR: i64 = 4 * 1024;
const MEM_ARRUMAR: i64 = 512;
pub(crate) const MEM_MANUTENCAO: i64 = 4 * 1024;
/// Ligacoes de leitura por ficheiro.
const LEITORES: usize = 2;

pub(crate) const CONTAS: &str = "contas.db";
pub(crate) const FILAS: &str = "filas.db";
/// Trinco da pasta: um so processo de cada vez (o relay ou um comando).
const TRINCO: &str = "trinco";

// ------------------------------------------------------------ chave

/// A chave dos dois ficheiros: 32 bytes aleatorios, so em memoria e apagados ao sair.
#[derive(Clone)]
pub struct Chave(Zeroizing<[u8; 32]>);

impl Chave {
    pub fn nova(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    /// Le a chave de um ficheiro com exatamente 32 bytes.
    pub fn ler(caminho: &Path) -> Result<Self, String> {
        let bytes = Zeroizing::new(std::fs::read(caminho).map_err(|e| format!("nao se consegue ler ({e})"))?);
        // `falta` e o que o systemd entrega quando nao encontra o ficheiro (qt-relay.service).
        if bytes.as_slice() == b"falta" {
            return Err("o ficheiro nao existe".into());
        }
        let bytes: [u8; 32] = bytes.as_slice().try_into().map_err(|_| "tem de ter 32 bytes".to_string())?;
        Ok(Self::nova(bytes))
    }

    /// `PRAGMA key = "x'<hex>'";` numa so reserva de memoria, apagada ao sair.
    fn pragma(&self) -> Zeroizing<String> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        const ANTES: &str = "PRAGMA key = \"x'";
        const DEPOIS: &str = "'\";";
        let mut s = Zeroizing::new(String::with_capacity(ANTES.len() + 64 + DEPOIS.len()));
        s.push_str(ANTES);
        for b in self.0.iter() {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 15) as usize] as char);
        }
        s.push_str(DEPOIS);
        s
    }

    /// Resumo da chave para guardar ao lado da base: diz se e a chave dela, sem a revelar.
    pub(crate) fn resumo(&self) -> String {
        let h = Sha256::new().chain_update(b"qt contas-chave").chain_update(self.0.as_slice()).finalize();
        h[..16].iter().map(|b| format!("{b:02x}")).collect()
    }
}

// ------------------------------------------------------------ ligacoes

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Base(e.to_string())
    }
}

/// Abre um ficheiro que ja existe (nunca o cria, nem comeca uma base num ficheiro vazio).
pub(crate) fn ligar(caminho: &Path, chave: &Chave, mem_kb: i64) -> Result<Connection, StoreError> {
    if std::fs::metadata(caminho).is_ok_and(|m| m.len() == 0) {
        return Err(StoreError::Base("o ficheiro esta vazio".into()));
    }
    let c = Connection::open_with_flags(caminho, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    preparar(&c, chave, mem_kb)?;
    let modo: String = c.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if modo != "wal" {
        return Err(StoreError::Base(format!("journal_mode ficou em {modo}")));
    }
    c.execute_batch(&format!("PRAGMA synchronous = FULL; PRAGMA wal_autocheckpoint = 0; PRAGMA journal_size_limit = {WAL_MAX_BYTES};"))?;
    Ok(c)
}

/// Como `ligar`, sem poder escrever.
pub(crate) fn ligar_so_leitura(caminho: &Path, chave: &Chave, mem_kb: i64) -> Result<Connection, StoreError> {
    let c = ligar(caminho, chave, mem_kb)?;
    c.execute_batch("PRAGMA query_only = ON")?;
    Ok(c)
}

/// Cria um ficheiro que so o relay pode ler (0600).
pub(crate) fn ficheiro_novo(caminho: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(caminho)
}

/// Como se abre uma ligacao, para se poder abrir outra vez.
struct Modo {
    caminho: PathBuf,
    chave: Chave,
    mem_kb: i64,
    so_leitura: bool,
}

impl Modo {
    fn abrir(&self) -> Result<Connection, StoreError> {
        let abrir = if self.so_leitura { ligar_so_leitura } else { ligar };
        abrir(&self.caminho, &self.chave, self.mem_kb)
    }

    /// Depois de um erro: troca uma ligacao parada por outra, para uma pagina estragada so afetar
    /// quem la tem dados. Verdadeiro: a ligacao e nova.
    fn refazer(&self, c: &mut Connection) -> bool {
        parada(c) && self.abrir().map(|nova| *c = nova).is_ok()
    }
}

/// Quando uma pagina do ficheiro nao confere, o SQLCipher para essa ligacao de vez: dai em diante
/// tudo o que ela le ou grava falha.
fn parada(c: &Connection) -> bool {
    c.query_row("PRAGMA cipher_status", [], |r| r.get::<_, String>(0)).map_or(true, |s| s != "1")
}

/// Cria um ficheiro novo, com o esquema, para encher numa so transacao (ja aberta). Sem
/// historico nem fsync: se algo falhar, deita-se fora o ficheiro inteiro. Acaba com `fechar_novo`.
pub(crate) fn criar(caminho: &Path, chave: &Chave, esquema: &str) -> Result<Connection, StoreError> {
    ficheiro_novo(caminho).map_err(|e| StoreError::Base(format!("nao foi possivel criar o ficheiro ({e})")))?;
    let c = Connection::open_with_flags(caminho, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    preparar(&c, chave, 16 * 1024)?;
    c.query_row("PRAGMA journal_mode = OFF", [], |_| Ok(()))?;
    c.execute_batch("PRAGMA synchronous = OFF; BEGIN IMMEDIATE;")?;
    c.execute_batch(esquema)?;
    Ok(c)
}

/// Fecha o ficheiro de `criar`: COMMIT e fsync.
pub(crate) fn fechar_novo(c: Connection, caminho: &Path) -> Result<(), StoreError> {
    c.execute_batch("COMMIT")?;
    c.close().map_err(|(_, e)| e)?;
    std::fs::File::open(caminho).and_then(|f| f.sync_all()).map_err(|e| StoreError::Base(format!("fsync ({e})")))
}

/// Abre so para ler um ficheiro acabado de `fechar_novo`, sem o passar para WAL.
pub(crate) fn reler(caminho: &Path, chave: &Chave) -> Result<Connection, StoreError> {
    let c = Connection::open_with_flags(caminho, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    preparar(&c, chave, MEM_MANUTENCAO)?;
    Ok(c)
}

/// Abre um ficheiro que ainda nao esta em uso, para o mudar. Sem WAL: fica tudo nele.
pub(crate) fn ligar_para_mudar(caminho: &Path, chave: &Chave) -> Result<Connection, StoreError> {
    let c = Connection::open_with_flags(caminho, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    preparar(&c, chave, MEM_MANUTENCAO)?;
    c.query_row("PRAGMA journal_mode = MEMORY", [], |_| Ok(()))?;
    Ok(c)
}

/// Le o ficheiro todo e ve se esta inteiro.
pub(crate) fn conferir_ficheiro(c: &Connection) -> Result<(), StoreError> {
    let r: String = c.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
    if r != "ok" {
        return Err(StoreError::Base(format!("ficheiro estragado ({r})")));
    }
    Ok(())
}

fn preparar(c: &Connection, chave: &Chave, mem_kb: i64) -> Result<(), StoreError> {
    // O erro nunca leva o texto do comando, que tem a chave.
    c.execute_batch(&chave.pragma()).map_err(|_| StoreError::Base("a chave nao foi aceite".into()))?;
    c.busy_timeout(Duration::from_secs(5))?;
    c.set_prepared_statement_cache_capacity(64);
    // Sem isto o SQLite (compilado com STAT4) volta a preparar cada consulta sempre que se usa.
    c.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, true)?;
    c.execute_batch(&format!("PRAGMA cache_size = -{mem_kb}; PRAGMA temp_store = MEMORY; PRAGMA foreign_keys = ON;"))?;
    // Aqui se ve se a chave e esta e se o ficheiro esta inteiro.
    c.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    let ativo: i64 = c.query_row("PRAGMA secure_delete = ON", [], |r| r.get(0))?;
    if ativo != 1 {
        return Err(StoreError::Base("secure_delete nao ficou ativo".into()));
    }
    Ok(())
}

/// Grava no disco os nomes novos (ou apagados) de uma pasta.
pub(crate) fn fsync_pasta(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

// ------------------------------------------------------------ escritor

/// O que um pedido de escrita recebe: a ligacao do escritor (dentro da transacao do grupo) e, no
/// das filas, uma so de leitura a `contas.db`.
pub(crate) struct Escrita {
    base: Connection,
    modo: Modo,
    contas: Option<(Connection, Modo)>,
}

impl std::ops::Deref for Escrita {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.base
    }
}

impl Escrita {
    pub(crate) fn contas(&self) -> Result<&Connection, StoreError> {
        self.contas.as_ref().map(|(c, _)| c).ok_or_else(|| StoreError::Base("sem ligacao as contas".into()))
    }

    /// Guarda em `paginas` quantas ha no WAL (o SQLite di-lo a cada COMMIT).
    fn contar_paginas(&mut self, paginas: &Arc<AtomicU64>) {
        let p = paginas.clone();
        let _ = self.base.wal_hook(Some(move |_: &mut rusqlite::hooks::Wal, n: std::ffi::c_int| {
            p.store(n.max(0) as u64, Ordering::Relaxed);
            Ok(())
        }));
    }
}

/// Um pedido a espera do escritor.
trait Trabalho: Send {
    /// Corre dentro da transacao do grupo. Um erro aqui e da transacao inteira; o do proprio
    /// pedido fica guardado para a resposta.
    fn correr(&mut self, base: &Escrita) -> Result<(), StoreError>;
    /// O pedido teve um erro da base?
    fn falhou(&self) -> bool;
    /// Depois do COMMIT, ou da falha dele.
    fn responder(self: Box<Self>, grupo: &Result<(), String>);
}

struct Pedido<T, F, D> {
    corre: Option<F>,
    feito: Option<Result<T, StoreError>>,
    depois: D,
    resposta: tokio::sync::oneshot::Sender<Result<T, StoreError>>,
}

impl<T, F, D> Trabalho for Pedido<T, F, D>
where
    T: Send,
    F: FnOnce(&Escrita) -> Result<T, StoreError> + Send,
    D: FnOnce(&Result<T, StoreError>) + Send,
{
    fn correr(&mut self, base: &Escrita) -> Result<(), StoreError> {
        let Some(corre) = self.corre.take() else { return Ok(()) };
        base.prepare_cached("SAVEPOINT pedido")?.execute([])?;
        let feito = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| corre(base)))
            .unwrap_or_else(|_| Err(StoreError::Base("pedido interrompido".into())));
        // So este pedido se desfaz. Mas com o disco cheio o SQLite ja desfez a transacao inteira, e
        // uma ligacao parada ja nao a grava: falha o grupo todo, com o erro deste.
        let feito = match feito {
            Err(e @ StoreError::Base(_)) if base.is_autocommit() || parada(base) => return Err(e),
            feito => feito,
        };
        if feito.is_err() {
            base.prepare_cached("ROLLBACK TO pedido")?.execute([])?;
        }
        base.prepare_cached("RELEASE pedido")?.execute([])?;
        self.feito = Some(feito);
        Ok(())
    }

    fn falhou(&self) -> bool {
        matches!(self.feito, Some(Err(StoreError::Base(_))))
    }

    fn responder(self: Box<Self>, grupo: &Result<(), String>) {
        let resposta = match (grupo, self.feito) {
            (Ok(()), Some(feito)) => feito,
            (Ok(()), None) => Err(StoreError::Base("pedido por fazer".into())),
            (Err(e), _) => Err(StoreError::Base(e.clone())),
        };
        (self.depois)(&resposta);
        // Quem pediu pode ja ter ido embora (ligacao fechada): o que se gravou fica gravado.
        let _ = self.resposta.send(resposta);
    }
}

fn transacao(base: &Escrita, grupo: &mut [Box<dyn Trabalho>]) -> Result<(), StoreError> {
    base.prepare_cached("BEGIN IMMEDIATE")?.execute([])?;
    for pedido in grupo.iter_mut() {
        pedido.correr(base)?;
    }
    base.prepare_cached("COMMIT")?.execute([])?;
    Ok(())
}

/// Quanto esperar por mais pedidos. Com pouco movimento responde-se depressa; com muito, juntar mais
/// em cada gravacao poupa processador e disco.
struct Ritmo {
    longa: Duration,
    desde: Instant,
    pedidos: u32,
    muitos: bool,
}

impl Ritmo {
    fn novo(longa: Duration) -> Self {
        Self { longa: longa.max(ESPERA_DO_GRUPO), desde: Instant::now(), pedidos: 0, muitos: false }
    }

    /// Foram mais estes pedidos.
    fn contar(&mut self, pedidos: usize, agora: Instant) {
        self.pedidos = self.pedidos.saturating_add(pedidos as u32);
        let passou = agora.saturating_duration_since(self.desde);
        if passou >= Duration::from_secs(1) {
            self.muitos = f64::from(self.pedidos) / passou.as_secs_f64() >= f64::from(MUITOS_PEDIDOS);
            (self.desde, self.pedidos) = (agora, 0);
        }
    }

    fn espera(&self) -> Duration {
        if self.muitos {
            self.longa
        } else {
            ESPERA_DO_GRUPO
        }
    }
}

/// A thread do escritor. Acaba quando ja ninguem lhe pode mandar pedidos.
fn escritor(mut base: Escrita, pedidos: Receiver<Box<dyn Trabalho>>, wal: Arrumacao, longa: Duration) {
    let mut ritmo = Ritmo::novo(longa);
    let paginas = Arc::new(AtomicU64::new(0));
    base.contar_paginas(&paginas);
    while let Ok(primeiro) = pedidos.recv() {
        let mut grupo = vec![primeiro];
        let ate = Instant::now() + ritmo.espera();
        while grupo.len() < MAX_GRUPO {
            match pedidos.recv_timeout(ate.saturating_duration_since(Instant::now())) {
                Ok(p) => grupo.push(p),
                Err(_) => break,
            }
        }
        let feito = transacao(&base, &mut grupo).map_err(|e| {
            if !base.is_autocommit() {
                let _ = base.execute_batch("ROLLBACK");
            }
            match e {
                StoreError::Base(e) => e,
                e => e.to_string(),
            }
        });
        ritmo.contar(grupo.len(), Instant::now());
        let falhou = feito.is_err() || grupo.iter().any(|p| p.falhou());
        for pedido in grupo {
            pedido.responder(&feito);
        }
        if falhou {
            if base.modo.refazer(&mut base.base) {
                base.contar_paginas(&paginas);
            }
            if let Some((c, modo)) = &mut base.contas {
                modo.refazer(c);
            }
        }
        wal.depois_do_commit(&base, paginas.load(Ordering::Relaxed));
    }
    wal.acabar();
}

/// Passar o WAL para o ficheiro principal (checkpoint). Com milhares de paginas soltas demora
/// centenas de ms num disco EBS: o grosso e feito por outra thread, com os envios a continuar, e
/// o escritor so passa o que chegou entretanto, para o WAL poder recomecar do inicio.
struct Arrumacao {
    sinal: SyncSender<()>,
    a_correr: std::cell::Cell<bool>,
    pronto: Arc<AtomicBool>,
    thread: std::thread::JoinHandle<()>,
}

impl Arrumacao {
    fn nova(modo: Modo, nome: &str) -> Result<Self, StoreError> {
        let mut c = modo.abrir()?;
        let (sinal, sinais) = std::sync::mpsc::sync_channel::<()>(1);
        let pronto = Arc::new(AtomicBool::new(false));
        let p = pronto.clone();
        let thread = std::thread::Builder::new().name(format!("{nome}-wal")).spawn(move || {
            while sinais.recv().is_ok() {
                if passar_wal(&c).is_err() {
                    modo.refazer(&mut c);
                }
                p.store(true, Ordering::Release);
            }
        });
        let thread = thread.map_err(sem_thread)?;
        Ok(Self { sinal, a_correr: std::cell::Cell::new(false), pronto, thread })
    }

    fn depois_do_commit(&self, base: &Connection, paginas: u64) {
        if self.pronto.swap(false, Ordering::Acquire) {
            let _ = passar_wal(base);
            self.a_correr.set(false);
        } else if paginas >= WAL_PAGINAS && !self.a_correr.get() {
            self.a_correr.set(self.sinal.try_send(()).is_ok());
        }
    }

    fn acabar(self) {
        drop(self.sinal);
        let _ = self.thread.join();
    }
}

fn sem_thread(e: std::io::Error) -> StoreError {
    StoreError::Base(format!("thread ({e})"))
}

fn passar_wal(c: &Connection) -> rusqlite::Result<()> {
    c.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(()))
}

/// Passa o WAL todo para o ficheiro principal e deixa-o vazio. Com pouco movimento o WAL nao chega
/// a `WAL_PAGINAS`, e sem isto o que se apagou continuava la dentro. O grosso vai primeiro, com os
/// pedidos a continuar; o corte so segura o escritor uns milissegundos. Se houver uma leitura a
/// meio, fica para a hora seguinte.
pub(crate) fn cortar_wal(c: &Connection) -> rusqlite::Result<()> {
    passar_wal(c)?;
    c.busy_timeout(Duration::from_millis(500))?;
    c.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
}

// ------------------------------------------------------------ um ficheiro aberto

struct Leitores {
    livres: Mutex<Vec<Connection>>,
    vagas: Arc<tokio::sync::Semaphore>,
    modo: Modo,
}

/// Uma ligacao de leitura emprestada: volta sozinha ao sitio.
struct Emprestada<'a> {
    c: Option<Connection>,
    de: &'a Leitores,
}

impl Drop for Emprestada<'_> {
    fn drop(&mut self) {
        if let Some(c) = self.c.take() {
            self.de.livres.lock().unwrap_or_else(|e| e.into_inner()).push(c);
        }
    }
}

impl Leitores {
    fn tirar(&self) -> Emprestada<'_> {
        Emprestada { c: self.livres.lock().unwrap_or_else(|e| e.into_inner()).pop(), de: self }
    }
}

/// Um dos dois ficheiros, aberto: o escritor e as ligacoes de leitura.
pub(crate) struct Base {
    nome: &'static str,
    pub(crate) caminho: PathBuf,
    pedidos: Option<Sender<Box<dyn Trabalho>>>,
    thread: Option<std::thread::JoinHandle<()>>,
    leitores: Arc<Leitores>,
    ultimo_aviso: AtomicU64,
}

impl Base {
    /// `contas`: memoria da ligacao a `contas.db` que o escritor das filas usa.
    fn abrir(nome: &'static str, cfg: &BaseConfig, mem: (i64, i64), contas: Option<i64>) -> Result<Self, StoreError> {
        let (dir, chave, longa) = (&cfg.dir, &cfg.chave, cfg.espera_do_grupo);
        let caminho = dir.join(nome);
        let modo = |nome: &str, mem_kb, so_leitura| Modo { caminho: dir.join(nome), chave: chave.clone(), mem_kb, so_leitura };
        let abrir = |modo: Modo| modo.abrir().map(|c| (c, modo));
        let (base, modo_base) = abrir(modo(nome, mem.0, false))?;
        let contas = contas.map(|mem_kb| abrir(modo(CONTAS, mem_kb, true))).transpose()?;
        let modo_leitura = modo(nome, mem.1, true);
        let livres = (0..LEITORES).map(|_| modo_leitura.abrir()).collect::<Result<Vec<_>, _>>()?;
        let wal = Arrumacao::nova(modo(nome, MEM_ARRUMAR, false), nome)?;
        let (pedidos, fila) = std::sync::mpsc::channel();
        let escrita = Escrita { base, modo: modo_base, contas };
        let thread = std::thread::Builder::new()
            .name(nome.to_string())
            .spawn(move || escritor(escrita, fila, wal, longa))
            .map_err(sem_thread)?;
        Ok(Self {
            nome,
            caminho,
            pedidos: Some(pedidos),
            thread: Some(thread),
            leitores: Arc::new(Leitores { livres: Mutex::new(livres), vagas: Arc::new(tokio::sync::Semaphore::new(LEITORES)), modo: modo_leitura }),
            ultimo_aviso: AtomicU64::new(0),
        })
    }

    /// Corre `f` no escritor. So volta depois do COMMIT do grupo dela, com o fsync feito.
    pub(crate) async fn escrever<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Escrita) -> Result<T, StoreError> + Send + 'static,
    {
        self.escrever_e(f, |_| ()).await
    }

    /// Como `escrever`. `depois` corre na thread do escritor, com o COMMIT feito (ou falhado), pela
    /// ordem dos pedidos e antes da resposta, mesmo que quem pediu ja tenha ido embora.
    pub(crate) async fn escrever_e<T, F, D>(&self, f: F, depois: D) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Escrita) -> Result<T, StoreError> + Send + 'static,
        D: FnOnce(&Result<T, StoreError>) + Send + 'static,
    {
        let (resposta, espera) = tokio::sync::oneshot::channel();
        let pedido = Box::new(Pedido { corre: Some(f), feito: None, depois, resposta });
        let parado = || StoreError::Base("o escritor parou".into());
        self.pedidos.as_ref().ok_or_else(parado)?.send(pedido).map_err(|_| parado())?;
        self.avisar(espera.await.unwrap_or_else(|_| Err(parado())))
    }

    /// Corre `f` numa ligacao de leitura, fora das threads do tokio.
    pub(crate) async fn ler<T, F>(&self, f: F) -> Result<T, StoreError>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> Result<T, StoreError> + Send + 'static,
    {
        let parado = || StoreError::Base("leitura interrompida".into());
        let vaga = self.leitores.vagas.clone().acquire_owned().await.map_err(|_| parado())?;
        let leitores = self.leitores.clone();
        let lido = tokio::task::spawn_blocking(move || {
            let _vaga = vaga;
            let mut emprestada = leitores.tirar();
            let Some(c) = &mut emprestada.c else { return Err(StoreError::Base("sem ligacoes de leitura".into())) };
            let lido = f(c);
            if matches!(lido, Err(StoreError::Base(_))) {
                leitores.modo.refazer(c);
            }
            lido
        });
        self.avisar(lido.await.unwrap_or_else(|_| Err(parado())))
    }

    /// Uma falha da base fica no registo (sem IDs), no maximo uma vez por minuto.
    fn avisar<T>(&self, r: Result<T, StoreError>) -> Result<T, StoreError> {
        if let Err(StoreError::Base(e)) = &r {
            let agora = crate::store::now_ms() / 1000;
            let antes = self.ultimo_aviso.load(Ordering::Relaxed);
            if agora >= antes + AVISO_CADA_SECS && self.ultimo_aviso.compare_exchange(antes, agora, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
                eprintln!("base de dados: erro em {}: {e}", self.nome);
            }
        }
        r
    }
}

impl Drop for Base {
    fn drop(&mut self) {
        // Sem pedidos novos, o escritor acaba os que tem e fecha o ficheiro.
        drop(self.pedidos.take());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ------------------------------------------------------------ os dois ficheiros

/// Onde estao as contas e as filas, e os limites delas.
pub struct BaseConfig {
    /// Pasta dos dois ficheiros (0700).
    pub dir: PathBuf,
    pub chave: Chave,
    /// Todas as filas juntas (0 = sem limite). Acima disto, "fila do destinatario cheia".
    pub max_filas_bytes: u64,
    /// Com menos espaco livre do que isto no disco nao se aceitam contas novas.
    pub min_livre_bytes: u64,
    /// Com muito movimento, quanto se espera para juntar mais pedidos na mesma gravacao. E o que
    /// uma mensagem pode demorar a mais.
    pub espera_do_grupo: Duration,
    /// Quanto se espera que quem esta ligado confirme uma mensagem antes de a gravar (`direta.rs`).
    /// Zero: grava-se sempre.
    pub direta: Duration,
    /// So com pelo menos estas mensagens por segundo (0 = sempre).
    pub direta_desde: u32,
}

impl BaseConfig {
    pub fn new(dir: impl Into<PathBuf>, chave: Chave) -> Self {
        Self {
            dir: dir.into(),
            chave,
            max_filas_bytes: 1024 * 1024 * 1024,
            min_livre_bytes: 2 * 1024 * 1024 * 1024,
            espera_do_grupo: Duration::from_millis(15),
            direta: Duration::from_millis(400),
            direta_desde: MUITOS_PEDIDOS,
        }
    }
}

/// A base aberta. Os campos saem por esta ordem: o trinco so abre com os ficheiros fechados.
pub(crate) struct Disco {
    pub(crate) filas: Base,
    pub(crate) contas: Base,
    pub(crate) cfg: BaseConfig,
    /// Contas com a fila vazia de certeza.
    pub(crate) vazias: Arc<Vazias>,
    /// Mensagens para quem esta ligado, ainda so em memoria.
    pub(crate) direta: Arc<Direta>,
    /// A que horas as contas se registaram (so em memoria; na base fica o dia).
    pub(crate) registos: crate::remocao::Registos,
    /// Registar, apagar e banir a mesma conta: um de cada vez (mexem nos dois ficheiros).
    vezes: Vec<Arc<tokio::sync::Mutex<()>>>,
    /// Limpeza, copia diaria e verificacao: uma de cada vez.
    pub(crate) manutencao: Arc<tokio::sync::Mutex<()>>,
    _trinco: Trinco,
}

impl Disco {
    /// Abre os dois ficheiros, que ja tem de existir (ver `mudanca.rs`).
    ///
    /// `ultima_escrita`: a das contas antes de se lhes mexer neste arranque (`ultima_escrita`).
    pub(crate) fn abrir(cfg: BaseConfig, trinco: Trinco, ultima_escrita: Option<i64>) -> Result<Self, StoreError> {
        let registos = crate::remocao::Registos::novos(ultima_escrita);
        let contas = Base::abrir(CONTAS, &cfg, (MEM_CONTAS_ESCRITOR, MEM_CONTAS_LEITOR), None)?;
        let filas = Base::abrir(FILAS, &cfg, (MEM_FILAS_ESCRITOR, MEM_FILAS_LEITOR), Some(MEM_CONTAS_DAS_FILAS))?;
        let direta = Arc::new(Direta::nova(cfg.direta, cfg.direta_desde));
        Ok(Self { filas, contas, cfg, direta, registos, vazias: Arc::default(), vezes: (0..64).map(|_| Arc::default()).collect(), manutencao: Arc::default(), _trinco: trinco })
    }

    /// A vez desta conta.
    pub(crate) async fn vez(&self, id: &str) -> tokio::sync::OwnedMutexGuard<()> {
        let mut h = std::hash::DefaultHasher::new();
        id.hash(&mut h);
        self.vezes[(h.finish() % self.vezes.len() as u64) as usize].clone().lock_owned().await
    }

    /// Falta espaco no disco para aceitar contas novas?
    pub(crate) fn sem_espaco(&self) -> bool {
        crate::blobs::free_bytes(&self.cfg.dir).is_some_and(|livre| livre < self.cfg.min_livre_bytes)
    }
}

/// Quando se escreveu pela ultima vez em `contas.db` (ms).
pub(crate) fn ultima_escrita(dir: &Path) -> Option<i64> {
    let escrito = |nome: &str| {
        let t = std::fs::metadata(dir.join(nome)).ok()?.modified().ok()?;
        Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
    };
    escrito(CONTAS).max(escrito(&format!("{CONTAS}-wal")))
}

/// Com o disco cheio o SQLite so diz "disk I/O error": junta-se ao erro o que se passa.
pub(crate) fn se_disco_cheio(erro: String, dir: &Path) -> String {
    match crate::blobs::free_bytes(dir) {
        Some(livre) if livre < 64 * 1_048_576 => format!("{erro}. O disco esta cheio ({} MB livres)", livre / 1_048_576),
        _ => erro,
    }
}

/// Trinco de uma pasta de dados: enquanto existir, mais nenhum processo lhe mexe.
pub(crate) struct Trinco(#[allow(dead_code)] std::fs::File);

impl Trinco {
    /// Cria a pasta (0700) e fecha o trinco. Espera uns segundos: ao reiniciar, o processo
    /// anterior pode ainda estar a sair.
    pub(crate) fn fechar(dir: &Path) -> Result<Self, String> {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(dir).map_err(|e| format!("nao foi possivel criar {} ({e})", dir.display()))?;
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let f = opts.open(dir.join(TRINCO)).map_err(|e| format!("nao foi possivel escrever em {} ({e})", dir.display()))?;
        let ate = Instant::now() + Duration::from_secs(5);
        loop {
            match f.try_lock() {
                Ok(()) => return Ok(Self(f)),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < ate => std::thread::sleep(Duration::from_millis(20)),
                Err(std::fs::TryLockError::WouldBlock) => return Err(format!("{} esta a ser usada por outro processo (o relay esta a correr?)", dir.display())),
                Err(std::fs::TryLockError::Error(e)) => return Err(format!("trinco de {} ({e})", dir.display())),
            }
        }
    }
}

// ------------------------------------------------------------ testes e demonstracoes

/// Pasta das bases temporarias deste processo.
const TEMPORARIAS: &str = "qt-relay-temp-";

/// Base temporaria para `Store::new` e `Store::with_prefix` (testes e demonstracoes): uma pasta por
/// Redis e prefixo, que dura o tempo deste processo. Abrir outra vez a mesma da a mesma base.
pub(crate) fn temporaria(redis_url: &str, prefixo: &str) -> Result<Arc<Disco>, StoreError> {
    static ABERTAS: Mutex<Vec<(PathBuf, Weak<Disco>)>> = Mutex::new(Vec::new());
    static SEGREDO: std::sync::OnceLock<[u8; 32]> = std::sync::OnceLock::new();
    let nome: String = Sha256::digest(format!("{redis_url}\n{prefixo}")).iter().take(12).map(|b| format!("{b:02x}")).collect();
    let raiz = std::env::temp_dir().join(format!("{TEMPORARIAS}{}", std::process::id()));
    let segredo = SEGREDO.get_or_init(|| {
        apagar_temporarias_velhas();
        let mut s = [0u8; 32];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut s);
        s
    });
    let dir = raiz.join(nome);
    let mut abertas = ABERTAS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(d) = abertas.iter().find(|(p, _)| *p == dir).and_then(|(_, d)| d.upgrade()) {
        return Ok(d);
    }
    abertas.retain(|(p, d)| *p != dir && d.strong_count() > 0);
    let chave = Chave::nova(Sha256::new().chain_update(segredo).chain_update(dir.as_os_str().as_encoded_bytes()).finalize().into());
    let mut cfg = BaseConfig::new(&dir, chave);
    cfg.min_livre_bytes = 0;
    cfg.espera_do_grupo = ESPERA_DO_GRUPO;
    let trinco = Trinco::fechar(&dir).map_err(StoreError::Base)?;
    let escrita = ultima_escrita(&dir);
    if !dir.join(CONTAS).exists() {
        crate::mudanca::criar_vazias(&dir, &cfg.chave)?;
    }
    let disco = Arc::new(Disco::abrir(cfg, trinco, escrita)?);
    abertas.push((dir, Arc::downgrade(&disco)));
    Ok(disco)
}

impl crate::store::Store {
    /// So para os testes, que precisam de ver e de mudar o que esta guardado: corre `sql` em
    /// `contas.db` (ou em `filas.db`) e devolve as linhas.
    #[doc(hidden)]
    pub async fn sql_de_teste(&self, nas_filas: bool, sql: &str) -> Result<Vec<Vec<rusqlite::types::Value>>, StoreError> {
        let sql = sql.to_string();
        let base = if nas_filas { &self.disco.filas } else { &self.disco.contas };
        let vazias = self.disco.vazias.clone();
        base.escrever_e(
            move |c| {
                let mut st = c.prepare(&sql)?;
                let colunas = st.column_count();
                let linhas = st.query_map([], |l| (0..colunas).map(|i| l.get(i)).collect())?;
                Ok(linhas.collect::<rusqlite::Result<_>>()?)
            },
            move |_| vazias.esquecer(),
        )
        .await
    }
}

/// Pastas temporarias de processos que ja acabaram.
fn apagar_temporarias_velhas() {
    let Ok(pastas) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for p in pastas.flatten() {
        let nome = p.file_name().to_string_lossy().into_owned();
        let Some(pid) = nome.strip_prefix(TEMPORARIAS).and_then(|n| n.parse::<u32>().ok()) else { continue };
        if Path::new("/proc/self").exists() && !Path::new(&format!("/proc/{pid}")).exists() {
            let _ = std::fs::remove_dir_all(p.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::StatementStatus;

    /// Uma consulta guardada so se prepara uma vez (`SQLITE_DBCONFIG_ENABLE_QPSG`): voltar a
    /// prepara-la em cada uso levava um quinto do processador do relay.
    #[test]
    fn as_consultas_so_se_preparam_uma_vez() {
        let c = Connection::open_in_memory().unwrap();
        preparar(&c, &Chave::nova([7; 32]), 512).unwrap();
        c.execute_batch(crate::filas::ESQUEMA).unwrap();
        let outra_vez = |c: &Connection| {
            for n in 0..5u8 {
                assert!(crate::filas::proximas(c, &crate::contas::Id::Bytes([n; 32]), 1000, 1).unwrap().is_empty());
            }
            c.prepare_cached(crate::filas::PROXIMAS).unwrap().get_status(StatementStatus::RePrepare)
        };
        assert_eq!(outra_vez(&c), 0);
        // Sem isso, volta a prepara-las: e o que este teste esta a vigiar.
        c.flush_prepared_statement_cache();
        c.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_ENABLE_QPSG, false).unwrap();
        assert!(outra_vez(&c) > 0, "o SQLite ja nao precisa disto?");
    }

    #[test]
    fn so_se_espera_mais_com_muitos_pedidos() {
        let longa = Duration::from_millis(15);
        let mut r = Ritmo::novo(longa);
        let t = r.desde;
        let s = |ms| t + Duration::from_millis(ms);
        assert_eq!(r.espera(), ESPERA_DO_GRUPO);
        r.contar(99, s(500));
        r.contar(1, s(1000));
        assert_eq!(r.espera(), longa);
        // Um segundo com pouco, ou uma pausa grande: volta a responder depressa.
        r.contar(20, s(2000));
        assert_eq!(r.espera(), ESPERA_DO_GRUPO);
        r.contar(300, s(3000));
        assert_eq!(r.espera(), longa);
        r.contar(1, s(60_000));
        assert_eq!(r.espera(), ESPERA_DO_GRUPO);
    }
}
