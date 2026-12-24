//! Os pedidos de apagar a conta e a copia levam a assinatura da propria conta
//! (`qt_core::removal`), que os outros relays confirmam sem conhecer a conta.

use qt_core::removal::{verify, Removal};
use qt_ffi::*;

fn unhex<const N: usize>(h: &str) -> [u8; N] {
    let v: Vec<u8> = (0..h.len() / 2).map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).unwrap()).collect();
    v.try_into().unwrap()
}

#[test]
fn pedidos_de_apagar_vao_assinados_pela_conta() {
    let db = std::env::temp_dir().join(format!("qt_apagar_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db);
    let c = QtClient::open(db.to_string_lossy().into_owned(), vec![7; 32]).unwrap();
    c.create_identity().unwrap();
    let id = c.relay_user_id().unwrap();
    let conta: [u8; 32] = unhex(&id);

    let v: serde_json::Value = serde_json::from_slice(&c.relay_request_delete_account().unwrap()).unwrap();
    let p = &v["DeleteAccount"];
    assert_eq!(p["user_id"], id.as_str());
    let (at, sig) = (p["at_ms"].as_u64().unwrap(), unhex(p["sig"].as_str().unwrap()));
    assert!(verify(Removal::Account, &conta, at, &sig));

    let v: serde_json::Value = serde_json::from_slice(&c.relay_request_backup_delete_signed().unwrap()).unwrap();
    let p = &v["BackupDeleteSigned"];
    let (at, sig) = (p["at_ms"].as_u64().unwrap(), unhex(p["sig"].as_str().unwrap()));
    assert!(verify(Removal::Backup, &conta, at, &sig) && !verify(Removal::Account, &conta, at, &sig));
    // O pedido antigo continua, para um relay por atualizar.
    assert_eq!(c.relay_request_backup_delete().unwrap(), br#""BackupDelete""#);
}
