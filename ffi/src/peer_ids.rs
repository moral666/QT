//! As duas metades de um QT Public ID: a chave de identidade (X25519), que a sessao cifrada prova,
//! e a chave de assinatura (Ed25519), que da o endereco no relay e identifica a conta numa
//! denuncia. A segunda chega muitas vezes escrita por outros (convite, lista de um grupo), por isso
//! so se usa depois de confirmada com o bundle assinado desse ID: a assinatura, feita com a segunda
//! metade, cobre a primeira.
//!
//! * `start_session` confirma sozinho (ja verifica o bundle).
//! * Para os outros (`public_ids_to_confirm`), a app pede o bundle ao relay e chama
//!   `confirm_public_id`.
//! * Para um contacto so vale o Public ID que a pessoa guardou (`contact_ids_sync`): nenhum outro o
//!   confirma nem o substitui. Se antes disso ja houver outro confirmado, `public_ids_to_confirm`
//!   volta a pedir o guardado, e confirma-lo troca o endereco e a sessao.
//! * Sem confirmacao nao ha denuncia nem envio (`relay_request_report`, `relay_request_send_item`).
//!   Nas bases ate a 1.1.x nao se sabe quem ja foi confirmado: os contactos dessa altura continuam a
//!   receber envios como antes, ate serem confirmados.

use crate::client::{bad, contact_to_identity, hex, parse_public_id, PeerBundle, QtClient, QtError};
use crate::history::OutboxItem;
use crate::prekeys;
use qt_core::identity;
use qt_storage as st;

/// `signer:<contacto>` = a chave de assinatura confirmada (32 bytes).
const KV_SIGNER: &str = "signer:";
/// `signer_old:<contacto>`: ja havia sessao antes de haver confirmacoes.
const KV_OLD_CONTACT: &str = "signer_old:";
const KV_SEEDED: &str = "signer_seeded";
/// `contact_signer:<contacto>` = a segunda metade do Public ID que a pessoa guardou (32 bytes).
const KV_SAVED: &str = "contact_signer:";
/// `bundle_at:<contacto>` = a data do bundle mais recente com que se abriu sessao (8 bytes BE).
const KV_BUNDLE_AT: &str = "bundle_at:";
/// `sealed_v3:<contacto>`: a app dele abre envelopes fechados por inteiro (desde a 1.4.0).
const KV_OPENS_V3: &str = "sealed_v3:";

/// Erro de quem ainda nao foi confirmado: a app pede o bundle e chama `confirm_public_id`.
pub const UNCONFIRMED: &str = "public_id_unconfirmed";

fn key_at(c: &st::rusqlite::Connection, prefix: &str, contact_id: &str) -> Result<Option<[u8; 32]>, QtError> {
    Ok(st::kv_get(c, &format!("{prefix}{contact_id}"))?.and_then(|v| v.try_into().ok()))
}

/// A chave de assinatura do Public ID que a pessoa guardou para este contacto.
pub(crate) fn saved(c: &st::rusqlite::Connection, contact_id: &str) -> Result<Option<[u8; 32]>, QtError> {
    key_at(c, KV_SAVED, contact_id)
}

/// A chave de assinatura confirmada. Para um contacto, so se for a do ID que a pessoa guardou.
pub(crate) fn signer(c: &st::rusqlite::Connection, contact_id: &str) -> Result<Option<[u8; 32]>, QtError> {
    let confirmed = key_at(c, KV_SIGNER, contact_id)?;
    Ok(match saved(c, contact_id)? {
        Some(s) => confirmed.filter(|k| *k == s),
        None => confirmed,
    })
}

/// Ha outro ID confirmado para este contacto, e nao o que a pessoa guardou?
fn is_wrong(c: &st::rusqlite::Connection, contact_id: &str) -> Result<bool, QtError> {
    Ok(saved(c, contact_id)?.is_some() && signer(c, contact_id)?.is_none() && key_at(c, KV_SIGNER, contact_id)?.is_some())
}

/// O Public ID a usar para esta pessoa: o que a pessoa guardou, se for um contacto, ou `public_id`.
pub(crate) fn preferred(c: &st::rusqlite::Connection, public_id: &str) -> Result<String, QtError> {
    let Some(cid) = crate::groups::member_cid(public_id) else { return Ok(public_id.to_string()) };
    Ok(saved(c, &cid)?.map_or_else(|| public_id.to_string(), |s| format!("qt1:{cid}{}", hex(&s))))
}

/// O bundle deste contacto foi verificado contra o Public ID dele.
pub(crate) fn save_signer(c: &st::rusqlite::Connection, contact_id: &str, signing: &[u8; 32]) -> Result<(), QtError> {
    st::kv_set(c, &format!("{KV_SIGNER}{contact_id}"), signing)?;
    Ok(st::kv_delete(c, &format!("{KV_OLD_CONTACT}{contact_id}"))?)
}

pub(crate) fn forget_contact(c: &st::rusqlite::Connection, contact_id: &str) -> Result<(), QtError> {
    for k in [KV_SIGNER, KV_OLD_CONTACT, KV_BUNDLE_AT, KV_OPENS_V3] {
        st::kv_delete(c, &format!("{k}{contact_id}"))?;
    }
    Ok(())
}

/// A data de um bundle com que se vai abrir sessao. Recusado (`InvalidBundle`) se for de ha mais de
/// `MAX_BUNDLE_AGE_SECS`, do futuro, ou bem mais antigo do que outro que ja se usou com este contacto:
/// quem nao abre a app ha meses, ou um relay a servir chaves velhas.
pub(crate) fn check_bundle_date(c: &st::rusqlite::Connection, contact_id: &str, created_at: u64) -> Result<(), QtError> {
    let now = prekeys::now();
    let key = format!("{KV_BUNDLE_AT}{contact_id}");
    let newest = prekeys::get_u64(c, &key)?.unwrap_or(0);
    if created_at.saturating_add(prekeys::MAX_BUNDLE_AGE_SECS) < now
        || created_at > now.saturating_add(prekeys::MAX_BUNDLE_FUTURE_SECS)
        || created_at.saturating_add(prekeys::MAX_BUNDLE_BACK_SECS) < newest
    {
        return Err(QtError::InvalidBundle);
    }
    Ok(st::kv_set(c, &key, &created_at.max(newest).to_be_bytes())?)
}

/// A app deste contacto abre envelopes fechados por inteiro?
pub(crate) fn opens_v3(c: &st::rusqlite::Connection, contact_id: &str) -> Result<bool, QtError> {
    Ok(st::kv_get(c, &format!("{KV_OPENS_V3}{contact_id}"))?.is_some())
}

/// O que se ficou a saber da app dele, pelo bundle, por um envelope ou pelo anuncio. Vale o ultimo:
/// quem passa para uma app mais antiga volta a receber o formato que ela conhece.
pub(crate) fn set_opens_v3(c: &st::rusqlite::Connection, contact_id: &str, yes: bool) -> Result<(), QtError> {
    let key = format!("{KV_OPENS_V3}{contact_id}");
    match (opens_v3(c, contact_id)?, yes) {
        (false, true) => Ok(st::kv_set(c, &key, &[1])?),
        (true, false) => Ok(st::kv_delete(c, &key)?),
        _ => Ok(()),
    }
}

/// O Public ID esta confirmado (as duas metades)?
pub(crate) fn is_confirmed(c: &st::rusqlite::Connection, public_id: &str) -> Result<bool, QtError> {
    let (dh, sign) = parse_public_id(public_id)?;
    Ok(signer(c, &hex(&dh))? == Some(sign))
}

/// Endereco no relay para um envelope da outbox. Confirmado: o que ficou provado, seja qual for o
/// que a app deu ou o que veio na lista de uma chamada de grupo. Um contacto com outro ID confirmado
/// espera pela confirmacao do ID guardado.
pub(crate) fn relay_id_for(c: &st::rusqlite::Connection, item: &OutboxItem, given: String) -> Result<String, QtError> {
    let contact_id = &item.contact_id;
    if let Some(s) = signer(c, contact_id)? {
        return Ok(hex(&s));
    }
    // Aviso a quem ja apaguei (`delete_contact_notify`): o endereco dele ficou no item.
    if let (Some(relay), None) = (&item.relay_id, st::load_session(c, contact_id)?) {
        return Ok(relay.clone());
    }
    if st::kv_get(c, &format!("{KV_OLD_CONTACT}{contact_id}"))?.is_some() {
        return Ok(saved(c, contact_id)?.map_or(given, |s| hex(&s)));
    }
    Err(bad(UNCONFIRMED))
}

/// Ao abrir uma base de antes disto: quem ja tem sessao continua a receber envios.
pub(crate) fn seed(c: &st::rusqlite::Connection) -> Result<(), QtError> {
    if st::kv_get(c, KV_SEEDED)?.is_some() {
        return Ok(());
    }
    let tx = c.unchecked_transaction()?;
    tx.execute("INSERT OR IGNORE INTO kv (k, v) SELECT ?1 || contact_id, x'01' FROM sessions", [KV_OLD_CONTACT])?;
    st::kv_set(&tx, KV_SEEDED, &[1])?;
    Ok(tx.commit()?)
}

#[uniffi::export]
impl QtClient {
    /// As duas metades deste Public ID ja foram confirmadas? Se nao, antes de lhe enviar alguma
    /// coisa ou de o denunciar: pedir o bundle (`relay_request_fetch_bundle` com
    /// `relay_id_of_public_id`) e chamar `confirm_public_id`.
    pub fn public_id_confirmed(&self, public_id: String) -> Result<bool, QtError> {
        let c = self.lock()?;
        is_confirmed(&c, &public_id)
    }

    /// OS PUBLIC IDS DOS CONTACTOS, como a pessoa os guardou. Chamar ao abrir e sempre que a lista
    /// mudar, antes de `call_contacts_sync` (nunca com uma lista que nao se conseguiu ler). Dai em
    /// diante, para cada contacto so vale esse ID; quem sai da lista volta a ser como os outros.
    pub fn contact_ids_sync(&self, public_ids: Vec<String>) -> Result<(), QtError> {
        let c = self.lock()?;
        let tx = c.unchecked_transaction()?;
        tx.execute("DELETE FROM kv WHERE k LIKE ?1", [format!("{KV_SAVED}%")])?;
        for (dh, sign) in public_ids.iter().filter_map(|p| parse_public_id(p).ok()) {
            st::kv_set(&tx, &format!("{KV_SAVED}{}", hex(&dh)), &sign)?;
        }
        Ok(tx.commit()?)
    }

    /// Antes de esvaziar a outbox: os Public IDs de quem tem la envelopes e falta confirmar, e os dos
    /// contactos com outro ID confirmado. A app passa os dos contactos dela (valem mais do que os
    /// outros); os membros dos grupos e quem esta na chamada de grupo ja estao aqui. Para cada um:
    /// pedir o bundle e `confirm_public_id`.
    pub fn public_ids_to_confirm(&self, contact_public_ids: Vec<String>) -> Result<Vec<String>, QtError> {
        let c = self.lock()?;
        let mut waiting = std::collections::BTreeSet::new();
        for e in st::messages::outbox_all(&c)? {
            let known = signer(&c, &e.contact_id)?.is_some()
                || st::kv_get(&c, &format!("{KV_OLD_CONTACT}{}", e.contact_id))?.is_some()
                || st::load_session(&c, &e.contact_id)?.is_none();
            if !known {
                waiting.insert(e.contact_id);
            }
        }
        for cid in contact_public_ids.iter().filter_map(|p| crate::groups::member_cid(p)) {
            if is_wrong(&c, &cid)? && !crate::history::is_blocked_in(&c, &cid)? {
                waiting.insert(cid);
            }
        }
        if waiting.is_empty() {
            return Ok(Vec::new());
        }
        let mut ids = contact_public_ids;
        ids.extend(crate::client::relock(&self.group_calls).roster());
        ids.extend(crate::groups::members_of_active(&c)?);
        ids.retain(|pid| crate::groups::member_cid(pid).is_some_and(|cid| waiting.remove(&cid)));
        ids.iter().map(|pid| preferred(&c, pid)).collect()
    }

    /// Confirma `public_id` com o bundle que o relay deu para ele. `InvalidBundle`: o ID mistura
    /// duas contas, ou o bundle nao e dele: nao usar este ID. O mesmo erro para um contacto com outro
    /// ID que nao o guardado, e para quem nao e contacto e ja tem outro confirmado.
    ///
    /// Se um contacto tinha outro ID confirmado, a sessao foi aberta com as chaves dele: abre-se uma
    /// nova com este bundle, e o que estava por entregar segue por ela.
    pub fn confirm_public_id(&self, public_id: String, bundle: PeerBundle) -> Result<(), QtError> {
        let (id_pub, sign_pub) = parse_public_id(&public_id)?;
        let v4 = owned_bundle(&id_pub, &sign_pub, &bundle)?;
        identity::verify_bundle_v4(&v4).map_err(|_| QtError::InvalidBundle)?;
        let contact_id = hex(&id_pub);
        let _ = contact_to_identity(&contact_id)?;
        let c = self.lock()?;
        if saved(&c, &contact_id)?.or(signer(&c, &contact_id)?).is_some_and(|s| s != sign_pub) {
            return Err(QtError::InvalidBundle);
        }
        let tx = c.unchecked_transaction()?;
        if is_wrong(&tx, &contact_id)? && st::load_session(&tx, &contact_id)?.is_some() {
            crate::client::drop_session(&tx, &contact_id)?;
            st::kv_set(&tx, &format!("{}{contact_id}", crate::history::KV_RESTART), &[1])?;
            self.open_session(&tx, &id_pub, &sign_pub, &bundle)?;
        }
        set_opens_v3(&tx, &contact_id, bundle.pq_pre_key_id & prekeys::OPENS_SEALED_V3 != 0)?;
        save_signer(&tx, &contact_id, &sign_pub)?;
        Ok(tx.commit()?)
    }
}

/// O bundle, se for mesmo do dono destas duas chaves (falta verificar a assinatura).
pub(crate) fn owned_bundle(id_pub: &[u8; 32], sign_pub: &[u8; 32], bundle: &PeerBundle) -> Result<identity::BundleV4, QtError> {
    if bundle.identity_public != id_pub || bundle.signing_public != sign_pub || bundle.pq_pre_key_public.len() != qt_core::pqxdh::PQ_PUBLIC_KEY_LEN {
        return Err(QtError::InvalidBundle);
    }
    Ok(identity::BundleV4 {
        identity: *id_pub,
        signing: *sign_pub,
        signed_pre_key_id: bundle.signed_pre_key_id,
        signed_pre_key: bundle.signed_pre_key_public.as_slice().try_into().map_err(|_| QtError::InvalidBundle)?,
        created_at: bundle.created_at,
        signature: bundle.signed_pre_key_signature.as_slice().try_into().map_err(|_| QtError::InvalidBundle)?,
        pq_pre_key_id: bundle.pq_pre_key_id,
        pq_pre_key: bundle.pq_pre_key_public.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{peer_bundle_from_relay_bytes, PublicIdentity};
    use std::sync::Arc;

    fn client(name: &str) -> (Arc<QtClient>, PublicIdentity) {
        let p = format!("/tmp/qt_peerids_{name}_{}.sqlite", std::process::id());
        let _ = std::fs::remove_file(&p);
        let c = QtClient::open(p, vec![9; 32]).unwrap();
        let id = c.create_identity().unwrap();
        (c, id)
    }

    fn bundle(c: &QtClient) -> PeerBundle {
        peer_bundle_from_relay_bytes(c.publishable_bundle().unwrap()).unwrap()
    }

    #[test]
    fn a_segunda_metade_do_id_so_se_usa_depois_de_confirmada() {
        let ((a, a_id), (b, b_id), (o, o_id)) = (client("a"), client("b"), client("o"));
        let (a_cid, b_cid) = (hex(&a_id.identity_public), hex(&b_id.identity_public));
        // A abre a sessao com o ID verificado de B: fica logo confirmado.
        a.start_session(b_id.public_id.clone(), bundle(&b)).unwrap();
        assert!(a.public_id_confirmed(b_id.public_id.clone()).unwrap());
        a.send_text(b_cid, "ola".into()).unwrap();
        for i in a.outbox().unwrap() {
            // Confirmado: vai para o endereco provado, mesmo que a app de outro.
            let req = String::from_utf8(a.relay_request_send_item(o_id.relay_id.clone(), i.clone()).unwrap()).unwrap();
            assert!(req.contains(&b_id.relay_id) && !req.contains(&o_id.relay_id));
            b.receive_sealed(i.blob).unwrap();
        }
        // B so tem o ID que A mandou no convite: por confirmar, nada sai nem se denuncia.
        b.send_text(a_cid.clone(), "ola".into()).unwrap();
        let item = b.outbox().unwrap().remove(0);
        let unconfirmed = |r: Result<Vec<u8>, QtError>| assert!(r.unwrap_err().to_string().contains(UNCONFIRMED));
        unconfirmed(b.relay_request_send_item(a_id.relay_id.clone(), item.clone()));
        // Nem com o endereco que veio na lista de uma chamada de grupo.
        unconfirmed(b.relay_request_send_item(a_id.relay_id.clone(), OutboxItem { relay_id: Some(o_id.relay_id.clone()), ..item.clone() }));
        unconfirmed(b.sealed_report(&a_id.public_id, &[], "spam", &[1; 32]));

        // Um ID com a metade de outra conta nao se confirma com o bundle de nenhuma das duas.
        let mixed = format!("qt1:{a_cid}{}", o_id.relay_id);
        for bundle in [bundle(&a), bundle(&o)] {
            assert!(matches!(b.confirm_public_id(mixed.clone(), bundle), Err(QtError::InvalidBundle)));
        }
        // Nem com uma assinatura estragada.
        let mut bad_sig = bundle(&a);
        bad_sig.signed_pre_key_signature[0] ^= 1;
        assert!(matches!(b.confirm_public_id(a_id.public_id.clone(), bad_sig), Err(QtError::InvalidBundle)));
        assert!(!b.public_id_confirmed(a_id.public_id.clone()).unwrap());

        // A app pergunta quem falta; o ID do contacto guardado vale mais do que os outros.
        assert!(a.public_ids_to_confirm(vec![b_id.public_id.clone()]).unwrap().is_empty());
        assert_eq!(b.public_ids_to_confirm(vec![o_id.public_id.clone(), a_id.public_id.clone(), mixed.clone()]).unwrap(), std::slice::from_ref(&a_id.public_id));
        assert!(b.public_ids_to_confirm(vec![]).unwrap().is_empty(), "sem saber o ID nao ha o que pedir");
        b.confirm_public_id(a_id.public_id.clone(), bundle(&a)).unwrap();
        assert!(b.public_ids_to_confirm(vec![a_id.public_id.clone()]).unwrap().is_empty());
        assert!(b.public_id_confirmed(a_id.public_id.clone()).unwrap() && !b.public_id_confirmed(mixed.clone()).unwrap());
        b.relay_request_send_item(a_id.relay_id.clone(), item).unwrap();
        assert!(!b.sealed_report(&a_id.public_id, &[], "spam", &qt_core::primitives::DhKeyPair::generate().public.to_bytes()).unwrap().is_empty());
        unconfirmed(b.sealed_report(&mixed, &[], "spam", &[1; 32]));

        // O aviso a quem se apaga leva o endereco confirmado, mesmo depois de tudo o resto sair.
        b.delete_contact_notify(a_cid, o_id.relay_id).unwrap();
        let notice = b.outbox().unwrap().remove(0);
        let req = String::from_utf8(b.relay_request_send_item(notice.relay_id.clone().unwrap(), notice).unwrap()).unwrap();
        assert!(req.contains(&a_id.relay_id));
        assert!(!b.public_id_confirmed(a_id.public_id).unwrap());
    }

    #[test]
    fn contactos_de_uma_base_antiga_continuam_a_receber() {
        let ((a, a_id), (b, b_id)) = (client("old_a"), client("old_b"));
        a.start_session(b_id.public_id.clone(), bundle(&b)).unwrap();
        a.send_text(hex(&b_id.identity_public), "ola".into()).unwrap();
        for i in a.outbox().unwrap() {
            b.receive_sealed(i.blob).unwrap();
        }
        b.send_text(hex(&a_id.identity_public), "ola".into()).unwrap();
        let item = b.outbox().unwrap().remove(0);
        // Base da 1.1.x: ha sessao e nao ha confirmacoes.
        let c = b.lock().unwrap();
        st::kv_delete(&c, KV_SEEDED).unwrap();
        seed(&c).unwrap();
        drop(c);
        assert!(!b.public_id_confirmed(a_id.public_id.clone()).unwrap());
        let req = String::from_utf8(b.relay_request_send_item(a_id.relay_id.clone(), item).unwrap()).unwrap();
        assert!(req.contains(&a_id.relay_id));
        assert!(b.sealed_report(&a_id.public_id, &[], "spam", &[1; 32]).is_err(), "denunciar exige sempre a confirmacao");
    }

    /// O ID e um bundle com a primeira metade de `who` e tudo o resto, assinatura incluida, de `other`.
    fn mixed_with(who: &PublicIdentity, other: &QtClient) -> (String, PeerBundle) {
        let b = bundle(other);
        let signing = st::load_identity(&other.lock().unwrap()).unwrap().identity_signing;
        let id: [u8; 32] = who.identity_public.clone().try_into().unwrap();
        let spk: [u8; 32] = b.signed_pre_key_public.clone().try_into().unwrap();
        let bytes =
            identity::encode_bundle_v4(&id.into(), &signing, b.signed_pre_key_id, &spk.into(), b.created_at, b.pq_pre_key_id, &b.pq_pre_key_public).unwrap();
        (format!("qt1:{}{}", hex(&id), hex(&b.signing_public)), peer_bundle_from_relay_bytes(bytes).unwrap())
    }

    fn sent_to(c: &QtClient, given: &str) -> Vec<String> {
        let ids = c.outbox().unwrap().into_iter().map(|i| {
            let req = c.relay_request_send_item(given.into(), i)?;
            let v: serde_json::Value = serde_json::from_slice(&req).unwrap();
            Ok(v["SendMessage"]["to"].as_str().unwrap().to_string())
        });
        ids.map(|r: Result<String, QtError>| r.unwrap_or_else(|e| e.to_string())).collect()
    }

    #[test]
    fn para_um_contacto_so_vale_o_id_guardado() {
        let ((a, _), (b, b_id), (o, _)) = (client("s_a"), client("s_b"), client("s_o"));
        let b_cid = hex(&b_id.identity_public);
        let (mixed, forged) = mixed_with(&b_id, &o);
        a.contact_ids_sync(vec![b_id.public_id.clone(), "lixo".into()]).unwrap();
        // Venha de onde vier, o outro ID nem se confirma nem abre sessao.
        assert!(matches!(a.confirm_public_id(mixed.clone(), forged.clone()), Err(QtError::InvalidBundle)));
        assert!(matches!(a.start_session(mixed.clone(), forged.clone()), Err(QtError::InvalidBundle)));
        assert!(a.sealed_report(&mixed, &[], "spam", &[1; 32]).is_err());
        assert!(!a.has_session(b_cid.clone()).unwrap());
        // Numa lista de grupo com o outro ID, a app pede as chaves do guardado.
        let g = a.group_create("Casa".into(), vec![mixed.clone()]).unwrap();
        assert_eq!(a.group_members_needing_session(g.group_id).unwrap(), std::slice::from_ref(&b_id.public_id));
        a.start_session(b_id.public_id.clone(), bundle(&b)).unwrap();
        // Depois de confirmado, tambem nao se substitui.
        assert!(a.confirm_public_id(mixed.clone(), forged.clone()).is_err());
        a.confirm_public_id(b_id.public_id.clone(), bundle(&b)).unwrap();
        a.send_text(b_cid, "ola".into()).unwrap();
        assert!(sent_to(&a, "x").iter().all(|to| *to == b_id.relay_id));
    }

    #[test]
    fn um_contacto_com_outro_id_confirmado_volta_ao_guardado() {
        let ((a, a_id), (b, b_id), (o, o_id)) = (client("w_a"), client("w_b"), client("w_o"));
        let (a_cid, b_cid) = (hex(&a_id.identity_public), hex(&b_id.identity_public));
        // Conhecido so de um grupo: fica o primeiro ID que se confirmou, e outro nao o troca.
        let (mixed, forged) = mixed_with(&b_id, &o);
        let g = a.group_create("Casa".into(), vec![mixed.clone()]).unwrap().group_id;
        a.start_session(mixed.clone(), forged).unwrap();
        assert!(matches!(a.confirm_public_id(b_id.public_id.clone(), bundle(&b)), Err(QtError::InvalidBundle)));
        a.send_text(b_cid.clone(), "um".into()).unwrap();
        a.group_send_text(g, "no grupo".into()).unwrap();
        assert!(sent_to(&a, "x").iter().all(|to| *to == o_id.relay_id));

        // A pessoa adiciona-o com o ID certo: nada mais sai ate se confirmar esse.
        let contacts = vec![b_id.public_id.clone()];
        a.contact_ids_sync(contacts.clone()).unwrap();
        assert!(!a.public_id_confirmed(mixed.clone()).unwrap() && !a.public_id_confirmed(b_id.public_id.clone()).unwrap());
        assert!(sent_to(&a, &b_id.relay_id).iter().all(|e| e.contains(UNCONFIRMED)));
        a.send_text(b_cid.clone(), "dois".into()).unwrap();
        assert_eq!(a.public_ids_to_confirm(contacts.clone()).unwrap(), contacts);
        // Umas chaves que nao sao dele nao mudam nada.
        assert!(a.confirm_public_id(b_id.public_id.clone(), bundle(&o)).is_err());
        assert_eq!(a.public_ids_to_confirm(contacts.clone()).unwrap(), contacts);

        a.confirm_public_id(b_id.public_id.clone(), bundle(&b)).unwrap();
        assert!(a.public_ids_to_confirm(contacts.clone()).unwrap().is_empty());
        assert!(sent_to(&a, "x").iter().all(|to| *to == b_id.relay_id));
        for i in a.outbox().unwrap() {
            b.receive_sealed(i.blob).unwrap();
            a.outbox_sent(i.outbox_id).unwrap();
        }
        let texts = |c: &QtClient, conv: &str| -> Vec<String> {
            c.messages_page(conv.into(), None, 50).unwrap().into_iter().rev().map(|m| m.text).collect()
        };
        assert_eq!(texts(&b, &a_cid), ["um", "dois", "Casa"], "as que faltavam, e o convite do grupo");
        assert_eq!(texts(&a, &b_cid), ["um", "dois"], "o historico fica");
        // E a conversa segue nos dois sentidos.
        b.contact_ids_sync(vec![a_id.public_id.clone()]).unwrap();
        b.send_text(a_cid, "ola".into()).unwrap();
        for i in b.outbox().unwrap() {
            a.receive_sealed(i.blob).unwrap();
        }
        assert_eq!(texts(&a, &b_cid).last().unwrap(), "ola");
        // Sem mais nada por enviar, um estado destes tambem se resolve (ao atualizar a app).
        let (_, forged) = mixed_with(&b_id, &o);
        a.contact_ids_sync(vec![]).unwrap();
        assert!(a.confirm_public_id(mixed, forged).is_err(), "o confirmado fica");
        st::kv_set(&a.lock().unwrap(), &format!("{KV_SIGNER}{b_cid}"), &o_id.signing_public).unwrap();
        a.contact_ids_sync(contacts.clone()).unwrap();
        assert_eq!(a.public_ids_to_confirm(contacts.clone()).unwrap(), contacts);
    }

    /// Um bundle assinado, com a data e a marca que se quiser. As apps ate a 1.3.0 nao poem marca.
    fn bundle_with(c: &QtClient, created_at: u64, mark: u32) -> PeerBundle {
        let c = c.lock().unwrap();
        let ident = st::load_identity(&c).unwrap();
        let (spk, pq) = (prekeys::current_spk_id(&c).unwrap(), prekeys::current_pq_id(&c).unwrap());
        let pq_public = st::load_pq_prekey(&c, pq).unwrap().unwrap().public_key_bytes();
        let b = identity::encode_bundle_v4(
            &ident.identity.public, &ident.identity_signing, spk, &ident.signed_pre_key.public, created_at, pq | mark, &pq_public,
        );
        peer_bundle_from_relay_bytes(b.unwrap()).unwrap()
    }

    fn old_bundle(c: &QtClient) -> PeerBundle {
        bundle_with(c, prekeys::now(), 0)
    }

    /// Entrega o que `from` tem por enviar e devolve os envelopes, tal como o relay os ve.
    fn route(from: &QtClient, to: &QtClient) -> Vec<Vec<u8>> {
        from.prepare_delivery_receipts().unwrap();
        let deliver = |i: OutboxItem| {
            to.receive_sealed(i.blob.clone()).unwrap();
            from.outbox_sent(i.outbox_id).unwrap();
            i.blob
        };
        from.outbox().unwrap().into_iter().map(deliver).collect()
    }

    /// Ha 16 bytes seguidos iguais em dois envelopes? Chega para saber que sao da mesma conversa.
    fn linked(envelopes: &[Vec<u8>]) -> bool {
        let mut seen = std::collections::HashSet::new();
        envelopes.iter().any(|e| {
            let parts: std::collections::HashSet<&[u8]> = e.windows(16).collect();
            let hit = !seen.is_disjoint(&parts);
            seen.extend(parts);
            hit
        })
    }

    fn versions(envelopes: &[Vec<u8>]) -> Vec<u8> {
        let mut v: Vec<u8> = envelopes.iter().map(|e| e[0]).collect();
        v.dedup();
        v
    }

    fn say(c: &QtClient, to: &str, texts: &[&str]) {
        for t in texts {
            c.send_text(to.into(), t.to_string()).unwrap();
        }
    }

    #[test]
    fn os_envelopes_nao_dizem_que_sao_da_mesma_conversa() {
        let ((a, a_id), (b, b_id)) = (client("v3_a"), client("v3_b"));
        let (a_cid, b_cid) = (hex(&a_id.identity_public), hex(&b_id.identity_public));
        a.start_session(b_id.public_id, bundle(&b)).unwrap();
        // Logo desde a primeira, que leva o cabecalho do aperto de mao, e a seguir nos dois sentidos.
        say(&a, &b_cid, &["um", "dois", "tres"]);
        let mut all = route(&a, &b);
        say(&b, &a_cid, &["quatro", "cinco"]);
        all.extend(route(&b, &a));
        say(&a, &b_cid, &["seis", "sete"]);
        all.extend(route(&a, &b));
        assert!(all.len() >= 8);
        assert_eq!(versions(&all), [3]);
        assert!(!linked(&all));
        // Nem estragado num so byte se abre; o verdadeiro continua a abrir.
        say(&a, &b_cid, &["oito"]);
        let last = a.outbox().unwrap().remove(0);
        for i in 0..last.blob.len() {
            let mut t = last.blob.clone();
            t[i] ^= 1;
            assert!(matches!(b.receive_sealed(t), Err(QtError::InvalidEnvelope)), "byte {i}");
        }
        for cut in [0, 1, 32, 33, 60, 92, last.blob.len() - 1] {
            assert!(matches!(b.receive_sealed(last.blob[..cut].to_vec()), Err(QtError::InvalidEnvelope)), "cortado em {cut}");
        }
        b.receive_sealed(last.blob).unwrap();
    }

    #[test]
    fn quem_tem_uma_app_antiga_recebe_o_formato_dela() {
        let ((a, a_id), (b, b_id)) = (client("v2_a"), client("v2_b"));
        let (a_cid, b_cid) = (hex(&a_id.identity_public), hex(&b_id.identity_public));
        a.start_session(b_id.public_id.clone(), old_bundle(&b)).unwrap();
        say(&a, &b_cid, &["um", "dois"]);
        let sent = route(&a, &b);
        assert_eq!(versions(&sent), [2]);
        assert!(linked(&sent), "no formato antigo a chave do ratchet fica a vista");
        say(&b, &a_cid, &["tres"]);
        assert_eq!(versions(&route(&b, &a)), [2], "a sessao foi aberta a moda antiga");

        // B atualiza a app: o bundle novo dele traz a marca, e A passa a fechar tudo. B aprende com A.
        a.confirm_public_id(b_id.public_id, bundle(&b)).unwrap();
        say(&a, &b_cid, &["quatro"]);
        assert_eq!(versions(&route(&a, &b)), [3]);
        say(&b, &a_cid, &["cinco"]);
        assert_eq!(versions(&route(&b, &a)), [3]);

        // B muda para um telemovel com uma app antiga, com uma mensagem ainda a caminho: abre uma
        // sessao nova no formato dela, e o que faltava entregar segue nesse formato.
        say(&a, &b_cid, &["a caminho"]);
        b.delete_contact_inner(a_cid.clone(), None).unwrap();
        b.start_session(a_id.public_id, old_bundle(&a)).unwrap();
        say(&b, &a_cid, &["seis"]);
        assert_eq!(versions(&route(&b, &a)), [2]);
        say(&a, &b_cid, &["sete"]);
        assert_eq!(versions(&route(&a, &b)), [2]);
        let texts: Vec<String> = b.messages_page(a_cid, None, 50).unwrap().into_iter().map(|m| m.text).collect();
        assert!(["a caminho", "sete"].iter().all(|t| texts.iter().any(|x| x == t)), "{texts:?}");
    }

    #[test]
    fn um_relay_nao_consegue_voltar_a_chaves_velhas() {
        let ((a, _), (b, b_id)) = (client("back_a"), client("back_b"));
        let b_cid = hex(&b_id.identity_public);
        let open = |days: u64| {
            crate::client::drop_session(&a.lock().unwrap(), &b_cid).unwrap();
            a.start_session(b_id.public_id.clone(), bundle_with(&b, prekeys::now() - days * 86_400, 0)).map(|_| ())
        };
        // Sem ter visto outro, so conta a idade.
        open(60).unwrap();
        open(91).unwrap_err();
        open(0).unwrap();
        // Uma rotacao atras ainda passa (um relay que voltou de uma copia); mais do que isso, nao.
        open(10).unwrap();
        for _ in 0..2 {
            assert!(matches!(open(20), Err(QtError::InvalidBundle)));
        }
        // A data so conta depois de a assinatura estar verificada.
        crate::client::drop_session(&a.lock().unwrap(), &b_cid).unwrap();
        let mut forged = bundle(&b);
        forged.created_at += 80_000;
        assert!(a.start_session(b_id.public_id.clone(), forged).is_err());
        assert_eq!(st::kv_get(&a.lock().unwrap(), &format!("{KV_BUNDLE_AT}{b_cid}")).unwrap().map(|v| v.len()), Some(8));
        open(13).unwrap();
        // De um contacto apagado nao fica nada.
        a.delete_contact_inner(b_cid.clone(), None).unwrap();
        for k in [KV_BUNDLE_AT, KV_OPENS_V3, KV_SIGNER] {
            assert!(st::kv_get(&a.lock().unwrap(), &format!("{k}{b_cid}")).unwrap().is_none());
        }
        open(20).unwrap();
    }
}
