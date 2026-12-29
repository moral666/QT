//! O relay verdadeiro (o programa, noutro processo), para o poder matar a meio.

use super::antes::agora_ms;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::Duration;

/// Uma pasta so deste teste, apagada no fim.
pub struct Pasta(pub PathBuf);

impl Pasta {
    pub fn nova(nome: &str) -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("qt-teste-{nome}-{}-{n}-{}", std::process::id(), agora_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    /// A pasta da base.
    pub fn dados(&self) -> PathBuf {
        self.0.join("dados")
    }

    /// Os nomes dos ficheiros da base.
    pub fn ficheiros(&self) -> Vec<String> {
        let Ok(d) = std::fs::read_dir(self.dados()) else { return Vec::new() };
        let mut v: Vec<String> = d.map(|f| f.unwrap().file_name().into_string().unwrap()).collect();
        v.sort();
        v
    }
}

impl Drop for Pasta {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub const CHAVE: [u8; 32] = [0x5a; 32];

/// Como arrancar o relay: a pasta (com a chave la dentro) e o Redis dele.
pub struct Programa {
    pub pasta: Pasta,
    pub redis: String,
    pub porta: u16,
    /// O programa a correr (por omissao, o deste projeto).
    pub exe: PathBuf,
    /// Variaveis de ambiente a mais.
    pub env: Vec<(&'static str, String)>,
}

impl Programa {
    /// `db`: a base de dados numerada do Redis de teste, uma por teste (o prefixo e sempre o mesmo).
    pub fn novo(nome: &str, db: u8) -> Self {
        let pasta = Pasta::nova(nome);
        std::fs::write(pasta.0.join("chave"), CHAVE).unwrap();
        let porta = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        Self { pasta, redis: format!("redis://127.0.0.1:6379/{db}"), porta, exe: env!("CARGO_BIN_EXE_relay_server").into(), env: Vec::new() }
    }

    pub fn registo(&self) -> PathBuf {
        self.pasta.0.join("registo.log")
    }

    fn comando(&self, args: &[&str], morre: Option<&str>) -> Command {
        let p = |n: &str| self.pasta.0.join(n);
        let registo = std::fs::OpenOptions::new().create(true).append(true).open(self.registo()).unwrap();
        let mut c = Command::new(&self.exe);
        c.args(args).env_clear();
        c.env("RELAY_BIND_ADDR", format!("127.0.0.1:{}", self.porta)).env("REDIS_URL", &self.redis);
        c.env("NOISE_KEY_PATH", p("noise.bin")).env("RELAY_DB_KEY_FILE", p("chave")).env("RELAY_DB_DIR", self.pasta.dados());
        c.env("RELAY_FED_FILE", p("sem-federacao")).env("RELAY_OPERATOR_FILE", p("sem-operador")).env("RELAY_BLOBS", "0");
        c.env("RELAY_DB_MIN_FREE_MB", "0").env("RELAY_BACKUP_MIN_FREE_MB", "0");
        for limite in ["RELAY_NEW_ACCOUNTS_PER_MIN", "RELAY_SEND_PER_MIN_NEW", "RELAY_SEND_DAILY_MB_NEW", "RELAY_SEND_DAILY_MB"] {
            c.env(limite, "0");
        }
        c.envs(self.env.iter().map(|(n, v)| (n, v)));
        if let Some(ponto) = morre {
            c.env("QT_TESTE_MORRE", ponto);
        }
        c.stdin(Stdio::null()).stdout(registo.try_clone().unwrap()).stderr(registo);
        c
    }

    /// Corre ate acabar (um comando, ou um arranque que falha).
    pub fn correr(&self, args: &[&str], morre: Option<&str>) -> ExitStatus {
        let mut filho = self.comando(args, morre).spawn().unwrap();
        let ate = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            if let Some(saida) = filho.try_wait().unwrap() {
                return saida;
            }
            if std::time::Instant::now() > ate {
                let _ = filho.kill();
                let _ = filho.wait();
                panic!("nao acabou: {}", self.ler_registo());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Arranca o relay e espera que aceite ligacoes.
    pub async fn arrancar(&self) -> Relay {
        let arranques = || self.ler_registo().matches("Limites:").count();
        let antes = arranques();
        let mut relay = Relay(self.comando(&[], None).spawn().unwrap());
        for _ in 0..1500 {
            if let Some(s) = relay.0.try_wait().unwrap() {
                panic!("o relay nao arrancou ({s}): {}", self.ler_registo());
            }
            if arranques() > antes {
                return relay;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("o relay nao abriu a porta: {}", self.ler_registo());
    }

    pub fn url(&self) -> String {
        format!("ws://127.0.0.1:{}", self.porta)
    }

    pub fn ler_registo(&self) -> String {
        String::from_utf8_lossy(&std::fs::read(self.registo()).unwrap_or_default()).into_owned()
    }

    pub fn dir(&self) -> PathBuf {
        self.pasta.dados()
    }

    pub fn ficheiro(&self, nome: &str) -> PathBuf {
        Path::new(&self.dir()).join(nome)
    }
}

/// Um relay a correr. Morre (SIGKILL) quando deixa de ser preciso.
pub struct Relay(pub Child);

impl Relay {
    pub fn matar(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
