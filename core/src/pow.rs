//! Prova de trabalho para criar uma conta no relay (contra contas em massa).
//!
//! Criar uma identidade nao custa nada (e so gerar chaves), por isso um spammer
//! podia criar milhares de contas e contornar qualquer limite por conta. Antes de
//! o relay aceitar o PRIMEIRO bundle de uma conta nova, o telemovel tem de
//! encontrar um `nonce` tal que
//!
//! ```text
//! Argon2id(m = 8 MiB, t = 1, p = 1, "QT-POW-v1" || signing_public || nonce)
//! ```
//!
//! comece por `POW_BITS` bits a zero. Em media sao `2^POW_BITS` tentativas
//! (uns segundos num telemovel, uma vez na vida da conta); o relay verifica com
//! uma so. O Argon2id usa memoria de proposito: uma placa grafica ou um ASIC
//! ganham muito menos do que com um hash simples (SHA-256).
//!
//! A prova fica ligada a chave Ed25519 da conta (`signing_public`): nao serve
//! para outra conta e pode ser reutilizada pela mesma (o telemovel guarda o
//! `nonce` e manda-o sempre que publica o bundle).
//!
//! PROVA LEVE. Verificar o Argon2id custa ao relay alguns milissegundos e 8 MiB. Antes dele, o
//! relay confere uma segunda prova, que so lhe custa um SHA-256:
//!
//! ```text
//! SHA-256("QTPOWL1" || signing_public || nonce || light)
//! ```
//!
//! tem de comecar por `POW_LIGHT_BITS` bits a zero (uma fracao de segundo no telemovel, uma vez
//! por conta). As apps antigas nao a enviam: ver `check_pow` no relay.

use argon2::{Algorithm, Argon2, Block, Params, Version};
use rand_core::{OsRng, RngCore};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const POW_CONTEXT: &[u8] = b"QT-POW-v1";
const POW_SALT: &[u8; 16] = b"QT-POW-v1-salt-1";
/// Dificuldade: numero de bits a zero no inicio do hash.
pub const POW_BITS: u32 = 7;
/// Memoria do Argon2id por tentativa, em KiB.
pub const POW_MEMORY_KIB: u32 = 8 * 1024;

/// 7 bytes: com a chave e os dois numeros cabe tudo num so bloco do SHA-256.
const POW_LIGHT_CONTEXT: &[u8; 7] = b"QTPOWL1";
/// Dificuldade da prova leve: bits a zero no inicio do hash.
pub const POW_LIGHT_BITS: u32 = 20;
/// Dificuldade da prova leve que acompanha uma prova maior do que `POW_BITS` (ver `pow_search`).
pub const POW_BIGGER_LIGHT_BITS: u32 = 24;

fn hasher() -> Option<Argon2<'static>> {
    let params = Params::new(POW_MEMORY_KIB, 1, 1, Some(32)).ok()?;
    Some(Argon2::new(Algorithm::Argon2id, Version::V0x13, params))
}

fn pow_input(signing_public: &[u8; 32], nonce: u64) -> Vec<u8> {
    let mut input = Vec::with_capacity(POW_CONTEXT.len() + 32 + 8);
    input.extend_from_slice(POW_CONTEXT);
    input.extend_from_slice(signing_public);
    input.extend_from_slice(&nonce.to_be_bytes());
    input
}

/// Hash da prova para esta conta e este `nonce`.
pub fn pow_hash(signing_public: &[u8; 32], nonce: u64) -> Option<[u8; 32]> {
    let mut out = [0u8; 32];
    hasher()?.hash_password_into(&pow_input(signing_public, nonce), POW_SALT, &mut out).ok()?;
    Some(out)
}

fn leading_zero_bits(h: &[u8]) -> u32 {
    let mut bits = 0;
    for b in h {
        if *b == 0 {
            bits += 8;
        } else {
            bits += b.leading_zeros();
            break;
        }
    }
    bits
}

/// Quantos bits de trabalho prova este `nonce` para esta conta.
pub fn pow_bits(signing_public: &[u8; 32], nonce: u64) -> Option<u32> {
    pow_hash(signing_public, nonce).map(|h| leading_zero_bits(&h))
}

/// O `nonce` prova `bits` bits de trabalho para esta conta?
pub fn pow_verify(signing_public: &[u8; 32], nonce: u64, bits: u32) -> bool {
    pow_hash(signing_public, nonce).is_some_and(|h| leading_zero_bits(&h) >= bits)
}

/// Procura um `nonce` valido (a partir de um ponto aleatorio). `None` so se o
/// Argon2 falhar (nao acontece com os parametros fixos acima) ou se, por azar
/// extremo, `2^(bits + 12)` tentativas nao chegarem.
pub fn pow_solve(signing_public: &[u8; 32], bits: u32) -> Option<u64> {
    let mut nonce = OsRng.next_u64();
    let limit = 1u64 << (bits.min(40) + 12);
    for _ in 0..limit {
        if leading_zero_bits(&pow_hash(signing_public, nonce)?) >= bits {
            return Some(nonce);
        }
        nonce = nonce.wrapping_add(1);
    }
    None
}

/// Resultado de uma procura que se pode parar a meio.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Search {
    Found(u64),
    /// Parada: a procura seguinte continua neste numero.
    Stopped(u64),
}

/// Experimenta os numeros a partir de `from`, repartidos por `threads`, ate um passar em `test` ou
/// `stop` mudar. `each` da a cada thread o que ela usa em todas as tentativas; `progress` recebe,
/// de vez em quando e sempre na mesma thread, o numero onde se pode continuar.
fn search<S>(
    from: u64,
    chunk: u64,
    threads: usize,
    stop: &AtomicBool,
    progress: &(dyn Fn(u64) + Sync),
    each: impl Fn() -> S + Sync,
    test: impl Fn(&mut S, u64) -> bool + Sync,
) -> Search {
    let claimed = AtomicU64::new(0);
    let done = AtomicBool::new(false);
    let found = std::sync::Mutex::new(None);
    let work = |first: bool| {
        let mut state = each();
        while !done.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
            let start = from.wrapping_add(claimed.fetch_add(chunk, Ordering::Relaxed));
            if first {
                // Os outros ainda podem estar a acabar os deles: continua-se um pouco atras.
                progress(start.wrapping_sub(chunk * threads as u64));
            }
            if let Some(n) = (0..chunk).map(|i| start.wrapping_add(i)).find(|n| test(&mut state, *n)) {
                done.store(true, Ordering::Relaxed);
                *found.lock().unwrap_or_else(|e| e.into_inner()) = Some(n);
            }
        }
    };
    std::thread::scope(|s| {
        for _ in 1..threads.max(1) {
            // Sem memoria para mais uma thread: as que houver fazem o trabalho.
            let _ = std::thread::Builder::new().name("qt-pow".into()).spawn_scoped(s, || work(false));
        }
        work(true);
    });
    let found = *found.lock().unwrap_or_else(|e| e.into_inner());
    match found {
        Some(n) => Search::Found(n),
        None => Search::Stopped(from.wrapping_add(claimed.load(Ordering::Relaxed))),
    }
}

/// Procura, a partir de `from`, um `nonce` com `bits` bits de trabalho. Para uma prova maior do que
/// a normal: reparte-se por `threads`, para com `stop` e continua onde ia (`Search::Stopped`).
/// `progress`: ver `search`.
pub fn pow_search(
    signing_public: &[u8; 32],
    bits: u32,
    from: u64,
    threads: usize,
    stop: &AtomicBool,
    progress: &(dyn Fn(u64) + Sync),
) -> Search {
    // Cada thread usa sempre a mesma memoria: pedi-la em cada tentativa custava tempo.
    let each = || (hasher(), vec![Block::default(); POW_MEMORY_KIB as usize]);
    search(from, 1, threads, stop, progress, each, |(argon, memory), n| {
        let mut out = [0u8; 32];
        let ok = argon.as_ref().is_some_and(|a| {
            a.hash_password_into_with_memory(&pow_input(signing_public, n), POW_SALT, &mut out, memory.as_mut_slice()).is_ok()
        });
        ok && leading_zero_bits(&out) >= bits
    })
}

/// Como `pow_light_solve`, com varias threads e a poder parar (`None`).
pub fn pow_light_search(signing_public: &[u8; 32], nonce: u64, bits: u32, threads: usize, stop: &AtomicBool) -> Option<u64> {
    let each = || light_prefix(signing_public, nonce);
    let test = |prefix: &mut Sha256, light: u64| leading_zero_bits(&prefix.clone().chain_update(light.to_be_bytes()).finalize()) >= bits;
    match search(0, 4096, threads, stop, &|_| {}, each, test) {
        Search::Found(light) => Some(light),
        Search::Stopped(_) => None,
    }
}

fn light_prefix(signing_public: &[u8; 32], nonce: u64) -> Sha256 {
    Sha256::new().chain_update(POW_LIGHT_CONTEXT).chain_update(signing_public).chain_update(nonce.to_be_bytes())
}

/// Confere a prova leve de `nonce` para esta conta. Valida: devolve o hash (identifica a prova).
pub fn pow_light_verify(signing_public: &[u8; 32], nonce: u64, light: u64, bits: u32) -> Option<[u8; 32]> {
    let h: [u8; 32] = light_prefix(signing_public, nonce).chain_update(light.to_be_bytes()).finalize().into();
    (leading_zero_bits(&h) >= bits).then_some(h)
}

/// Procura a prova leve para `nonce` (o da prova principal). `None` so por azar extremo.
pub fn pow_light_solve(signing_public: &[u8; 32], nonce: u64, bits: u32) -> Option<u64> {
    let prefix = light_prefix(signing_public, nonce);
    (0..1u64 << (bits.min(40) + 12)).find(|light| {
        let h = prefix.clone().chain_update(light.to_be_bytes()).finalize();
        leading_zero_bits(&h) >= bits
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prova_leve_so_para_a_conta_e_o_nonce_dela() {
        let me = [7u8; 32];
        let light = pow_light_solve(&me, 42, 12).unwrap();
        assert!(pow_light_verify(&me, 42, light, 12).is_some());
        assert!(pow_light_verify(&me, 43, light, 12).is_none());
        assert!(pow_light_verify(&[8; 32], 42, light, 12).is_none());
        assert!(pow_light_verify(&me, 42, light, 257).is_none());
    }

    #[test]
    fn procura_repartida_para_e_continua_onde_ia() {
        let me = [9u8; 32];
        let stop = AtomicBool::new(false);
        let Search::Found(n) = pow_search(&me, 3, 100, 3, &stop, &|_| {}) else { panic!("parou sozinha") };
        assert!(pow_verify(&me, n, 3) && n >= 100, "o mesmo hash que o relay confere");
        let light = pow_light_search(&me, n, 12, 3, &stop).unwrap();
        assert!(pow_light_verify(&me, n, light, 12).is_some());

        // Impossivel de acabar: para a meio e diz onde continuar.
        let seen = AtomicU64::new(0);
        let next = pow_search(&me, 200, 1000, 2, &stop, &|at| {
            seen.store(at, Ordering::Relaxed);
            if at > 1005 && at < u64::MAX / 2 {
                stop.store(true, Ordering::Relaxed);
            }
        });
        let Search::Stopped(next) = next else { panic!("nao ha provas destas") };
        assert!(next > 1005 && seen.load(Ordering::Relaxed) <= next);
        assert_eq!(pow_search(&me, 1, next, 2, &stop, &|_| {}), Search::Stopped(next), "ja parada: nao gasta nada");
        assert_eq!(pow_light_search(&me, n, 1, 2, &stop), None);
    }

    #[test]
    fn conta_bits_a_zero() {
        assert_eq!(leading_zero_bits(&[0x00, 0x00, 0x80]), 16);
        assert_eq!(leading_zero_bits(&[0x0f, 0xff]), 4);
        assert_eq!(leading_zero_bits(&[0xff]), 0);
        assert_eq!(leading_zero_bits(&[0, 0]), 16);
    }

    #[test]
    fn prova_valida_so_para_a_propria_conta() {
        // Dificuldade baixa para o teste ser rapido (o Argon2 de 8 MiB e lento sem --release).
        let me = [7u8; 32];
        let nonce = pow_solve(&me, 2).unwrap();
        assert!(pow_verify(&me, nonce, 2));
        // Outra conta: o mesmo nonce so passa por acaso (1 em 4); com 20 contas, alguma falha.
        let falhas = (0..20u8).filter(|i| !pow_verify(&[*i ^ 0x55; 32], nonce, 2)).count();
        assert!(falhas > 0);
        // Pedir mais bits do que os do hash: impossivel.
        assert!(!pow_verify(&me, nonce, 257));
    }
}
