//! `filas.db`: as mensagens a espera de cada conta e as marcas de conta apagada. So SQL, dentro de
//! uma transacao aberta por quem chama (`base.rs`); as funcoes publicas estao em `store.rs`.
//!
//! Esta a parte de `contas.db` porque muda a cada mensagem e nao entra na copia diaria. O relay
//! continua "cego": `selo` (quem enviou) e `corpo` chegam cifrados e ficam como chegaram.

use crate::contas::{self, Id};
use crate::store::{QueuedMessage, StoreError, DIA_MS};
use rusqlite::{params, Connection, OptionalExtension};

pub(crate) const VERSAO: i64 = 1;

pub(crate) const ESQUEMA: &str = "
PRAGMA user_version = 1;
CREATE TABLE info (chave TEXT PRIMARY KEY, valor) WITHOUT ROWID;
INSERT INTO info VALUES ('bytes', 0);

-- Uma linha por conta com mensagens a espera; sai com a ultima. O prazo e da fila inteira.
CREATE TABLE fila (
    n INTEGER PRIMARY KEY,
    id BLOB NOT NULL UNIQUE,
    mensagens INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    expira INTEGER NOT NULL
);
-- AUTOINCREMENT: o id de uma mensagem nunca volta a ser usado, nem depois de ela sair.
CREATE TABLE mensagem (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    fila INTEGER NOT NULL REFERENCES fila (n) ON DELETE CASCADE,
    selo BLOB NOT NULL,
    corpo BLOB NOT NULL
);
CREATE INDEX mensagem_fila ON mensagem (fila);
-- Bytes de todas as filas juntas, para o limite do relay.
CREATE TRIGGER fila_entra AFTER INSERT ON fila BEGIN UPDATE info SET valor = valor + NEW.bytes WHERE chave = 'bytes'; END;
CREATE TRIGGER fila_muda AFTER UPDATE OF bytes ON fila BEGIN UPDATE info SET valor = valor + NEW.bytes - OLD.bytes WHERE chave = 'bytes'; END;
CREATE TRIGGER fila_sai AFTER DELETE ON fila BEGIN UPDATE info SET valor = valor - OLD.bytes WHERE chave = 'bytes'; END;

CREATE TABLE marca (id BLOB NOT NULL, tipo INTEGER NOT NULL, expira INTEGER NOT NULL, PRIMARY KEY (id, tipo)) WITHOUT ROWID;
";

/// Mensagens lidas de uma vez, no maximo.
const PAGINA: usize = 100;
/// Ate onde se procura uma mensagem confirmada por uma ligacao que nao a recebeu: a maior pagina
/// que o relay le de uma vez (a dos envios para outro relay; a das apps e mais pequena).
const JANELA_BYTES: usize = 60_000;
/// O que cada mensagem conta para os limites, alem dos bytes dela.
const POR_MENSAGEM: usize = 12;

/// O que o relay guarda de uma conta fora das contas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Marca {
    /// Ainda nao confirmou nenhuma mensagem (a fila dela dura menos).
    Nunca = 1,
    /// Apagou a conta.
    Apagada = 2,
    /// Banida, e banimento levantado: para o caso de se repor uma copia de `contas.db` anterior.
    Banida = 3,
    Levantada = 4,
}

pub(crate) fn marcar(c: &Connection, id: &Id, marca: Marca, expira: i64) -> rusqlite::Result<()> {
    c.prepare_cached("INSERT OR REPLACE INTO marca (id, tipo, expira) VALUES (?1, ?2, ?3)")?.execute(params![id, marca as i64, expira])?;
    Ok(())
}

pub(crate) fn desmarcar(c: &Connection, id: &Id, marca: Marca) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM marca WHERE id = ?1 AND tipo = ?2")?.execute(params![id, marca as i64])?;
    Ok(())
}

pub(crate) fn marcada(c: &Connection, id: &Id, marca: Marca, agora: i64) -> rusqlite::Result<bool> {
    c.prepare_cached("SELECT EXISTS (SELECT 1 FROM marca WHERE id = ?1 AND tipo = ?2 AND expira > ?3)")?
        .query_row(params![id, marca as i64, agora], |r| r.get(0))
}

pub(crate) fn marcadas(c: &Connection, marca: Marca, agora: i64) -> rusqlite::Result<Vec<Id>> {
    c.prepare_cached("SELECT id FROM marca WHERE tipo = ?1 AND expira > ?2")?.query_map(params![marca as i64, agora], |r| r.get(0))?.collect()
}

/// Como `contas::acertar_dias`: a marca de quem ainda nao leu nada tem a data em que a conta nasceu.
pub(crate) fn acertar_dias(c: &Connection) -> rusqlite::Result<()> {
    c.execute("UPDATE marca SET expira = (expira + ?1 - 1) / ?1 * ?1 WHERE tipo = ?2 AND expira % ?1 <> 0", params![DIA_MS, Marca::Nunca as i64])?;
    Ok(())
}

/// Os limites de uma fila e o de todas juntas (0 = sem limite).
#[derive(Clone, Copy, Debug)]
pub(crate) struct Limites {
    pub mensagens: i64,
    pub bytes: i64,
    pub total: i64,
    /// Bytes na fila de uma conta com menos de 7 dias, com todas juntas acima de `folga`. So conta se
    /// houver `total`.
    pub bytes_conta_nova: i64,
    pub folga: i64,
}

/// Poe uma mensagem na fila de `para`, com o prazo da fila renovado. `de`: conta que ainda falta
/// confirmar que tem conta aqui. Uma recusa nao muda nada, nem o prazo de uma fila velha.
#[allow(clippy::too_many_arguments)]
pub(crate) fn por(
    c: &Connection,
    contas: &Connection,
    de: Option<&Id>,
    para: &Id,
    selo: &[u8],
    corpo: &[u8],
    limites: Limites,
    agora: i64,
    (prazo, prazo_nunca): (i64, i64),
) -> Result<u64, StoreError> {
    // Por esta ordem: "apagou a conta" e a resposta para quem apagou (a app mostra um aviso),
    // mesmo que o bundle ja nao exista.
    if marcada(c, para, Marca::Apagada, agora)? {
        return Err(StoreError::RecipientDeleted);
    }
    if let Some(de) = de {
        if !contas::registada(contas, de, agora)? {
            return Err(StoreError::SenderNotRegistered);
        }
    }
    if !contas::registada(contas, para, agora)? {
        return Err(StoreError::RecipientUnknown);
    }
    let tamanho = (POR_MENSAGEM + selo.len() + corpo.len()) as i64;
    let fila: Option<(i64, i64, i64)> = c
        .prepare_cached("SELECT mensagens, bytes, expira FROM fila WHERE id = ?1")?
        .query_row(params![para], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let na_fila = match fila {
        Some((mensagens, bytes, expira)) if expira > agora => {
            if mensagens >= limites.mensagens || bytes + tamanho > limites.bytes {
                return Err(StoreError::QueueFull);
            }
            bytes
        }
        // Passou do prazo e a limpeza ainda nao chegou la: recomeca vazia.
        Some(_) => {
            esvaziar(c, para)?;
            0
        }
        None => 0,
    };
    if limites.total > 0 {
        let ao_todo = bytes_ao_todo(c)? + tamanho;
        if ao_todo > limites.total {
            return Err(StoreError::QueueFull);
        }
        // A idade de quem recebe so se vai ver com a fila ja grande e pouca folga no total.
        if na_fila + tamanho > limites.bytes_conta_nova && ao_todo > limites.folga && contas::recente(contas, para, agora)? {
            return Err(StoreError::QueueFull);
        }
    }
    // Conta que nunca confirmou nada: a fila dura menos.
    let dura = if marcada(c, para, Marca::Nunca, agora)? { prazo_nunca } else { prazo };
    let n: i64 = c
        .prepare_cached(
            "INSERT INTO fila (id, mensagens, bytes, expira) VALUES (?1, 1, ?2, ?3)
             ON CONFLICT (id) DO UPDATE SET mensagens = mensagens + 1, bytes = bytes + excluded.bytes, expira = excluded.expira
             RETURNING n",
        )?
        .query_row(params![para, tamanho, agora + dura], |r| r.get(0))?;
    c.prepare_cached("INSERT INTO mensagem (fila, selo, corpo) VALUES (?1, ?2, ?3)")?.execute(params![n, selo, corpo])?;
    Ok(c.last_insert_rowid() as u64)
}

/// O que uma mensagem pesa na resposta: em JSON cada byte ocupa ate 4 caracteres.
pub(crate) fn estimado(bytes: usize) -> usize {
    bytes * 4 + 64
}

pub(crate) const PROXIMAS: &str = "SELECT m.id, m.selo, m.corpo FROM fila f JOIN mensagem m ON m.fila = f.n
         WHERE f.id = ?1 AND f.expira > ?2 ORDER BY m.id LIMIT ?3";

/// As proximas mensagens da fila, sem as apagar: ate `max_bytes` estimados, pelo menos uma.
pub(crate) fn proximas(c: &Connection, id: &Id, max_bytes: usize, agora: i64) -> rusqlite::Result<Vec<QueuedMessage>> {
    let mut st = c.prepare_cached(PROXIMAS)?;
    let mut linhas = st.query(params![id, agora, PAGINA as i64])?;
    let (mut out, mut soma) = (Vec::new(), 0);
    while let Some(l) = linhas.next()? {
        let (selo, corpo) = (l.get_ref(1)?.as_blob()?, l.get_ref(2)?.as_blob()?);
        soma += estimado(selo.len() + corpo.len());
        if !out.is_empty() && soma > max_bytes {
            break;
        }
        out.push(QueuedMessage { id: l.get::<_, i64>(0)? as u64, sealed_from: selo.to_vec(), ciphertext: corpo.to_vec() });
    }
    Ok(out)
}

/// Apaga as mensagens confirmadas e devolve as que sairam mesmo. As `entregues` (que a ligacao
/// recebeu) apagam-se pelo id; as `outras` so se estiverem onde uma entrega chega, no inicio da
/// fila. So saem mensagens desta conta. Nao mexe no prazo da fila. Diz tambem se a fila ficou vazia.
pub(crate) fn confirmar(c: &Connection, id: &Id, entregues: &[u64], outras: &[u64], agora: i64) -> rusqlite::Result<(Vec<u64>, bool)> {
    let fila: Option<i64> =
        c.prepare_cached("SELECT n FROM fila WHERE id = ?1 AND expira > ?2")?.query_row(params![id, agora], |r| r.get(0)).optional()?;
    let Some(fila) = fila else { return Ok((Vec::new(), true)) };
    let mut ids = entregues.to_vec();
    if !outras.is_empty() {
        ids.extend(no_inicio(c, fila, outras)?);
    }
    let (mut sairam, mut bytes) = (Vec::with_capacity(ids.len()), 0i64);
    for id in ids {
        let Ok(chave) = i64::try_from(id) else { continue };
        let tamanho: Option<i64> = c
            .prepare_cached("DELETE FROM mensagem WHERE id = ?1 AND fila = ?2 RETURNING length(selo) + length(corpo)")?
            .query_row(params![chave, fila], |r| r.get(0))
            .optional()?;
        if let Some(t) = tamanho {
            bytes += t + POR_MENSAGEM as i64;
            sairam.push(id);
        }
    }
    let vazia = descontar(c, fila, sairam.len(), bytes)?;
    Ok((sairam, vazia))
}

/// Dos ids pedidos, os que estao entre as primeiras mensagens: tantas quantos os ids, ou as que
/// cabem numa pagina.
fn no_inicio(c: &Connection, fila: i64, ids: &[u64]) -> rusqlite::Result<Vec<u64>> {
    let mut st = c.prepare_cached("SELECT id, length(selo) + length(corpo) FROM mensagem WHERE fila = ?1 ORDER BY id LIMIT ?2")?;
    let mut linhas = st.query(params![fila, ids.len().max(PAGINA) as i64])?;
    let (mut out, mut soma, mut i) = (Vec::new(), 0, 0);
    while let Some(l) = linhas.next()? {
        let id = l.get::<_, i64>(0)? as u64;
        soma += estimado(l.get::<_, i64>(1)? as usize);
        let na_pagina = i == 0 || (i < PAGINA && soma <= JANELA_BYTES);
        if !na_pagina && i >= ids.len() {
            break;
        }
        if ids.contains(&id) {
            out.push(id);
        }
        i += 1;
    }
    Ok(out)
}

/// A fila perdeu estas mensagens. Sem nenhuma, sai (e devolve `true`).
fn descontar(c: &Connection, fila: i64, mensagens: usize, bytes: i64) -> rusqlite::Result<bool> {
    if mensagens == 0 {
        return Ok(false);
    }
    c.prepare_cached("UPDATE fila SET mensagens = mensagens - ?2, bytes = bytes - ?3 WHERE n = ?1")?.execute(params![fila, mensagens as i64, bytes])?;
    Ok(c.prepare_cached("DELETE FROM fila WHERE n = ?1 AND mensagens <= 0")?.execute(params![fila])? > 0)
}

/// Deita fora as mensagens por entregar a uma conta.
pub(crate) fn esvaziar(c: &Connection, id: &Id) -> rusqlite::Result<()> {
    c.prepare_cached("DELETE FROM fila WHERE id = ?1")?.execute(params![id])?;
    Ok(())
}

/// Ha mensagens a espera desta conta, ou a marca de que nunca confirmou nenhuma?
pub(crate) fn existe(c: &Connection, id: &Id, agora: i64) -> rusqlite::Result<bool> {
    let fila = c.prepare_cached("SELECT EXISTS (SELECT 1 FROM fila WHERE id = ?1 AND expira > ?2)")?.query_row(params![id, agora], |r| r.get(0))?;
    Ok(fila || marcada(c, id, Marca::Nunca, agora)?)
}

/// Bytes de todas as filas juntas.
pub(crate) fn bytes_ao_todo(c: &Connection) -> rusqlite::Result<i64> {
    c.prepare_cached("SELECT valor FROM info WHERE chave = 'bytes'")?.query_row([], |r| r.get(0))
}

/// Filas fora do prazo, ate `max`.
pub(crate) fn por_limpar(c: &Connection, max: usize, agora: i64) -> rusqlite::Result<Vec<i64>> {
    c.prepare("SELECT n FROM fila WHERE expira <= ?1 LIMIT ?2")?.query_map(params![agora, max as i64], |r| r.get(0))?.collect()
}

/// Apaga ate `max` mensagens de uma fila fora do prazo. Verdadeiro: ja nao resta nada dela (ou
/// voltou a ser usada).
pub(crate) fn limpar(c: &Connection, fila: i64, max: usize, agora: i64) -> rusqlite::Result<bool> {
    let expirada: bool =
        c.prepare_cached("SELECT EXISTS (SELECT 1 FROM fila WHERE n = ?1 AND expira <= ?2)")?.query_row(params![fila, agora], |r| r.get(0))?;
    if !expirada {
        return Ok(true);
    }
    let tamanhos: Vec<i64> = c
        .prepare_cached(
            "DELETE FROM mensagem WHERE id IN (SELECT id FROM mensagem WHERE fila = ?1 ORDER BY id LIMIT ?2)
             RETURNING length(selo) + length(corpo)",
        )?
        .query_map(params![fila, max as i64], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    if tamanhos.len() < max {
        c.prepare_cached("DELETE FROM fila WHERE n = ?1")?.execute(params![fila])?;
        return Ok(true);
    }
    descontar(c, fila, max, tamanhos.iter().map(|t| t + POR_MENSAGEM as i64).sum())?;
    Ok(false)
}

/// Uma fila trazida do Redis, com as mensagens (selo e corpo) pela ordem delas.
pub(crate) fn trazer(c: &Connection, id: &Id, mensagens: &[(&[u8], &[u8])], expira: i64) -> rusqlite::Result<()> {
    let bytes: usize = mensagens.iter().map(|(selo, corpo)| POR_MENSAGEM + selo.len() + corpo.len()).sum();
    c.prepare_cached("INSERT INTO fila (id, mensagens, bytes, expira) VALUES (?1, ?2, ?3, ?4)")?
        .execute(params![id, mensagens.len() as i64, bytes as i64, expira])?;
    let fila = c.last_insert_rowid();
    for (selo, corpo) in mensagens {
        c.prepare_cached("INSERT INTO mensagem (fila, selo, corpo) VALUES (?1, ?2, ?3)")?.execute(params![fila, selo, corpo])?;
    }
    Ok(())
}

/// O ultimo id dado a uma mensagem.
pub(crate) fn ultimo_id(c: &Connection) -> rusqlite::Result<i64> {
    Ok(c.query_row("SELECT seq FROM sqlite_sequence WHERE name = 'mensagem'", [], |r| r.get(0)).optional()?.unwrap_or(0))
}

/// Os ids das mensagens seguem a partir deste.
pub(crate) fn guardar_ultimo_id(c: &Connection, id: i64) -> rusqlite::Result<()> {
    c.execute("DELETE FROM sqlite_sequence WHERE name = 'mensagem'", [])?;
    c.execute("INSERT INTO sqlite_sequence (name, seq) VALUES ('mensagem', ?1)", params![id])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewAccount;

    const KB: i64 = 1024;

    fn bases() -> (Connection, Connection) {
        let (filas, contas) = (Connection::open_in_memory().unwrap(), Connection::open_in_memory().unwrap());
        filas.execute_batch(ESQUEMA).unwrap();
        contas.execute_batch(contas::ESQUEMA).unwrap();
        (filas, contas)
    }

    fn conta(contas: &Connection, n: u8, criada: NewAccount, em: i64) -> Id {
        let id = Id::Bytes([n; 32]);
        contas::guardar_bundle(contas, &id, &[1], i64::MAX).unwrap();
        if criada == NewAccount::Created {
            contas::guardar(contas, &id, contas::Dado::Idade, em, em + 30 * DIA_MS).unwrap();
        }
        id
    }

    /// 100 KB ao todo antes de haver aperto, e 20 KB para as contas novas.
    fn enviar(bases: &(Connection, Connection), para: &Id, kb: i64, agora: i64) -> Result<u64, StoreError> {
        let limites = Limites { mensagens: 1000, bytes: 2000 * KB, total: 4000 * KB, bytes_conta_nova: 20 * KB, folga: 100 * KB };
        let corpo = vec![7; (kb * KB) as usize - POR_MENSAGEM];
        por(&bases.0, &bases.1, None, para, &[], &corpo, limites, agora, (DIA_MS * 30, DIA_MS * 7))
    }

    fn cheia(r: Result<u64, StoreError>) -> bool {
        match r {
            Ok(_) => false,
            Err(StoreError::QueueFull) => true,
            Err(e) => panic!("{e:?}"),
        }
    }

    #[test]
    fn o_limite_das_contas_novas_acaba_quando_fazem_7_dias() {
        let b = bases();
        let criada = 1_000 * DIA_MS + 12_345;
        let nova = conta(&b.1, 1, NewAccount::Created, criada);
        let outra = conta(&b.1, 2, NewAccount::No, 0);
        assert!(!cheia(enviar(&b, &outra, 90, criada)));
        assert!(!cheia(enviar(&b, &nova, 20, criada)), "a conta certa cabe");
        assert!(cheia(enviar(&b, &nova, 1, criada)));
        assert!(cheia(enviar(&b, &nova, 1, criada + 7 * DIA_MS - 1)));
        assert!(!cheia(enviar(&b, &nova, 1, criada + 7 * DIA_MS)));
        assert!(!cheia(enviar(&b, &nova, 500, criada + 7 * DIA_MS)));
    }

    #[test]
    fn a_idade_so_se_ve_quando_e_precisa() {
        let b = bases();
        let agora = 1_000 * DIA_MS;
        let (nova, outra) = (conta(&b.1, 1, NewAccount::Created, agora), conta(&b.1, 2, NewAccount::No, 0));
        // Assim, ir ver a idade da erro.
        b.1.execute_batch("ALTER TABLE conta RENAME COLUMN idade TO fora").unwrap();
        assert!(!cheia(enviar(&b, &nova, 60, agora)), "fila grande, mas com folga no total");
        assert!(!cheia(enviar(&b, &outra, 15, agora)));
        assert!(!cheia(enviar(&b, &outra, 5, agora)));
        esvaziar(&b.0, &nova).unwrap();
        let mais = conta(&b.1, 3, NewAccount::No, 0);
        assert!(!cheia(enviar(&b, &mais, 20, agora)));
        for n in 4..10 {
            assert!(!cheia(enviar(&b, &conta(&b.1, n, NewAccount::No, 0), 20, agora)), "sem folga, mas com a fila pequena");
        }
        assert!(matches!(enviar(&b, &nova, 21, agora), Err(StoreError::Base(_))));
    }
}
