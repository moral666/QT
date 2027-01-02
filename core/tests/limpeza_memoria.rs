//! As chaves nao ficam na memoria que o programa ja devolveu. Um so teste: a vigia e do processo todo.

#[path = "common/heap_watch.rs"]
mod heap_watch;

use heap_watch::left_behind;
use qt_core::primitives::DhKeyPair;
use qt_core::ratchet::RatchetState;
use qt_core::{recovery, x3dh};

const SECRET: [u8; 32] = *b"segredo de teste, com 32 bytes!!";

/// Chaves saltadas de um estado sem dados associados: [32 pub][4 n][32 chave] cada, e 6 bytes no fim.
fn skipped(state: &RatchetState) -> Vec<[u8; 32]> {
    let b = state.to_bytes();
    let n = state.skipped_key_count();
    b[b.len() - 6 - n * 68..b.len() - 6].chunks(68).map(|e| e[36..].try_into().unwrap()).collect()
}

#[test]
fn chaves_limpas_da_memoria_devolvida() {
    // A vigia funciona: um bloco por limpar conta.
    assert_eq!(left_behind(&[SECRET], || SECRET.to_vec()), 1);

    // Estado da sessao: gravar, ler e largar (tambem quando os bytes estao estragados).
    let spk = DhKeyPair::generate();
    let spk_private = spk.private.to_bytes();
    let state = RatchetState::init_as_responder(SECRET, spk.clone());
    assert_eq!(left_behind(&[SECRET, spk_private], || RatchetState::from_bytes(&state.to_bytes()).unwrap()), 0);
    let bytes = state.to_bytes();
    assert_eq!(left_behind(&[SECRET, spk_private], || RatchetState::from_bytes(&bytes[..bytes.len() - 1]).is_none()), 0);

    // Chaves saltadas: a lista cresce, encolhe a meio e larga-se, sem deixar copias.
    let mut alice = RatchetState::init_as_initiator(SECRET, spk.public).unwrap();
    let mut bob = RatchetState::init_as_responder(SECRET, spk);
    let msgs: Vec<_> = (0..60).map(|i| alice.encrypt(&[i]).unwrap()).collect();
    bob.decrypt(&msgs[8]).unwrap();
    let keys = skipped(&bob);
    assert_eq!(keys.len(), 8);
    let n = left_behind(&[keys[0], keys[3], keys[7]], || {
        for i in [3, 40, 7, 59, 0, 20] {
            assert_eq!(bob.decrypt(&msgs[i]).unwrap(), [i as u8]);
        }
        drop(bob);
    });
    assert_eq!(n, 0);

    // X3DH: nem o segredo nem as pecas dele.
    let (me, my_spk, my_opk, them, eph) =
        (DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate());
    let respond = || x3dh::x3dh_respond(&me, &my_spk, Some(&my_opk), &them.public, &eph.public).unwrap();
    let dh = |a: &DhKeyPair, b: &DhKeyPair| a.private.diffie_hellman(&b.public).to_bytes();
    let parts = [respond(), dh(&my_spk, &them), dh(&me, &eph), dh(&my_spk, &eph), dh(&my_opk, &eph)];
    assert_eq!(left_behind(&parts, respond), 0);

    // Palavras da recuperacao.
    let words = recovery::words_of(&[0x5A; 16]);
    let phrase = words.join(" ");
    let start: [u8; 32] = phrase.as_bytes()[..32].try_into().unwrap();
    assert_eq!(left_behind(&[start], || recovery::entropy_of(&words).unwrap()), 0);

    #[cfg(feature = "pq")]
    {
        pqxdh_v1();
        pqxdh_v2();
    }
}

#[cfg(feature = "pq")]
fn pqxdh_v1() {
    use qt_core::primitives::SigningKeyPair;
    use qt_core::pqxdh::{pqxdh_initiate, pqxdh_respond, sign_pre_key, PqPreKeyBundle, PqPreKeyPair};
    let (alice, bob, spk, opk) = (DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate());
    let (signing, pq) = (SigningKeyPair::generate(), PqPreKeyPair::generate());
    let bundle = PqPreKeyBundle {
        identity_key: bob.public,
        identity_signing_key: signing.verifying_key,
        signed_pre_key: spk.public,
        signed_pre_key_signature: sign_pre_key(&signing, &bob.public, &spk.public, &pq.public_key_bytes()),
        pq_pre_key: pq.encapsulation_key.clone(),
        one_time_pre_key: Some(opk.public),
    };
    let init = pqxdh_initiate(&alice, &bundle).unwrap();
    let dh1 = spk.private.diffie_hellman(&alice.public).to_bytes();
    assert_eq!(left_behind(&[dh1], || pqxdh_initiate(&alice, &bundle).unwrap().shared_secret), 0);
    let respond = || pqxdh_respond(&bob, &spk, &pq, Some(&opk), &alice.public, &init.ephemeral_public, &init.pq_ciphertext).unwrap();
    assert_eq!(respond(), init.shared_secret);
    assert_eq!(left_behind(&[init.shared_secret, dh1], respond), 0);
}

/// O das apps: com e sem one-time prekey, dos dois lados, e quando falha a meio.
#[cfg(feature = "pq")]
fn pqxdh_v2() {
    use qt_core::identity::{encode_bundle_v4, parse_bundle_v4};
    use qt_core::primitives::SigningKeyPair;
    use qt_core::pqxdh::{pqxdh_initiate_v2, pqxdh_respond_v2, PqPreKeyPair};
    use x25519_dalek::PublicKey;
    let (alice, bob, spk, opk) = (DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate(), DhKeyPair::generate());
    let (signing, pq) = (SigningKeyPair::generate(), PqPreKeyPair::generate());
    let bundle = encode_bundle_v4(&bob.public, &signing, 1, &spk.public, 1, 1, &pq.public_key_bytes()).unwrap();
    let bundle = parse_bundle_v4(&bundle).unwrap();
    let dh = |a: &DhKeyPair, b: &PublicKey| a.private.diffie_hellman(b).to_bytes();
    let dh1 = dh(&spk, &alice.public);

    for one_time in [None, Some(&opk)] {
        let initiate = || pqxdh_initiate_v2(&alice, &bundle, one_time.map(|k| &k.public)).unwrap();
        assert_eq!(left_behind(&[dh1], || initiate().shared_secret), 0);
        let init = initiate();
        let respond =
            || pqxdh_respond_v2(&bob, &spk, &pq, one_time, &alice.public, &init.ephemeral_public, &init.pq_ciphertext).unwrap();
        assert_eq!(respond(), init.shared_secret);
        let eph = &init.ephemeral_public;
        let parts = [init.shared_secret, dh1, dh(&bob, eph), dh(&spk, eph), dh(&opk, eph)];
        assert_eq!(left_behind(&parts, respond), 0);
    }
    // Uma one-time prekey de ordem pequena: recusada depois de ja haver tres saidas DH.
    let weak = PublicKey::from([0; 32]);
    assert_eq!(left_behind(&[dh1], || pqxdh_initiate_v2(&alice, &bundle, Some(&weak)).is_err()), 0);
}
