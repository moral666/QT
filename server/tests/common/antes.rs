//! O Redis como a versao anterior do relay o deixava, quando as contas e as filas estavam la: os
//! mesmos nomes, formatos e prazos.

use redis::aio::MultiplexedConnection;
use redis::ToRedisArgs;
use std::collections::BTreeMap;

pub const DIA: i64 = 86_400;

pub fn id(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}

pub fn prekey(n: u32) -> Vec<u8> {
    let mut k = n.to_be_bytes().to_vec();
    k.extend_from_slice(&[n as u8; 32]);
    k
}

pub fn agora_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() as i64
}

/// Uma chave do Redis: o valor (as listas tem varios) e os segundos ate ao prazo (-1: nao tem).
pub type Chave = (Vec<Vec<u8>>, i64);

pub struct Antes {
    pub prefixo: String,
    con: MultiplexedConnection,
}

impl Antes {
    /// Comeca sem nada com este prefixo.
    pub async fn novo(url: &str, prefixo: &str) -> Self {
        let con = redis::Client::open(url).unwrap().get_multiplexed_async_connection().await.unwrap();
        let mut a = Self { prefixo: prefixo.into(), con };
        a.limpar().await;
        a
    }

    pub async fn limpar(&mut self) {
        let chaves: Vec<String> = redis::cmd("KEYS").arg(format!("{}:*", self.prefixo)).query_async(&mut self.con).await.unwrap();
        for lote in chaves.chunks(500) {
            redis::cmd("DEL").arg(lote).query_async::<_, ()>(&mut self.con).await.unwrap();
        }
    }

    /// `ttl`: segundos; 0 = sem prazo.
    pub async fn texto(&mut self, nome: &str, valor: impl ToRedisArgs, ttl: i64) {
        let chave = format!("{}:{nome}", self.prefixo);
        let mut p = redis::pipe();
        p.cmd("SET").arg(&chave).arg(valor).ignore();
        if ttl > 0 {
            p.cmd("EXPIRE").arg(&chave).arg(ttl).ignore();
        }
        p.query_async::<_, ()>(&mut self.con).await.unwrap();
    }

    pub async fn lista<T: ToRedisArgs>(&mut self, nome: &str, valores: &[T], ttl: i64) {
        let chave = format!("{}:{nome}", self.prefixo);
        let mut p = redis::pipe();
        p.cmd("RPUSH").arg(&chave).arg(valores).ignore();
        if ttl > 0 {
            p.cmd("EXPIRE").arg(&chave).arg(ttl).ignore();
        }
        p.query_async::<_, ()>(&mut self.con).await.unwrap();
    }

    /// Conta com bundle e one-time prekeys.
    pub async fn conta(&mut self, id: &str, bundle: &[u8], prekeys: &[Vec<u8>], ttl: i64) {
        self.texto(&format!("bundle:{id}"), bundle, ttl).await;
        if !prekeys.is_empty() {
            self.lista(&format!("otpk:{id}"), prekeys, ttl).await;
        }
    }

    /// Fila com estas mensagens: id, selo e corpo.
    pub async fn fila(&mut self, id: &str, mensagens: &[(u64, &[u8], &[u8])], ttl: i64) {
        let entradas: Vec<Vec<u8>> =
            mensagens.iter().map(|(n, selo, corpo)| [&n.to_be_bytes()[..], &(selo.len() as u32).to_be_bytes(), selo, corpo].concat()).collect();
        self.lista(&format!("queue:{id}"), &entradas, ttl).await;
        self.texto(&format!("qbytes:{id}"), entradas.iter().map(Vec::len).sum::<usize>(), ttl).await;
    }

    /// Tudo o que la esta, pelo nome sem o prefixo.
    pub async fn tudo(&mut self) -> BTreeMap<String, Chave> {
        let chaves: Vec<String> = redis::cmd("KEYS").arg(format!("{}:*", self.prefixo)).query_async(&mut self.con).await.unwrap();
        let mut out = BTreeMap::new();
        for chave in chaves {
            let (tipo, ttl): (String, i64) = redis::pipe().cmd("TYPE").arg(&chave).cmd("TTL").arg(&chave).query_async(&mut self.con).await.unwrap();
            let valor: Vec<Vec<u8>> = match tipo.as_str() {
                "list" => redis::cmd("LRANGE").arg(&chave).arg(0).arg(-1).query_async(&mut self.con).await.unwrap(),
                "hash" => redis::cmd("HGETALL").arg(&chave).query_async(&mut self.con).await.unwrap(),
                _ => vec![redis::cmd("GET").arg(&chave).query_async(&mut self.con).await.unwrap()],
            };
            out.insert(chave[self.prefixo.len() + 1..].to_string(), (valor, ttl));
        }
        out
    }

    /// Um pouco de cada coisa, com os prazos a meio (ver `mudanca_para_o_disco.rs`):
    ///   1  conta criada ha 5 dias: prekeys, notificacoes, 5 mensagens, nunca leu
    ///   2  copia de recuperacao (em ficheiro) e premium
    ///   3  premium e por verificar     7  por verificar
    ///   4 e 5  banidas (primeiro a 5)  6  apagada
    ///   8  e de outro relay, com 2 mensagens por encaminhar
    ///   9  prova do pedido para apagar, e a copia dela apagada
    ///   10 copia na base (2 partes) e outra a meio do envio
    pub async fn povoar(&mut self) {
        let agora = agora_ms();
        let (um, dois, tres, dez) = (id(1), id(2), id(3), id(10));
        self.conta(&um, b"bundle da 1", &[prekey(1), prekey(2), prekey(3)], 50 * DIA).await;
        self.texto(&format!("push:{um}"), "um-token", 40 * DIA).await;
        self.texto(&format!("pushowner:{}", sha256(b"um-token")), &um, 40 * DIA).await;
        self.texto(&format!("idade:{um}"), 1, 25 * DIA).await;
        self.texto(&format!("nunca:{um}"), 1, 25 * DIA).await;
        self.texto(&format!("regem:{um}"), agora - 5 * DIA * 1000, 86 * DIA).await;
        let corpos: Vec<Vec<u8>> = (0..5u8).map(|i| vec![i; 100 + i as usize]).collect();
        let fila: Vec<(u64, &[u8], &[u8])> = corpos.iter().enumerate().map(|(i, c)| (101 + i as u64, &b"selo"[..], &c[..])).collect();
        self.fila(&um, &fila, 6 * DIA).await;

        self.conta(&dois, b"bundle da 2", &[], 90 * DIA).await;
        self.copia(&dois, &id(0xb2), "0123456789abcdef", 1, 80 * DIA).await;
        self.conta(&tres, b"bundle da 3", &[prekey(30)], 7 * DIA).await;
        for (conta, dias) in [(&dois, 100), (&tres, 10)] {
            self.texto(&format!("premium:{conta}"), (agora + dias * DIA * 1000).to_string(), (dias + 30) * DIA).await;
        }
        self.lista("premiums", &[&tres, &dois], 0).await;

        self.texto(&format!("ban:{}", id(5)), 1, 0).await;
        self.texto(&format!("ban:{}", id(4)), 1, 0).await;
        self.lista("bans", &[id(5), id(4)], 0).await;
        self.texto(&format!("deleted:{}", id(6)), 1, 10 * DIA).await;

        self.conta(&id(7), b"bundle da 7", &[], 60 * DIA).await;
        self.texto(&format!("fed:pv:{}", id(7)), 1, 60 * DIA).await;
        self.texto(&format!("fed:pv:{tres}"), 1, 60 * DIA).await;
        self.lista("fed:verificar", &[id(7), tres], 0).await;
        self.texto(&format!("fed:movida:{}", id(8)), "espanha", 70 * DIA).await;
        self.lista("fed:encaminhar", &[id(8)], 0).await;
        self.fila(&id(8), &[(200, &b"s"[..], &b"oito-a"[..]), (201, &b""[..], &b"oito-b"[..])], 20 * DIA).await;

        self.texto(&format!("prova:{}", id(9)), r#"{"prova":{"conta":true,"at_ms":1,"sig":"ab"},"recebida_ms":2}"#, 20 * DIA).await;
        self.texto(&format!("bkat:{}", id(9)), agora - 1000, 70 * DIA).await;
        self.lista("bksync:espanha", &[&dois, &id(9)], 0).await;

        self.conta(&dez, b"bundle da 10", &[], 90 * DIA).await;
        self.copia(&dez, &id(0xba), "aaaaaaaaaaaaaaaa", 2, 80 * DIA).await;
        for (i, dados) in [vec![7u8; 900], vec![8u8; 50]].into_iter().enumerate() {
            self.texto(&format!("bkpart:{}:aaaaaaaaaaaaaaaa:{i}", id(0xba)), dados, 80 * DIA).await;
        }
        self.texto(&format!("bkstage:{dez}"), format!("{}:bbbbbbbbbbbbbbbb", id(0xba)), 1800).await;
        self.texto(&format!("bkpart:{}:bbbbbbbbbbbbbbbb:0", id(0xba)), vec![9u8; 400], 1800).await;

        self.texto("seq", 1024, 0).await;
        self.global().await;
    }

    async fn copia(&mut self, dona: &str, lookup: &str, geracao: &str, partes: u32, ttl: i64) {
        self.texto(&format!("bkhead:{lookup}"), format!("{geracao}:{partes}"), ttl).await;
        self.texto(&format!("bkown:{lookup}"), dona, ttl).await;
        self.texto(&format!("bkof:{dona}"), lookup, ttl).await;
        self.texto(&format!("bkat:{dona}"), agora_ms() - 3_600_000, ttl).await;
    }

    /// O que e global ou curto, e fica sempre no Redis.
    async fn global(&mut self) {
        self.texto("report:1", [&[0u8; 8][..], b"denuncia"].concat(), 30 * DIA).await;
        self.lista("reports", &[1], 0).await;
        self.texto("report_seq", 1, 0).await;
        self.texto("cver", 7, 8 * DIA).await;
        self.texto("cindex", "indice", 8 * DIA).await;
        self.texto("brevoked", "medalhas", 0).await;
        self.texto("premium_enforce", 1, 0).await;
        self.texto("premium_enforce_at", 5, 0).await;
        self.texto(&format!("ordem:conta:{}", id(4)), 5, 30 * DIA).await;
        redis::cmd("HSET").arg(format!("{}:blob:{}", self.prefixo, "ab".repeat(16))).arg("size").arg(10).query_async::<_, ()>(&mut self.con).await.unwrap();
    }
}

/// As chaves que ficam no Redis depois da mudanca.
pub fn e_global(nome: &str) -> bool {
    ["report", "cver", "cindex", "csub", "cphoto", "brevoked", "premium_enforce", "ordem:", "blob:"].iter().any(|g| nome.starts_with(g))
}

fn sha256(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
}
