//! Tempo de entrega de uma mensagem que vem de outro relay: conta no relay de quem a recebe, como
//! uma mensagem local. Precisa de um Redis em 127.0.0.1:6379. Ficheiro proprio: o medidor
//! (`latency`) e global ao processo.

mod common;
use common::*;

use qt_core::primitives::SigningKeyPair;
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::federation::{FedConfig, Federacao, ParConfig};
use qt_server::protocol::*;
use qt_server::{handle_connection_with, ServerConfig, Store};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

/// Dois relays ligados um ao outro. Devolve, de cada um, o URL das apps e a federacao.
async fn dois_relays() -> Vec<(String, Arc<Federacao>)> {
    let mut lados = Vec::new();
    for nome in ["estocolmo", "espanha"] {
        let ouvinte = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let chave = qt_transport::generate_static_keypair().unwrap();
        let prefixo = format!("entrega-fed-{}-{nome}", std::process::id());
        let store = Arc::new(Store::with_prefix("redis://127.0.0.1:6379", &prefixo).unwrap());
        let par = ParConfig {
            nome: nome.into(),
            url: format!("ws://127.0.0.1:{}", ouvinte.local_addr().unwrap().port()),
            chave: chave.public.iter().map(|b| format!("{b:02x}")).collect(),
            ip: None,
        };
        lados.push((par, chave, ouvinte, store));
    }
    let pares: Vec<ParConfig> = lados.iter().map(|l| l.0.clone()).collect();
    let mut prontos = Vec::new();
    for (i, (par, chave, ouvinte, store)) in lados.into_iter().enumerate() {
        let cfg = FedConfig { nome: par.nome, pares: vec![pares[1 - i].clone()] };
        let fed = Federacao::arrancar(cfg, store.clone(), None, chave.private.clone(), ouvinte);
        let apps = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://127.0.0.1:{}", apps.local_addr().unwrap().port());
        let cfg = ServerConfig { federacao: Some(fed.clone()), ..fast_cfg() };
        tokio::spawn(async move {
            while let Ok((tcp, _)) = apps.accept().await {
                let (s, k, c) = (store.clone(), chave.private.clone(), cfg.clone());
                tokio::spawn(async move {
                    let _ = handle_connection_with(tcp, s, k, &c).await;
                });
            }
        });
        prontos.push((url, fed));
    }
    prontos
}

/// Conta nova neste relay, com a ligacao dela.
async fn conta(url: &str) -> (String, RelayClient) {
    let s = SigningKeyPair::generate();
    let id = user_id_from_signing_public(&s.verifying_key.to_bytes());
    let cfg = RelayConfig { max_retries: 0, ..RelayConfig::default() };
    let mut c = RelayClient::connect(url, generate_private(), s.to_bytes(), cfg).await.unwrap();
    let pow = qt_core::pow::pow_solve(&s.verifying_key.to_bytes(), qt_core::pow::POW_BITS);
    let pedido = ClientMessage::RegisterPreKeyBundle {
        user_id: id.clone(),
        bundle_bytes: valid_bundle(&s, 1),
        pow,
        pow_light: None,
        pow_max: None,
        one_time_pre_keys: None,
    };
    assert!(matches!(c.request(pedido).await.unwrap(), ServerMessage::Ack));
    (id, c)
}

fn generate_private() -> Vec<u8> {
    qt_transport::generate_static_keypair().unwrap().private
}

#[tokio::test]
async fn entrega_vinda_de_outro_relay_conta() {
    let relays = dois_relays().await;
    for (_, fed) in &relays {
        for _ in 0..200 {
            if fed.pares().iter().all(|p| p.ligado()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(fed.pares().iter().all(|p| p.ligado()), "os relays nao se ligaram");
    }
    let (_, mut a) = conta(&relays[0].0).await;
    let (bob, mut b) = conta(&relays[1].0).await;
    qt_server::latency::roll_minute();

    let espera = tokio::spawn(async move {
        let got = b.wait_messages(10).await.unwrap();
        b.ack(got.iter().map(|m| m.id).collect()).await.unwrap();
        got.len()
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    a.send_message(&bob, vec![], vec![1]).await.unwrap();
    assert_eq!(espera.await.unwrap(), 1);
    let (entrega, _) = qt_server::latency::roll_minute();
    assert_eq!(entrega.messages, 1, "destinatario ligado no outro relay: conta");
    assert!(entrega.median_ms.unwrap() < 2000, "{entrega:?}");
}
