//! O estado do ratchet: o que se guarda le-se igual ou e recusado, e um erro ao cifrar nao o muda.

use qt_core::primitives::DhKeyPair;
use qt_core::ratchet::{RatchetError, RatchetState};
use x25519_dalek::PublicKey;

// Onde fica cada campo no estado de quem iniciou, antes da primeira resposta.
const DH_PRIVATE: usize = 32;
const DH_PUBLIC: usize = 64;
const HAS_DH_RECV: usize = 96;
const HAS_SENDING: usize = HAS_DH_RECV + 33;
const HAS_RECEIVING: usize = HAS_SENDING + 33;
const SEND_N: usize = HAS_RECEIVING + 1;

fn pair() -> (RatchetState, RatchetState) {
    let spk = DhKeyPair::generate();
    let ad = b"identidades".to_vec();
    let alice = RatchetState::init_as_initiator([7; 32], spk.public).unwrap().with_associated_data(ad.clone()).unwrap();
    let bob = RatchetState::init_as_responder([7; 32], spk).with_associated_data(ad).unwrap();
    (alice, bob)
}

fn with(bytes: &[u8], at: usize, value: u8) -> Option<RatchetState> {
    let mut b = bytes.to_vec();
    assert_ne!(b[at], value);
    b[at] = value;
    RatchetState::from_bytes(&b)
}

#[test]
fn numeros_da_cadeia_esgotados_dao_erro_e_o_estado_fica_igual() {
    let (alice, mut bob) = pair();
    let mut bytes = alice.to_bytes();
    bytes[SEND_N..SEND_N + 4].copy_from_slice(&(u32::MAX - 1).to_be_bytes());
    let mut alice = RatchetState::from_bytes(&bytes).unwrap();
    assert_eq!(alice.encrypt(b"a ultima").unwrap().n, u32::MAX - 1);

    let before = alice.to_bytes();
    for _ in 0..3 {
        assert!(matches!(alice.encrypt(b"mais uma"), Err(RatchetError::ChainExhausted)));
        assert_eq!(alice.to_bytes(), before);
    }
    // Quem recebe um numero assim numa cadeia nova tambem recusa, sem mudar nada.
    let (mut other, _) = pair();
    let mut m = other.encrypt(b"x").unwrap();
    m.n = u32::MAX;
    let before = bob.to_bytes();
    assert!(bob.decrypt(&m).is_err());
    assert_eq!(bob.to_bytes(), before);
}

#[test]
fn so_le_o_formato_exato() {
    let (mut alice, mut bob) = pair();
    let fresh = alice.to_bytes();
    for at in [HAS_DH_RECV, HAS_SENDING, HAS_RECEIVING] {
        for v in 2..=u8::MAX {
            assert!(with(&fresh, at, v).is_none(), "marca {v} em {at}");
        }
    }
    // Uma marca trocada por outra valida desalinha o resto.
    assert!(with(&fresh, HAS_DH_RECV, 0).is_none());
    assert!(with(&fresh, HAS_RECEIVING, 1).is_none());

    // A chave publica tem de ser a da privada.
    for i in 0..32 {
        assert!(with(&fresh, DH_PUBLIC + i, fresh[DH_PUBLIC + i] ^ 0x10).is_none());
    }
    assert!(with(&fresh, DH_PRIVATE + 9, fresh[DH_PRIVATE + 9] ^ 0x10).is_none());

    // Bytes a mais ou a menos, com chaves saltadas e dados associados.
    let msgs: Vec<_> = (0..4).map(|i| alice.encrypt(&[i]).unwrap()).collect();
    bob.decrypt(&msgs[3]).unwrap();
    let full = bob.to_bytes();
    assert_eq!(RatchetState::from_bytes(&full).unwrap().to_bytes(), full);
    let old_format = full.len() - b"identidades".len() - 6;
    for cut in (0..full.len()).filter(|c| *c != old_format) {
        assert!(RatchetState::from_bytes(&full[..cut]).is_none(), "cortado em {cut}");
    }
    let mut longer = full.to_vec();
    longer.push(0);
    assert!(RatchetState::from_bytes(&longer).is_none());
}

#[test]
fn chave_de_ordem_pequena_e_dados_associados_a_mais_sao_recusados() {
    for weak in [[0u8; 32], { let mut one = [0u8; 32]; one[0] = 1; one }] {
        assert!(matches!(RatchetState::init_as_initiator([7; 32], PublicKey::from(weak)), Err(RatchetError::Crypto(_))));
    }
    let largest = pair().0.with_associated_data(vec![1; u16::MAX as usize]).unwrap();
    assert_eq!(RatchetState::from_bytes(&largest.to_bytes()).unwrap().to_bytes(), largest.to_bytes());
    assert!(matches!(
        pair().0.with_associated_data(vec![1; u16::MAX as usize + 1]),
        Err(RatchetError::AssociatedDataTooLong)
    ));
}
