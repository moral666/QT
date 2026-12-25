//! O que o relay de teste guarda, pelos nomes que tinha quando estava tudo no Redis
//! (`{prefixo}:bundle:{conta}`, `{prefixo}:queue:{conta}`...). Os testes perguntam por estes nomes,
//! esteja o dado na base do disco ou no Redis.

use qt_server::store::AGE_MARK_SECONDS;
use qt_server::Store;
use rusqlite::types::Value;

pub const REDIS: &str = "redis://127.0.0.1:6379";

/// Uma coisa guardada: o nome, os segundos que faltam para o prazo (-1: nao tem) e quantas tem
/// dentro (as filas e as one-time prekeys sao listas; o resto conta 1).
#[derive(Debug, Clone)]
pub struct Guardado {
    pub nome: String,
    pub ttl: i64,
    pub len: i64,
}

fn agora() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// Nome, coluna do prazo e tabela do que e de cada conta.
const DA_CONTA: [(&str, &str); 10] = [
    ("bundle", "bundle_ate"),
    ("push", "token_ate"),
    ("idade", "idade_ate"),
    ("regem", "registada_ate"),
    ("prova", "prova_ate"),
    ("fed:pv", "por_verificar_ate"),
    ("fed:movida", "movida_ate"),
    ("bkof", "copia_ate"),
    ("bkat", "copia_em_ate"),
    ("bkstage", "envio_ate"),
];

/// Tudo o que esta na base deste relay, dentro do prazo.
pub async fn na_base(store: &Store) -> Vec<Guardado> {
    let agora = agora();
    let id = |c: &str| format!("iif(typeof({c}) = 'blob', lower(hex({c})), {c})");
    let (conta, lookup) = (id("id"), id("lookup"));
    let mut contas: Vec<String> =
        DA_CONTA.iter().map(|(nome, ate)| format!("SELECT '{nome}:' || {conta}, {ate}, 1 FROM conta WHERE {ate} > {agora}")).collect();
    contas.extend([
        format!("SELECT 'otpk:' || {conta}, prekeys_ate, length(lote) / 36 FROM conta JOIN prekeys ON conta = n WHERE prekeys_ate > {agora}"),
        format!("SELECT 'pushowner:' || token, token_ate, 1 FROM conta WHERE token_ate > {agora}"),
        format!("SELECT 'ban:' || {conta}, NULL, 1 FROM banida"),
        format!("SELECT 'premium:' || {conta}, expira, 1 FROM premium WHERE expira > {agora}"),
        format!("SELECT 'bkhead:' || {lookup}, expira, 1 FROM copia WHERE expira > {agora}"),
        format!("SELECT 'bkown:' || {lookup}, expira, 1 FROM copia WHERE dona IS NOT NULL AND expira > {agora}"),
        format!("SELECT 'bkpart:' || {lookup} || ':' || geracao || ':' || parte, expira, 1 FROM copia_parte WHERE expira > {agora}"),
        "SELECT 'lista:' || qual, NULL, count(*) FROM lista GROUP BY qual".to_string(),
    ]);
    let mut filas = vec![
        format!("SELECT 'queue:' || {conta}, expira, mensagens FROM fila WHERE expira > {agora}"),
        format!("SELECT 'qbytes:' || {conta}, expira, 1 FROM fila WHERE expira > {agora}"),
    ];
    for (nome, tipo) in [("nunca", 1), ("deleted", 2), ("banida", 3), ("levantada", 4)] {
        filas.push(format!("SELECT '{nome}:' || {conta}, expira, 1 FROM marca WHERE tipo = {tipo} AND expira > {agora}"));
    }
    let mut out = Vec::new();
    for (nas_filas, sql) in [(false, contas), (true, filas)] {
        for linha in store.sql_de_teste(nas_filas, &sql.join(" UNION ALL ")).await.unwrap() {
            let [Value::Text(nome), ate, Value::Integer(len)] = &linha[..] else { panic!("{linha:?}") };
            let ttl = match ate {
                Value::Integer(ate) => (ate - agora + 999) / 1000,
                _ => -1,
            };
            out.push(Guardado { nome: nome.clone(), ttl, len: *len });
        }
    }
    out
}

/// O relay de teste e o nome a que se refere uma chave (`{prefixo}:{nome}`).
fn abrir(chave: &str) -> (Store, &str) {
    let (prefixo, nome) = chave.split_once(':').expect("prefixo");
    (Store::with_prefix(REDIS, prefixo).unwrap(), nome)
}

pub async fn redis() -> redis::aio::MultiplexedConnection {
    redis::Client::open(REDIS).unwrap().get_multiplexed_async_connection().await.unwrap()
}

async fn procurar(chave: &str) -> Option<Guardado> {
    let (store, nome) = abrir(chave);
    if let Some(g) = na_base(&store).await.into_iter().find(|g| g.nome == nome) {
        return Some(g);
    }
    let mut c = redis().await;
    let (ttl, tipo): (i64, String) = redis::pipe().ttl(chave).cmd("TYPE").arg(chave).query_async(&mut c).await.unwrap();
    let len = match tipo.as_str() {
        "none" => return None,
        "list" => redis::cmd("LLEN").arg(chave).query_async(&mut c).await.unwrap(),
        _ => 1,
    };
    Some(Guardado { nome: nome.into(), ttl, len })
}

/// Segundos ate ao prazo; -1 sem prazo, -2 se nao existir (como o `TTL` do Redis).
pub async fn ttl(chave: impl AsRef<str>) -> i64 {
    procurar(chave.as_ref()).await.map_or(-2, |g| g.ttl)
}

pub async fn exists(chave: impl AsRef<str>) -> bool {
    procurar(chave.as_ref()).await.is_some()
}

pub async fn llen(chave: impl AsRef<str>) -> i64 {
    procurar(chave.as_ref()).await.map_or(0, |g| g.len)
}

/// Os nomes completos do que este relay guarda (na base e no Redis) com `texto` no nome.
pub async fn chaves_com(prefixo: &str, texto: &str) -> Vec<String> {
    let store = Store::with_prefix(REDIS, prefixo).unwrap();
    let mut v: Vec<String> = na_base(&store).await.into_iter().map(|g| format!("{prefixo}:{}", g.nome)).filter(|n| n.contains(texto)).collect();
    let no_redis: Vec<String> = redis::cmd("KEYS").arg(format!("{prefixo}:*{texto}*")).query_async(&mut redis().await).await.unwrap();
    v.extend(no_redis);
    v.sort();
    v
}

/// Muda o prazo de uma fila, de um bundle ou da idade de uma conta para daqui a `segundos`.
pub async fn expirar(chave: impl AsRef<str>, segundos: i64) {
    let (store, nome) = abrir(chave.as_ref());
    let (tipo, id) = nome.rsplit_once(':').unwrap();
    let id = if id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()) { format!("X'{id}'") } else { format!("'{id}'") };
    let ate = agora() + segundos * 1000;
    let sql = match tipo {
        "queue" => format!("UPDATE fila SET expira = {ate} WHERE id = {id} RETURNING 1"),
        "bundle" => format!("UPDATE conta SET bundle_ate = {ate} WHERE id = {id} AND bundle_ate IS NOT NULL RETURNING 1"),
        "idade" => format!("UPDATE conta SET idade_ate = {ate}, idade = {ate} - {AGE_MARK_SECONDS} * 1000 WHERE id = {id} AND idade IS NOT NULL RETURNING 1"),
        outro => panic!("sem prazo para {outro}"),
    };
    assert_eq!(store.sql_de_teste(tipo == "queue", &sql).await.unwrap().len(), 1, "{nome} nao existe");
}
