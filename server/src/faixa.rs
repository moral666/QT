//! Segunda faixa de contas novas: quando a normal esta cheia, a app que o souber fazer (`pow_max`
//! no registo) entra com uma prova de trabalho maior. As quotas e a vaga sao so desta faixa, por
//! isso uma nao para a outra. Tudo em memoria e so contagens de todo o relay: nada por conta.
//!
//! O protocolo esta em `docs/protocol-spec.md`, secao 11.

use crate::limits::Rate;
use crate::relogio::Relogio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Bits da prova maior com a faixa folgada e com ela quase gasta.
pub const MIN_BITS: u32 = 9;
pub const MAX_BITS: u32 = 12;
/// Uma prova com os bits que se pediram ha menos disto serve, mesmo que agora se pecam mais.
pub const PEDIDO_VALE: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Debug)]
pub struct FaixaConfig {
    /// Contas novas desta faixa, em todo o relay.
    pub contas: Rate,
    /// Provas verificadas nesta faixa.
    pub provas: Rate,
    pub relogio: Relogio,
}

impl Default for FaixaConfig {
    fn default() -> Self {
        Self {
            contas: Rate { burst: 60, per_minute: 10 },
            provas: Rate { burst: 120, per_minute: 600 },
            relogio: Relogio::default(),
        }
    }
}

#[derive(Debug)]
struct Balde {
    fichas: f64,
    em: Instant,
    rate: Rate,
}

impl Balde {
    fn cheio(rate: Rate, agora: Instant) -> Self {
        Self { fichas: rate.burst as f64, em: agora, rate }
    }

    fn encher(&mut self, agora: Instant) -> f64 {
        let passou = agora.saturating_duration_since(self.em).as_secs_f64();
        self.fichas = (self.fichas + passou * self.rate.per_minute as f64 / 60.0).min(self.rate.burst as f64);
        self.em = agora;
        self.fichas
    }

    fn gastar(&mut self, agora: Instant) -> bool {
        if self.encher(agora) < 1.0 {
            return false;
        }
        self.fichas -= 1.0;
        true
    }
}

#[derive(Debug)]
struct Estado {
    contas: Balde,
    provas: Balde,
    /// Quando se pediu pela ultima vez cada dificuldade, de `MIN_BITS` a `MAX_BITS`.
    pedidas: [Option<Instant>; (MAX_BITS - MIN_BITS + 1) as usize],
}

#[derive(Debug)]
pub struct Faixa {
    relogio: Relogio,
    estado: Mutex<Estado>,
    /// Uma prova a verificar de cada vez, fora das vagas da faixa normal.
    pub(crate) vaga: Arc<tokio::sync::Semaphore>,
}

impl Default for Faixa {
    fn default() -> Self {
        Self::nova(FaixaConfig::default())
    }
}

impl Faixa {
    pub fn nova(cfg: FaixaConfig) -> Self {
        let agora = cfg.relogio.instante();
        let estado = Estado { contas: Balde::cheio(cfg.contas, agora), provas: Balde::cheio(cfg.provas, agora), pedidas: Default::default() };
        Self { relogio: cfg.relogio, estado: Mutex::new(estado), vaga: Arc::new(tokio::sync::Semaphore::new(1)) }
    }

    fn estado(&self) -> MutexGuard<'_, Estado> {
        self.estado.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Bits que se pedem agora: um a mais por cada quarto das contas da faixa ja gasto. Desce
    /// sozinha a medida que elas voltam.
    pub fn dificuldade(&self) -> u32 {
        dificuldade(&mut self.estado(), self.relogio.instante())
    }

    /// Os bits a pedir a uma app que aceita fazer ate `max`. `None`: nao chegam.
    pub(crate) fn pedir(&self, max: u32) -> Option<u32> {
        let agora = self.relogio.instante();
        let mut e = self.estado();
        let bits = dificuldade(&mut e, agora);
        if bits > max {
            return None;
        }
        e.pedidas[(bits - MIN_BITS) as usize] = Some(agora);
        Some(bits)
    }

    /// Uma prova com estes bits serve nesta faixa?
    pub(crate) fn serve(&self, bits: u32) -> bool {
        let agora = self.relogio.instante();
        let mut e = self.estado();
        let pedida = |(pedidos, em): (u32, &Option<Instant>)| pedidos <= bits && em.is_some_and(|t| agora.saturating_duration_since(t) <= PEDIDO_VALE);
        bits >= dificuldade(&mut e, agora) || (MIN_BITS..).zip(&e.pedidas).any(pedida)
    }

    /// Gasta a verificacao de uma prova.
    pub(crate) fn verificar(&self) -> bool {
        self.estado().provas.gastar(self.relogio.instante())
    }

    /// Gasta uma conta nova.
    pub(crate) fn conta(&self) -> bool {
        self.estado().contas.gastar(self.relogio.instante())
    }
}

fn dificuldade(e: &mut Estado, agora: Instant) -> u32 {
    let burst = e.contas.rate.burst.max(1) as f64;
    let gasto = 1.0 - e.contas.encher(agora) / burst;
    let passos = (MAX_BITS - MIN_BITS + 1) as f64;
    MIN_BITS + ((gasto * passos) as u32).min(MAX_BITS - MIN_BITS)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTO: Duration = Duration::from_secs(60);

    fn faixa() -> (Faixa, Relogio) {
        let cfg = FaixaConfig::default();
        let relogio = cfg.relogio.clone();
        (Faixa::nova(cfg), relogio)
    }

    fn gastar(f: &Faixa, n: usize) {
        assert_eq!((0..n).filter(|_| f.conta()).count(), n);
    }

    #[test]
    fn a_dificuldade_sobe_enquanto_a_faixa_se_gasta_e_desce_sozinha() {
        let (f, relogio) = faixa();
        assert_eq!(f.dificuldade(), 9);
        gastar(&f, 14);
        assert_eq!(f.dificuldade(), 9);
        for bits in [10, 11, 12] {
            gastar(&f, if bits == 10 { 2 } else { 15 });
            assert_eq!(f.dificuldade(), bits);
        }
        gastar(&f, 14);
        assert!(!f.conta(), "60 de folga");
        assert_eq!(f.dificuldade(), 12, "nunca passa disto");
        // 10 por minuto: aos 6 minutos esta outra vez cheia.
        relogio.adiantar(MINUTO / 12);
        let desce: Vec<u32> = (0..6).map(|_| { relogio.adiantar(MINUTO); f.dificuldade() }).collect();
        assert_eq!(desce, [12, 11, 10, 10, 9, 9]);
        relogio.adiantar(60 * MINUTO);
        gastar(&f, 60);
        assert!(!f.conta());
    }

    #[test]
    fn uma_prova_pedida_ha_menos_de_dez_minutos_serve() {
        let (f, relogio) = faixa();
        assert_eq!(f.pedir(8), None, "a app nao aceita fazer tanto");
        assert_eq!(f.pedir(9), Some(9));
        gastar(&f, 60);
        assert_eq!(f.pedir(11), None);
        assert_eq!(f.pedir(20), Some(12));
        assert!(f.serve(9) && f.serve(10) && !f.serve(8));
        // A faixa continua gasta e os dez minutos passam.
        for _ in 0..11 {
            relogio.adiantar(MINUTO);
            while f.conta() {}
        }
        assert!(!f.serve(9) && !f.serve(11) && f.serve(12) && f.serve(13));
    }

    #[test]
    fn as_verificacoes_tem_a_sua_quota() {
        let (f, relogio) = faixa();
        assert_eq!((0..500).filter(|_| f.verificar()).count(), 120);
        assert!(f.conta(), "e nao gastam a das contas");
        relogio.adiantar(MINUTO / 10);
        assert_eq!((0..500).filter(|_| f.verificar()).count(), 60);
    }
}
