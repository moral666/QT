//! O registo da conta como a app o faz: falha e volta a tentar, o relay que nao conhece a conta, e a
//! prova maior de ponta a ponta com a quota normal cheia. Um so teste: as quotas normais sao de todo
//! o processo.
//!
//! Precisa de um Redis em 127.0.0.1:6379.

mod common;
#[path = "common/telemovel.rs"]
mod telemovel;

use common::*;
use qt_core::pow;
use qt_ffi::registration::*;
use qt_ffi::*;
use qt_server::faixa::{Faixa, FaixaConfig};
use qt_server::limits::Rate;
use qt_server::protocol::NO_NEW_ACCOUNTS;
use qt_server::{Relogio, ServerConfig};
use std::sync::Arc;
use telemovel::*;

fn fixa(burst: u32) -> Rate {
    Rate { burst, per_minute: 0 }
}

/// Um relay com um so lugar na faixa normal (e de todo o processo) e `contas` lugares na outra.
async fn cheio(contas: u32) -> TestRelay {
    let provas = Rate { burst: 120, per_minute: 600 };
    let faixa = Arc::new(Faixa::nova(FaixaConfig { contas: fixa(contas), provas, relogio: Relogio::default() }));
    TestRelay::start(ServerConfig { new_accounts: fixa(1), faixa, ..fast_cfg() }).await
}

/// Uma conta acabada de criar, por registar, com uma prova normal. Por acaso, 1 em cada 16 provas
/// leves chega aos bits da segunda faixa: essa nao serve para estes testes.
fn conta_normal(nome: &str, url: &str) -> Telemovel {
    loop {
        let t = Telemovel::novo(nome, url);
        let chave: [u8; 32] = t.qt.create_identity().unwrap().signing_public.try_into().unwrap();
        let req = t.qt.relay_request_register_bundle(t.qt.publishable_bundle().unwrap()).unwrap();
        let req = &serde_json::from_slice::<serde_json::Value>(&req).unwrap()["RegisterPreKeyBundle"];
        let (n, leve) = (req["pow"].as_u64().unwrap(), req["pow_light"].as_u64().unwrap());
        if pow::pow_light_verify(&chave, n, leve, pow::POW_BIGGER_LIGHT_BITS).is_none() {
            return t;
        }
    }
}

async fn publicar(t: &mut Telemovel) -> Result<RelayResponse, String> {
    t.link = None;
    let mut l = Ligacao::abrir_com(&t.qt, &t.url, t.pedidos.clone()).await?;
    let req = t.qt.relay_request_register_bundle(t.qt.publishable_bundle().unwrap()).unwrap();
    let r = l.pedido(req).await;
    t.link = Some(l);
    r
}

/// Uma ronda de registo da app: pergunta a todos e so depois faz a prova maior, no que pedir menos.
/// Devolve os bits que teve de provar.
async fn registar(t: &mut Telemovel) -> Result<Option<u32>, String> {
    let ordem: Vec<String> = t.relays.iter().map(|r| r.0.clone()).collect();
    let mut sem_lugar = vec![];
    let mut feita = None;
    for _ in 0..8 {
        let reason = match publicar(t).await? {
            RelayResponse::Ack => {
                t.qt.registration_confirmed().unwrap();
                return Ok(feita);
            }
            RelayResponse::Error { reason } => reason,
            outro => return Err(descrever(&outro)),
        };
        let bits = relay_bigger_proof_bits(reason.clone());
        if bits.is_none() && reason != relay_no_new_accounts_reason() {
            return Err(reason);
        }
        let name = t.relays.iter().find(|(_, u)| *u == t.url).unwrap().0.clone();
        sem_lugar.push(RelayWithoutRoom { name, bits });
        let Some(a) = relay_next_to_register(ordem.clone(), sem_lugar.clone()) else { return Err(reason) };
        t.url = t.relays.iter().find(|(n, _)| *n == a.name).unwrap().1.clone();
        t.qt.relay_moved().unwrap();
        if let Some(b) = a.bits {
            let qt = t.qt.clone();
            assert!(tokio::task::spawn_blocking(move || qt.bigger_proof(b, ProofJob::new())).await.unwrap().unwrap());
            feita = Some(b);
        }
    }
    Err("demasiadas tentativas".into())
}

fn estado(t: &Telemovel) -> RegistrationState {
    t.qt.registration_state().unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_conta_acaba_registada() {
    let mut relay = TestRelay::start(fast_cfg()).await;
    let mut b = Telemovel::novo("bruno", &relay.url);
    b.criar_conta().await;
    b.qt.registration_confirmed().unwrap();

    // Criada sem rede: fica por registar, mesmo fechando a app, e a tentativa seguinte consegue.
    relay.kill();
    let mut a = Telemovel::novo("ana", &relay.url);
    a.relays = vec![("um".into(), relay.url.clone())];
    a.qt.create_identity().unwrap();
    assert!(registar(&mut a).await.is_err());
    assert_eq!(estado(&a), RegistrationState::New);
    relay.restart(fast_cfg()).await;
    assert_eq!(registar(&mut a).await.unwrap(), None);
    assert_eq!(estado(&a), RegistrationState::Done);
    b.ligar().await.unwrap();
    a.adicionar(b.como_contacto("Bruno"));
    b.adicionar(a.como_contacto("Ana"));
    let (ca, cb) = (a.como_contacto("x").contact_id(), b.como_contacto("x").contact_id());
    a.enviar(&cb, "ola").await.unwrap();
    ate_acalmar(&mut [&mut a, &mut b]).await;
    assert_eq!(b.recebidas(&ca), ["ola"]);

    // Um relay que nao tem a conta di-lo: a mensagem fica na outbox e segue depois do registo.
    let novo = TestRelay::start(fast_cfg()).await;
    for t in [&mut a, &mut b] {
        t.url = novo.url.clone();
        t.relays = vec![("um".into(), novo.url.clone())];
    }
    registar(&mut b).await.unwrap();
    a.link = Some(Ligacao::abrir(&a.qt, &a.url).await.unwrap());
    a.enviar(&cb, "depois").await.unwrap();
    assert_eq!(a.recusas.keys().collect::<Vec<_>>(), [&relay_not_registered_reason()]);
    assert!(a.qt.registration_missing().unwrap());
    // Antes de publicar pergunta se a conta la esta (podia ter sido recuperada noutro telemovel).
    let eu = a.como_contacto("x").relay_id;
    let pergunta = a.qt.relay_request_fetch_bundle(eu).unwrap();
    let r = a.link.as_mut().unwrap().pedido(pergunta.clone()).await.unwrap();
    assert!(matches!(&r, RelayResponse::Error { reason } if *reason == relay_not_registered_reason()), "{}", descrever(&r));
    registar(&mut a).await.unwrap();
    assert_eq!(estado(&a), RegistrationState::Done);
    assert!(matches!(a.link.as_mut().unwrap().pedido(pergunta).await.unwrap(), RelayResponse::Bundle { .. }));
    ate_acalmar(&mut [&mut a, &mut b]).await;
    assert_eq!(b.recebidas(&ca), ["ola", "depois"]);

    // Muita gente a criar conta: nenhum relay tem lugar na faixa normal. Um esta fechado, outro pede
    // mais do que o terceiro; a prova faz-se uma vez, no que pede menos, e a conta funciona.
    let fechado = TestRelay::start(ServerConfig { novas_contas: false, ..fast_cfg() }).await;
    let (caro, barato) = (cheio(4).await, cheio(100).await);
    // Ate gastar o lugar da normal e um dos outros.
    let primeiro = loop {
        let mut antes = conta_normal("dora", &caro.url);
        antes.relays = vec![("caro".into(), caro.url.clone())];
        if let Some(bits) = registar(&mut antes).await.unwrap() {
            break bits;
        }
    };
    let mut c = conta_normal("clara", &fechado.url);
    c.relays = [("fechado", &fechado.url), ("caro", &caro.url), ("barato", &barato.url)].map(|(n, u)| (n.to_string(), u.clone())).to_vec();
    // Uma app ate a 1.2.0 (sem `pow_max`) recebe a resposta de sempre.
    c.qt.registration_confirmed().unwrap();
    let antiga = publicar(&mut c).await.unwrap();
    assert!(matches!(antiga, RelayResponse::Error { reason } if reason == NO_NEW_ACCOUNTS));
    assert!(c.qt.registration_missing().unwrap());
    assert_eq!(registar(&mut c).await.unwrap(), Some(primeiro));
    assert_eq!((c.url.clone(), estado(&c)), (barato.url.clone(), RegistrationState::Done));
    // Renovar o registo: sem prova nova.
    assert!(matches!(publicar(&mut c).await.unwrap(), RelayResponse::Ack));
}
