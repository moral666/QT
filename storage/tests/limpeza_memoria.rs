//! Gravar e ler chaves nao deixa copias na memoria que o programa ja devolveu. Um so teste: a
//! vigia e do processo todo.

#[path = "../../core/tests/common/heap_watch.rs"]
mod heap_watch;

use heap_watch::left_behind;
use qt_core::primitives::{DhKeyPair, SigningKeyPair};
use qt_core::ratchet::RatchetState;
use qt_storage::*;

#[test]
fn gravar_e_ler_chaves_nao_deixa_copias() {
    let path = std::env::temp_dir().join(format!("qt_limpeza_{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut c = open_database_with_key(path.to_str().unwrap(), &[7; 32]).unwrap();

    let id = StoredIdentity {
        identity: DhKeyPair::generate(),
        identity_signing: SigningKeyPair::generate(),
        signed_pre_key: DhKeyPair::generate(),
        one_time_pre_key: DhKeyPair::generate(),
    };
    let keys = [
        id.identity.private.to_bytes(),
        id.identity_signing.to_bytes(),
        id.signed_pre_key.private.to_bytes(),
        id.one_time_pre_key.private.to_bytes(),
    ];
    let n = left_behind(&keys, || {
        save_identity(&c, &id).unwrap();
        let back = load_identity(&c).unwrap();
        assert_eq!((back.identity.public, back.signed_pre_key.public), (id.identity.public, id.signed_pre_key.public));
        assert_eq!(back.identity_signing.verifying_key, id.identity_signing.verifying_key);
        assert_eq!(back.one_time_pre_key.public, id.one_time_pre_key.public);
    });
    assert_eq!(n, 0, "identidade");

    let secret = [0xA7; 32];
    let state = RatchetState::init_as_responder(secret, id.signed_pre_key.clone());
    let n = left_behind(&[secret, keys[2]], || {
        save_session(&c, "contacto", &state).unwrap();
        load_session(&c, "contacto").unwrap().unwrap()
    });
    assert_eq!(n, 0, "sessao");

    let n = left_behind(&keys[3..], || {
        save_one_time_prekey(&c, 5, &id.one_time_pre_key).unwrap();
        load_one_time_prekey(&c, 5).unwrap();
        take_one_time_prekey(&mut c, 5).unwrap();
        save_noise_static(&c, &keys[3]).unwrap();
        load_noise_static(&c).unwrap().unwrap()
    });
    assert_eq!(n, 0, "prekeys");
    let _ = std::fs::remove_file(path);
}
