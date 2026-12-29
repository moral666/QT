//! Abrir a base no arranque, trazer para la as contas e as filas que estavam no Redis e, se for
//! preciso, devolve-las (`relay_server voltar-ao-redis`).
//!
//! Na pasta, alem dos dois ficheiros:
//!   * `base-criada`: marca de que ja houve uma base aqui, com o resumo da chave dela. Com a marca e
//!     sem `contas.db` o relay nao arranca: nunca se comeca uma base vazia por cima de uma que falta;
//!   * `*.novo`: ficheiros a meio de serem feitos. Deitam-se fora no arranque seguinte.
//!
//! A mudanca: os dois ficheiros enchem-se com outro nome, conferem-se e so depois ficam no sitio.
//! O momento em que passa a valer e o da mudanca de nome de `contas.db`. Antes dele o Redis esta
//! como estava, e recomeca-se do principio; depois dele a base ja tem tudo, e so falta apagar do
//! Redis o que passou. O relay so aceita ligacoes no fim, por isso nada muda a meio e nenhuma
//! prekey sai dos dois lados.

use crate::base::{self, BaseConfig, Chave, Disco, Trinco, CONTAS, FILAS};
use crate::contas::{self, Dado, Id};
use crate::filas::{self, Marca};
use crate::store::{
    agora, daqui_a, StoreError, AGE_MARK_SECONDS, BACKUP_STAGE_TTL_SECONDS, BACKUP_TTL_SECONDS, BUNDLE_TTL_SECONDS, DELETED_TTL_SECONDS, QUEUE_TTL_SECONDS,
};
use redis::aio::MultiplexedConnection;
use rusqlite::types::Value;
use rusqlite::{Connection, Row};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Marca de que ja houve uma base nesta pasta.
const CRIADA: &str = "base-criada";
/// Quanto se espera pelo Redis, que ao arrancar pode estar a ler o historico.
const ESPERA_PELO_REDIS: Duration = Duration::from_secs(120);
/// O Redis grava o historico no disco de segundo a segundo (`appendfsync everysec`).
const REDIS_NO_DISCO: Duration = Duration::from_millis(2500);

/// Em que ponto esta a base (`info`, chave `estado`, em `contas.db`).
const ESTADO: &str = "estado";
/// Ja tem tudo; falta apagar do Redis.
const APAGAR: &str = "apagar";
/// Em uso.
const FEITA: &str = "feita";
/// A meio de voltar ao Redis: a que vale ainda e esta.
const DEVOLVER: &str = "devolver";
/// Tudo devolvido ao Redis: esta ja nao vale.
const DEVOLVIDA: &str = "devolvida";

/// So nos testes: acaba o processo de repente neste ponto (`QT_TESTE_MORRE`).
fn ponto(nome: &str) {
    if cfg!(debug_assertions) && std::env::var("QT_TESTE_MORRE").is_ok_and(|p| p == nome) {
        std::process::abort();
    }
}

fn erro_de_ficheiro(o_que: &str) -> impl Fn(std::io::Error) -> StoreError + '_ {
    move |e| StoreError::Base(format!("{o_que} ({e})"))
}

// ------------------------------------------------------------ arranque

/// Abre a base de `cfg.dir`; no primeiro arranque cria-a com o que estiver no Redis. Um erro diz
/// porque e que o relay nao pode arrancar.
pub(crate) async fn abrir(cliente: &redis::Client, prefixo: &str, cfg: BaseConfig) -> Result<Disco, String> {
    let trinco = Trinco::fechar(&cfg.dir)?;
    let dir = cfg.dir.clone();
    // Antes de tudo: abrir a base ja lhe pode mexer.
    let ultima_escrita = base::ultima_escrita(&dir);
    let mut estado = ver_base(&dir, &cfg.chave)?;
    if estado.as_deref() == Some(DEVOLVIDA) {
        // A volta ao Redis acabou, menos a mudanca de nome destes ficheiros.
        arrumar_devolvida(&dir).map_err(|e| e.to_string())?;
        estado = None;
    }
    if estado.as_deref() != Some(FEITA) {
        let mut redis = Redis::ligar(cliente, prefixo).await?;
        if estado.is_none() {
            println!("Contas: a passar do Redis para {} (so no primeiro arranque)", dir.display());
            let (n, mensagens) = trazer(&mut redis, &dir, &cfg.chave).await.map_err(|e| format!("mudanca do Redis para o disco: {e}"))?;
            println!("Contas: {n} contas e {mensagens} mensagens a espera ja no disco");
        }
        // Com DEVOLVER: a volta ao Redis ficou a meio e o que la esta sao restos dela.
        redis.apagar().await.map_err(|e| format!("a apagar do Redis o que ja esta no disco: {e}"))?;
        ponto("antes-de-acabar");
        guardar_estado(&dir, &cfg.chave, FEITA).map_err(|e| e.to_string())?;
    }
    let disco = Disco::abrir(cfg, trinco, ultima_escrita).map_err(|e| e.to_string())?;
    acertar(&disco).await.map_err(|e| e.to_string())?;
    acertar_dias(&disco).await.map_err(|e| e.to_string())?;
    if estado.as_deref() == Some(FEITA) {
        avisar_de_contas_no_redis(cliente.clone(), prefixo.to_string());
    }
    Ok(disco)
}

/// Com a base em uso ja nao ha contas no Redis. Se houver, a versao anterior correu entretanto sem
/// se ter usado o `voltar-ao-redis`: fica um aviso, e nao se lhes toca.
fn avisar_de_contas_no_redis(cliente: redis::Client, prefixo: String) {
    tokio::spawn(async move {
        let Ok(mut redis) = Redis::ligar(&cliente, &prefixo).await else { return };
        if let Ok(n @ 1..) = redis.contas().await {
            eprintln!("AVISO: ha {n} contas no Redis que esta base nao conhece (a versao anterior correu depois da mudanca?)");
        }
    });
}

/// Ve se ha base e se abre com esta chave. `None`: ainda nao ha nenhuma.
fn ver_base(dir: &Path, chave: &Chave) -> Result<Option<String>, String> {
    let (contas, filas, marca) = (dir.join(CONTAS), dir.join(FILAS), dir.join(CRIADA));
    let resumo = match std::fs::read_to_string(&marca) {
        Ok(s) => Some(s.trim().to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("nao foi possivel ler {} ({e})", marca.display())),
    };
    let existe = |p: &Path| p.try_exists().map_err(|e| format!("nao foi possivel ver {} ({e})", p.display()));
    if !existe(&contas)? {
        if resumo.is_none() && !existe(&filas)? {
            return Ok(None);
        }
        return Err(format!(
            "ja houve uma base em {} e agora falta {CONTAS}. Nao se cria outra por cima: repoe a copia diaria (repor-copia) ou o ficheiro em falta",
            dir.display()
        ));
    }
    if resumo.as_ref().is_some_and(|r| *r != chave.resumo()) {
        return Err(format!("a chave das contas nao e a desta base ({})", dir.display()));
    }
    let nao_abre = |caminho: &Path, e: StoreError| match resumo {
        Some(_) => format!("{} esta estragado: nao abre com a chave dele ({e})", caminho.display()),
        None => format!("{} nao abre: a chave nao e a dele, ou esta estragado ({e})", caminho.display()),
    };
    let ver = |caminho: &Path, nome: &str, versao: i64| {
        let c = base::ligar(caminho, chave, 1024)?;
        contas::conferir_versao(&c, nome, versao)?;
        if nome == CONTAS {
            // Sem isto o relay trabalha na mesma, so mais devagar: nao e razao para nao arrancar.
            if let Err(e) = contas::acertar_indice(&c) {
                eprintln!("AVISO: o indice dos tokens ficou por trocar ({e})");
            }
        }
        Ok(contas::info::<String>(&c, ESTADO)?)
    };
    let estado = ver(&contas, CONTAS, contas::VERSAO).map_err(|e| nao_abre(&contas, e))?;
    let Some(estado) = estado else { return Err(format!("{} esta incompleto", contas.display())) };
    if estado == DEVOLVIDA {
        return Ok(Some(estado));
    }
    if !existe(&filas)? {
        // Parou entre as duas mudancas de nome: o ficheiro das filas ja esta completo.
        let novo = novo(&filas);
        if resumo.is_some() || !existe(&novo)? {
            return Err(format!("falta {} (a base das contas esta la). Nao se cria outro por cima", filas.display()));
        }
        por_no_sitio(&novo, &filas).map_err(|e| e.to_string())?;
    }
    ver(&filas, FILAS, filas::VERSAO).map_err(|e| nao_abre(&filas, e))?;
    if resumo.is_none() {
        gravar_marca(dir, chave).map_err(|e| e.to_string())?;
    }
    Ok(Some(estado))
}

/// Ja houve uma base nesta pasta, com os dois ficheiros no sitio?
pub(crate) fn ja_criada(dir: &Path) -> bool {
    dir.join(CRIADA).exists()
}

pub(crate) fn gravar_marca(dir: &Path, chave: &Chave) -> Result<(), StoreError> {
    use std::io::Write;
    let (tmp, marca) = (novo(&dir.join(CRIADA)), dir.join(CRIADA));
    apagar_se_houver(&tmp)?;
    let gravada = base::ficheiro_novo(&tmp).and_then(|mut f| {
        f.write_all(format!("{}\n", chave.resumo()).as_bytes())?;
        f.sync_all()
    });
    gravada.and_then(|()| std::fs::rename(&tmp, &marca)).and_then(|()| base::fsync_pasta(dir)).map_err(erro_de_ficheiro("marca da base"))
}

/// Esta base fica em uso (para uma copia que se repoe).
pub(crate) fn em_uso(c: &Connection) -> rusqlite::Result<()> {
    contas::guardar_info(c, ESTADO, FEITA)
}

fn guardar_estado(dir: &Path, chave: &Chave, estado: &str) -> Result<(), StoreError> {
    let c = base::ligar(&dir.join(CONTAS), chave, 1024)?;
    contas::guardar_info(&c, ESTADO, estado)?;
    Ok(())
}

/// Os dois ficheiros podem ter parado em pontos diferentes: apagar e banir mexem num e depois no
/// outro (`store.rs`). Aqui acaba-se o que ficou a meio.
async fn acertar(disco: &Disco) -> Result<(), StoreError> {
    let apagadas = disco.filas.ler(|c| Ok(filas::marcadas(c, Marca::Apagada, agora())?)).await?;
    let por_apagar = disco
        .contas
        .ler(move |c| {
            let mut ainda = Vec::new();
            for id in apagadas {
                if contas::existe(c, &id, agora())? {
                    ainda.push(id);
                }
            }
            Ok(ainda)
        })
        .await?;
    if !por_apagar.is_empty() {
        disco.contas.escrever(move |c| Ok(por_apagar.iter().try_for_each(|id| contas::apagar(c, id))?)).await?;
    }
    let banidas = disco.contas.ler(|c| Ok(contas::banidas(c)?)).await?;
    disco.filas.escrever(move |c| Ok(banidas.iter().try_for_each(|id| filas::esvaziar(c, id))?)).await
}

/// Contas de cada vez, para nao encher o `-wal`.
const LOTE_DO_ACERTO: usize = 2_000;

/// O que veio do Redis ou de um relay anterior a 29/12/2026 passa a ter so o dia (ver
/// `contas::acertar_dias`). Nas vezes seguintes nao ha nada para mudar.
async fn acertar_dias(disco: &Disco) -> Result<(), StoreError> {
    let mut depois_de = i64::MIN;
    while let Some(ultima) = disco.contas.escrever(move |c| Ok(contas::acertar_dias(c, depois_de, LOTE_DO_ACERTO)?)).await? {
        depois_de = ultima;
    }
    disco.contas.escrever(|c| Ok(contas::acertar_dias_das_copias(c)?)).await?;
    disco.filas.escrever(|c| Ok(filas::acertar_dias(c)?)).await
}

/// Uma base vazia, ja em uso (testes e demonstracoes).
pub(crate) fn criar_vazias(dir: &Path, chave: &Chave) -> Result<(), StoreError> {
    let (caminho_c, caminho_f) = (novo(&dir.join(CONTAS)), novo(&dir.join(FILAS)));
    let c = base::criar(&caminho_c, chave, contas::ESQUEMA)?;
    contas::guardar_info(&c, ESTADO, FEITA)?;
    base::fechar_novo(c, &caminho_c)?;
    base::fechar_novo(base::criar(&caminho_f, chave, filas::ESQUEMA)?, &caminho_f)?;
    por_os_dois(dir, chave)
}

pub(crate) fn novo(caminho: &Path) -> PathBuf {
    com_sufixo(caminho, ".novo")
}

pub(crate) fn com_sufixo(caminho: &Path, sufixo: &str) -> PathBuf {
    let mut nome = caminho.as_os_str().to_os_string();
    nome.push(sufixo);
    nome.into()
}

pub(crate) fn apagar_se_houver(caminho: &Path) -> Result<(), StoreError> {
    match std::fs::remove_file(caminho) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(erro_de_ficheiro("apagar um ficheiro")(e)),
        _ => Ok(()),
    }
}

/// Poe um ficheiro novo no sitio. Um `-wal` que la estivesse era de outra base e nunca se pode
/// juntar a esta.
pub(crate) fn por_no_sitio(novo: &Path, final_: &Path) -> Result<(), StoreError> {
    for sufixo in ["-wal", "-shm"] {
        apagar_se_houver(&com_sufixo(final_, sufixo))?;
    }
    let pasta = final_.parent().unwrap_or(Path::new("."));
    std::fs::rename(novo, final_).and_then(|()| base::fsync_pasta(pasta)).map_err(erro_de_ficheiro("mudar o nome"))
}

/// Poe os dois ficheiros novos no sitio. `contas.db` primeiro: e ele que diz que ha base, e se
/// isto parar a seguir o arranque seguinte poe la o outro.
fn por_os_dois(dir: &Path, chave: &Chave) -> Result<(), StoreError> {
    let (contas, filas) = (dir.join(CONTAS), dir.join(FILAS));
    por_no_sitio(&novo(&contas), &contas)?;
    ponto("so-contas");
    por_no_sitio(&novo(&filas), &filas)?;
    gravar_marca(dir, chave)
}

// ------------------------------------------------------------ o que estava no Redis

/// O que o relay guardava no Redis de cada conta, com o nome da chave (`{prefixo}:{nome}{conta}`)
/// e o prazo (segundos) de uma chave que nao o tivesse.
const DADOS: [(&str, Dado, i64); 9] = [
    ("push:", Dado::Token, BUNDLE_TTL_SECONDS as i64),
    ("idade:", Dado::Idade, AGE_MARK_SECONDS),
    ("regem:", Dado::Registada, BUNDLE_TTL_SECONDS as i64 + 86_400),
    ("prova:", Dado::Prova, DELETED_TTL_SECONDS as i64),
    ("fed:pv:", Dado::PorVerificar, BUNDLE_TTL_SECONDS as i64),
    ("fed:movida:", Dado::Movida, BUNDLE_TTL_SECONDS as i64),
    ("bkof:", Dado::Copia, BACKUP_TTL_SECONDS),
    ("bkat:", Dado::CopiaEm, BACKUP_TTL_SECONDS),
    ("bkstage:", Dado::Envio, BACKUP_STAGE_TTL_SECONDS),
];
/// As outras chaves que passam para o disco. As que acabam em `:` levam uma conta, um lookup ou um
/// par a seguir. `pushowner` e `qbytes` nao se copiam: a base tira-os do resto.
const OUTRAS: [&str; 18] = [
    "bundle:", "otpk:", "pushowner:", "ban:", "bans", "premium:", "premiums", "bkhead:", "bkown:", "bkpart:", "bksync:", "fed:verificar",
    "fed:encaminhar", "queue:", "qbytes:", "nunca:", "deleted:", "seq",
];

/// Separa o nome de uma chave do Redis. `None`: e das que ficam la.
fn separar(chave: &str) -> Option<(&'static str, &str)> {
    DADOS.iter().map(|d| d.0).chain(OUTRAS).find_map(|nome| {
        let resto = chave.strip_prefix(nome)?;
        (nome.ends_with(':') || resto.is_empty()).then_some((nome, resto))
    })
}

/// O valor de uma chave do Redis, como fica em `contas.db`. `None`: estragado.
fn para_a_base(dado: Dado, bytes: &[u8], prazo: i64) -> Option<Value> {
    let texto = std::str::from_utf8(bytes).ok()?;
    Some(match dado {
        // No Redis era so uma marca com 30 dias de prazo.
        Dado::Idade => Value::Integer(prazo - AGE_MARK_SECONDS * 1000),
        Dado::PorVerificar => Value::Integer(1),
        Dado::Registada | Dado::CopiaEm => Value::Integer(texto.parse().ok()?),
        Dado::Copia => Id::de(texto).into(),
        Dado::Token | Dado::Prova | Dado::Movida | Dado::Envio => Value::Text(texto.to_string()),
    })
}

/// O contrario de `para_a_base`.
fn para_o_redis(dado: Dado, valor: Value) -> Vec<u8> {
    match (dado, valor) {
        (Dado::Idade, _) => b"1".to_vec(),
        (_, Value::Integer(n)) => n.to_string().into_bytes(),
        (_, Value::Text(t)) => t.into_bytes(),
        (_, Value::Blob(b)) => b.iter().map(|b| format!("{b:02x}")).collect::<String>().into_bytes(),
        _ => Vec::new(),
    }
}

/// Entrada de uma fila no Redis: [8 id BE][4 len(selo) BE][selo][corpo].
fn separar_entrada(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let len = u32::from_be_bytes(bytes.get(8..12)?.try_into().ok()?) as usize;
    let resto = bytes.get(12..)?;
    (len <= resto.len()).then(|| resto.split_at(len))
}

struct Redis<'a> {
    con: MultiplexedConnection,
    prefixo: &'a str,
}

/// As contas (ou lookups, ou pares) de cada nome de chave.
type Chaves = BTreeMap<&'static str, BTreeSet<String>>;

impl<'a> Redis<'a> {
    async fn ligar(cliente: &redis::Client, prefixo: &'a str) -> Result<Self, String> {
        let ate = Instant::now() + ESPERA_PELO_REDIS;
        loop {
            let falhou = match cliente.get_multiplexed_async_connection().await {
                // A ler o historico, responde a tudo com um erro (LOADING).
                Ok(mut con) => match redis::cmd("EXISTS").arg(format!("{prefixo}:seq")).query_async::<_, i64>(&mut con).await {
                    Ok(_) => return Ok(Self { con, prefixo }),
                    Err(e) => e,
                },
                Err(e) => e,
            };
            if Instant::now() > ate {
                return Err(format!("o Redis nao responde ({falhou})"));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    fn chave(&self, nome: &str, resto: &str) -> String {
        format!("{}:{nome}{resto}", self.prefixo)
    }

    /// Todas as chaves que pertencem ao disco.
    async fn listar(&mut self) -> Result<Chaves, StoreError> {
        let (mut chaves, mut cursor) = (Chaves::new(), 0u64);
        let (padrao, antes) = (format!("{}:*", self.prefixo), format!("{}:", self.prefixo));
        loop {
            let (seguinte, lote): (u64, Vec<String>) =
                redis::cmd("SCAN").arg(cursor).arg("MATCH").arg(&padrao).arg("COUNT").arg(1000).query_async(&mut self.con).await?;
            for chave in &lote {
                if let Some((nome, resto)) = chave.strip_prefix(&antes).and_then(separar) {
                    chaves.entry(nome).or_default().insert(resto.to_string());
                }
            }
            if seguinte == 0 {
                return Ok(chaves);
            }
            cursor = seguinte;
        }
    }

    /// Le estas chaves (`comando`: GET ou LRANGE) e o prazo de cada uma, umas quantas de cada vez,
    /// e entrega-as a `faz`: (o resto do nome, o valor, o prazo em ms). Uma que tenha acabado entretanto
    /// salta-se. `sem_prazo`: segundos para as que nao o tenham.
    async fn ler<T: redis::FromRedisValue>(
        &mut self,
        chaves: &Chaves,
        nome: &str,
        lote: usize,
        sem_prazo: i64,
        mut faz: impl FnMut(&str, T, i64) -> Result<(), StoreError>,
    ) -> Result<(), StoreError> {
        let restos: Vec<&String> = chaves.get(nome).into_iter().flatten().collect();
        let lista = ["otpk:", "queue:", "bans", "premiums", "bksync:", "fed:verificar", "fed:encaminhar"].contains(&nome);
        for restos in restos.chunks(lote) {
            let mut pipe = redis::pipe();
            for resto in restos {
                let chave = self.chave(nome, resto);
                match lista {
                    true => pipe.lrange(&chave, 0, -1),
                    false => pipe.get(&chave),
                };
                pipe.ttl(&chave);
            }
            let lidas: Vec<redis::Value> = pipe.query_async(&mut self.con).await?;
            for (resto, par) in restos.iter().zip(lidas.chunks(2)) {
                let [valor, ttl] = par else { return Err(StoreError::Base("resposta curta do Redis".into())) };
                let ttl: i64 = redis::from_redis_value(ttl)?;
                let segundos = match ttl {
                    -2 => continue,
                    -1 => sem_prazo,
                    t => t.max(1),
                };
                faz(resto, redis::from_redis_value(valor)?, daqui_a(segundos))?;
            }
        }
        Ok(())
    }

    /// Apaga do Redis tudo o que pertence ao disco.
    async fn apagar(&mut self) -> Result<(), StoreError> {
        let chaves = self.listar().await?;
        let todas: Vec<String> = chaves.iter().flat_map(|(nome, restos)| restos.iter().map(|r| self.chave(nome, r))).collect();
        if todas.is_empty() {
            return Ok(());
        }
        for lote in todas.chunks(500) {
            redis::cmd("DEL").arg(lote).query_async::<_, ()>(&mut self.con).await?;
            ponto("a-apagar");
        }
        tokio::time::sleep(REDIS_NO_DISCO).await;
        Ok(())
    }

    /// Quantas contas ha no Redis.
    async fn contas(&mut self) -> Result<usize, StoreError> {
        Ok(self.listar().await?.get("bundle:").map_or(0, BTreeSet::len))
    }
}

/// Le tudo do Redis para uma base nova, confere-a e poe-na no sitio. Nao apaga nada no Redis.
/// Devolve o numero de contas e de mensagens.
async fn trazer(redis: &mut Redis<'_>, dir: &Path, chave: &Chave) -> Result<(i64, i64), StoreError> {
    let (caminho_c, caminho_f) = (novo(&dir.join(CONTAS)), novo(&dir.join(FILAS)));
    apagar_se_houver(&caminho_c)?;
    apagar_se_houver(&caminho_f)?;
    let c = base::criar(&caminho_c, chave, contas::ESQUEMA)?;
    let f = base::criar(&caminho_f, chave, filas::ESQUEMA)?;
    let chaves = redis.listar().await?;
    // Quantas linhas tem de haver no fim, por consulta.
    let mut lidas: Vec<(bool, String, i64)> = Vec::new();
    let mut n = 0i64;

    redis
        .ler(&chaves, "bundle:", 500, BUNDLE_TTL_SECONDS as i64, |id, dados: Vec<u8>, prazo| {
            n += 1;
            Ok(contas::guardar_bundle(&c, &Id::de(id), &dados, prazo)?)
        })
        .await?;
    lidas.push((true, "SELECT count(*) FROM bundle".into(), n));
    let total = n;
    ponto("a-ler");

    n = 0;
    redis
        .ler(&chaves, "otpk:", 200, BUNDLE_TTL_SECONDS as i64, |id, prekeys: Vec<Vec<u8>>, prazo| {
            n += prekeys.iter().filter(|k| k.len() == crate::protocol::OTPK_LEN).count() as i64;
            Ok(contas::trocar_prekeys(&c, &Id::de(id), &prekeys, prazo)?)
        })
        .await?;
    lidas.push((true, format!("SELECT coalesce(sum(length(lote)), 0) / {} FROM prekeys", crate::protocol::OTPK_LEN), n));

    for (nome, dado, sem_prazo) in DADOS {
        n = 0;
        redis
            .ler(&chaves, nome, 500, sem_prazo, |id, valor: Vec<u8>, prazo| {
                if let Some(valor) = para_a_base(dado, &valor, prazo) {
                    n += 1;
                    contas::guardar(&c, &Id::de(id), dado, valor, prazo)?;
                }
                Ok(())
            })
            .await?;
        lidas.push((true, format!("SELECT count(*) FROM conta WHERE {}_ate IS NOT NULL", dado.coluna()), n));
    }

    // Banidas e premium: as chaves dizem quem, a lista diz a ordem.
    let mut banidas = HashSet::new();
    redis
        .ler(&chaves, "ban:", 500, 0, |id, _: Vec<u8>, _| {
            banidas.insert(id.to_string());
            Ok(())
        })
        .await?;
    let mut ordem = Vec::new();
    redis
        .ler(&chaves, "bans", 1, 0, |_, ids: Vec<String>, _| {
            ordem = ids;
            Ok(())
        })
        .await?;
    n = banidas.len() as i64;
    ordem.retain(|id| banidas.remove(id));
    for id in ordem.iter().chain(&banidas) {
        contas::por_banida(&c, &Id::de(id))?;
    }
    lidas.push((true, "SELECT count(*) FROM banida".into(), n));

    let mut premium = BTreeMap::new();
    redis
        .ler(&chaves, "premium:", 500, BUNDLE_TTL_SECONDS as i64, |id, ate: Vec<u8>, prazo| {
            if let Some(ate) = std::str::from_utf8(&ate).ok().and_then(|s| s.parse::<u64>().ok()) {
                premium.insert(id.to_string(), (ate, prazo));
            }
            Ok(())
        })
        .await?;
    let mut ordem = Vec::new();
    redis
        .ler(&chaves, "premiums", 1, 0, |_, ids: Vec<String>, _| {
            ordem = ids;
            Ok(())
        })
        .await?;
    n = premium.len() as i64;
    let mut por_ordem: Vec<(String, (u64, i64))> = ordem.into_iter().filter_map(|id| premium.remove_entry(&id)).collect();
    por_ordem.extend(premium);
    for (id, (ate, expira)) in &por_ordem {
        contas::guardar_premium(&c, &Id::de(id), *ate, *expira)?;
    }
    lidas.push((true, "SELECT count(*) FROM premium".into(), n));

    // Copias de recuperacao: o indice, a dona de cada uma e as partes que nao estao em ficheiros.
    n = 0;
    redis
        .ler(&chaves, "bkhead:", 500, BACKUP_TTL_SECONDS, |lookup, valor: String, expira| {
            if let Some((geracao, partes)) = valor.split_once(':').and_then(|(g, n)| Some((g.to_string(), n.parse().ok()?))) {
                n += 1;
                contas::guardar_copia(&c, &Id::de(lookup), &contas::Copia { geracao, partes, dona: None, expira })?;
            }
            Ok(())
        })
        .await?;
    lidas.push((true, "SELECT count(*) FROM copia".into(), n));
    redis
        .ler(&chaves, "bkown:", 500, BACKUP_TTL_SECONDS, |lookup, dona: String, _| {
            let lookup = Id::de(lookup);
            match contas::copia(&c, &lookup, 0)? {
                Some(copia) => Ok(contas::guardar_copia(&c, &lookup, &contas::Copia { dona: Some(Id::de(&dona)), ..copia })?),
                None => Ok(()),
            }
        })
        .await?;
    n = 0;
    redis
        .ler(&chaves, "bkpart:", 50, BACKUP_STAGE_TTL_SECONDS, |nome, dados: Vec<u8>, expira| {
            let mut partes = nome.rsplitn(3, ':');
            if let (Some(Ok(i)), Some(geracao), Some(lookup)) = (partes.next().map(str::parse), partes.next(), partes.next()) {
                n += 1;
                contas::guardar_parte(&c, &Id::de(lookup), geracao, i, &dados, expira)?;
            }
            Ok(())
        })
        .await?;
    lidas.push((true, "SELECT count(*) FROM copia_parte".into(), n));

    n = 0;
    for (nome, qual) in [("bksync:", None), ("fed:verificar", Some(contas::VERIFICAR)), ("fed:encaminhar", Some(contas::ENCAMINHAR))] {
        redis
            .ler(&chaves, nome, 1, 0, |par, ids: Vec<String>, _| {
                let qual = qual.map_or_else(|| contas::lista_do_par(par), str::to_string);
                n += ids.iter().collect::<HashSet<_>>().len() as i64;
                Ok(ids.iter().try_for_each(|id| contas::lista_por(&c, &qual, &Id::de(id)))?)
            })
            .await?;
    }
    lidas.push((true, "SELECT count(*) FROM lista".into(), n));

    // Filas. As mensagens ficam pela mesma ordem, com ids novos: acima de todos os que ja foram
    // dados, para uma confirmacao antiga nunca apagar outra mensagem.
    let mut ultimo = None;
    redis
        .ler(&chaves, "seq", 1, 0, |_, v: Option<i64>, _| {
            ultimo = v;
            Ok(())
        })
        .await?;
    filas::guardar_ultimo_id(&f, ultimo.unwrap_or_else(agora))?;
    n = 0;
    redis
        .ler(&chaves, "queue:", 8, QUEUE_TTL_SECONDS, |id, entradas: Vec<Vec<u8>>, expira| {
            let mensagens: Vec<(&[u8], &[u8])> = entradas.iter().filter_map(|e| separar_entrada(e)).collect();
            n += mensagens.len() as i64;
            match mensagens.is_empty() {
                true => Ok(()),
                false => Ok(filas::trazer(&f, &Id::de(id), &mensagens, expira)?),
            }
        })
        .await?;
    lidas.push((false, "SELECT count(*) FROM mensagem".into(), n));
    let mensagens = n;
    n = 0;
    for (nome, marca, sem_prazo) in [("nunca:", Marca::Nunca, AGE_MARK_SECONDS), ("deleted:", Marca::Apagada, DELETED_TTL_SECONDS as i64)] {
        redis
            .ler(&chaves, nome, 500, sem_prazo, |id, _: Vec<u8>, expira| {
                // Uma conta com bundle esta viva, diga a marca o que disser.
                if marca == Marca::Apagada && chaves.get("bundle:").is_some_and(|vivas| vivas.contains(id)) {
                    return Ok(());
                }
                n += 1;
                Ok(filas::marcar(&f, &Id::de(id), marca, expira)?)
            })
            .await?;
    }
    lidas.push((false, "SELECT count(*) FROM marca".into(), n));

    contas::guardar_info(&c, ESTADO, APAGAR)?;
    base::fechar_novo(c, &caminho_c)?;
    base::fechar_novo(f, &caminho_f)?;
    // Confere-se o que ficou mesmo nos ficheiros, com outra ligacao.
    let (c, f) = (base::reler(&caminho_c, chave)?, base::reler(&caminho_f, chave)?);
    base::conferir_ficheiro(&c)?;
    base::conferir_ficheiro(&f)?;
    for (nas_contas, sql, lidas) in &lidas {
        let gravadas: i64 = if *nas_contas { &c } else { &f }.query_row(sql, [], |r| r.get(0))?;
        if gravadas != *lidas {
            return Err(StoreError::Base(format!("as contagens nao batem certo ({sql}: {gravadas}, no Redis {lidas})")));
        }
    }
    drop((c, f));
    ponto("antes-de-valer");
    por_os_dois(dir, chave)?;
    ponto("antes-de-apagar");
    Ok((total, mensagens))
}

// ------------------------------------------------------------ voltar ao Redis

/// Devolve tudo ao Redis, menos as one-time prekeys (as apps voltam a manda-las), para se poder
/// por a correr a versao anterior do relay. So com o relay parado. Os ficheiros ficam na pasta,
/// com outro nome. Devolve o que dizer ao operador.
pub async fn voltar_ao_redis(redis_url: &str, prefixo: &str, dir: &Path, chave: &Chave) -> Result<String, String> {
    let _trinco = Trinco::fechar(dir)?;
    let estado = ver_base(dir, chave)?.ok_or_else(|| format!("nao ha base em {}", dir.display()))?;
    let cliente = redis::Client::open(redis_url).map_err(|_| "URL do Redis invalido".to_string())?;
    if estado != DEVOLVIDA {
        let mut redis = Redis::ligar(&cliente, prefixo).await?;
        if estado == FEITA {
            let la = redis.contas().await.map_err(|e| e.to_string())?;
            if la > 0 {
                return Err(format!("o Redis ja tem {la} contas que nao vieram desta base (a versao anterior ja correu?): nada mudou"));
            }
            guardar_estado(dir, chave, DEVOLVER).map_err(|e| e.to_string())?;
        }
        // Restos de uma tentativa anterior.
        redis.apagar().await.map_err(|e| e.to_string())?;
        devolver(&mut redis, dir, chave).await.map_err(|e| format!("{e}. Nada se perdeu: a base do disco continua a valer"))?;
        tokio::time::sleep(REDIS_NO_DISCO).await;
        guardar_estado(dir, chave, DEVOLVIDA).map_err(|e| e.to_string())?;
        ponto("devolvida");
    }
    let sufixo = arrumar_devolvida(dir).map_err(|e| e.to_string())?;
    Ok(format!("Tudo de volta no Redis. Os ficheiros ficaram em {} com o nome a acabar em {sufixo}", dir.display()))
}

/// Uma base devolvida deixa de valer: muda de nome, e o proximo arranque desta versao volta a
/// trazer tudo do Redis.
fn arrumar_devolvida(dir: &Path) -> Result<String, StoreError> {
    apagar_se_houver(&dir.join(CRIADA))?;
    let sufixo = format!(".devolvida-{}", crate::store::now_ms() / 1000);
    // `contas.db` por ultimo: enquanto la estiver, sabe-se que falta acabar isto.
    for nome in [crate::manutencao::COPIA, FILAS, CONTAS] {
        let caminho = dir.join(nome);
        match std::fs::rename(&caminho, com_sufixo(&caminho, &sufixo)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(erro_de_ficheiro("mudar o nome")(e)),
            _ => ponto("a-arrumar"),
        }
    }
    base::fsync_pasta(dir).map_err(erro_de_ficheiro("fsync da pasta"))?;
    Ok(sufixo)
}

/// Escreve no Redis, com os nomes, os formatos e os prazos da versao anterior.
struct Escrever<'a, 'b> {
    redis: &'a mut Redis<'b>,
    pipe: redis::Pipeline,
    por_enviar: usize,
    /// Por nome: chaves escritas, e as que acabam antes de se conferirem.
    escritas: BTreeMap<&'static str, (usize, usize)>,
    comecou: i64,
}

impl Escrever<'_, '_> {
    async fn texto(&mut self, nome: &'static str, resto: &str, valor: impl AsRef<[u8]>, expira: Option<i64>) -> Result<(), StoreError> {
        let chave = self.redis.chave(nome, resto);
        self.pipe.set(&chave, valor.as_ref()).ignore();
        self.fim(nome, &chave, expira, valor.as_ref().len()).await
    }

    async fn lista(&mut self, nome: &'static str, resto: &str, valores: &[Vec<u8>], expira: Option<i64>) -> Result<(), StoreError> {
        if valores.is_empty() {
            return Ok(());
        }
        let chave = self.redis.chave(nome, resto);
        self.pipe.rpush(&chave, valores).ignore();
        self.fim(nome, &chave, expira, valores.iter().map(Vec::len).sum()).await
    }

    /// O prazo da chave (ms; `None`: sem prazo), arredondado para cima ao segundo.
    async fn fim(&mut self, nome: &'static str, chave: &str, expira: Option<i64>, bytes: usize) -> Result<(), StoreError> {
        let contagem = self.escritas.entry(nome).or_default();
        contagem.0 += 1;
        if let Some(e) = expira {
            self.pipe.expire(chave, ((e - agora()).max(1) + 999) / 1000).ignore();
            contagem.1 += usize::from(e < self.comecou + 60 * 60 * 1000);
        }
        self.por_enviar += bytes + 100;
        if self.por_enviar > 1024 * 1024 {
            self.enviar().await?;
        }
        Ok(())
    }

    async fn enviar(&mut self) -> Result<(), StoreError> {
        std::mem::take(&mut self.pipe).query_async::<_, ()>(&mut self.redis.con).await?;
        self.por_enviar = 0;
        ponto("a-devolver");
        Ok(())
    }
}

fn linhas<T>(c: &Connection, sql: &str, p: impl rusqlite::Params, linha: impl FnMut(&Row<'_>) -> rusqlite::Result<T>) -> rusqlite::Result<Vec<T>> {
    c.prepare_cached(sql)?.query_map(p, linha)?.collect()
}

/// Numero e id da conta, e o bundle com o prazo dele.
type ContaEBundle = (i64, Id, Option<i64>, Option<Vec<u8>>);

async fn devolver(redis: &mut Redis<'_>, dir: &Path, chave: &Chave) -> Result<(), StoreError> {
    let c = base::ligar_so_leitura(&dir.join(CONTAS), chave, 16 * 1024)?;
    let f = base::ligar_so_leitura(&dir.join(FILAS), chave, 4 * 1024)?;
    let agora = agora();
    let mut r = Escrever { redis, pipe: redis::pipe(), por_enviar: 0, escritas: BTreeMap::new(), comecou: agora };

    let mut desde = 0;
    loop {
        let sql = "SELECT c.n, c.id, c.bundle_ate, b.dados FROM conta c LEFT JOIN bundle b ON b.conta = c.n WHERE c.n > ?1 ORDER BY c.n LIMIT 200";
        let lote: Vec<ContaEBundle> = linhas(&c, sql, [desde], |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?)))?;
        let Some(ultima) = lote.last() else { break };
        desde = ultima.0;
        for (_, id, ate, dados) in lote {
            let conta = id.texto();
            if let (Some(ate), Some(dados)) = (ate.filter(|a| *a > agora), dados) {
                r.texto("bundle:", &conta, dados, Some(ate)).await?;
            }
            for (nome, dado, _) in DADOS {
                let d = dado.coluna();
                let sql = format!("SELECT {d}, {d}_ate FROM conta WHERE id = ?1 AND {d}_ate > ?2");
                let Some((valor, ate)) = linhas(&c, &sql, rusqlite::params![id, agora], |l| Ok((l.get(0)?, l.get(1)?)))?.pop() else { continue };
                let valor = para_o_redis(dado, valor);
                if dado == Dado::Token {
                    use sha2::{Digest, Sha256};
                    let token: String = Sha256::digest(&valor).iter().map(|b| format!("{b:02x}")).collect();
                    r.texto("pushowner:", &token, &conta, Some(ate)).await?;
                }
                r.texto(nome, &conta, valor, Some(ate)).await?;
            }
        }
    }

    let banidas: Vec<Vec<u8>> = contas::banidas(&c)?.iter().map(|id| id.texto().into_bytes()).collect();
    for id in &banidas {
        r.texto("ban:", &String::from_utf8_lossy(id), "1", None).await?;
    }
    r.lista("bans", "", &banidas, None).await?;
    let mut premium = Vec::new();
    let sql = "SELECT id, ate, expira FROM premium WHERE expira > ?1 ORDER BY ordem";
    for (id, ate, expira) in linhas(&c, sql, [agora], |l| Ok((l.get::<_, Id>(0)?, l.get::<_, i64>(1)?, l.get(2)?)))? {
        r.texto("premium:", &id.texto(), (ate as u64).to_string(), Some(expira)).await?;
        premium.push(id.texto().into_bytes());
    }
    r.lista("premiums", "", &premium, None).await?;
    for qual in linhas(&c, "SELECT DISTINCT qual FROM lista", [], |l| l.get::<_, String>(0))? {
        let ids: Vec<Vec<u8>> = contas::lista_ver(&c, &qual, usize::MAX >> 1)?.iter().map(|id| id.texto().into_bytes()).collect();
        match qual.strip_prefix("copia:") {
            Some(par) => r.lista("bksync:", par, &ids, None).await?,
            None if qual == contas::VERIFICAR => r.lista("fed:verificar", "", &ids, None).await?,
            None => r.lista("fed:encaminhar", "", &ids, None).await?,
        }
    }
    let sql = "SELECT lookup, geracao, partes, dona, expira FROM copia WHERE expira > ?1";
    type Copia = (Id, String, u32, Option<Id>, i64);
    let copias: Vec<Copia> = linhas(&c, sql, [agora], |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?, l.get(4)?)))?;
    for (lookup, geracao, partes, dona, expira) in copias {
        r.texto("bkhead:", &lookup.texto(), format!("{geracao}:{partes}"), Some(expira)).await?;
        if let Some(dona) = dona {
            r.texto("bkown:", &lookup.texto(), dona.texto(), Some(expira)).await?;
        }
    }
    for n in linhas(&c, "SELECT n FROM copia_parte WHERE expira > ?1", [agora], |l| l.get::<_, i64>(0))? {
        let sql = "SELECT lookup, geracao, parte, dados, expira FROM copia_parte WHERE n = ?1";
        type Parte = (Id, String, u32, Vec<u8>, i64);
        let partes: Vec<Parte> = linhas(&c, sql, [n], |l| Ok((l.get(0)?, l.get(1)?, l.get(2)?, l.get(3)?, l.get(4)?)))?;
        for (lookup, geracao, parte, dados, expira) in partes {
            r.texto("bkpart:", &format!("{}:{geracao}:{parte}", lookup.texto()), dados, Some(expira)).await?;
        }
    }

    for (n, id, expira) in linhas(&f, "SELECT n, id, expira FROM fila WHERE expira > ?1", [agora], |l| Ok((l.get::<_, i64>(0)?, l.get::<_, Id>(1)?, l.get(2)?)))? {
        let entradas = linhas(&f, "SELECT id, selo, corpo FROM mensagem WHERE fila = ?1 ORDER BY id", [n], |l| {
            let (selo, corpo) = (l.get_ref(1)?.as_blob()?, l.get_ref(2)?.as_blob()?);
            Ok([&(l.get::<_, i64>(0)? as u64).to_be_bytes()[..], &(selo.len() as u32).to_be_bytes(), selo, corpo].concat())
        })?;
        let bytes: usize = entradas.iter().map(Vec::len).sum();
        r.lista("queue:", &id.texto(), &entradas, Some(expira)).await?;
        r.texto("qbytes:", &id.texto(), bytes.to_string(), Some(expira)).await?;
    }
    for (nome, marca) in [("nunca:", Marca::Nunca), ("deleted:", Marca::Apagada)] {
        let sql = "SELECT id, expira FROM marca WHERE tipo = ?1 AND expira > ?2";
        for (id, expira) in linhas(&f, sql, [marca as i64, agora], |l| Ok((l.get::<_, Id>(0)?, l.get(1)?)))? {
            r.texto(nome, &id.texto(), "1", Some(expira)).await?;
        }
    }
    r.texto("seq", "", filas::ultimo_id(&f)?.to_string(), None).await?;
    r.enviar().await?;

    let la = r.redis.listar().await?;
    for (nome, (escritas, curtas)) in &r.escritas {
        let n = la.get(nome).map_or(0, BTreeSet::len);
        // `pushowner`: duas contas com o mesmo token dao uma so chave.
        if *nome != "pushowner:" && (n > *escritas || n + curtas < *escritas) {
            return Err(StoreError::Base(format!("as contagens nao batem certo ({nome} {n} no Redis, {escritas} escritas)")));
        }
    }
    Ok(())
}
