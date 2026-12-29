//! `contas.db`: quem tem conta neste relay e o que lhe pertence. So SQL, dentro de uma transacao
//! aberta por quem chama (`base.rs`); as funcoes publicas estao em `store.rs`.
//!
//! Cada dado de uma conta tem o seu prazo (`*_ate`, ms desde 1970). Passado o prazo e como se nao
//! existisse; a limpeza de hora a hora (`manutencao.rs`) apaga-o depois.

use crate::protocol::OTPK_LEN;
use crate::store::{StoreError, DIA_MS, RENOVAR_MS};
use rusqlite::types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef};
use rusqlite::{params, Connection, OptionalExtension, ToSql};

pub(crate) const VERSAO: i64 = 1;

pub(crate) const ESQUEMA: &str = "
PRAGMA user_version = 1;
CREATE TABLE info (chave TEXT PRIMARY KEY, valor) WITHOUT ROWID;
INSERT INTO info VALUES ('contas', 0);

-- Tudo o que e pequeno, numa linha por conta. O bundle e as prekeys estao a parte: assim esta
-- tabela cabe quase toda na memoria, e e ela que diz quem tem conta aqui.
CREATE TABLE conta (
    n INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE,
    bundle_ate INTEGER,
    prekeys_ate INTEGER,
    token TEXT, token_ate INTEGER,
    idade INTEGER, idade_ate INTEGER,
    registada INTEGER, registada_ate INTEGER,
    prova TEXT, prova_ate INTEGER,
    por_verificar INTEGER, por_verificar_ate INTEGER,
    movida TEXT, movida_ate INTEGER,
    copia BLOB, copia_ate INTEGER,
    copia_em INTEGER, copia_em_ate INTEGER,
    envio TEXT, envio_ate INTEGER
);
-- De quem e um token de notificacoes.
CREATE INDEX conta_do_token ON conta (token) WHERE token IS NOT NULL;
CREATE TABLE bundle (conta INTEGER PRIMARY KEY REFERENCES conta (n) ON DELETE CASCADE, dados BLOB NOT NULL);
-- As one-time prekeys, umas a seguir as outras (36 bytes cada). Saem do inicio.
CREATE TABLE prekeys (conta INTEGER PRIMARY KEY REFERENCES conta (n) ON DELETE CASCADE, lote BLOB NOT NULL);
-- Numero de contas, para as estatisticas nao as contarem todas.
CREATE TRIGGER conta_a_mais AFTER INSERT ON bundle BEGIN UPDATE info SET valor = valor + 1 WHERE chave = 'contas'; END;
CREATE TRIGGER conta_a_menos AFTER DELETE ON bundle BEGIN UPDATE info SET valor = valor - 1 WHERE chave = 'contas'; END;
-- A linha sai com o ultimo dado da conta: de quem apaga a conta nao fica aqui nem o id.
CREATE TRIGGER conta_sem_nada AFTER UPDATE ON conta
WHEN coalesce(NEW.bundle_ate, NEW.prekeys_ate, NEW.token_ate, NEW.idade_ate, NEW.registada_ate, NEW.prova_ate,
    NEW.por_verificar_ate, NEW.movida_ate, NEW.copia_ate, NEW.copia_em_ate, NEW.envio_ate) IS NULL
BEGIN DELETE FROM conta WHERE n = NEW.n; END;

CREATE TABLE banida (ordem INTEGER PRIMARY KEY, id BLOB NOT NULL UNIQUE);
CREATE TABLE premium (ordem INTEGER PRIMARY KEY, id BLOB NOT NULL UNIQUE, ate INTEGER NOT NULL, expira INTEGER NOT NULL);
-- Filas de trabalho da federacao, por ordem de chegada e sem repetidos: 'verificar',
-- 'encaminhar' e 'copia:{par}'.
CREATE TABLE lista (ordem INTEGER PRIMARY KEY, qual TEXT NOT NULL, id BLOB NOT NULL, UNIQUE (qual, id));
CREATE INDEX lista_qual ON lista (qual);

-- Copias de recuperacao: o indice e, durante o envio, as partes (o conteudo fica em ficheiros).
CREATE TABLE copia (lookup BLOB PRIMARY KEY, geracao TEXT NOT NULL, partes INTEGER NOT NULL, dona BLOB, expira INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE copia_parte (
    n INTEGER PRIMARY KEY,
    lookup BLOB NOT NULL,
    geracao TEXT NOT NULL,
    parte INTEGER NOT NULL,
    dados BLOB NOT NULL,
    expira INTEGER NOT NULL,
    UNIQUE (lookup, geracao, parte)
);
";

// ------------------------------------------------------------ ids

/// Id de uma conta ou de uma copia, como vai para a base: 32 bytes (fora dela sao 64 caracteres
/// hexadecimais). Outro texto, so nos testes, fica como esta.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Id {
    Bytes([u8; 32]),
    Texto(String),
}

impl Id {
    pub(crate) fn de(id: &str) -> Self {
        match crate::ordens::conta(id).filter(|_| crate::protocol::is_hex_of_len(id, 64)) {
            Some(b) => Id::Bytes(b),
            None => Id::Texto(id.to_string()),
        }
    }

    pub(crate) fn texto(&self) -> String {
        match self {
            Id::Bytes(b) => b.iter().map(|b| format!("{b:02x}")).collect(),
            Id::Texto(t) => t.clone(),
        }
    }
}

impl From<Id> for rusqlite::types::Value {
    fn from(id: Id) -> Self {
        match id {
            Id::Bytes(b) => Self::Blob(b.to_vec()),
            Id::Texto(t) => Self::Text(t),
        }
    }
}

impl ToSql for Id {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Id::Bytes(b) => ValueRef::Blob(b),
            Id::Texto(t) => ValueRef::Text(t.as_bytes()),
        }))
    }
}

impl FromSql for Id {
    fn column_result(v: ValueRef<'_>) -> FromSqlResult<Self> {
        match v {
            ValueRef::Blob(b) => b.try_into().map(Id::Bytes).map_err(|_| FromSqlError::InvalidType),
            ValueRef::Text(_) => String::column_result(v).map(Id::Texto),
            _ => Err(FromSqlError::InvalidType),
        }
    }
}

// ------------------------------------------------------------ dados com prazo

/// Um dado de uma conta: a coluna com este nome e a do prazo dele (`{nome}_ate`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dado {
    /// Token de notificacoes.
    Token,
    /// Conta criada ha menos de 30 dias (criada em `idade_ate` menos 30 dias).
    Idade,
    /// O dia do ultimo registo aqui (o fim dele, em ms).
    Registada,
    /// Prova do ultimo pedido para apagar (JSON, ver remocao.rs).
    Prova,
    /// Registada sem se confirmar com todos os relays.
    PorVerificar,
    /// Afinal e do relay com este nome.
    Movida,
    /// O lookup da copia de recuperacao dela.
    Copia,
    /// Quando a copia mudou pela ultima vez (ms).
    CopiaEm,
    /// Copia a meio do envio: `{lookup}:{geracao}`.
    Envio,
}

impl Dado {
    pub(crate) const TODOS: [Dado; 9] =
        [Dado::Token, Dado::Idade, Dado::Registada, Dado::Prova, Dado::PorVerificar, Dado::Movida, Dado::Copia, Dado::CopiaEm, Dado::Envio];

    pub(crate) fn coluna(self) -> &'static str {
        match self {
            Dado::Token => "token",
            Dado::Idade => "idade",
            Dado::Registada => "registada",
            Dado::Prova => "prova",
            Dado::PorVerificar => "por_verificar",
            Dado::Movida => "movida",
            Dado::Copia => "copia",
            Dado::CopiaEm => "copia_em",
            Dado::Envio => "envio",
        }
    }
}

pub(crate) fn guardar(c: &Connection, id: &Id, dado: Dado, valor: impl ToSql, ate: i64) -> rusqlite::Result<()> {
    let d = dado.coluna();
    c.prepare_cached(&format!(
        "INSERT INTO conta (id, {d}, {d}_ate) VALUES (?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET {d} = excluded.{d}, {d}_ate = excluded.{d}_ate"
    ))?
    .execute(params![id, valor, ate])?;
    Ok(())
}

pub(crate) fn ver<T: FromSql>(c: &Connection, id: &Id, dado: Dado, agora: i64) -> rusqlite::Result<Option<T>> {
    let d = dado.coluna();
    c.prepare_cached(&format!("SELECT {d} FROM conta WHERE id = ?1 AND {d}_ate > ?2"))?
        .query_row(params![id, agora], |r| r.get(0))
        .optional()
}

/// A conta foi criada ha menos de 7 dias? Sem data guardada, conta como antiga.
pub(crate) fn recente(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<bool> {
    Ok(ver::<i64>(c, id, Dado::Idade, agora)?.is_some_and(|criada| agora.saturating_sub(criada) < 7 * DIA_MS))
}

pub(crate) fn tirar(c: &Connection, id: &Id, dado: Dado) -> rusqlite::Result<()> {
    let d = dado.coluna();
    c.prepare_cached(&format!("UPDATE conta SET {d} = NULL, {d}_ate = NULL WHERE id = ?1 AND {d}_ate IS NOT NULL"))?
        .execute(params![id])?;
    Ok(())
}

/// Muda o prazo de um dado que ainda exista, se a diferenca valer a pena.
pub(crate) fn prolongar(c: &Connection, id: &Id, dado: Dado, agora: i64, ate: i64) -> rusqlite::Result<()> {
    let d = dado.coluna();
    c.prepare_cached(&format!("UPDATE conta SET {d}_ate = ?3 WHERE id = ?1 AND {d}_ate > ?2 AND abs({d}_ate - ?3) > {RENOVAR_MS}"))?
        .execute(params![id, agora, ate])?;
    Ok(())
}

// ------------------------------------------------------------ bundle e one-time prekeys

/// A linha da conta, criada se ainda nao houver.
fn linha(c: &Connection, id: &Id) -> rusqlite::Result<i64> {
    let ja = c.prepare_cached("SELECT n FROM conta WHERE id = ?1")?.query_row(params![id], |r| r.get(0)).optional()?;
    if let Some(n) = ja {
        return Ok(n);
    }
    c.prepare_cached("INSERT INTO conta (id) VALUES (?1)")?.execute(params![id])?;
    Ok(c.last_insert_rowid())
}

/// A conta tem bundle aqui, dentro do prazo?
pub(crate) fn registada(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<bool> {
    c.prepare_cached("SELECT EXISTS (SELECT 1 FROM conta WHERE id = ?1 AND bundle_ate > ?2)")?.query_row(params![id, agora], |r| r.get(0))
}

pub(crate) fn bundle(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<Option<Vec<u8>>> {
    c.prepare_cached("SELECT b.dados FROM conta c JOIN bundle b ON b.conta = c.n WHERE c.id = ?1 AND c.bundle_ate > ?2")?
        .query_row(params![id, agora], |r| r.get(0))
        .optional()
}

pub(crate) fn guardar_bundle(c: &Connection, id: &Id, dados: &[u8], ate: i64) -> rusqlite::Result<()> {
    let n = linha(c, id)?;
    c.prepare_cached("UPDATE conta SET bundle_ate = ?2 WHERE n = ?1")?.execute(params![n, ate])?;
    c.prepare_cached("INSERT INTO bundle (conta, dados) VALUES (?1, ?2) ON CONFLICT (conta) DO UPDATE SET dados = excluded.dados")?
        .execute(params![n, dados])?;
    Ok(())
}

/// O bundle ou as one-time prekeys acabam antes de `ate`?
pub(crate) fn por_renovar(c: &Connection, id: &Id, agora: i64, ate: i64) -> rusqlite::Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM conta WHERE id = ?1 AND
         ((bundle_ate > ?2 AND bundle_ate < ?3) OR (prekeys_ate > ?2 AND prekeys_ate < ?3)))",
    )?
    .query_row(params![id, agora, ate], |r| r.get(0))
}

/// Bundle e one-time prekeys, se ainda ca estiverem, duram ate `ate`.
pub(crate) fn renovar(c: &Connection, id: &Id, agora: i64, ate: i64) -> rusqlite::Result<()> {
    c.prepare_cached(
        "UPDATE conta SET bundle_ate = iif(bundle_ate > ?2, ?3, bundle_ate), prekeys_ate = iif(prekeys_ate > ?2, ?3, prekeys_ate) WHERE id = ?1",
    )?
    .execute(params![id, agora, ate])?;
    Ok(())
}

/// Troca as one-time prekeys desta conta por estas. Sem nenhuma, ficam apagadas.
pub(crate) fn trocar_prekeys(c: &Connection, id: &Id, prekeys: &[Vec<u8>], ate: i64) -> rusqlite::Result<()> {
    let lote: Vec<u8> = prekeys.iter().filter(|k| k.len() == OTPK_LEN).flatten().copied().collect();
    if lote.is_empty() {
        return tirar_prekeys(c, id);
    }
    let n = linha(c, id)?;
    c.prepare_cached("UPDATE conta SET prekeys_ate = ?2 WHERE n = ?1")?.execute(params![n, ate])?;
    c.prepare_cached("INSERT INTO prekeys (conta, lote) VALUES (?1, ?2) ON CONFLICT (conta) DO UPDATE SET lote = excluded.lote")?
        .execute(params![n, lote])?;
    Ok(())
}

fn tirar_prekeys(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM prekeys WHERE conta = (SELECT n FROM conta WHERE id = ?1)")?.execute(params![id])?;
    c.prepare_cached("UPDATE conta SET prekeys_ate = NULL WHERE id = ?1 AND prekeys_ate IS NOT NULL")?.execute(params![id])?;
    Ok(())
}

/// Tira a primeira one-time prekey e apaga-a, na mesma transacao.
pub(crate) fn tirar_prekey(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<Option<Vec<u8>>> {
    let lida: Option<(i64, Vec<u8>, i64)> = c
        .prepare_cached(
            "SELECT p.conta, substr(p.lote, 1, ?3), length(p.lote) FROM conta c JOIN prekeys p ON p.conta = c.n
             WHERE c.id = ?1 AND c.prekeys_ate > ?2",
        )?
        .query_row(params![id, agora, OTPK_LEN as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let Some((n, prekey, tamanho)) = lida else { return Ok(None) };
    if tamanho <= OTPK_LEN as i64 {
        tirar_prekeys(c, id)?;
    } else {
        c.prepare_cached("UPDATE prekeys SET lote = substr(lote, ?2 + 1) WHERE conta = ?1")?.execute(params![n, OTPK_LEN as i64])?;
    }
    Ok(Some(prekey))
}

pub(crate) fn contar_prekeys(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<usize> {
    let bytes: Option<i64> = c
        .prepare_cached("SELECT length(p.lote) FROM conta c JOIN prekeys p ON p.conta = c.n WHERE c.id = ?1 AND c.prekeys_ate > ?2")?
        .query_row(params![id, agora], |r| r.get(0))
        .optional()?;
    Ok(bytes.unwrap_or(0) as usize / OTPK_LEN)
}

/// Este relay deixa de ter a conta: bundle, one-time prekeys e token de notificacoes.
pub(crate) fn largar(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM bundle WHERE conta = (SELECT n FROM conta WHERE id = ?1)")?.execute(params![id])?;
    c.prepare_cached("UPDATE conta SET bundle_ate = NULL WHERE id = ?1 AND bundle_ate IS NOT NULL")?.execute(params![id])?;
    tirar_prekeys(c, id)?;
    tirar(c, id, Dado::Token)
}

/// Apaga a conta: como `largar`, mais a idade e o ultimo registo. O banimento, o premium e o que
/// diz respeito a copia de recuperacao tem regras proprias.
pub(crate) fn apagar(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    largar(c, id)?;
    tirar(c, id, Dado::Idade)?;
    tirar(c, id, Dado::Registada)
}

/// Ha aqui alguma coisa desta conta (bundle, one-time prekeys, idade ou token)?
pub(crate) fn existe(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<bool> {
    c.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM conta WHERE id = ?1 AND (bundle_ate > ?2 OR prekeys_ate > ?2 OR idade_ate > ?2 OR token_ate > ?2))",
    )?
    .query_row(params![id, agora], |r| r.get(0))
}

/// Guarda o token de notificacoes. Um telemovel so acorda por uma conta: se outra tinha este
/// token, deixa de o ter.
pub(crate) fn guardar_token(c: &Connection, id: &Id, token: &str, ate: i64) -> rusqlite::Result<()> {
    c.prepare_cached(TIRAR_TOKEN_DE_OUTRAS)?.execute(params![token, id])?;
    guardar(c, id, Dado::Token, token, ate)
}

/// A conta ja tem este token por mais tempo do que `ate` (ou, com `None`, ja nao tem nenhum)?
pub(crate) fn token_certo(c: &Connection, id: &Id, token: Option<&str>, agora: i64, ate: i64) -> rusqlite::Result<bool> {
    let tem: Option<(String, i64)> = c
        .prepare_cached("SELECT token, token_ate FROM conta WHERE id = ?1 AND token IS NOT NULL")?
        .query_row(params![id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    Ok(match (tem, token) {
        (Some((tem, fim)), Some(token)) => tem == token && fim > agora && fim >= ate,
        (tem, token) => tem.is_none() && token.is_none(),
    })
}

const TIRAR_TOKEN_DE_OUTRAS: &str = "UPDATE conta SET token = NULL, token_ate = NULL WHERE token = ?1 AND id <> ?2";

/// Uma base criada antes de 26/12/2026 tem o indice dos tokens com outra forma: troca-o. Os dados
/// e a versao do ficheiro ficam iguais, por isso o relay anterior continua a abri-lo.
pub(crate) fn acertar_indice(c: &Connection) -> rusqlite::Result<()> {
    let antigo: bool = c.query_row("SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE type = 'index' AND name = 'conta_token')", [], |r| r.get(0))?;
    if antigo {
        let t = c.unchecked_transaction()?;
        t.execute_batch(
            "DROP INDEX conta_token;
             CREATE INDEX IF NOT EXISTS conta_do_token ON conta (token) WHERE token IS NOT NULL;",
        )?;
        t.commit()?;
    }
    Ok(())
}

/// Os prazos que se renovam quando a app abre. Os outros (idade, prova e copia a meio do envio)
/// ficam com a hora.
const PRAZOS_EM_DIAS: [&str; 8] =
    ["bundle_ate", "prekeys_ate", "token_ate", "registada_ate", "por_verificar_ate", "movida_ate", "copia_ate", "copia_em_ate"];

/// Como `store::fim_do_dia`, em SQL. Sem prazo, continua sem ele.
fn fim_do_dia_sql(coluna: &str) -> String {
    format!("({coluna} + {DIA_MS} - 1) / {DIA_MS} * {DIA_MS}")
}

/// Uma base anterior a 29/12/2026 tem horas onde agora so fica o dia: acerta as contas com `n`
/// maior do que `depois_de`, ate `max`. Devolve a ultima que acertou, ou `None` se ja nao faltam.
/// O que esta certo fica como estava, por isso so ha trabalho no primeiro arranque.
pub(crate) fn acertar_dias(c: &Connection, depois_de: i64, max: usize) -> rusqlite::Result<Option<i64>> {
    let com_hora: Vec<String> = PRAZOS_EM_DIAS.iter().chain(&["registada"]).map(|p| format!("{p} % {DIA_MS} <> 0")).collect();
    let contas: Vec<i64> = c
        .prepare_cached(&format!("SELECT n FROM conta WHERE n > ?1 AND ({}) ORDER BY n LIMIT ?2", com_hora.join(" OR ")))?
        .query_map(params![depois_de, max as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let muda: Vec<String> = PRAZOS_EM_DIAS.iter().chain(&["registada"]).map(|p| format!("{p} = {}", fim_do_dia_sql(p))).collect();
    let mut acertar = c.prepare_cached(&format!("UPDATE conta SET {} WHERE n = ?1", muda.join(", ")))?;
    contas.iter().try_for_each(|n| acertar.execute(params![n]).map(drop))?;
    Ok(contas.last().copied())
}

/// O mesmo para as copias publicadas. As partes de uma que esta a meio do envio ficam com a hora.
pub(crate) fn acertar_dias_das_copias(c: &Connection) -> rusqlite::Result<()> {
    let fim = fim_do_dia_sql("expira");
    c.execute(&format!("UPDATE copia SET expira = {fim} WHERE expira % {DIA_MS} <> 0"), [])?;
    c.execute(
        &format!(
            "UPDATE copia_parte SET expira = {fim} WHERE expira % {DIA_MS} <> 0
             AND EXISTS (SELECT 1 FROM copia k WHERE k.lookup = copia_parte.lookup AND k.geracao = copia_parte.geracao)"
        ),
        [],
    )?;
    Ok(())
}

// ------------------------------------------------------------ banidas, premium e listas

pub(crate) fn banida(c: &Connection, id: &Id) -> rusqlite::Result<bool> {
    c.prepare_cached("SELECT EXISTS (SELECT 1 FROM banida WHERE id = ?1)")?.query_row(params![id], |r| r.get(0))
}

pub(crate) fn banir(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    largar(c, id)?;
    por_banida(c, id)
}

/// Poe a conta no fim da lista das banidas.
pub(crate) fn por_banida(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    levantar(c, id)?;
    c.prepare_cached("INSERT INTO banida (id) VALUES (?1)")?.execute(params![id])?;
    Ok(())
}

pub(crate) fn levantar(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM banida WHERE id = ?1")?.execute(params![id])?;
    Ok(())
}

pub(crate) fn banidas(c: &Connection) -> rusqlite::Result<Vec<Id>> {
    c.prepare_cached("SELECT id FROM banida ORDER BY ordem")?.query_map([], |r| r.get(0))?.collect()
}

/// `ate`: fim do premium (ms). A linha dura ate `expira`.
pub(crate) fn guardar_premium(c: &Connection, id: &Id, ate: u64, expira: i64) -> rusqlite::Result<()> {
    tirar_premium(c, id)?;
    c.prepare_cached("INSERT INTO premium (id, ate, expira) VALUES (?1, ?2, ?3)")?.execute(params![id, ate as i64, expira])?;
    Ok(())
}

pub(crate) fn tirar_premium(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM premium WHERE id = ?1")?.execute(params![id])?;
    Ok(())
}

pub(crate) fn premium(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<Option<u64>> {
    let ate: Option<i64> = c
        .prepare_cached("SELECT ate FROM premium WHERE id = ?1 AND expira > ?2")?
        .query_row(params![id, agora], |r| r.get(0))
        .optional()?;
    Ok(ate.map(|a| a as u64))
}

/// Todas as contas com premium, por ordem, e ate quando.
pub(crate) fn todos_premium(c: &Connection, agora: i64) -> rusqlite::Result<Vec<(Id, u64)>> {
    c.prepare_cached("SELECT id, ate FROM premium WHERE expira > ?1 ORDER BY ordem")?
        .query_map(params![agora], |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as u64)))?
        .collect()
}

/// Contas registadas sem se confirmar com todos os relays.
pub(crate) const VERIFICAR: &str = "verificar";
/// Contas com mensagens aqui para passar ao relay delas.
pub(crate) const ENCAMINHAR: &str = "encaminhar";

/// Contas cuja copia falta confirmar neste par.
pub(crate) fn lista_do_par(par: &str) -> String {
    format!("copia:{par}")
}

/// Poe a conta no fim da lista (uma so vez).
pub(crate) fn lista_por(c: &Connection, qual: &str, id: &Id) -> rusqlite::Result<()> {
    lista_tirar(c, qual, id)?;
    c.prepare_cached("INSERT INTO lista (qual, id) VALUES (?1, ?2)")?.execute(params![qual, id])?;
    Ok(())
}

pub(crate) fn lista_tirar(c: &Connection, qual: &str, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM lista WHERE qual = ?1 AND id = ?2")?.execute(params![qual, id])?;
    Ok(())
}

pub(crate) fn lista_ver(c: &Connection, qual: &str, max: usize) -> rusqlite::Result<Vec<Id>> {
    c.prepare_cached("SELECT id FROM lista WHERE qual = ?1 ORDER BY ordem LIMIT ?2")?
        .query_map(params![qual, max as i64], |r| r.get(0))?
        .collect()
}

pub(crate) fn lista_contar(c: &Connection, qual: &str) -> rusqlite::Result<usize> {
    c.prepare_cached("SELECT count(*) FROM lista WHERE qual = ?1")?.query_row(params![qual], |r| r.get::<_, i64>(0)).map(|n| n as usize)
}

// ------------------------------------------------------------ copias de recuperacao

/// O indice de uma copia.
#[derive(Debug, Clone)]
pub(crate) struct Copia {
    pub geracao: String,
    pub partes: u32,
    pub dona: Option<Id>,
    pub expira: i64,
}

pub(crate) fn copia(c: &Connection, lookup: &Id, agora: i64) -> rusqlite::Result<Option<Copia>> {
    c.prepare_cached("SELECT geracao, partes, dona, expira FROM copia WHERE lookup = ?1 AND expira > ?2")?
        .query_row(params![lookup, agora], |r| Ok(Copia { geracao: r.get(0)?, partes: r.get(1)?, dona: r.get(2)?, expira: r.get(3)? }))
        .optional()
}

pub(crate) fn guardar_copia(c: &Connection, lookup: &Id, copia: &Copia) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO copia (lookup, geracao, partes, dona, expira) VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![lookup, copia.geracao, copia.partes, copia.dona, copia.expira])?;
    Ok(())
}

pub(crate) fn parte(c: &Connection, lookup: &Id, geracao: &str, parte: u32, agora: i64) -> rusqlite::Result<Option<Vec<u8>>> {
    c.prepare_cached("SELECT dados FROM copia_parte WHERE lookup = ?1 AND geracao = ?2 AND parte = ?3 AND expira > ?4")?
        .query_row(params![lookup, geracao, parte, agora], |r| r.get(0))
        .optional()
}

/// As partes todas desta geracao, ou `None` se faltar alguma.
pub(crate) fn partes(c: &Connection, lookup: &Id, geracao: &str, quantas: u32, agora: i64) -> rusqlite::Result<Option<Vec<Vec<u8>>>> {
    (0..quantas).map(|i| parte(c, lookup, geracao, i, agora)).collect()
}

pub(crate) fn guardar_parte(c: &Connection, lookup: &Id, geracao: &str, parte: u32, dados: &[u8], expira: i64) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO copia_parte (lookup, geracao, parte, dados, expira) VALUES (?1, ?2, ?3, ?4, ?5)")?
        .execute(params![lookup, geracao, parte, dados, expira])?;
    Ok(())
}

pub(crate) fn prazo_das_partes(c: &Connection, lookup: &Id, geracao: &str, expira: i64) -> rusqlite::Result<()> {
    c.prepare_cached("UPDATE copia_parte SET expira = ?3 WHERE lookup = ?1 AND geracao = ?2")?.execute(params![lookup, geracao, expira])?;
    Ok(())
}

pub(crate) fn tirar_partes(c: &Connection, lookup: &Id, geracao: &str) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM copia_parte WHERE lookup = ?1 AND geracao = ?2")?.execute(params![lookup, geracao])?;
    Ok(())
}

/// Tira o indice desta copia e as partes que ainda ca estejam.
pub(crate) fn tirar_copia(c: &Connection, lookup: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM copia_parte WHERE lookup = ?1 AND geracao = (SELECT geracao FROM copia WHERE lookup = ?1)")?
        .execute(params![lookup])?;
    c.prepare_cached("DELETE FROM copia WHERE lookup = ?1")?.execute(params![lookup])?;
    Ok(())
}

// ------------------------------------------------------------ limpeza

/// Contas com alguma coisa fora do prazo, ate `max`.
pub(crate) fn por_limpar(c: &Connection, max: usize, agora: i64) -> rusqlite::Result<Vec<i64>> {
    let passou: String = Dado::TODOS.iter().map(|d| format!(" OR {}_ate <= ?1", d.coluna())).collect();
    c.prepare(&format!("SELECT n FROM conta WHERE bundle_ate <= ?1 OR prekeys_ate <= ?1{passou} LIMIT ?2"))?
        .query_map(params![agora, max as i64], |r| r.get(0))?
        .collect()
}

/// Apaga de uma conta o que passou do prazo.
pub(crate) fn limpar(c: &Connection, n: i64, agora: i64) -> rusqlite::Result<()> {
    for tabela in ["bundle", "prekeys"] {
        c.prepare_cached(&format!("DELETE FROM {tabela} WHERE conta = (SELECT n FROM conta WHERE n = ?1 AND {tabela}_ate <= ?2)"))?
            .execute(params![n, agora])?;
    }
    let muda: String =
        Dado::TODOS.iter().map(|d| d.coluna()).map(|d| format!(", {d} = iif({d}_ate <= ?2, NULL, {d}), {d}_ate = iif({d}_ate <= ?2, NULL, {d}_ate)")).collect();
    c.prepare_cached(&format!(
        "UPDATE conta SET bundle_ate = iif(bundle_ate <= ?2, NULL, bundle_ate), prekeys_ate = iif(prekeys_ate <= ?2, NULL, prekeys_ate){muda} WHERE n = ?1"
    ))?
    .execute(params![n, agora])?;
    Ok(())
}

// ------------------------------------------------------------ informacao da base

pub(crate) fn info<T: FromSql>(c: &Connection, chave: &str) -> rusqlite::Result<Option<T>> {
    c.prepare_cached("SELECT valor FROM info WHERE chave = ?1")?.query_row(params![chave], |r| r.get(0)).optional()
}

pub(crate) fn guardar_info(c: &Connection, chave: &str, valor: impl ToSql) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO info (chave, valor) VALUES (?1, ?2)")?.execute(params![chave, valor])?;
    Ok(())
}

/// O ficheiro e de uma versao que este programa conhece?
pub(crate) fn conferir_versao(c: &Connection, nome: &str, versao: i64) -> Result<(), StoreError> {
    let v: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if v != versao {
        return Err(StoreError::Base(format!("{nome} e de outra versao do relay ({v}; esta conhece a {versao})")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::StatementStatus;

    const ANTIGO: &str = "DROP INDEX conta_do_token; CREATE INDEX conta_token ON conta (substr(token, -24)) WHERE token IS NOT NULL;";

    /// Procurar de quem e um token custa o mesmo com poucas ou com muitas contas, tambem numa base
    /// que veio da versao anterior.
    #[test]
    fn o_token_de_outra_conta_encontra_se_pelo_indice() {
        for antiga in [false, true] {
            let c = Connection::open_in_memory().unwrap();
            c.execute_batch(ESQUEMA).unwrap();
            if antiga {
                c.execute_batch(ANTIGO).unwrap();
            }
            let conta = |n: u32| Id::Texto(format!("conta-{n}"));
            let token = |n: u32| format!("{n:08}-token-de-teste-de-um-telemovel");
            for n in 0..2000 {
                guardar(&c, &conta(n), Dado::Token, token(n), 100).unwrap();
            }
            acertar_indice(&c).unwrap();
            acertar_indice(&c).unwrap();

            // O token da conta 7 passa para a 2000, e mais nenhuma o perde.
            guardar_token(&c, &conta(2000), &token(7), 100).unwrap();
            let passos = c.prepare_cached(TIRAR_TOKEN_DE_OUTRAS).unwrap().get_status(StatementStatus::VmStep);
            assert!(passos < 500, "{passos} passos (antiga: {antiga})");
            assert_eq!(ver::<String>(&c, &conta(7), Dado::Token, 1).unwrap(), None);
            assert_eq!(ver::<String>(&c, &conta(2000), Dado::Token, 1).unwrap(), Some(token(7)));
            let com_token: i64 = c.query_row("SELECT count(*) FROM conta WHERE token IS NOT NULL", [], |r| r.get(0)).unwrap();
            assert_eq!(com_token, 2000);
        }
    }
}
