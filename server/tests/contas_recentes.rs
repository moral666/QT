//! Limites das contas com menos de 7 dias: mensagens a espera e anexos. Quem acabou de instalar a app
//! usa-a a vontade, e ha sempre espaco para as outras contas. Precisa de um Redis em 127.0.0.1:6379.

mod common;
use common::guardado::expirar;
use common::processo::{Pasta, CHAVE};
use common::*;

use qt_core::primitives::SigningKeyPair;
use qt_server::blobs::{BlobError, Remetente};
use qt_server::client::{RelayClient, RelayConfig};
use qt_server::protocol::*;
use qt_server::store::{NewAccount, Sender, StoreError, AGE_MARK_SECONDS, MAX_QUEUED_BYTES_NEW_ACCOUNT, MAX_QUEUED_BYTES_PER_USER};
use qt_server::{BaseConfig, BlobConfig, Chave, ServerConfig, Store};
use std::sync::atomic::{AtomicU64, Ordering};

const REDIS: &str = "redis://127.0.0.1:6379";
const MB: u64 = 1024 * 1024;
const DIA_MS: i64 = 86_400_000;
const TAMANHO: usize = 13_000;

fn novo_id() -> String {
    static N: AtomicU64 = AtomicU64::new(1);
    format!("{:032x}{:032x}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
}

// ------------------------------------------------------------ mensagens a espera

async fn filas(nome: &str, pasta: &Pasta, max: u64) -> Store {
    let mut c = BaseConfig::new(pasta.dados(), Chave::nova(CHAVE));
    c.min_livre_bytes = 0;
    c.max_filas_bytes = max;
    Store::abrir(REDIS, &format!("recentes-{nome}-{}", std::process::id()), c).await.unwrap()
}

/// `dias`: ha quantos foi criada (`None`: sem data guardada).
async fn conta(s: &Store, dias: Option<i64>) -> String {
    let id = novo_id();
    let nova = if dias.is_some() { NewAccount::Created } else { NewAccount::No };
    s.register_full(&id, vec![1], None, nova).await.unwrap();
    if let Some(d) = dias {
        let sql = format!("UPDATE conta SET idade = idade - {d} * {DIA_MS}, idade_ate = idade_ate - {d} * {DIA_MS} WHERE id = X'{id}' RETURNING 1");
        assert_eq!(s.sql_de_teste(false, &sql).await.unwrap().len(), 1);
    }
    id
}

/// `do_par`: vinda do outro relay. `jovem`: de quem tem menos de 7 dias.
async fn enviar(s: &Store, para: &str, do_par: bool, jovem: bool) -> bool {
    let r = match do_par {
        true => s.enqueue_from_peer(para.to_string(), vec![], vec![7; TAMANHO], jovem).await,
        false => s.enqueue_seats(Sender::Registered, para, &[], &[7; TAMANHO], jovem).await,
    };
    match r {
        Ok(_) => true,
        Err(StoreError::QueueFull) => false,
        Err(e) => panic!("{e:?}"),
    }
}

/// Envia ate a fila recusar. Devolve quantas mensagens entraram.
async fn encher(s: &Store, para: &str, do_par: bool) -> i64 {
    encher_como(s, para, do_par, false).await
}

async fn encher_como(s: &Store, para: &str, do_par: bool, jovem: bool) -> i64 {
    let mut n = 0;
    while enviar(s, para, do_par, jovem).await {
        n += 1;
    }
    n
}

/// Quantas mensagens cabem em `bytes`.
fn cabem(bytes: i64) -> i64 {
    bytes / (TAMANHO as i64 + 12)
}

async fn confirmar_pagina(s: &Store, conta: &str) -> usize {
    let ids: Vec<u64> = s.peek_messages(conta, 60_000).await.unwrap().iter().map(|m| m.id).collect();
    s.ack_messages(conta, &ids).await.unwrap()
}

#[tokio::test]
async fn com_folga_uma_conta_nova_recebe_como_as_outras() {
    let pasta = Pasta::nova("recentes-folga");
    // 25 % sao 4 MB.
    let s = filas("folga", &pasta, 16 * MB).await;
    let nova = conta(&s, Some(0)).await;
    assert_eq!(encher(&s, &nova, false).await, cabem(MAX_QUEUED_BYTES_PER_USER));
}

#[tokio::test]
async fn sem_folga_so_as_contas_com_menos_de_7_dias_tem_a_fila_mais_pequena() {
    let pasta = Pasta::nova("recentes-aperto");
    let s = filas("aperto", &pasta, 32 * MB).await;
    // Uma conta nova que ja tinha mais do que o limite, de quando havia folga.
    let cheia = conta(&s, Some(1)).await;
    for _ in 0..40 {
        assert!(enviar(&s, &cheia, false, false).await);
    }
    for _ in 0..4 {
        encher(&s, &conta(&s, None).await, false).await;
    }
    for do_par in [false, true] {
        for dias in [0, 6] {
            let nova = conta(&s, Some(dias)).await;
            assert_eq!(encher(&s, &nova, do_par).await, cabem(MAX_QUEUED_BYTES_NEW_ACCOUNT), "{dias} dias, do outro relay: {do_par}");
            // Quem confirma volta a receber.
            let sairam = confirmar_pagina(&s, &nova).await;
            assert!(sairam > 0);
            assert_eq!(encher(&s, &nova, do_par).await, sairam as i64);
        }
        // Com mais de 7 dias, e sem data guardada (as antigas).
        for dias in [Some(8), None] {
            let c = conta(&s, dias).await;
            assert_eq!(encher(&s, &c, do_par).await, cabem(MAX_QUEUED_BYTES_PER_USER), "{dias:?} dias, do outro relay: {do_par}");
        }
    }
    // Nada se apagou da que ja passava do limite: so volta a receber quando baixar.
    let mut faltam = 40;
    while faltam >= cabem(MAX_QUEUED_BYTES_NEW_ACCOUNT) {
        assert!(!enviar(&s, &cheia, false, false).await, "{faltam}");
        let sairam = confirmar_pagina(&s, &cheia).await as i64;
        assert!(sairam > 0);
        faltam -= sairam;
    }
    assert_eq!(encher(&s, &cheia, false).await, cabem(MAX_QUEUED_BYTES_NEW_ACCOUNT) - faltam);
}

/// Os 200 KB sao para todos, mas quem envia com menos de 7 dias so usa 160.
#[tokio::test]
async fn sem_folga_fica_sempre_lugar_para_quem_envia_ha_mais_de_7_dias() {
    let pasta = Pasta::nova("recentes-lugar");
    let s = filas("lugar", &pasta, 32 * MB).await;
    for _ in 0..5 {
        encher(&s, &conta(&s, None).await, false).await;
    }
    let (para_jovens, para_todos) = (cabem(160 * 1024), cabem(200 * 1024));
    for do_par in [false, true] {
        let nova = conta(&s, Some(0)).await;
        assert_eq!(encher_como(&s, &nova, do_par, true).await, para_jovens, "do outro relay: {do_par}");
        assert_eq!(encher_como(&s, &nova, do_par, false).await, para_todos - para_jovens, "do outro relay: {do_par}");
        // Confirmar uma pagina nao chega para voltar a haver lugar para os dois.
        let sairam = confirmar_pagina(&s, &nova).await as i64;
        assert_eq!(encher_como(&s, &nova, do_par, true).await, (para_jovens - para_todos + sairam).max(0));
        // Com 7 dias ou mais, a parte de quem envia ha pouco tempo e a de sempre.
        let antiga = conta(&s, Some(8)).await;
        assert_eq!(encher_como(&s, &antiga, do_par, true).await, cabem(MAX_QUEUED_BYTES_PER_USER * 80 / 100));
    }
}

#[tokio::test]
async fn sem_limite_total_as_contas_novas_tambem_nao_tem_outro() {
    let pasta = Pasta::nova("recentes-sem-total");
    let s = filas("sem-total", &pasta, 0).await;
    for _ in 0..2 {
        assert_eq!(encher(&s, &conta(&s, Some(0)).await, false).await, cabem(MAX_QUEUED_BYTES_PER_USER));
    }
}

/// Conta recuperada: a copia dela esta neste relay, e o registo nao lhe da data de criacao.
#[tokio::test]
async fn uma_conta_recuperada_nao_conta_como_nova() {
    let relay = TestRelay::start(ServerConfig { require_pow: false, ..fast_cfg() }).await;
    let s = Store::with_prefix(REDIS, &relay.prefix).unwrap();
    for (recuperada, criada) in [(true, 0), (false, 1)] {
        let chaves = SigningKeyPair::generate();
        let id = user_id_from_signing_public(&chaves.verifying_key.to_bytes());
        if recuperada {
            let mut com_copias = Store::with_prefix(REDIS, &relay.prefix).unwrap();
            enable_test_backups(&mut com_copias, &relay.prefix);
            com_copias.backup_put(&id, &novo_id(), "0123456789abcdef", 0, 1, vec![5; 10]).await.unwrap();
        }
        let mut c = ligar(&relay, &chaves).await;
        let registo = ClientMessage::RegisterPreKeyBundle {
            user_id: id.clone(),
            bundle_bytes: valid_bundle(&chaves, 1),
            pow: None,
            pow_light: None,
            pow_max: None,
            one_time_pre_keys: None,
        };
        assert!(matches!(c.request(registo).await.unwrap(), ServerMessage::Ack));
        let linhas = s.sql_de_teste(false, &format!("SELECT 1 FROM conta WHERE id = X'{id}' AND idade IS NOT NULL")).await.unwrap();
        assert_eq!(linhas.len(), criada, "recuperada: {recuperada}");
    }
}

// ------------------------------------------------------------ anexos

async fn ligar(relay: &TestRelay, s: &SigningKeyPair) -> RelayClient {
    let n = qt_transport::generate_static_keypair().unwrap();
    RelayClient::connect(&relay.url, n.private, s.to_bytes(), RelayConfig { max_retries: 0, ..RelayConfig::default() }).await.unwrap()
}

fn anexos(nome: &str) -> (Pasta, BlobConfig) {
    let pasta = Pasta::nova(nome);
    let mut c = BlobConfig::new(pasta.0.join("anexos"));
    c.min_free_bytes = 0;
    (pasta, c)
}

/// Uma ligacao de uma conta criada ha tantas horas.
async fn ligar_com_idade(relay: &TestRelay, horas: i64) -> RelayClient {
    let chaves = SigningKeyPair::generate();
    let id = user_id_from_signing_public(&chaves.verifying_key.to_bytes());
    let s = Store::with_prefix(REDIS, &relay.prefix).unwrap();
    s.register_full(&id, valid_bundle(&chaves, 1), None, NewAccount::Created).await.unwrap();
    expirar(format!("{}:idade:{id}", relay.prefix), AGE_MARK_SECONDS - horas * 3600).await;
    ligar(relay, &chaves).await
}

async fn criar(c: &mut RelayClient, size: u64) -> Result<(), String> {
    match c.request(ClientMessage::BlobCreate { size }).await.unwrap() {
        ServerMessage::BlobCreated { .. } => Ok(()),
        ServerMessage::Error { reason } => Err(reason),
        r => panic!("{r:?}"),
    }
}

#[tokio::test]
async fn anexos_por_dia_e_por_hora_conforme_a_idade() {
    longe_da_meia_noite().await;
    let (_pasta, mut c) = anexos("recentes-anexos");
    c.max_user_bytes_per_day = 100 * MB;
    let relay = TestRelay::start_with_blobs(ServerConfig { free_blobs_per_hour: 5, blobs_per_hour: 8, ..fast_cfg() }, c).await;
    // Um pouco antes e um pouco depois de cada mudanca de degrau.
    for (horas, por_dia, por_hora) in [(1, 20, 5), (23, 20, 5), (25, 20, 5), (72, 20, 5), (167, 20, 5), (169, 100, 8)] {
        let mut c = ligar_com_idade(&relay, horas).await;
        let grande = criar(&mut c, 25 * MB).await;
        if por_dia == 100 {
            grande.unwrap();
            for _ in 0..3 {
                criar(&mut c, 25 * MB).await.unwrap();
            }
        } else {
            assert_eq!(grande.unwrap_err(), BlobError::Quota.to_string(), "{horas} h");
            criar(&mut c, 12 * MB).await.unwrap();
            criar(&mut c, 8 * MB).await.unwrap();
        }
        assert_eq!(criar(&mut c, 1).await.unwrap_err(), BlobError::Quota.to_string(), "{horas} h");
        // A conta por hora, com outra conta da mesma idade.
        let mut c = ligar_com_idade(&relay, horas).await;
        for n in 0..por_hora {
            assert_eq!(criar(&mut c, 1).await, Ok(()), "{horas} h, {n}");
        }
        assert_eq!(criar(&mut c, 1).await.unwrap_err(), RATE_LIMITED, "{horas} h");
    }
}

/// Os anexos de contas que nao chegam ao limite do dia.
async fn criar_como(s: &Store, size: u64, quem: Remetente) -> Option<String> {
    match s.blob_create_as(&novo_id(), size, quem).await {
        Ok((id, _)) => Some(id),
        Err(BlobError::NoSpace) => None,
        Err(e) => panic!("{e:?}"),
    }
}

#[tokio::test]
async fn as_contas_com_menos_de_7_dias_deixam_sempre_espaco_as_outras() {
    use Remetente::*;
    let (_pasta, mut c) = anexos("recentes-espaco");
    c.max_total_bytes = 10_000;
    let prefixo = format!("recentes-espaco-{}", std::process::id());
    let abrir = || {
        let mut s = Store::with_prefix(REDIS, &prefixo).unwrap();
        s.enable_blobs(c.clone()).unwrap();
        s
    };
    let mut s = abrir();
    // Primeiro dia: 25 % do espaco.
    let dia = criar_como(&s, 2_500, PrimeiroDia).await.unwrap();
    assert!(criar_como(&s, 1, PrimeiroDia).await.is_none());
    // Primeira semana: ate 75 %, a contar com o que o primeiro dia ocupa.
    assert!(criar_como(&s, 5_001, PrimeiraSemana).await.is_none());
    let semana = criar_como(&s, 5_000, PrimeiraSemana).await.unwrap();
    // O mesmo depois de reiniciar: as somas refazem-se com o que esta guardado.
    for reiniciado in [false, true] {
        if reiniciado {
            drop(s);
            s = abrir();
            assert_eq!(s.sweep_blobs().await.unwrap(), (0, 7_500));
        }
        for quem in [PrimeiroDia, PrimeiraSemana, SemPremium] {
            assert!(criar_como(&s, 1, quem).await.is_none(), "{quem:?}, reiniciado: {reiniciado}");
        }
        assert!(criar_como(&s, 2_501, Normal).await.is_none());
        let outra = criar_como(&s, 2_500, Normal).await.unwrap();
        s.blob_delete(&outra).await.unwrap();
    }
    // O espaco volta a soma certa.
    s.blob_delete(&dia).await.unwrap();
    assert!(criar_como(&s, 2_501, PrimeiraSemana).await.is_none());
    let mais = criar_como(&s, 2_500, PrimeiraSemana).await.unwrap();
    // Com os 75 % ocupados, tambem o primeiro dia espera; sem premium fica como sempre foi.
    assert!(criar_como(&s, 1, PrimeiroDia).await.is_none());
    let gratis = criar_como(&s, 2_500, SemPremium).await.unwrap();
    for id in [&semana, &mais, &gratis] {
        s.blob_delete(id).await.unwrap();
    }
    assert_eq!(s.blobs_reserved(), 0);
    criar_como(&s, 7_500, PrimeiraSemana).await.unwrap();
}
