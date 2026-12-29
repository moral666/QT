//! Grupos ate 10 pessoas, com no maximo 3 administradores.
//!
//! DESENHO: envio a cada membro. Cada mensagem de grupo e cifrada uma vez para
//! cada membro, pelas sessoes 1 a 1 que ja existem (PQXDH + Double Ratchet +
//! Sealed Sender). O relay nao muda e nem sabe que existe um grupo: so ve
//! envelopes 1 a 1 como os outros. Com 10 pessoas, sao no maximo 9 envios.
//!
//! FORMATO (dentro do Double Ratchet, cabecalho v1 de `history.rs`):
//!   tipo 6 = mensagem de grupo: [16 group_id][mensagem v1 completa: texto, anexo ou reacao].
//!            No cabecalho de fora, onde as outras levam o id e a hora, vai a versao e um resumo
//!            da lista de membros de quem envia (`ListMark`); as apps ate a 1.1.x nao leem isso.
//!   tipo 7 = info do grupo:     [16 group_id][JSON: versao, nome, membros, origem], ou o pedido
//!            dela: [16 group_id][{"ask":1}] (as apps ate a 1.1.x ignoram o pedido)
//!   tipo 8 = saida do grupo:    [16 group_id]
//!
//! REGRAS
//!   * So um administrador muda o grupo (nome, membros, administradores), e cada
//!     mudanca sobe a versao: uma info mais antiga e ignorada, e uma que suba mais de
//!     `MAX_VERSION_JUMP` de uma vez tambem. Dois administradores que mudaram ao mesmo tempo
//!     ficam com a mesma versao e listas diferentes: vale a de menor resumo, em todos. Com a
//!     mesma lista, vale o nome que vier primeiro por ordem dos bytes.
//!   * Quem ve, numa mensagem, uma versao mais recente do que a sua pede a info aos
//!     administradores; um administrador que ve uma mais antiga manda a atual (`compare_lists`).
//!   * O id de um grupo novo sai da identidade de quem o criou (`Origin`). Quem aprendeu o grupo
//!     por outra pessoa e depois recebe uma info diferente do criador escolhe (`group_invites`).
//!     Os grupos sem origem (criados ate a 1.1.x) continuam como estavam.
//!   * Quem saiu so volta se aceitar (`group_invites`, `group_accept`).
//!   * Uma info de um grupo que ainda nao conheco so e aceite se vier de um
//!     administrador que a propria info nomeia e se eu estiver nos membros. Num
//!     grupo que ja conheco, tem de vir de quem ja era administrador.
//!   * Uma mensagem so e aceite de quem esta nos membros. Se chegar antes da info
//!     do grupo (os envelopes de pessoas diferentes nao chegam por ordem), fica
//!     guardada ate a info chegar (no maximo `MAX_PENDING` por telemovel e
//!     `MAX_PENDING_PER_SENDER` por remetente, e so `MAX_PENDING_STRANGERS` de quem nao e contacto
//!     nem membro dos meus grupos), durante `PENDING_MS`, ou `PENDING_INVITED_MS` se houver um
//!     convite desse grupo por responder.
//!   * Grupo criado por quem nao esta nos meus contactos: fica como convite. Quem me adicionou
//!     aparece como um convite normal, com o nome do grupo na conversa, e o grupo so entra
//!     depois de Aceitar (`apply_invites`). Com Recusar, sai tudo (`forget_invites`).
//!   * Quem nao e administrador sai com o tipo 8; os administradores que a
//!     recebem publicam logo uma versao nova sem essa pessoa.
//!   * Sem recibos de entregue/visto nos grupos (menos trafego); a mensagem passa
//!     a "Enviada" quando o relay confirmou o envelope de todos os membros.
//!
//! Conversa do grupo no historico: `contact_id` = "g:" + group_id (hex), e cada
//! mensagem recebida guarda quem a escreveu em `sender`.

use serde::{Deserialize, Serialize};

use crate::client::{bad, hex, parse_public_id, public_identity, unhex, QtClient, QtError};
use crate::history::{
    encode_attachment, encode_control, encode_text, is_blocked_in, new_id, now_ms, to_chat, with_reactions,
    ChatMessage, ReceiveResult, HDR, PAYLOAD_V1, T_ATTACHMENT, T_GROUP_INFO, T_GROUP_LEAVE, T_GROUP_MSG, T_REACTION,
    T_TEXT, UNSUPPORTED_TEXT,
};
use qt_storage as st;
use qt_storage::messages as hm;

pub const MAX_GROUP_MEMBERS: usize = 10;
pub const MAX_GROUP_ADMINS: usize = 3;
/// Nome maximo do grupo (bytes UTF-8).
pub const MAX_GROUP_NAME: usize = 100;
/// O nome de um grupo so pode mudar de 24 em 24 horas (a primeira mudanca e logo).
const GROUP_RENAME_COOLDOWN_MS: i64 = 24 * 60 * 60 * 1000;
/// Nome de um grupo criado sem nome.
pub const DEFAULT_GROUP_NAME: &str = "Grupo";
/// Mensagens de grupos ainda desconhecidos guardadas a espera da info.
const MAX_PENDING: usize = 300;
/// O mesmo, por remetente: um desconhecido nao ocupa o lugar das mensagens dos outros.
const MAX_PENDING_PER_SENDER: usize = 5;
/// Destas, as de quem nao e contacto nem membro dos meus grupos ativos.
const MAX_PENDING_STRANGERS: usize = 100;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Quanto tempo esperam, e quanto se houver um convite desse grupo por responder.
const PENDING_MS: i64 = 7 * DAY_MS;
const PENDING_INVITED_MS: i64 = 30 * DAY_MS;
/// Convites para grupos de quem nao esta nos contactos, por pessoa e no total.
const MAX_INVITES_PER_SENDER: i64 = 3;
const MAX_INVITES: i64 = 30;
/// Dos convites para voltar (`KV_BACK`), os de desconhecidos.
const MAX_BACK_STRANGERS: usize = 10;
/// Prefixo da conversa de um grupo no historico.
pub const GROUP_CONV_PREFIX: &str = "g:";
/// `gpend:<grupo>:<aleatorio>` = `[PENDING_DATED][8 hora ms BE][64 quem enviou, hex][mensagem v1]`.
/// Ate a 1.2.0 comecava em quem enviou, sem a hora (`date_pending`).
const KV_PENDING: &str = "gpend:";
const PENDING_DATED: u8 = 1;
const PENDING_HEAD: usize = 1 + 8 + 64;
/// `ginvite:<quem convidou>:<grupo>` = o JSON do grupo, a espera de Aceitar.
const KV_INVITE: &str = "ginvite:";
const KV_OUT: &str = "gout:";
const KV_COUNT: &str = "gcnt:";
/// `gback:<quem convida>:<grupo>` = o JSON do grupo, a espera de `group_accept`.
const KV_BACK: &str = "gback:";
/// `gleft:<grupo>`: sai deste grupo por minha vontade.
const KV_LEFT: &str = "gleft:";
/// `gproven:<grupo>`: a lista que tenho foi confirmada por quem criou o grupo.
const KV_PROVEN: &str = "gproven:";
/// Ultimo pedido da lista (`gask:<grupo>`) e ultima resposta a cada membro (`gtold:<grupo>:<membro>`).
const KV_ASKED: &str = "gask:";
const KV_TOLD: &str = "gtold:";
/// Pedir ou mandar a lista a mesma pessoa: no maximo uma vez neste tempo.
const LIST_SYNC_MS: i64 = 60 * 1000;
/// Uma info pode subir a versao no maximo isto de uma vez (cada mudanca sobe 1).
const MAX_VERSION_JUMP: u32 = 1000;
/// Maior versao aceite num grupo que ainda nao conheco.
const MAX_FIRST_VERSION: u32 = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredMember {
    pub pid: String,
    pub admin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredGroup {
    pub v: u32,
    pub name: String,
    /// Quando o nome mudou pela ultima vez (ms). 0: nunca mudou.
    #[serde(default, skip_serializing_if = "name_never_changed")]
    pub named_at: i64,
    pub members: Vec<StoredMember>,
    /// De onde sai o id do grupo. Falta nos grupos criados ate a 1.1.x.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Origin>,
}

/// Quem criou o grupo (identidade X25519, em hex) e um numero aleatorio: o id do grupo e um resumo
/// dos dois, por isso ninguem consegue dizer que criou um grupo que ja existe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Origin {
    pub by: String,
    pub nonce: String,
}

impl Origin {
    fn new(me: &str) -> Result<Origin, QtError> {
        Ok(Origin { by: me.to_string(), nonce: hex(&new_id()?) })
    }

    fn group_id(&self) -> Option<String> {
        let (by, nonce) = (unhex(&self.by)?, unhex(&self.nonce)?);
        if by.len() != 32 || nonce.len() != 16 {
            return None;
        }
        Some(hex(&digest16(&[b"QT-GROUP-ID-v2", &by, &nonce])))
    }
}

fn digest16(parts: &[&[u8]]) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    parts.iter().for_each(|p| h.update(p));
    let mut out = [0u8; 16];
    out.copy_from_slice(&h.finalize()[..16]);
    out
}

/// Versao e resumo da lista de membros, no cabecalho de cada mensagem de grupo:
/// `[4 versao BE][12 resumo]["QTGLIST1"]`, no lugar do id e da hora (que ai nao servem para nada).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ListMark {
    v: u32,
    digest: [u8; 12],
}

const LIST_MARK: &[u8; 8] = b"QTGLIST1";

impl ListMark {
    fn of(gid: &str, g: &StoredGroup) -> ListMark {
        let mut members: Vec<(String, bool)> = g.members.iter().map(|m| (m.pid.to_ascii_lowercase(), m.admin)).collect();
        members.sort();
        let list: Vec<u8> = members.iter().flat_map(|(pid, admin)| [pid.as_bytes(), &[0, *admin as u8]].concat()).collect();
        let d = digest16(&[b"QT-GROUP-LIST-v1", gid.as_bytes(), &g.v.to_be_bytes(), &list]);
        let mut digest = [0u8; 12];
        digest.copy_from_slice(&d[..12]);
        ListMark { v: g.v, digest }
    }

    /// `header`: os 24 bytes do id e da hora. `None`: quem enviou nao os usa para isto.
    pub(crate) fn read(header: &[u8]) -> Option<ListMark> {
        let (id, mark) = header.split_at_checked(16)?;
        if mark != LIST_MARK {
            return None;
        }
        Some(ListMark { v: u32::from_be_bytes(id[..4].try_into().ok()?), digest: id[4..].try_into().ok()? })
    }

    /// Escreve no cabecalho de uma mensagem ja codificada.
    fn write(&self, encoded: &mut [u8]) {
        encoded[2..6].copy_from_slice(&self.v.to_be_bytes());
        encoded[6..18].copy_from_slice(&self.digest);
        encoded[18..HDR].copy_from_slice(LIST_MARK);
    }
}

/// Pedido da lista atual (tipo 7). Nao tem os campos de uma info: as apps ate a 1.1.x ignoram-no.
#[derive(Serialize, Deserialize)]
struct ListRequest {
    ask: u32,
}

fn name_never_changed(at: &i64) -> bool {
    *at == 0
}

impl StoredGroup {
    /// Quanto falta para o nome poder mudar outra vez.
    fn rename_wait_ms(&self, now: i64) -> u64 {
        if self.named_at <= 0 {
            return 0;
        }
        (self.named_at + GROUP_RENAME_COOLDOWN_MS - now).clamp(0, GROUP_RENAME_COOLDOWN_MS) as u64
    }

    fn valid(&self) -> bool {
        let admins = self.members.iter().filter(|m| m.admin).count();
        if self.name.trim().is_empty() || self.name.len() > MAX_GROUP_NAME || self.name.contains(['\n', '\r']) {
            return false;
        }
        if self.members.is_empty() || self.members.len() > MAX_GROUP_MEMBERS || admins == 0 || admins > MAX_GROUP_ADMINS {
            return false;
        }
        let mut seen = std::collections::HashSet::new();
        self.members.iter().all(|m| member_cid(&m.pid).is_some_and(|c| seen.insert(c)))
    }

    fn has(&self, cid: &str) -> bool {
        self.members.iter().any(|m| member_cid(&m.pid).as_deref() == Some(cid))
    }

    fn is_admin(&self, cid: &str) -> bool {
        self.members.iter().any(|m| m.admin && member_cid(&m.pid).as_deref() == Some(cid))
    }

    fn without(&self, cid: &str) -> StoredGroup {
        StoredGroup {
            v: self.v,
            name: self.name.clone(),
            named_at: self.named_at,
            members: self.members.iter().filter(|m| member_cid(&m.pid).as_deref() != Some(cid)).cloned().collect(),
            origin: self.origin.clone(),
        }
    }

    /// A versao seguinte. `None`: ja nao ha mais (uma lista antiga com um numero absurdo).
    fn next_version(&self) -> Option<u32> {
        self.v.checked_add(1)
    }

    /// Esta info pode substituir a que tenho (`old`)?
    fn replaces(&self, gid: &str, old: &StoredGroup) -> bool {
        if self.v == old.v {
            let (new, old_mark) = (ListMark::of(gid, self).digest, ListMark::of(gid, old).digest);
            // A mesma lista e so o nome mudou: o resumo nao o cobre (as apps ate a 1.2.0 pediam a
            // lista sem parar), por isso desempata-se aqui.
            return new < old_mark || (new == old_mark && self.name < old.name);
        }
        self.v > old.v && self.v - old.v <= MAX_VERSION_JUMP
    }

    /// `from` provou que criou este grupo?
    fn created_by(&self, gid: &str, from: &str) -> bool {
        self.origin.as_ref().is_some_and(|o| o.by == from && o.group_id().as_deref() == Some(gid))
    }

    /// Sem administradores (o ultimo saiu): o primeiro membro passa a administrador.
    fn ensure_admin(&mut self) {
        if !self.members.is_empty() && !self.members.iter().any(|m| m.admin) {
            self.members[0].admin = true;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GroupMember {
    pub public_id: String,
    pub contact_id: String,
    pub admin: bool,
    /// Sou eu.
    pub me: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GroupInfo {
    pub group_id: String,
    /// Id da conversa no historico ("g:" + group_id): usar em `messages_page`, etc.
    pub conversation_id: String,
    pub name: String,
    pub members: Vec<GroupMember>,
    pub i_am_admin: bool,
    /// false: sai do grupo ou fui removido (o historico fica ate ser apagado).
    pub active: bool,
    pub version: u32,
    /// Quanto falta para o nome poder mudar outra vez (0: pode mudar ja).
    pub rename_wait_ms: u64,
}

/// Um grupo a espera de que eu aceite (`group_accept`) ou recuse (`group_decline`): sai dele e
/// voltaram a pôr-me, ou quem o criou mandou uma lista diferente da que recebi de outra pessoa.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct GroupInvite {
    pub group_id: String,
    /// Quem me quer no grupo.
    pub from_contact: String,
    pub name: String,
    pub members: Vec<GroupMember>,
    /// Ja estou num grupo com este id: aceitar troca a lista de membros pela deste convite.
    pub replaces_current: bool,
    /// Sai deste grupo: quem convida era administrador na lista que eu tinha? `None`: nao se sabe
    /// (apaguei o grupo, ou nao sai dele).
    pub from_was_admin: Option<bool>,
}

/// Para criar ou mudar um grupo: um membro e se e administrador.
#[derive(Debug, Clone, uniffi::Record)]
pub struct GroupMemberInput {
    pub public_id: String,
    pub admin: bool,
}

/// Qualquer nome serve: vazio passa a "Grupo", mudancas de linha a espacos e um
/// nome comprido e cortado (sem partir letras) em vez de recusado.
pub(crate) fn clean_name(name: &str) -> String {
    let one_line: String = name.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }).collect();
    let t = one_line.trim();
    if t.is_empty() {
        return DEFAULT_GROUP_NAME.to_string();
    }
    let mut end = t.len().min(MAX_GROUP_NAME);
    while !t.is_char_boundary(end) {
        end -= 1;
    }
    t[..end].trim_end().to_string()
}

pub(crate) fn member_cid(pid: &str) -> Option<String> {
    parse_public_id(pid).ok().map(|(id, _)| hex(&id))
}

fn conv_of(gid: &str) -> String {
    format!("{GROUP_CONV_PREFIX}{gid}")
}

fn gid_from_conv(conv: &str) -> Option<&str> {
    conv.strip_prefix(GROUP_CONV_PREFIX)
}

/// E a conversa de um grupo ("g:...")?
pub(crate) fn is_group_conv(conv: &str) -> bool {
    conv.starts_with(GROUP_CONV_PREFIX)
}

/// Pode-se escrever nesta conversa? Um contacto valido, ou um grupo de que ainda faco parte.
pub(crate) fn check_conversation(c: &st::rusqlite::Connection, conv: &str) -> Result<(), QtError> {
    match gid_from_conv(conv) {
        Some(gid) => match load(c, gid)? {
            Some((_, true)) => Ok(()),
            _ => Err(bad("group_inactive")),
        },
        None => crate::client::contact_to_identity(conv).map(|_| ()),
    }
}

fn gid_hex(b: &[u8]) -> Option<String> {
    (b.len() >= 16).then(|| hex(&b[..16]))
}

fn parse_gid(group_id: &str) -> Result<Vec<u8>, QtError> {
    match unhex(group_id) {
        Some(b) if b.len() == 16 => Ok(b),
        _ => Err(bad("group_id")),
    }
}

pub(crate) fn my_identity(c: &st::rusqlite::Connection) -> Result<(String, String), QtError> {
    let p = public_identity(&st::load_identity(c)?);
    Ok((hex(&p.identity_public), p.public_id))
}

fn load(c: &st::rusqlite::Connection, gid: &str) -> Result<Option<(StoredGroup, bool)>, QtError> {
    Ok(match hm::group_get(c, gid)? {
        Some((json, active)) => serde_json::from_str(&json).ok().map(|g| (g, active)),
        None => None,
    })
}

fn save(c: &st::rusqlite::Connection, gid: &str, g: &StoredGroup, active: bool) -> Result<(), QtError> {
    let json = serde_json::to_string(g).map_err(|_| QtError::Storage)?;
    hm::group_put(c, gid, &json, active)?;
    Ok(())
}

fn to_info(gid: &str, g: &StoredGroup, active: bool, me: &str) -> GroupInfo {
    GroupInfo {
        group_id: gid.to_string(),
        conversation_id: conv_of(gid),
        name: g.name.clone(),
        members: to_members(g, me),
        i_am_admin: active && g.is_admin(me),
        active,
        version: g.v,
        rename_wait_ms: g.rename_wait_ms(now_ms()),
    }
}

fn to_members(g: &StoredGroup, me: &str) -> Vec<GroupMember> {
    g.members
        .iter()
        .filter_map(|m| {
            let cid = member_cid(&m.pid)?;
            Some(GroupMember { public_id: m.pid.clone(), me: cid == me, contact_id: cid, admin: m.admin })
        })
        .collect()
}

/// Corpo do tipo 7 com a lista atual.
fn info_body(gid: &str, g: &StoredGroup) -> Result<Vec<u8>, QtError> {
    let mut body = parse_gid(gid)?;
    body.extend_from_slice(&serde_json::to_vec(g).map_err(|_| QtError::Storage)?);
    Ok(body)
}

/// Cifra `kind`+`body` para cada destinatario (Public IDs) e poe na outbox.
/// Salta-se a mim, os bloqueados e quem ainda nao tem sessao (devolvidos em
/// `missing`: a app tem de abrir as sessoes antes de enviar). Com `msg_id`, conta
/// os envios para marcar a mensagem como "Enviada" quando o relay confirmar todos.
fn fanout(
    client: &QtClient,
    c: &st::rusqlite::Connection,
    recipients: &[String],
    kind: u8,
    body: &[u8],
    msg_id: Option<&[u8]>,
) -> Result<Vec<String>, QtError> {
    let (me, _) = my_identity(c)?;
    let mut missing = Vec::new();
    let mut sent = 0u32;
    let mut done = std::collections::HashSet::new();
    // Guardado por envelope ate o relay o confirmar: [1 tipo][1 tem msg_id][16 msg_id?][corpo].
    // Se a sessao com esse membro for substituida antes do envio, volta a ser cifrado
    // com a sessao nova (`requeue_outbox_of`) em vez de se perder.
    let mut pending = vec![kind, msg_id.is_some() as u8];
    if let Some(mid) = msg_id {
        pending.extend_from_slice(mid);
    }
    pending.extend_from_slice(body);
    for pid in recipients {
        let Some(cid) = member_cid(pid) else { continue };
        if cid == me || !done.insert(cid.clone()) || is_blocked_in(c, &cid)? {
            continue;
        }
        if st::load_session(c, &cid)?.is_none() {
            missing.push(crate::peer_ids::preferred(c, pid)?);
            continue;
        }
        put_envelope(client, c, &cid, &pending)?;
        sent += 1;
    }
    if let Some(mid) = msg_id {
        if sent == 0 {
            hm::mark_sent(c, mid)?;
        } else {
            st::kv_set(c, &format!("{KV_COUNT}{}", hex(mid)), &sent.to_be_bytes())?;
        }
    }
    Ok(missing)
}

/// Cifra um envelope de grupo guardado (`pending`, ver `fanout`) para `cid` e poe-no na outbox.
fn put_envelope(client: &QtClient, c: &st::rusqlite::Connection, cid: &str, pending: &[u8]) -> Result<(), QtError> {
    let (kind, body) = split_pending(pending).ok_or(QtError::Storage)?;
    // Sem convite ("Quer falar contigo"): estar no mesmo grupo nao e pedir conversa
    // a dois. O convite segue com a primeira mensagem a dois, se houver.
    let mut encoded = encode_control(kind, body)?;
    if let (T_GROUP_MSG, Some(gid)) = (kind, gid_hex(body)) {
        if let Some((g, _)) = load(c, &gid)? {
            ListMark::of(&gid, &g).write(&mut encoded);
        }
    }
    let blob = client.seal_with(c, cid, &encoded)?;
    let out = new_id()?;
    hm::outbox_put(c, &out, cid, hm::OUTBOX_GROUP, &blob)?;
    st::kv_set(c, &format!("{KV_OUT}{}", hex(&out)), pending)?;
    Ok(())
}

/// (tipo, corpo) de um envelope guardado.
fn split_pending(p: &[u8]) -> Option<(u8, &[u8])> {
    match p {
        [kind, 0, body @ ..] => Some((*kind, body)),
        [kind, 1, rest @ ..] if rest.len() >= 16 => Some((*kind, &rest[16..])),
        _ => None,
    }
}

/// msg_id da mensagem de grupo deste envelope guardado (None nas reacoes e infos).
fn pending_msg_id(p: &[u8]) -> Option<&[u8]> {
    match p {
        [_, 1, rest @ ..] if rest.len() >= 16 => Some(&rest[..16]),
        _ => None,
    }
}

/// Envelope de grupo que nao e uma mensagem (reacao, info, saida): vai `silent`,
/// sem campainha a uma app fechada.
pub(crate) fn is_silent_envelope(c: &st::rusqlite::Connection, outbox_id: &[u8]) -> Result<bool, QtError> {
    let pending = st::kv_get(c, &format!("{KV_OUT}{}", hex(outbox_id)))?;
    Ok(pending.as_deref().is_some_and(|p| pending_msg_id(p).is_none()))
}

/// O relay confirmou um envelope de grupo (`outbox_sent`).
pub(crate) fn on_outbox_sent(c: &st::rusqlite::Connection, outbox_id: &[u8]) -> Result<(), QtError> {
    let key = format!("{KV_OUT}{}", hex(outbox_id));
    let Some(pending) = st::kv_get(c, &key)? else { return Ok(()) };
    st::kv_delete(c, &key)?;
    let Some(mid) = pending_msg_id(&pending).map(|m| m.to_vec()) else { return Ok(()) };
    let ckey = format!("{KV_COUNT}{}", hex(&mid));
    let left = st::kv_get(c, &ckey)?
        .and_then(|v| <[u8; 4]>::try_from(v.as_slice()).ok())
        .map(u32::from_be_bytes)
        .unwrap_or(1)
        .saturating_sub(1);
    if left == 0 {
        st::kv_delete(c, &ckey)?;
        hm::mark_sent(c, &mid)?;
    } else {
        st::kv_set(c, &ckey, &left.to_be_bytes())?;
    }
    Ok(())
}

/// A sessao com `contact_id` foi substituida (a nova ja esta guardada) e a outbox
/// dele foi cifrada com a antiga: os envelopes de grupo que la estavam voltam a
/// ser cifrados com a sessao nova, pela mesma ordem. Chamar ANTES de apagar a outbox.
pub(crate) fn requeue_outbox_of(client: &QtClient, c: &st::rusqlite::Connection, contact_id: &str) -> Result<(), QtError> {
    let old: Vec<Vec<u8>> = hm::outbox_all(c)?
        .into_iter()
        .filter(|e| e.contact_id == contact_id && e.kind == hm::OUTBOX_GROUP)
        .map(|e| e.outbox_id)
        .collect();
    for id in old {
        let key = format!("{KV_OUT}{}", hex(&id));
        let pending = st::kv_get(c, &key)?;
        st::kv_delete(c, &key)?;
        hm::outbox_take(c, &id)?;
        if let Some(p) = pending {
            put_envelope(client, c, contact_id, &p)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ receber

/// Tipo 6: mensagem de um membro para o grupo.
pub(crate) fn on_group_msg(
    client: &QtClient,
    c: &st::rusqlite::Connection,
    from: &str,
    list: Option<ListMark>,
    body: &[u8],
) -> Result<ReceiveResult, QtError> {
    let Some(gid) = gid_hex(body) else { return Ok(no_change(from)) };
    match load(c, &gid)? {
        // A info do grupo ainda nao chegou: guarda ate chegar.
        None => keep_pending(c, &gid, from, &body[16..]),
        // Sai, mas ha um convite para voltar: guarda ate eu decidir.
        Some((_, false)) if !invites_to(c, KV_BACK, &gid)?.is_empty() => keep_pending(c, &gid, from, &body[16..]),
        Some((_, false)) => Ok(no_change(from)),
        Some((g, true)) => {
            compare_lists(client, c, &gid, &g, from, list)?;
            if !g.has(from) {
                // Entrou numa versao que ainda nao tenho: a mensagem espera por ela.
                return match list {
                    Some(l) if l.v > g.v && l.v - g.v <= MAX_VERSION_JUMP => keep_pending(c, &gid, from, &body[16..]),
                    _ => Ok(no_change(from)),
                };
            }
            apply_member_msg(c, &gid, from, &body[16..])
        }
    }
}

/// Uma mensagem guardada a espera da info do grupo (`KV_PENDING`), sem o conteudo.
struct Pending {
    at: i64,
    from: String,
}

impl Pending {
    fn read(v: &[u8]) -> Option<Pending> {
        let head = v.get(..PENDING_HEAD).filter(|h| h[0] == PENDING_DATED)?;
        let at = i64::from_be_bytes(head[1..9].try_into().ok()?);
        Some(Pending { at, from: std::str::from_utf8(&head[9..]).ok()?.to_string() })
    }

    fn write(at: i64, from: &str, inner: &[u8]) -> Vec<u8> {
        [&[PENDING_DATED][..], &at.to_be_bytes(), from.as_bytes(), inner].concat()
    }
}

/// As que estao guardadas: (chave, grupo, dados), da mais antiga para a mais recente.
fn all_pending(c: &st::rusqlite::Connection) -> Result<Vec<(String, String, Pending)>, QtError> {
    let mut stmt = c.prepare("SELECT k, substr(v, 1, ?2) FROM kv WHERE k LIKE ?1")?;
    let rows = stmt.query_map(st::rusqlite::params![format!("{KV_PENDING}%"), PENDING_HEAD as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?))
    })?;
    let mut out = Vec::new();
    for (k, v) in rows.collect::<Result<Vec<_>, _>>()? {
        let gid = k[KV_PENDING.len()..].split(':').next().unwrap_or_default().to_string();
        if let Some(p) = Pending::read(&v) {
            out.push((k, gid, p));
        }
    }
    out.sort_by_key(|(_, _, p)| p.at);
    Ok(out)
}

/// Apaga as que ja passaram do prazo. Correr antes de tirar um convite: o prazo depende dele.
fn drop_expired(c: &st::rusqlite::Connection, now: i64) -> Result<(), QtError> {
    let mut invited = std::collections::HashSet::new();
    for prefix in [KV_INVITE, KV_BACK] {
        invited.extend(invites(c, prefix)?.into_iter().map(|(_, _, gid)| gid));
    }
    for (k, gid, p) in all_pending(c)? {
        let keep = if invited.contains(&gid) { PENDING_INVITED_MS } else { PENDING_MS };
        if now - p.at > keep {
            st::kv_delete(c, &k)?;
        }
    }
    Ok(())
}

/// Ao abrir a base: as guardadas ate a 1.2.0 nao tem data e contam a partir de agora. Depois saem
/// as que passaram do prazo.
pub(crate) fn date_pending(c: &st::rusqlite::Connection) -> Result<(), QtError> {
    let tx = c.unchecked_transaction()?;
    let now = now_ms();
    let undated: Vec<(String, Vec<u8>)> = {
        let mut stmt = tx.prepare("SELECT k, v FROM kv WHERE k LIKE ?1 AND substr(v, 1, 1) <> ?2")?;
        let rows = stmt.query_map(st::rusqlite::params![format!("{KV_PENDING}%"), [PENDING_DATED]], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    for (k, v) in undated {
        match v.split_at_checked(64).and_then(|(from, inner)| Some((std::str::from_utf8(from).ok()?, inner))) {
            Some((from, inner)) => st::kv_set(&tx, &k, &Pending::write(now, from, inner))?,
            None => st::kv_delete(&tx, &k)?,
        }
    }
    drop_expired(&tx, now)?;
    Ok(tx.commit()?)
}

/// Contacto, ou membro de um grupo meu ativo.
fn known_person(c: &st::rusqlite::Connection, cid: &str) -> Result<bool, QtError> {
    Ok(crate::call::is_contact(c, cid)? || is_member_of_active(c, cid)?)
}

fn keep_pending(c: &st::rusqlite::Connection, gid: &str, from: &str, inner: &[u8]) -> Result<ReceiveResult, QtError> {
    let now = now_ms();
    drop_expired(c, now)?;
    let all = all_pending(c)?;
    let mut known = std::collections::HashMap::new();
    let mut strangers = Vec::new();
    let mut mine = 0;
    for (k, _, p) in &all {
        mine += (p.from == from) as usize;
        let is_known = match known.get(&p.from) {
            Some(x) => *x,
            None => {
                let x = known_person(c, &p.from)?;
                known.insert(p.from.clone(), x);
                x
            }
        };
        if !is_known {
            strangers.push(k);
        }
    }
    if mine >= MAX_PENDING_PER_SENDER {
        return Ok(no_change(from));
    }
    if !known_person(c, from)? {
        if strangers.len() >= MAX_PENDING_STRANGERS || all.len() >= MAX_PENDING {
            return Ok(no_change(from));
        }
    } else if all.len() >= MAX_PENDING {
        // Cheio. Os desconhecidos podem estar a mais (de antes da 1.3.0, ou deixaram de ser
        // contactos): sai o mais antigo deles.
        match strangers.first().filter(|_| strangers.len() > MAX_PENDING_STRANGERS) {
            Some(oldest) => st::kv_delete(c, oldest)?,
            None => return Ok(no_change(from)),
        }
    }
    st::kv_set(c, &format!("{KV_PENDING}{gid}:{}", hex(&new_id()?)), &Pending::write(now, from, inner))?;
    Ok(no_change(from))
}

/// A lista de quem enviou e a minha sao iguais? Se nao, quem esta atrasado fica a saber.
fn compare_lists(
    client: &QtClient,
    c: &st::rusqlite::Connection,
    gid: &str,
    g: &StoredGroup,
    from: &str,
    theirs: Option<ListMark>,
) -> Result<(), QtError> {
    let Some(theirs) = theirs else { return Ok(()) };
    let mine = ListMark::of(gid, g);
    if theirs == mine {
        return Ok(());
    }
    if theirs.v >= mine.v {
        if theirs.v - mine.v <= MAX_VERSION_JUMP {
            ask_admins(client, c, gid, g)?;
        }
        if theirs.v > mine.v {
            return Ok(());
        }
    }
    tell_member(client, c, gid, g, from)
}

/// Passou `LIST_SYNC_MS` desde a ultima vez? Se sim, fica marcada esta.
fn sync_due(c: &st::rusqlite::Connection, key: &str) -> Result<bool, QtError> {
    let now = now_ms();
    let last = st::kv_get(c, key)?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes);
    if last.is_some_and(|t| (0..LIST_SYNC_MS).contains(&(now - t))) {
        return Ok(false);
    }
    st::kv_set(c, key, &now.to_be_bytes())?;
    Ok(true)
}

/// Pede a lista atual aos administradores que conheco (so deles se aceita uma).
fn ask_admins(client: &QtClient, c: &st::rusqlite::Connection, gid: &str, g: &StoredGroup) -> Result<(), QtError> {
    if !sync_due(c, &format!("{KV_ASKED}{gid}"))? {
        return Ok(());
    }
    let admins: Vec<String> = g.members.iter().filter(|m| m.admin).map(|m| m.pid.clone()).collect();
    ask_list(client, c, gid, &admins)
}

fn ask_list(client: &QtClient, c: &st::rusqlite::Connection, gid: &str, who: &[String]) -> Result<(), QtError> {
    let mut body = parse_gid(gid)?;
    body.extend_from_slice(&serde_json::to_vec(&ListRequest { ask: 1 }).map_err(|_| QtError::Storage)?);
    fanout(client, c, who, T_GROUP_INFO, &body, None)?;
    Ok(())
}

/// Sou administrador e `cid` e membro: recebe a lista atual.
fn tell_member(client: &QtClient, c: &st::rusqlite::Connection, gid: &str, g: &StoredGroup, cid: &str) -> Result<(), QtError> {
    let (me, _) = my_identity(c)?;
    let Some(m) = g.members.iter().find(|m| member_cid(&m.pid).as_deref() == Some(cid)) else { return Ok(()) };
    if g.is_admin(&me) && sync_due(c, &format!("{KV_TOLD}{gid}:{cid}"))? {
        fanout(client, c, std::slice::from_ref(&m.pid), T_GROUP_INFO, &info_body(gid, g)?, None)?;
    }
    Ok(())
}

fn no_change(contact_id: &str) -> ReceiveResult {
    ReceiveResult::NoChange { contact_id: contact_id.to_string() }
}

/// Guarda no historico do grupo a mensagem (texto ou anexo) ou a reacao de `from`.
fn apply_member_msg(c: &st::rusqlite::Connection, gid: &str, from: &str, inner: &[u8]) -> Result<ReceiveResult, QtError> {
    let conv = conv_of(gid);
    if inner.len() < HDR || inner[0] != PAYLOAD_V1 {
        return Ok(no_change(&conv));
    }
    let id = &member_msg_id(c, &conv, from, &inner[2..18])?[..];
    let sent_at = i64::from_be_bytes(inner[18..26].try_into().map_err(|_| QtError::InvalidEnvelope)?);
    let now = now_ms();
    let stored = match inner[1] {
        T_TEXT => match std::str::from_utf8(&inner[HDR..]) {
            Ok(text) if !text.trim().is_empty() => {
                hm::insert_message_from(c, id, &conv, false, hm::KIND_TEXT, text, sent_at, now, hm::ST_RECEIVED, from)?
            }
            _ => return Ok(no_change(&conv)),
        },
        T_REACTION => {
            let b = &inner[HDR..];
            if b.len() < 16 || b.len() > 16 + 32 {
                return Ok(no_change(&conv));
            }
            let Ok(emoji) = std::str::from_utf8(&b[16..]) else { return Ok(no_change(&conv)) };
            if emoji.contains(['\n', '\r']) || hm::get_message(c, &conv, &b[..16])?.is_none() {
                return Ok(no_change(&conv));
            }
            hm::set_reaction(c, &conv, &b[..16], from, emoji)?;
            return Ok(ReceiveResult::Updated { contact_id: conv });
        }
        // Imagens, voz e ficheiros: so a chave e o id no relay; a app descarrega depois.
        T_ATTACHMENT => match crate::attachments::decode_wire(&inner[HDR..]) {
            Some(meta) => {
                let body = crate::attachments::received_body(&meta)?;
                hm::insert_message_from(c, id, &conv, false, hm::KIND_ATTACHMENT, &body, sent_at, now, hm::ST_RECEIVED, from)?
            }
            None => hm::insert_message_from(c, id, &conv, false, hm::KIND_TEXT, UNSUPPORTED_TEXT, sent_at, now, hm::ST_RECEIVED, from)?,
        },
        _ => hm::insert_message_from(c, id, &conv, false, hm::KIND_TEXT, UNSUPPORTED_TEXT, sent_at, now, hm::ST_RECEIVED, from)?,
    };
    Ok(match stored {
        Some(_) => match hm::get_message(c, &conv, id)? {
            Some(m) => ReceiveResult::NewMessage { message: to_chat(&m) },
            None => no_change(&conv),
        },
        None => no_change(&conv),
    })
}

/// Id com que a mensagem fica guardada: o que ela traz, ou, se ja ha neste grupo uma mensagem de
/// OUTRA pessoa com esse id, um que sai do autor e do id (assim nenhuma tapa a outra, e uma
/// repeticao continua a ser reconhecida).
fn member_msg_id(c: &st::rusqlite::Connection, conv: &str, from: &str, id: &[u8]) -> Result<Vec<u8>, QtError> {
    Ok(match hm::get_message(c, conv, id)? {
        Some(m) if m.outgoing || m.sender != from => digest16(&[b"QT-GROUP-MSG-ID-v1", from.as_bytes(), id]).to_vec(),
        _ => id.to_vec(),
    })
}

/// Tipo 7: um administrador criou ou mudou o grupo, ou um membro pede a lista atual.
pub(crate) fn on_group_info(client: &QtClient, c: &st::rusqlite::Connection, from: &str, body: &[u8]) -> Result<ReceiveResult, QtError> {
    let Some(gid) = gid_hex(body) else { return Ok(no_change(from)) };
    if serde_json::from_slice::<ListRequest>(&body[16..]).is_ok() {
        if let Some((g, true)) = load(c, &gid)? {
            tell_member(client, c, &gid, &g, from)?;
        }
        return Ok(no_change(from));
    }
    let Ok(g) = serde_json::from_slice::<StoredGroup>(&body[16..]) else { return Ok(no_change(from)) };
    drop_expired(c, now_ms())?;
    apply_info(client, c, from, &gid, g)
}

fn apply_info(client: &QtClient, c: &st::rusqlite::Connection, from: &str, gid: &str, mut g: StoredGroup) -> Result<ReceiveResult, QtError> {
    if !g.valid() || g.origin.as_ref().is_some_and(|o| o.group_id().as_deref() != Some(gid)) {
        return Ok(no_change(from));
    }
    let (me, _) = my_identity(c)?;
    let known = load(c, gid)?;
    // Alguem que e administrador na propria lista e me tem nela: chega para me convidar.
    let invites_me = g.is_admin(from) && g.has(&me);
    let left = st::kv_get(c, &format!("{KV_LEFT}{gid}"))?.is_some()
        // Ate a 1.1.x nao ficava marcado: quem saia sem ser administrador continuava na lista.
        || known.as_ref().is_some_and(|(old, active)| !active && old.has(&me));
    let Some((old, _)) = known else {
        if !invites_me || g.v > MAX_FIRST_VERSION {
            return Ok(no_change(from));
        }
        if left {
            return hold_return(c, from, gid, &g);
        }
        if !crate::call::is_contact(c, from)? {
            return hold_invite(c, from, gid, &g);
        }
        join(client, c, from, gid, &g)?;
        return Ok(ReceiveResult::Updated { contact_id: conv_of(gid) });
    };
    if left {
        return if invites_me && g.v > old.v && g.v - old.v <= MAX_FIRST_VERSION { hold_return(c, from, gid, &g) } else { Ok(no_change(from)) };
    }
    let by_creator = g.created_by(gid, from);
    let proven = st::kv_get(c, &format!("{KV_PROVEN}{gid}"))?.is_some();
    // So um administrador atual muda o grupo, e so para uma versao mais recente.
    // (Pode ser uma versao sem ele: um administrador que sai do grupo.)
    if old.is_admin(from) && g.replaces(gid, &old) {
        // A origem nao muda; uma app ate a 1.1.x publica sem ela.
        g.origin = old.origin.or(g.origin);
        save(c, gid, &g, g.has(&me))?;
        if by_creator {
            st::kv_set(c, &format!("{KV_PROVEN}{gid}"), &[1])?;
        }
        replay_pending(c, gid, true)?;
        return Ok(ReceiveResult::Updated { contact_id: conv_of(gid) });
    }
    // Aprendi o grupo por outra pessoa e quem o criou diz outra coisa: escolho eu.
    if by_creator && !proven && invites_me {
        if ListMark::of(gid, &g) != ListMark::of(gid, &old) {
            return hold_return(c, from, gid, &g);
        }
        st::kv_set(c, &format!("{KV_PROVEN}{gid}"), &[1])?;
    }
    Ok(no_change(from))
}

/// O grupo entra, com a lista que `from` mandou.
fn join(client: &QtClient, c: &st::rusqlite::Connection, from: &str, gid: &str, g: &StoredGroup) -> Result<(), QtError> {
    save(c, gid, g, true)?;
    st::kv_delete(c, &format!("{KV_LEFT}{gid}"))?;
    let proven = format!("{KV_PROVEN}{gid}");
    if g.created_by(gid, from) {
        st::kv_set(c, &proven, &[1])?;
    } else {
        st::kv_delete(c, &proven)?;
        // Quem criou o grupo ainda la esta: confirma-se com ele.
        let creator = g.origin.as_ref().and_then(|o| g.members.iter().find(|m| member_cid(&m.pid).as_deref() == Some(&o.by)));
        if let Some(m) = creator {
            ask_list(client, c, gid, std::slice::from_ref(&m.pid))?;
        }
    }
    forget_group_invites(c, gid)?;
    replay_pending(c, gid, false)
}

/// O grupo fica a espera de `group_accept` (ver `GroupInvite`). Sem mensagem na conversa: a app
/// mostra-o com `group_invites`.
fn hold_return(c: &st::rusqlite::Connection, from: &str, gid: &str, g: &StoredGroup) -> Result<ReceiveResult, QtError> {
    let known = known_person(c, from)?;
    if st::kv_get(c, &format!("{KV_BACK}{from}:{gid}"))?.is_none() {
        // Os de desconhecidos tem os lugares deles; se estiverem a mais (de antes da 1.3.0), saem.
        let mut strangers = Vec::new();
        for (k, f, _) in invites(c, KV_BACK)? {
            if !known_person(c, &f)? {
                strangers.push(k);
            }
        }
        if !known && strangers.len() >= MAX_BACK_STRANGERS {
            return Ok(no_change(from));
        }
        for k in strangers.iter().skip(MAX_BACK_STRANGERS) {
            st::kv_delete(c, k)?;
        }
    }
    if !may_hold(c, KV_BACK, from, gid, g)? {
        return Ok(no_change(from));
    }
    st::kv_set(c, &format!("{KV_BACK}{from}:{gid}"), &serde_json::to_vec(g).map_err(|_| QtError::Storage)?)?;
    Ok(ReceiveResult::Updated { contact_id: conv_of(gid) })
}

/// Cabe mais um convite de `from` (ou e uma versao mais recente de um que ja la esta)?
fn may_hold(c: &st::rusqlite::Connection, prefix: &str, from: &str, gid: &str, g: &StoredGroup) -> Result<bool, QtError> {
    if let Some(old) = st::kv_get(c, &format!("{prefix}{from}:{gid}"))? {
        return Ok(!serde_json::from_slice::<StoredGroup>(&old).is_ok_and(|o| g.v <= o.v));
    }
    let count = |pattern: String| -> Result<i64, QtError> {
        Ok(c.query_row("SELECT COUNT(*) FROM kv WHERE k LIKE ?1", [pattern], |r| r.get(0))?)
    };
    Ok(count(format!("{prefix}{from}:%"))? < MAX_INVITES_PER_SENDER && count(format!("{prefix}%"))? < MAX_INVITES)
}

/// Quem me adicionou nao esta nos meus contactos: o grupo fica a espera. Quem convida aparece
/// como quem escreve pela primeira vez, com o nome do grupo na conversa (o id da mensagem e o do
/// grupo, por isso uma versao nova nao a repete).
fn hold_invite(c: &st::rusqlite::Connection, from: &str, gid: &str, g: &StoredGroup) -> Result<ReceiveResult, QtError> {
    if !may_hold(c, KV_INVITE, from, gid, g)? {
        return Ok(no_change(from));
    }
    st::kv_set(c, &format!("{KV_INVITE}{from}:{gid}"), &serde_json::to_vec(g).map_err(|_| QtError::Storage)?)?;
    let Some(m) = g.members.iter().find(|m| member_cid(&m.pid).as_deref() == Some(from)) else { return Ok(no_change(from)) };
    st::kv_set(c, &format!("{}{from}", crate::history::KV_INTRO), m.pid.as_bytes())?;
    let id = parse_gid(gid)?;
    let now = now_ms();
    if hm::insert_message(c, &id, from, false, hm::KIND_TEXT, &g.name, now, now, hm::ST_RECEIVED)?.is_none() {
        return Ok(no_change(from));
    }
    Ok(match hm::get_message(c, from, &id)? {
        Some(m) => ReceiveResult::NewMessage { message: to_chat(&m) },
        None => no_change(from),
    })
}

/// Os convites guardados com este prefixo: (chave, quem convidou, grupo).
fn invites(c: &st::rusqlite::Connection, prefix: &str) -> Result<Vec<(String, String, String)>, QtError> {
    let mut stmt = c.prepare("SELECT k FROM kv WHERE k LIKE ?1 ORDER BY k")?;
    let rows = stmt.query_map([format!("{prefix}%")], |r| r.get::<_, String>(0))?;
    let keys = rows.collect::<Result<Vec<_>, _>>()?;
    Ok(keys
        .into_iter()
        .filter_map(|k| {
            let (from, gid) = k[prefix.len()..].split_once(':')?;
            let (from, gid) = (from.to_string(), gid.to_string());
            Some((k, from, gid))
        })
        .collect())
}

fn invites_to(c: &st::rusqlite::Connection, prefix: &str, gid: &str) -> Result<Vec<String>, QtError> {
    Ok(invites(c, prefix)?.into_iter().filter(|(_, _, g)| g == gid).map(|(k, _, _)| k).collect())
}

/// O grupo entrou por outro caminho: os convites para ele ja nao servem.
fn forget_group_invites(c: &st::rusqlite::Connection, gid: &str) -> Result<(), QtError> {
    for prefix in [KV_INVITE, KV_BACK] {
        for k in invites_to(c, prefix, gid)? {
            st::kv_delete(c, &k)?;
        }
    }
    Ok(())
}

/// A lista de contactos mudou: quem aceitei ja pode pôr-me nos grupos que estavam a espera.
pub(crate) fn apply_invites(client: &QtClient, c: &st::rusqlite::Connection) -> Result<(), QtError> {
    // Antes de os convites sairem: e por eles que as mensagens esperam mais tempo.
    drop_expired(c, now_ms())?;
    for (k, from, gid) in invites(c, KV_INVITE)? {
        if !crate::call::is_contact(c, &from)? || is_blocked_in(c, &from)? {
            continue;
        }
        let json = st::kv_get(c, &k)?;
        st::kv_delete(c, &k)?;
        let Some(g) = json.and_then(|j| serde_json::from_slice::<StoredGroup>(&j).ok()) else { continue };
        apply_info(client, c, &from, &gid, g)?;
    }
    Ok(())
}

/// Convite recusado (conversa apagada): sai o grupo e o que estava guardado para ele.
pub(crate) fn forget_invites(c: &st::rusqlite::Connection, from: &str) -> Result<(), QtError> {
    for (k, f, gid) in invites(c, KV_INVITE)?.into_iter().chain(invites(c, KV_BACK)?) {
        if f == from {
            st::kv_delete(c, &k)?;
            c.execute("DELETE FROM kv WHERE k LIKE ?1", [format!("{KV_PENDING}{gid}:%")])?;
        }
    }
    Ok(())
}

/// Mensagens que chegaram antes da info do grupo: agora que o grupo existe (ou mudou). Com
/// `keep_strangers`, as de quem ainda nao esta na lista continuam a espera da versao seguinte.
fn replay_pending(c: &st::rusqlite::Connection, gid: &str, keep_strangers: bool) -> Result<(), QtError> {
    let prefix = format!("{KV_PENDING}{gid}:");
    let rows: Vec<(String, Vec<u8>)> = {
        let mut stmt = c.prepare("SELECT k, v FROM kv WHERE k LIKE ?1 ORDER BY substr(v, 1, 9), k")?;
        let r = stmt.query_map([format!("{prefix}%")], |r| Ok((r.get(0)?, r.get(1)?)))?;
        r.collect::<Result<Vec<_>, _>>()?
    };
    let group = load(c, gid)?;
    for (k, v) in rows {
        let Some(p) = Pending::read(&v) else {
            st::kv_delete(c, &k)?;
            continue;
        };
        let from = p.from;
        if keep_strangers && group.as_ref().is_some_and(|(g, active)| *active && !g.has(&from)) {
            continue;
        }
        st::kv_delete(c, &k)?;
        if let Some((g, true)) = &group {
            if g.has(&from) && !is_blocked_in(c, &from)? {
                apply_member_msg(c, gid, &from, &v[PENDING_HEAD..])?;
            }
        }
    }
    Ok(())
}

/// Public IDs dos membros dos meus grupos ativos.
pub(crate) fn members_of_active(c: &st::rusqlite::Connection) -> Result<Vec<String>, QtError> {
    let groups = hm::groups_all(c)?.into_iter().filter(|(_, _, active)| *active);
    Ok(groups.filter_map(|(_, json, _)| serde_json::from_str::<StoredGroup>(&json).ok()).flat_map(|g| g.members).map(|m| m.pid).collect())
}

/// `cid` e membro de algum grupo ativo meu?
pub(crate) fn is_member_of_active(c: &st::rusqlite::Connection, cid: &str) -> Result<bool, QtError> {
    for (_, json, active) in hm::groups_all(c)? {
        if active && serde_json::from_str::<StoredGroup>(&json).is_ok_and(|g| g.has(cid)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Sessao nova com `cid` (ex.: reinstalou e recuperou a conta com as 12 palavras). Os grupos nao
/// vao na copia de recuperacao, por isso ele pode ja nao os conhecer: nos grupos ativos em que sou
/// administrador e ele e membro, volta a receber a info atual (desde a 1.0.4). Quem ja tem esta
/// versao ignora-a; quem nao tem o grupo volta a te-lo (sem as mensagens antigas), e as mensagens
/// que entretanto ficaram guardadas a espera da info aparecem.
pub(crate) fn resend_info_to(client: &QtClient, c: &st::rusqlite::Connection, cid: &str) -> Result<(), QtError> {
    let (me, _) = my_identity(c)?;
    for (gid, json, active) in hm::groups_all(c)? {
        if !active {
            continue;
        }
        let Ok(g) = serde_json::from_str::<StoredGroup>(&json) else { continue };
        if !g.is_admin(&me) {
            continue;
        }
        let Some(m) = g.members.iter().find(|m| member_cid(&m.pid).as_deref() == Some(cid)) else { continue };
        fanout(client, c, std::slice::from_ref(&m.pid), T_GROUP_INFO, &info_body(&gid, &g)?, None)?;
    }
    Ok(())
}

/// Tipo 8: um membro saiu. Os administradores publicam logo uma versao sem ele.
pub(crate) fn on_group_leave(client: &QtClient, c: &st::rusqlite::Connection, from: &str, body: &[u8]) -> Result<ReceiveResult, QtError> {
    let Some(gid) = gid_hex(body) else { return Ok(no_change(from)) };
    let Some((g, active)) = load(c, &gid)? else { return Ok(no_change(from)) };
    if !active || !g.has(from) {
        return Ok(no_change(from));
    }
    let (me, _) = my_identity(c)?;
    let mut ng = g.without(from);
    if ng.is_admin(&me) || (!ng.members.iter().any(|m| m.admin) && ng.members.first().and_then(|m| member_cid(&m.pid)).as_deref() == Some(&me)) {
        ng.ensure_admin();
        // Sem numero seguinte: sai so da minha lista.
        ng.v = g.next_version().unwrap_or(g.v);
        save(c, &gid, &ng, true)?;
        let others: Vec<String> = ng.members.iter().map(|m| m.pid.clone()).collect();
        fanout(client, c, &others, T_GROUP_INFO, &info_body(&gid, &ng)?, None)?;
    } else {
        save(c, &gid, &ng, true)?;
    }
    Ok(ReceiveResult::Updated { contact_id: conv_of(&gid) })
}

// ------------------------------------------------------------------ API

#[uniffi::export]
impl QtClient {
    /// CRIAR GRUPO: eu (administrador) + ate 9 pessoas (pode comecar so comigo; o
    /// nome e opcional, ver `clean_name`). Abrir antes as sessoes com
    /// todas (`start_session`): quem nao tiver sessao nao recebe a info do grupo.
    pub fn group_create(&self, name: String, member_public_ids: Vec<String>) -> Result<GroupInfo, QtError> {
        let c = self.lock()?;
        let (me, my_pid) = my_identity(&c)?;
        let mut members = vec![StoredMember { pid: my_pid, admin: true }];
        for pid in member_public_ids {
            if member_cid(&pid).ok_or_else(|| bad("public_id"))? != me {
                members.push(StoredMember { pid, admin: false });
            }
        }
        // O id do grupo sai da minha identidade (`Origin`).
        let origin = Origin::new(&me)?;
        let gid = origin.group_id().ok_or(QtError::Storage)?;
        let g = StoredGroup { v: 1, name: clean_name(&name), named_at: 0, members, origin: Some(origin) };
        if !g.valid() {
            return Err(bad("group"));
        }
        let tx = c.unchecked_transaction()?;
        save(&tx, &gid, &g, true)?;
        st::kv_set(&tx, &format!("{KV_PROVEN}{gid}"), &[1])?;
        let recipients: Vec<String> = g.members.iter().map(|m| m.pid.clone()).collect();
        fanout(self, &tx, &recipients, T_GROUP_INFO, &info_body(&gid, &g)?, None)?;
        tx.commit()?;
        Ok(to_info(&gid, &g, true, &me))
    }

    /// Todos os grupos (tambem os de que sai: `active` = false).
    pub fn groups(&self) -> Result<Vec<GroupInfo>, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        Ok(hm::groups_all(&c)?
            .into_iter()
            .filter_map(|(gid, json, active)| serde_json::from_str::<StoredGroup>(&json).ok().map(|g| to_info(&gid, &g, active, &me)))
            .collect())
    }

    pub fn group(&self, group_id: String) -> Result<Option<GroupInfo>, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        Ok(load(&c, &group_id)?.map(|(g, active)| to_info(&group_id, &g, active, &me)))
    }

    /// MUDAR O GRUPO (so administradores): nome, membros e administradores. Tenho
    /// de continuar nos membros (para sair, `group_leave`). Quem sai da lista
    /// tambem recebe a info nova (fica a saber que foi removido).
    pub fn group_update(&self, group_id: String, name: String, members: Vec<GroupMemberInput>) -> Result<GroupInfo, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        let (old, active) = load(&c, &group_id)?.ok_or_else(|| bad("group_id"))?;
        if !active || !old.is_admin(&me) {
            return Err(bad("not_admin"));
        }
        let name = clean_name(&name);
        let renamed = name != old.name;
        if renamed && old.rename_wait_ms(now_ms()) > 0 {
            return Err(bad("group_rename_wait"));
        }
        let g = StoredGroup {
            v: old.next_version().ok_or_else(|| bad("group_version"))?,
            name,
            named_at: if renamed { now_ms() } else { old.named_at },
            members: members.into_iter().map(|m| StoredMember { pid: m.public_id, admin: m.admin }).collect(),
            origin: old.origin.clone(),
        };
        if !g.valid() || !g.has(&me) {
            return Err(bad("group"));
        }
        let tx = c.unchecked_transaction()?;
        save(&tx, &group_id, &g, true)?;
        let body = info_body(&group_id, &g)?;
        let mut recipients: Vec<String> = g.members.iter().map(|m| m.pid.clone()).collect();
        recipients.extend(old.members.iter().map(|m| m.pid.clone()));
        fanout(self, &tx, &recipients, T_GROUP_INFO, &body, None)?;
        tx.commit()?;
        Ok(to_info(&group_id, &g, true, &me))
    }

    /// SAIR DO GRUPO. Um administrador publica uma versao sem ele (se era o unico
    /// administrador, o primeiro membro que fica passa a se-lo); os outros avisam
    /// que sairam. O historico fica ate ser apagado (`delete_conversation`).
    pub fn group_leave(&self, group_id: String) -> Result<(), QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        let Some((g, active)) = load(&c, &group_id)? else { return Ok(()) };
        if !active {
            return Ok(());
        }
        let others: Vec<String> = g.without(&me).members.iter().map(|m| m.pid.clone()).collect();
        let tx = c.unchecked_transaction()?;
        // Daqui em diante so volto se aceitar (`group_accept`).
        st::kv_set(&tx, &format!("{KV_LEFT}{group_id}"), &[1])?;
        if g.is_admin(&me) {
            let mut ng = g.without(&me);
            ng.ensure_admin();
            ng.v = g.next_version().unwrap_or(g.v);
            fanout(self, &tx, &others, T_GROUP_INFO, &info_body(&group_id, &ng)?, None)?;
            save(&tx, &group_id, &ng, false)?;
        } else {
            fanout(self, &tx, &others, T_GROUP_LEAVE, &parse_gid(&group_id)?, None)?;
            save(&tx, &group_id, &g, false)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// APAGAR GRUPO deste telemovel: sai (se ainda estiver), apaga o historico e o grupo.
    pub fn group_delete(&self, group_id: String) -> Result<(), QtError> {
        self.group_leave(group_id.clone())?;
        let c = self.lock()?;
        let tx = c.unchecked_transaction()?;
        self.remove_contact_files(&tx, &conv_of(&group_id))?;
        hm::delete_conversation(&tx, &conv_of(&group_id))?;
        hm::group_delete(&tx, &group_id)?;
        // Fica so a marca de que sai: se voltarem a pôr-me, pergunta-se na mesma.
        for key in [format!("{KV_PROVEN}{group_id}"), format!("{KV_ASKED}{group_id}")] {
            st::kv_delete(&tx, &key)?;
        }
        for prefix in [KV_TOLD, KV_PENDING] {
            tx.execute("DELETE FROM kv WHERE k LIKE ?1", [format!("{prefix}{group_id}:%")])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Grupos a espera de que eu aceite ou recuse (ver `GroupInvite`). Os convites de quem ainda
    /// nao e contacto nao estao aqui: entram ao aceitar a pessoa, como antes.
    pub fn group_invites(&self) -> Result<Vec<GroupInvite>, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        let mut out = Vec::new();
        for (k, from_contact, group_id) in invites(&c, KV_BACK)? {
            if is_blocked_in(&c, &from_contact)? {
                continue;
            }
            let Some(g) = st::kv_get(&c, &k)?.and_then(|j| serde_json::from_slice::<StoredGroup>(&j).ok()) else { continue };
            let current = load(&c, &group_id)?;
            let replaces_current = current.as_ref().is_some_and(|(_, active)| *active);
            let from_was_admin = current.filter(|(_, active)| !active).map(|(old, _)| old.is_admin(&from_contact));
            out.push(GroupInvite {
                group_id,
                from_contact,
                name: g.name.clone(),
                members: to_members(&g, &me),
                replaces_current,
                from_was_admin,
            });
        }
        Ok(out)
    }

    /// ACEITAR um convite de `group_invites`: o grupo volta, com a lista desse convite.
    pub fn group_accept(&self, group_id: String, from_contact: String) -> Result<GroupInfo, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        let json = st::kv_get(&c, &format!("{KV_BACK}{from_contact}:{group_id}"))?.ok_or_else(|| bad("group_id"))?;
        let g: StoredGroup = serde_json::from_slice(&json).map_err(|_| QtError::Storage)?;
        let tx = c.unchecked_transaction()?;
        drop_expired(&tx, now_ms())?;
        join(self, &tx, &from_contact, &group_id, &g)?;
        tx.commit()?;
        Ok(to_info(&group_id, &g, true, &me))
    }

    /// RECUSAR um convite de `group_invites`. Quem convidou nao e avisado.
    pub fn group_decline(&self, group_id: String, from_contact: String) -> Result<(), QtError> {
        let c = self.lock()?;
        let tx = c.unchecked_transaction()?;
        st::kv_delete(&tx, &format!("{KV_BACK}{from_contact}:{group_id}"))?;
        if load(&tx, &group_id)?.is_none_or(|(_, active)| !active) && invites_to(&tx, KV_BACK, &group_id)?.is_empty() {
            tx.execute("DELETE FROM kv WHERE k LIKE ?1", [format!("{KV_PENDING}{group_id}:%")])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Public IDs dos membros com quem ainda nao ha sessao (a app abre-as antes de enviar).
    pub fn group_members_needing_session(&self, group_id: String) -> Result<Vec<String>, QtError> {
        let c = self.lock()?;
        let (me, _) = my_identity(&c)?;
        let Some((g, _)) = load(&c, &group_id)? else { return Ok(vec![]) };
        let mut out = Vec::new();
        for m in &g.members {
            let Some(cid) = member_cid(&m.pid) else { continue };
            if cid != me && !is_blocked_in(&c, &cid)? && st::load_session(&c, &cid)?.is_none() {
                out.push(crate::peer_ids::preferred(&c, &m.pid)?);
            }
        }
        Ok(out)
    }

    /// ENVIAR TEXTO ao grupo: guardado no historico do grupo e um envelope por membro.
    pub fn group_send_text(&self, group_id: String, text: String) -> Result<ChatMessage, QtError> {
        if text.trim().is_empty() || text.len() > crate::history::MAX_TEXT_BYTES {
            return Err(bad("text"));
        }
        let gid = parse_gid(&group_id)?;
        let conv = conv_of(&group_id);
        let c = self.lock()?;
        let (g, active) = load(&c, &group_id)?.ok_or_else(|| bad("group_id"))?;
        if !active {
            return Err(bad("group_inactive"));
        }
        let id = new_id()?;
        let now = now_ms();
        let tx = c.unchecked_transaction()?;
        hm::insert_message(&tx, &id, &conv, true, hm::KIND_TEXT, text.trim(), now, now, hm::ST_PENDING)?;
        let mut body = gid;
        body.extend_from_slice(&encode_text(&id, now, text.trim()));
        let recipients: Vec<String> = g.members.iter().map(|m| m.pid.clone()).collect();
        fanout(self, &tx, &recipients, T_GROUP_MSG, &body, Some(&id))?;
        let m = hm::get_message(&tx, &conv, &id)?.ok_or(QtError::Storage)?;
        tx.commit()?;
        Ok(to_chat(&m))
    }

    /// ANEXO NO GRUPO: o relay ja tem o ficheiro cifrado (enviado uma vez, criado com
    /// `attachment_create` / `attachment_create_file` na conversa "g:" + group_id). A
    /// mensagem com a chave vai a cada membro. Devolve os Public IDs sem sessao (ficam
    /// de fora, como no texto).
    pub fn group_attachment_uploaded(&self, group_id: String, message_id: String) -> Result<Vec<String>, QtError> {
        let gid = parse_gid(&group_id)?;
        let id: [u8; 16] = match unhex(&message_id) {
            Some(b) if b.len() == 16 => b.try_into().map_err(|_| bad("message_id"))?,
            _ => return Err(bad("message_id")),
        };
        let conv = conv_of(&group_id);
        let c = self.lock()?;
        let (g, active) = load(&c, &group_id)?.ok_or_else(|| bad("group_id"))?;
        if !active {
            return Err(bad("group_inactive"));
        }
        let tx = c.unchecked_transaction()?;
        let (sent_at, wire) = self.finish_upload(&tx, &conv, &id)?;
        let mut body = gid;
        body.extend_from_slice(&encode_attachment(&id, sent_at, &wire));
        let recipients: Vec<String> = g.members.iter().map(|m| m.pid.clone()).collect();
        let missing = fanout(self, &tx, &recipients, T_GROUP_MSG, &body, Some(&id))?;
        tx.commit()?;
        Ok(missing)
    }

    /// REAGIR a uma mensagem do grupo (emoji vazio retira a minha reacao).
    pub fn group_react(&self, group_id: String, message_id: String, emoji: String) -> Result<(), QtError> {
        let gid = parse_gid(&group_id)?;
        let target = match unhex(&message_id) {
            Some(b) if b.len() == 16 => b,
            _ => return Err(bad("message_id")),
        };
        if emoji.len() > 32 || emoji.contains(['\n', '\r']) {
            return Err(bad("emoji"));
        }
        let conv = conv_of(&group_id);
        let c = self.lock()?;
        let (g, active) = load(&c, &group_id)?.ok_or_else(|| bad("group_id"))?;
        if !active || hm::get_message(&c, &conv, &target)?.is_none() {
            return Err(bad("message_id"));
        }
        let tx = c.unchecked_transaction()?;
        hm::set_reaction(&tx, &conv, &target, "", &emoji)?;
        let mut inner_body = target.clone();
        inner_body.extend_from_slice(emoji.as_bytes());
        let mut body = gid;
        body.extend_from_slice(&encode_control(T_REACTION, &inner_body)?);
        let recipients: Vec<String> = g.members.iter().map(|m| m.pid.clone()).collect();
        fanout(self, &tx, &recipients, T_GROUP_MSG, &body, None)?;
        tx.commit()?;
        Ok(())
    }

    /// Pagina do historico de um grupo (atalho para `messages_page` com o id da conversa).
    pub fn group_messages_page(&self, group_id: String, before_seq: Option<i64>, limit: u32) -> Result<Vec<ChatMessage>, QtError> {
        let conv = conv_of(&group_id);
        let c = self.lock()?;
        let msgs = hm::messages_page(&c, &conv, before_seq, limit)?.iter().map(to_chat).collect();
        with_reactions(&c, &conv, msgs)
    }
}

/// O id do grupo de uma conversa ("g:..."), se for de um grupo.
#[uniffi::export]
pub fn group_id_of_conversation(conversation_id: String) -> Option<String> {
    gid_from_conv(&conversation_id).map(|s| s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{peer_bundle_from_relay_bytes, PublicIdentity};
    use std::sync::Arc;

    struct Peer {
        c: Arc<QtClient>,
        id: PublicIdentity,
    }

    impl Peer {
        fn new(name: &str) -> Peer {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let p = format!("/tmp/qt_grupos_{name}_{}_{n}.sqlite", std::process::id());
            let _ = std::fs::remove_file(&p);
            let c = QtClient::open(p, vec![7; 32]).unwrap();
            let id = c.create_identity().unwrap();
            Peer { c, id }
        }
        fn cid(&self) -> String {
            hex(&self.id.identity_public)
        }
        fn pid(&self) -> String {
            self.id.public_id.clone()
        }
        fn group(&self, gid: &str) -> GroupInfo {
            self.c.group(gid.into()).unwrap().unwrap()
        }
        fn stored(&self, gid: &str) -> StoredGroup {
            load(&self.c.lock().unwrap(), gid).unwrap().unwrap().0
        }
        fn put(&self, gid: &str, g: &StoredGroup) {
            save(&self.c.lock().unwrap(), gid, g, true).unwrap();
        }
        fn texts(&self, gid: &str) -> Vec<String> {
            self.c.group_messages_page(gid.into(), None, 50).unwrap().into_iter().rev().map(|m| m.text).collect()
        }
        /// Uma info que chegou de `from`.
        fn info(&self, from: &Peer, gid: &str, g: &StoredGroup) -> bool {
            let c = self.c.lock().unwrap();
            let r = apply_info(&self.c, &c, &from.cid(), gid, g.clone()).unwrap();
            matches!(r, ReceiveResult::Updated { .. })
        }
        fn set(&self, gid: &str, members: &[(&Peer, bool)]) -> GroupInfo {
            let name = self.group(gid).name;
            let members = members.iter().map(|(p, admin)| GroupMemberInput { public_id: p.pid(), admin: *admin }).collect();
            self.c.group_update(gid.into(), name, members).unwrap()
        }
    }

    /// Entrega a outbox de `from` a quem estiver em `to`; os outros envelopes perdem-se. Devolve a
    /// quem se destinavam.
    fn route(from: &Peer, to: &[&Peer]) -> Vec<String> {
        let mut out = Vec::new();
        for i in from.c.outbox().unwrap() {
            if let Some(p) = to.iter().find(|p| p.cid() == i.contact_id) {
                p.c.receive_sealed(i.blob.clone()).unwrap();
            }
            from.c.outbox_sent(i.outbox_id).unwrap();
            out.push(i.contact_id);
        }
        out
    }

    /// Todos com sessao e contactos uns dos outros.
    fn friends(names: &[&str]) -> Vec<Peer> {
        let all: Vec<Peer> = names.iter().map(|n| Peer::new(n)).collect();
        for (i, a) in all.iter().enumerate() {
            a.c.call_contacts_sync(all.iter().map(|p| p.cid()).filter(|c| *c != a.cid()).collect()).unwrap();
            for b in &all[i + 1..] {
                a.c.start_session(b.pid(), peer_bundle_from_relay_bytes(b.c.publishable_bundle().unwrap()).unwrap()).unwrap();
                a.c.send_text(b.cid(), "ola".into()).unwrap();
                route(a, &[b]);
                b.c.send_text(a.cid(), "ola".into()).unwrap();
                route(b, &[a]);
            }
        }
        for p in &all {
            route(p, &all.iter().collect::<Vec<_>>());
        }
        all
    }

    fn members(list: &[(&Peer, bool)]) -> Vec<StoredMember> {
        list.iter().map(|(p, admin)| StoredMember { pid: p.pid(), admin: *admin }).collect()
    }

    #[test]
    fn quem_ficou_para_tras_recebe_a_lista_atual() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        // A Alice tira a Carol, mas a noticia nao chega ao Bob.
        a.set(&gid, &[(a, true), (b, false)]);
        route(a, &[c]);
        assert_eq!(b.group(&gid).version, 1);
        // O Bob escreve: a Alice ve a lista antiga e manda-lhe a atual.
        b.c.group_send_text(gid.clone(), "um".into()).unwrap();
        route(b, &[a, c]);
        assert_eq!(a.texts(&gid), ["um"], "a mensagem nao se perde");
        route(a, &[b, c]);
        assert_eq!((b.group(&gid).version, b.group(&gid).members.len()), (2, 2));
        b.c.group_send_text(gid.clone(), "dois".into()).unwrap();
        assert_eq!(route(b, &[a, c]), [a.cid()], "a Carol ja nao esta na lista do Bob");

        // Ao contrario: o Bob perde outra mudanca e e a mensagem da Alice que lhe diz que ha uma nova.
        a.set(&gid, &[(a, true), (b, false), (c, false)]);
        route(a, &[c]);
        for t in ["tres", "quatro"] {
            a.c.group_send_text(gid.clone(), t.into()).unwrap();
        }
        route(a, &[b, c]);
        assert_eq!(b.texts(&gid), ["um", "dois", "tres", "quatro"]);
        assert_eq!(route(b, &[a]), [a.cid()], "um so pedido, por muitas mensagens que cheguem");
        // A resposta seguinte espera pelo intervalo entre respostas a mesma pessoa.
        assert!(route(a, &[b]).is_empty());
        st::kv_delete(&a.c.lock().unwrap(), &format!("{KV_TOLD}{gid}:{}", b.cid())).unwrap();
        st::kv_delete(&b.c.lock().unwrap(), &format!("{KV_ASKED}{gid}")).unwrap();
        a.c.group_send_text(gid.clone(), "cinco".into()).unwrap();
        route(a, &[b, c]);
        route(b, &[a]);
        route(a, &[b]);
        assert_eq!((b.group(&gid).version, b.group(&gid).members.len()), (3, 3));
    }

    #[test]
    fn mensagem_de_quem_entrou_numa_versao_que_ainda_nao_tenho_espera_por_ela() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid()]).unwrap().group_id;
        route(a, &[b]);
        a.set(&gid, &[(a, true), (b, false), (c, false)]);
        route(a, &[c]); // ao Bob nao chega
        c.c.group_send_text(gid.clone(), "sou nova".into()).unwrap();
        route(c, &[a, b]);
        assert!(b.texts(&gid).is_empty());
        route(b, &[a]);
        route(a, &[b]);
        assert_eq!(b.texts(&gid), ["sou nova"]);
    }

    #[test]
    fn duas_mudancas_ao_mesmo_tempo_acabam_na_mesma_lista() {
        let p = friends(&["a", "b", "c", "d"]);
        let (a, b, c, d) = (&p[0], &p[1], &p[2], &p[3]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid(), d.pid()]).unwrap().group_id;
        route(a, &[b, c, d]);
        a.set(&gid, &[(a, true), (b, true), (c, false), (d, false)]);
        route(a, &[b, c, d]);
        // Os dois administradores mudam o grupo sem saberem um do outro.
        a.set(&gid, &[(a, true), (b, true), (c, false)]);
        b.set(&gid, &[(a, true), (b, true), (d, false)]);
        route(a, &[b, c, d]);
        route(b, &[a, c, d]);
        assert_eq!(a.stored(&gid).members, b.stored(&gid).members);
        assert_eq!(c.stored(&gid).members, a.stored(&gid).members);
    }

    #[test]
    fn apps_antigas_nao_dao_pelos_campos_novos() {
        // O pedido da lista nao e uma info para elas, e a hora delas nao e uma marca para nos.
        let ask = serde_json::to_vec(&ListRequest { ask: 1 }).unwrap();
        assert!(serde_json::from_slice::<StoredGroup>(&ask).is_err());
        let old = encode_control(T_GROUP_MSG, &[1; 16]).unwrap();
        assert_eq!(ListMark::read(&old[2..HDR]), None);

        // Uma mensagem sem marca e uma info sem origem (app antiga) continuam a valer.
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        let mut body = parse_gid(&gid).unwrap();
        body.extend_from_slice(&encode_text(&[5; 16], now_ms(), "antiga"));
        on_group_msg(&b.c, &b.c.lock().unwrap(), &a.cid(), None, &body).unwrap();
        assert_eq!(b.texts(&gid), ["antiga"]);
        let v2 = StoredGroup { v: 2, name: "Lar".into(), origin: None, ..a.stored(&gid) };
        assert!(b.info(a, &gid, &v2));
        assert_eq!(b.group(&gid).name, "Lar");
        assert_eq!(b.stored(&gid).origin, a.stored(&gid).origin, "a origem nao se perde");
    }

    #[test]
    fn o_id_de_um_grupo_novo_pertence_a_quem_o_criou() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![c.pid()]).unwrap().group_id;
        let real = StoredGroup { v: 2, members: members(&[(a, true), (c, false), (b, false)]), ..a.stored(&gid) };
        assert!(real.created_by(&gid, &a.cid()) && !real.created_by(&gid, &c.cid()));
        // Origem que nao da este id: recusada.
        let wrong = StoredGroup { origin: Some(Origin::new(&c.cid()).unwrap()), members: members(&[(c, true), (b, false)]), ..real.clone() };
        assert!(!b.info(c, &gid, &wrong));
        assert!(b.c.group(gid.clone()).unwrap().is_none());

        // O Bob conhece o grupo por outra pessoa; quando a lista de quem o criou chega, nao e
        // ignorada: ele escolhe, e aceitar troca a lista.
        let other = StoredGroup { v: 9, origin: None, members: members(&[(c, true), (b, false)]), ..real.clone() };
        assert!(b.info(c, &gid, &other));
        assert!(!b.info(a, &gid, &StoredGroup { origin: None, ..real.clone() }), "sem origem nao prova nada");
        assert!(b.c.group_invites().unwrap().is_empty());
        assert!(b.info(a, &gid, &real));
        let inv = b.c.group_invites().unwrap();
        assert_eq!((inv.len(), &inv[0].from_contact, inv[0].replaces_current), (1, &a.cid(), true));
        assert_eq!(b.group(&gid).version, 9, "ate aceitar fica como estava");
        let g = b.c.group_accept(gid.clone(), a.cid()).unwrap();
        assert_eq!((g.version, g.members.len()), (2, 3));
        assert!(b.c.group_invites().unwrap().is_empty());
        // Depois de confirmado, so um administrador da lista o muda.
        assert!(!b.info(c, &gid, &other));
        b.put(&gid, &StoredGroup { members: members(&[(c, true), (b, false)]), ..real.clone() });
        assert!(!b.info(a, &gid, &StoredGroup { v: 3, ..real }), "quem criou e ja saiu nao volta a mandar");
    }

    #[test]
    fn grupos_antigos_continuam_a_funcionar() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        // Grupo criado por uma app 1.1.x: id aleatorio e JSON sem origem.
        let gid = "ab".repeat(16);
        let json = format!(r#"{{"v":3,"name":"Antigo","members":[{{"pid":"{}","admin":true}},{{"pid":"{}","admin":false}}]}}"#, a.pid(), b.pid());
        for x in [a, b] {
            hm::group_put(&x.c.lock().unwrap(), &gid, &json, true).unwrap();
        }
        assert_eq!(serde_json::to_string(&a.stored(&gid)).unwrap(), json, "gravado como antes");
        a.set(&gid, &[(a, true), (b, false), (c, false)]);
        route(a, &[b, c]);
        assert_eq!((b.group(&gid).version, c.group(&gid).version), (4, 4));
        c.c.group_send_text(gid.clone(), "ola".into()).unwrap();
        route(c, &[a, b]);
        assert_eq!((a.texts(&gid), b.texts(&gid)), (vec!["ola".to_string()], vec!["ola".to_string()]));
    }

    #[test]
    fn duas_mensagens_com_o_mesmo_id_ficam_as_duas() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        let mine = a.c.group_send_text(gid.clone(), "da Alice".into()).unwrap();
        let id: [u8; 16] = unhex(&mine.message_id).unwrap().try_into().unwrap();
        let conn = a.c.lock().unwrap();
        for _ in 0..2 {
            // A segunda volta e uma repeticao: nao aparece outra vez.
            for (from, text) in [(b, "do Bob"), (c, "da Carol")] {
                apply_member_msg(&conn, &gid, &from.cid(), &encode_text(&id, now_ms(), text)).unwrap();
            }
        }
        drop(conn);
        assert_eq!(a.texts(&gid), ["da Alice", "do Bob", "da Carol"]);
        assert_eq!(a.c.message(conv_of(&gid), mine.message_id).unwrap().unwrap().text, "da Alice");
    }

    #[test]
    fn saltos_grandes_de_versao_sao_recusados() {
        let p = friends(&["a", "b"]);
        let (a, b) = (&p[0], &p[1]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid()]).unwrap().group_id;
        let base = a.stored(&gid);
        assert!(!b.info(a, &gid, &StoredGroup { v: MAX_FIRST_VERSION + 1, ..base.clone() }));
        route(a, &[b]);
        assert_eq!(b.group(&gid).version, 1);
        assert!(!b.info(a, &gid, &StoredGroup { v: 2 + MAX_VERSION_JUMP, ..base.clone() }));
        assert!(!b.info(a, &gid, &StoredGroup { v: u32::MAX, ..base.clone() }));
        assert!(b.info(a, &gid, &StoredGroup { v: 1 + MAX_VERSION_JUMP, ..base.clone() }));
        // Uma lista antiga ja no fim da contagem: mudar da erro, sair continua a dar.
        a.put(&gid, &StoredGroup { v: u32::MAX, ..base });
        let me = vec![GroupMemberInput { public_id: a.pid(), admin: true }];
        assert!(a.c.group_update(gid.clone(), "Casa".into(), me).is_err());
        a.c.group_leave(gid.clone()).unwrap();
        assert!(!a.group(&gid).active);
    }

    #[test]
    fn quem_saiu_so_volta_se_aceitar() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        b.c.group_leave(gid.clone()).unwrap();
        route(b, &[a, c]);
        route(a, &[c]);
        let all = [(a, true), (b, false), (c, false)];
        a.set(&gid, &all);
        a.c.group_send_text(gid.clone(), "voltaste".into()).unwrap();
        route(a, &[b, c]);
        assert!(!b.group(&gid).active && b.texts(&gid).is_empty(), "nao volta sozinho");
        let inv = b.c.group_invites().unwrap();
        assert_eq!((inv.len(), inv[0].name.as_str(), inv[0].members.len(), inv[0].replaces_current), (1, "Casa", 3, false));
        // Recusar: continua de fora.
        b.c.group_decline(gid.clone(), a.cid()).unwrap();
        assert!(b.c.group_invites().unwrap().is_empty() && !b.group(&gid).active);
        // Novo convite, mesmo depois de apagar o grupo: aceitar traz o grupo e o que se escreveu.
        b.c.group_delete(gid.clone()).unwrap();
        a.set(&gid, &all);
        a.c.group_send_text(gid.clone(), "e agora?".into()).unwrap();
        route(a, &[b, c]);
        assert!(b.c.group(gid.clone()).unwrap().is_none());
        assert!(b.c.group_accept(gid.clone(), a.cid()).unwrap().active);
        assert_eq!(b.texts(&gid), ["e agora?"]);

        // Quem foi tirado por um administrador (nao saiu) volta logo, como antes.
        a.set(&gid, &[(a, true), (b, false)]);
        route(a, &[b, c]);
        assert!(!c.group(&gid).active);
        a.set(&gid, &all);
        route(a, &[b, c]);
        assert!(c.group(&gid).active && c.c.group_invites().unwrap().is_empty());
    }

    /// Uma mensagem de `from` (ou de uma identidade qualquer) para um grupo que ainda nao se conhece.
    fn early(p: &Peer, gid: &str, from: &str, text: &str) {
        let mut body = parse_gid(gid).unwrap();
        body.extend_from_slice(&encode_text(&new_id().unwrap(), now_ms(), text));
        on_group_msg(&p.c, &p.c.lock().unwrap(), from, None, &body).unwrap();
    }

    fn waiting(p: &Peer) -> Vec<String> {
        all_pending(&p.c.lock().unwrap()).unwrap().into_iter().map(|(_, _, x)| x.from).collect()
    }

    fn stranger(n: usize) -> String {
        format!("{:064x}", 0x5000 + n)
    }

    /// Muda a data das guardadas para ha `days` dias.
    fn age(p: &Peer, days: i64) {
        let c = p.c.lock().unwrap();
        for (k, _, _) in all_pending(&c).unwrap() {
            let v = st::kv_get(&c, &k).unwrap().unwrap();
            let from = std::str::from_utf8(&v[9..PENDING_HEAD]).unwrap();
            st::kv_set(&c, &k, &Pending::write(now_ms() - days * DAY_MS - 1, from, &v[PENDING_HEAD..])).unwrap();
        }
    }

    #[test]
    fn desconhecidos_so_ocupam_a_parte_deles() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        // A Carol nao e contacto do Bob, mas esta com ele num grupo.
        let common = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        b.c.call_contacts_sync(vec![a.cid()]).unwrap();
        assert!(b.group(&common).active);
        let gid = "cd".repeat(16);
        for n in 0..MAX_PENDING {
            early(b, &gid, &stranger(n), "x");
        }
        assert_eq!(waiting(b).len(), MAX_PENDING_STRANGERS);
        for from in [a, c] {
            for _ in 0..MAX_PENDING_PER_SENDER + 1 {
                early(b, &gid, &from.cid(), "x");
            }
            assert_eq!(waiting(b).iter().filter(|f| **f == from.cid()).count(), MAX_PENDING_PER_SENDER);
        }

        // Base cheia de desconhecidos, de antes deste limite: um conhecido tira o lugar ao mais antigo.
        let conn = b.c.lock().unwrap();
        conn.execute("DELETE FROM kv WHERE k LIKE 'gpend:%'", []).unwrap();
        for n in 0..MAX_PENDING {
            st::kv_set(&conn, &format!("{KV_PENDING}{gid}:{n:032x}"), &Pending::write(now_ms() - 1000 + n as i64, &stranger(n), b"")).unwrap();
        }
        drop(conn);
        early(b, &gid, &stranger(999), "x");
        assert!(!waiting(b).contains(&stranger(999)));
        early(b, &gid, &a.cid(), "x");
        let now = waiting(b);
        assert_eq!(now.len(), MAX_PENDING);
        assert!(now.contains(&a.cid()) && !now.contains(&stranger(0)) && now.contains(&stranger(1)));
    }

    #[test]
    fn as_guardadas_tem_prazo() {
        let p = friends(&["a", "b"]);
        let (a, b) = (&p[0], &p[1]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid()]).unwrap().group_id;
        let g = a.stored(&gid);
        let clean = || date_pending(&b.c.lock().unwrap()).unwrap();
        early(b, &gid, &a.cid(), "recente");
        age(b, 6);
        clean();
        assert_eq!(waiting(b).len(), 1);
        age(b, 7);
        clean();
        assert!(waiting(b).is_empty(), "7 dias sem se saber do grupo");
        // A info que chega tarde nao traz as que ja passaram do prazo.
        early(b, &gid, &a.cid(), "velha");
        age(b, 8);
        let mut body = parse_gid(&gid).unwrap();
        body.extend_from_slice(&serde_json::to_vec(&g).unwrap());
        // Com um convite por responder (quem convida deixou de ser contacto): 30 dias.
        b.c.call_contacts_sync(vec![]).unwrap();
        on_group_info(&b.c, &b.c.lock().unwrap(), &a.cid(), &body).unwrap();
        assert!(waiting(b).is_empty());
        for text in ["um", "dois"] {
            early(b, &gid, &a.cid(), text);
        }
        age(b, 29);
        clean();
        assert_eq!(waiting(b).len(), 2);
        b.c.call_contacts_sync(vec![a.cid()]).unwrap();
        assert_eq!(b.texts(&gid).len(), 2, "aceitar traz as que esperaram com o convite");
        assert!(waiting(b).is_empty());
        // O mesmo com um convite para voltar.
        b.c.group_leave(gid.clone()).unwrap();
        assert!(b.info(a, &gid, &StoredGroup { v: 5, ..g }));
        early(b, &gid, &a.cid(), "volta");
        age(b, 29);
        clean();
        b.c.group_accept(gid.clone(), a.cid()).unwrap();
        assert_eq!(b.texts(&gid).len(), 3);
    }

    #[test]
    fn as_guardadas_sem_data_contam_a_partir_de_agora() {
        let p = friends(&["a", "b"]);
        let (a, b) = (&p[0], &p[1]);
        let gid = "cd".repeat(16);
        let inner = encode_text(&[3; 16], now_ms(), "da 1.2.0");
        let old = [a.cid().as_bytes(), &inner].concat();
        let conn = b.c.lock().unwrap();
        st::kv_set(&conn, &format!("{KV_PENDING}{gid}:01"), &old).unwrap();
        st::kv_set(&conn, &format!("{KV_PENDING}{gid}:02"), b"curta").unwrap();
        for _ in 0..2 {
            date_pending(&conn).unwrap();
            let all = all_pending(&conn).unwrap();
            assert_eq!(all.len(), 1);
            assert!(all[0].2.from == a.cid() && now_ms() - all[0].2.at < 60_000);
        }
        drop(conn);
        assert!(b.info(a, &gid, &StoredGroup { v: 1, name: "Casa".into(), named_at: 0, members: members(&[(a, true), (b, false)]), origin: None }));
        assert_eq!(b.texts(&gid), ["da 1.2.0"]);
    }

    #[test]
    fn convites_para_voltar_de_desconhecidos_nao_tiram_lugar_aos_outros() {
        let p = friends(&["a", "b"]);
        let (a, b) = (&p[0], &p[1]);
        let invite = |from: &str, n: usize| {
            let g = StoredGroup { v: 1, name: "x".into(), named_at: 0, members: vec![], origin: None };
            hold_return(&b.c.lock().unwrap(), from, &format!("{n:032x}"), &g).unwrap()
        };
        let count = |who: &str| invites(&b.c.lock().unwrap(), KV_BACK).unwrap().iter().filter(|(_, f, _)| f == who).count();
        for n in 0..MAX_INVITES as usize {
            invite(&stranger(n), n);
        }
        assert_eq!(invites(&b.c.lock().unwrap(), KV_BACK).unwrap().len(), MAX_BACK_STRANGERS);
        invite(&a.cid(), 100);
        assert_eq!(count(&a.cid()), 1);
        // Base cheia deles, de antes deste limite.
        let conn = b.c.lock().unwrap();
        conn.execute("DELETE FROM kv WHERE k LIKE 'gback:%'", []).unwrap();
        for n in 0..MAX_INVITES as usize {
            st::kv_set(&conn, &format!("{KV_BACK}{}:{n:032x}", stranger(n)), b"{}").unwrap();
        }
        drop(conn);
        invite(&a.cid(), 101);
        assert_eq!(count(&a.cid()), 1);
        assert_eq!(invites(&b.c.lock().unwrap(), KV_BACK).unwrap().len(), MAX_BACK_STRANGERS + 1);
    }

    #[test]
    fn o_convite_diz_se_quem_convida_era_administrador() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        let g = a.stored(&gid);
        b.c.group_leave(gid.clone()).unwrap();
        // A Carol nao mandava no grupo que o Bob conhecia; a Alice sim.
        assert!(b.info(c, &gid, &StoredGroup { v: 7, members: members(&[(c, true), (b, false)]), ..g.clone() }));
        assert!(b.info(a, &gid, &StoredGroup { v: 3, ..g }));
        let was = |b: &Peer| -> std::collections::HashMap<String, Option<bool>> {
            b.c.group_invites().unwrap().into_iter().map(|i| (i.from_contact, i.from_was_admin)).collect()
        };
        assert_eq!((was(b)[&c.cid()], was(b)[&a.cid()]), (Some(false), Some(true)));
        // Sem a lista antiga nao se sabe.
        b.c.group_delete(gid).unwrap();
        assert!(was(b).values().all(|x| x.is_none()));
    }

    #[test]
    fn dois_nomes_ao_mesmo_tempo_acabam_no_mesmo() {
        let p = friends(&["a", "b", "c"]);
        let (a, b, c) = (&p[0], &p[1], &p[2]);
        let gid = a.c.group_create("Casa".into(), vec![b.pid(), c.pid()]).unwrap().group_id;
        route(a, &[b, c]);
        a.set(&gid, &[(a, true), (b, true), (c, false)]);
        route(a, &[b, c]);
        let g = a.stored(&gid);
        let rename = |p: &Peer, name: &str| {
            let members = g.members.iter().map(|m| GroupMemberInput { public_id: m.pid.clone(), admin: m.admin }).collect();
            p.c.group_update(gid.clone(), name.into(), members).unwrap();
        };
        rename(a, "Praia");
        rename(b, "Montanha");
        assert_eq!(ListMark::of(&gid, &a.stored(&gid)), ListMark::of(&gid, &b.stored(&gid)), "o resumo e o das apps ate a 1.2.0");
        // A Carol recebe primeiro o da Alice e depois o do Bob.
        route(a, &[b, c]);
        route(b, &[a, c]);
        for x in [a, b, c] {
            assert_eq!(x.group(&gid).name, "Montanha");
        }
    }
}
