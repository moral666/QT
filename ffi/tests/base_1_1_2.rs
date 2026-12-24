//! Uma base de dados da app 1.1.2 abre na versao atual sem perder nada, e a conversa continua.
//!
//! `bases/*.sql` foram geradas com o codigo da 1.1.2: Alice e Bob a meio de uma conversa, com um
//! grupo comum, outro de que o Bob ja saiu, uma foto por descarregar e duas mensagens da Alice
//! ainda na fila de saida. As chaves la dentro sao so destes testes.

use qt_ffi::history::*;
use qt_ffi::*;
use qt_storage::rusqlite::Connection;
use std::collections::BTreeMap;
use std::sync::Arc;

const KEY: [u8; 32] = [7; 32];
const ALICE: &str = "qt1:d8f7667a889975312fce664e94814565ca70f7934d1305d3969adc5c97856d06b5b8d69f1624639c80b1a666b7f5651f13794a390a79856b805413383bb309f0";
const BOB: &str = "qt1:758661a26ec878de68c3823b5c443730cd39c5c9841801c9e3f2fd6420faed534608623c89bd4e7527cd73543ac783071f792f4f86cc12e90f62e9afa3d314c7";
const FAMILY: &str = "5f0aff24fc7381147d3bc9311917f159";
const OLD_GROUP: &str = "efb69d583f277d0f2a143a974dd5a8c0";
/// O numero de seguranca que a 1.1.2 mostrava aos dois.
const SAFETY: &str = "41779 21984 81577 24870 55888 83427 51092 76675 10521 18794 95063 79095";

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
        let mut stmt = c.prepare(&format!("SELECT * FROM {t}")).unwrap();
        let n = stmt.column_count();
        let rows = stmt.query_map([], |r| Ok((0..n).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join(","))).unwrap();
        tables.insert(t, rows.map(|r| r.unwrap()).collect());
    }
    let mut stmt = c.prepare("SELECT k, v FROM kv").unwrap();
    let kv = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().map(|r| r.unwrap()).collect();
    (tables, kv)
}

fn restore(name: &str, sql: &str) -> String {
    let path = format!("/tmp/qt_base112_{name}_{}.sqlite", std::process::id());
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

fn route(from: &QtClient, to: &QtClient) {
    from.prepare_delivery_receipts().unwrap();
    for i in from.outbox().unwrap() {
        to.receive_sealed(i.blob).unwrap();
        from.outbox_sent(i.outbox_id).unwrap();
    }
}

#[test]
fn base_da_1_1_2_abre_sem_perder_nada() {
    let (pa, pb) = (restore("alice", include_str!("bases/alice_1_1_2.sql")), restore("bob", include_str!("bases/bob_1_1_2.sql")));
    let before = [contents(&pa), contents(&pb)];
    // Abrir duas vezes: a segunda ja encontra tudo feito.
    drop((open(&pa), open(&pb)));
    let (a, b) = (open(&pa), open(&pb));
    for (path, (tables, kv)) in [&pa, &pb].into_iter().zip(&before) {
        let (tables_now, kv_now) = contents(path);
        assert_eq!(&tables_now, tables, "tabelas iguais, com as mesmas linhas");
        assert!(kv.iter().all(|(k, v)| kv_now.get(k) == Some(v)), "nada saiu nem mudou no kv");
    }

    let (ac, bc) = (cid(ALICE), cid(BOB));
    assert_eq!(a.export_public_identity().unwrap().public_id, ALICE);
    assert_eq!(a.safety_number(BOB.into()).unwrap(), SAFETY);
    assert_eq!(b.safety_number(ALICE.into()).unwrap(), SAFETY);
    assert_eq!(texts(&a, &bc), ["olá", "olá Alice", "📷 Foto", "por enviar"]);
    assert_eq!(texts(&a, &format!("g:{FAMILY}")), ["no grupo", "por enviar no grupo"]);
    let reacted: Vec<_> = a.messages_page(bc.clone(), None, 50).unwrap().into_iter().filter(|m| !m.reactions.is_empty()).map(|m| m.text).collect();
    assert_eq!(reacted.len(), 1);
    assert_eq!(a.attachments_pending_download().unwrap().len(), 1, "o Bob ja era contacto");

    // O que ficou na fila segue, sem confirmar outra vez um contacto antigo, e o Bob le.
    let out = a.outbox().unwrap();
    assert_eq!(out.len(), 2);
    let relay = relay_id_of_public_id(BOB.into()).unwrap();
    assert!(String::from_utf8(a.relay_request_send_item(relay.clone(), out[0].clone()).unwrap()).unwrap().contains(&relay));
    route(&a, &b);
    assert_eq!(texts(&b, &ac).last().unwrap(), "por enviar");
    assert_eq!(texts(&b, &format!("g:{FAMILY}")), ["no grupo", "por enviar no grupo"]);
    // E a conversa continua nos dois sentidos, a dois e no grupo.
    b.send_text(ac.clone(), "recebido".into()).unwrap();
    b.group_send_text(FAMILY.into(), "recebido no grupo".into()).unwrap();
    route(&b, &a);
    assert_eq!(texts(&a, &bc).last().unwrap(), "recebido");
    assert_eq!(texts(&a, &format!("g:{FAMILY}")).last().unwrap(), "recebido no grupo");
    assert_eq!(a.messages_page(bc, None, 2).unwrap()[1].status, MessageStatus::Delivered);

    // O grupo de que o Bob ja tinha saido na 1.1.2: agora so volta se ele aceitar.
    route(&a, &b);
    let members = [(ALICE, true), (BOB, false)].map(|(p, admin)| groups::GroupMemberInput { public_id: p.into(), admin }).to_vec();
    a.group_update(OLD_GROUP.into(), "Antigo".into(), members).unwrap();
    route(&a, &b);
    assert!(!b.group(OLD_GROUP.into()).unwrap().unwrap().active);
    assert!(b.group_accept(OLD_GROUP.into(), ac).unwrap().active);
}
