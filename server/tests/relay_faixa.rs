//! Segunda faixa de contas novas: com a normal cheia, a app que manda `pow_max` recebe quantos bits
//! tem de provar e entra com eles. Um so teste: as quotas normais sao de todo o processo.
//!
//! As provas maiores vem ja feitas (demoram), para as chaves `[n; 32]`.
//!
//! Precisa de um Redis em 127.0.0.1:6379.

mod common;

use common::{valid_bundle, TestRelay};
use qt_core::pow::{pow_bits, pow_light_solve, pow_light_verify, pow_solve, POW_BITS, POW_LIGHT_BITS};
use qt_core::primitives::SigningKeyPair;
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::faixa::{Faixa, FaixaConfig};
use qt_server::limits::Rate;
use qt_server::protocol::*;
use qt_server::{Relogio, ServerConfig};
use std::sync::Arc;
use std::time::Duration;

/// `(n, bits, prova, prova leve de 24 bits)`.
const PROVAS: &[(u8, u32, u64, u64)] = &[
    (1, 9, 331, 3303641),
    (2, 9, 591, 10183822),
    (3, 9, 509, 677838),
    (4, 9, 3870, 8182134),
    (5, 12, 1259, 7511763),
    (6, 7, 145, 6969006),
    (7, 0, 0, 31952407),
    (8, 0, 1, 1054004),
    (9, 2, 0, 10886025),
    (10, 2, 0, 27930799),
    (12, 7, 146, 56630293),
];

struct Prova {
    chave: SigningKeyPair,
    pow: u64,
    leve: u64,
}

fn feita(n: u8, bits: u32) -> Prova {
    let (_, tem, pow, leve) = *PROVAS.iter().find(|p| p.0 == n).unwrap();
    let chave = SigningKeyPair::from_bytes(&[n; 32]);
    let publica = chave.verifying_key.to_bytes();
    assert_eq!((tem, pow_bits(&publica, pow)), (bits, Some(bits)), "prova {n}");
    assert!(pow_light_verify(&publica, pow, leve, BIGGER_POW_LIGHT_BITS).is_some(), "prova leve {n}");
    Prova { chave, pow, leve }
}

/// A prova que as apps de hoje fazem, numa conta acabada de criar.
fn normal() -> Prova {
    loop {
        let chave = SigningKeyPair::generate();
        let publica = chave.verifying_key.to_bytes();
        let pow = pow_solve(&publica, POW_BITS).unwrap();
        let leve = pow_light_solve(&publica, pow, POW_LIGHT_BITS).unwrap();
        // Por acaso, 1 em cada 16 provas leves chega aos bits da segunda faixa: essa nao e normal.
        if pow_light_verify(&publica, pow, leve, BIGGER_POW_LIGHT_BITS).is_none() {
            return Prova { chave, pow, leve };
        }
    }
}

async fn registar(relay: &TestRelay, p: &Prova, pow_light: Option<u64>, pow_max: Option<u32>) -> String {
    let n = qt_transport::generate_static_keypair().unwrap();
    let mut c = RelayClient::connect(&relay.url, n.private, p.chave.to_bytes(), RelayConfig::default()).await.unwrap();
    let msg = ClientMessage::RegisterPreKeyBundle {
        user_id: user_id_from_signing_public(&p.chave.verifying_key.to_bytes()),
        bundle_bytes: valid_bundle(&p.chave, 1),
        pow: Some(p.pow),
        pow_light,
        pow_max,
        one_time_pre_keys: None,
    };
    match c.request(msg).await.unwrap() {
        ServerMessage::Ack => "ok".into(),
        ServerMessage::Error { reason } => reason,
        other => panic!("{other:?}"),
    }
}

/// Como a app que conhece a segunda faixa, a aceitar ate `max` bits.
async fn com_max(relay: &TestRelay, p: &Prova, max: u32) -> String {
    registar(relay, p, Some(p.leve), Some(max)).await
}

/// Uma quota que nao volta a encher.
fn fixa(burst: u32) -> Rate {
    Rate { burst, per_minute: 0 }
}

fn faixa(contas: Rate, provas: Rate) -> (Arc<Faixa>, Relogio) {
    let relogio = Relogio::default();
    (Arc::new(Faixa::nova(FaixaConfig { contas, provas, relogio: relogio.clone() })), relogio)
}

#[tokio::test]
async fn com_a_faixa_normal_cheia_entra_quem_faz_uma_prova_maior() {
    // Uma so conta nova pela faixa normal e quatro pela outra: cada uma sobe um bit.
    let (f, relogio) = faixa(fixa(4), Rate { burst: 120, per_minute: 600 });
    let cheio = ServerConfig { new_accounts: fixa(1), faixa: f, ..ServerConfig::default() };
    let relay = TestRelay::start(cheio.clone()).await;
    let primeira = normal();
    assert_eq!(com_max(&relay, &primeira, 12).await, "ok", "com lugar na normal ninguem faz mais do que hoje");

    // As apps de hoje, com e sem prova leve: a resposta de sempre.
    let conta = normal();
    assert_eq!(registar(&relay, &conta, Some(conta.leve), None).await, NO_NEW_ACCOUNTS);
    assert_eq!(registar(&relay, &conta, None, None).await, NO_NEW_ACCOUNTS);
    // A mesma prova, de uma app que aceita fazer mais: so se aceitar o bastante.
    assert_eq!(com_max(&relay, &conta, 8).await, NO_NEW_ACCOUNTS);
    assert_eq!(com_max(&relay, &conta, 12).await, bigger_pow(9));
    // Quem ja tem conta nao gasta nada disto.
    assert_eq!(registar(&relay, &primeira, None, None).await, "ok");

    assert_eq!(com_max(&relay, &feita(1, 9), 12).await, "ok");
    // A prova de outra conta nao serve, nem uma mais pequena do que a pedida.
    let segunda = feita(2, 9);
    let copiada = Prova { chave: SigningKeyPair::generate(), pow: segunda.pow, leve: segunda.leve };
    assert_eq!(com_max(&relay, &copiada, 12).await, POW_REQUIRED);
    assert_eq!(com_max(&relay, &feita(6, 7), 12).await, bigger_pow(10));
    // Provas erradas nao param a faixa.
    for (n, bits) in [(7, 0), (8, 0), (9, 2), (10, 2)] {
        for _ in 0..3 {
            assert_eq!(com_max(&relay, &feita(n, bits), 12).await, POW_REQUIRED);
        }
    }
    // Agora pedem-se 10 bits, mas uma prova de 9 pedida ha pouco ainda serve. Onze minutos depois, nao.
    assert_eq!(com_max(&relay, &segunda, 12).await, "ok");
    relogio.adiantar(Duration::from_secs(11 * 60));
    let terceira = feita(3, 9);
    assert_eq!(com_max(&relay, &terceira, 12).await, bigger_pow(11));
    assert_eq!(com_max(&relay, &feita(5, 12), 12).await, "ok");
    assert_eq!(com_max(&relay, &terceira, 11).await, NO_NEW_ACCOUNTS, "ja sao 12");

    // Fechado a contas novas: nenhuma das faixas.
    let fechado = TestRelay::start(ServerConfig { novas_contas: false, ..cheio }).await;
    assert_eq!(com_max(&fechado, &conta, 12).await, NO_NEW_ACCOUNTS);
    assert_eq!(com_max(&fechado, &terceira, 12).await, NO_NEW_ACCOUNTS);

    // A dificuldade desce quando a faixa volta a ter folga.
    let (f, relogio) = faixa(Rate { burst: 2, per_minute: 1 }, fixa(1));
    let relay = TestRelay::start(ServerConfig { new_accounts: fixa(1), faixa: f, ..ServerConfig::default() }).await;
    assert_eq!(com_max(&relay, &conta, 12).await, bigger_pow(9));
    // Gasta a unica verificacao da faixa: as seguintes fazem-se com as normais.
    assert_eq!(com_max(&relay, &feita(7, 0), 12).await, POW_REQUIRED);
    assert_eq!(com_max(&relay, &terceira, 12).await, "ok");
    assert_eq!(com_max(&relay, &conta, 12).await, bigger_pow(10));
    relogio.adiantar(Duration::from_secs(61));
    assert_eq!(com_max(&relay, &conta, 12).await, bigger_pow(9));

    // Com lugar na faixa normal, a prova pequena de quem se preparou para a outra serve.
    let (f, _) = faixa(fixa(4), fixa(20));
    let livre = ServerConfig { new_accounts: fixa(0), pow_rate: fixa(1), faixa: f, ..ServerConfig::default() };
    let relay = TestRelay::start(livre).await;
    assert_eq!(com_max(&relay, &feita(12, 7), 12).await, "ok");
    // Verificacoes normais gastas: quem aceita faz a prova maior, os outros vao ao relay seguinte.
    let outra = normal();
    assert_eq!(com_max(&relay, &outra, 12).await, "ok");
    assert_eq!(com_max(&relay, &conta, 12).await, bigger_pow(9));
    assert_eq!(registar(&relay, &conta, Some(conta.leve), None).await, NO_NEW_ACCOUNTS);
    assert_eq!(com_max(&relay, &feita(4, 9), 12).await, "ok");
}
