//! Registo da conta no relay: o que falta fazer, guardado no telemovel, e a prova de trabalho maior
//! para quando ha muitas contas novas (docs/protocol-spec.md, seccao 11.1).
//!
//! * Criar ou recuperar a conta deixa a marca "falta registar" na mesma transacao que guarda a
//!   identidade. So sai com o `Ack` do relay (`registration_confirmed`), por isso sobrevive a fechar
//!   a app.
//! * O relay responde "conta sem registo no relay" a quem nao tem la a conta: `registration_missing`
//!   deixa a mesma marca, com outra origem (`RegistrationState::Missing`). Nesse caso a app pergunta
//!   primeiro ao relay se a conta ja la esta (pode ter sido recuperada noutro telemovel).
//! * Enquanto faltar, o pedido de registo leva `pow_max`: sem lugar na quota normal, o relay diz
//!   quantos bits quer (`relay_bigger_proof_bits`). A app pergunta primeiro a todos os relays
//!   (`relay_next_to_register`) e so depois faz a prova maior (`bigger_proof`), no que pedir menos.

use crate::client::{QtClient, QtError};
use crate::prekeys;
use qt_core::pow;
use qt_storage as st;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KV_DUE: &str = "register_due";
/// Onde continuar a procura da prova maior.
const KV_NEXT: &str = "pow_next";
/// Bits que esta app aceita fazer (`pow_max`).
pub const MAX_PROOF_BITS: u32 = 14;
/// De quanto em quanto tempo se guarda onde vai a procura.
const SAVE_EVERY: Duration = Duration::from_secs(5);

/// O que falta para esta conta estar no relay.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum RegistrationState {
    /// Nada: o relay confirmou o registo (ou a conta e de antes desta marca).
    Done,
    /// Conta criada ou recuperada neste telemovel, ainda sem resposta do relay.
    New,
    /// O relay disse que nao tem esta conta.
    Missing,
}

/// A conta acabou de ser criada ou recuperada aqui (na transacao que guarda a identidade).
pub(crate) fn mark_new(c: &st::rusqlite::Connection) -> Result<(), QtError> {
    Ok(st::kv_set(c, KV_DUE, &[1])?)
}

pub(crate) fn state(c: &st::rusqlite::Connection) -> Result<RegistrationState, QtError> {
    Ok(match st::kv_get(c, KV_DUE)?.as_deref() {
        None => RegistrationState::Done,
        Some([2]) => RegistrationState::Missing,
        Some(_) => RegistrationState::New,
    })
}

/// Calculo de uma prova maior, para o poder parar noutra thread.
#[derive(Default, uniffi::Object)]
pub struct ProofJob {
    stop: AtomicBool,
}

#[uniffi::export]
impl ProofJob {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Para o calculo em menos de um segundo. O que ja se fez nao se perde.
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[uniffi::export]
impl QtClient {
    /// Falta registar a conta? Ler ao abrir a app e antes de cada tentativa.
    pub fn registration_state(&self) -> Result<RegistrationState, QtError> {
        state(&*self.lock()?)
    }

    /// O relay respondeu `Ack` ao registo (ou ja la tem esta conta).
    pub fn registration_confirmed(&self) -> Result<(), QtError> {
        let c = self.lock()?;
        let tx = c.unchecked_transaction()?;
        st::kv_delete(&tx, KV_DUE)?;
        st::kv_delete(&tx, KV_NEXT)?;
        Ok(tx.commit()?)
    }

    /// O relay respondeu `relay_not_registered_reason`. `true` se so agora se ficou a saber que
    /// falta registar: a app volta a publicar. Com `false` ja ha uma tentativa em curso ou marcada.
    pub fn registration_missing(&self) -> Result<bool, QtError> {
        let c = self.lock()?;
        if !st::identity_exists(&c)? || state(&c)? != RegistrationState::Done {
            return Ok(false);
        }
        st::kv_set(&c, KV_DUE, &[2])?;
        Ok(true)
    }

    /// Prova de trabalho com `bits` bits, para um relay que a pediu (`relay_bigger_proof_bits`).
    /// `true`: ja esta guardada e vai no proximo `relay_request_register_bundle`. `false`: parada
    /// com `job.cancel()`; a seguinte continua onde esta ia. Se a guardada ja chegar, e imediato.
    ///
    /// Pode demorar minutos e usa todos os nucleos do processador menos um: chamar fora da thread
    /// principal.
    pub fn bigger_proof(&self, bits: u32, job: Arc<ProofJob>) -> Result<bool, QtError> {
        if bits > MAX_PROOF_BITS {
            return Err(crate::client::bad("bits"));
        }
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1));
        let (signing, stored, next) = {
            let c = self.lock()?;
            let signing = st::load_identity(&c)?.identity_signing.verifying_key.to_bytes();
            (signing, prekeys::stored_pow(&c)?, prekeys::get_u64(&c, KV_NEXT)?)
        };
        let enough = stored.filter(|(n, _)| pow::pow_verify(&signing, *n, bits));
        let (nonce, light) = match enough {
            Some(s) => s,
            None => {
                let from = match next {
                    Some(n) => n,
                    None => stored.map_or(0, |(n, _)| n.wrapping_add(1)),
                };
                let saved = Mutex::new(Instant::now());
                let save = |at: u64| {
                    let mut last = crate::client::relock(&saved);
                    if last.elapsed() >= SAVE_EVERY {
                        *last = Instant::now();
                        // Melhor esforco: sem isto so se perde o que se fez desde a ultima vez.
                        let _ = self.lock().and_then(|c| Ok(st::kv_set(&c, KV_NEXT, &at.to_be_bytes())?));
                    }
                };
                let result = pow::pow_search(&signing, bits, from, threads, &job.stop, &save);
                let c = self.lock()?;
                match result {
                    pow::Search::Found(n) => {
                        // Guardada ja, sem a prova leve: se a app fechar agora, so falta essa.
                        let tx = c.unchecked_transaction()?;
                        prekeys::save_pow_nonce(&tx, n)?;
                        st::kv_set(&tx, KV_NEXT, &n.wrapping_add(1).to_be_bytes())?;
                        tx.commit()?;
                        (n, None)
                    }
                    pow::Search::Stopped(n) => {
                        st::kv_set(&c, KV_NEXT, &n.to_be_bytes())?;
                        return Ok(false);
                    }
                }
            }
        };
        if light.is_some_and(|l| pow::pow_light_verify(&signing, nonce, l, pow::POW_BIGGER_LIGHT_BITS).is_some()) {
            return Ok(true);
        }
        let Some(light) = pow::pow_light_search(&signing, nonce, pow::POW_BIGGER_LIGHT_BITS, threads, &job.stop) else {
            return Ok(false);
        };
        prekeys::save_pow(&*self.lock()?, nonce, light)?;
        Ok(true)
    }
}

/// Motivo do `Error` do relay a quem ainda la nao tem a conta. A app chama `registration_missing`.
#[uniffi::export]
pub fn relay_not_registered_reason() -> String {
    "conta sem registo no relay".to_string()
}

/// O relay so tem lugar para quem fizer uma prova maior ("prova de trabalho maior: 10"): os bits que
/// pede. `None`: o motivo e outro.
#[uniffi::export]
pub fn relay_bigger_proof_bits(reason: String) -> Option<u32> {
    let bits = reason.strip_prefix("prova de trabalho maior: ")?.parse().ok()?;
    (1..=MAX_PROOF_BITS).contains(&bits).then_some(bits)
}

/// Um relay que respondeu que nao tem lugar para a conta. `bits`: a prova maior que pediu, ou
/// `None` se nao aceita mesmo contas novas.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RelayWithoutRoom {
    pub name: String,
    pub bits: Option<u32>,
}

/// Onde tentar registar a seguir. `bits`: com a prova normal (`None`) ou depois de fazer uma maior.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RegisterAt {
    pub name: String,
    pub bits: Option<u32>,
}

/// CONTA SEM LUGAR: o relay seguinte de `order` (de `relay_order_for_new_account`) a que ainda nao
/// se perguntou. Depois de perguntar a todos, o que pediu a prova mais pequena. `None`: nenhum
/// aceita contas novas.
#[uniffi::export]
pub fn relay_next_to_register(order: Vec<String>, asked: Vec<RelayWithoutRoom>) -> Option<RegisterAt> {
    if let Some(name) = order.iter().find(|n| asked.iter().all(|a| a.name != **n)) {
        return Some(RegisterAt { name: name.clone(), bits: None });
    }
    // So conta a ultima resposta de cada relay: um que pediu uma prova e depois a recusou nao tem lugar.
    // `min_by_key` fica com o primeiro dos iguais: a ordem da lista desempata.
    let last = order.iter().filter_map(|n| asked.iter().rev().find(|a| a.name == *n));
    last.filter(|a| a.bits.is_some()).min_by_key(|a| a.bits).map(|a| RegisterAt { name: a.name.clone(), bits: a.bits })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pace::RetryPace;

    fn client(name: &str) -> (Arc<QtClient>, String) {
        let p = format!("/tmp/qt_registo_{name}_{}.sqlite", std::process::id());
        let _ = std::fs::remove_file(&p);
        (QtClient::open(p.clone(), vec![4; 32]).unwrap(), p)
    }

    fn body(c: &QtClient) -> serde_json::Value {
        let r = c.relay_request_register_bundle(c.publishable_bundle().unwrap()).unwrap();
        serde_json::from_slice::<serde_json::Value>(&r).unwrap()["RegisterPreKeyBundle"].clone()
    }

    #[test]
    fn falta_registar_ate_o_relay_confirmar() {
        let (c, path) = client("falta");
        assert_eq!(c.registration_state().unwrap(), RegistrationState::Done, "sem conta nao falta nada");
        assert!(!c.registration_missing().unwrap());
        c.create_identity().unwrap();
        assert_eq!(c.registration_state().unwrap(), RegistrationState::New);
        assert!(!c.registration_missing().unwrap(), "ja se sabia: nao volta a comecar");
        let first = body(&c);
        assert_eq!(first["pow_max"], MAX_PROOF_BITS);
        // Fechar a app nao apaga a marca, e a tentativa seguinte leva o mesmo lote de prekeys.
        drop(c);
        let c = QtClient::open(path, vec![4; 32]).unwrap();
        assert_eq!(c.registration_state().unwrap(), RegistrationState::New);
        let again = body(&c);
        assert_eq!((&again["pow"], &again["pow_light"]), (&first["pow"], &first["pow_light"]));
        assert_eq!(again["one_time_pre_keys"], first["one_time_pre_keys"]);
        c.registration_confirmed().unwrap();
        assert_eq!(c.registration_state().unwrap(), RegistrationState::Done);
        // Renovar o registo: sem `pow_max` e sem repetir o lote.
        let renewal = body(&c);
        assert!(renewal.get("pow_max").is_none() && renewal.get("one_time_pre_keys").is_none());
        // Uma conta que o relay diz nao ter.
        assert!(c.registration_missing().unwrap() && !c.registration_missing().unwrap());
        assert_eq!(c.registration_state().unwrap(), RegistrationState::Missing);
        assert_eq!(body(&c)["pow_max"], MAX_PROOF_BITS);
    }

    #[test]
    fn prova_maior_guarda_se_para_se_e_continua() {
        let (c, _) = client("prova");
        let id = c.create_identity().unwrap();
        let signing: [u8; 32] = id.signing_public.try_into().unwrap();
        // Parada antes de comecar: fica onde continuar e o registo normal nao muda.
        let stopped = ProofJob::new();
        stopped.cancel();
        assert!(!c.bigger_proof(8, stopped.clone()).unwrap());
        let next = prekeys::get_u64(&c.lock().unwrap(), KV_NEXT).unwrap();
        assert!(next.is_some());

        assert!(c.bigger_proof(8, ProofJob::new()).unwrap());
        let sent = body(&c);
        let (n, light) = (sent["pow"].as_u64().unwrap(), sent["pow_light"].as_u64().unwrap());
        assert!(pow::pow_verify(&signing, n, 8) && n >= next.unwrap());
        assert!(pow::pow_light_verify(&signing, n, light, pow::POW_BIGGER_LIGHT_BITS).is_some());
        // Ja chega: nao calcula nada (nem com o calculo parado).
        assert!(c.bigger_proof(8, stopped.clone()).unwrap());
        assert_eq!(body(&c)["pow"], n);
        // Pedem mais: continua a partir desta, e ate acabar vai a que ja havia.
        let more = pow::pow_bits(&signing, n).unwrap() + 1;
        if more <= MAX_PROOF_BITS {
            assert!(!c.bigger_proof(more, stopped).unwrap());
            assert_eq!(prekeys::get_u64(&c.lock().unwrap(), KV_NEXT).unwrap(), Some(n + 1));
            assert_eq!(body(&c)["pow"], n);
        }
        assert!(c.bigger_proof(MAX_PROOF_BITS + 1, ProofJob::new()).is_err());
    }

    #[test]
    fn primeiro_todos_e_depois_a_prova_mais_pequena() {
        let order: Vec<String> = ["a", "b", "c"].map(String::from).to_vec();
        let no = |name: &str, bits| RelayWithoutRoom { name: name.into(), bits };
        let at = |name: &str, bits| Some(RegisterAt { name: name.into(), bits });
        let next = |asked: &[RelayWithoutRoom]| relay_next_to_register(order.clone(), asked.to_vec());
        assert_eq!(next(&[]), at("a", None));
        assert_eq!(next(&[no("a", Some(9))]), at("b", None), "ainda ha a quem perguntar");
        assert_eq!(next(&[no("b", None), no("a", Some(11))]), at("c", None));
        assert_eq!(next(&[no("a", Some(11)), no("b", None), no("c", Some(9))]), at("c", Some(9)));
        assert_eq!(next(&[no("a", Some(9)), no("b", Some(9)), no("c", Some(9))]), at("a", Some(9)));
        assert_eq!(next(&[no("a", None), no("b", None), no("c", None)]), None);
        // O mesmo relay passou a pedir mais: vale a ultima resposta.
        assert_eq!(next(&[no("a", Some(9)), no("b", Some(10)), no("c", None), no("a", Some(12))]), at("b", Some(10)));
        assert_eq!(next(&[no("a", Some(9)), no("b", None), no("c", None), no("a", None)]), None, "a prova ja nao lhe serve");
    }

    #[derive(Debug, PartialEq)]
    enum Passo {
        /// Um pedido de registo a este relay, com a prova normal ou com uma destes bits.
        Pede(&'static str, Option<u32>),
        Espera(u64),
    }

    /// O registo como as apps o fazem, com dois relays e `rounds` rondas. Mudar de relay comeca outro
    /// ciclo; `waits` fica de fora dele. `answer`: os bits que o relay pede a quem traz esta prova.
    fn rondas(waits: &RetryPace, rounds: usize, answer: fn(&str, Option<u32>) -> Option<u32>) -> Vec<Passo> {
        let relays = ["a", "b"];
        let order: Vec<String> = relays.map(String::from).to_vec();
        let (mut steps, mut asked, mut home, mut proof, mut done) = (vec![], vec![], "a", None, 0);
        while done < rounds {
            // Um ciclo, no relay da conta.
            loop {
                assert!(steps.len() < 200, "rondas sem espera: {:?}", &steps[..10]);
                steps.push(Passo::Pede(home, proof));
                asked.push(RelayWithoutRoom { name: home.into(), bits: answer(home, proof) });
                let Some(next) = relay_next_to_register(order.clone(), asked.clone()) else {
                    asked.clear();
                    steps.push(Passo::Espera(waits.failed()));
                    done += 1;
                    if done == rounds {
                        break;
                    }
                    continue;
                };
                proof = proof.max(next.bits);
                if next.name != home {
                    home = relays.into_iter().find(|r| *r == next.name).unwrap();
                    break;
                }
            }
        }
        steps
    }

    fn esperas(steps: &[Passo]) -> Vec<u64> {
        steps.iter().filter_map(|p| if let Passo::Espera(ms) = p { Some(*ms) } else { None }).collect()
    }

    /// 3 s, 6 s, 12 s... ate 1 minuto, com 30 % de acaso.
    fn a_crescer(waits: &[u64]) {
        for (ms, base) in waits.iter().zip([3_000u64, 6_000, 12_000, 24_000, 48_000, 60_000, 60_000, 60_000]) {
            assert!((base * 7 / 10..=base * 13 / 10).contains(ms), "{waits:?}");
        }
    }

    #[test]
    fn sem_lugar_em_dois_relays_as_esperas_crescem_entre_rondas() {
        // Fechados a contas novas: cada ronda pergunta aos dois, seguidos, e so depois espera.
        let waits = RetryPace::new();
        let steps = rondas(&waits, 8, |_, _| None);
        assert_eq!(steps.len(), 8 * 3);
        for (i, round) in steps.chunks(3).enumerate() {
            let (first, second) = if i % 2 == 0 { ("a", "b") } else { ("b", "a") };
            assert_eq!(round[..2], [Passo::Pede(first, None), Passo::Pede(second, None)]);
        }
        a_crescer(&esperas(&steps));
        // Outra rede, a app voltou ao ecra ou "Tentar de novo".
        waits.reset();
        a_crescer(&esperas(&rondas(&waits, 3, |_, _| None)));

        // Pedem uma prova maior e, com ela feita, ja nao ha lugar: a ronda acaba na mesma.
        let waits = RetryPace::new();
        let steps = rondas(&waits, 8, |name, proof| match (name, proof) {
            ("a", None) => Some(9),
            ("b", None | Some(9)) => Some(10),
            _ => None,
        });
        assert_eq!(steps[..4], [Passo::Pede("a", None), Passo::Pede("b", None), Passo::Pede("a", Some(9)), Passo::Pede("b", Some(10))]);
        assert_eq!(steps.len(), 4 + 7 * 2 + 8, "nas rondas seguintes, um pedido a cada relay");
        a_crescer(&esperas(&steps));
    }

    #[test]
    fn motivos_do_relay() {
        assert_eq!(relay_bigger_proof_bits("prova de trabalho maior: 10".into()), Some(10));
        for other in ["prova de trabalho maior", "prova de trabalho maior: 15", "prova de trabalho maior: x", "relay sem contas novas"] {
            assert_eq!(relay_bigger_proof_bits(other.into()), None);
        }
    }
}
