//! Ritmo das apps com a rede ou o relay em dificuldades: quanto esperar entre tentativas e quantos
//! blocos de um anexo enviar de cada vez. No nucleo para as duas apps fazerem o mesmo.

use crate::client::relock;
use std::sync::{Arc, Mutex};

const FIRST_WAIT_MS: u64 = 3_000;
const MAX_WAIT_MS: u64 = 60_000;
/// Acaso, para mais ou para menos, para os telemoveis nao voltarem todos ao mesmo tempo.
const JITTER_PERCENT: u64 = 30;

/// Esperas entre tentativas falhadas seguidas: 3 s, 6 s, 12 s... ate 1 minuto, com um acaso de 30 %.
#[derive(Default, uniffi::Object)]
pub struct RetryPace {
    failures: Mutex<u32>,
}

/// A espera (ms) depois de `failures` falhas seguidas. `random`: qualquer numero.
fn wait_ms(failures: u32, random: u64) -> u64 {
    let base = (FIRST_WAIT_MS << failures.saturating_sub(1).min(16)).min(MAX_WAIT_MS);
    let spread = base * JITTER_PERCENT / 100;
    base - spread + random % (2 * spread + 1)
}

#[uniffi::export]
impl RetryPace {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Mais uma tentativa falhou: quanto esperar ate a seguinte (ms).
    pub fn failed(&self) -> u64 {
        let mut n = relock(&self.failures);
        *n = n.saturating_add(1);
        let mut r = [0u8; 8];
        // Sem numeros ao acaso: a espera do meio.
        if getrandom::getrandom(&mut r).is_err() {
            r = (wait_ms(*n, 0) * JITTER_PERCENT / 100).to_le_bytes();
        }
        wait_ms(*n, u64::from_le_bytes(r))
    }

    /// O relay respondeu, ou ha razao para tentar ja (outra rede, a app voltou ao ecra, a pessoa
    /// enviou alguma coisa): a proxima falha volta a esperar 3 s.
    pub fn reset(&self) {
        *relock(&self.failures) = 0;
    }

    /// Falhou ha pouco? (0 falhas: esta tudo bem.)
    pub fn failing(&self) -> bool {
        *relock(&self.failures) > 0
    }

    /// Ja vai em esperas longas: uma so tentativa por ciclo, sem repetir logo.
    pub fn single_try(&self) -> bool {
        *relock(&self.failures) >= 2
    }
}

const MAX_BLOCKS: u32 = 4;
const FIRST_BLOCKS: u32 = 2;
/// Um lote nao deve ocupar a ligacao mais do que isto: as mensagens esperam por ele.
const BATCH_MS: u64 = 3_000;

/// Quantos blocos de um anexo pedir de cada vez, conforme o tempo que o lote anterior levou.
#[derive(uniffi::Object)]
pub struct BatchPace {
    blocks: Mutex<u32>,
}

#[uniffi::export]
impl BatchPace {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self { blocks: Mutex::new(FIRST_BLOCKS) })
    }

    /// Blocos do proximo lote: 1 a 4.
    pub fn blocks(&self) -> u32 {
        *relock(&self.blocks)
    }

    /// Um lote de `blocks` blocos levou `elapsed_ms`. Desce logo ao que a rede aguenta e sobe um
    /// de cada vez.
    pub fn done(&self, blocks: u32, elapsed_ms: u64) {
        if blocks == 0 {
            return;
        }
        let fits = (BATCH_MS * blocks as u64 / elapsed_ms.max(1)).clamp(1, MAX_BLOCKS as u64) as u32;
        let mut now = relock(&self.blocks);
        *now = fits.min(*now + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn esperas_dobram_ate_um_minuto_com_acaso() {
        let middle: Vec<u64> = (1..=7).map(|n| (wait_ms(n, 0) + wait_ms(n, 2 * wait_ms(n, 0) * 30 / 70)) / 2).collect();
        assert_eq!(middle.iter().map(|m| (m + 500) / 1000).collect::<Vec<_>>(), [3, 6, 12, 24, 48, 60, 60]);
        for (n, base) in [(1, 3_000u64), (3, 12_000), (30, 60_000), (u32::MAX, 60_000)] {
            let all: Vec<u64> = (0..5_000).map(|i| wait_ms(n, i * 7_919)).collect();
            let (min, max) = (*all.iter().min().unwrap(), *all.iter().max().unwrap());
            assert!(min >= base * 7 / 10 && max <= base * 13 / 10, "{n}: {min} a {max}");
            assert!(min < base * 8 / 10 && max > base * 12 / 10, "o acaso chega aos dois lados");
        }
    }

    #[test]
    fn uma_resposta_volta_ao_principio() {
        let p = RetryPace::new();
        assert!(!p.failing() && !p.single_try());
        assert!((2_100..=3_900).contains(&p.failed()));
        assert!(p.failing() && !p.single_try(), "a primeira falha ainda repete logo");
        assert!((4_200..=7_800).contains(&p.failed()));
        assert!(p.single_try());
        p.reset();
        assert!(!p.failing() && !p.single_try());
        assert!((2_100..=3_900).contains(&p.failed()));
    }

    #[test]
    fn lotes_seguem_a_rede() {
        let p = BatchPace::new();
        assert_eq!(p.blocks(), 2);
        // Rede boa: sobe um de cada vez, ate 4.
        for want in [3, 4, 4] {
            p.done(p.blocks(), 300);
            assert_eq!(p.blocks(), want);
        }
        // 20 kbit/s: um bloco leva uns 22 s. Desce logo para um e fica.
        for _ in 0..3 {
            p.done(p.blocks(), 22_000 * p.blocks() as u64);
            assert_eq!(p.blocks(), 1);
        }
        // Melhora para 1,2 s por bloco: cabem dois.
        p.done(1, 1_200);
        assert_eq!(p.blocks(), 2);
        p.done(2, 2_400);
        assert_eq!(p.blocks(), 2);
        // O ultimo lote de um ficheiro pode ser mais pequeno; sem tempo medido, nao rebenta.
        p.done(1, 0);
        assert_eq!(p.blocks(), 3);
        p.done(0, 0);
        assert_eq!(p.blocks(), 3);
    }
}
