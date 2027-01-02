//! Uma base de dados da app 1.2.0 abre na versao atual sem perder nada, e a conversa continua.
//!
//! `bases/*_1_2_0.sql` foram geradas com o codigo da 1.2.0: Alice e Bob a meio de uma conversa, com
//! um grupo comum, outro de que o Bob ja saiu, um terceiro de que o Bob so tem uma mensagem (a lista
//! ainda esta na fila da Alice), e a Carol, contacto da Alice cuja sessao foi aberta com um Public
//! ID que nao e o dela. As chaves la dentro sao so destes testes.

use qt_ffi::history::*;
use qt_ffi::registration::RegistrationState;
use qt_ffi::*;
use qt_storage::rusqlite::Connection;
use std::collections::BTreeMap;
use std::sync::Arc;

const KEY: [u8; 32] = [7; 32];
const ALICE: &str = "qt1:24ab4e3875d6418d003f135c9843504841dfdf81586995b3ac9788c54345fa169254caadc7ac0ce89a8b1a0e1bee21a5e5ca34cc7883ab95bad7be7852d109ac";
const BOB: &str = "qt1:dec3027263233aa6a82e472c2207aa2023da835a707ae51870a8ba1a5caae02e66bfb389e35bcf5711fcbf7ae7197841f52e62711fc5a327cc6809b2a8d9deb4";
const CAROL: &str = "qt1:4ea1cd9cf21d26ab2cf5d92bfcef640813e1d316afad68e6cbd188f4f5c1c94c63a8a6f8daf43a4ae9512f9e1602f911c36d8cf4ac23c6412dac68fdd5506004";
const FAMILY: &str = "7ac35d89de1f028b2f7a2f42e9ccd838";
const OLD_GROUP: &str = "18bc378dc639a88a572a4fac91e2faa7";
const NEW_GROUP: &str = "e6228c027a579ab977155f273c70a315";
/// O numero de seguranca que a 1.2.0 mostrava aos dois.
const SAFETY: &str = "08132 34168 94886 57778 03123 52486 40963 23897 52977 34607 43927 11777";

fn cid(public_id: &str) -> String {
    public_id[4..68].to_string()
}

fn raw(path: &str) -> Connection {
    let c = Connection::open(path).unwrap();
    c.execute_batch(&format!("PRAGMA key = \"x'{}'\";", "07".repeat(32))).unwrap();
    c
}

/// Tudo o que esta na base, menos o `kv` (que ganha entradas novas): tabela -> linhas.
fn contents(path: &str) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, Vec<u8>>) {
    let c = raw(path);
    let mut tables = BTreeMap::new();
    let names: Vec<String> =
        c.prepare("SELECT name FROM sqlite_master WHERE type = 'table'").unwrap().query_map([], |r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    for t in names.into_iter().filter(|t| t != "kv") {
        // As one-time prekeys ganham a coluna com a hora do lote; o que ja tinham fica igual.
        let columns = if t == "one_time_prekeys" { "id, private" } else { "*" };
        let mut stmt = c.prepare(&format!("SELECT {columns} FROM {t}")).unwrap();
        let n = stmt.column_count();
        let rows = stmt.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join(","))).unwrap();
        tables.insert(t, rows.map(|r| r.unwrap()).collect());
    }
    let mut stmt = c.prepare("SELECT k, v FROM kv").unwrap();
    let kv = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
    (tables, kv)
}

fn restore(name: &str, sql: &str) -> String {
    let path = format!("/tmp/qt_base120_{name}_{}.sqlite", std::process::id());
    for f in [path.clone(), format!("{path}-wal"), format!("{path}-shm")] {
        let _ = std::fs::remove_file(f);
    }
    raw(&path).execute_batch(sql).unwrap();
    path
}

fn open(path: &str) -> Arc<QtClient> {
    QtClient::open(path.into(), KEY.to_vec()).unwrap()
}

fn texts(c: &QtClient, conv: &str) -> Vec<String> {
    c.messages_page(conv.into(), None, 50).unwrap().into_iter().rev().map(|m| m.text).collect()
}

fn route(from: &QtClient, to: &QtClient, to_pid: &str) {
    from.prepare_delivery_receipts().unwrap();
    for i in from.outbox().unwrap().into_iter().filter(|i| i.contact_id == cid(to_pid)) {
        to.receive_sealed(i.blob).unwrap();
        from.outbox_sent(i.outbox_id).unwrap();
    }
}

fn bundle(c: &QtClient) -> PeerBundle {
    peer_bundle_from_relay_bytes(c.publishable_bundle().unwrap()).unwrap()
}

#[test]
fn base_da_1_2_0_abre_sem_perder_nada() {
    let (pa, pb, pc) = (
        restore("alice", include_str!("bases/alice_1_2_0.sql")),
        restore("bob", include_str!("bases/bob_1_2_0.sql")),
        restore("carol", include_str!("bases/carol_1_2_0.sql")),
    );
    let before = [contents(&pa), contents(&pb), contents(&pc)];
    // Abrir duas vezes: a segunda ja encontra tudo feito.
    drop((open(&pa), open(&pb), open(&pc)));
    let (a, b, c) = (open(&pa), open(&pb), open(&pc));
    for (path, (tables, kv)) in [&pa, &pb, &pc].into_iter().zip(&before) {
        let (tables_now, kv_now) = contents(path);
        assert_eq!(&tables_now, tables, "tabelas iguais, com as mesmas linhas");
        // As mensagens a espera da lista de um grupo ganham data; o resto fica como estava.
        for (k, v) in kv {
            assert!(kv_now.get(k).is_some_and(|now| now == v || (k.starts_with("gpend:") && now.ends_with(v))), "{k}");
        }
    }

    let (ac, bc, cc) = (cid(ALICE), cid(BOB), cid(CAROL));
    assert_eq!(a.export_public_identity().unwrap().public_id, ALICE);
    assert_eq!(a.safety_number(BOB.into()).unwrap(), SAFETY);
    assert_eq!(b.safety_number(ALICE.into()).unwrap(), SAFETY);
    assert_eq!(texts(&a, &bc), ["olá", "olá Alice", "por enviar"]);
    assert_eq!(texts(&a, &format!("g:{FAMILY}")), ["no grupo"]);
    let reacted: Vec<_> = a.messages_page(bc.clone(), None, 50).unwrap().into_iter().filter(|m| !m.reactions.is_empty()).map(|m| m.text).collect();
    assert_eq!(reacted.len(), 1);
    assert!(a.is_blocked("ab".repeat(32)).unwrap());
    assert!(a.recovery_enabled().unwrap());
    // Uma conta que ja existia nao aparece como por registar.
    assert_eq!(a.registration_state().unwrap(), RegistrationState::Done);

    // O que ficou na fila segue e o Bob le, com a mensagem que esperava pela lista do grupo.
    route(&a, &b, BOB);
    assert_eq!(texts(&b, &ac).last().unwrap(), "por enviar");
    assert_eq!(texts(&b, &format!("g:{NEW_GROUP}")), ["antes da lista"]);
    b.send_text(ac.clone(), "recebido".into()).unwrap();
    b.group_send_text(FAMILY.into(), "recebido no grupo".into()).unwrap();
    route(&b, &a, ALICE);
    assert_eq!(texts(&a, &bc).last().unwrap(), "recebido");
    assert_eq!(texts(&a, &format!("g:{FAMILY}")).last().unwrap(), "recebido no grupo");
    assert_eq!(a.messages_page(bc, None, 2).unwrap()[1].status, MessageStatus::Delivered);
    assert!(!b.group(OLD_GROUP.into()).unwrap().unwrap().active);

    // A Carol: a app diz que IDs guardou, volta a perguntar por ela e a mensagem segue.
    let contacts = vec![BOB.to_string(), CAROL.to_string()];
    a.contact_ids_sync(contacts.clone()).unwrap();
    assert_eq!(a.public_ids_to_confirm(contacts.clone()).unwrap(), [CAROL]);
    assert_eq!(texts(&a, &cc), ["para a Carol"]);
    a.confirm_public_id(CAROL.into(), bundle(&c)).unwrap();
    assert!(a.public_ids_to_confirm(contacts).unwrap().is_empty());
    assert_eq!(texts(&a, &cc), ["para a Carol"], "o historico fica");
    route(&a, &c, CAROL);
    assert_eq!(texts(&c, &ac), ["para a Carol"]);
    c.send_text(ac, "chegou".into()).unwrap();
    route(&c, &a, ALICE);
    assert_eq!(texts(&a, &cc), ["para a Carol", "chegou"]);
}
