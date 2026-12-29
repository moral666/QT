//! Token de notificacoes (`RegisterPushToken`): so o proprio, validado, apagado com
//! a conta. Precisa de um Redis em 127.0.0.1:6379. (A chamada a Google nao e
//! testada aqui: sem QT_FCM_CREDENTIALS as notificacoes ficam desligadas.)

mod common;
use common::*;

use qt_core::primitives::SigningKeyPair;
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::limits::Rate;
use qt_server::protocol::*;
use qt_server::{ServerConfig, Store};
use qt_transport::generate_static_keypair;

fn uid(s: &SigningKeyPair) -> String {
    user_id_from_signing_public(&s.verifying_key.to_bytes())
}

/// Conta registada (so contas registadas escrevem no relay).
async fn client(relay: &TestRelay, s: &SigningKeyPair) -> RelayClient {
    registar(relay, &user_id_from_signing_public(&s.verifying_key.to_bytes())).await;
    let n = generate_static_keypair().unwrap();
    let cfg = RelayConfig { max_retries: 0, ..RelayConfig::default() };
    RelayClient::connect(&relay.url, n.private, s.to_bytes(), cfg).await.unwrap()
}

const TOKEN: &str = "fGx1Q2abc:APA91bH-x_y.z";

#[tokio::test]
async fn registar_trocar_apagar_e_apagar_com_a_conta() {
    let relay = TestRelay::start(ServerConfig::default()).await;
    let store = Store::with_prefix("redis://127.0.0.1:6379", &relay.prefix).unwrap();
    let bob = SigningKeyPair::generate();
    let mut b = client(&relay, &bob).await;

    let r = b.request(ClientMessage::RegisterPushToken { user_id: uid(&bob), token: TOKEN.into() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap().as_deref(), Some(TOKEN));

    // Vazio = deixar de receber.
    let r = b.request(ClientMessage::RegisterPushToken { user_id: uid(&bob), token: String::new() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap(), None);

    // Apagar a conta tambem apaga o token.
    b.request(ClientMessage::RegisterPushToken { user_id: uid(&bob), token: TOKEN.into() }).await.unwrap();
    b.delete_account().await.unwrap();
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap(), None);
}

#[tokio::test]
async fn so_o_proprio_e_so_tokens_validos() {
    let relay = TestRelay::start(ServerConfig::default()).await;
    let store = Store::with_prefix("redis://127.0.0.1:6379", &relay.prefix).unwrap();
    let (bob, eve) = (SigningKeyPair::generate(), SigningKeyPair::generate());
    let mut e = client(&relay, &eve).await;

    // A Eve nao consegue pôr o token dela na conta do Bob (para receber as campainhas dele).
    let r = e.request(ClientMessage::RegisterPushToken { user_id: uid(&bob), token: TOKEN.into() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Error { .. }), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap(), None);

    for bad in ["com espaco", "a/b", "{json}", &"x".repeat(MAX_PUSH_TOKEN + 1)] {
        let r = e.request(ClientMessage::RegisterPushToken { user_id: uid(&eve), token: bad.to_string() }).await.unwrap();
        assert!(matches!(r, ServerMessage::Error { .. }), "{bad}: {r:?}");
    }
    assert_eq!(store.get_push_token(&uid(&eve)).await.unwrap(), None);
}

/// A app manda o token cada vez que se liga: igual, nao muda nada no disco. Com muitos pedidos
/// seguidos a conta espera, mas desligar as notificacoes e sempre aceite.
#[tokio::test]
async fn o_mesmo_token_nao_se_grava_outra_vez_e_ha_um_limite_por_conta() {
    longe_da_meia_noite().await;
    let relay = TestRelay::start(ServerConfig { push_token_rate: Rate { burst: 6, per_minute: 1 }, ..ServerConfig::default() }).await;
    let store = Store::with_prefix("redis://127.0.0.1:6379", &relay.prefix).unwrap();
    // Conta as escritas na linha da conta.
    store.sql_de_teste(false, "CREATE TABLE escritas (n INTEGER)").await.unwrap();
    store.sql_de_teste(false, "CREATE TRIGGER conta_escritas AFTER UPDATE OF token_ate ON conta BEGIN INSERT INTO escritas VALUES (1); END").await.unwrap();
    let bob = SigningKeyPair::generate();
    let mut b = client(&relay, &bob).await;
    let quero = |token: &str| ClientMessage::RegisterPushToken { user_id: uid(&bob), token: token.into() };
    // (token, escritas ate ai)
    let hora = "UPDATE conta SET token_ate = token_ate - 86400000";
    for (token, escritas) in [("", 0), ("um", 1), ("um", 1), ("um", 1), ("dois", 2)] {
        assert!(matches!(b.request(quero(token)).await.unwrap(), ServerMessage::Ack));
        assert_eq!(store.sql_de_teste(false, "SELECT n FROM escritas").await.unwrap().len(), escritas, "{token}");
    }
    // No dia seguinte o prazo renova-se.
    store.sql_de_teste(false, hora).await.unwrap();
    assert!(matches!(b.request(quero("dois")).await.unwrap(), ServerMessage::Ack));
    assert_eq!(store.sql_de_teste(false, "SELECT n FROM escritas").await.unwrap().len(), 4);
    assert!(matches!(b.request(quero("tres")).await.unwrap(), ServerMessage::Ack));
    let r = b.request(quero("quatro")).await.unwrap();
    assert!(matches!(&r, ServerMessage::Error { reason } if reason == RATE_LIMITED), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap().as_deref(), Some("tres"));
    for _ in 0..3 {
        assert!(matches!(b.request(quero("")).await.unwrap(), ServerMessage::Ack));
    }
    assert_eq!(store.get_push_token(&uid(&bob)).await.unwrap(), None);
}

#[test]
fn o_pedido_da_app_e_o_que_o_relay_espera() {
    let path = format!("/tmp/qt_push_{}.sqlite", std::process::id());
    let _ = std::fs::remove_file(&path);
    let c = qt_ffi::QtClient::open(path.clone(), vec![9; 32]).unwrap();
    c.create_identity().unwrap();
    let req = c.relay_request_push_token(TOKEN.into()).unwrap();
    match deserialize_client_message(&req).unwrap() {
        ClientMessage::RegisterPushToken { token, user_id } => {
            assert_eq!(token, TOKEN);
            assert!(is_valid_user_id(&user_id));
        }
        other => panic!("{other:?}"),
    }
    assert!(c.relay_request_push_token("com espaco".into()).is_err());
    assert!(c.relay_request_push_token(String::new()).is_ok(), "vazio = deixar de receber");
    let _ = std::fs::remove_file(path);
}

/// 0.9.23: "Esqueci-me do codigo" apaga a conta so no telemovel e cria outra, com o mesmo
/// token. A conta antiga deixa de ter o token (antes o telemovel continuava a tocar por ela).
#[tokio::test]
async fn o_mesmo_telemovel_so_acorda_pela_conta_mais_recente() {
    let relay = TestRelay::start(ServerConfig::default()).await;
    let store = Store::with_prefix("redis://127.0.0.1:6379", &relay.prefix).unwrap();
    let (old, new) = (SigningKeyPair::generate(), SigningKeyPair::generate());
    let mut a = client(&relay, &old).await;
    let r = a.request(ClientMessage::RegisterPushToken { user_id: uid(&old), token: TOKEN.into() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");

    let mut b = client(&relay, &new).await;
    let r = b.request(ClientMessage::RegisterPushToken { user_id: uid(&new), token: TOKEN.into() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&new)).await.unwrap().as_deref(), Some(TOKEN));
    assert_eq!(store.get_push_token(&uid(&old)).await.unwrap(), None, "a conta antiga ficou sem o token");

    // A conta antiga, noutro telemovel (token diferente), nao perde o dela por isto.
    let r = a.request(ClientMessage::RegisterPushToken { user_id: uid(&old), token: "outro:token".into() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
    let r = b.request(ClientMessage::RegisterPushToken { user_id: uid(&new), token: String::new() }).await.unwrap();
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
    assert_eq!(store.get_push_token(&uid(&old)).await.unwrap().as_deref(), Some("outro:token"));
    assert_eq!(store.get_push_token(&uid(&new)).await.unwrap(), None);
}
