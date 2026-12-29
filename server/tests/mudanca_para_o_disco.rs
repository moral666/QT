//! A mudanca das contas e das filas do Redis para o disco, a volta atras, e as duas com o processo
//! morto a meio. Precisa de um Redis em 127.0.0.1:6379.

mod common;
use common::antes::*;
use common::guardado::na_base;
use common::processo::{Pasta, Programa, CHAVE};

use qt_server::federation::Estado;
use qt_server::store::Sender;
use qt_server::{voltar_ao_redis, BaseConfig, Chave, Store};
use std::collections::BTreeMap;
use std::path::Path;

const REDIS: &str = "redis://127.0.0.1:6379";

fn cfg(dir: &Path) -> BaseConfig {
    let mut c = BaseConfig::new(dir, Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    c
}

fn prefixo(nome: &str) -> String {
    format!("mudanca-{nome}-{}", std::process::id())
}

/// O que passa para o disco, como estava no Redis.
fn das_contas(tudo: &BTreeMap<String, common::antes::Chave>) -> BTreeMap<String, common::antes::Chave> {
    tudo.iter().filter(|(n, _)| !e_global(n)).map(|(n, v)| (n.clone(), v.clone())).collect()
}

/// O prazo que faltava no Redis e o que falta agora. O que se renova ao abrir a app passa a acabar
/// ao fim do dia (UTC); o resto fica igual.
fn mesmo_prazo(nome: &str, antes: i64, agora: i64, folga: i64) -> bool {
    const DO_DIA: [&str; 13] =
        ["bundle:", "otpk:", "push:", "pushowner:", "regem:", "fed:pv:", "fed:movida:", "bkof:", "bkat:", "bkhead:", "bkown:", "bkpart:", "nunca:"];
    // As partes de uma copia a meio do envio duram meia hora.
    if antes < DIA || !DO_DIA.iter().any(|n| nome.starts_with(n)) {
        return (antes - agora).abs() <= folga;
    }
    let ja = agora_ms() / 1000;
    let fim = |falta: i64| (ja + falta + DIA - 1) / DIA * DIA - ja;
    [-folga, 0, folga].iter().any(|f| (fim(antes + f) - agora).abs() <= folga)
}

/// A base tem tudo o que o Redis tinha, com os mesmos prazos e mais nada.
async fn conferir_nomes_e_prazos(s: &Store, antes: &BTreeMap<String, common::antes::Chave>) {
    let mut falta: BTreeMap<String, common::antes::Chave> =
        das_contas(antes).into_iter().filter(|(n, _)| !["seq", "bans", "premiums"].contains(&n.as_str())).collect();
    for g in na_base(s).await {
        let nome = match g.nome.as_str() {
            "lista:verificar" => "fed:verificar".into(),
            "lista:encaminhar" => "fed:encaminhar".into(),
            n if n.starts_with("lista:copia:") => n.replace("lista:copia:", "bksync:"),
            // No Redis o token so aparecia como resumo.
            n if n.starts_with("pushowner:") => falta.keys().find(|k| k.starts_with("pushowner:")).unwrap().clone(),
            n => n.to_string(),
        };
        let (valores, ttl) = falta.remove(&nome).unwrap_or_else(|| panic!("a mais na base: {nome}"));
        assert!(mesmo_prazo(&nome, ttl, g.ttl, 5), "{nome}: faltavam {ttl} s e agora faltam {}", g.ttl);
        assert_eq!(g.len, valores.len() as i64, "{nome}");
    }
    assert!(falta.is_empty(), "falta na base: {:?}", falta.keys());
}

/// O que `Antes::povoar` la pos, visto pelo Store.
async fn conferir_conteudo(s: &Store) {
    let (um, dois, tres) = (id(1), id(2), id(3));
    assert_eq!(s.get_bundle(&um).await.unwrap().unwrap(), b"bundle da 1");
    assert_eq!(s.get_bundle(&dois).await.unwrap().unwrap(), b"bundle da 2");
    assert_eq!(s.count_one_time_prekeys(&um).await.unwrap(), 3);
    assert_eq!(s.get_push_token(&um).await.unwrap().as_deref(), Some("um-token"));
    let (banida, registada, criada) = s.auth_state(&um).await.unwrap();
    assert!(!banida && registada);
    assert!((agora_ms() - 5 * DIA * 1000 - criada as i64).abs() < 90_000, "criada ha 5 dias");
    assert_eq!(s.auth_state(&dois).await.unwrap().2, 0, "conta antiga");

    let fila = s.peek_messages(&um, 1_000_000).await.unwrap();
    assert_eq!(fila.iter().map(|m| m.ciphertext.clone()).collect::<Vec<_>>(), (0..5u8).map(|i| vec![i; 100 + i as usize]).collect::<Vec<_>>());
    assert!(fila.iter().all(|m| m.sealed_from == b"selo" && m.id > 1024), "ids acima dos que ja foram dados");
    let oito: Vec<Vec<u8>> = s.peek_messages(&id(8), 1_000_000).await.unwrap().into_iter().map(|m| m.ciphertext).collect();
    assert_eq!(oito, [b"oito-a".to_vec(), b"oito-b".to_vec()]);

    let premium = s.list_premium().await.unwrap();
    assert_eq!(premium.iter().map(|p| p.user_id.clone()).collect::<Vec<_>>(), [tres.clone(), dois.clone()]);
    assert!((premium[0].until_ms as i64 - agora_ms() - 10 * DIA * 1000).abs() < 60_000);
    assert_eq!(s.list_bans().await.unwrap(), [id(5), id(4)]);
    assert!(s.is_banned(&id(4)).await.unwrap() && !s.is_banned(&um).await.unwrap());

    assert_eq!(s.fed_estado(&id(6)).await.unwrap(), Estado::Apagada);
    assert_eq!(s.fed_estado(&id(7)).await.unwrap(), Estado::TenhoPorVerificar);
    assert_eq!(s.fed_estado(&um).await.unwrap(), Estado::Tenho);
    assert_eq!(s.fed_por_verificar(10).await.unwrap(), [id(7), tres]);
    assert_eq!(s.fed_movida(&id(8)).await.unwrap().as_deref(), Some("espanha"));
    assert_eq!(s.fed_por_encaminhar(10).await.unwrap(), [id(8)]);
    assert_eq!(s.prova(&id(9)).await.unwrap().unwrap().prova.sig, "ab");
    assert_eq!(s.bk_sync_len("espanha").await.unwrap(), 2);

    // Copias: a que esta na base, e uma que esta em ficheiro (aqui so ha o indice).
    assert_eq!(s.backup_get(&id(0xba), 0).await.unwrap(), Some((2, vec![7; 900])));
    assert_eq!(s.backup_get(&id(0xba), 1).await.unwrap(), Some((2, vec![8; 50])));
    assert!(s.backup_get(&id(0xb2), 0).await.is_err(), "ha indice: nunca se diz que nao ha copia");
}

#[tokio::test]
async fn tudo_passa_para_o_disco_com_os_mesmos_prazos_e_volta_ao_redis() {
    let (pasta, p) = (Pasta::nova("mudanca"), prefixo("ida-e-volta"));
    let mut redis = Antes::novo(REDIS, &p).await;
    redis.povoar().await;
    let antes = redis.tudo().await;

    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    conferir_nomes_e_prazos(&s, &antes).await;
    conferir_conteudo(&s).await;
    // No Redis fica so o que e global, como estava.
    let ficou = redis.tudo().await;
    assert_eq!(ficou.keys().collect::<Vec<_>>(), antes.keys().filter(|n| e_global(n)).collect::<Vec<_>>());
    assert!(ficou.iter().all(|(n, v)| v.0 == antes[n].0));
    // As mensagens novas ficam depois das que vieram.
    let ultima = s.enqueue(Sender::Registered, id(1), b"selo".to_vec(), b"nova".to_vec()).await.unwrap();
    let fila = s.peek_messages(&id(1), 1_000_000).await.unwrap();
    assert_eq!((fila.len(), fila[5].id, &fila[5].ciphertext[..]), (6, ultima, &b"nova"[..]));
    assert_eq!(s.ack_known(&id(1), &[ultima], &mut vec![ultima]).await.unwrap(), [ultima]);
    // Receber renova o prazo da fila, como antes. Volta ao que era, para o resto do teste.
    let ate = agora_ms() + antes[&format!("queue:{}", id(1))].1 * 1000;
    s.sql_de_teste(true, &format!("UPDATE fila SET expira = {ate} WHERE id = X'{}'", id(1))).await.unwrap();
    drop(s);

    // Outro arranque: nada se repete nem muda.
    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    conferir_nomes_e_prazos(&s, &antes).await;
    conferir_conteudo(&s).await;
    assert_eq!(s.pop_one_time_prekey(&id(1)).await.unwrap(), Some(prekey(1)));
    drop(s);

    // Voltar atras: tudo como estava no Redis, menos as one-time prekeys.
    voltar_ao_redis(REDIS, &p, &pasta.dados(), &Chave::nova(CHAVE)).await.unwrap();
    conferir_a_volta(&antes, &redis.tudo().await, 15);
    assert!(pasta.ficheiros().iter().all(|f| f == "trinco" || f.contains(".devolvida-")), "{:?}", pasta.ficheiros());

    // E outra vez para o disco.
    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    assert_eq!(s.count_one_time_prekeys(&id(1)).await.unwrap(), 0);
    s.replace_one_time_prekeys(&id(1), &[prekey(4), prekey(5), prekey(6)]).await.unwrap();
    conferir_conteudo(&s).await;
    drop(s);
    redis.limpar().await;
}

/// O Redis depois de voltar atras contra o que la estava antes de tudo.
fn conferir_a_volta(antes: &BTreeMap<String, common::antes::Chave>, depois: &BTreeMap<String, common::antes::Chave>, folga: i64) {
    let antes: BTreeMap<_, _> = antes.iter().filter(|(n, _)| !n.starts_with("otpk:")).collect();
    assert_eq!(depois.keys().collect::<Vec<_>>(), antes.keys().copied().collect::<Vec<_>>());
    for (nome, (valor, ttl)) in depois {
        let (era, ttl_antes) = antes[nome];
        assert!(mesmo_prazo(nome, *ttl_antes, *ttl, folga), "{nome}: prazo {ttl_antes} e agora {ttl}");
        if nome == "seq" {
            let n = |v: &[Vec<u8>]| String::from_utf8(v[0].clone()).unwrap().parse::<u64>().unwrap();
            assert!(n(valor) >= n(era), "os ids nunca recuam");
        } else if nome.starts_with("queue:") {
            // As mensagens tem ids novos; o resto e igual.
            let sem_id = |v: &[Vec<u8>]| v.iter().map(|e| e[8..].to_vec()).collect::<Vec<_>>();
            assert_eq!(sem_id(valor), sem_id(era), "{nome}");
        } else if nome.starts_with("regem:") {
            // Do ultimo registo fica so o dia.
            let n = |v: &[Vec<u8>]| String::from_utf8(v[0].clone()).unwrap().parse::<i64>().unwrap();
            let dia = DIA * 1000;
            assert_eq!(n(valor), (n(era) + dia - 1) / dia * dia, "{nome}");
        } else {
            assert_eq!(valor, era, "{nome}");
        }
    }
}

#[tokio::test]
async fn sem_nada_no_redis_comeca_vazia_e_os_ids_nao_recuam() {
    let (pasta, p) = (Pasta::nova("vazia"), prefixo("vazia"));
    Antes::novo(REDIS, &p).await;
    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    assert_eq!(s.tamanhos().await.unwrap().contas, 0);
    s.register_bundle(id(1), vec![1]).await.unwrap();
    // Sem o contador no Redis, os ids comecam nas horas de agora: acima de todos os anteriores.
    let n = s.enqueue(Sender::Registered, id(1), vec![], vec![1]).await.unwrap();
    assert!((n as i64 - agora_ms()).abs() < 60_000, "{n}");
    assert_eq!(s.tamanhos().await.unwrap().contas, 1);
}

/// Corre os casos ao mesmo tempo, cada um na sua thread.
fn ao_mesmo_tempo<F: std::future::Future<Output = ()>>(casos: Vec<impl FnOnce() -> F + Send + 'static>) {
    let relogio = || tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let threads: Vec<_> = casos.into_iter().map(|caso| std::thread::spawn(move || relogio().block_on(caso()))).collect();
    let falhas = threads.into_iter().filter_map(|t| t.join().err()).count();
    assert_eq!(falhas, 0, "casos que falharam");
}

/// 700 contas a mais, para o que se apaga do Redis nao ir todo no mesmo pedido.
async fn muitas_contas(redis: &mut Antes) {
    for n in 0..700u32 {
        redis.conta(&format!("{:08x}", n + 0x1000_0000).repeat(8), &n.to_be_bytes(), &[prekey(n)], 30 * DIA).await;
    }
}

async fn conferir_muitas(s: &Store) {
    for n in [0u32, 1, 350, 698, 699] {
        let conta = format!("{:08x}", n + 0x1000_0000).repeat(8);
        assert_eq!(s.get_bundle(&conta).await.unwrap(), Some(n.to_be_bytes().to_vec()));
        assert_eq!(s.count_one_time_prekeys(&conta).await.unwrap(), 1);
    }
    assert_eq!(s.tamanhos().await.unwrap().contas, 705);
}

/// Morto em cada ponto da mudanca, o relay seguinte acaba-a sem perder nem repetir nada.
#[test]
fn a_mudanca_recomeca_de_onde_parou() {
    if !cfg!(debug_assertions) {
        return; // os pontos onde o programa morre so existem nos testes
    }
    let pontos = ["a-ler", "antes-de-valer", "so-contas", "antes-de-apagar", "a-apagar", "antes-de-acabar"];
    let casos = pontos.into_iter().zip(1u8..).map(|(ponto, db)| {
        move || async move {
            let p = Programa::novo(&format!("morre-{ponto}"), db);
            let mut redis = Antes::novo(&p.redis, "default").await;
            redis.povoar().await;
            muitas_contas(&mut redis).await;
            let antes = redis.tudo().await;
            // Duas vezes no mesmo sitio (as contas so tomam o lugar delas uma vez), e depois ate ao fim.
            let vezes = if ["so-contas", "antes-de-apagar"].contains(&ponto) { 1 } else { 2 };
            for _ in 0..vezes {
                let saida = p.correr(&[], Some(ponto));
                assert_eq!(saida.code(), None, "{ponto}: devia ter morrido a meio ({saida}): {}", p.ler_registo());
            }
            if ["a-ler", "antes-de-valer"].contains(&ponto) {
                assert_eq!(redis.tudo().await.len(), antes.len(), "{ponto}: o Redis ainda nao mudou");
                assert!(!p.ficheiro("contas.db").exists());
            }
            p.arrancar().await.matar();
            assert!(redis.tudo().await.keys().all(|n| e_global(n)), "{ponto}: ficaram contas no Redis");
            let s = Store::abrir(&p.redis, "default", cfg(&p.dir())).await.unwrap();
            conferir_nomes_e_prazos_de_muitas(&s, &antes).await;
            conferir_conteudo(&s).await;
            conferir_muitas(&s).await;
            redis.limpar().await;
        }
    });
    ao_mesmo_tempo(casos.collect());
}

/// Como `conferir_nomes_e_prazos`, com folga para o tempo que os arranques demoram.
async fn conferir_nomes_e_prazos_de_muitas(s: &Store, antes: &BTreeMap<String, common::antes::Chave>) {
    let na_base: BTreeMap<String, i64> = na_base(s).await.into_iter().map(|g| (g.nome, g.ttl)).collect();
    for (nome, (_, ttl)) in das_contas(antes) {
        if nome.starts_with("pushowner:") || nome.starts_with("fed:verificar") || nome.starts_with("fed:encaminhar") || nome.starts_with("bksync:") {
            continue;
        }
        if ["seq", "bans", "premiums"].contains(&nome.as_str()) {
            continue;
        }
        let agora = na_base.get(&nome).unwrap_or_else(|| panic!("falta na base: {nome}"));
        assert!(mesmo_prazo(&nome, ttl, *agora, 90), "{nome}: faltavam {ttl} s e agora faltam {agora}");
    }
}

/// Morto a meio de voltar ao Redis: ou se acaba a volta, ou o relay novo continua com a base.
#[test]
fn a_volta_ao_redis_recomeca_de_onde_parou() {
    if !cfg!(debug_assertions) {
        return;
    }
    let casos = [("a-devolver", true), ("devolvida", true), ("a-arrumar", true), ("a-devolver", false)];
    let casos = casos.into_iter().zip(7u8..).map(|((ponto, acabar), db)| {
        move || async move {
            let p = Programa::novo(&format!("volta-{ponto}"), db);
            let mut redis = Antes::novo(&p.redis, "default").await;
            redis.povoar().await;
            muitas_contas(&mut redis).await;
            let antes = redis.tudo().await;
            p.arrancar().await.matar();
            for _ in 0..2 {
                assert_eq!(p.correr(&["voltar-ao-redis"], Some(ponto)).code(), None, "{ponto}: {}", p.ler_registo());
                if ponto != "a-devolver" {
                    break;
                }
            }
            if acabar {
                assert!(p.correr(&["voltar-ao-redis"], None).success(), "{ponto}: {}", p.ler_registo());
                conferir_a_volta(&antes, &redis.tudo().await, 90);
                assert!(!p.ficheiro("contas.db").exists() && !p.ficheiro("filas.db").exists());
            }
            // O relay novo arranca sempre: com a base que tem, ou a trazer tudo outra vez.
            p.arrancar().await.matar();
            assert!(redis.tudo().await.keys().all(|n| e_global(n)), "{ponto}: ficaram contas no Redis");
            let s = Store::abrir(&p.redis, "default", cfg(&p.dir())).await.unwrap();
            assert_eq!(s.tamanhos().await.unwrap().contas, 705);
            let prekeys = s.count_one_time_prekeys(&id(1)).await.unwrap();
            assert_eq!(prekeys, if acabar { 0 } else { 3 }, "{ponto}: as prekeys nunca passam pelo Redis");
            if acabar {
                s.replace_one_time_prekeys(&id(1), &[prekey(4), prekey(5), prekey(6)]).await.unwrap();
            }
            conferir_conteudo(&s).await;
            redis.limpar().await;
        }
    });
    ao_mesmo_tempo(casos.collect());
}

/// Se a versao anterior correu entretanto e ja tem contas no Redis, nada se estraga.
#[tokio::test]
async fn nao_volta_ao_redis_por_cima_de_contas_que_la_estejam() {
    let (pasta, p) = (Pasta::nova("por-cima"), prefixo("por-cima"));
    let mut redis = Antes::novo(REDIS, &p).await;
    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    s.register_bundle(id(1), vec![1]).await.unwrap();
    drop(s);
    redis.conta(&id(2), b"da versao anterior", &[], DIA).await;
    let e = voltar_ao_redis(REDIS, &p, &pasta.dados(), &Chave::nova(CHAVE)).await.unwrap_err();
    assert!(e.contains("ja tem 1 contas"), "{e}");
    assert_eq!(redis.tudo().await.len(), 1);
    // O relay novo tambem nao lhes toca, e continua com as dele.
    let s = Store::abrir(REDIS, &p, cfg(&pasta.dados())).await.unwrap();
    assert!(s.is_registered(&id(1)).await.unwrap() && !s.is_registered(&id(2)).await.unwrap());
    assert_eq!(redis.tudo().await.len(), 1);
    redis.limpar().await;
}
