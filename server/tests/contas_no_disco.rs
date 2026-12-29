//! A base do relay no disco: prekeys que so saem uma vez, prazos, limites, disco cheio, a chave, os
//! ficheiros em falta ou estragados, a copia diaria e o processo morto a meio de envios. Precisa de
//! um Redis em 127.0.0.1:6379.

mod common;
use common::antes::{id, prekey, Antes, DIA};
use common::guardado::{expirar, REDIS};
use common::processo::{Pasta, Programa, CHAVE};
use common::*;

use qt_core::primitives::SigningKeyPair;
use qt_server::client::{RelayClient, RelayConfig, RelayError};
use qt_server::federation::Estado;
use qt_server::manutencao::repor_copia;
use qt_server::protocol::*;
use qt_server::store::{NewAccount, Sender, StoreError};
use qt_server::{BaseConfig, Chave, ServerConfig, Store};
use rusqlite::types::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MB: u64 = 1024 * 1024;

fn prefixo(nome: &str) -> String {
    format!("base-{nome}-{}", std::process::id())
}

fn cfg(dir: &Path) -> BaseConfig {
    let mut c = BaseConfig::new(dir, Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    c
}

async fn abrir(nome: &str, c: BaseConfig) -> Result<Store, String> {
    Store::abrir(REDIS, &prefixo(nome), c).await
}

/// Um numero lido da base.
async fn numero(s: &Store, nas_filas: bool, sql: &str) -> i64 {
    match s.sql_de_teste(nas_filas, sql).await.unwrap()[0][0] {
        Value::Integer(n) => n,
        ref v => panic!("{sql}: {v:?}"),
    }
}

async fn enviar(s: &Store, para: &str, corpo: Vec<u8>) -> Result<u64, StoreError> {
    s.enqueue(Sender::Registered, para.to_string(), vec![1; 8], corpo).await
}

async fn corpos(s: &Store, conta: &str) -> Vec<Vec<u8>> {
    s.peek_messages(conta, 10_000_000).await.unwrap().into_iter().map(|m| m.ciphertext).collect()
}

fn uid(s: &SigningKeyPair) -> String {
    user_id_from_signing_public(&s.verifying_key.to_bytes())
}

async fn ligar(url: &str, s: &SigningKeyPair) -> Result<RelayClient, RelayError> {
    let n = qt_transport::generate_static_keypair().unwrap();
    RelayClient::connect(url, n.private, s.to_bytes(), RelayConfig { max_retries: 0, ..RelayConfig::default() }).await
}

// ------------------------------------------------------------ prekeys, ordem e grupos

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_mesma_prekey_pedida_100_vezes_sai_uma() {
    let s = Arc::new(Store::with_prefix(REDIS, &prefixo("prekey")).unwrap());
    let pedir = |n: usize| {
        let s = s.clone();
        async move {
            let pedidos: Vec<_> = (0..n).map(|_| tokio::spawn({ let s = s.clone(); async move { s.pop_one_time_prekey(&id(1)).await.unwrap() } })).collect();
            let mut sairam = Vec::new();
            for p in pedidos {
                sairam.extend(p.await.unwrap());
            }
            sairam
        }
    };
    s.replace_one_time_prekeys(&id(1), &[prekey(1)]).await.unwrap();
    assert_eq!(pedir(100).await, [prekey(1)]);
    assert_eq!(s.count_one_time_prekeys(&id(1)).await.unwrap(), 0);
    // Com 60 para 100 pedidos: saem as 60, cada uma uma vez.
    let todas: Vec<Vec<u8>> = (1..=60).map(prekey).collect();
    s.replace_one_time_prekeys(&id(1), &todas).await.unwrap();
    let mut sairam = pedir(100).await;
    sairam.sort();
    assert_eq!(sairam, todas);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cada_remetente_chega_pela_ordem_em_que_enviou() {
    let s = Arc::new(Store::with_prefix(REDIS, &prefixo("ordem")).unwrap());
    s.register_bundle(id(9), vec![1]).await.unwrap();
    let envios: Vec<_> = (0..20u8)
        .map(|de| {
            let s = s.clone();
            tokio::spawn(async move {
                for n in 0..20u8 {
                    enviar(&s, &id(9), vec![de, n]).await.unwrap();
                }
            })
        })
        .collect();
    for e in envios {
        e.await.unwrap();
    }
    let mut visto: HashMap<u8, u8> = HashMap::new();
    let mut ultimo = 0;
    loop {
        let pagina = s.peek_messages(&id(9), 100_000).await.unwrap();
        for m in &pagina {
            assert!(m.id > ultimo);
            ultimo = m.id;
            let esperado = visto.entry(m.ciphertext[0]).or_default();
            assert_eq!(m.ciphertext[1], *esperado, "remetente {}", m.ciphertext[0]);
            *esperado += 1;
        }
        if pagina.is_empty() {
            break;
        }
        let ids: Vec<u64> = pagina.iter().map(|m| m.id).collect();
        assert_eq!(s.ack_messages(&id(9), &ids).await.unwrap(), ids.len());
    }
    assert!(visto.len() == 20 && visto.values().all(|n| *n == 20), "{visto:?}");
}

/// O WAL recomeca do inicio de vez em quando: por muito que se escreva, nao cresce sem fim.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn o_wal_nao_cresce_sem_fim() {
    let pasta = Pasta::nova("wal");
    let s = abrir("wal", cfg(&pasta.dados())).await.unwrap();
    s.register_bundle(id(1), vec![1]).await.unwrap();
    for _ in 0..80 {
        let mut ids = Vec::new();
        for _ in 0..20 {
            ids.push(enviar(&s, &id(1), vec![7; 60_000]).await.unwrap());
        }
        assert_eq!(s.ack_known(&id(1), &ids, &mut ids.clone()).await.unwrap().len(), 20);
    }
    let wal = std::fs::metadata(pasta.dados().join("filas.db-wal")).unwrap().len();
    assert!(wal < 64 * MB, "escreveram-se 90 MB e o WAL tem {} MB", wal / MB);
    assert!(s.tamanhos().await.unwrap().filas_db < 16 * MB, "o espaco volta a ser usado");
    // A limpeza de hora a hora deixa-o vazio: o que se apagou nao fica la dentro.
    s.limpar_base().await.unwrap();
    for f in ["contas.db-wal", "filas.db-wal"] {
        assert_eq!(std::fs::metadata(pasta.dados().join(f)).unwrap().len(), 0, "{f}");
    }
}

// ------------------------------------------------------------ prazos e limpeza

#[tokio::test]
async fn passado_o_prazo_e_como_se_nao_existisse_e_a_limpeza_apaga() {
    let p = prefixo("prazos");
    let s = Store::with_prefix(REDIS, &p).unwrap();
    for n in 1..=3 {
        s.register_full(&id(n), vec![n], Some(&[prekey(1)]), NewAccount::Created).await.unwrap();
        s.set_push_token(&id(n), Some(&format!("token-{n}"))).await.unwrap();
        enviar(&s, &id(n), vec![n]).await.unwrap();
    }
    // Uma fila fora do prazo nao se entrega, e a mensagem seguinte comeca outra.
    expirar(format!("{p}:queue:{}", id(1)), 0).await;
    assert!(corpos(&s, &id(1)).await.is_empty());
    enviar(&s, &id(1), b"nova".to_vec()).await.unwrap();
    assert_eq!(corpos(&s, &id(1)).await, [b"nova".to_vec()]);
    // Conta sem abrir a app ha 90 dias.
    expirar(format!("{p}:bundle:{}", id(2)), 0).await;
    assert!(!s.is_registered(&id(2)).await.unwrap());
    assert_eq!(s.get_bundle(&id(2)).await.unwrap(), None);
    assert!(matches!(enviar(&s, &id(2), vec![1]).await, Err(StoreError::RecipientUnknown)));
    // As marcas e o premium tambem acabam.
    s.delete_account(&id(3)).await.unwrap();
    s.set_premium(&id(3), 1).await.unwrap();
    assert!(matches!(enviar(&s, &id(3), vec![1]).await, Err(StoreError::RecipientDeleted)));
    let linha = format!("SELECT count(*) FROM conta WHERE id = X'{}'", id(3));
    assert_eq!(numero(&s, false, &linha).await, 0, "de quem apaga a conta nao fica nada nas contas");
    s.sql_de_teste(true, "UPDATE marca SET expira = 1").await.unwrap();
    s.sql_de_teste(false, "UPDATE premium SET expira = 1").await.unwrap();
    assert!(matches!(enviar(&s, &id(3), vec![1]).await, Err(StoreError::RecipientUnknown)));
    assert_eq!(s.fed_estado(&id(3)).await.unwrap(), Estado::NaoTenho);
    assert!(s.list_premium().await.unwrap().is_empty());

    // A limpeza apaga tudo isso, e so isso.
    s.sql_de_teste(false, &format!("UPDATE conta SET prekeys_ate = 1, token_ate = 1, idade_ate = 1, registada_ate = 1 WHERE id = X'{}'", id(2))).await.unwrap();
    expirar(format!("{p}:queue:{}", id(2)), 0).await;
    s.limpar_base().await.unwrap();
    for (nas_filas, tabela, fica) in [(false, "conta", 1), (false, "bundle", 1), (false, "prekeys", 1), (false, "premium", 0), (true, "marca", 0), (true, "fila", 1), (true, "mensagem", 1)] {
        assert_eq!(numero(&s, nas_filas, &format!("SELECT count(*) FROM {tabela}")).await, fica, "{tabela}");
    }
    assert_eq!(s.tamanhos().await.unwrap().contas, 1);
    assert_eq!(s.get_push_token(&id(1)).await.unwrap().as_deref(), Some("token-1"));
    assert_eq!(corpos(&s, &id(1)).await, [b"nova".to_vec()]);
    // Os bytes de todas as filas acertam com o que la ficou (12 por mensagem, 8 do selo e o corpo).
    assert_eq!(numero(&s, true, "SELECT valor FROM info WHERE chave = 'bytes'").await, 12 + 8 + 4);
}

#[tokio::test]
async fn a_limpeza_apaga_muitas_em_lotes_pequenos() {
    let p = prefixo("lotes");
    let s = Store::with_prefix(REDIS, &p).unwrap();
    s.register_bundle(id(1), vec![1]).await.unwrap();
    s.register_bundle(id(2), vec![1]).await.unwrap();
    for i in 0..350u32 {
        enviar(&s, &id(1), i.to_be_bytes().to_vec()).await.unwrap();
    }
    enviar(&s, &id(2), b"fica".to_vec()).await.unwrap();
    s.sql_de_teste(false, "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 450) INSERT INTO conta (id, bundle_ate) SELECT 'velha-' || i, 5 FROM n").await.unwrap();
    s.sql_de_teste(false, "INSERT INTO bundle (conta, dados) SELECT n, X'00' FROM conta WHERE bundle_ate = 5").await.unwrap();
    assert_eq!(s.tamanhos().await.unwrap().contas, 452);
    expirar(format!("{p}:queue:{}", id(1)), 0).await;
    s.limpar_base().await.unwrap();
    assert_eq!(s.tamanhos().await.unwrap().contas, 2);
    assert_eq!(numero(&s, false, "SELECT count(*) FROM conta").await, 2);
    assert_eq!(numero(&s, true, "SELECT count(*) FROM mensagem").await, 1);
    assert_eq!(corpos(&s, &id(2)).await, [b"fica".to_vec()]);
}

// ------------------------------------------------------------ limites

#[tokio::test]
async fn todas_as_filas_juntas_tem_um_limite() {
    let pasta = Pasta::nova("total");
    let mut c = cfg(&pasta.dados());
    c.max_filas_bytes = 100_000;
    let s = abrir("total", c).await.unwrap();
    for n in 1..=3 {
        s.register_bundle(id(n), vec![1]).await.unwrap();
    }
    // Contas novas param aos 80 %; as outras usam o resto.
    let mut novas = 0;
    while s.enqueue_seats(Sender::Registered, &id(1 + novas % 2), &[], &[1; 9_988], true).await.is_ok() {
        novas += 1;
    }
    assert_eq!(novas, 8);
    enviar(&s, &id(3), vec![2; 9_980]).await.unwrap();
    enviar(&s, &id(3), vec![2; 9_980]).await.unwrap();
    assert!(matches!(enviar(&s, &id(3), vec![2; 9_980]).await, Err(StoreError::QueueFull)));
    // Quem confirma da lugar aos outros.
    let ids: Vec<u64> = s.peek_messages(&id(1), 10_000_000).await.unwrap().iter().map(|m| m.id).collect();
    assert_eq!(s.ack_messages(&id(1), &ids).await.unwrap(), 4);
    enviar(&s, &id(3), vec![2; 9_980]).await.unwrap();
}

/// Um relay com este Store, sem prova de trabalho.
async fn relay(store: Arc<Store>, cfg: ServerConfig) -> String {
    let porta = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}", porta.local_addr().unwrap());
    let chave = qt_transport::generate_static_keypair().unwrap().private;
    let cfg = ServerConfig { require_pow: false, ..cfg };
    tokio::spawn(async move {
        while let Ok((tcp, _)) = porta.accept().await {
            let (store, chave, cfg) = (store.clone(), chave.clone(), cfg.clone());
            tokio::spawn(async move { drop(qt_server::handle_connection_with(tcp, store, chave, &cfg).await) });
        }
    });
    url
}

/// `pow_max`: so as apps a partir da 1.3.0.
fn registar(s: &SigningKeyPair) -> ClientMessage {
    registar_com(s, None)
}

fn registar_com(s: &SigningKeyPair, pow_max: Option<u32>) -> ClientMessage {
    ClientMessage::RegisterPreKeyBundle { user_id: uid(s), bundle_bytes: valid_bundle(s, 1), pow: None, pow_light: None, pow_max, one_time_pre_keys: None }
}

#[tokio::test]
async fn sem_espaco_no_disco_nao_ha_contas_novas_e_as_que_existem_continuam() {
    let pasta = Pasta::nova("espaco");
    let mut c = cfg(&pasta.dados());
    c.min_livre_bytes = u64::MAX;
    let store = Arc::new(abrir("espaco", c).await.unwrap());
    let (ana, bruno) = (SigningKeyPair::generate(), SigningKeyPair::generate());
    store.register_bundle(uid(&ana), valid_bundle(&ana, 1)).await.unwrap();
    let url = relay(store.clone(), ServerConfig::default()).await;
    let mut b = ligar(&url, &bruno).await.unwrap();
    // Uma prova maior nao resolvia nada: nao se pede.
    for pow_max in [None, Some(20)] {
        let r = b.request(registar_com(&bruno, pow_max)).await.unwrap();
        assert!(matches!(&r, ServerMessage::Error { reason } if reason == NO_NEW_ACCOUNTS), "{r:?}");
    }
    let mut a = ligar(&url, &ana).await.unwrap();
    assert!(matches!(a.request(registar(&ana)).await.unwrap(), ServerMessage::Ack));
    a.send_message(&uid(&ana), vec![1; 8], vec![2; 10]).await.unwrap();
    assert_eq!(a.fetch_messages().await.unwrap().len(), 1);
}

// ------------------------------------------------------------ falhas da base

/// Sem espaco para crescer, cada pedido falha com erro; o que ja estava fica, e quando houver
/// espaco tudo continua.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn disco_cheio_da_erro_e_nao_perde_nada() {
    let s = Arc::new(Store::with_prefix(REDIS, &prefixo("cheio")).unwrap());
    for n in 1..=8 {
        s.register_bundle(id(n), vec![n]).await.unwrap();
    }
    for nas_filas in [false, true] {
        let paginas = numero(&s, nas_filas, "PRAGMA page_count").await;
        s.sql_de_teste(nas_filas, &format!("PRAGMA max_page_count = {}", paginas + 60)).await.unwrap();
    }
    // Oito remetentes ao mesmo tempo, para os envios irem em grupos.
    let envios: Vec<_> = (0..8u8)
        .map(|de| {
            let s = s.clone();
            tokio::spawn(async move {
                let mut feitos = Vec::new();
                for n in 0..25 {
                    let n = de * 25 + n;
                    feitos.push((n, enviar(&s, &id(1 + n % 8), vec![n; 3_000]).await));
                }
                feitos
            })
        })
        .collect();
    let (mut aceites, mut recusadas) = (Vec::new(), 0);
    for e in envios {
        for (n, feito) in e.await.unwrap() {
            match feito {
                Ok(_) => aceites.push(n),
                Err(StoreError::Base(e)) if e.contains("full") => recusadas += 1,
                Err(e) => panic!("devia dizer que o disco esta cheio: {e}"),
            }
        }
    }
    assert!(!aceites.is_empty() && recusadas > 0, "{} aceites, {recusadas} recusadas", aceites.len());
    let mut la: Vec<u8> = Vec::new();
    for n in 1..=8 {
        la.extend(corpos(&s, &id(n)).await.iter().map(|c| c[0]));
    }
    la.sort();
    aceites.sort();
    assert_eq!(la, aceites, "o que teve aceite esta la, e mais nada");
    // Contas: tambem erro, e as que existem leem-se.
    let mut n = 0u32;
    let erro = loop {
        n += 1;
        if let Err(e) = s.register_bundle(format!("{n:064x}"), vec![1; 1_400]).await {
            break e;
        }
    };
    assert!(matches!(erro, StoreError::Base(_)), "{erro}");
    assert_eq!(s.get_bundle(&id(1)).await.unwrap(), Some(vec![1]));
    assert_eq!(s.get_bundle(&format!("{n:064x}")).await.unwrap(), None);
    // Ha espaco outra vez.
    for nas_filas in [false, true] {
        s.sql_de_teste(nas_filas, "PRAGMA max_page_count = 1000000").await.unwrap();
    }
    s.register_bundle(format!("{n:064x}"), vec![1; 1_400]).await.unwrap();
    enviar(&s, &id(1), vec![1; 3_000]).await.unwrap();
    s.verificar_base().await.unwrap();
}

/// Um erro da base e sempre um erro: nunca "nao existe", "nao tem mensagens" ou "conta apagada".
#[tokio::test]
async fn um_erro_da_base_nunca_e_nao_existe() {
    let store = Arc::new(Store::with_prefix(REDIS, &prefixo("erro")).unwrap());
    let (ana, bruno) = (SigningKeyPair::generate(), SigningKeyPair::generate());
    for s in [&ana, &bruno] {
        store.register_full(&uid(s), valid_bundle(s, 1), Some(&[prekey(1)]), NewAccount::No).await.unwrap();
    }
    let lookup = "cd".repeat(32);
    store.backup_put(&uid(&ana), &lookup, "0123456789abcdef", 0, 1, vec![1; 10]).await.unwrap();
    let url = relay(store.clone(), ServerConfig::default()).await;
    let mut a = ligar(&url, &ana).await.unwrap();
    a.send_message(&uid(&ana), vec![1; 8], vec![2; 10]).await.unwrap();
    let pedidos = || {
        vec![
            ClientMessage::FetchPreKeyBundle { user_id: uid(&bruno) },
            ClientMessage::SendMessage { to: uid(&bruno), sealed_from: vec![1; 8], ciphertext: vec![2; 10], silent: false, wake: None },
            ClientMessage::FetchMessages { user_id: uid(&ana) },
            ClientMessage::BackupGet { lookup: lookup.clone(), part: 0 },
            ClientMessage::PremiumStatus,
            ClientMessage::BackupDelete,
            ClientMessage::DeleteAccount { user_id: uid(&ana), at_ms: None, sig: None },
            registar(&ana),
        ]
    };
    for (nas_filas, tabela) in [(false, "conta"), (false, "premium"), (false, "copia"), (true, "mensagem"), (true, "fila"), (true, "marca")] {
        store.sql_de_teste(nas_filas, &format!("ALTER TABLE {tabela} RENAME TO {tabela}_fora")).await.unwrap();
    }
    for m in pedidos() {
        let nome = format!("{m:?}").split([' ', '{']).next().unwrap().to_string();
        match a.request(m).await {
            Ok(ServerMessage::Error { reason }) => assert!(
                ![RECIPIENT_UNKNOWN, RECIPIENT_DELETED, NOT_REGISTERED, POW_REQUIRED].contains(&reason.as_str()),
                "{nome}: {reason}"
            ),
            outra => panic!("{nome}: devia dar erro: {outra:?}"),
        }
    }
    // Quem se liga agora nao recebe resposta nenhuma: a ligacao fecha, e a app volta a tentar.
    assert!(matches!(ligar(&url, &bruno).await, Err(RelayError::Unavailable | RelayError::Timeout)), "a ligacao devia ter fechado");
    for (nas_filas, tabela) in [(false, "conta"), (false, "premium"), (false, "copia"), (true, "mensagem"), (true, "fila"), (true, "marca")] {
        store.sql_de_teste(nas_filas, &format!("ALTER TABLE {tabela}_fora RENAME TO {tabela}")).await.unwrap();
    }
    // Nada mudou com os pedidos que falharam.
    assert!(ligar(&url, &bruno).await.is_ok());
    assert!(store.is_registered(&uid(&ana)).await.unwrap());
    assert_eq!(store.count_one_time_prekeys(&uid(&bruno)).await.unwrap(), 1);
    assert_eq!(a.fetch_messages().await.unwrap().len(), 1);
}

/// Apagar e banir mexem nos dois ficheiros: se o relay morrer entre um e outro, o arranque acaba.
#[tokio::test]
async fn apagar_e_banir_a_meio_acabam_no_arranque_seguinte() {
    let pasta = Pasta::nova("a-meio");
    let s = abrir("a-meio", cfg(&pasta.dados())).await.unwrap();
    for n in 1..=3 {
        s.register_full(&id(n), vec![n], Some(&[prekey(1)]), NewAccount::Created).await.unwrap();
        enviar(&s, &id(n), vec![n]).await.unwrap();
    }
    s.sql_de_teste(true, &format!("INSERT INTO marca VALUES (X'{}', 2, 9000000000000)", id(1))).await.unwrap();
    s.sql_de_teste(false, &format!("INSERT INTO banida (id) VALUES (X'{}')", id(2))).await.unwrap();
    drop(s);
    let s = abrir("a-meio", cfg(&pasta.dados())).await.unwrap();
    assert_eq!(s.fed_estado(&id(1)).await.unwrap(), Estado::Apagada);
    assert_eq!(s.count_one_time_prekeys(&id(1)).await.unwrap(), 0);
    assert!(corpos(&s, &id(2)).await.is_empty(), "a fila de uma conta banida");
    assert_eq!(s.fed_estado(&id(3)).await.unwrap(), Estado::Tenho);
    assert_eq!(corpos(&s, &id(3)).await, [vec![3]]);
}

// ------------------------------------------------------------ a chave e os ficheiros

/// O relay recusa arrancar com `diz` e nada muda na pasta.
async fn recusa(nome: &str, pasta: &Pasta, chave: [u8; 32], diz: &str) {
    let antes = pasta.ficheiros();
    let mut c = cfg(&pasta.dados());
    c.chave = Chave::nova(chave);
    let e = abrir(nome, c).await.err().expect("devia recusar");
    assert!(e.contains(diz), "{e}");
    assert_eq!(pasta.ficheiros(), antes);
}

#[tokio::test]
async fn com_a_chave_ou_os_ficheiros_errados_nao_arranca_nem_comeca_outra_base() {
    let pasta = Pasta::nova("ficheiros");
    let (contas, filas, marca) = (pasta.dados().join("contas.db"), pasta.dados().join("filas.db"), pasta.dados().join("base-criada"));
    let s = abrir("ficheiros", cfg(&pasta.dados())).await.unwrap();
    s.register_bundle(id(1), vec![1]).await.unwrap();
    enviar(&s, &id(1), vec![1]).await.unwrap();
    // Um so processo de cada vez.
    let e = abrir("ficheiros", cfg(&pasta.dados())).await.err().unwrap();
    assert!(e.contains("esta a ser usada por outro processo"), "{e}");
    drop(s);

    recusa("ficheiros", &pasta, [1; 32], "a chave das contas nao e a desta base").await;
    // Sem a marca (perdeu-se), a chave errada continua a nao servir.
    let guardada = std::fs::read(&marca).unwrap();
    std::fs::remove_file(&marca).unwrap();
    recusa("ficheiros", &pasta, [1; 32], "a chave nao e a dele").await;
    std::fs::write(&marca, &guardada).unwrap();
    // Falta um dos ficheiros.
    for (ficheiro, diz) in [(&contas, "agora falta contas.db"), (&filas, "falta")] {
        let fora = pasta.0.join("fora");
        std::fs::rename(ficheiro, &fora).unwrap();
        recusa("ficheiros", &pasta, CHAVE, diz).await;
        std::fs::rename(&fora, ficheiro).unwrap();
    }
    // Estragado logo no inicio, ou cortado.
    for estragar in [|b: &mut Vec<u8>| b[100..200].fill(0), |b: &mut Vec<u8>| b.truncate(3000), |b: &mut Vec<u8>| b.clear()] {
        let bom = std::fs::read(&contas).unwrap();
        let mut mau = bom.clone();
        estragar(&mut mau);
        std::fs::write(&contas, &mau).unwrap();
        recusa("ficheiros", &pasta, CHAVE, "contas.db").await;
        assert_eq!(std::fs::read(&contas).unwrap(), mau);
        std::fs::write(&contas, &bom).unwrap();
    }
    // Com tudo no sitio, la esta o que se gravou.
    let s = abrir("ficheiros", cfg(&pasta.dados())).await.unwrap();
    assert!(s.is_registered(&id(1)).await.unwrap());
    assert_eq!(corpos(&s, &id(1)).await, [vec![1]]);
}

/// Uma base da versao anterior, e uma copia diaria dela, abrem com tudo o que tinham e ficam com o
/// indice dos tokens de agora.
#[tokio::test]
async fn a_base_da_versao_anterior_fica_com_o_indice_novo() {
    const INDICES: &str = "SELECT group_concat(name) FROM sqlite_schema WHERE type = 'index' AND name LIKE 'conta\\_%' ESCAPE '\\'";
    let pasta = Pasta::nova("indice");
    let s = abrir("indice", cfg(&pasta.dados())).await.unwrap();
    for n in 1..=3 {
        s.register_bundle(id(n), vec![n]).await.unwrap();
        s.set_push_token(&id(n), Some(&format!("token-{n}"))).await.unwrap();
    }
    s.sql_de_teste(false, "DROP INDEX conta_do_token").await.unwrap();
    s.sql_de_teste(false, "CREATE INDEX conta_token ON conta (substr(token, -24)) WHERE token IS NOT NULL").await.unwrap();
    s.copiar_contas().await.unwrap();
    drop(s);
    for vez in ["a base", "a copia diaria", "outra vez"] {
        if vez == "a copia diaria" {
            repor_copia(&pasta.dados(), &Chave::nova(CHAVE)).unwrap();
        }
        let s = abrir("indice", cfg(&pasta.dados())).await.unwrap();
        assert_eq!(s.sql_de_teste(false, INDICES).await.unwrap()[0][0], Value::Text("conta_do_token".into()), "{vez}");
        for n in 1..=3 {
            assert_eq!(s.get_push_token(&id(n)).await.unwrap(), Some(format!("token-{n}")), "{vez}");
        }
        // O telemovel da conta 1 passa para a 2: so ela fica com o token.
        s.set_push_token(&id(2), Some("token-1")).await.unwrap();
        assert_eq!(s.get_push_token(&id(1)).await.unwrap(), None, "{vez}");
        s.set_push_token(&id(1), Some("token-1")).await.unwrap();
        s.set_push_token(&id(2), Some("token-2")).await.unwrap();
        drop(s);
    }
}

#[tokio::test]
async fn uma_pagina_estragada_da_erro_e_ve_se_na_verificacao() {
    let pasta = Pasta::nova("pagina");
    let s = abrir("pagina", cfg(&pasta.dados())).await.unwrap();
    for n in 0..300u32 {
        s.register_bundle(format!("{n:064x}"), vec![n as u8; 1_400]).await.unwrap();
    }
    s.verificar_base().await.unwrap();
    drop(s);
    let contas = pasta.dados().join("contas.db");
    let mut b = std::fs::read(&contas).unwrap();
    // Uma pagina de bundles a meio do ficheiro.
    let meio = b.len() / 4096 / 2 * 4096;
    b[meio + 100..meio + 200].fill(0);
    std::fs::write(&contas, &b).unwrap();
    let s = abrir("pagina", cfg(&pasta.dados())).await.unwrap();
    let e = s.verificar_base().await.unwrap_err().to_string();
    assert!(e.contains("contas.db"), "{e}");
    let (mut erros, mut lidos) = (0, 0);
    for n in 0..300u32 {
        match s.get_bundle(&format!("{n:064x}")).await {
            Ok(Some(b)) if b == vec![n as u8; 1_400] => lidos += 1,
            Err(StoreError::Base(_)) => erros += 1,
            outro => panic!("conta {n}: {outro:?}"),
        }
    }
    assert!(erros > 0 && lidos > 200, "{erros} erros, {lidos} lidos");
    // A escrever e o mesmo: uma conta com os dados estragados nao para as outras.
    let mut escritos = 0;
    for n in 0..300u32 {
        escritos += usize::from(s.register_bundle(format!("{n:064x}"), vec![n as u8; 1_400]).await.is_ok());
    }
    assert!(escritos > 200, "{escritos} escritos");
}

#[test]
fn sem_chave_o_programa_nao_arranca_e_diz_porque() {
    let p = Programa::novo("sem-chave", 15);
    let chave = p.pasta.0.join("chave");
    for (conteudo, diz) in [(Some(&b"falta"[..]), "o ficheiro nao existe"), (Some(&[7u8; 31][..]), "tem de ter 32 bytes"), (None, "nao se consegue ler")] {
        match conteudo {
            Some(c) => std::fs::write(&chave, c).unwrap(),
            None => std::fs::remove_file(&chave).unwrap(),
        }
        assert_eq!(p.correr(&[], None).code(), Some(1));
        let registo = p.ler_registo();
        let ultima = registo.lines().last().unwrap();
        assert!(ultima.contains("erro fatal: chave das contas") && ultima.contains(diz), "{ultima}");
    }
    assert!(p.pasta.ficheiros().is_empty(), "nao se cria nada");
}

// ------------------------------------------------------------ copia diaria

#[tokio::test]
async fn a_copia_diaria_repoe_se_sem_prekeys_e_com_as_contas_apagadas_e_banidas() {
    let pasta = Pasta::nova("copia");
    let (dados, chave) = (pasta.dados(), Chave::nova(CHAVE));
    let s = abrir("copia", cfg(&dados)).await.unwrap();
    for n in 1..=5 {
        s.register_full(&id(n), vec![n], Some(&[prekey(1), prekey(2)]), NewAccount::No).await.unwrap();
    }
    s.backup_put(&id(1), &id(0xb1), "0123456789abcdef", 0, 1, vec![1; 10]).await.unwrap();
    s.set_premium(&id(5), 4_102_444_800_000).await.unwrap();
    s.ban(&id(4)).await.unwrap();
    assert!(s.idade_da_copia().is_none());
    s.copiar_contas().await.unwrap();
    s.copiar_contas().await.unwrap();
    assert!(s.idade_da_copia().unwrap() < Duration::from_secs(60));
    // Cifrada com a mesma chave, e so para o relay.
    let ficheiro = std::fs::read(dados.join("contas-copia.db")).unwrap();
    assert!(!ficheiro.starts_with(b"SQLite format 3"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for f in pasta.ficheiros() {
            assert_eq!(std::fs::metadata(dados.join(&f)).unwrap().permissions().mode() & 0o077, 0, "{f}");
        }
    }

    // Depois da copia: uma conta apagada, uma banida, uma que deixou de o estar, uma nova, uma
    // prekey entregue e uma mensagem.
    s.delete_account(&id(1)).await.unwrap();
    s.ban(&id(2)).await.unwrap();
    s.unban(&id(4)).await.unwrap();
    s.register_bundle(id(6), vec![6]).await.unwrap();
    assert_eq!(s.pop_one_time_prekey(&id(3)).await.unwrap(), Some(prekey(1)));
    enviar(&s, &id(3), b"a espera".to_vec()).await.unwrap();
    drop(s);

    // O ficheiro das contas estragou-se.
    std::fs::write(dados.join("contas.db"), b"lixo").unwrap();
    assert!(abrir("copia", cfg(&dados)).await.is_err());
    let dito = repor_copia(&dados, &chave).unwrap();
    assert!(dito.contains("Copia reposta"), "{dito}");
    let s = abrir("copia", cfg(&dados)).await.unwrap();
    let estados = [(1, Estado::Apagada), (2, Estado::Banida), (3, Estado::Tenho), (4, Estado::NaoTenho), (5, Estado::Tenho), (6, Estado::NaoTenho)];
    for (n, estado) in estados {
        assert_eq!(s.fed_estado(&id(n)).await.unwrap(), estado, "conta {n}");
        assert_eq!(s.count_one_time_prekeys(&id(n)).await.unwrap(), 0, "conta {n}");
    }
    assert_eq!(s.backup_get(&id(0xb1), 0).await.unwrap(), None, "a copia da conta apagada");
    assert_eq!(s.list_premium().await.unwrap().len(), 1);
    assert_eq!(corpos(&s, &id(3)).await, [b"a espera".to_vec()], "as filas sao as de agora");
    drop(s);
    // Com outra chave, ou sem copia, nada muda.
    let antes = pasta.ficheiros();
    assert!(repor_copia(&dados, &Chave::nova([1; 32])).is_err());
    std::fs::remove_file(dados.join("contas-copia.db")).unwrap();
    assert!(repor_copia(&dados, &chave).unwrap_err().contains("nao ha copia"));
    assert_eq!(pasta.ficheiros().len(), antes.len() - 1);
}

/// Estragou-se so o `filas.db`: as mensagens a espera perdem-se, as contas ficam todas como estavam.
#[tokio::test]
async fn sem_as_filas_so_elas_recomecam() {
    let pasta = Pasta::nova("sem-filas");
    let (dados, chave) = (pasta.dados(), Chave::nova(CHAVE));
    let s = abrir("sem-filas", cfg(&dados)).await.unwrap();
    s.register_full(&id(1), vec![1], Some(&[prekey(1), prekey(2)]), NewAccount::No).await.unwrap();
    let antes = enviar(&s, &id(1), b"perdida".to_vec()).await.unwrap();
    drop(s);
    std::fs::rename(dados.join("filas.db"), dados.join("filas.db.estragado")).unwrap();
    assert!(abrir("sem-filas", cfg(&dados)).await.err().unwrap().contains("falta "));
    let dito = repor_copia(&dados, &chave).unwrap();
    assert!(dito.contains("ficou como estava"), "{dito}");
    let s = abrir("sem-filas", cfg(&dados)).await.unwrap();
    assert_eq!(s.count_one_time_prekeys(&id(1)).await.unwrap(), 2);
    assert!(corpos(&s, &id(1)).await.is_empty());
    assert!(enviar(&s, &id(1), b"nova".to_vec()).await.unwrap() > antes, "um id nunca se repete");
}

#[tokio::test]
async fn sem_espaco_a_copia_nao_se_faz_e_fica_a_anterior() {
    let pasta = Pasta::nova("copia-espaco");
    let s = abrir("copia-espaco", cfg(&pasta.dados())).await.unwrap();
    s.copiar_contas().await.unwrap();
    drop(s);
    let anterior = std::fs::read(pasta.dados().join("contas-copia.db")).unwrap();
    let mut c = cfg(&pasta.dados());
    c.min_livre_bytes = u64::MAX;
    let s = abrir("copia-espaco", c).await.unwrap();
    let e = s.copiar_contas().await.unwrap_err().to_string();
    assert!(e.contains("sem espaco"), "{e}");
    assert_eq!(std::fs::read(pasta.dados().join("contas-copia.db")).unwrap(), anterior);
}

// ------------------------------------------------------------ processo morto a meio de envios

/// O que se sabe do que o relay aceitou.
#[derive(Default)]
struct Aceite {
    enviadas: HashSet<(usize, Vec<u8>)>,
    /// Confirmadas com resposta: nao podem voltar.
    confirmadas: HashSet<Vec<u8>>,
    /// Confirmadas sem se saber a resposta: podem voltar ou nao.
    talvez: HashSet<Vec<u8>>,
    prekeys: HashSet<Vec<u8>>,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn morto_a_meio_de_envios_tem_la_tudo_o_que_teve_aceite() {
    let p = Programa::novo("envios", 11);
    let mut redis = Antes::novo(&p.redis, "default").await;
    let contas: Arc<Vec<SigningKeyPair>> = Arc::new((0..8).map(|_| SigningKeyPair::generate()).collect());
    let todas: Vec<Vec<u8>> = (0..900).map(prekey).collect();
    for (i, s) in contas.iter().enumerate() {
        let prekeys = if i == 0 { &todas[..] } else { &[] };
        redis.conta(&uid(s), &valid_bundle(s, 1), prekeys, 80 * DIA).await;
    }
    let aceite: Arc<Mutex<Aceite>> = Arc::default();
    for (volta, dura) in [300u64, 700, 1100].into_iter().enumerate() {
        let relay = p.arrancar().await;
        let trabalhos: Vec<_> = (0..contas.len())
            .map(|i| {
                let (contas, aceite, url) = (contas.clone(), aceite.clone(), p.url());
                tokio::spawn(async move {
                    let Ok(mut c) = ligar(&url, &contas[i]).await else { return };
                    let destino = (i + 1) % contas.len();
                    for n in 0u32.. {
                        let corpo = [&[volta as u8, i as u8][..], &n.to_be_bytes(), &[7; 500]].concat();
                        if c.send_message(&uid(&contas[destino]), vec![1; 8], corpo.clone()).await.is_err() {
                            return;
                        }
                        aceite.lock().unwrap().enviadas.insert((destino, corpo));
                        if n % 4 == 3 {
                            let Ok(r) = c.request(ClientMessage::FetchPreKeyBundle { user_id: uid(&contas[0]) }).await else { return };
                            if let ServerMessage::PreKeyBundle { one_time_pre_key: Some(k), .. } = r {
                                assert!(aceite.lock().unwrap().prekeys.insert(k), "a mesma prekey saiu duas vezes");
                            }
                        }
                        if n % 10 == 9 {
                            let Ok(recebidas) = c.fetch_messages().await else { return };
                            let corpos: Vec<Vec<u8>> = recebidas.iter().map(|m| m.ciphertext.clone()).collect();
                            aceite.lock().unwrap().talvez.extend(corpos.iter().cloned());
                            if c.ack(recebidas.iter().map(|m| m.id).collect()).await.is_err() {
                                return;
                            }
                            aceite.lock().unwrap().confirmadas.extend(corpos);
                        }
                    }
                })
            })
            .collect();
        tokio::time::sleep(Duration::from_millis(dura)).await;
        relay.matar();
        for t in trabalhos {
            t.await.unwrap();
        }
    }
    let mut store_cfg = cfg(&p.dir());
    store_cfg.min_livre_bytes = 0;
    let s = Store::abrir(&p.redis, "default", store_cfg).await.unwrap();
    s.verificar_base().await.unwrap();
    let aceite = std::mem::take(&mut *aceite.lock().unwrap());
    println!("{} aceites, {} confirmadas, {} prekeys", aceite.enviadas.len(), aceite.confirmadas.len(), aceite.prekeys.len());
    assert!(aceite.enviadas.len() > 200 && !aceite.confirmadas.is_empty() && !aceite.prekeys.is_empty());
    let mut la: Vec<HashSet<Vec<u8>>> = Vec::new();
    for c in contas.iter() {
        let mut desta = HashSet::new();
        loop {
            let pagina = s.peek_messages(&uid(c), 1_000_000).await.unwrap();
            if pagina.is_empty() {
                break;
            }
            for m in &pagina {
                assert!(desta.insert(m.ciphertext.clone()), "mensagem repetida");
                assert!(!aceite.confirmadas.contains(&m.ciphertext), "voltou uma mensagem ja confirmada");
            }
            s.ack_messages(&uid(c), &pagina.iter().map(|m| m.id).collect::<Vec<_>>()).await.unwrap();
        }
        la.push(desta);
    }
    for (destino, corpo) in &aceite.enviadas {
        assert!(la[*destino].contains(corpo) || aceite.talvez.contains(corpo), "perdeu-se uma mensagem que teve aceite");
    }
    // Nenhuma das prekeys que ja sairam volta a sair.
    while let Some(k) = s.pop_one_time_prekey(&uid(&contas[0])).await.unwrap() {
        assert!(!aceite.prekeys.contains(&k), "prekey entregue duas vezes");
    }
    // O registo nao tem ids de contas nem a chave.
    let registo = p.ler_registo();
    let chave: String = CHAVE.iter().map(|b| format!("{b:02x}")).collect();
    assert!(contas.iter().all(|c| !registo.contains(&uid(c)[..16])) && !registo.contains(&chave), "{registo}");
    redis.limpar().await;
}
