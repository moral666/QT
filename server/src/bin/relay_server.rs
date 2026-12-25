//! Binario standalone do servidor/relay. Uso:
//!   REDIS_URL=redis://127.0.0.1:6379 RELAY_DB_KEY_FILE=contas-chave cargo run --bin relay_server
//!
//! Com o relay parado, os comandos (em producao: `deploy/aws/base.sh`):
//!   relay_server voltar-ao-redis   devolve as contas e as filas ao Redis, para a versao anterior
//!   relay_server repor-copia       troca o contas.db pela copia diaria
//!
//! TLS: o relay escuta em TCP simples e, POR OMISSAO, so em 127.0.0.1. Os
//! clientes ligam por `wss://` a um proxy inverso que termina o TLS e
//! encaminha para aqui (ver docs/deploy-wss.md). So uses RELAY_BIND_ADDR=0.0.0.0:...
//! em redes de teste fechadas.
//!
//! As contas e as mensagens a espera ficam no disco, em SQLCipher (`RELAY_DB_DIR`, por omissao
//! `dados/` ao lado da chave Noise), com a chave de `RELAY_DB_KEY_FILE` ou a que o systemd entrega
//! (LoadCredential). Requer tambem um Redis a correr (ver README.md) para o que e global ou curto.
//!
//! A chave estatica Noise do servidor e agora PERSISTIDA num ficheiro
//! local (`NOISE_KEY_PATH`, por omissao `relay_noise_key.bin`) - gerada
//! uma unica vez no primeiro arranque, e reutilizada em arranques
//! seguintes, para que os clientes possam confiar na mesma identidade de
//! transporte do servidor entre reinicios ("pinning" - ver
//! transport/src/noise_session.rs, remote_static_public_key).
//!
//! AVISO DE SEGURANCA: o ficheiro guarda a chave privada em texto simples
//! no disco (apenas com permissoes 0600 no Unix). Isto e aceitavel para
//! um servidor operado por uma organizacao com acesso fisico controlado
//! ao disco, mas nao e o nivel de protecao usado para chaves de
//! utilizador final (essas usam SQLCipher - ver storage/).

use qt_server::{BaseConfig, Chave, Store};
use qt_transport::{generate_static_keypair, static_keypair_from_private_bytes, NoiseStaticKeyPair};
use std::sync::Arc;
use tokio::net::TcpListener;

/// Erro fatal de arranque: mensagem curta e saida != 0 (sem panic/backtrace).
fn fatal(msg: &str) -> ! {
    eprintln!("erro fatal: {msg}");
    std::process::exit(1);
}

/// Escreve o ficheiro com permissoes 0600 DESDE A CRIACAO (sem janela em que
/// a chave privada fica legivel por outros utilizadores).
fn write_private_file(path: &str, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)?.write_all(data)
}

fn load_or_generate_static_keys(path: &str) -> NoiseStaticKeyPair {
    match std::fs::read(path) {
        Ok(private_bytes) => {
            println!("Chave estatica Noise carregada de {path}");
            static_keypair_from_private_bytes(&private_bytes)
                .unwrap_or_else(|_| fatal("ficheiro de chave Noise existente esta corrompido"))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("Nenhuma chave estatica em {path} - a gerar uma nova (primeiro arranque)...");
            let keys = generate_static_keypair().unwrap_or_else(|_| fatal("falha ao gerar chaves Noise"));
            write_private_file(path, &keys.private)
                .unwrap_or_else(|_| fatal("falha ao guardar a chave Noise (permissoes/disco)"));
            keys
        }
        Err(_) => fatal("nao foi possivel ler o ficheiro da chave Noise"),
    }
}

/// Host de um URL `esquema://[user[:pass]@]host[:porta][/...]`, sem
/// parentesis retos no caso IPv6. `None` para URLs sem autoridade.
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let authority = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let host = if let Some(v6) = authority.strip_prefix('[') {
        v6.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

fn is_loopback_host(host: &str) -> bool {
    host == "localhost" || host.parse::<std::net::IpAddr>().map(|ip| ip.is_loopback()).unwrap_or(false)
}

fn env_flag(name: &str) -> bool {
    matches!(std::env::var(name).as_deref(), Ok("1") | Ok("true") | Ok("yes"))
}

/// Isolamento de rede: por omissao o relay SO aceita um Redis local
/// (loopback ou socket Unix). Um Redis remoto (ex.: ElastiCache numa VPC
/// privada) exige opt-in explicito QT_ALLOW_REMOTE_REDIS=1 E TLS (`rediss://`).
fn enforce_redis_url_policy(redis_url: &str) {
    let lower = redis_url.to_ascii_lowercase();
    if lower.starts_with("unix://") || lower.starts_with("redis+unix://") {
        return;
    }
    let Some(host) = url_host(redis_url) else { fatal("REDIS_URL invalido") };
    if is_loopback_host(&host) {
        return;
    }
    if !env_flag("QT_ALLOW_REMOTE_REDIS") {
        fatal("REDIS_URL aponta para um host nao-loopback; o Redis deve escutar so em 127.0.0.1 (ou define QT_ALLOW_REMOTE_REDIS=1 com rediss://)");
    }
    if !lower.starts_with("rediss://") {
        fatal("Redis remoto exige TLS (rediss://)");
    }
}

/// O relay fala TCP simples (sem TLS): so pode escutar em loopback, atras
/// do proxy inverso que termina o TLS. Abrir noutra interface exige
/// QT_ALLOW_PUBLIC_BIND=1 (apenas redes de teste fechadas).
fn enforce_bind_policy(bind_addr: &str) {
    enforce_bind_policy_for("RELAY_BIND_ADDR", bind_addr);
}

fn enforce_bind_policy_for(var: &str, bind_addr: &str) {
    let addr: std::net::SocketAddr = bind_addr
        .parse()
        .unwrap_or_else(|_| fatal(&format!("{var} invalido (esperado IP:porta, ex.: 127.0.0.1:9443)")));
    if !addr.ip().is_loopback() && !env_flag("QT_ALLOW_PUBLIC_BIND") {
        fatal(&format!("{var} nao e loopback: o relay nao tem TLS proprio e tem de ficar atras do proxy (ou QT_ALLOW_PUBLIC_BIND=1 em testes)"));
    }
}

/// Remove credenciais de um URL do Redis antes de o mostrar (redis://user:pass@host).
fn redact_url(url: &str) -> String {
    match (url.find("://"), url.rfind('@')) {
        (Some(i), Some(at)) if at > i => format!("{}://***@{}", &url[..i], &url[at + 1..]),
        _ => url.to_string(),
    }
}

/// Escreve o JSON de estado (tempo medio de entrega); uma falha so fica no registo.
fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn write_status(
    path: &str,
    summary: &qt_server::latency::Summary,
    last: Option<qt_server::latency::LastReading>,
    ida: &qt_server::latency::Summary,
    last_ida: Option<qt_server::latency::LastReading>,
) {
    let json = qt_server::latency::to_json(summary, unix_now(), last, ida, last_ida);
    if qt_server::latency::write_status_file(path, &json).is_err() {
        eprintln!("estado: nao foi possivel escrever RELAY_STATUS_FILE");
    }
}

/// Conta do operador (denuncias e banimentos): a chave publica Ed25519, em hex, no ficheiro
/// `RELAY_OPERATOR_FILE` (por omissao `/etc/qt/operator.pub`, fora do git). Sem ficheiro, os
/// pedidos de operador ficam desligados; as denuncias das apps continuam a ser guardadas.
fn load_operator() -> Option<String> {
    let path = std::env::var("RELAY_OPERATOR_FILE").unwrap_or_else(|_| "/etc/qt/operator.pub".to_string());
    let text = std::fs::read_to_string(&path).ok()?;
    let id = text.trim().to_ascii_lowercase();
    if qt_server::protocol::is_valid_user_id(&id) {
        println!("Operador: denuncias e banimentos ligados ({}...)", &id[..8]);
        Some(id)
    } else {
        eprintln!("Operador: {path} invalido (esperava 64 caracteres hex); pedidos de operador desligados");
        None
    }
}

#[tokio::main]
async fn main() {
    let bind_addr = std::env::var("RELAY_BIND_ADDR").unwrap_or_else(|_| "127.0.0.1:9443".to_string());
    let redis_url = std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".to_string());
    let noise_key_path = std::env::var("NOISE_KEY_PATH").unwrap_or_else(|_| "relay_noise_key.bin".to_string());

    enforce_bind_policy(&bind_addr);
    enforce_redis_url_policy(&redis_url);
    let base = configurar_base(&noise_key_path);
    if let Some(comando) = std::env::args().nth(1) {
        return correr_comando(&comando, &redis_url, base).await;
    }

    let static_keys = load_or_generate_static_keys(&noise_key_path);

    println!("Servidor/relay a arrancar em {bind_addr}");
    println!("A usar Redis em: {}", redact_url(&redis_url));
    println!(
        "Chave publica estatica Noise (partilha isto com clientes para pinning): {}",
        hex_encode(&static_keys.public)
    );

    // Outro relay ainda a correr (a versao anterior): sai antes de mexer nas contas.
    drop(abrir_porta(&bind_addr).await);
    let (dir, max_filas_mb, min_livre_mb) = (base.dir.clone(), base.max_filas_bytes / MB, base.min_livre_bytes / MB);
    let mut store = Store::abrir(&redis_url, "default", base).await.unwrap_or_else(|e| fatal(&e));
    println!("Contas e filas em {} (filas ate {max_filas_mb} MB; contas novas so com {min_livre_mb} MB livres no disco)", dir.display());
    configure_blobs(&mut store, &noise_key_path);
    configure_backups(&mut store, &noise_key_path);
    // Notificacoes com a app fechada (FCM). Sem QT_FCM_CREDENTIALS ficam desligadas.
    match qt_server::push::init_from_env() {
        Ok(true) => println!("Notificacoes (FCM): ativas"),
        Ok(false) => println!("Notificacoes (FCM): desligadas (falta QT_FCM_CREDENTIALS)"),
        Err(e) => fatal(&format!("notificacoes: {e}")),
    }
    // Notificacoes do iPhone (Apple, sem Firebase). Sem QT_APNS_CREDENTIALS ficam desligadas.
    match qt_server::apns::init_from_env() {
        Ok(true) => println!("Notificacoes do iPhone (APNs): ativas"),
        Ok(false) => println!("Notificacoes do iPhone (APNs): desligadas (falta QT_APNS_CREDENTIALS)"),
        Err(e) => fatal(&format!("notificacoes do iPhone: {e}")),
    }
    let store = Arc::new(store);
    qt_server::manutencao::arrancar(store.clone());
    if store.backups_on_disk() {
        // Copias de recuperacao expiradas: ao arrancar e de hora a hora.
        let s = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(3600));
            loop {
                tick.tick().await;
                match s.sweep_backups().await {
                    Ok(removed) if removed > 0 => println!("copias de recuperacao: {removed} expiradas apagadas"),
                    Ok(_) => {}
                    Err(_) => eprintln!("copias de recuperacao: falha na limpeza (disco)"),
                }
            }
        });
    }
    if store.blobs_enabled() {
        // Limpeza dos anexos: ao arrancar e de 10 em 10 minutos (expirados e orfaos).
        let s = store.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(600));
            loop {
                tick.tick().await;
                match s.sweep_blobs().await {
                    Ok((removed, used)) if removed > 0 => {
                        println!("anexos: {removed} expirados apagados, {} MB reservados", used / 1_048_576)
                    }
                    Ok(_) => {}
                    Err(_) => eprintln!("anexos: falha na limpeza (Redis/disco)"),
                }
            }
        });
    }
    // Estado do Redis, dos anexos e da base de 10 em 10 s: guia os limites e entra na linha
    // `stats 60s`.
    // Sem `INFO` no ACL, a percentagem fica a 0 e os limites que dependem dela nao atuam.
    let s = store.clone();
    tokio::spawn(async move {
        use std::sync::atomic::Ordering::Relaxed;
        let stats = &qt_server::stats::STATS;
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(10));
        let mut sem_espaco = false;
        loop {
            tick.tick().await;
            if s.sem_espaco_para_contas() != sem_espaco {
                sem_espaco = !sem_espaco;
                match sem_espaco {
                    true => eprintln!("AVISO: pouco espaco no disco (RELAY_DB_MIN_FREE_MB): este relay nao aceita contas novas"),
                    false => println!("Ha outra vez espaco no disco: este relay aceita contas novas"),
                }
            }
            if let Ok(t) = s.tamanhos().await {
                stats.accounts.store(t.contas, Relaxed);
                stats.accounts_db_mb.store(t.contas_db.div_ceil(MB), Relaxed);
                stats.queues_db_mb.store(t.filas_db.div_ceil(MB), Relaxed);
                stats.disk_free_mb.store(t.livre / MB, Relaxed);
            }
            let pct = qt_server::limits::redis_pct_lido(s.redis_memory_pct().await.ok());
            stats.redis_mem_pct.store(pct, Relaxed);
            stats.blobs_reserved_mb.store(s.blobs_reserved() / 1_048_576, Relaxed);
            if let Ok(n) = s.reports_stored().await {
                stats.reports_stored.store(n, Relaxed);
            }
        }
    });
    let listener = abrir_porta(&bind_addr).await;

    // Estatisticas anonimas (so contagens), uma linha por minuto. No mesmo ciclo,
    // a media do tempo de entrega (latency.rs) e, se RELAY_STATUS_FILE estiver
    // definido, o JSON de estado que o HAProxy publica em /estado.json.
    let status_file = std::env::var("RELAY_STATUS_FILE").ok().filter(|p| !p.is_empty());
    // Ultima media conhecida: recuperada do ficheiro de estado, para nao se perder ao reiniciar.
    let previous = status_file.as_deref().and_then(|p| std::fs::read_to_string(p).ok());
    let mut last = previous.as_deref().and_then(qt_server::latency::parse_last);
    let mut last_ida = previous.as_deref().and_then(qt_server::latency::parse_last_ida);
    if let Some(path) = &status_file {
        let empty = qt_server::latency::Summary::default();
        write_status(path, &empty, last, &empty, last_ida);
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        tick.tick().await;
        loop {
            tick.tick().await;
            let (summary, ida) = qt_server::latency::roll_minute();
            if let Some(mut line) = qt_server::stats::take_line(&qt_server::stats::STATS) {
                if let (Some(avg), Some(med), Some(p95)) = (ida.avg_ms, ida.median_ms, ida.p95_ms) {
                    line.push_str(&format!(" ida_media_ms={avg} ida_mediana_ms={med} ida_p95_ms={p95} ({} amostras)", ida.messages));
                }
                if let (Some(avg), Some(med), Some(p95)) = (summary.avg_ms, summary.median_ms, summary.p95_ms) {
                    line.push_str(&format!(" entrega_media_ms={avg} entrega_mediana_ms={med} entrega_p95_ms={p95} ({} mensagens)", summary.messages));
                }
                println!("{line} (ultimos {} min)", summary.minutes);
            }
            if let Some(ms) = summary.avg_ms {
                last = Some(qt_server::latency::LastReading { avg_ms: ms, median_ms: summary.median_ms, at_unix: unix_now() });
            }
            if let Some(ms) = ida.avg_ms {
                last_ida = Some(qt_server::latency::LastReading { avg_ms: ms, median_ms: ida.median_ms, at_unix: unix_now() });
            }
            if let Some(path) = &status_file {
                write_status(path, &summary, last, &ida, last_ida);
            }
        }
    });

    // Limite de ligacoes simultaneas: protege a memoria e os descritores de
    // ficheiro (um cliente mal comportado nao derruba o relay para todos).
    let max_conns: usize = std::env::var("RELAY_MAX_CONNECTIONS").ok().and_then(|v| v.parse().ok()).unwrap_or(4096);
    let slots = Arc::new(tokio::sync::Semaphore::new(max_conns));
    // Limites contra abusos (limits.rs): ligacoes por autenticar e por conta.
    let defaults = qt_server::ServerConfig::default();
    let operator = load_operator();
    let cfg = Arc::new(qt_server::ServerConfig {
        max_unauthenticated: std::env::var("RELAY_MAX_UNAUTHENTICATED")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(defaults.max_unauthenticated),
        max_connections_per_user: std::env::var("RELAY_MAX_CONNECTIONS_PER_USER")
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(defaults.max_connections_per_user),
        operator: operator.clone(),
        federacao: arrancar_federacao(&store, operator, &static_keys.private).await,
        // RELAY_NOVAS_CONTAS=0: relay cheio, as apps novas vao para o relay seguinte da lista.
        novas_contas: !matches!(std::env::var("RELAY_NOVAS_CONTAS").as_deref(), Ok("0") | Ok("false") | Ok("no")),
        // RELAY_NEW_ACCOUNTS_PER_MIN=0: sem teto de contas novas (medicoes).
        new_accounts: {
            let per_minute = env_u64("RELAY_NEW_ACCOUNTS_PER_MIN", defaults.new_accounts.per_minute as u64) as u32;
            let burst = env_u64("RELAY_NEW_ACCOUNTS_BURST", defaults.new_accounts.burst as u64) as u32;
            qt_server::limits::Rate { burst: if per_minute == 0 { 0 } else { burst }, per_minute }
        },
        max_unregistered: env_u64("RELAY_MAX_UNREGISTERED", defaults.max_unregistered as u64) as usize,
        send_rate_new: {
            let n = env_u64("RELAY_SEND_PER_MIN_NEW", defaults.send_rate_new.per_minute as u64) as u32;
            qt_server::limits::Rate { burst: n, per_minute: n }
        },
        send_bytes: qt_server::limits::DailyRate { per_day: env_u64("RELAY_SEND_DAILY_MB", 20) * 1_048_576 },
        send_bytes_new: qt_server::limits::DailyRate { per_day: env_u64("RELAY_SEND_DAILY_MB_NEW", 5) * 1_048_576 },
        egress_per_sec: env_u64("RELAY_EGRESS_MB_PER_SEC", defaults.egress_per_sec / 1_048_576) * 1_048_576,
        ..defaults
    });
    if !cfg.novas_contas {
        println!("Contas novas: fechadas (RELAY_NOVAS_CONTAS=0); as que ja existem continuam");
    }
    println!(
        "Limites: {max_conns} ligacoes, {} por autenticar, {} por conta",
        cfg.max_unauthenticated, cfg.max_connections_per_user
    );

    // LOGS: so informacao operacional. NUNCA enderecos IP/identificadores de
    // utilizadores, conteudo, chaves ou tokens.
    loop {
        let (tcp_stream, _peer) = match listener.accept().await {
            Ok(x) => x,
            Err(_) => {
                eprintln!("falha ao aceitar ligacao");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                continue;
            }
        };

        let Ok(permit) = slots.clone().try_acquire_owned() else {
            // Cheio: fecha logo (o cliente volta a tentar com backoff). A vaga seguinte sai de
            // uma ligacao sem conta, a mais antiga.
            qt_server::stats::inc(&qt_server::stats::STATS.rejected_busy);
            if qt_server::limits::UnregisteredSlot::close_oldest() {
                qt_server::stats::inc(&qt_server::stats::STATS.unregistered_closed);
            }
            drop(tcp_stream);
            continue;
        };
        qt_server::stats::inc(&qt_server::stats::STATS.connections);

        let store = store.clone();
        let static_private = static_keys.private.clone();
        let cfg = cfg.clone();

        tokio::spawn(async move {
            let stats = &qt_server::stats::STATS;
            stats.active.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            // O erro e descartado de proposito: nao e registado para nao
            // criar um log de metadados por ligacao.
            let _ = qt_server::handle_connection_with(tcp_stream, store, static_private, &cfg).await;
            stats.active.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
            drop(permit);
        });
    }
}

async fn abrir_porta(bind_addr: &str) -> TcpListener {
    TcpListener::bind(bind_addr)
        .await
        .unwrap_or_else(|_| fatal("nao foi possivel abrir o socket TCP (porta ocupada/permissoes?)"))
}

/// Contas e filas no disco (`base.rs`): a pasta, a chave e os limites.
fn configurar_base(noise_key_path: &str) -> BaseConfig {
    // Em producao o systemd entrega /etc/qt/contas-chave (LoadCredential) so a este processo.
    let caminho = match (std::env::var("RELAY_DB_KEY_FILE"), std::env::var("CREDENTIALS_DIRECTORY")) {
        (Ok(f), _) => std::path::PathBuf::from(f),
        (_, Ok(d)) => std::path::Path::new(&d).join("contas-chave"),
        _ => fatal("falta a chave das contas: 32 bytes num ficheiro, indicado em RELAY_DB_KEY_FILE (em producao, o setup-ec2.sh cria /etc/qt/contas-chave)"),
    };
    let chave = Chave::ler(&caminho).unwrap_or_else(|e| fatal(&format!("chave das contas (/etc/qt/contas-chave): {e}")));
    let mut cfg = BaseConfig::new(data_dir("RELAY_DB_DIR", "dados", noise_key_path), chave);
    cfg.max_filas_bytes = env_u64("RELAY_QUEUE_MAX_TOTAL_MB", cfg.max_filas_bytes / MB) * MB;
    cfg.min_livre_bytes = env_u64("RELAY_DB_MIN_FREE_MB", cfg.min_livre_bytes / MB) * MB;
    cfg.espera_do_grupo = std::time::Duration::from_millis(env_u64("RELAY_DB_GROUP_MS", cfg.espera_do_grupo.as_millis() as u64).min(100));
    cfg.direta = std::time::Duration::from_millis(env_u64("RELAY_DIRECT_MS", cfg.direta.as_millis() as u64).min(1000));
    cfg
}

/// Os comandos do operador, com o relay parado.
async fn correr_comando(comando: &str, redis_url: &str, base: BaseConfig) {
    let feito = match comando {
        "voltar-ao-redis" => qt_server::voltar_ao_redis(redis_url, "default", &base.dir, &base.chave).await,
        "repor-copia" => qt_server::manutencao::repor_copia(&base.dir, &base.chave),
        _ => fatal("comandos: voltar-ao-redis, repor-copia (sem nenhum, arranca o relay)"),
    };
    println!("{}", feito.unwrap_or_else(|e| fatal(&e)));
}

const MB: u64 = 1_048_576;

/// Federacao de relays (`federation.rs`): `RELAY_FED_FILE` (por omissao
/// `/etc/qt/federacao.json`, fora do git). Sem ficheiro, o relay fica sozinho (como antes).
/// Os pares ligam-se a `RELAY_FED_BIND` (por omissao 127.0.0.1:9446, atras do HAProxy `/fed`).
async fn arrancar_federacao(
    store: &Arc<Store>,
    operador: Option<String>,
    chave_privada: &[u8],
) -> Option<Arc<qt_server::federation::Federacao>> {
    let path = std::env::var("RELAY_FED_FILE").unwrap_or_else(|_| "/etc/qt/federacao.json".to_string());
    let cfg = match qt_server::federation::FedConfig::ler(std::path::Path::new(&path)) {
        Ok(Some(c)) => c,
        Ok(None) => {
            println!("Federacao: desligada (sem {path})");
            return None;
        }
        Err(e) => fatal(&format!("federacao: {e}")),
    };
    let bind = std::env::var("RELAY_FED_BIND").unwrap_or_else(|_| "127.0.0.1:9446".to_string());
    enforce_bind_policy_for("RELAY_FED_BIND", &bind);
    let ouvinte = TcpListener::bind(&bind)
        .await
        .unwrap_or_else(|_| fatal("federacao: nao foi possivel abrir RELAY_FED_BIND (porta ocupada?)"));
    let pares: Vec<String> = cfg.pares.iter().map(|p| p.nome.clone()).collect();
    println!("Federacao: este relay e \"{}\", pares: {} (a ouvir em {bind})", cfg.nome, pares.join(", "));
    Some(qt_server::federation::Federacao::arrancar(cfg, store.clone(), operador, chave_privada.to_vec(), ouvinte))
}

fn env_u64(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

/// A pasta indicada na variavel `var`, ou `name/` ao lado da chave Noise.
fn data_dir(var: &str, name: &str, noise_key_path: &str) -> std::path::PathBuf {
    std::env::var(var).map(std::path::PathBuf::from).unwrap_or_else(|_| {
        std::path::Path::new(noise_key_path)
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|p| p.join(name))
            .unwrap_or_else(|| std::path::PathBuf::from(name))
    })
}

/// Copias de recuperacao (cifradas pela app) no disco: `copias/` ao lado da chave Noise (em
/// producao /var/lib/qt/copias). Se a pasta nao servir, o relay arranca na mesma e as copias
/// novas ficam em contas.db.
fn configure_backups(store: &mut Store, noise_key_path: &str) {
    let dir = data_dir("RELAY_BACKUP_DIR", "copias", noise_key_path);
    let mut cfg = qt_server::BackupConfig::new(&dir);
    let min_free_mb = env_u64("RELAY_BACKUP_MIN_FREE_MB", 2048);
    cfg.min_free_bytes = min_free_mb * 1_048_576;
    match store.enable_backups(cfg) {
        Ok(()) => println!("Copias de recuperacao em {} (90 dias; deixando {min_free_mb} MB livres no disco)", dir.display()),
        Err(e) => eprintln!("AVISO: nao foi possivel usar {} ({e}): as copias de recuperacao ficam em contas.db", dir.display()),
    }
}

/// Anexos (imagens/GIFs cifrados) no disco, no maximo 24 h. Pasta por omissao:
/// `anexos/` ao lado da chave Noise (em producao /var/lib/qt/anexos). Se a pasta
/// nao puder ser criada, o relay arranca na mesma, sem anexos.
fn configure_blobs(store: &mut Store, noise_key_path: &str) {
    if matches!(std::env::var("RELAY_BLOBS").as_deref(), Ok("0") | Ok("false") | Ok("no")) {
        println!("Anexos desativados (RELAY_BLOBS=0)");
        return;
    }
    let dir = data_dir("RELAY_BLOB_DIR", "anexos", noise_key_path);
    let mut cfg = qt_server::BlobConfig::new(&dir);
    cfg.max_total_bytes = env_u64("RELAY_BLOB_MAX_TOTAL_MB", 2048) * 1_048_576;
    cfg.max_user_bytes_per_day = env_u64("RELAY_BLOB_USER_DAILY_MB", 1024) * 1_048_576;
    cfg.max_free_user_bytes_per_day = env_u64("RELAY_BLOB_FREE_DAILY_MB", 20) * 1_048_576;
    cfg.free_share_pct = env_u64("RELAY_BLOB_FREE_SHARE_PCT", 25).min(100);
    cfg.min_free_bytes = env_u64("RELAY_BLOB_MIN_FREE_MB", 1024) * 1_048_576;
    let (total_mb, user_mb) = (cfg.max_total_bytes / 1_048_576, cfg.max_user_bytes_per_day / 1_048_576);
    match store.enable_blobs(cfg) {
        Ok(()) => println!(
            "Anexos em {} (24 h; ate {total_mb} MB no total, {user_mb} MB por utilizador por dia, deixando {} MB livres no disco)",
            dir.display(),
            env_u64("RELAY_BLOB_MIN_FREE_MB", 1024)
        ),
        Err(_) => eprintln!("AVISO: nao foi possivel criar {}: anexos desativados", dir.display()),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extrai_host_e_deteta_loopback() {
        assert_eq!(url_host("redis://127.0.0.1:6379").as_deref(), Some("127.0.0.1"));
        assert_eq!(url_host("redis://:segredo@127.0.0.1:6379/0").as_deref(), Some("127.0.0.1"));
        assert_eq!(url_host("redis://u:p@[::1]:6379").as_deref(), Some("::1"));
        assert_eq!(url_host("rediss://cache.xyz.amazonaws.com:6379").as_deref(), Some("cache.xyz.amazonaws.com"));
        // A password com '@' nao pode enganar o parser.
        assert_eq!(url_host("redis://u:p@ss@10.0.0.5:6379").as_deref(), Some("10.0.0.5"));
        assert!(is_loopback_host("127.0.0.1") && is_loopback_host("::1") && is_loopback_host("localhost"));
        for h in ["0.0.0.0", "10.0.0.5", "127.0.0.1.evil.com", "localhost.evil.org"] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }
}
