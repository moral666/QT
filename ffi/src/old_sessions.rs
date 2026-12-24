//! Sessoes ja abertas por contactos: o mesmo cabecalho PQXDH so abre uma sessao uma vez.
//!
//! O cabecalho que inicia uma sessao vai em todas as mensagens ate haver resposta, e as chaves
//! com que se abre (signed pre-key e prekey ML-KEM) ficam guardadas umas semanas (`prekeys.rs`).
//! Por isso guarda-se, de cada sessao aberta, um resumo de (contacto, chave efemera) com os
//! numeros dessas chaves. Fica depois de a sessao ser substituida ou de o contacto ser apagado, e
//! so sai quando as chaves tambem saem: a partir dai o cabecalho ja nao abre nada.
//!
//! Sessoes cruzadas (`decrypt_locked_with`): enquanto a minha sessao espera resposta, as mensagens
//! do outro lado sao lidas com a dele sem a adotar, e as seguintes trazem o mesmo cabecalho. Ficam
//! numa lista por contacto e so passam a resumo quando o cruzamento acaba (`close_crossed`).

use crate::client::{QtError, KV_PEER_EPH};
use crate::prekeys;
use qt_storage as st;
use sha2::{Digest, Sha256};

const KV_OLD: &str = "old_init:";
const KV_CROSSED: &str = "crossed_init:";
/// As bases ate a 1.1.x so guardavam a chave efemera da sessao atual (`KV_PEER_EPH`).
const KV_SEEDED: &str = "old_init_seeded";
/// Cruzadas por resolver, por contacto. Acima disto, a mais antiga passa logo a resumo.
const MAX_CROSSED: usize = 8;
const ENTRY: usize = 40;

/// Inicio de uma sessao: chave efemera e numeros das minhas chaves que ela usa.
#[derive(Clone, Copy)]
pub(crate) struct Init {
    pub eph: [u8; 32],
    pub spk_id: u32,
    pub pq_id: u32,
}

impl Init {
    fn to_bytes(self) -> [u8; ENTRY] {
        let mut b = [0u8; ENTRY];
        b[..32].copy_from_slice(&self.eph);
        b[32..36].copy_from_slice(&self.spk_id.to_be_bytes());
        b[36..].copy_from_slice(&self.pq_id.to_be_bytes());
        b
    }

    fn from_bytes(b: &[u8; ENTRY]) -> Init {
        let mut eph = [0u8; 32];
        eph.copy_from_slice(&b[..32]);
        let n = |i: usize| u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Init { eph, spk_id: n(32), pq_id: n(36) }
    }
}

fn key(contact_id: &str, eph: &[u8; 32]) -> String {
    let h = Sha256::new().chain_update(b"QT-OLD-INIT-v1").chain_update(contact_id).chain_update(eph).finalize();
    format!("{KV_OLD}{}", crate::client::hex(&h[..16]))
}

/// Este inicio de sessao ja foi usado?
pub(crate) fn is_used(c: &st::rusqlite::Connection, contact_id: &str, eph: &[u8; 32]) -> Result<bool, QtError> {
    Ok(st::kv_get(c, &key(contact_id, eph))?.is_some())
}

pub(crate) fn record(c: &st::rusqlite::Connection, contact_id: &str, i: Init) -> Result<(), QtError> {
    let mut ids = i.spk_id.to_be_bytes().to_vec();
    ids.extend_from_slice(&i.pq_id.to_be_bytes());
    Ok(st::kv_set(c, &key(contact_id, &i.eph), &ids)?)
}

fn crossed(c: &st::rusqlite::Connection, contact_id: &str) -> Result<Vec<Init>, QtError> {
    let v = st::kv_get(c, &format!("{KV_CROSSED}{contact_id}"))?.unwrap_or_default();
    Ok(v.as_chunks::<ENTRY>().0.iter().map(Init::from_bytes).collect())
}

/// Mensagem lida com a sessao dele, sem a adotar (a minha ganhou e espera resposta).
pub(crate) fn add_crossed(c: &st::rusqlite::Connection, contact_id: &str, i: Init) -> Result<(), QtError> {
    let mut all = crossed(c, contact_id)?;
    if all.iter().any(|x| x.eph == i.eph) {
        return Ok(());
    }
    if all.len() >= MAX_CROSSED {
        record(c, contact_id, all.remove(0))?;
    }
    all.push(i);
    let v: Vec<u8> = all.into_iter().flat_map(Init::to_bytes).collect();
    Ok(st::kv_set(c, &format!("{KV_CROSSED}{contact_id}"), &v)?)
}

/// O cruzamento acabou: ele ja usa a minha sessao, ficou a dele, ou a sessao foi apagada.
pub(crate) fn close_crossed(c: &st::rusqlite::Connection, contact_id: &str) -> Result<(), QtError> {
    for i in crossed(c, contact_id)? {
        record(c, contact_id, i)?;
    }
    Ok(st::kv_delete(c, &format!("{KV_CROSSED}{contact_id}"))?)
}

/// Apaga os resumos cujas chaves ja nao existem. Chamado quando as chaves rodam.
pub(crate) fn prune(c: &st::rusqlite::Connection, spk_id: u32, pq_id: u32) -> Result<(), QtError> {
    let gone = |id: u32, current: u32| id < current.saturating_sub(prekeys::KEEP_PREVIOUS);
    let mut stmt = c.prepare("SELECT k, v FROM kv WHERE k LIKE ?1")?;
    let rows = stmt.query_map([format!("{KV_OLD}%")], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
    for (k, v) in rows.collect::<Result<Vec<_>, _>>()? {
        if let Ok([a, b, d, e, f, g, h, i]) = <[u8; 8]>::try_from(v) {
            if gone(u32::from_be_bytes([a, b, d, e]), spk_id) || gone(u32::from_be_bytes([f, g, h, i]), pq_id) {
                st::kv_delete(c, &k)?;
            }
        }
    }
    Ok(())
}

/// Ao abrir uma base de dados de antes disto: as sessoes atuais passam tambem a ter resumo. Nao se
/// sabe com que chaves foram abertas: conta-se com as de agora, que sao as ultimas a sair.
pub(crate) fn seed(c: &st::rusqlite::Connection) -> Result<(), QtError> {
    if st::kv_get(c, KV_SEEDED)?.is_some() {
        return Ok(());
    }
    let tx = c.unchecked_transaction()?;
    let (spk_id, pq_id) = (prekeys::current_spk_id(&tx)?, prekeys::current_pq_id(&tx)?);
    let old: Vec<(String, Vec<u8>)> = {
        let mut stmt = tx.prepare("SELECT k, v FROM kv WHERE k LIKE ?1")?;
        let rows = stmt.query_map([format!("{KV_PEER_EPH}%")], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    for (k, v) in old {
        if let Ok(eph) = <[u8; 32]>::try_from(v) {
            record(&tx, &k[KV_PEER_EPH.len()..], Init { eph, spk_id, pq_id })?;
        }
    }
    st::kv_set(&tx, KV_SEEDED, &[1])?;
    Ok(tx.commit()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{peer_bundle_from_relay_bytes, PublicIdentity, QtClient};
    use std::sync::Arc;

    struct Peer {
        c: Arc<QtClient>,
        id: PublicIdentity,
    }

    impl Peer {
        fn new(name: &str) -> Peer {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let p = format!("/tmp/qt_oldsess_{name}_{}_{n}.sqlite", std::process::id());
            let _ = std::fs::remove_file(&p);
            let c = QtClient::open(p, vec![7; 32]).unwrap();
            let id = c.create_identity().unwrap();
            Peer { c, id }
        }
        fn cid(&self) -> String {
            crate::client::hex(&self.id.identity_public)
        }
        fn opens(&self, other: &Peer) {
            let bundle = peer_bundle_from_relay_bytes(other.c.publishable_bundle().unwrap()).unwrap();
            self.c.start_session(other.id.public_id.clone(), bundle).unwrap();
        }
        /// Tira tudo da outbox para `to`.
        fn blobs(&self, to: &Peer) -> Vec<Vec<u8>> {
            let mut out = Vec::new();
            for i in self.c.outbox().unwrap() {
                if i.contact_id == to.cid() {
                    out.push(i.blob);
                }
                self.c.outbox_sent(i.outbox_id).unwrap();
            }
            out
        }
        fn say(&self, to: &Peer, text: &str) -> Vec<Vec<u8>> {
            self.c.send_text(to.cid(), text.into()).unwrap();
            self.blobs(to)
        }
        fn read(&self, blobs: &[Vec<u8>]) -> Vec<bool> {
            blobs.iter().map(|b| self.c.receive_sealed(b.clone()).is_ok()).collect()
        }
        fn texts(&self, from: &Peer) -> Vec<String> {
            let page = self.c.messages_page(from.cid(), None, 50).unwrap();
            let mut t: Vec<_> = page.into_iter().filter(|m| !m.outgoing).map(|m| (m.seq, m.text)).collect();
            t.sort();
            t.into_iter().map(|x| x.1).collect()
        }
    }

    fn talk(a: &Peer, b: &Peer, text: &str) {
        assert!(b.read(&a.say(b, text)).iter().all(|ok| *ok), "{text}");
        a.read(&b.blobs(a));
    }

    #[test]
    fn um_cabecalho_antigo_nao_troca_a_sessao_atual() {
        let (a, b) = (Peer::new("a"), Peer::new("b"));
        a.opens(&b);
        // Mensagens com o cabecalho da primeira sessao; a ultima fica pelo caminho.
        assert!(b.read(&a.say(&b, "um")).iter().all(|ok| *ok));
        let late = a.say(&b, "atrasada");
        a.read(&b.blobs(&a));
        // A comeca do zero: sessao nova, com outro cabecalho.
        a.c.delete_session(b.cid()).unwrap();
        a.opens(&b);
        talk(&a, &b, "dois");
        assert!(b.read(&late).iter().all(|ok| !ok), "o cabecalho da sessao substituida ja nao abre nada");
        // A sessao atual continua, nos dois sentidos.
        talk(&a, &b, "tres");
        talk(&b, &a, "quatro");
        assert_eq!(b.texts(&a), ["um", "dois", "tres"]);
        assert_eq!(a.texts(&b), ["quatro"]);
    }

    #[test]
    fn apagar_o_contacto_nao_esquece_a_sessao_dele() {
        let (a, b) = (Peer::new("a"), Peer::new("b"));
        a.opens(&b);
        assert!(b.read(&a.say(&b, "um")).iter().all(|ok| *ok));
        let late = a.say(&b, "atrasada");
        b.c.delete_contact(a.cid()).unwrap();
        assert!(b.read(&late).iter().all(|ok| !ok));
        assert!(!b.c.has_session(a.cid()).unwrap());
        // Voltam a falar com uma sessao nova.
        a.c.delete_session(b.cid()).unwrap();
        a.opens(&b);
        talk(&a, &b, "de novo");
        assert_eq!(b.texts(&a), ["de novo"]);
    }

    #[test]
    fn sessoes_cruzadas_leem_todas_as_mensagens_e_fecham_se_no_fim() {
        // `win`: fica a sessao de quem tem a chave de identidade menor.
        let (x, y) = (Peer::new("x"), Peer::new("y"));
        let (win, lose) = if x.id.identity_public < y.id.identity_public { (x, y) } else { (y, x) };
        win.opens(&lose);
        lose.opens(&win);
        let from_win = win.say(&lose, "w1");
        for t in ["l1", "l2", "l3"] {
            assert!(win.read(&lose.say(&win, t)).iter().all(|ok| *ok), "{t}: mesmo cabecalho, lida na mesma");
        }
        let late = lose.say(&win, "atrasada");
        assert!(lose.read(&from_win).iter().all(|ok| *ok));
        assert!(win.read(&lose.say(&win, "l4")).iter().all(|ok| *ok), "ja na sessao que ficou");
        assert!(win.read(&late).iter().all(|ok| !ok), "a sessao dele que nao ficou esta fechada");
        talk(&win, &lose, "w2");
        assert!(win.texts(&lose).ends_with(&["l4".to_string()]));
        assert!(lose.texts(&win).ends_with(&["w2".to_string()]));
    }

    /// Ele continua numa sessao que eu apaguei sem lhe responder: com o aviso, passa para a nova
    /// e o que escreveu chega na mesma. Nas duas ordens do desempate.
    #[test]
    fn quem_ficou_na_sessao_apagada_passa_para_a_nova_sem_perder_nada() {
        let (x, y) = (Peer::new("x"), Peer::new("y"));
        for (a, b) in [(&x, &y), (&y, &x)] {
            for p in [a, b] {
                let other = if p.cid() == a.cid() { b } else { a };
                p.c.delete_contact(other.cid()).unwrap();
                p.c.call_contacts_sync(vec![other.cid()]).unwrap();
                p.blobs(other);
            }
            b.opens(a);
            assert!(a.read(&b.say(a, "um")).iter().all(|ok| *ok));
            a.blobs(b); // os recibos perdem-se: B continua a espera de resposta
            a.c.delete_session(b.cid()).unwrap();
            a.opens(b);
            b.read(&a.say(b, "dois"));
            let mut next = b.say(a, "tres");
            for _ in 0..4 {
                a.read(&next);
                b.read(&a.blobs(b));
                next = b.blobs(a);
            }
            assert_eq!(a.texts(b), ["um", "tres"]);
            assert_eq!(b.texts(a), ["dois"]);
            talk(a, b, "quatro");
            talk(b, a, "cinco");
        }
    }

    #[test]
    fn resumos_saem_com_as_chaves_e_as_bases_antigas_passam_a_te_los() {
        let (a, b) = (Peer::new("a"), Peer::new("b"));
        a.opens(&b);
        b.read(&a.say(&b, "um"));
        let c = b.c.lock().unwrap();
        let eph: [u8; 32] = st::kv_get(&c, &format!("{KV_PEER_EPH}{}", a.cid())).unwrap().unwrap().try_into().unwrap();
        assert!(is_used(&c, &a.cid(), &eph).unwrap());
        assert!(!is_used(&c, &b.cid(), &eph).unwrap(), "o resumo e de cada contacto");
        // Base da 1.1.x: so a chave efemera da sessao atual.
        st::kv_delete(&c, &key(&a.cid(), &eph)).unwrap();
        st::kv_delete(&c, KV_SEEDED).unwrap();
        seed(&c).unwrap();
        assert!(is_used(&c, &a.cid(), &eph).unwrap());
        // Fica enquanto as chaves existirem.
        let last = prekeys::FIRST_ID + prekeys::KEEP_PREVIOUS;
        prune(&c, last, last).unwrap();
        assert!(is_used(&c, &a.cid(), &eph).unwrap());
        prune(&c, last + 1, last + 1).unwrap();
        assert!(!is_used(&c, &a.cid(), &eph).unwrap());
    }
}
