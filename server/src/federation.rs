//! Federacao FECHADA de relays (fase 1: descoberta + registo unico).
//!
//! So relays da lista `/etc/qt/federacao.json` (escrita pelo operador) falam entre si.
//! O ID das contas nao muda (a chave Ed25519): cada relay pergunta aos outros onde esta
//! uma conta e guarda a resposta EM MEMORIA (nunca no disco, que vai para as copias).
//! Uma conta so existe num relay: ao registar uma conta nova, o relay reserva-a nos outros.
//!
//! Ligacao: `wss://<par>/fed` (HAProxy, so dos IPs dos pares) -> `127.0.0.1:9446`. Noise_XX
//! com a chave FIXADA dos dois lados: quem liga confirma o pin do par; quem recebe so aceita
//! chaves da lista. Cada relay abre UMA ligacao a cada par para as SUAS perguntas (pedidos
//! numerados, varios ao mesmo tempo); as respostas vem pela mesma ligacao.
//!
//! Par que nao responde ao registar: regista na mesma e marca a conta
//! para verificar (`fed:verificar`). Quando o par volta: se ele ja a tinha, este relay larga-a
//! (passa-lhe as mensagens em fila e diz a app para mudar); se os dois a registaram sem
//! verificar, fica no relay de nome menor.
//!
//! Copias de recuperacao (`replicas.rs`): o relay da conta manda cada alteracao aos pares, para
//! a conta se recuperar com um relay em baixo. Fica numa fila ate o par confirmar.
//!
//! Registos: so o nome dos pares e contagens. Nunca IDs de contas.

use crate::ordens::Feita;
use crate::protocol::{is_valid_user_id, PremiumEntry, ServerMessage, SignedOrder, UserId, WakeKind};
use crate::remocao::Prova;
use base64::Engine;
use crate::store::Store;
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, Notify, Semaphore};

/// Versao do protocolo entre relays.
pub const VERSAO: u32 = 1;
/// Reserva de uma conta nova (para outro relay ou para um registo deste).
pub const RESERVA: Duration = Duration::from_secs(60);
/// Reservas de cada par ao mesmo tempo, no maximo. Acima disto responde "ocupado": o par regista
/// na mesma e verifica depois, como com este relay em baixo.
const RESERVAS_POR_PAR: usize = 5_000;
/// Tempo maximo de uma pergunta a um par (ligacao ja aberta).
pub const TEMPO_PERGUNTA: Duration = Duration::from_secs(2);
/// "A conta esta no relay X": guardado 24 horas.
pub const CACHE_POSITIVA: Duration = Duration::from_secs(24 * 3600);
/// "Nenhum relay tem a conta" (ou apagada/banida): 60 s, contra IDs inventados.
pub const CACHE_NEGATIVA: Duration = Duration::from_secs(60);
/// Entradas na cache, no maximo.
pub const CACHE_MAX: usize = 200_000;
/// IDs por pedido `OndeEsta`.
pub const MAX_IDS: usize = 100;
/// Perguntas em curso por par (as outras esperam dentro do `TEMPO_PERGUNTA`).
pub const EM_CURSO: usize = 64;
/// Dessas, no maximo estas para anexos e copias: as mensagens e os registos tem sempre vaga.
pub const EM_CURSO_ANEXOS: usize = 16;
/// Ligacoes ao `/fed` por autenticar ao mesmo tempo.
const MAX_POR_AUTENTICAR: usize = 16;
/// Ping a cada 30 s; sem nada do par em 90 s, a ligacao e dada como morta.
const PING: Duration = Duration::from_secs(30);
const MORTA: Duration = Duration::from_secs(90);
/// Verificacao das contas registadas com um par em baixo.
const VERIFICAR_CADA: Duration = Duration::from_secs(60);
/// Fila das copias de cada par: nova tentativa, mesmo sem alteracoes.
const COPIAR_CADA: Duration = Duration::from_secs(30);
/// Revisao de todas as copias no disco (envia as que faltem num par): ao arrancar e depois.
const REVER_PRIMEIRA: Duration = Duration::from_secs(60);
const REVER_CADA: Duration = Duration::from_secs(24 * 3600);
/// A revisao para enquanto a fila de um par tiver mais do que isto.
const REVER_FILA_MAX: usize = 200;
/// "O anexo X esta no relay Y" (fase 2): os anexos apagam-se ao fim de 24 h.
const CACHE_ANEXO: Duration = Duration::from_secs(24 * 3600);
/// "A copia de recuperacao X esta no relay Y": so durante uma recuperacao (varias partes).
const CACHE_COPIA: Duration = Duration::from_secs(600);
/// Entradas nas caches de anexos e copias, no maximo.
const CACHE_LOCAL_MAX: usize = 50_000;
/// One-time prekeys entregues por conta, por hora; acima disto vai o bundle sem prekey.
pub const OTPKS_POR_HORA: u32 = 20;

// ---------------------------------------------------------------------------
// Configuracao
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
pub struct FedConfig {
    /// Nome deste relay (ex.: "estocolmo").
    pub nome: String,
    #[serde(default)]
    pub pares: Vec<ParConfig>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ParConfig {
    pub nome: String,
    /// `wss://relay-xx.sealerapp.com/fed` (ws:// so para loopback em testes).
    pub url: String,
    /// Chave publica Noise do par (o pin das apps), 64 hex.
    pub chave: String,
    /// IP publico do par: so para o HAProxy (`setup-ec2.sh`), o relay nao o usa.
    #[serde(default)]
    pub ip: Option<String>,
}

fn nome_valido(n: &str) -> bool {
    !n.is_empty() && n.len() <= 32 && n.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn hex32(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

impl FedConfig {
    /// Le o ficheiro. `Ok(None)` se nao existir (relay sozinho, como antes da federacao).
    pub fn ler(path: &std::path::Path) -> Result<Option<Self>, String> {
        let texto = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err("nao foi possivel ler o ficheiro da federacao".into()),
        };
        let cfg: FedConfig = serde_json::from_str(&texto).map_err(|e| format!("ficheiro da federacao invalido: {e}"))?;
        cfg.validar()?;
        Ok(Some(cfg))
    }

    pub fn validar(&self) -> Result<(), String> {
        if !nome_valido(&self.nome) {
            return Err("nome do relay invalido (a-z, 0-9 e -, ate 32)".into());
        }
        let mut nomes = std::collections::HashSet::new();
        let mut chaves = std::collections::HashSet::new();
        for p in &self.pares {
            if !nome_valido(&p.nome) || p.nome == self.nome || !nomes.insert(p.nome.clone()) {
                return Err(format!("par com nome invalido ou repetido: {}", p.nome));
            }
            let Some(k) = hex32(&p.chave.to_ascii_lowercase()) else {
                return Err(format!("chave do par {} invalida (64 hex)", p.nome));
            };
            if !chaves.insert(k) {
                return Err(format!("chave do par {} repetida", p.nome));
            }
            qt_transport::ws_transport::check_url_policy(&p.url).map_err(|_| format!("url do par {} invalido (wss://)", p.nome))?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Protocolo entre relays (JSON dentro do Noise)
// ---------------------------------------------------------------------------

/// Resposta a um pedido que este relay nao conhece (o par e mais recente).
const PEDIDO_DESCONHECIDO: &str = "pedido desconhecido";

/// O que um relay sabe de uma conta (so da sua propria base).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Estado {
    Tenho,
    /// Registada aqui com um par em baixo; ainda por verificar.
    TenhoPorVerificar,
    Apagada,
    Banida,
    NaoTenho,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Pedido {
    /// Primeira mensagem de cada ligacao.
    Ola { nome: String, versao: u32 },
    /// Ate `MAX_IDS` contas. Resposta: `Aqui`, pela mesma ordem.
    OndeEsta { ids: Vec<UserId> },
    /// Conta nova a registar no relay que pergunta. Resposta: `Reserva`.
    Reservar { id: UserId },
    // ----- Fase 2: o relay de casa da conta responde -----
    /// Mensagem (ja cifrada, sealed sender) para uma conta deste relay. `sealed_from` e
    /// `ciphertext` em base64. Resposta: `Feito` ou `Recusado` (motivos de `protocol.rs`).
    Entregar {
        to: UserId,
        sealed_from: String,
        ciphertext: String,
        #[serde(default)]
        silent: bool,
        #[serde(default)]
        wake: Option<WakeKind>,
        /// Conta com menos de 7 dias: nao usa a parte final da fila.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        jovem: bool,
        /// Grava logo: quem envia tem mais mensagens a sair a seguir.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ja: bool,
    },
    /// Bundle de uma conta deste relay (gasta uma one-time prekey). `Bundle` ou `SemBundle`.
    PedirBundle { id: UserId },
    /// Anexo guardado neste relay. `BlobEstado` ou `SemBlob`.
    InfoBlob { blob_id: String },
    /// Um bloco de um anexo. `BlobDados`, `SemBlob` ou `Recusado`.
    LerBlob { blob_id: String, offset: u64 },
    /// Apaga um anexo (quem recebeu ja o tem). `Feito`.
    ApagarBlob { blob_id: String },
    /// Uma parte de uma copia de recuperacao. `Copia` ou `SemCopia`.
    LerCopia { lookup: String, part: u32 },
    // ----- Operador: contas (ou todos) noutro relay -----
    /// Uma ordem assinada pelo operador, tal como ele a mandou (`ordens.rs`). `Feito`, a lista
    /// pedida, ou `Recusado` com o motivo.
    Ordem { ordem: SignedOrder },
    /// Ao ligar: a ultima ordem do bloqueio premium de quem pergunta. Resposta: `OrdemBloqueio`,
    /// com a deste relay. Fica a mais recente das duas.
    OrdemBloqueio { ordem: Option<SignedOrder> },
    /// Sem assinatura: so a contagem de pessoas ligadas. O resto (relays antigos) e recusado.
    Admin { a: AdminFed },
    /// De um relay antigo, ao ligar. Resposta: `Bloqueio`, com o deste relay; o dele, sem
    /// assinatura, nao conta aqui.
    Bloqueio { on: bool, at: u64 },
    // ----- Copias de recuperacao nos dois relays. Um relay sem isto nao responde ou responde `Erro`. -----
    /// A copia da conta `owner` no relay que pergunta. `Feito` se este ja a tem (fica com o
    /// prazo certo) ou tem algo mais recente; `QueroCopia` se precisa dos dados.
    ConferirCopia { owner: UserId, lookup: String, generation: String, at: u64, ttl: u64 },
    /// Uma parte dessa copia (`data` em base64). `Feito`.
    GuardarCopia { owner: UserId, lookup: String, generation: String, at: u64, ttl: u64, part: u32, parts: u32, data: String },
    /// A copia foi apagada em `at`; com `conta`, a conta toda (apagada pelo dono). O que for de
    /// uma conta de quem recebe so sai com a `prova` do dono. `Feito` ou `Recusado`.
    ApagarCopia {
        owner: UserId,
        at: u64,
        #[serde(default)]
        conta: bool,
        /// A assinatura do dono (`remocao.rs`). Relays e apps antigos nao a mandam.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prova: Option<Prova>,
    },
}

/// Pedidos do operador entre relays, sem a assinatura dele. So `Online` e aceite; os outros sao
/// os que os relays antigos ainda mandam.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AdminFed {
    Premium { id: UserId, until_ms: u64 },
    Banir { id: UserId },
    Desbanir { id: UserId },
    /// O bloqueio premium vale para todos os relays. `at`: quando o operador decidiu (ms).
    BloqueioPremium {
        on: bool,
        #[serde(default)]
        at: u64,
    },
    /// Contas com a app ligada a este relay. Resposta: `Contagem`.
    Online,
    /// Resposta: `ListaPremium`.
    ListarPremium,
    /// Resposta: `ListaBanidas`.
    ListarBanidas,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Resposta {
    Ola { nome: String, versao: u32 },
    Aqui { estados: Vec<Estado> },
    /// `ok = false`: este relay tem a conta, a tem banida (`banida`) ou esta a registá-la.
    Reserva {
        ok: bool,
        #[serde(default)]
        banida: bool,
    },
    Erro { motivo: String },
    // ----- Fase 2 -----
    Feito,
    /// Recusado pelo relay de casa (o motivo vai tal e qual para a app).
    Recusado { motivo: String },
    /// `bundle` e `otpk` em base64.
    Bundle {
        bundle: String,
        #[serde(default)]
        otpk: Option<String>,
    },
    SemBundle,
    BlobEstado { size: u64, received: u64, complete: bool },
    /// `data` em base64.
    BlobDados { offset: u64, size: u64, data: String },
    SemBlob,
    /// `data` em base64.
    Copia { part: u32, parts: u32, data: String },
    SemCopia,
    // ----- Fase 3 -----
    Contagem { n: u64 },
    ListaPremium { entries: Vec<PremiumEntry> },
    ListaBanidas { ids: Vec<UserId> },
    Bloqueio { on: bool, at: u64 },
    OrdemBloqueio { ordem: Option<SignedOrder> },
    /// Resposta a `ConferirCopia`: manda os dados.
    QueroCopia,
}

/// Mensagem a entregar noutro relay (ver `Pedido::Entregar`).
pub struct Mensagem<'a> {
    pub sealed_from: &'a [u8],
    pub ciphertext: &'a [u8],
    pub silent: bool,
    pub wake: Option<WakeKind>,
    pub jovem: bool,
    pub ja: bool,
}

/// O relay de casa disse que nao tem a conta.
fn desconhecida(r: &Entrega) -> bool {
    matches!(r, Entrega::Recusado(motivo) if motivo == crate::protocol::RECIPIENT_UNKNOWN)
}

/// Resultado de entregar uma mensagem noutro relay.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entrega {
    Entregue,
    /// Nenhum relay tem a conta: fica a resposta do relay local.
    NaoEsta,
    /// O relay de casa recusou (ou nao respondeu): este motivo vai para a app.
    Recusado(String),
}

fn b64() -> base64::engine::GeneralPurpose {
    base64::engine::general_purpose::STANDARD
}

/// Os mapas abaixo ficam validos mesmo que uma tarefa pare a meio: o relay continua a usa-los.
fn tranca<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Cache "chave -> nome do relay" (anexos, copias), so em memoria.
struct CacheNomes {
    mapa: Mutex<HashMap<String, (String, Instant)>>,
    dura: Duration,
}

impl CacheNomes {
    fn new(dura: Duration) -> Self {
        Self { mapa: Mutex::new(HashMap::new()), dura }
    }

    fn get(&self, k: &str) -> Option<String> {
        let mut m = tranca(&self.mapa);
        match m.get(k) {
            Some((v, ate)) if Instant::now() < *ate => Some(v.clone()),
            Some(_) => {
                m.remove(k);
                None
            }
            None => None,
        }
    }

    fn put(&self, k: &str, v: &str) {
        let mut m = tranca(&self.mapa);
        if m.len() >= CACHE_LOCAL_MAX {
            let agora = Instant::now();
            m.retain(|_, (_, ate)| *ate > agora);
            if m.len() >= CACHE_LOCAL_MAX {
                m.clear();
            }
        }
        m.insert(k.to_string(), (v.to_string(), Instant::now() + self.dura));
    }

    fn forget(&self, k: &str) {
        tranca(&self.mapa).remove(k);
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct PedidoN {
    n: u64,
    p: Pedido,
}

/// So o numero, para responder a um pedido que este relay ainda nao conhece.
#[derive(Deserialize)]
struct NumeroDoPedido {
    n: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct RespostaN {
    n: u64,
    r: Resposta,
}

// ---------------------------------------------------------------------------
// Resultados para o resto do relay
// ---------------------------------------------------------------------------

/// Resultado de reservar uma conta nova nos pares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reserva {
    /// Pode registar. `por_verificar`: algum par nao respondeu (opcao A1).
    Livre { por_verificar: bool },
    /// Outro relay ja tem a conta (ou esta a registá-la agora): o nome dele, se se sabe.
    NoutroRelay(Option<String>),
    /// Banida noutro relay.
    Banida,
}

/// Onde esta uma conta.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Onde {
    /// Neste relay.
    Aqui,
    /// No relay com este nome.
    Par(String),
    Banida,
    Apagada,
    /// Nenhum relay a tem.
    Nenhum,
    /// Nenhum dos que responderam a tem, mas algum par nao respondeu (nao vai para a cache).
    Incerto,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Origem {
    Local,
    Par(String),
}

struct Envio {
    p: Pedido,
    resp: oneshot::Sender<Resposta>,
}

pub struct Par {
    pub nome: String,
    url: String,
    chave: [u8; 32],
    tx: mpsc::Sender<Envio>,
    ligado: AtomicBool,
    vagas: Semaphore,
    vagas_anexos: Semaphore,
    /// Ha copias na fila deste par.
    por_copiar: Notify,
    /// A ligacao aberta por este par: so ha uma. Avisada, fecha.
    recebida: Mutex<Option<Arc<Notify>>>,
}

impl Par {
    pub fn ligado(&self) -> bool {
        self.ligado.load(Ordering::Relaxed)
    }

    /// Ligacao nova deste par: fecha a anterior e devolve o aviso desta.
    fn receber(&self) -> Arc<Notify> {
        let fechar = Arc::new(Notify::new());
        if let Some(anterior) = tranca(&self.recebida).replace(fechar.clone()) {
            anterior.notify_one();
        }
        fechar
    }
}

pub struct Federacao {
    pub nome: String,
    pares: Vec<Arc<Par>>,
    store: Arc<Store>,
    /// Chave publica do operador (`/etc/qt/operator.pub`, hex). `None`: nenhuma ordem e aceite.
    operador: Option<String>,
    reservas: Mutex<HashMap<UserId, (Origem, Instant)>>,
    cache: Mutex<HashMap<UserId, (Onde, Instant)>>,
    anexos: CacheNomes,
    /// Anexos que nenhum par tem.
    sem_anexo: CacheNomes,
    copias: CacheNomes,
}

impl std::fmt::Debug for Federacao {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pares: Vec<&str> = self.pares.iter().map(|p| p.nome.as_str()).collect();
        f.debug_struct("Federacao").field("nome", &self.nome).field("pares", &pares).finish()
    }
}

impl Federacao {
    /// Arranca a federacao: ouve os pares em `ouvinte` (o `/fed` do HAProxy), liga-se a cada
    /// par e verifica de minuto a minuto as contas registadas com um par em baixo.
    /// `chave_privada`: a chave Noise do relay (a mesma das apps). `operador`: a chave publica do
    /// operador, a mesma de `ServerConfig::operator`.
    pub fn arrancar(
        cfg: FedConfig,
        store: Arc<Store>,
        operador: Option<String>,
        chave_privada: Vec<u8>,
        ouvinte: TcpListener,
    ) -> Arc<Self> {
        let mut filas = Vec::new();
        let pares = cfg
            .pares
            .iter()
            .map(|p| {
                let (tx, rx) = mpsc::channel(1024);
                filas.push(rx);
                Arc::new(Par {
                    nome: p.nome.clone(),
                    url: p.url.clone(),
                    chave: hex32(&p.chave.to_ascii_lowercase()).expect("validado"),
                    tx,
                    ligado: AtomicBool::new(false),
                    vagas: Semaphore::new(EM_CURSO),
                    vagas_anexos: Semaphore::new(EM_CURSO_ANEXOS),
                    por_copiar: Notify::new(),
                    recebida: Mutex::new(None),
                })
            })
            .collect::<Vec<_>>();
        let fed = Arc::new(Federacao {
            nome: cfg.nome,
            pares,
            store,
            operador,
            reservas: Mutex::new(HashMap::new()),
            cache: Mutex::new(HashMap::new()),
            anexos: CacheNomes::new(CACHE_ANEXO),
            sem_anexo: CacheNomes::new(CACHE_NEGATIVA),
            copias: CacheNomes::new(CACHE_COPIA),
        });
        for (par, rx) in fed.pares.iter().cloned().zip(filas) {
            tokio::spawn(manter_ligacao(fed.clone(), par, rx, chave_privada.clone()));
        }
        tokio::spawn(ouvir(fed.clone(), ouvinte, chave_privada));
        let f = fed.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(VERIFICAR_CADA);
            tick.tick().await;
            loop {
                tick.tick().await;
                f.verificar_pendentes().await;
                f.encaminhar_pendentes().await;
            }
        });
        for par in fed.pares.iter().cloned() {
            let f = fed.clone();
            tokio::spawn(async move {
                loop {
                    let _ = tokio::time::timeout(COPIAR_CADA, par.por_copiar.notified()).await;
                    f.sincronizar_copias(&par).await;
                }
            });
        }
        let f = fed.clone();
        tokio::spawn(async move {
            tokio::time::sleep(REVER_PRIMEIRA).await;
            loop {
                f.rever_copias().await;
                tokio::time::sleep(REVER_CADA).await;
            }
        });
        fed
    }

    pub fn pares(&self) -> &[Arc<Par>] {
        &self.pares
    }

    /// Pergunta a um par. `None`: desligado, ocupado, sem resposta a tempo ou erro.
    async fn perguntar(&self, par: &Par, p: Pedido) -> Option<Resposta> {
        self.perguntar_com_erro(par, p).await.filter(|r| !matches!(r, Resposta::Erro { .. }))
    }

    /// Como `perguntar`, mas o erro que o par devolve chega a quem perguntou.
    async fn perguntar_com_erro(&self, par: &Par, p: Pedido) -> Option<Resposta> {
        if !par.ligado() {
            return None;
        }
        let lenta = matches!(
            p,
            Pedido::InfoBlob { .. }
                | Pedido::LerBlob { .. }
                | Pedido::ApagarBlob { .. }
                | Pedido::LerCopia { .. }
                | Pedido::GuardarCopia { .. }
        );
        let pedido = async {
            let _lenta = if lenta { Some(par.vagas_anexos.acquire().await.ok()?) } else { None };
            let _vaga = par.vagas.acquire().await.ok()?;
            let (tx, rx) = oneshot::channel();
            par.tx.try_send(Envio { p, resp: tx }).ok()?;
            rx.await.ok()
        };
        tokio::time::timeout(TEMPO_PERGUNTA, pedido).await.ok().flatten()
    }

    /// Estados destas contas em cada par (`None` = esse par nao respondeu).
    async fn estados_nos_pares(&self, ids: &[UserId]) -> Vec<(String, Option<Vec<Estado>>)> {
        let perguntas = self.pares.iter().map(|par| async move {
            let mut todos = Vec::with_capacity(ids.len());
            for lote in ids.chunks(MAX_IDS) {
                match self.perguntar(par, Pedido::OndeEsta { ids: lote.to_vec() }).await {
                    Some(Resposta::Aqui { estados }) if estados.len() == lote.len() => todos.extend(estados),
                    _ => return (par.nome.clone(), None),
                }
            }
            (par.nome.clone(), Some(todos))
        });
        join_all(perguntas).await
    }

    // ----- Registo unico -----

    /// Antes de registar uma conta NOVA (sem bundle neste relay): reserva-a em todos os pares.
    /// Chamar `libertar` depois do registo (ou da recusa).
    pub async fn reservar(&self, id: &str) -> Reserva {
        {
            let mut r = tranca(&self.reservas);
            let agora = Instant::now();
            r.retain(|_, (_, t)| agora.duration_since(*t) < RESERVA);
            match r.get(id) {
                Some((Origem::Par(p), _)) => return Reserva::NoutroRelay(Some(p.clone())),
                _ => {
                    r.insert(id.to_string(), (Origem::Local, agora));
                }
            }
        }
        let respostas = join_all(self.pares.iter().map(|p| async move {
            (p.nome.clone(), self.perguntar(p, Pedido::Reservar { id: id.to_string() }).await)
        }))
        .await;
        let mut resultado = Reserva::Livre { por_verificar: false };
        for (nome, r) in respostas {
            match r {
                Some(Resposta::Reserva { banida: true, .. }) => return self.recusar(id, Reserva::Banida),
                Some(Resposta::Reserva { ok: false, .. }) => resultado = Reserva::NoutroRelay(Some(nome)),
                Some(Resposta::Reserva { ok: true, .. }) => {}
                _ => {
                    if resultado == (Reserva::Livre { por_verificar: false }) {
                        resultado = Reserva::Livre { por_verificar: true };
                    }
                }
            }
        }
        if matches!(resultado, Reserva::NoutroRelay(_)) {
            return self.recusar(id, resultado);
        }
        resultado
    }

    fn recusar(&self, id: &str, r: Reserva) -> Reserva {
        self.libertar(id);
        r
    }

    /// Acaba a reserva local (a conta ja tem bundle aqui, ou o registo foi recusado).
    pub fn libertar(&self, id: &str) {
        let mut r = tranca(&self.reservas);
        if matches!(r.get(id), Some((Origem::Local, _))) {
            r.remove(id);
        }
    }

    /// Outro relay quer registar `id`.
    async fn reserva_pedida(&self, par: &str, id: &str) -> Resposta {
        if !is_valid_user_id(id) {
            return Resposta::Erro { motivo: "id invalido".into() };
        }
        match self.store.fed_estado(id).await {
            Ok(Estado::Tenho | Estado::TenhoPorVerificar) => return Resposta::Reserva { ok: false, banida: false },
            Ok(Estado::Banida) => return Resposta::Reserva { ok: false, banida: true },
            Ok(_) => {}
            Err(_) => return Resposta::Erro { motivo: "erro interno".into() },
        }
        reservar_para_par(&mut tranca(&self.reservas), par, id, Instant::now())
    }

    // ----- Descoberta -----

    /// Onde esta esta conta: primeiro a base deste relay, depois a cache, depois os pares.
    pub async fn onde_esta(&self, id: &str) -> Onde {
        self.onde_estao(&[id.to_string()]).await.pop().unwrap_or(Onde::Incerto)
    }

    /// Como `onde_esta`, para varias contas (um pedido por par por cada `MAX_IDS`).
    pub async fn onde_estao(&self, ids: &[UserId]) -> Vec<Onde> {
        let mut out: Vec<Option<Onde>> = vec![None; ids.len()];
        let mut perguntar = Vec::new();
        let mut locais = Vec::with_capacity(ids.len());
        for (i, id) in ids.iter().enumerate() {
            let local = if is_valid_user_id(id) { self.store.fed_estado(id).await.ok() } else { Some(Estado::NaoTenho) };
            if matches!(local, Some(Estado::Tenho | Estado::TenhoPorVerificar)) {
                out[i] = Some(Onde::Aqui);
            } else if let Some(c) = self.da_cache(id) {
                out[i] = Some(c);
            } else if is_valid_user_id(id) {
                perguntar.push(i);
            } else {
                out[i] = Some(Onde::Nenhum);
            }
            locais.push(local);
        }
        if !perguntar.is_empty() {
            let lista: Vec<UserId> = perguntar.iter().map(|&i| ids[i].clone()).collect();
            let respostas = self.estados_nos_pares(&lista).await;
            for (k, &i) in perguntar.iter().enumerate() {
                let mut sem_resposta = locais[i].is_none();
                let mut onde = None;
                let (mut banida, mut apagada) = (locais[i] == Some(Estado::Banida), locais[i] == Some(Estado::Apagada));
                for (nome, estados) in &respostas {
                    match estados.as_ref().map(|e| e[k]) {
                        Some(Estado::Tenho | Estado::TenhoPorVerificar) => onde = Some(Onde::Par(nome.clone())),
                        Some(Estado::Banida) => banida = true,
                        Some(Estado::Apagada) => apagada = true,
                        Some(Estado::NaoTenho) => {}
                        None => sem_resposta = true,
                    }
                }
                let resultado = match onde {
                    Some(o) => o,
                    None if banida => Onde::Banida,
                    None if sem_resposta => Onde::Incerto,
                    None if apagada => Onde::Apagada,
                    None => Onde::Nenhum,
                };
                if resultado != Onde::Incerto {
                    self.para_cache(&ids[i], resultado.clone());
                }
                out[i] = Some(resultado);
            }
        }
        out.into_iter().map(|o| o.unwrap_or(Onde::Incerto)).collect()
    }

    /// Esquece o que sabia desta conta (ex.: o relay de casa disse que ja nao a tem).
    pub fn esquecer(&self, id: &str) {
        tranca(&self.cache).remove(id);
    }

    fn da_cache(&self, id: &str) -> Option<Onde> {
        let mut c = tranca(&self.cache);
        let (onde, ate) = c.get(id)?.clone();
        if Instant::now() < ate {
            Some(onde)
        } else {
            c.remove(id);
            None
        }
    }

    fn para_cache(&self, id: &str, onde: Onde) {
        let dura = if matches!(onde, Onde::Par(_)) { CACHE_POSITIVA } else { CACHE_NEGATIVA };
        let mut c = tranca(&self.cache);
        if c.len() >= CACHE_MAX {
            let agora = Instant::now();
            c.retain(|_, (_, ate)| *ate > agora);
            if c.len() >= CACHE_MAX {
                c.clear();
            }
        }
        c.insert(id.to_string(), (onde, Instant::now() + dura));
    }

    // ----- Verificacao das contas registadas com um par em baixo (A1) -----

    /// Uma volta: ate 500 contas por verificar. Devolve (verificadas, largadas).
    pub async fn verificar_pendentes(&self) -> (usize, usize) {
        enum Decisao {
            Verificada,
            Esperar,
            /// A conta e do relay com este nome.
            Largar(String),
            Banida(String),
        }
        let falhou = || crate::stats::inc(&crate::stats::STATS.fed_verify_failed);
        let Ok(ids) = self.store.fed_por_verificar(500).await else {
            falhou();
            return (0, 0);
        };
        if ids.is_empty() {
            return (0, 0);
        }
        let respostas = self.estados_nos_pares(&ids).await;
        let (mut verificadas, mut largadas) = (0, 0);
        for (k, id) in ids.iter().enumerate() {
            match self.store.fed_estado(id).await {
                Ok(Estado::TenhoPorVerificar) => {}
                Ok(_) => {
                    // Ja nao tem a conta (apagada, expirou, banida): so limpa a marca.
                    if self.store.fed_verificado(id).await.is_err() {
                        falhou();
                    }
                    continue;
                }
                Err(_) => {
                    falhou();
                    continue;
                }
            }
            let mut decisao = Decisao::Verificada;
            for (nome, estados) in &respostas {
                match estados.as_ref().map(|e| e[k]) {
                    None => {
                        if matches!(decisao, Decisao::Verificada) {
                            decisao = Decisao::Esperar;
                        }
                    }
                    // Banida noutro relay: sai daqui e fica por conta dele. O banimento em si so
                    // entra com uma ordem assinada pelo operador.
                    Some(Estado::Banida) => {
                        decisao = Decisao::Banida(nome.clone());
                        break;
                    }
                    Some(Estado::Tenho) => decisao = Decisao::Largar(nome.clone()),
                    // Os dois registaram sem verificar: fica no relay de nome menor.
                    Some(Estado::TenhoPorVerificar) if nome.as_str() < self.nome.as_str() => {
                        decisao = Decisao::Largar(nome.clone())
                    }
                    Some(_) => {}
                }
            }
            let feito = match decisao {
                Decisao::Esperar => continue,
                Decisao::Verificada => {
                    match self.store.fed_verificado(id).await {
                        Ok(()) => verificadas += 1,
                        Err(_) => falhou(),
                    }
                    continue;
                }
                // A marca primeiro: se algo falhar a seguir, a volta seguinte repete.
                Decisao::Largar(casa) => {
                    self.store.fed_marcar_movida(id, &casa).await.is_ok() && self.store.fed_largar(id).await.is_ok()
                }
                Decisao::Banida(casa) => {
                    self.store.fed_marcar_movida(id, &casa).await.is_ok()
                        && self.store.fed_largar(id).await.is_ok()
                        && self.store.esvaziar_fila(id).await.is_ok()
                }
            };
            if !feito {
                falhou();
            } else {
                // Sem bundle aqui: fecha as ligacoes da conta; ao voltar, a app sabe onde ela esta.
                crate::limits::UserSlot::forget_registered(id);
                crate::limits::UserSlot::close_all(id);
                self.esquecer(id);
                largadas += 1;
            }
        }
        if verificadas + largadas > 0 {
            println!("federacao: {verificadas} contas verificadas, {largadas} largadas (de outro relay)");
        }
        (verificadas, largadas)
    }

    /// Passa ao relay da conta as mensagens que ficaram aqui enquanto ela esteve neste (conta
    /// recuperada com o relay dela em baixo). Cada uma so sai daqui depois de o outro a guardar.
    /// Devolve quantas passou.
    pub async fn encaminhar_pendentes(&self) -> usize {
        // Uma por conta e por volta: a seguinte tenta outra vez.
        let falhou = || crate::stats::inc(&crate::stats::STATS.fed_forward_failed);
        let Ok(ids) = self.store.fed_por_encaminhar(500).await else {
            falhou();
            return 0;
        };
        let mut passadas = 0;
        for id in ids {
            match self.store.is_registered(&id).await {
                // Voltou a registar-se aqui: as mensagens sao dela aqui.
                Ok(true) => {
                    if self.store.fed_encaminhada(&id).await.is_err() {
                        falhou();
                    }
                    continue;
                }
                Ok(false) => {}
                Err(_) => {
                    falhou();
                    continue;
                }
            }
            let casa = match self.store.fed_movida(&id).await {
                Ok(Some(c)) => c,
                Ok(None) => {
                    if self.store.fed_encaminhada(&id).await.is_err() {
                        falhou();
                    }
                    continue;
                }
                Err(_) => {
                    falhou();
                    continue;
                }
            };
            // Relay que ja nao esta na lista, ou desligado: ficam aqui ate ele voltar.
            let Some(par) = self.par(&casa) else {
                falhou();
                continue;
            };
            // So sai da lista numa volta que a encontre ja vazia: apanha o que chegou entretanto.
            let mut vazia_a_partida = true;
            'fila: loop {
                let Ok(mensagens) = self.store.peek_messages(&id, 60_000).await else {
                    falhou();
                    break;
                };
                if mensagens.is_empty() {
                    if vazia_a_partida && self.store.fed_encaminhada(&id).await.is_err() {
                        falhou();
                    }
                    break;
                }
                vazia_a_partida = false;
                for m in mensagens {
                    let pedido = Pedido::Entregar {
                        to: id.clone(),
                        sealed_from: b64().encode(&m.sealed_from),
                        ciphertext: b64().encode(&m.ciphertext),
                        silent: false,
                        wake: None,
                        jovem: false,
                        ja: true,
                    };
                    if !matches!(self.perguntar(par, pedido).await, Some(Resposta::Feito)) {
                        falhou();
                        break 'fila;
                    }
                    if self.store.ack_messages(&id, &[m.id]).await.is_err() {
                        falhou();
                        break 'fila;
                    }
                    passadas += 1;
                }
            }
        }
        if passadas > 0 {
            println!("federacao: {passadas} mensagens passadas ao relay da conta");
        }
        passadas
    }

    // ----- Copias de recuperacao nos dois relays -----

    /// A copia desta conta mudou aqui (gravada, apagada ou banida): fica na fila de cada par,
    /// mesmo que esteja em baixo.
    pub async fn copia_mudou(&self, owner: &str) {
        for par in &self.pares {
            if self.store.bk_sync_add(&par.nome, owner).await.is_ok() {
                par.por_copiar.notify_one();
            }
        }
    }

    /// A app abriu e a copia so ganhou prazo: avisa os pares ligados. Com um par em baixo nao
    /// se guarda nada (a proxima abertura ou a revisao tratam disso).
    pub async fn copia_renovada(&self, owner: &str) {
        for par in self.pares.iter().filter(|p| p.ligado()) {
            if self.store.bk_sync_add(&par.nome, owner).await.is_ok() {
                par.por_copiar.notify_one();
            }
        }
    }

    /// Passa pelas copias no disco das contas deste relay e confirma-as nos pares ligados
    /// (copias anteriores a esta versao, relay novo na lista). Devolve quantas contas viu.
    pub async fn rever_copias(&self) -> usize {
        let mut vistas = 0;
        for prefixo in 0..=u8::MAX {
            if self.pares.is_empty() {
                break;
            }
            let Ok(owners) = self.store.backup_owners(prefixo).await else { continue };
            for owner in owners {
                if !matches!(self.store.is_registered(&owner).await, Ok(true)) {
                    continue;
                }
                // Ao ritmo do par mais lento, para a fila nunca crescer.
                for par in &self.pares {
                    while par.ligado() && matches!(self.store.bk_sync_len(&par.nome).await, Ok(n) if n > REVER_FILA_MAX) {
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                }
                self.copia_renovada(&owner).await;
                vistas += 1;
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        vistas
    }

    /// Esvazia a fila de copias de um par. O que falhar volta a fila.
    async fn sincronizar_copias(&self, par: &Par) {
        let mut falhas = 0;
        while par.ligado() && falhas < 3 {
            let Ok(Some(owner)) = self.store.bk_sync_take(&par.nome).await else { break };
            if self.enviar_copia(par, &owner).await {
                falhas = 0;
            } else {
                let _ = self.store.bk_sync_add(&par.nome, &owner).await;
                falhas += 1;
            }
        }
    }

    /// Poe o par com o mesmo estado da copia desta conta. Verdadeiro: nao ha mais nada a fazer.
    async fn enviar_copia(&self, par: &Par, owner: &str) -> bool {
        let Ok(estado) = self.store.backup_state(owner).await else { return false };
        let at = estado.at;
        let pedido = match &estado.copia {
            Some(c) => Pedido::ConferirCopia {
                owner: owner.to_string(),
                lookup: c.lookup.clone(),
                generation: c.generation.clone(),
                at,
                ttl: c.ttl as u64,
            },
            None => {
                let Ok(guardada) = self.store.prova(owner).await else { return false };
                // Sem copia, a hora do pedido do dono.
                let at = at.max(guardada.as_ref().map_or(0, |g| g.recebida_ms));
                if at == 0 {
                    return true;
                }
                let Ok(e) = self.store.fed_estado(owner).await else { return false };
                Pedido::ApagarCopia { owner: owner.to_string(), at, conta: e == Estado::Apagada, prova: guardada.map(|g| g.prova) }
            }
        };
        match self.perguntar_com_erro(par, pedido).await {
            Some(Resposta::Feito | Resposta::Recusado { .. }) => return true,
            Some(Resposta::QueroCopia) => {}
            _ => return false,
        }
        let Some(c) = estado.copia else { return false };
        let Ok(Some(partes)) = self.store.backup_all_parts(&c).await else { return false };
        for (i, dados) in partes.iter().enumerate() {
            let pedido = Pedido::GuardarCopia {
                owner: owner.to_string(),
                lookup: c.lookup.clone(),
                generation: c.generation.clone(),
                at,
                ttl: c.ttl as u64,
                part: i as u32,
                parts: c.parts,
                data: b64().encode(dados),
            };
            match self.perguntar_com_erro(par, pedido).await {
                Some(Resposta::Feito) => {}
                Some(Resposta::Recusado { .. }) => return true,
                _ => return false,
            }
        }
        true
    }

    /// Um par diz que a copia (ou a conta) foi apagada. O que for de uma conta deste relay so sai
    /// com a assinatura do dono, feita depois do registo da conta; de outra conta, sai como antes.
    /// Falso: ficou tudo como estava, por faltar a assinatura.
    async fn apagar_pedido(&self, owner: &str, at: u64, conta: bool, prova: Option<Prova>) -> Result<bool, crate::store::StoreError> {
        let copia_em = self.store.backup_state(owner).await?.at;
        // A marca `movida` nasce do que um par responde: nao chega para dispensar a assinatura.
        let daqui = self.store.is_registered(owner).await? || self.store.fed_movida(owner).await?.is_some();
        if daqui {
            let Some(p) = prova.filter(|p| p.vale_de_um_par(owner)) else { return Ok(false) };
            let assinada_em = p.at_ms.min(at);
            if self.store.registada_em(owner).await? >= assinada_em {
                return Ok(false);
            }
            if !p.conta {
                if copia_em > assinada_em {
                    return Ok(false);
                }
                self.store.replica_delete(owner, at).await?;
                return Ok(true);
            }
            self.apagar_conta(owner).await?;
            self.store.replica_delete(owner, at.max(copia_em)).await?;
            crate::limits::UserSlot::close_all(owner);
            return Ok(true);
        }
        // Aqui mudou depois: fica como esta.
        if copia_em > at {
            return Ok(true);
        }
        if conta {
            self.apagar_conta(owner).await?;
        }
        self.store.replica_delete(owner, at).await?;
        Ok(true)
    }

    async fn apagar_conta(&self, owner: &str) -> Result<(), crate::store::StoreError> {
        self.store.delete_account(owner).await?;
        self.store.set_premium(owner, 0).await?;
        crate::limits::UserSlot::forget_registered(owner);
        self.esquecer(owner);
        Ok(())
    }

    fn par(&self, nome: &str) -> Option<&Arc<Par>> {
        self.pares.iter().find(|p| p.nome == nome)
    }

    // ----- Fase 2: pedidos encaminhados para o relay de casa -----

    /// Mensagem para uma conta que nao esta neste relay. Se o relay de casa disser que ja nao a
    /// tem (cache antiga), esquece e procura outra vez (uma vez).
    pub async fn entregar(&self, to: &str, m: &Mensagem<'_>) -> Entrega {
        for tentativa in 0..2 {
            let nome = match self.onde_esta(to).await {
                Onde::Par(n) => n,
                Onde::Incerto => return Entrega::Recusado(crate::protocol::FED_UNAVAILABLE.into()),
                _ => return Entrega::NaoEsta,
            };
            let r = self.entregar_ao_par(&nome, to, m).await;
            if tentativa == 1 || !desconhecida(&r) {
                return r;
            }
        }
        Entrega::NaoEsta
    }

    /// Mensagem para uma conta que ja se sabe estar noutro relay: vai logo para la, sem a procurar
    /// primeiro aqui. `None`: nao se sabe, ou afinal ja la nao esta. Uma conta que passa para este
    /// relay sai da cache ao registar-se.
    pub async fn entregar_conhecida(&self, to: &str, m: &Mensagem<'_>) -> Option<Entrega> {
        let Onde::Par(nome) = self.da_cache(to)? else { return None };
        Some(self.entregar_ao_par(&nome, to, m).await).filter(|r| !desconhecida(r) && *r != Entrega::NaoEsta)
    }

    async fn entregar_ao_par(&self, nome: &str, to: &str, m: &Mensagem<'_>) -> Entrega {
        let Some(par) = self.par(nome) else { return Entrega::NaoEsta };
        let pedido = Pedido::Entregar {
            to: to.to_string(),
            sealed_from: b64().encode(m.sealed_from),
            ciphertext: b64().encode(m.ciphertext),
            silent: m.silent,
            wake: m.wake,
            jovem: m.jovem,
            ja: m.ja,
        };
        match self.perguntar(par, pedido).await {
            Some(Resposta::Feito) => Entrega::Entregue,
            Some(Resposta::Recusado { motivo }) => {
                if motivo == crate::protocol::RECIPIENT_UNKNOWN {
                    self.esquecer(to);
                }
                Entrega::Recusado(motivo)
            }
            _ => Entrega::Recusado(crate::protocol::FED_UNAVAILABLE.into()),
        }
    }

    /// Bundle de uma conta de outro relay: `PreKeyBundle`, ou `None` (nenhum relay a tem).
    pub async fn pedir_bundle(&self, id: &str) -> Option<ServerMessage> {
        let Onde::Par(nome) = self.onde_esta(id).await else { return None };
        let par = self.par(&nome)?;
        match self.perguntar(par, Pedido::PedirBundle { id: id.to_string() }).await? {
            Resposta::Bundle { bundle, otpk } => {
                let bundle_bytes = b64().decode(bundle).ok()?;
                let one_time_pre_key = otpk.and_then(|k| b64().decode(k).ok()).filter(|k| k.len() == crate::protocol::OTPK_LEN);
                Some(ServerMessage::PreKeyBundle { bundle_bytes, one_time_pre_key })
            }
            Resposta::SemBundle => {
                self.esquecer(id);
                None
            }
            _ => None,
        }
    }

    /// A resposta sobre este anexo ja esta em memoria (nao vai perguntar a nenhum par)?
    pub fn anexo_conhecido(&self, blob_id: &str) -> bool {
        self.anexos.get(blob_id).is_some() || self.sem_anexo.get(blob_id).is_some()
    }

    /// Que par tem este anexo (pergunta a todos e guarda a resposta). Devolve tambem o estado.
    async fn par_do_anexo(&self, blob_id: &str) -> Option<(Arc<Par>, Option<Resposta>)> {
        if let Some(par) = self.anexos.get(blob_id).and_then(|n| self.par(&n).cloned()) {
            return Some((par, None));
        }
        if self.sem_anexo.get(blob_id).is_some() {
            return None;
        }
        let perguntas = self.pares.iter().map(|par| async move {
            (par.clone(), self.perguntar(par, Pedido::InfoBlob { blob_id: blob_id.to_string() }).await)
        });
        let mut todos_responderam = true;
        for (par, r) in join_all(perguntas).await {
            match r {
                Some(r @ Resposta::BlobEstado { .. }) => {
                    self.anexos.put(blob_id, &par.nome);
                    return Some((par, Some(r)));
                }
                Some(_) => {}
                None => todos_responderam = false,
            }
        }
        if todos_responderam {
            self.sem_anexo.put(blob_id, "");
        }
        None
    }

    /// `BlobInfo` de um anexo guardado noutro relay. `None`: nenhum o tem.
    pub async fn info_anexo(&self, blob_id: &str) -> Option<ServerMessage> {
        if !crate::blobs::is_valid_blob_id(blob_id) {
            return None;
        }
        let (par, estado) = self.par_do_anexo(blob_id).await?;
        let estado = match estado {
            Some(e) => e,
            None => self.perguntar(&par, Pedido::InfoBlob { blob_id: blob_id.to_string() }).await?,
        };
        match estado {
            Resposta::BlobEstado { size, received, complete } => Some(ServerMessage::BlobStatus { size, received, complete }),
            _ => {
                self.anexos.forget(blob_id);
                None
            }
        }
    }

    /// `BlobGet` de um anexo guardado noutro relay (o relay de quem o enviou).
    pub async fn ler_anexo(&self, blob_id: &str, offset: u64) -> Option<ServerMessage> {
        if !crate::blobs::is_valid_blob_id(blob_id) {
            return None;
        }
        let (par, _) = self.par_do_anexo(blob_id).await?;
        match self.perguntar(&par, Pedido::LerBlob { blob_id: blob_id.to_string(), offset }).await? {
            Resposta::BlobDados { offset, size, data } => Some(ServerMessage::BlobData { offset, size, data }),
            Resposta::Recusado { motivo } => Some(ServerMessage::Error { reason: motivo }),
            _ => {
                self.anexos.forget(blob_id);
                None
            }
        }
    }

    /// `BlobDelete` de um anexo de outro relay (quem recebeu ja o tem).
    pub async fn apagar_anexo(&self, blob_id: &str) {
        if !crate::blobs::is_valid_blob_id(blob_id) {
            return;
        }
        if let Some((par, _)) = self.par_do_anexo(blob_id).await {
            if !matches!(self.perguntar(&par, Pedido::ApagarBlob { blob_id: blob_id.to_string() }).await, Some(Resposta::Feito)) {
                // Fica la ate ao prazo dele.
                crate::stats::inc(&crate::stats::STATS.fed_blob_delete_failed);
            }
        }
        self.anexos.forget(blob_id);
    }

    /// Parte de uma copia de recuperacao guardada noutro relay (telemovel novo, conta noutro relay).
    /// Um par que nao responde (ou responde com erro) pode te-la: sai um erro e nao "nao ha
    /// copia". `None`: todos responderam e nenhum a tem.
    pub async fn ler_copia(&self, lookup: &str, part: u32) -> Option<ServerMessage> {
        let pedido = || Pedido::LerCopia { lookup: lookup.to_string(), part };
        let ler = |r: Option<Resposta>| match r {
            Some(Resposta::Copia { part, parts, data }) => Some(ServerMessage::BackupPart { part, parts, data }),
            _ => None,
        };
        if let Some(par) = self.copias.get(lookup).and_then(|n| self.par(&n).cloned()) {
            if let Some(m) = ler(self.perguntar(&par, pedido()).await) {
                return Some(m);
            }
            self.copias.forget(lookup);
        }
        let perguntas = self.pares.iter().map(|par| async move { (par.nome.clone(), self.perguntar_com_erro(par, pedido()).await) });
        let mut falhou = false;
        for (nome, r) in join_all(perguntas).await {
            falhou |= matches!(r, None | Some(Resposta::Erro { .. }));
            if let Some(m) = ler(r) {
                self.copias.put(lookup, &nome);
                return Some(m);
            }
        }
        falhou.then(|| ServerMessage::Error { reason: "erro interno".into() })
    }

    // ----- Operador -----

    /// Passa uma ordem assinada a um par. O erro diz porque nao ficou cumprida la.
    async fn ordem_ao_par(&self, par: &Par, ordem: &SignedOrder) -> Result<Resposta, String> {
        match self.perguntar_com_erro(par, Pedido::Ordem { ordem: ordem.clone() }).await {
            Some(r @ (Resposta::Feito | Resposta::ListaBanidas { .. } | Resposta::ListaPremium { .. })) => Ok(r),
            Some(Resposta::Erro { motivo }) if motivo == PEDIDO_DESCONHECIDO => Err(crate::ordens::PAR_ANTIGO.into()),
            Some(Resposta::Erro { motivo } | Resposta::Recusado { motivo }) => {
                Err(motivo.chars().filter(|c| !c.is_control()).take(200).collect())
            }
            Some(_) => Err("resposta inesperada".into()),
            None => Err(crate::ordens::SEM_RESPOSTA.into()),
        }
    }

    pub async fn passar_ordem(&self, nome: &str, ordem: &SignedOrder) -> Result<Resposta, String> {
        match self.par(nome) {
            Some(par) => self.ordem_ao_par(par, ordem).await,
            None => Err(crate::ordens::SEM_RESPOSTA.into()),
        }
    }

    /// Passa a ordem a todos os pares: o nome de cada um e o que respondeu.
    pub async fn passar_ordem_a_todos(&self, ordem: &SignedOrder) -> Vec<(String, Result<Resposta, String>)> {
        join_all(self.pares.iter().map(|p| async move { (p.nome.clone(), self.ordem_ao_par(p, ordem).await) })).await
    }

    /// Algum par tem esta conta banida, ou nao respondeu?
    pub async fn banida_noutro(&self, id: &str) -> bool {
        self.estados_nos_pares(&[id.to_string()])
            .await
            .iter()
            .any(|(_, e)| e.as_ref().is_none_or(|e| e.first() == Some(&Estado::Banida)))
    }

    /// Pessoas com a app ligada aos outros relays (os que responderem).
    pub async fn online_nos_pares(&self) -> u64 {
        join_all(self.pares.iter().map(|p| self.perguntar(p, Pedido::Admin { a: AdminFed::Online })))
            .await
            .into_iter()
            .map(|r| if let Some(Resposta::Contagem { n }) = r { n } else { 0 })
            .fold(0, u64::saturating_add)
    }

    /// Ordem de um par: so se for do operador, dentro do prazo e mais recente do que a ultima.
    async fn ordem_recebida(&self, ordem: SignedOrder) -> Resposta {
        let feita = match crate::ordens::confirmar(self.operador.as_deref(), &ordem) {
            Ok(o) => crate::ordens::cumprir(&self.store, Some(self), &ordem, &o).await,
            Err(m) => Err(m.to_string()),
        };
        match feita {
            Ok(Feita::Feito) => Resposta::Feito,
            Ok(Feita::Banidas(ids)) => Resposta::ListaBanidas { ids },
            Ok(Feita::Premium(entries)) => Resposta::ListaPremium { entries },
            Err(motivo) => Resposta::Recusado { motivo },
        }
    }

    /// O par mandou a ultima ordem dele do bloqueio premium: fica a mais recente das duas.
    async fn bloqueio_recebido(&self, dele: Option<SignedOrder>) -> Resposta {
        if let Some(o) = &dele {
            if let Err(motivo) = crate::ordens::acertar_bloqueio(&self.store, self.operador.as_deref(), o).await {
                return Resposta::Recusado { motivo };
            }
        }
        match self.store.premium_enforce_order().await {
            Ok(ordem) => Resposta::OrdemBloqueio { ordem },
            Err(_) => Resposta::Erro { motivo: "erro interno".into() },
        }
    }

    /// Ligacao nova a um par: acerta o bloqueio premium (o par pode ter estado em baixo quando o
    /// operador o mudou). Um relay antigo nao conhece a pergunta e fica tudo como esta.
    async fn acertar_bloqueio(&self, par: &Par) {
        let Ok(ordem) = self.store.premium_enforce_order().await else { return };
        if let Some(Resposta::OrdemBloqueio { ordem: Some(dele) }) = self.perguntar(par, Pedido::OrdemBloqueio { ordem }).await {
            if let Ok(true) = crate::ordens::acertar_bloqueio(&self.store, self.operador.as_deref(), &dele).await {
                println!("federacao: bloqueio acertado com {}", par.nome);
            }
        }
    }

    /// Dados de uma copia vindos de um par: so formatos validos, e nunca com hora no futuro.
    fn copia_valida(owner: &str, lookup: &str, generation: &str, at: u64) -> bool {
        use crate::protocol::is_hex_of_len;
        is_valid_user_id(owner)
            && is_hex_of_len(lookup, 64)
            && is_hex_of_len(generation, 16)
            && at <= crate::store::now_ms() + 10 * 60 * 1000
    }

    /// Responde a um pedido de um par (ja autenticado como `par`).
    async fn responder(&self, par: &str, p: Pedido) -> Resposta {
        match p {
            Pedido::Ola { .. } => Resposta::Erro { motivo: "ola repetido".into() },
            Pedido::Reservar { id } => self.reserva_pedida(par, &id).await,
            Pedido::OndeEsta { ids } => {
                if ids.len() > MAX_IDS {
                    return Resposta::Erro { motivo: "demasiados ids".into() };
                }
                let mut estados = Vec::with_capacity(ids.len());
                for id in &ids {
                    if !is_valid_user_id(id) {
                        estados.push(Estado::NaoTenho);
                        continue;
                    }
                    match self.store.fed_estado(id).await {
                        Ok(e) => estados.push(e),
                        Err(_) => return Resposta::Erro { motivo: "erro interno".into() },
                    }
                }
                Resposta::Aqui { estados }
            }
            Pedido::Admin { a: AdminFed::Online } => {
                Resposta::Contagem { n: crate::limits::UserSlot::users_online(None) as u64 }
            }
            Pedido::Admin { .. } => Resposta::Recusado { motivo: crate::ordens::SEM_ASSINATURA.into() },
            Pedido::Ordem { ordem } => self.ordem_recebida(ordem).await,
            Pedido::OrdemBloqueio { ordem } => self.bloqueio_recebido(ordem).await,
            Pedido::Entregar { to, sealed_from, ciphertext, silent, wake, jovem, ja } => {
                self.entrega_pedida(to, &sealed_from, &ciphertext, silent, wake, jovem, ja).await
            }
            Pedido::Bloqueio { .. } => match self.store.premium_enforce_state().await {
                Ok((on, at)) => Resposta::Bloqueio { on, at },
                Err(_) => Resposta::Erro { motivo: "erro interno".into() },
            },
            Pedido::ConferirCopia { owner, lookup, generation, at, ttl } => {
                if !Self::copia_valida(&owner, &lookup, &generation, at) {
                    return Resposta::Recusado { motivo: "copia invalida".into() };
                }
                let ttl = ttl.clamp(1, crate::store::BACKUP_TTL_SECONDS as u64) as i64;
                match self.store.replica_check(&owner, &lookup, &generation, at, ttl).await {
                    Ok(true) => Resposta::QueroCopia,
                    Ok(false) => Resposta::Feito,
                    Err(_) => Resposta::Erro { motivo: "erro interno".into() },
                }
            }
            Pedido::GuardarCopia { owner, lookup, generation, at, ttl, part, parts, data } => {
                use crate::protocol::{BACKUP_PARTS_MAX, BACKUP_PART_MAX};
                let dados = b64().decode(data).ok().filter(|d| !d.is_empty() && d.len() <= BACKUP_PART_MAX);
                let (Some(dados), true) = (dados, Self::copia_valida(&owner, &lookup, &generation, at)) else {
                    return Resposta::Recusado { motivo: "copia invalida".into() };
                };
                if parts == 0 || parts > BACKUP_PARTS_MAX || part >= parts {
                    return Resposta::Recusado { motivo: "copia invalida".into() };
                }
                let ttl = ttl.clamp(1, crate::store::BACKUP_TTL_SECONDS as u64) as i64;
                match self.store.replica_put(&owner, &lookup, &generation, part, parts, dados, at, ttl).await {
                    Ok(()) => Resposta::Feito,
                    Err(crate::store::StoreError::BackupNotOwner) => Resposta::Recusado { motivo: "copia de outra conta".into() },
                    Err(_) => Resposta::Erro { motivo: "erro interno".into() },
                }
            }
            Pedido::ApagarCopia { owner, at, conta, prova } => {
                if !is_valid_user_id(&owner) || at > crate::store::now_ms() + 10 * 60 * 1000 {
                    return Resposta::Recusado { motivo: "copia invalida".into() };
                }
                match self.apagar_pedido(&owner, at, conta, prova).await {
                    Ok(true) => Resposta::Feito,
                    Ok(false) => Resposta::Recusado { motivo: "falta a assinatura da conta".into() },
                    Err(_) => Resposta::Erro { motivo: "erro interno".into() },
                }
            }
            Pedido::PedirBundle { id } => {
                if !is_valid_user_id(&id) {
                    return Resposta::SemBundle;
                }
                match self.store.get_bundle(&id).await {
                    Ok(Some(bundle)) => {
                        let otpk = if crate::limits::allow_per_hour(crate::limits::Limited::Otpk, &id, OTPKS_POR_HORA) {
                            match self.store.pop_one_time_prekey(&id).await {
                                Ok(k) => k,
                                Err(_) => return Resposta::Erro { motivo: "erro interno".into() },
                            }
                        } else {
                            None
                        };
                        Resposta::Bundle { bundle: b64().encode(bundle), otpk: otpk.map(|k| b64().encode(k)) }
                    }
                    Ok(None) => Resposta::SemBundle,
                    Err(_) => Resposta::Erro { motivo: "erro interno".into() },
                }
            }
            Pedido::InfoBlob { blob_id } => match self.store.blob_info(&blob_id).await {
                Ok(st) => Resposta::BlobEstado { size: st.size, received: st.received, complete: st.complete },
                Err(_) => Resposta::SemBlob,
            },
            Pedido::LerBlob { blob_id, offset } => match self.store.blob_get(&blob_id, offset).await {
                Ok((size, data)) => Resposta::BlobDados { offset, size, data: b64().encode(data) },
                Err(crate::blobs::BlobError::NotFound | crate::blobs::BlobError::Disabled) => Resposta::SemBlob,
                Err(crate::blobs::BlobError::Io(_) | crate::blobs::BlobError::Store(_)) => {
                    Resposta::Erro { motivo: "erro interno".into() }
                }
                Err(e) => Resposta::Recusado { motivo: e.to_string() },
            },
            Pedido::ApagarBlob { blob_id } => match self.store.blob_delete(&blob_id).await {
                Err(crate::blobs::BlobError::Io(_) | crate::blobs::BlobError::Store(_)) => {
                    crate::stats::inc(&crate::stats::STATS.fed_blob_delete_failed);
                    Resposta::Erro { motivo: "erro interno".into() }
                }
                // Sem anexos neste relay ou id invalido: nao ha nada para apagar.
                _ => Resposta::Feito,
            },
            Pedido::LerCopia { lookup, part } => {
                if !crate::protocol::is_hex_of_len(&lookup, 64) {
                    return Resposta::SemCopia;
                }
                match self.store.backup_get(&lookup, part).await {
                    Ok(Some((parts, data))) => Resposta::Copia { part, parts, data: b64().encode(data) },
                    Ok(None) => Resposta::SemCopia,
                    Err(_) => Resposta::Erro { motivo: "erro interno".into() },
                }
            }
        }
    }

    /// Mensagem de uma conta de outro relay para uma conta deste: como um `SendMessage` local,
    /// sem a verificacao de quem envia (esta registado no outro relay, que ja aplicou os limites).
    #[allow(clippy::too_many_arguments)]
    async fn entrega_pedida(
        &self,
        to: UserId,
        sealed_from: &str,
        ciphertext: &str,
        silent: bool,
        wake: Option<WakeKind>,
        jovem: bool,
        ja: bool,
    ) -> Resposta {
        use crate::connection::{MAX_CIPHERTEXT, MAX_SEALED_FROM};
        use crate::store::StoreError;
        let (Ok(sealed_from), Ok(ciphertext)) = (b64().decode(sealed_from), b64().decode(ciphertext)) else {
            return Resposta::Recusado { motivo: "mensagem com tamanho invalido".into() };
        };
        if !is_valid_user_id(&to) || sealed_from.len() > MAX_SEALED_FROM || ciphertext.is_empty() || ciphertext.len() > MAX_CIPHERTEXT {
            return Resposta::Recusado { motivo: "mensagem com tamanho invalido".into() };
        }
        use crate::store::{Entrada, Sender};
        match self.store.entregar(Sender::Peer, &to, &sealed_from, &ciphertext, jovem, ja || wake.is_some()).await {
            Ok(Entrada::Entregue) => {
                crate::stats::inc(&crate::stats::STATS.fed_in);
                Resposta::Feito
            }
            Ok(Entrada::NaFila { id, avisada }) => {
                crate::stats::inc(&crate::stats::STATS.fed_in);
                // Tempo de entrega, como numa mensagem local: so com a app do destinatario aberta.
                if crate::waiters::is_online(&to) {
                    crate::latency::queued(id);
                }
                crate::waiters::wake(&to);
                if (!silent || wake.is_some()) && !avisada {
                    crate::push::after_enqueue(&self.store, &to, wake).await;
                }
                Resposta::Feito
            }
            Err(StoreError::RecipientDeleted) => Resposta::Recusado { motivo: crate::protocol::RECIPIENT_DELETED.into() },
            Err(StoreError::RecipientUnknown) => Resposta::Recusado { motivo: crate::protocol::RECIPIENT_UNKNOWN.into() },
            Err(StoreError::QueueFull) => Resposta::Recusado { motivo: "fila do destinatario cheia".into() },
            Err(_) => Resposta::Erro { motivo: "erro interno".into() },
        }
    }
}

/// Reserva `id` para um par: saem as que passaram do prazo e cada par tem um teto
/// (`RESERVAS_POR_PAR`).
fn reservar_para_par(r: &mut HashMap<UserId, (Origem, Instant)>, par: &str, id: &str, agora: Instant) -> Resposta {
    r.retain(|_, (_, t)| agora.duration_since(*t) < RESERVA);
    let origem = Origem::Par(par.to_string());
    match r.get(id) {
        Some((o, _)) if *o != origem => return Resposta::Reserva { ok: false, banida: false },
        Some(_) => {}
        None if r.values().filter(|(o, _)| *o == origem).count() >= RESERVAS_POR_PAR => {
            return Resposta::Erro { motivo: "ocupado".into() }
        }
        None => {}
    }
    r.insert(id.to_string(), (origem, agora));
    Resposta::Reserva { ok: true, banida: false }
}

// ---------------------------------------------------------------------------
// Ligacoes
// ---------------------------------------------------------------------------

fn enc<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).unwrap_or_default()
}

/// Liga-se a um par e mantem a ligacao (volta a ligar com espera de 1 s a 60 s).
async fn manter_ligacao(fed: Arc<Federacao>, par: Arc<Par>, mut rx: mpsc::Receiver<Envio>, chave: Vec<u8>) {
    use qt_transport::ws_transport::{self as ws, ClientOptions, Incoming};
    let mut espera = Duration::from_secs(1);
    loop {
        let opts = ClientOptions { connect_timeout: Duration::from_secs(10), expected_server_static: Some(par.chave.to_vec()) };
        let ligacao = async {
            let (mut s, mut noise) = ws::client_connect_with(&par.url, &chave, &opts).await.ok()?;
            let ola = PedidoN { n: 0, p: Pedido::Ola { nome: fed.nome.clone(), versao: VERSAO } };
            ws::send_encrypted(&mut s, &mut noise, &enc(&ola)).await.ok()?;
            let r = ws::receive_encrypted_timeout(&mut s, &mut noise, Duration::from_secs(5)).await.ok()?;
            match serde_json::from_slice::<RespostaN>(&r).ok()? {
                RespostaN { n: 0, r: Resposta::Ola { nome, versao } } if nome == par.nome && versao >= 1 => Some((s, noise)),
                _ => {
                    eprintln!("federacao: o par {} nao se identificou como esperado", par.nome);
                    None
                }
            }
        };
        let Some((mut s, mut noise)) = ligacao.await else {
            // Sem ligacao: as perguntas que cheguem entretanto falham logo.
            let ate = tokio::time::sleep(espera);
            tokio::pin!(ate);
            loop {
                tokio::select! {
                    _ = &mut ate => break,
                    e = rx.recv() => if e.is_none() { return },
                }
            }
            espera = (espera * 2).min(Duration::from_secs(60));
            continue;
        };
        espera = Duration::from_secs(1);
        par.ligado.store(true, Ordering::Relaxed);
        println!("federacao: ligado a {}", par.nome);
        {
            let (fed, par) = (fed.clone(), par.clone());
            tokio::spawn(async move { fed.acertar_bloqueio(&par).await });
        }
        par.por_copiar.notify_one();
        let mut pendentes: HashMap<u64, oneshot::Sender<Resposta>> = HashMap::new();
        let mut n: u64 = 0;
        let mut visto = Instant::now();
        let mut ping = tokio::time::interval(PING);
        ping.tick().await;
        loop {
            tokio::select! {
                e = rx.recv() => {
                    let Some(Envio { p, resp }) = e else { return };
                    n += 1;
                    if ws::send_encrypted(&mut s, &mut noise, &enc(&PedidoN { n, p })).await.is_err() {
                        break;
                    }
                    pendentes.retain(|_, tx| !tx.is_closed());
                    pendentes.insert(n, resp);
                }
                i = ws::next_incoming(&mut s) => match i {
                    Incoming::Data(f) => {
                        visto = Instant::now();
                        let Ok(texto) = noise.decrypt(&f) else { break };
                        if let Ok(RespostaN { n, r }) = serde_json::from_slice::<RespostaN>(&texto) {
                            if let Some(tx) = pendentes.remove(&n) {
                                let _ = tx.send(r);
                            }
                        }
                    }
                    Incoming::Pong(_) | Incoming::Control => visto = Instant::now(),
                    Incoming::Closed => break,
                },
                _ = ping.tick() => {
                    if visto.elapsed() > MORTA || ws::send_ping(&mut s, b"qt-fed".to_vec()).await.is_err() {
                        break;
                    }
                }
            }
        }
        par.ligado.store(false, Ordering::Relaxed);
        drop(pendentes);
        ws::close_gracefully(&mut s).await;
        println!("federacao: ligacao a {} caiu", par.nome);
    }
}

/// Aceita ligacoes dos pares (`/fed`, ja sem TLS, vindas do HAProxy).
async fn ouvir(fed: Arc<Federacao>, ouvinte: TcpListener, chave: Vec<u8>) {
    let vagas = Arc::new(Semaphore::new(MAX_POR_AUTENTICAR));
    loop {
        let Ok((tcp, _)) = ouvinte.accept().await else {
            tokio::time::sleep(Duration::from_millis(100)).await;
            continue;
        };
        let Ok(vaga) = vagas.clone().try_acquire_owned() else { continue };
        let (fed, chave) = (fed.clone(), chave.clone());
        tokio::spawn(async move {
            let _ = tcp.set_nodelay(true);
            if let Some((s, noise, par)) = autenticar(&fed, tcp, &chave).await {
                drop(vaga);
                atender(fed, s, noise, par).await;
            }
        });
    }
}

type Servidor = qt_transport::ws_transport::ServerWsStream;

/// Handshake Noise + chave na lista + `Ola` com o nome certo.
async fn autenticar(
    fed: &Federacao,
    tcp: tokio::net::TcpStream,
    chave: &[u8],
) -> Option<(Servidor, qt_transport::NoiseTransport, Arc<Par>)> {
    use qt_transport::ws_transport as ws;
    let (mut s, mut noise) = ws::server_accept_with(tcp, chave, Duration::from_secs(5)).await.ok()?;
    let remota = noise.remote_static_public_key().map(|k| k.to_vec());
    let Some(par) = fed.pares.iter().find(|p| remota.as_deref() == Some(p.chave.as_slice())) else {
        ws::close_gracefully(&mut s).await;
        return None;
    };
    let primeiro = ws::receive_encrypted_timeout(&mut s, &mut noise, Duration::from_secs(5)).await.ok()?;
    match serde_json::from_slice::<PedidoN>(&primeiro).ok()? {
        PedidoN { n: 0, p: Pedido::Ola { nome, versao } } if nome == par.nome && versao >= 1 => {}
        _ => {
            ws::close_gracefully(&mut s).await;
            return None;
        }
    }
    let ola = RespostaN { n: 0, r: Resposta::Ola { nome: fed.nome.clone(), versao: VERSAO } };
    ws::send_encrypted(&mut s, &mut noise, &enc(&ola)).await.ok()?;
    Some((s, noise, par.clone()))
}

/// Responde aos pedidos de um par. Cada pedido corre a parte (ate `EM_CURSO` ao mesmo tempo);
/// as respostas saem pela ordem em que ficam prontas, com o numero do pedido. Cada par tem uma so
/// ligacao: uma nova fecha a anterior (que pode ter ficado aberta depois de uma falha da rede).
async fn atender(fed: Arc<Federacao>, mut s: Servidor, mut noise: qt_transport::NoiseTransport, par: Arc<Par>) {
    use qt_transport::ws_transport::{self as ws, Incoming};
    let (tx, mut rx) = mpsc::channel::<RespostaN>(EM_CURSO * 2);
    let vagas = Arc::new(Semaphore::new(EM_CURSO));
    let fechar = par.receber();
    loop {
        tokio::select! {
            _ = fechar.notified() => break,
            i = tokio::time::timeout(MORTA, ws::next_incoming(&mut s)) => match i {
                Ok(Incoming::Data(f)) => {
                    let Ok(texto) = noise.decrypt(&f) else { break };
                    let Ok(PedidoN { n, p }) = serde_json::from_slice::<PedidoN>(&texto) else {
                        // Pedido de um relay mais recente: responde logo, para ele nao ficar a espera.
                        let Ok(NumeroDoPedido { n }) = serde_json::from_slice(&texto) else { continue };
                        let r = RespostaN { n, r: Resposta::Erro { motivo: PEDIDO_DESCONHECIDO.into() } };
                        if ws::send_encrypted(&mut s, &mut noise, &enc(&r)).await.is_err() {
                            break;
                        }
                        continue;
                    };
                    // Mais de `EM_CURSO` ao mesmo tempo (quem pergunta nunca passa disso): recusa
                    // logo, sem parar de ler a ligacao.
                    let Ok(vaga) = vagas.clone().try_acquire_owned() else {
                        let r = RespostaN { n, r: Resposta::Erro { motivo: "ocupado".into() } };
                        if ws::send_encrypted(&mut s, &mut noise, &enc(&r)).await.is_err() {
                            break;
                        }
                        continue;
                    };
                    let (fed, tx, par) = (fed.clone(), tx.clone(), par.clone());
                    tokio::spawn(async move {
                        let r = fed.responder(&par.nome, p).await;
                        let _ = tx.send(RespostaN { n, r }).await;
                        drop(vaga);
                    });
                }
                Ok(Incoming::Control) | Ok(Incoming::Pong(_)) => {}
                Ok(Incoming::Closed) | Err(_) => break,
            },
            Some(r) = rx.recv() => {
                if ws::send_encrypted(&mut s, &mut noise, &enc(&r)).await.is_err() {
                    break;
                }
            }
        }
    }
    ws::close_gracefully(&mut s).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn par(nome: &str, chave: &str) -> ParConfig {
        ParConfig { nome: nome.into(), url: "wss://relay-es.sealerapp.com/fed".into(), chave: chave.into(), ip: None }
    }

    #[test]
    fn configuracao_validada() {
        let k = "ab".repeat(32);
        let ok = FedConfig { nome: "estocolmo".into(), pares: vec![par("espanha", &k)] };
        assert!(ok.validar().is_ok());
        assert!(FedConfig { nome: "Estocolmo".into(), pares: vec![] }.validar().is_err(), "maiusculas");
        assert!(FedConfig { nome: "estocolmo".into(), pares: vec![par("estocolmo", &k)] }.validar().is_err(), "o proprio");
        assert!(FedConfig { nome: "a".into(), pares: vec![par("b", &k), par("c", &k)] }.validar().is_err(), "chave repetida");
        assert!(FedConfig { nome: "a".into(), pares: vec![par("b", "12")] }.validar().is_err(), "chave curta");
        let mut http = par("b", &k);
        http.url = "ws://relay-es.sealerapp.com/fed".into();
        assert!(FedConfig { nome: "a".into(), pares: vec![http] }.validar().is_err(), "sem TLS");
    }

    #[test]
    fn reservas_dos_pares_com_prazo_e_teto() {
        let ok = |r: Resposta| matches!(r, Resposta::Reserva { ok: true, .. });
        let t = Instant::now();
        let mut r = HashMap::new();
        r.insert("local".to_string(), (Origem::Local, t));
        for i in 0..RESERVAS_POR_PAR {
            assert!(ok(reservar_para_par(&mut r, "b", &format!("{i}"), t)));
        }
        // Cheio: ocupado (o par regista e verifica depois). Renovar uma das dele continua a dar.
        assert!(matches!(reservar_para_par(&mut r, "b", "mais", t), Resposta::Erro { .. }));
        assert!(ok(reservar_para_par(&mut r, "b", "0", t)));
        // Outro par tem o teto dele, mas nao fica com o que ja esta reservado.
        assert!(ok(reservar_para_par(&mut r, "c", "mais", t)));
        assert!(matches!(reservar_para_par(&mut r, "c", "0", t), Resposta::Reserva { ok: false, .. }));
        assert!(matches!(reservar_para_par(&mut r, "c", "local", t), Resposta::Reserva { ok: false, .. }));
        // Passado o prazo saem todas.
        assert!(ok(reservar_para_par(&mut r, "c", "0", t + RESERVA)));
        assert_eq!(r.len(), 1);
    }

    #[test]
    fn formato_dos_pedidos() {
        let p = enc(&PedidoN { n: 3, p: Pedido::Reservar { id: "ab".into() } });
        assert_eq!(String::from_utf8(p).unwrap(), r#"{"n":3,"p":{"Reservar":{"id":"ab"}}}"#);
        let r: RespostaN = serde_json::from_str(r#"{"n":3,"r":{"Reserva":{"ok":true}}}"#).unwrap();
        assert!(matches!(r.r, Resposta::Reserva { ok: true, banida: false }));
    }
}
