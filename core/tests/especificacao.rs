//! Abre a primeira mensagem de uma conversa feita por core/tests/vetores/primeira_mensagem.py, que so
//! conhece a especificacao (docs/protocol-spec.md) e usa outras bibliotecas.

use qt_core::identity::session_associated_data;
use qt_core::pqxdh::{pq_ciphertext_from_bytes, pqxdh_respond_v2, PqPreKeyPair};
use qt_core::primitives::DhKeyPair;
use qt_core::ratchet::{EncryptedMessage, RatchetState};
use qt_core::sealed_sender::open_envelope;
use x25519_dalek::{PublicKey, StaticSecret};

fn valor(nome: &str) -> Vec<u8> {
    let texto = include_str!("vetores/primeira_mensagem.txt");
    let linha = texto.lines().find_map(|l| l.strip_prefix(nome)?.strip_prefix(' ')).unwrap();
    hex::decode(linha).unwrap()
}

fn publica(b: &[u8]) -> PublicKey {
    PublicKey::from(<[u8; 32]>::try_from(b).unwrap())
}

fn par(nome: &str) -> DhKeyPair {
    let private = StaticSecret::from(<[u8; 32]>::try_from(valor(nome)).unwrap());
    DhKeyPair { public: PublicKey::from(&private), private }
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes(b.try_into().unwrap())
}

#[test]
fn uma_mensagem_feita_so_com_a_especificacao_abre() {
    let (identidade, signed_prekey, one_time) = (par("identidade_b"), par("signed_prekey_b"), par("one_time_prekey_b"));
    let ml_kem = PqPreKeyPair::from_bytes(&valor("ml_kem_b")).unwrap();

    // O envelope selado v3: a versao, e o resto fechado para quem recebe.
    let selado = valor("selado");
    assert_eq!(selado[0], 3);
    let (remetente, envelope) = open_envelope(&identidade, &selado[1..]).unwrap();
    assert_eq!(remetente.to_bytes().to_vec(), valor("identidade_publica_a"));

    // O envelope v3: o cabecalho PQXDH v2 e a mensagem do ratchet.
    assert_eq!(envelope[..2], [3, 2]);
    let (cabecalho, mensagem) = envelope[2..].split_at(32 + 12 + 1088);
    assert_eq!((be32(&cabecalho[32..36]), be32(&cabecalho[36..40]), be32(&cabecalho[40..44])), (77, 5, 4));
    let segredo = pqxdh_respond_v2(
        &identidade,
        &signed_prekey,
        &ml_kem,
        Some(&one_time),
        &remetente,
        &publica(&cabecalho[..32]),
        &pq_ciphertext_from_bytes(&cabecalho[44..]).unwrap(),
    )
    .unwrap();
    assert_eq!(segredo.to_vec(), valor("segredo"));

    let dados = session_associated_data(&remetente, &identidade.public);
    let mut ratchet = RatchetState::init_as_responder(segredo, signed_prekey).with_associated_data(dados).unwrap();
    let mensagem = EncryptedMessage {
        dh_public: publica(&mensagem[..32]),
        pn: be32(&mensagem[32..36]),
        n: be32(&mensagem[36..40]),
        ciphertext: mensagem[40..].to_vec(),
    };
    assert_eq!(ratchet.decrypt(&mensagem).unwrap(), valor("conteudo"));
}
