//! O disco do relay guarda o dia em que cada conta se registou, nunca a hora, e os prazos que se
//! renovam quando a app abre acabam sempre no fim de um dia (UTC). Precisa de um Redis em
//! 127.0.0.1:6379.

mod common;
use common::antes::{agora_ms, id, prekey};
use common::processo::{Pasta, CHAVE};
use common::*;

use qt_server::store::{NewAccount, BACKUP_TTL_SECONDS};
use qt_server::{BackupConfig, BaseConfig, Chave, Store};
use rusqlite::types::Value;
use std::path::Path;
use std::time::{Duration, SystemTime};

const REDIS: &str = "redis://127.0.0.1:6379";
const DIA: i64 = 86_400_000;
const G1: &str = "0101010101010101";

async fn abrir(nome: &str, dir: &Path) -> Store {
    let mut c = BaseConfig::new(dir, Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    let mut s = Store::abrir(REDIS, &format!("dia-{nome}-{}", std::process::id()), c).await.unwrap();
    let mut copias = BackupConfig::new(dir.join("copias"));
    copias.min_free_bytes = 0;
    s.enable_backups(copias).unwrap();
    s
}

/// Uma conta com tudo o que um registo pode deixar: bundle, prekeys, token, copia e as marcas da
/// federacao.
async fn abrir_a_app(s: &Store, conta: &str, lookup: &str, nova: NewAccount) {
    s.fed_marcar_por_verificar(conta).await.unwrap();
    let copia = s.register_full(conta, vec![1; 50], Some(&[prekey(1), prekey(2)]), nova).await.unwrap();
    s.set_push_token(conta, Some(&format!("token-{}", &conta[..4]))).await.unwrap();
    match copia {
        Some(l) => s.renew_backup_of(conta, &l).await.unwrap(),
        None => s.backup_put(conta, lookup, G1, 0, 1, vec![7; 100]).await.unwrap(),
    }
    s.mark_read(conta).await.unwrap();
}

/// Todos os numeros de `conta`, `copia` e `marca`, com o nome da coluna.
async fn numeros(s: &Store) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for (nas_filas, tabela) in [(false, "conta"), (false, "copia"), (true, "marca")] {
        let nomes = s.sql_de_teste(nas_filas, &format!("SELECT name FROM pragma_table_info('{tabela}')")).await.unwrap();
        for linha in s.sql_de_teste(nas_filas, &format!("SELECT * FROM {tabela}")).await.unwrap() {
            for (nome, valor) in nomes.iter().zip(linha) {
                if let (Value::Text(nome), Value::Integer(n)) = (&nome[0], valor) {
                    out.push((format!("{tabela}.{nome}"), n));
                }
            }
        }
    }
    out
}

/// So estes dizem uma hora: quando a conta nasceu (30 dias, para os limites das contas novas) e
/// quando a copia mudou (nao muda por se abrir a app).
const COM_HORA: [&str; 4] = ["conta.idade", "conta.idade_ate", "conta.copia_em", "conta.n"];

fn so_dias(numeros: &[(String, i64)]) {
    let prazos = numeros.iter().filter(|(nome, _)| nome.ends_with("_ate") || nome.ends_with("expira")).count();
    assert!(prazos >= 9, "{numeros:?}");
    for (nome, n) in numeros {
        // Os numeros pequenos sao contagens e tipos.
        assert!(COM_HORA.contains(&nome.as_str()) || *n < 1_000 || n % DIA == 0, "{nome} tem uma hora: {n}");
    }
}

#[tokio::test]
async fn depois_de_um_registo_so_ha_dias_no_disco() {
    let pasta = Pasta::nova("dia-registo");
    let s = abrir("registo", &pasta.dados()).await;
    let (nova, antiga) = (id(1), id(2));
    abrir_a_app(&s, &nova, &id(0xa1), NewAccount::Created).await;
    s.fed_marcar_movida(&id(3), "espanha").await.unwrap();
    so_dias(&numeros(&s).await);
    // Uma conta antiga, ao abrir a app outra vez.
    for _ in 0..2 {
        abrir_a_app(&s, &antiga, &id(0xa2), NewAccount::No).await;
        s.renew_bundle(&antiga).await.unwrap();
    }
    so_dias(&numeros(&s).await);
    let registada = s.sql_de_teste(false, &format!("SELECT registada, bundle_ate FROM conta WHERE id = X'{antiga}'")).await.unwrap();
    let fim_de_hoje = (agora_ms() + DIA - 1) / DIA * DIA;
    assert_eq!(registada[0], [Value::Integer(fim_de_hoje), Value::Integer(fim_de_hoje + 90 * DIA)]);
    // Com o relay a andar, a hora continua a saber-se.
    assert!((s.registada_em(&antiga).await.unwrap() as i64 - agora_ms()).abs() < 10_000);
}

#[tokio::test]
async fn uma_base_com_horas_acerta_se_sozinha_ao_arrancar() {
    let pasta = Pasta::nova("dia-antiga");
    let s = abrir("antiga", &pasta.dados()).await;
    let esquema = "SELECT group_concat(sql, ';') FROM (SELECT sql FROM sqlite_schema ORDER BY name)";
    let era = (s.sql_de_teste(false, esquema).await.unwrap(), s.sql_de_teste(false, "PRAGMA user_version").await.unwrap());
    for n in 1..=5 {
        abrir_a_app(&s, &id(n), &id(0xa0 + n), NewAccount::Created).await;
    }
    // So com o que uma conta antiga tem: o resto fica sem prazo.
    s.register_bundle(id(9), vec![1]).await.unwrap();
    // As horas que o relay anterior la punha.
    let agora = agora_ms();
    let hora = agora - 5 * DIA - 1_234;
    let ate = hora + 90 * DIA;
    s.sql_de_teste(
        false,
        &format!(
            "UPDATE conta SET bundle_ate = {ate}, prekeys_ate = {ate} + 1, token_ate = {ate} + 2, registada = {hora}, registada_ate = {ate} + {DIA},
             por_verificar_ate = {ate}, copia_ate = {ate}, copia_em_ate = {ate} WHERE registada IS NOT NULL"
        ),
    )
    .await
    .unwrap();
    s.sql_de_teste(false, &format!("UPDATE copia SET expira = {ate}")).await.unwrap();
    s.sql_de_teste(true, &format!("INSERT INTO marca VALUES (X'{}', 1, {ate})", id(1))).await.unwrap();
    let nascida = s.sql_de_teste(false, "SELECT idade, idade_ate FROM conta ORDER BY n").await.unwrap();
    drop(s);

    let mut depois = Vec::new();
    for vez in 0..2 {
        let s = abrir("antiga", &pasta.dados()).await;
        let numeros = numeros(&s).await;
        so_dias(&numeros);
        let fim = |ms: i64| (ms + DIA - 1) / DIA * DIA;
        for (nome, n) in &numeros {
            match nome.as_str() {
                "conta.registada" => assert_eq!(*n, fim(hora)),
                "conta.registada_ate" => assert_eq!(*n, fim(ate + DIA)),
                "conta.token_ate" | "conta.prekeys_ate" | "copia.expira" | "marca.expira" => assert_eq!(*n, fim(ate), "{nome}"),
                _ => {}
            }
        }
        assert_eq!(s.sql_de_teste(false, "SELECT idade, idade_ate FROM conta ORDER BY n").await.unwrap(), nascida, "a idade fica");
        // O ficheiro e o mesmo para o programa anterior, e nada se perdeu.
        assert_eq!((s.sql_de_teste(false, esquema).await.unwrap(), s.sql_de_teste(false, "PRAGMA user_version").await.unwrap()), era);
        for n in 1..=5 {
            assert!(s.is_registered(&id(n)).await.unwrap());
            assert_eq!(s.count_one_time_prekeys(&id(n)).await.unwrap(), 2);
            assert_eq!(s.backup_get(&id(0xa0 + n), 0).await.unwrap(), Some((1, vec![7; 100])));
        }
        assert_eq!(s.registada_em(&id(9)).await.unwrap(), 0, "conta sem a data continua sem ela");
        if vez == 0 {
            depois = numeros;
        } else {
            assert_eq!(numeros, depois, "so se acerta uma vez");
        }
    }
}

/// Depois de reiniciar, o que se sabe de um registo de hoje e que foi antes de o relay parar.
#[tokio::test]
async fn depois_de_reiniciar_um_registo_e_anterior_a_ultima_escrita() {
    longe_da_meia_noite().await;
    let pasta = Pasta::nova("dia-parou");
    let s = abrir("parou", &pasta.dados()).await;
    let antes = agora_ms();
    s.register_full(&id(1), vec![1], None, NewAccount::No).await.unwrap();
    let certa = s.registada_em(&id(1)).await.unwrap() as i64;
    assert!((antes..=agora_ms()).contains(&certa));
    drop(s);
    // Reiniciado logo a seguir: nunca uma hora anterior ao registo.
    let s = abrir("parou", &pasta.dados()).await;
    let sabe = s.registada_em(&id(1)).await.unwrap() as i64;
    assert!((certa..=agora_ms()).contains(&sabe), "{certa} {sabe}");
    drop(s);
    // Parado ha uma hora: a data dos ficheiros diz ate quando ele trabalhou.
    let parou = SystemTime::now() - Duration::from_secs(3600);
    for f in pasta.ficheiros().iter().filter(|f| f.starts_with("contas.db")) {
        std::fs::File::options().write(true).open(pasta.dados().join(f)).unwrap().set_modified(parou).unwrap();
    }
    let s = abrir("parou", &pasta.dados()).await;
    let sabe = s.registada_em(&id(1)).await.unwrap() as i64;
    assert!((55 * 60_000..=60 * 60_000).contains(&(agora_ms() - sabe)), "{}", agora_ms() - sabe);
    // Um registo novo volta a ter a hora certa.
    s.register_full(&id(1), vec![1], None, NewAccount::No).await.unwrap();
    assert!(agora_ms() - (s.registada_em(&id(1)).await.unwrap() as i64) < 10_000);
}

async fn prazo(s: &Store) -> Value {
    s.sql_de_teste(false, "SELECT expira FROM copia").await.unwrap()[0][0].clone()
}

/// Os prazos das copias viajam entre relays em segundos: ir e voltar muitas vezes nao os aumenta.
#[tokio::test]
async fn o_prazo_de_uma_copia_nao_cresce_de_relay_para_relay() {
    let (pa, pb) = (Pasta::nova("dia-a"), Pasta::nova("dia-b"));
    let (a, b) = (abrir("a", &pa.dados()).await, abrir("b", &pb.dados()).await);
    let (dona, lookup) = (id(1), id(0xa1));
    for s in [&a, &b] {
        s.register_bundle(dona.clone(), vec![1]).await.unwrap();
    }
    a.backup_put(&dona, &lookup, G1, 0, 1, vec![7; 100]).await.unwrap();
    let era = prazo(&a).await;
    let e = a.backup_state(&dona).await.unwrap();
    b.replica_put(&dona, &lookup, G1, 0, 1, vec![7; 100], e.at, e.copia.unwrap().ttl).await.unwrap();
    assert_eq!(prazo(&b).await, era);
    for _ in 0..5 {
        for (de, para) in [(&a, &b), (&b, &a)] {
            let e = de.backup_state(&dona).await.unwrap();
            // Um relay anterior tem o mesmo prazo com uns segundos a mais ou a menos.
            for desvio in [-20, 20] {
                assert!(!para.replica_check(&dona, &lookup, G1, e.at, e.copia.as_ref().unwrap().ttl + desvio).await.unwrap());
                assert_eq!(prazo(para).await, era);
            }
        }
    }
    let Value::Integer(era) = era else { panic!() };
    assert!((era - agora_ms() - BACKUP_TTL_SECONDS * 1000).abs() <= DIA);
}
