//! Prova leve antes da prova de trabalho (`qt_core::pow`): o relay confere-a primeiro, e as apps
//! antigas, que nao a enviam, entram por uma quota so delas. Um so teste: as quotas sao de todo o
//! processo.

mod common;

use common::{valid_bundle, TestRelay};
use qt_core::pow::{pow_light_solve, pow_light_verify, pow_solve, pow_verify, POW_BITS, POW_LIGHT_BITS};
use qt_core::primitives::SigningKeyPair;
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::limits::Rate;
use qt_server::protocol::{user_id_from_signing_public, ClientMessage, ServerMessage, NO_NEW_ACCOUNTS, POW_REQUIRED};
use qt_server::ServerConfig;

async fn register(relay: &TestRelay, s: &SigningKeyPair, pow: u64, pow_light: Option<u64>) -> String {
    let n = qt_transport::generate_static_keypair().unwrap();
    let mut c = RelayClient::connect(&relay.url, n.private, s.to_bytes(), RelayConfig::default()).await.unwrap();
    let user_id = user_id_from_signing_public(&s.verifying_key.to_bytes());
    let msg = ClientMessage::RegisterPreKeyBundle { user_id, bundle_bytes: valid_bundle(s, 1), pow: Some(pow), pow_light, pow_max: None, one_time_pre_keys: None };
    match c.request(msg).await.unwrap() {
        ServerMessage::Ack => "ok".into(),
        ServerMessage::Error { reason } => reason,
        other => panic!("{other:?}"),
    }
}

/// Conta nova com as duas provas certas.
fn account() -> (SigningKeyPair, u64, u64) {
    let s = SigningKeyPair::generate();
    let key = s.verifying_key.to_bytes();
    let pow = pow_solve(&key, POW_BITS).unwrap();
    (s, pow, pow_light_solve(&key, pow, POW_LIGHT_BITS).unwrap())
}

#[tokio::test]
async fn prova_leve_primeiro_e_quota_propria_para_as_apps_antigas() {
    // Quotas pequenas, que nao voltam a encher durante o teste.
    let slow = |burst| Rate { burst, per_minute: 1 };
    let relay = TestRelay::start(ServerConfig { pow_rate: slow(3), pow_rate_old: slow(2), ..ServerConfig::default() }).await;

    // Prova leve errada: recusada sem gastar nada da quota.
    let (s, pow, light) = account();
    let key = s.verifying_key.to_bytes();
    let bad_light = (light + 1..).find(|l| pow_light_verify(&key, pow, *l, POW_LIGHT_BITS).is_none()).unwrap();
    for _ in 0..5 {
        assert_eq!(register(&relay, &s, pow, Some(bad_light)).await, POW_REQUIRED);
    }
    // App nova (1 de 3).
    assert_eq!(register(&relay, &s, pow, Some(light)).await, "ok");

    // Prova leve certa com a principal errada: gasta uma vez (2 de 3), repetida ja nao.
    let other = SigningKeyPair::generate();
    let key = other.verifying_key.to_bytes();
    let wrong = (0..).find(|n| !pow_verify(&key, *n, POW_BITS)).unwrap();
    let wrong_light = pow_light_solve(&key, wrong, POW_LIGHT_BITS).unwrap();
    for _ in 0..4 {
        assert_eq!(register(&relay, &other, wrong, Some(wrong_light)).await, POW_REQUIRED);
    }

    // Apps antigas: entram pela quota delas, e so por essa.
    for expected in ["ok", "ok", NO_NEW_ACCOUNTS] {
        let s = SigningKeyPair::generate();
        let pow = pow_solve(&s.verifying_key.to_bytes(), POW_BITS).unwrap();
        assert_eq!(register(&relay, &s, pow, None).await, expected);
    }
    // Com a das antigas gasta, a app nova continua a entrar (3 de 3), e a quota dela tambem acaba.
    for expected in ["ok", NO_NEW_ACCOUNTS] {
        let (s, pow, light) = account();
        assert_eq!(register(&relay, &s, pow, Some(light)).await, expected);
    }
}
