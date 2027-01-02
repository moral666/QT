//! Armazenamento local ENCRIPTADO (SQLCipher) para:
//!   1. A identidade do proprio utilizador (chaves privadas de longo prazo)
//!   2. As sessoes de Double Ratchet com cada contacto (para a conversa
//!      continuar entre execucoes separadas do cliente)
//!
//! A cifra em repouso e feita pelo PROPRIO SQLCipher (a base de dados
//! inteira e cifrada com a passphrase fornecida a `open_database`) - nao
//! reinventamos cifra aqui, so orquestramos onde e como as chaves/sessoes
//! de `core/` sao guardadas.
//!
//! A chave vem de quem abre a base. Nas apps sao 32 bytes ao acaso, guardados com o
//! Android Keystore ou no Keychain do iPhone; na CLI e uma passphrase pedida no
//! terminal. Nunca esta no codigo nem em disco em claro (docs/protocol-spec.md, secao 5).

pub mod messages;
pub use rusqlite;
use rusqlite::Connection;
use qt_core::primitives::{DhKeyPair, SigningKeyPair};
use qt_core::ratchet::RatchetState;
use thiserror::Error;
#[cfg(feature = "pq")]
use zeroize::Zeroize;
use zeroize::Zeroizing;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("erro SQLCipher/SQLite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("identidade nao encontrada na base de dados - corre `save_identity` primeiro")]
    IdentityNotFound,
    #[error("dados de identidade corrompidos ou com tamanho invalido")]
    CorruptIdentity,
    #[error("sessao de ratchet guardada esta corrompida (falhou a desserializacao)")]
    CorruptRatchetState,
    #[error("chave de protecao do storage invalida (esperados 32 bytes) ")]
    InvalidStorageKey,
    #[error("base de dados nao abre com esta chave, ou esta corrompida")]
    CannotOpen,
    #[error("secure_delete nao ficou ativo nesta ligacao")]
    SecureDeleteNotActive,
    #[error("prekey inexistente ou ja utilizada")]
    PrekeyNotFoundOrUsed,
    #[error("dados guardados corrompidos ou com tamanho invalido")]
    CorruptData,
    #[cfg(feature = "pq")]
    #[error("chave PQ guardada esta corrompida")]
    CorruptPqKey,
}

/// A identidade completa de um utilizador, tal como persistida localmente.
/// Corresponde as chaves privadas geradas em `core/` no primeiro arranque.
pub struct StoredIdentity {
    pub identity: DhKeyPair,
    pub identity_signing: SigningKeyPair,
    pub signed_pre_key: DhKeyPair,
    pub one_time_pre_key: DhKeyPair,
}

/// Abre (ou cria) a base de dados cifrada em `path`, usando `passphrase`
/// como chave de cifra do SQLCipher, e garante que o schema existe.
///
/// `PRAGMA key` tem de ser a PRIMEIRA operacao na ligacao, antes de
/// qualquer outra query - e assim que o SQLCipher deriva a chave de cifra
/// da base de dados inteira a partir da passphrase.
pub fn open_database(path: &str, passphrase: &str) -> Result<Connection, StorageError> {
    let conn = Connection::open(path)?;

    // PRAGMA key precisa de escaping cuidadoso - usamos o parametro
    // preparado do proprio SQLCipher para evitar problemas de injecao de
    // aspas na passphrase.
    conn.pragma_update(None, "key", passphrase)?;
    init_connection(&conn)?;
    Ok(conn)
}

/// Abre (ou cria) a base de dados cifrada usando uma CHAVE BINARIA de 32
/// bytes (formato "raw key" do SQLCipher, sem KDF de passphrase). E esta a
/// funcao pensada para o Android: a chave de 32 bytes e gerada/protegida
/// pelo Android Keystore (ex.: segredo aleatorio cifrado com uma chave
/// AES-GCM do Keystore) e entregue aqui em memoria; nunca vai para logs,
/// ficheiros nem mensagens de erro.
pub fn open_database_with_key(path: &str, key: &[u8]) -> Result<Connection, StorageError> {
    if key.len() != 32 {
        return Err(StorageError::InvalidStorageKey);
    }
    let conn = Connection::open(path)?;
    let pragma = key_pragma(key);
    let r = conn.execute_batch(&pragma);
    drop(pragma); // zerado ao sair (Zeroizing)
    r.map_err(|_| StorageError::CannotOpen)?;
    // Qualquer erro aqui (chave errada, ficheiro corrompido) e mapeado para
    // um erro generico, que nunca contem material de chave.
    init_connection(&conn).map_err(|e| match e {
        StorageError::Sqlite(_) => StorageError::CannotOpen,
        other => other,
    })?;
    Ok(conn)
}

const KEY_PRAGMA_PREFIX: &str = "PRAGMA key = \"x'";
const KEY_PRAGMA_SUFFIX: &str = "'\";";
/// Tamanho exato do `PRAGMA key` com uma chave de 32 bytes em hexadecimal.
const KEY_PRAGMA_LEN: usize = KEY_PRAGMA_PREFIX.len() + 64 + KEY_PRAGMA_SUFFIX.len();

/// `PRAGMA key = "x'<hex>'";` numa so reserva de memoria, do tamanho exato, e zerada
/// ao sair. Antes reservava 72 bytes para 83: a string era copiada a meio e a copia
/// antiga (com ~28 bytes da chave em hex) ficava na memoria libertada. Tambem sem
/// `format!`, que criava uma string temporaria por byte da chave.
fn key_pragma(key: &[u8]) -> Zeroizing<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = Zeroizing::new(String::with_capacity(KEY_PRAGMA_LEN));
    s.push_str(KEY_PRAGMA_PREFIX);
    for b in key {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s.push_str(KEY_PRAGMA_SUFFIX);
    s
}

fn init_connection(conn: &Connection) -> Result<(), StorageError> {
    // secure_delete garante que paginas apagadas sao sobrescritas com
    // zeros, em vez de simplesmente marcadas como livres (relevante para
    // "mensagens que desaparecem" nao deixarem residuos recuperaveis).
    conn.pragma_update(None, "secure_delete", "ON")?;
    // Confirmar de facto (e nao assumir) que ficou ativo.
    let active: i64 = conn.query_row("PRAGMA secure_delete", [], |r| r.get(0))?;
    if active != 1 {
        return Err(StorageError::SecureDeleteNotActive);
    }

    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS identity (
            id INTEGER PRIMARY KEY CHECK (id = 0),
            identity_private BLOB NOT NULL,
            identity_signing_private BLOB NOT NULL,
            signed_pre_key_private BLOB NOT NULL,
            one_time_pre_key_private BLOB NOT NULL
        );
        CREATE TABLE IF NOT EXISTS sessions (
            contact_id TEXT PRIMARY KEY,
            ratchet_state BLOB NOT NULL,
            updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
        );
        CREATE TABLE IF NOT EXISTS one_time_prekeys (
            id INTEGER PRIMARY KEY,
            private BLOB NOT NULL,
            created_at INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS pq_prekeys (
            id INTEGER PRIMARY KEY,
            private BLOB NOT NULL,
            created_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
        );
        CREATE TABLE IF NOT EXISTS noise_static (
            id INTEGER PRIMARY KEY CHECK (id = 0),
            private BLOB NOT NULL
        );
        CREATE TABLE IF NOT EXISTS session_meta (
            contact_id TEXT PRIMARY KEY,
            peer_identity_public BLOB NOT NULL,
            protocol TEXT NOT NULL,
            last_recv_seq INTEGER NOT NULL DEFAULT 0,
            send_seq INTEGER NOT NULL DEFAULT 0
        );
        CREATE TABLE IF NOT EXISTS kv (
            k TEXT PRIMARY KEY,
            v BLOB NOT NULL
        );
        CREATE TABLE IF NOT EXISTS seen_envelopes (
            contact_id TEXT NOT NULL,
            envelope_id BLOB NOT NULL,
            seen_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
            had_header INTEGER NOT NULL DEFAULT 1,
            PRIMARY KEY (contact_id, envelope_id)
        );
        -- Envelopes de contactos APAGADOS: so um hash (sem o contact_id em claro),
        -- para que o relay nao consiga reentregar mensagens antigas e recriar a sessao.
        CREATE TABLE IF NOT EXISTS seen_tombstones (
            digest BLOB PRIMARY KEY
        );",
    )?;
    // 0.9.53: as fichas do video pelo relay (0006) acabaram (o video so vai pela ligacao direta).
    // A tabela e o estado delas (chaves `fichas:*` do kv) saem das bases das apps 0.9.37 a
    // 0.9.52. Com secure_delete ON as paginas sao sobrescritas. Numa base sem nada disto nao faz
    // nada (corre a cada abertura, como o resto do esquema).
    conn.execute_batch("DROP TABLE IF EXISTS fichas; DELETE FROM kv WHERE k LIKE 'fichas:%';")?;
    // Bases anteriores a 0.9.74: os registos que ja la estao ficam como "com cabecalho" (nunca saem).
    add_column(conn, "seen_envelopes", "had_header", "INTEGER NOT NULL DEFAULT 1")?;
    // Bases ate a 1.3.0: as one-time prekeys que ja la estao ficam sem hora (0) ate ao lote seguinte.
    add_column(conn, "one_time_prekeys", "created_at", "INTEGER NOT NULL DEFAULT 0")?;
    // Historico de mensagens e outbox (ver messages.rs): o texto passou a ser
    // guardado, SEMPRE dentro desta base cifrada e na mesma transacao que o
    // avanco do ratchet, para nunca se perder uma mensagem ja decifrada.
    conn.execute_batch(messages::SCHEMA)?;
    messages::migrate(conn)?;
    Ok(())
}

/// Junta uma coluna a uma tabela de uma base mais antiga. Se ja la estiver, nao faz nada.
fn add_column(conn: &Connection, table: &str, column: &str, kind: &str) -> Result<(), StorageError> {
    if !conn.prepare("SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2")?.exists([table, column])? {
        conn.execute_batch(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))?;
    }
    Ok(())
}

/// Guarda a identidade do utilizador (so pode existir uma - tabela com
/// `id = 0` fixo). Chamar uma unica vez, no primeiro arranque do cliente.
pub fn save_identity(conn: &Connection, identity: &StoredIdentity) -> Result<(), StorageError> {
    conn.execute(
        "INSERT OR REPLACE INTO identity
            (id, identity_private, identity_signing_private, signed_pre_key_private, one_time_pre_key_private)
         VALUES (0, ?1, ?2, ?3, ?4)",
        rusqlite::params![
            Zeroizing::new(identity.identity.private.to_bytes()).as_slice(),
            Zeroizing::new(identity.identity_signing.to_bytes()).as_slice(),
            Zeroizing::new(identity.signed_pre_key.private.to_bytes()).as_slice(),
            Zeroizing::new(identity.one_time_pre_key.private.to_bytes()).as_slice(),
        ],
    )?;
    Ok(())
}

pub fn load_identity(conn: &Connection) -> Result<StoredIdentity, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT identity_private, identity_signing_private, signed_pre_key_private, one_time_pre_key_private
         FROM identity WHERE id = 0",
    )?;

    let mut keys = stmt
        .query_row([], |row| Ok([secret_column(row, 0)?, secret_column(row, 1)?, secret_column(row, 2)?, secret_column(row, 3)?]))
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => StorageError::IdentityNotFound,
            other => StorageError::Sqlite(other),
        })?
        .into_iter()
        .map(|v| secret32(&v).ok_or(StorageError::CorruptIdentity));
    let mut next = || keys.next().unwrap_or(Err(StorageError::CorruptIdentity));

    Ok(StoredIdentity {
        identity: dh_from_array(&*next()?),
        identity_signing: SigningKeyPair::from_bytes(&*next()?),
        signed_pre_key: dh_from_array(&*next()?),
        one_time_pre_key: dh_from_array(&*next()?),
    })
}

/// Coluna com uma chave privada: a copia em memoria e limpa quando deixa de ser precisa.
fn secret_column(row: &rusqlite::Row, i: usize) -> rusqlite::Result<Zeroizing<Vec<u8>>> {
    row.get(i).map(Zeroizing::new)
}

fn secret32(bytes: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
    let mut out = Zeroizing::new([0u8; 32]);
    if bytes.len() != out.len() {
        return None;
    }
    out.copy_from_slice(bytes);
    Some(out)
}

fn dh_from_array(key: &[u8; 32]) -> DhKeyPair {
    let private = x25519_dalek::StaticSecret::from(*key);
    let public = x25519_dalek::PublicKey::from(&private);
    DhKeyPair { private, public }
}

/// Guarda (ou substitui) a sessao de Double Ratchet com um contacto.
/// Chamar depois de cada mensagem enviada/recebida, para o estado do
/// ratchet nunca ficar desatualizado em disco face ao que esta em memoria.
pub fn save_session(
    conn: &Connection,
    contact_id: &str,
    ratchet: &RatchetState,
) -> Result<(), StorageError> {
    conn.execute(
        "INSERT OR REPLACE INTO sessions (contact_id, ratchet_state, updated_at)
         VALUES (?1, ?2, strftime('%s','now'))",
        rusqlite::params![contact_id, ratchet.to_bytes().as_slice()],
    )?;
    Ok(())
}

pub fn load_session(conn: &Connection, contact_id: &str) -> Result<Option<RatchetState>, StorageError> {
    let mut stmt = conn.prepare("SELECT ratchet_state FROM sessions WHERE contact_id = ?1")?;
    let bytes = stmt
        .query_row([contact_id], |row| secret_column(row, 0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;

    match bytes {
        Some(b) => {
            let state = RatchetState::from_bytes(&b).ok_or(StorageError::CorruptRatchetState)?;
            Ok(Some(state))
        }
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------------
// Prekeys de uso unico
// ---------------------------------------------------------------------------

fn dh_from_private(bytes: &[u8]) -> Result<DhKeyPair, StorageError> {
    Ok(dh_from_array(&*secret32(bytes).ok_or(StorageError::CorruptData)?))
}

pub fn save_one_time_prekey(conn: &Connection, id: u32, key: &DhKeyPair) -> Result<(), StorageError> {
    conn.execute(
        "INSERT OR REPLACE INTO one_time_prekeys (id, private) VALUES (?1, ?2)",
        rusqlite::params![id, Zeroizing::new(key.private.to_bytes()).as_slice()],
    )?;
    Ok(())
}

/// Devolve a one-time prekey e APAGA-A (com secure_delete) numa unica
/// transacao: uma prekey so pode ser consumida uma vez. Uma segunda tentativa
/// (reutilizacao) devolve `PrekeyNotFoundOrUsed`.
pub fn take_one_time_prekey(conn: &mut Connection, id: u32) -> Result<DhKeyPair, StorageError> {
    let tx = conn.transaction()?;
    let bytes = tx
        .query_row("SELECT private FROM one_time_prekeys WHERE id = ?1", [id], |r| secret_column(r, 0))
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => StorageError::PrekeyNotFoundOrUsed,
            other => StorageError::Sqlite(other),
        })?;
    tx.execute("DELETE FROM one_time_prekeys WHERE id = ?1", [id])?;
    let kp = dh_from_private(&bytes)?;
    tx.commit()?;
    Ok(kp)
}

pub fn count_one_time_prekeys(conn: &Connection) -> Result<u32, StorageError> {
    Ok(conn.query_row("SELECT COUNT(*) FROM one_time_prekeys", [], |r| r.get::<_, u32>(0))?)
}

// ---------------------------------------------------------------------------
// Prekeys PQ (ML-KEM-768) - feature "pq"
// ---------------------------------------------------------------------------

#[cfg(feature = "pq")]
pub fn save_pq_prekey(
    conn: &Connection,
    id: u32,
    key: &qt_core::pqxdh::PqPreKeyPair,
) -> Result<(), StorageError> {
    let mut blob = key.to_bytes();
    let r = conn.execute(
        "INSERT OR REPLACE INTO pq_prekeys (id, private) VALUES (?1, ?2)",
        rusqlite::params![id, blob],
    );
    blob.zeroize();
    r?;
    Ok(())
}

#[cfg(feature = "pq")]
pub fn load_pq_prekey(
    conn: &Connection,
    id: u32,
) -> Result<Option<qt_core::pqxdh::PqPreKeyPair>, StorageError> {
    let blob: Option<Vec<u8>> = conn
        .query_row("SELECT private FROM pq_prekeys WHERE id = ?1", [id], |r| r.get(0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    match blob {
        None => Ok(None),
        Some(mut b) => {
            let r = qt_core::pqxdh::PqPreKeyPair::from_bytes(&b).map_err(|_| StorageError::CorruptPqKey);
            b.zeroize();
            r.map(Some)
        }
    }
}

#[cfg(feature = "pq")]
pub fn delete_pq_prekey(conn: &Connection, id: u32) -> Result<(), StorageError> {
    conn.execute("DELETE FROM pq_prekeys WHERE id = ?1", [id])?;
    Ok(())
}

/// Maior numero de prekey PQ guardado (0 se nao houver nenhuma).
#[cfg(feature = "pq")]
pub fn max_pq_prekey_id(conn: &Connection) -> Result<u32, StorageError> {
    Ok(conn.query_row("SELECT COALESCE(MAX(id), 0) FROM pq_prekeys", [], |r| r.get::<_, u32>(0))?)
}

/// Apaga as prekeys PQ criadas antes de `before_unix`, exceto `keep_id` (a atual).
#[cfg(feature = "pq")]
pub fn delete_pq_prekeys_before(conn: &Connection, before_unix: i64, keep_id: u32) -> Result<usize, StorageError> {
    Ok(conn.execute("DELETE FROM pq_prekeys WHERE created_at < ?1 AND id != ?2", rusqlite::params![before_unix, keep_id])?)
}

// ---------------------------------------------------------------------------
// Chave estatica Noise do cliente
// ---------------------------------------------------------------------------

pub fn save_noise_static(conn: &Connection, private: &[u8]) -> Result<(), StorageError> {
    if private.len() != 32 {
        return Err(StorageError::CorruptData);
    }
    conn.execute(
        "INSERT OR REPLACE INTO noise_static (id, private) VALUES (0, ?1)",
        [private],
    )?;
    Ok(())
}

pub fn load_noise_static(conn: &Connection) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
    let v = conn
        .query_row("SELECT private FROM noise_static WHERE id = 0", [], |r| secret_column(r, 0))
        .map(Some)
        .or_else(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    if let Some(ref b) = v {
        if b.len() != 32 {
            return Err(StorageError::CorruptData);
        }
    }
    Ok(v)
}

// ---------------------------------------------------------------------------
// Metadados de sessao e deduplicacao de envelopes (replay)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    pub contact_id: String,
    pub peer_identity_public: Vec<u8>,
    /// "x3dh" ou "pqxdh" - protocolo usado para estabelecer a sessao.
    pub protocol: String,
    pub last_recv_seq: u64,
    pub send_seq: u64,
}

pub fn save_session_meta(conn: &Connection, m: &SessionMeta) -> Result<(), StorageError> {
    if m.peer_identity_public.len() != 32 {
        return Err(StorageError::CorruptData);
    }
    conn.execute(
        "INSERT OR REPLACE INTO session_meta
            (contact_id, peer_identity_public, protocol, last_recv_seq, send_seq)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        rusqlite::params![
            m.contact_id,
            m.peer_identity_public,
            m.protocol,
            m.last_recv_seq as i64,
            m.send_seq as i64
        ],
    )?;
    Ok(())
}

pub fn load_session_meta(conn: &Connection, contact_id: &str) -> Result<Option<SessionMeta>, StorageError> {
    let row = conn.query_row(
        "SELECT peer_identity_public, protocol, last_recv_seq, send_seq
         FROM session_meta WHERE contact_id = ?1",
        [contact_id],
        |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?)),
    );
    match row {
        Ok((peer, protocol, rs, ss)) => {
            if peer.len() != 32 || rs < 0 || ss < 0 {
                return Err(StorageError::CorruptData);
            }
            Ok(Some(SessionMeta {
                contact_id: contact_id.to_string(),
                peer_identity_public: peer,
                protocol,
                last_recv_seq: rs as u64,
                send_seq: ss as u64,
            }))
        }
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Regista um envelope como visto. Devolve `true` se for NOVO e `false` se ja
/// tinha sido visto (duplicado/replay) - o chamador deve descartar duplicados
/// ANTES de os entregar ao Double Ratchet.
pub fn record_envelope(conn: &Connection, contact_id: &str, envelope_id: &[u8]) -> Result<bool, StorageError> {
    record_envelope_with(conn, contact_id, envelope_id, true)
}

/// Como `record_envelope`. `had_header`: a mensagem trazia cabecalho PQXDH (pode abrir sessao).
pub fn record_envelope_with(conn: &Connection, contact_id: &str, envelope_id: &[u8], had_header: bool) -> Result<bool, StorageError> {
    let n = conn.execute(
        "INSERT OR IGNORE INTO seen_envelopes (contact_id, envelope_id, had_header) VALUES (?1, ?2, ?3)",
        rusqlite::params![contact_id, envelope_id, had_header],
    )?;
    Ok(n == 1)
}

/// Apaga os registos mais antigos que `older_than_secs` de mensagens sem cabecalho PQXDH: repetir
/// uma dessas ja nao decifra (o ratchet nao volta atras). Os das mensagens com cabecalho ficam
/// sempre: sao a protecao contra repetir uma primeira mensagem.
pub fn prune_seen_envelopes(conn: &Connection, older_than_secs: i64) -> Result<usize, StorageError> {
    Ok(conn.execute(
        "DELETE FROM seen_envelopes WHERE had_header = 0 AND seen_at < strftime('%s','now') - ?1",
        [older_than_secs],
    )?)
}

pub fn delete_session(conn: &Connection, contact_id: &str) -> Result<(), StorageError> {
    conn.execute("DELETE FROM sessions WHERE contact_id = ?1", [contact_id])?;
    conn.execute("DELETE FROM session_meta WHERE contact_id = ?1", [contact_id])?;
    tombstone_seen_envelopes(conn, contact_id)?;
    Ok(())
}

fn tombstone_digest(contact_id: &str, envelope_id: &[u8]) -> Vec<u8> {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"QT-SEEN-TOMBSTONE-v1");
    h.update((contact_id.len() as u32).to_be_bytes());
    h.update(contact_id.as_bytes());
    h.update(envelope_id);
    h.finalize().to_vec()
}

/// Troca os registos anti-replay de um contacto por hashes anonimos e apaga-os.
/// O contacto deixa de aparecer em claro na base de dados, mas um envelope
/// antigo reentregue pelo relay continua a ser reconhecido como repetido.
pub fn tombstone_seen_envelopes(conn: &Connection, contact_id: &str) -> Result<(), StorageError> {
    let ids: Vec<Vec<u8>> = {
        // Sem sessao, uma mensagem sem cabecalho nao abre nada: nao precisa de ficar registada.
        let mut stmt = conn.prepare("SELECT envelope_id FROM seen_envelopes WHERE contact_id = ?1 AND had_header = 1")?;
        let rows = stmt.query_map([contact_id], |r| r.get::<_, Vec<u8>>(0))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    {
        let mut ins = conn.prepare("INSERT OR IGNORE INTO seen_tombstones (digest) VALUES (?1)")?;
        for id in &ids {
            ins.execute([tombstone_digest(contact_id, id)])?;
        }
    }
    conn.execute("DELETE FROM seen_envelopes WHERE contact_id = ?1", [contact_id])?;
    Ok(())
}

/// Apaga TODA a informacao sensivel (identidade, prekeys, sessoes, Noise).
/// Com secure_delete ON as paginas sao sobrescritas. Usar em "apagar conta".
pub fn wipe_all(conn: &Connection) -> Result<(), StorageError> {
    conn.execute_batch(
        "DELETE FROM identity; DELETE FROM sessions; DELETE FROM one_time_prekeys;
         DELETE FROM pq_prekeys; DELETE FROM noise_static; DELETE FROM session_meta;
         DELETE FROM seen_envelopes; DELETE FROM seen_tombstones; DELETE FROM kv;
         DELETE FROM messages; DELETE FROM outbox; DELETE FROM reactions; DELETE FROM groups; VACUUM;",
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Auxiliares: kv generico, leitura nao-destrutiva de prekeys, dedup read-only
// ---------------------------------------------------------------------------

pub fn kv_set(conn: &Connection, key: &str, value: &[u8]) -> Result<(), StorageError> {
    conn.execute("INSERT OR REPLACE INTO kv (k, v) VALUES (?1, ?2)", rusqlite::params![key, value])?;
    Ok(())
}

pub fn kv_get(conn: &Connection, key: &str) -> Result<Option<Vec<u8>>, StorageError> {
    match conn.query_row("SELECT v FROM kv WHERE k = ?1", [key], |r| r.get::<_, Vec<u8>>(0)) {
        Ok(v) => Ok(Some(v)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub fn kv_delete(conn: &Connection, key: &str) -> Result<(), StorageError> {
    conn.execute("DELETE FROM kv WHERE k = ?1", [key])?;
    Ok(())
}

/// Le uma one-time prekey SEM a consumir (usar `delete_one_time_prekey`
/// so depois de o handshake ter sido validado com sucesso).
pub fn load_one_time_prekey(conn: &Connection, id: u32) -> Result<DhKeyPair, StorageError> {
    let bytes = conn
        .query_row("SELECT private FROM one_time_prekeys WHERE id = ?1", [id], |r| secret_column(r, 0))
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => StorageError::PrekeyNotFoundOrUsed,
            other => StorageError::Sqlite(other),
        })?;
    dh_from_private(&bytes)
}

pub fn delete_one_time_prekey(conn: &Connection, id: u32) -> Result<(), StorageError> {
    conn.execute("DELETE FROM one_time_prekeys WHERE id = ?1", [id])?;
    Ok(())
}

/// Guarda uma one-time prekey do lote criado em `created_at` (segundos unix). `false`: ja havia uma
/// com este numero, que fica como estava.
pub fn add_one_time_prekey(conn: &Connection, id: u32, key: &DhKeyPair, created_at: u64) -> Result<bool, StorageError> {
    let added = conn.execute(
        "INSERT OR IGNORE INTO one_time_prekeys (id, private, created_at) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, Zeroizing::new(key.private.to_bytes()).as_slice(), created_at as i64],
    )?;
    Ok(added == 1)
}

/// As one-time prekeys por usar do lote criado em `created_at`, no maximo `limit`.
pub fn one_time_prekeys_of(conn: &Connection, created_at: u64, limit: u32) -> Result<Vec<(u32, DhKeyPair)>, StorageError> {
    let mut stmt = conn.prepare("SELECT id, private FROM one_time_prekeys WHERE created_at = ?1 LIMIT ?2")?;
    let rows = stmt.query_map(rusqlite::params![created_at as i64, limit], |r| Ok((r.get(0)?, secret_column(r, 1)?)))?;
    rows.map(|r| r.map_err(StorageError::from).and_then(|(id, private)| Ok((id, dh_from_private(&private)?)))).collect()
}

/// Apaga as one-time prekeys de lotes criados antes de `created_at` (ja nao estao no relay e o
/// prazo para uma primeira mensagem com elas passou).
pub fn delete_one_time_prekeys_before(conn: &Connection, created_at: u64) -> Result<usize, StorageError> {
    Ok(conn.execute("DELETE FROM one_time_prekeys WHERE created_at < ?1", [created_at as i64])?)
}

/// Bases ate a 1.3.0: da a hora do lote as prekeys que ainda nao a tem, a partir do numero `from`.
pub fn date_one_time_prekeys(conn: &Connection, from: u32, created_at: u64) -> Result<usize, StorageError> {
    Ok(conn.execute(
        "UPDATE one_time_prekeys SET created_at = ?2 WHERE created_at = 0 AND id >= ?1",
        rusqlite::params![from, created_at as i64],
    )?)
}

/// Consulta (sem registar) se um envelope ja foi processado.
pub fn is_envelope_seen(conn: &Connection, contact_id: &str, envelope_id: &[u8]) -> Result<bool, StorageError> {
    let n: i64 = conn.query_row(
        "SELECT COUNT(*) FROM seen_envelopes WHERE contact_id = ?1 AND envelope_id = ?2",
        rusqlite::params![contact_id, envelope_id],
        |r| r.get(0),
    )?;
    if n > 0 {
        return Ok(true);
    }
    let t: i64 = conn.query_row(
        "SELECT COUNT(*) FROM seen_tombstones WHERE digest = ?1",
        [tombstone_digest(contact_id, envelope_id)],
        |r| r.get(0),
    )?;
    Ok(t > 0)
}

pub fn identity_exists(conn: &Connection) -> Result<bool, StorageError> {
    let n: i64 = conn.query_row("SELECT COUNT(*) FROM identity WHERE id = 0", [], |r| r.get(0))?;
    Ok(n > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regressao (22/10/2026): o texto do `PRAGMA key` cabe na reserva inicial, por
    /// isso nunca e copiado (uma copia antiga ficaria com parte da chave na memoria
    /// libertada). Com a reserva antiga (72 bytes) a capacidade final passava a 144.
    #[test]
    fn pragma_da_chave_numa_so_reserva_e_com_o_texto_certo() {
        let key: Vec<u8> = (0u8..32).map(|i| i.wrapping_mul(37).wrapping_add(0xA5)).collect();
        let p = key_pragma(&key);
        assert_eq!(p.len(), KEY_PRAGMA_LEN);
        assert_eq!(p.capacity(), KEY_PRAGMA_LEN, "a string foi realocada");
        let hex: String = key.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(p.as_str(), format!("PRAGMA key = \"x'{hex}'\";"));
    }

    /// A chave em binario continua a abrir a mesma base de dados (e so ela).
    #[test]
    fn mesma_chave_reabre_e_outra_chave_nao() {
        let path = std::env::temp_dir().join(format!("qt_pragma_{}.sqlite", std::process::id()));
        let path = path.to_str().unwrap().to_string();
        let _ = std::fs::remove_file(&path);
        let k1 = [0x5a; 32];
        {
            let c = open_database_with_key(&path, &k1).unwrap();
            kv_set(&c, "x", b"y").unwrap();
        }
        let c = open_database_with_key(&path, &k1).unwrap();
        assert_eq!(kv_get(&c, "x").unwrap().as_deref(), Some(&b"y"[..]));
        drop(c);
        assert!(open_database_with_key(&path, &[0x5b; 32]).is_err());
        let _ = std::fs::remove_file(&path);
    }
}
