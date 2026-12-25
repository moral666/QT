//! O relay funciona com o Redis de producao: utilizador `qt-relay` com a lista
//! FECHADA de comandos de `deploy/redis/qt-redis.conf`. Os outros testes usam um
//! Redis sem restricoes, por isso nao apanhavam um comando novo esquecido na lista
//! (foi o que aconteceu com os anexos: "erro interno" so no servidor).
//!
//! Arranca um `redis-server` proprio numa porta livre com a linha `user qt-relay`
//! tirada do ficheiro de deploy. Sem `redis-server` instalado, o teste e saltado.

mod common;
use base64::Engine;
use common::antes::{e_global, Antes};
use common::processo::{Pasta, CHAVE};
use qt_server::{voltar_ao_redis, BaseConfig, BlobConfig, Chave, Store};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Redis(Child);

impl Drop for Redis {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn start_redis_with_production_acl(password: &str) -> Option<(Redis, u16)> {
    start_redis_with_acl_lines(&[("user qt-relay ", "SUBSTITUI_POR_PASSWORD_FORTE", password)])
}

/// Redis de teste com as linhas `user ...` do ficheiro de deploy (prefixo, marcador, password).
fn start_redis_with_acl_lines(users: &[(&str, &str, &str)]) -> Option<(Redis, u16)> {
    let (conf, port) = redis_conf(users, "appendonly no")?;
    Some((spawn_redis(&conf, port), port))
}

/// Ficheiro de configuracao de teste, com o utilizador `default` e os `users` tirados do deploy.
fn redis_conf(users: &[(&str, &str, &str)], persistencia: &str) -> Option<(std::path::PathBuf, u16)> {
    if Command::new("redis-server").arg("--version").stdout(Stdio::null()).status().is_err() {
        eprintln!("redis-server nao instalado: teste saltado");
        return None;
    }
    let deploy = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../deploy/redis/qt-redis.conf")).unwrap();
    let mut acl = String::new();
    for (prefix, marker, password) in std::iter::once(&("user default ", "SEM_MARCADOR", "")).chain(users) {
        let line = deploy.lines().find(|l| l.starts_with(prefix)).expect("linha do utilizador no qt-redis.conf");
        acl.push_str(&line.replace(marker, password));
        acl.push('\n');
    }
    let port = free_port();
    let conf = std::env::temp_dir().join(format!("qt-acl-{}-{port}.conf", std::process::id()));
    std::fs::write(&conf, format!("port {port}\nbind 127.0.0.1\nsave \"\"\n{persistencia}\n{acl}")).unwrap();
    Some((conf, port))
}

fn spawn_redis(conf: &std::path::Path, port: u16) -> Redis {
    let redis = Redis(Command::new("redis-server").arg(conf).stdout(Stdio::null()).spawn().unwrap());
    for _ in 0..50 {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return redis;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("o redis-server de teste nao arrancou"); // o Drop de `redis` termina o processo
}

#[tokio::test]
async fn relay_completo_com_a_lista_de_comandos_de_producao() {
    let pw = "ab12".repeat(16);
    let Some((_redis, port)) = start_redis_with_production_acl(&pw) else { return };
    let dir = std::env::temp_dir().join(format!("qt-acl-anexos-{}-{port}", std::process::id()));
    // Store::new usa o prefixo "default", o unico que o ACL deixa usar.
    let mut store = Store::new(&format!("redis://qt-relay:{pw}@127.0.0.1:{port}")).unwrap();
    let mut cfg = BlobConfig::new(&dir);
    cfg.min_free_bytes = 0;
    cfg.max_user_bytes_per_day = 1000;
    store.enable_blobs(cfg).unwrap();
    let alice = "a".repeat(64);

    // Mensagens e bundles (o que ja existia).
    store.register_bundle(alice.clone(), vec![1, 2, 3]).await.unwrap();
    assert_eq!(store.get_bundle(&alice).await.unwrap(), Some(vec![1, 2, 3]));
    store.enqueue_message(&alice, alice.clone(), vec![], vec![9; 10]).await.unwrap();
    let q = store.peek_messages(&alice, 40_000).await.unwrap();
    assert_eq!(q.len(), 1);
    assert_eq!(store.ack_messages(&alice, &[q[0].id]).await.unwrap(), 1);

    // Estado ao autenticar, envio, recusa, confirmacao com a pagina guardada, registo e premium.
    assert_eq!(store.auth_state(&alice).await.unwrap(), (false, true, 0));
    assert!(store.is_registered(&alice).await.unwrap());
    store.enqueue(qt_server::store::Sender::Registered, alice.clone(), vec![], vec![3; 10]).await.unwrap();
    let mut known: Vec<u64> = store.peek_messages(&alice, 40_000).await.unwrap().iter().map(|m| m.id).collect();
    let first = known[0];
    assert_eq!(store.ack_known(&alice, &[first], &mut known).await.unwrap(), vec![first]);
    let bob = "b".repeat(64);
    store.register_bundle(bob.clone(), vec![1]).await.unwrap();
    store.enqueue_message(&alice, bob.clone(), vec![], vec![1]).await.unwrap();
    store.fed_largar(&bob).await.unwrap();
    assert!(matches!(
        store.enqueue_message(&alice, bob.clone(), vec![], vec![1]).await,
        Err(qt_server::store::StoreError::RecipientUnknown)
    ));
    let age = qt_server::store::NewAccount::No;
    assert_eq!(store.register_full(&alice, vec![1, 2, 3], Some(&[vec![4; 36]]), age).await.unwrap(), None);
    assert!(store.premium_allows(&alice).await.unwrap());

    // One-time prekeys.
    store.replace_one_time_prekeys(&alice, &[vec![1; 36], vec![2; 36]]).await.unwrap();
    assert_eq!(store.count_one_time_prekeys(&alice).await.unwrap(), 2);
    assert_eq!(store.pop_one_time_prekey(&alice).await.unwrap(), Some(vec![1; 36]));
    store.replace_one_time_prekeys(&alice, &[vec![3; 36]]).await.unwrap();
    assert_eq!(store.pop_one_time_prekey(&alice).await.unwrap(), Some(vec![3; 36]));
    assert_eq!(store.pop_one_time_prekey(&alice).await.unwrap(), None);

    // Anexos: todos os comandos novos (HMSET, HSET, HGET, HGETALL, DEL).
    let (id, token) = store.blob_create(&alice, 5).await.unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode([7u8; 5]);
    assert!(store.blob_put(&id, &token, 0, &b64).await.unwrap().complete);
    assert!(store.blob_info(&id).await.unwrap().complete);
    assert_eq!(store.blob_get(&id, 0).await.unwrap(), (5, vec![7u8; 5]));
    store.sweep_blobs().await.unwrap();
    store.blob_delete(&id).await.unwrap();
    assert!(matches!(store.blob_info(&id).await, Err(qt_server::blobs::BlobError::NotFound)));
    // Quota diaria ultrapassada: recusado, sem gastar nada. Se gastasse, o pedido pequeno a
    // seguir tambem seria recusado.
    assert!(matches!(store.blob_create(&alice, 2000).await, Err(qt_server::blobs::BlobError::Quota)));
    assert!(store.blob_create(&alice, 5).await.is_ok());

    // Apagar a conta (DeleteAccount).
    store.enqueue_message(&alice, alice.clone(), vec![], vec![1; 4]).await.unwrap();
    store.delete_account(&alice).await.unwrap();
    assert_eq!(store.get_bundle(&alice).await.unwrap(), None);
    assert!(store.peek_messages(&alice, 40_000).await.unwrap().is_empty());
    assert!(matches!(
        store.enqueue_message(&alice, alice.clone(), vec![], vec![1; 4]).await,
        Err(qt_server::store::StoreError::RecipientDeleted)
    ));
    // Publicar um bundle de novo desfaz a eliminacao.
    store.register_bundle(alice.clone(), vec![4]).await.unwrap();
    store.enqueue_message(&alice, alice.clone(), vec![], vec![1; 4]).await.unwrap();

    // Denuncias e banimentos (operador).
    let id = store.submit_report(&alice, vec![1; 100], true).await.unwrap();
    let (reports, more) = store.list_reports(0, 40_000).await.unwrap();
    assert_eq!((reports.len(), more, reports[0].id), (1, false, id));
    store.delete_report(id).await.unwrap();
    assert!(store.list_reports(0, 40_000).await.unwrap().0.is_empty());
    store.ban(&alice).await.unwrap();
    assert!(store.is_banned(&alice).await.unwrap());
    assert_eq!(store.list_bans().await.unwrap(), vec![alice.clone()]);
    store.unban(&alice).await.unwrap();
    assert!(!store.is_banned(&alice).await.unwrap());

    // Copia de recuperacao.
    let lookup = "ab".repeat(32);
    store.backup_put(&alice, &lookup, "0123456789abcdef", 0, 1, vec![5; 10]).await.unwrap();
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), Some((1, vec![5; 10])));
    store.renew_backup(&alice).await.unwrap();
    store.delete_backup(&alice).await.unwrap();
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), None);

    // O mesmo com as copias em ficheiros, incluindo passar para la uma que estava na base, e a limpeza.
    store.backup_put(&alice, &lookup, "0123456789abcdef", 0, 1, vec![5; 10]).await.unwrap();
    let copias = std::env::temp_dir().join(format!("qt-acl-copias-{}-{port}", std::process::id()));
    let mut cfg = qt_server::BackupConfig::new(&copias);
    cfg.min_free_bytes = 0;
    store.enable_backups(cfg).unwrap();
    store.renew_backup(&alice).await.unwrap();
    assert!(copias.join(&lookup[..2]).join(&lookup).is_file());
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), Some((1, vec![5; 10])));
    store.backup_put(&alice, &lookup, "fedcba9876543210", 0, 1, vec![6; 10]).await.unwrap();
    store.expire_backup_of_banned(&alice).await.unwrap();
    store.sweep_backups().await.unwrap();
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), Some((1, vec![6; 10])));
    store.delete_backup(&alice).await.unwrap();
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), None);

    // Copias nos dois relays: estado, copia vinda de outro, fila por par, revisao do disco e contas
    // que voltam ao relay delas.
    let depois = store.backup_state(&alice).await.unwrap().at + 1_000;
    assert!(store.replica_check(&alice, &lookup, "0123456789abcdef", depois, 90 * 86_400).await.unwrap());
    store.replica_put(&alice, &lookup, "0123456789abcdef", 0, 1, vec![7; 10], depois, 86_400).await.unwrap();
    assert!(!store.replica_check(&alice, &lookup, "0123456789abcdef", depois, 90 * 86_400).await.unwrap());
    let estado = store.backup_state(&alice).await.unwrap();
    assert_eq!(store.backup_all_parts(&estado.copia.unwrap()).await.unwrap(), Some(vec![vec![7; 10]]));
    let prefixo = u8::from_str_radix(&lookup[..2], 16).unwrap();
    assert_eq!(store.backup_owners(prefixo).await.unwrap(), vec![alice.clone()]);
    store.replica_delete(&alice, depois + 1).await.unwrap();
    assert_eq!(store.backup_get(&lookup, 0).await.unwrap(), None);
    store.bk_sync_add("par", &alice).await.unwrap();
    assert_eq!(store.bk_sync_len("par").await.unwrap(), 1);
    assert_eq!(store.bk_sync_take("par").await.unwrap(), Some(alice.clone()));
    assert_eq!(store.bk_sync_take("par").await.unwrap(), None);
    store.fed_marcar_movida(&alice, "par").await.unwrap();
    assert_eq!(store.fed_movida(&alice).await.unwrap().as_deref(), Some("par"));
    assert_eq!(store.fed_por_encaminhar(10).await.unwrap(), vec![alice.clone()]);
    store.fed_encaminhada(&alice).await.unwrap();
    assert!(store.fed_por_encaminhar(10).await.unwrap().is_empty());

    // Premium.
    store.set_premium(&alice, 4_102_444_800_000).await.unwrap();
    assert_eq!(store.premium_until(&alice).await.unwrap(), 4_102_444_800_000);
    assert_eq!(store.list_premium().await.unwrap().len(), 1);
    store.set_premium(&alice, 0).await.unwrap();
    assert_eq!(store.premium_until(&alice).await.unwrap(), 0);

    // Comunidade (0.9.52): envios como as denuncias e a lista com GET, SET, EXPIRE e MULTI/EXEC.
    let id = store.submit_community(&alice, vec![2; 100], true).await.unwrap();
    let (subs, more) = store.list_community(0, 40_000).await.unwrap();
    assert_eq!((subs.len(), more, subs[0].0), (1, false, id));
    store.delete_community(id).await.unwrap();
    assert!(store.list_community(0, 40_000).await.unwrap().0.is_empty());
    let h = "cd".repeat(32);
    assert_eq!(store.community_keep(std::slice::from_ref(&h)).await.unwrap(), vec![h.clone()]);
    store.community_put_photo(&h, vec![8; 50]).await.unwrap();
    assert!(store.community_keep(std::slice::from_ref(&h)).await.unwrap().is_empty());
    store.community_publish(7, vec![9; 40]).await.unwrap();
    assert_eq!(store.community_version().await.unwrap(), 7);
    assert_eq!(store.community_index().await.unwrap(), Some((7, vec![9; 40])));
    assert_eq!(store.community_photo(&h).await.unwrap(), Some(vec![8; 50]));
    let _ = std::fs::remove_dir_all(dir);
}

/// As contas e as filas passam do Redis para o disco, e voltam, com o utilizador de producao.
#[tokio::test]
async fn mudanca_para_o_disco_e_volta_com_a_lista_de_comandos_de_producao() {
    let pw = "0f1e".repeat(16);
    let users = [("user qt-relay ", "SUBSTITUI_POR_PASSWORD_FORTE", pw.as_str())];
    let Some((conf, port)) = redis_conf(&users, "appendonly no") else { return };
    // Para o teste encher e ver o Redis (KEYS e TYPE), que o relay nao pode.
    std::fs::write(&conf, std::fs::read_to_string(&conf).unwrap() + "user teste on >teste ~* &* +@all\n").unwrap();
    let _redis = spawn_redis(&conf, port);
    let mut redis = Antes::novo(&format!("redis://teste:teste@127.0.0.1:{port}"), "default").await;
    redis.povoar().await;
    let antes = redis.tudo().await;

    let (pasta, url) = (Pasta::nova("acl"), format!("redis://qt-relay:{pw}@127.0.0.1:{port}"));
    let mut cfg = BaseConfig::new(pasta.dados(), Chave::nova(CHAVE));
    cfg.min_livre_bytes = 0;
    let store = Store::abrir(&url, "default", cfg).await.unwrap();
    assert_eq!(store.tamanhos().await.unwrap().contas, 5);
    assert!(redis.tudo().await.keys().all(|n| e_global(n)));
    drop(store);
    voltar_ao_redis(&url, "default", &pasta.dados(), &Chave::nova(CHAVE)).await.unwrap();
    let nomes = |t: std::collections::BTreeMap<String, common::antes::Chave>| t.into_keys().filter(|n| !n.starts_with("otpk:")).collect::<Vec<_>>();
    assert_eq!(nomes(redis.tudo().await), nomes(antes));
}

/// O que o relay grava em transacao no Redis (a lista da Comunidade) tem de continuar la depois de
/// ele reiniciar. Ate 26/11/2026 o `default` nao tinha permissoes e o Redis deitava fora as
/// transacoes ao reler o AOF; as contas, que ainda la estavam, deixavam de existir ate cada app
/// voltar a abrir. Quem volta atras (`voltar-ao-redis`) precisa disto outra vez.
#[tokio::test]
async fn o_que_fica_no_redis_sobrevive_a_um_reinicio_dele() {
    let pw = "ef56".repeat(16);
    let dados = std::env::temp_dir().join(format!("qt-acl-aof-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dados);
    std::fs::create_dir_all(&dados).unwrap();
    let persistencia = format!("dir {}\nappendonly yes\nappendfsync always", dados.display());
    let users = [("user qt-relay ", "SUBSTITUI_POR_PASSWORD_FORTE", pw.as_str())];
    let Some((conf, port)) = redis_conf(&users, &persistencia) else { return };
    let url = format!("redis://qt-relay:{pw}@127.0.0.1:{port}");
    let alice = "a".repeat(64);

    let redis = spawn_redis(&conf, port);
    let store = Store::new(&url).unwrap();
    let h = "cd".repeat(32);
    store.community_put_photo(&h, vec![8; 50]).await.unwrap();
    store.community_publish(7, vec![9; 40]).await.unwrap();
    let denuncia = store.submit_report(&alice, vec![1; 100], true).await.unwrap();
    drop((store, redis));

    let _redis = spawn_redis(&conf, port);
    let store = Store::new(&url).unwrap();
    assert_eq!(store.community_index().await.unwrap(), Some((7, vec![9; 40])), "a lista perdeu-se no reinicio");
    assert_eq!(store.community_photo(&h).await.unwrap(), Some(vec![8; 50]));
    assert_eq!(store.list_reports(0, 40_000).await.unwrap().0[0].id, denuncia);

    // As permissoes do `default` nao abrem a porta: continua desligado.
    let mut sem_password = redis::Client::open(format!("redis://127.0.0.1:{port}")).unwrap().get_connection().unwrap();
    assert!(redis::cmd("PING").query::<String>(&mut sem_password).is_err());
    assert!(redis::cmd("AUTH").arg("default").arg("qualquer").query::<String>(&mut sem_password).is_err());
    let _ = std::fs::remove_dir_all(dados);
}

/// Federacao (fase 1): o estado das contas, a marca "por verificar" e largar uma conta.
#[tokio::test]
async fn federacao_com_a_lista_de_comandos_de_producao() {
    use qt_server::federation::Estado;
    let pw = "cd34".repeat(16);
    let Some((_redis, port)) = start_redis_with_production_acl(&pw) else { return };
    let store = Store::new(&format!("redis://qt-relay:{pw}@127.0.0.1:{port}")).unwrap();
    let id = "b".repeat(64);
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::NaoTenho);
    store.register_bundle(id.clone(), vec![1]).await.unwrap();
    store.fed_marcar_por_verificar(&id).await.unwrap();
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::TenhoPorVerificar);
    assert_eq!(store.fed_por_verificar(10).await.unwrap(), vec![id.clone()]);
    store.fed_verificado(&id).await.unwrap();
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::Tenho);
    store.set_push_token(&id, Some("tok-1")).await.unwrap();
    store.fed_marcar_por_verificar(&id).await.unwrap();
    store.fed_largar(&id).await.unwrap();
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::NaoTenho);
    assert_eq!(store.get_push_token(&id).await.unwrap(), None);
    assert!(store.fed_por_verificar(10).await.unwrap().is_empty());
    store.register_bundle(id.clone(), vec![1]).await.unwrap();
    assert!(store.delete_account(&id).await.unwrap());
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::Apagada);
    store.ban(&id).await.unwrap();
    assert_eq!(store.fed_estado(&id).await.unwrap(), Estado::Banida);
}
