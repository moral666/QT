//! Este relay com o da versao anterior: a mesma base aberta por um e pelo outro, e os dois na mesma
//! federacao. Precisam do programa anterior, por isso so correm a pedido:
//!
//!   git worktree add /tmp/antes 1fa3d2f
//!   (cd /tmp/antes && cargo build -p qt_server --bin relay_server)
//!   QT_RELAY_ANTERIOR=/tmp/antes/target/debug/relay_server cargo test -p qt_server --test relay_anterior -- --ignored
//!
//! (Sem `--release`: so assim um relay aceita um par sem TLS na mesma maquina.) Precisa de um Redis
//! em 127.0.0.1:6379.

mod common;
use common::antes::{agora_ms, prekey, Antes};
use common::processo::{Programa, CHAVE};
use common::*;

use qt_core::primitives::SigningKeyPair;
use qt_core::removal::{sign, Removal};
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::protocol::*;
use qt_server::{BaseConfig, Chave, Store};
use rusqlite::types::Value;
use std::path::PathBuf;
use std::time::Duration;

const DIA: i64 = 86_400_000;

fn anterior() -> PathBuf {
    let p = std::env::var_os("QT_RELAY_ANTERIOR")
        .map(PathBuf::from)
        .expect("falta QT_RELAY_ANTERIOR: o caminho do relay_server da versao anterior (ver o topo de tests/relay_anterior.rs)");
    assert!(p.is_file(), "QT_RELAY_ANTERIOR: nao existe {}", p.display());
    p
}

fn uid(s: &SigningKeyPair) -> String {
    user_id_from_signing_public(&s.verifying_key.to_bytes())
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

async fn ligar(p: &Programa, s: &SigningKeyPair) -> RelayClient {
    let n = qt_transport::generate_static_keypair().unwrap();
    RelayClient::connect(&p.url(), n.private, s.to_bytes(), RelayConfig::default()).await.unwrap()
}

/// Como a 1.2.0 (com a prova leve) ou como as apps ate a 1.1.x (sem ela).
async fn registar_app(c: &mut RelayClient, s: &SigningKeyPair, com_leve: bool) -> ServerMessage {
    use qt_core::pow::{pow_light_solve, pow_solve, POW_BITS, POW_LIGHT_BITS};
    let chave = s.verifying_key.to_bytes();
    let pow = pow_solve(&chave, POW_BITS).unwrap();
    let pow_light = com_leve.then(|| pow_light_solve(&chave, pow, POW_LIGHT_BITS).unwrap());
    c.request(ClientMessage::RegisterPreKeyBundle {
        user_id: uid(s),
        bundle_bytes: valid_bundle(s, 1),
        pow: Some(pow),
        pow_light,
        pow_max: None,
        one_time_pre_keys: Some(vec![prekey(1), prekey(2)]),
    })
    .await
    .unwrap()
}

fn ack(r: ServerMessage) {
    assert!(matches!(r, ServerMessage::Ack), "{r:?}");
}

/// Os numeros de cada conta que tem uma hora em vez de um dia (sem a idade e a copia).
async fn com_hora(p: &Programa) -> usize {
    let mut c = BaseConfig::new(p.dir(), Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    let s = Store::abrir(&p.redis, "default", c).await.unwrap();
    let mut n = 0;
    for linha in s.sql_de_teste(false, "SELECT bundle_ate, prekeys_ate, token_ate, registada, registada_ate FROM conta").await.unwrap() {
        n += linha.iter().filter(|v| matches!(v, Value::Integer(n) if n % DIA != 0)).count();
    }
    n
}

#[tokio::test]
#[ignore = "precisa do programa anterior em QT_RELAY_ANTERIOR"]
async fn a_mesma_base_nos_dois_programas() {
    let exe = anterior();
    let mut p = Programa::novo("anterior-base", 14);
    let mut redis = Antes::novo(&p.redis, "default").await;
    let deste = p.exe.clone();
    let contas: Vec<_> = (0..2).map(|_| SigningKeyPair::generate()).collect();
    let token = |n: usize| format!("token-{n}");

    // O anterior cria a base e as contas; este abre-a, volta-se ao anterior e outra vez a este.
    for (vez, programa) in [&exe, &deste, &exe, &deste].into_iter().enumerate() {
        p.exe = programa.clone();
        let relay = p.arrancar().await;
        for (n, s) in contas.iter().enumerate() {
            let mut c = ligar(&p, s).await;
            if vez > 0 {
                // A conta e o que lhe chegou com o programa de antes estao ca.
                let msgs = c.fetch_messages().await.unwrap();
                assert_eq!(msgs.iter().map(|m| m.ciphertext.clone()).collect::<Vec<_>>(), [vec![vez as u8 - 1; 10]], "vez {vez}");
                c.ack(msgs.iter().map(|m| m.id).collect()).await.unwrap();
            }
            ack(registar_app(&mut c, s, n == 0).await);
            ack(c.request(ClientMessage::RegisterPushToken { user_id: uid(s), token: token(n) }).await.unwrap());
        }
        for s in &contas {
            let mut c = ligar(&p, s).await;
            c.send_message(&uid(s), vec![1; 8], vec![vez as u8; 10]).await.unwrap();
        }
        relay.matar();
        if *programa == deste {
            assert_eq!(com_hora(&p).await, 0, "vez {vez}");
        }
    }
    redis.limpar().await;
}

async fn criar_anexo(c: &mut RelayClient, size: u64) -> Result<String, String> {
    match c.request(ClientMessage::BlobCreate { size }).await.unwrap() {
        ServerMessage::BlobCreated { blob_id, .. } => Ok(blob_id),
        ServerMessage::Error { reason } => Err(reason),
        r => panic!("{r:?}"),
    }
}

/// Espera que o relay acabe de contar o que ja estava no disco: ai, o primeiro dia nao cabe mais.
async fn esperar_contas_feitas(c: &mut RelayClient) {
    for _ in 0..50 {
        match criar_anexo(c, 1).await {
            Ok(blob_id) => ack(c.request(ClientMessage::BlobDelete { blob_id }).await.unwrap()),
            Err(e) => return assert!(e.contains("espaco"), "{e}"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("o relay nao contou os anexos que ja tinha");
}

/// O espaco dos anexos bate certo ao atualizar, ao voltar atras e ao atualizar outra vez.
#[tokio::test]
#[ignore = "precisa do programa anterior em QT_RELAY_ANTERIOR"]
async fn o_espaco_dos_anexos_nos_dois_programas() {
    const MB: u64 = 1024 * 1024;
    let exe = anterior();
    let mut p = Programa::novo("anterior-anexos", 13);
    let mut redis = Antes::novo(&p.redis, "default").await;
    let deste = std::mem::replace(&mut p.exe, exe.clone());
    // 25 MB para o primeiro dia e 75 MB para a primeira semana. Sem o limite por dia no caminho.
    let pasta = p.pasta.0.join("anexos").to_string_lossy().into_owned();
    p.env = vec![
        ("RELAY_BLOBS", "1".into()),
        ("RELAY_BLOB_DIR", pasta),
        ("RELAY_BLOB_MAX_TOTAL_MB", "100".into()),
        ("RELAY_BLOB_FREE_DAILY_MB", "1000".into()),
        ("RELAY_BLOB_MIN_FREE_MB", "0".into()),
    ];
    let idades = [0, 3, 3, 8];
    let contas: Vec<_> = idades.iter().map(|_| SigningKeyPair::generate()).collect();
    let relay = p.arrancar().await;
    for s in &contas {
        ack(registar_app(&mut ligar(&p, s).await, s, true).await);
    }
    relay.matar();
    let mut c = BaseConfig::new(p.dir(), Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    let s = Store::abrir(&p.redis, "default", c).await.unwrap();
    for (dias, conta) in idades.iter().zip(&contas) {
        let dias = dias * DIA;
        s.sql_de_teste(false, &format!("UPDATE conta SET idade = idade - {dias}, idade_ate = idade_ate - {dias} WHERE id = X'{}'", uid(conta))).await.unwrap();
    }
    drop(s);

    for (vez, programa) in [&exe, &deste, &exe, &deste].into_iter().enumerate() {
        p.exe = programa.clone();
        let relay = p.arrancar().await;
        let mut c = Vec::new();
        for s in &contas {
            c.push(ligar(&p, s).await);
        }
        let [dia, semana, outra_semana, antiga] = &mut c[..] else { unreachable!() };
        if vez > 0 {
            esperar_contas_feitas(dia).await;
        }
        let cheio = |r: Result<String, String>| assert!(r.as_ref().is_err_and(|e| e.contains("espaco")), "vez {vez}: {r:?}");
        match vez {
            0 => {
                criar_anexo(dia, 25 * MB).await.unwrap();
                criar_anexo(semana, 5 * MB).await.unwrap();
            }
            // Os 5 MB de antes so contam para o total.
            1 => {
                for _ in 0..2 {
                    criar_anexo(semana, 25 * MB).await.unwrap();
                }
                cheio(criar_anexo(outra_semana, 1).await);
                cheio(criar_anexo(antiga, 20 * MB + 1).await);
                criar_anexo(antiga, 2 * MB).await.unwrap();
            }
            // O anterior nao conhece o limite da primeira semana, mas o total e o mesmo.
            2 => {
                cheio(criar_anexo(outra_semana, 18 * MB + 1).await);
                let id = criar_anexo(outra_semana, 18 * MB).await.unwrap();
                cheio(criar_anexo(antiga, 1).await);
                ack(antiga.request(ClientMessage::BlobDelete { blob_id: id }).await.unwrap());
            }
            _ => {
                cheio(criar_anexo(outra_semana, 1).await);
                cheio(criar_anexo(antiga, 18 * MB + 1).await);
                criar_anexo(antiga, 18 * MB).await.unwrap();
            }
        }
        relay.matar();
    }
    redis.limpar().await;
}

/// Dois relays na mesma federacao, cada um com o seu programa.
async fn federados(nome: &str, a: PathBuf, b: PathBuf) -> (Programa, Programa) {
    let porta = || std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (mut pa, mut pb) = (Programa::novo(&format!("{nome}-a"), 14), Programa::novo(&format!("{nome}-b"), 15));
    let (fa, fb) = (porta(), porta());
    let (ka, kb) = (qt_transport::generate_static_keypair().unwrap(), qt_transport::generate_static_keypair().unwrap());
    for (p, exe, eu, minha, chave, par, porta_do_par, chave_do_par) in
        [(&mut pa, a, "a", fa, &ka, "b", fb, &kb), (&mut pb, b, "b", fb, &kb, "a", fa, &ka)]
    {
        Antes::novo(&p.redis, "default").await;
        std::fs::write(p.pasta.0.join("noise.bin"), &chave.private).unwrap();
        let par = serde_json::json!({"nome": par, "url": format!("ws://127.0.0.1:{porta_do_par}"), "chave": hex(&chave_do_par.public)});
        let ficheiro = p.pasta.0.join("federacao.json");
        std::fs::write(&ficheiro, serde_json::json!({"nome": eu, "pares": [par]}).to_string()).unwrap();
        p.exe = exe;
        p.env = vec![("RELAY_FED_FILE", ficheiro.to_string_lossy().into_owned()), ("RELAY_FED_BIND", format!("127.0.0.1:{minha}"))];
    }
    (pa, pb)
}

async fn esperar_ligados(p: &Programa, vezes: usize) {
    for _ in 0..600 {
        if p.ler_registo().matches("federacao: ligado a").count() >= vezes {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("os relays nao se ligaram: {}", p.ler_registo());
}

async fn copia_no(p: &Programa, lookup: &str) -> bool {
    let mut c = ligar(p, &SigningKeyPair::generate()).await;
    matches!(c.request(ClientMessage::BackupGet { lookup: lookup.into(), part: 0 }).await.unwrap(), ServerMessage::BackupPart { .. })
}

async fn esperar_copia(p: &Programa, lookup: &str, tem: bool) {
    for _ in 0..200 {
        if copia_no(p, lookup).await == tem {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("a copia devia {}estar no outro relay", if tem { "" } else { "nao " });
}

async fn federacao(nome: &str, a: PathBuf, b: PathBuf) {
    let (pa, pb) = federados(nome, a, b).await;
    let (ra, rb) = (pa.arrancar().await, pb.arrancar().await);
    esperar_ligados(&pa, 1).await;
    esperar_ligados(&pb, 1).await;
    // Cada uma na sua casa: a segunda e uma app antiga.
    let (ana, bruno) = (SigningKeyPair::generate(), SigningKeyPair::generate());
    let (mut ca, mut cb) = (ligar(&pa, &ana).await, ligar(&pb, &bruno).await);
    ack(registar_app(&mut ca, &ana, true).await);
    ack(registar_app(&mut cb, &bruno, false).await);
    // Mensagens e bundles nos dois sentidos.
    for (de, para, id, n) in [(0, 1, uid(&bruno), 1u8), (1, 0, uid(&ana), 2)] {
        let c = [&mut ca, &mut cb];
        let [x, y] = c;
        let (de, para) = if (de, para) == (0, 1) { (x, y) } else { (y, x) };
        assert!(de.fetch_bundle(&id).await.unwrap().is_some());
        de.send_message(&id, vec![n; 8], vec![n; 100]).await.unwrap();
        let m = para.fetch_messages().await.unwrap();
        assert_eq!(m.iter().map(|m| m.ciphertext.clone()).collect::<Vec<_>>(), [vec![n; 100]]);
    }
    // Uma conta continua a existir num so relay.
    let r = registar_app(&mut ligar(&pb, &ana).await, &ana, true).await;
    assert!(matches!(&r, ServerMessage::Error { reason } if *reason == elsewhere(Some("a"))), "{r:?}");
    // A copia de recuperacao passa para o outro, e sai dos dois a pedido do dono.
    for (casa, outro, dono, cor) in [(&pa, &pb, &ana, "a7"), (&pb, &pa, &bruno, "b7")] {
        let lookup = cor.repeat(32);
        let mut c = ligar(casa, dono).await;
        let parte = ClientMessage::BackupPut { lookup: lookup.clone(), generation: "01".repeat(8), part: 0, parts: 1, data: "AAAA".into() };
        ack(c.request(parte).await.unwrap());
        for tem in [true, false] {
            esperar_copia(outro, &lookup, tem).await;
            // Abrir a app renova-a nos dois.
            ack(registar_app(&mut c, dono, true).await);
            if tem {
                ack(c.request(ClientMessage::BackupDelete).await.unwrap());
            }
        }
    }
    // Com o relay da Ana parado, ela recupera a conta no outro (que tem a copia dela) e apaga-a: quando
    // o relay volta, sai la.
    let lookup = "c7".repeat(32);
    let parte = ClientMessage::BackupPut { lookup: lookup.clone(), generation: "02".repeat(8), part: 0, parts: 1, data: "AAAA".into() };
    ack(ca.request(parte).await.unwrap());
    esperar_copia(&pb, &lookup, true).await;
    drop((ca, cb));
    // (O outro reinicia para esquecer a reserva de 60 s que fez quando ela se registou.)
    ra.matar();
    rb.matar();
    let rb = pb.arrancar().await;
    let mut c = ligar(&pb, &ana).await;
    ack(registar_app(&mut c, &ana, true).await);
    // Pedido claramente depois de o relay parar (a hora do telemovel pode estar adiantada).
    let hora = agora_ms() as u64 + 5 * 60_000;
    let sig = Some(hex(&sign(Removal::Account, &ana, hora)));
    // O outro conta a hora mais antiga das duas: acerta-se a data em que o relay parou.
    let parou = std::time::SystemTime::now() - Duration::from_secs(600);
    for f in std::fs::read_dir(pa.dir()).unwrap().map(|f| f.unwrap().path()) {
        if f.file_name().unwrap().to_string_lossy().starts_with("contas.db") {
            std::fs::File::options().write(true).open(f).unwrap().set_modified(parou).unwrap();
        }
    }
    ack(c.request(ClientMessage::DeleteAccount { user_id: uid(&ana), at_ms: Some(hora), sig }).await.unwrap());
    drop(c);
    let ra = pa.arrancar().await;
    esperar_ligados(&pa, 2).await;
    let mut saiu = false;
    for _ in 0..450 {
        let mut c = ligar(&pb, &bruno).await;
        let r = c.request(ClientMessage::SendMessage { to: uid(&ana), sealed_from: vec![1; 8], ciphertext: vec![1; 8], silent: false, wake: None }).await.unwrap();
        saiu = matches!(&r, ServerMessage::Error { reason } if reason == RECIPIENT_DELETED);
        let mut c = ligar(&pa, &ana).await;
        let la = c.request(ClientMessage::RegisterPushToken { user_id: uid(&ana), token: "abc".into() }).await.unwrap();
        saiu &= matches!(&la, ServerMessage::Error { reason } if reason == NOT_REGISTERED);
        if saiu {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(saiu, "a conta continua num dos relays: {}", pa.ler_registo());
    ra.matar();
    rb.matar();
    for p in [&pa, &pb] {
        Antes::novo(&p.redis, "default").await;
    }
}

/// Os relays atualizam-se um de cada vez: durante esse tempo a federacao tem os dois programas.
#[tokio::test]
#[ignore = "precisa do programa anterior em QT_RELAY_ANTERIOR"]
async fn federacao_entre_os_dois_programas_nos_dois_sentidos() {
    let exe = anterior();
    let deste = PathBuf::from(env!("CARGO_BIN_EXE_relay_server"));
    federacao("fed-antes-agora", exe.clone(), deste.clone()).await;
    federacao("fed-agora-antes", deste, exe).await;
}
