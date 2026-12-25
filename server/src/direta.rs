//! Entrega direta: mensagens para quem esta ligado, sem passarem pelo disco.
//!
//! Com muito movimento, gravar cada mensagem e apaga-la uns milissegundos depois era mais de um
//! terco do trabalho do relay. Se o destinatario esta ligado e com a fila vazia, a mensagem fica em
//! memoria e so vai para a fila se ele nao a confirmar dentro de `BaseConfig::direta`.
//!
//! Quem envia so recebe o `Ack` com a mensagem confirmada pelo destinatario ou gravada. Se o relay
//! parar a meio, quem envia nao teve resposta e volta a enviar: nada se perde em silencio.

use crate::contas::Id;
use crate::filas;
use crate::store::QueuedMessage;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// Os ids daqui comecam aqui: nunca se confundem com os de `filas.db`.
const PRIMEIRO_ID: u64 = 1 << 62;
/// Mensagens em memoria: por conta, vindas de outros relays (cada uma ocupa uma pergunta dele) e
/// bytes ao todo. Acima disto vai para o disco, como sempre.
const MAX_POR_CONTA: usize = 8;
const MAX_DE_PARES: usize = 32;
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// Quanto tempo se aceita uma confirmacao atrasada de uma mensagem que entretanto foi gravada.
const TARDIAS: Duration = Duration::from_secs(120);

struct Nota {
    id: u64,
    selo: Vec<u8>,
    corpo: Vec<u8>,
    de_par: bool,
    confirmada: oneshot::Sender<()>,
}

/// O que e feito de uma mensagem que nao foi confirmada a tempo.
enum Estado {
    AGravar,
    /// Confirmada enquanto se gravava: falta tira-la da fila.
    Confirmada,
    /// Na fila, com este id.
    Gravada(u64),
}

#[derive(Default)]
struct Dentro {
    notas: HashMap<Id, Vec<Nota>>,
    tardias: HashMap<u64, (Id, Instant, Estado)>,
    /// Contas a espera da resposta a um envio: so confirmam depois dele, e duas a escrever uma a
    /// outra ficavam as duas paradas.
    ocupadas: HashMap<Id, u32>,
    bytes: usize,
    de_pares: usize,
    seguinte: u64,
    /// Mensagens neste segundo, e se no anterior foram muitas.
    ritmo: Option<(Instant, u32)>,
    muitas: bool,
    limpas: Option<Instant>,
}

impl Dentro {
    /// Tira uma mensagem da memoria.
    fn tirar(&mut self, conta: &Id, id: u64) -> Option<Nota> {
        let notas = self.notas.get_mut(conta)?;
        let nota = notas.remove(notas.iter().position(|n| n.id == id)?);
        if notas.is_empty() {
            self.notas.remove(conta);
        }
        self.bytes -= nota.selo.len() + nota.corpo.len();
        self.de_pares -= nota.de_par as usize;
        Some(nota)
    }

    fn contar(&mut self, desde: u32, agora: Instant) {
        let (inicio, n) = self.ritmo.get_or_insert((agora, 0));
        *n = n.saturating_add(1);
        let passou = agora.saturating_duration_since(*inicio);
        if passou >= Duration::from_secs(1) {
            self.muitas = f64::from(*n) / passou.as_secs_f64() >= f64::from(desde);
            self.ritmo = Some((agora, 0));
        }
    }
}

/// O que aconteceu a uma confirmacao de um id daqui.
pub(crate) enum Confirmacao {
    Saiu,
    /// Ja esta na fila, com este id.
    NaFila(u64),
    Desconhecida,
}

pub(crate) struct Direta {
    espera: Duration,
    /// Mensagens por segundo a partir das quais compensa.
    desde: u32,
    dentro: Mutex<Dentro>,
}

impl Direta {
    pub(crate) fn nova(espera: Duration, desde: u32) -> Self {
        // A hora entra no id para nao se repetirem depois de um arranque.
        let hora = crate::store::now_ms() & ((1 << 41) - 1);
        Self { espera, desde, dentro: Mutex::new(Dentro { seguinte: PRIMEIRO_ID | (hora << 20), ..Default::default() }) }
    }

    fn dentro(&self) -> MutexGuard<'_, Dentro> {
        self.dentro.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// E um id daqui (e nao de `filas.db`)?
    pub(crate) fn e_daqui(id: u64) -> bool {
        id >= PRIMEIRO_ID
    }

    /// Mais uma mensagem a passar no relay. Verdadeiro: ha movimento que chegue para compensar.
    pub(crate) fn compensa(&self) -> bool {
        if self.espera.is_zero() {
            return false;
        }
        let mut d = self.dentro();
        d.contar(self.desde, Instant::now());
        d.muitas || self.desde == 0
    }

    /// Esta conta esta a enviar, ate se largar o que isto devolve.
    pub(crate) fn a_enviar(self: &Arc<Self>, conta: Id) -> Ocupada {
        *self.dentro().ocupadas.entry(conta.clone()).or_default() += 1;
        Ocupada { direta: self.clone(), conta }
    }

    /// Poe a mensagem em memoria para `conta`. `None`: nao cabe, vai para a fila.
    pub(crate) fn por(self: &Arc<Self>, conta: &Id, selo: &[u8], corpo: &[u8], de_par: bool) -> Option<Posta> {
        let mut d = self.dentro();
        let bytes = selo.len() + corpo.len();
        let cheia = d.notas.get(conta).is_some_and(|n| n.len() >= MAX_POR_CONTA);
        if cheia || d.bytes + bytes > MAX_BYTES || (de_par && d.de_pares >= MAX_DE_PARES) || d.ocupadas.contains_key(conta) {
            return None;
        }
        let id = d.seguinte;
        d.seguinte += 1;
        d.bytes += bytes;
        d.de_pares += de_par as usize;
        let (confirmada, espera) = oneshot::channel();
        d.notas.entry(conta.clone()).or_default().push(Nota { id, selo: selo.to_vec(), corpo: corpo.to_vec(), de_par, confirmada });
        Some(Posta { direta: self.clone(), conta: conta.clone(), id, espera })
    }

    /// As mensagens em memoria desta conta, sem as tirar: ate `max_bytes` estimados, pelo menos uma.
    pub(crate) fn proximas(&self, conta: &Id, max_bytes: usize) -> Vec<QueuedMessage> {
        let d = self.dentro();
        let (mut out, mut soma) = (Vec::new(), 0);
        for n in d.notas.get(conta).into_iter().flatten() {
            soma += filas::estimado(n.selo.len() + n.corpo.len());
            if !out.is_empty() && soma > max_bytes {
                break;
            }
            out.push(QueuedMessage { id: n.id, sealed_from: n.selo.clone(), ciphertext: n.corpo.clone() });
        }
        out
    }

    /// `conta` confirmou esta mensagem.
    pub(crate) fn confirmar(&self, conta: &Id, id: u64) -> Confirmacao {
        let mut d = self.dentro();
        if let Some(nota) = d.tirar(conta, id) {
            let _ = nota.confirmada.send(());
            return Confirmacao::Saiu;
        }
        match d.tardias.get_mut(&id) {
            Some((c, _, estado)) if c == conta => match *estado {
                Estado::Gravada(na_fila) => {
                    d.tardias.remove(&id);
                    Confirmacao::NaFila(na_fila)
                }
                Estado::AGravar => {
                    *estado = Estado::Confirmada;
                    Confirmacao::Saiu
                }
                Estado::Confirmada => Confirmacao::Desconhecida,
            },
            _ => Confirmacao::Desconhecida,
        }
    }

    /// A gravacao de uma mensagem que nao foi confirmada a tempo acabou. So na thread do escritor.
    pub(crate) fn gravada(&self, id: u64, na_fila: Option<u64>) {
        let mut d = self.dentro();
        match (d.tardias.get_mut(&id), na_fila) {
            (Some((_, _, estado @ Estado::AGravar)), Some(n)) => *estado = Estado::Gravada(n),
            (Some((_, _, Estado::AGravar)), None) => {
                d.tardias.remove(&id);
            }
            _ => {}
        }
    }

    /// Foi confirmada enquanto se gravava?
    pub(crate) fn confirmada_a_gravar(&self, id: u64) -> bool {
        let mut d = self.dentro();
        let sim = matches!(d.tardias.get(&id), Some((_, _, Estado::Confirmada)));
        if sim {
            d.tardias.remove(&id);
        }
        sim
    }
}

/// Uma mensagem em memoria. Se for largada (quem enviou desligou-se) sai dela: nao teve resposta.
pub(crate) struct Posta {
    direta: Arc<Direta>,
    conta: Id,
    pub(crate) id: u64,
    espera: oneshot::Receiver<()>,
}

impl Posta {
    /// O destinatario confirmou-a a tempo?
    pub(crate) async fn confirmada(&mut self) -> bool {
        matches!(tokio::time::timeout(self.direta.espera, &mut self.espera).await, Ok(Ok(())))
    }

    /// Passou o tempo: a mensagem vai ser gravada. Falso: foi confirmada mesmo agora.
    pub(crate) fn a_gravar(&self) -> bool {
        let mut d = self.direta.dentro();
        if d.tirar(&self.conta, self.id).is_none() {
            return false;
        }
        let agora = Instant::now();
        if d.limpas.is_none_or(|t| agora.saturating_duration_since(t) >= TARDIAS / 4) {
            d.limpas = Some(agora);
            d.tardias.retain(|_, (_, desde, _)| agora.saturating_duration_since(*desde) < TARDIAS);
        }
        d.tardias.insert(self.id, (self.conta.clone(), agora, Estado::AGravar));
        true
    }
}

impl Drop for Posta {
    fn drop(&mut self) {
        self.direta.dentro().tirar(&self.conta, self.id);
    }
}

pub(crate) struct Ocupada {
    direta: Arc<Direta>,
    conta: Id,
}

impl Drop for Ocupada {
    fn drop(&mut self) {
        let mut d = self.direta.dentro();
        if let Some(n) = d.ocupadas.get_mut(&self.conta) {
            *n -= 1;
            if *n == 0 {
                d.ocupadas.remove(&self.conta);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::limits::UserSlot;
    use crate::store::{Entrada, Sender, Store};
    use crate::waiters::Waiter;

    fn redis() -> String {
        std::env::var("REDIS_URL").unwrap_or_else(|_| "redis://127.0.0.1:6379".into())
    }

    /// Um relay em que a entrega direta vale sempre, uma conta com a fila lida (vazia) e a ligacao dela.
    async fn relay(nome: &str, n: u8) -> (Arc<Store>, String, UserSlot) {
        let prefixo = format!("direta-{nome}-{}", std::process::id());
        let dir = std::env::temp_dir().join(&prefixo);
        let mut cfg = crate::base::BaseConfig::new(&dir, crate::base::Chave::nova([n; 32]));
        (cfg.min_livre_bytes, cfg.direta, cfg.direta_desde) = (0, Duration::from_millis(150), 0);
        let s = Store::abrir(&redis(), &prefixo, cfg).await.unwrap();
        // Os ficheiros ja estao abertos: a pasta sai ja, e nao fica nada para tras.
        let _ = std::fs::remove_dir_all(&dir);
        let id = format!("{n:02x}").repeat(32);
        s.register_bundle(id.clone(), vec![1; 10]).await.unwrap();
        assert!(s.peek_messages(&id, 40_000).await.unwrap().is_empty());
        let (slot, _) = UserSlot::register(&id, 8);
        slot.set_registered(true);
        (Arc::new(s), id, slot)
    }

    async fn ultimo_id(s: &Store) -> i64 {
        s.disco.filas.ler(|c| Ok(filas::ultimo_id(c)?)).await.unwrap()
    }

    #[tokio::test]
    async fn quem_esta_ligado_recebe_sem_passar_pelo_disco() {
        let (s, id, _slot) = relay("ligado", 0xd1).await;
        let antes = ultimo_id(&s).await;
        let espera = Waiter::register(&id);
        let (s2, id2) = (s.clone(), id.clone());
        let envio = tokio::spawn(async move { s2.entregar(Sender::Registered, &id2, &[1], &[7; 20], false, false).await });
        espera.notify().notified().await;
        let m = s.peek_messages(&id, 40_000).await.unwrap();
        assert_eq!(m[0].ciphertext, vec![7; 20]);
        assert!(!envio.is_finished(), "so se responde a quem enviou depois da confirmacao");
        assert_eq!(s.ack_messages_ids(&id, &[m[0].id]).await.unwrap(), vec![m[0].id]);
        assert!(matches!(envio.await.unwrap(), Ok(Entrada::Entregue)));
        assert!(s.peek_messages(&id, 40_000).await.unwrap().is_empty());
        assert_eq!(ultimo_id(&s).await, antes, "nada foi gravado");
    }

    #[tokio::test]
    async fn sem_confirmacao_vai_para_a_fila_e_a_atrasada_ainda_vale() {
        let (s, id, _slot) = relay("atrasada", 0xd2).await;
        let espera = Waiter::register(&id);
        let (s2, id2) = (s.clone(), id.clone());
        let envio = tokio::spawn(async move { s2.entregar(Sender::Registered, &id2, &[1], &[8; 20], false, false).await });
        espera.notify().notified().await;
        let primeira = s.peek_messages(&id, 40_000).await.unwrap()[0].id;
        let Ok(Entrada::NaFila { id: na_fila, avisada: true }) = envio.await.unwrap() else { panic!("devia estar gravada") };
        let m = s.peek_messages(&id, 40_000).await.unwrap();
        assert_eq!((m.len(), m[0].id, m[0].ciphertext.clone()), (1, na_fila, vec![8; 20]));
        assert_eq!(s.ack_messages_ids(&id, &[primeira]).await.unwrap(), vec![na_fila]);
        assert!(s.peek_messages(&id, 40_000).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn o_que_nao_pode_esperar_grava_se_logo() {
        let (s, id, slot) = relay("logo", 0xd3).await;
        let _espera = Waiter::register(&id);
        let gravada = |r| matches!(r, Ok(Entrada::NaFila { avisada: false, .. }));
        async fn esvaziar(s: &Store, id: &str) {
            let ids: Vec<u64> = s.peek_messages(id, 40_000).await.unwrap().iter().map(|m| m.id).collect();
            assert_eq!(s.ack_messages(id, &ids).await.unwrap(), 1);
        }
        // Envios seguidos; quem envia por verificar; destinatario a meio de um envio; desligado.
        assert!(gravada(s.entregar(Sender::Registered, &id, &[], &[1], false, true).await));
        // Com uma mensagem na fila, a seguinte vai para tras dela.
        assert!(gravada(s.entregar(Sender::Registered, &id, &[], &[2], false, false).await));
        let m = s.peek_messages(&id, 40_000).await.unwrap();
        assert_eq!(m.iter().map(|m| m.ciphertext[0]).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(s.ack_messages(&id, &[m[0].id, m[1].id]).await.unwrap(), 2);
        assert!(gravada(s.entregar(Sender::Check(&id), &id, &[], &[3], false, false).await));
        esvaziar(&s, &id).await;
        let a_enviar = s.a_enviar(&id);
        assert!(gravada(s.entregar(Sender::Registered, &id, &[], &[4], false, false).await));
        esvaziar(&s, &id).await;
        drop((a_enviar, slot));
        assert!(gravada(s.entregar(Sender::Registered, &id, &[], &[5], false, false).await));
    }

    #[tokio::test]
    async fn quem_envia_desliga_se_a_meio_e_a_memoria_fica_limpa() {
        let d = Arc::new(Direta::nova(Duration::from_secs(5), 0));
        let conta = Id::Bytes([1; 32]);
        let posta = d.por(&conta, &[1], &[2; 10], true).unwrap();
        assert_eq!(d.proximas(&conta, 40_000).len(), 1);
        drop(posta);
        let dentro = d.dentro();
        assert!(dentro.notas.is_empty());
        assert_eq!((dentro.bytes, dentro.de_pares), (0, 0));
    }

    /// Confirmada enquanto se gravava: quem envia tem de a tirar da fila.
    #[test]
    fn confirmada_enquanto_se_grava() {
        let d = Arc::new(Direta::nova(Duration::from_secs(5), 0));
        let conta = Id::Bytes([2; 32]);
        let posta = d.por(&conta, &[], &[2; 10], false).unwrap();
        assert!(posta.a_gravar());
        assert!(matches!(d.confirmar(&Id::Bytes([3; 32]), posta.id), Confirmacao::Desconhecida), "de outra conta nao conta");
        assert!(matches!(d.confirmar(&conta, posta.id), Confirmacao::Saiu));
        d.gravada(posta.id, Some(7));
        assert!(d.confirmada_a_gravar(posta.id));
        assert!(!d.confirmada_a_gravar(posta.id));
        assert!(d.dentro().tardias.is_empty());
    }

    #[test]
    fn a_memoria_tem_limites() {
        let d = Arc::new(Direta::nova(Duration::from_secs(5), 0));
        let conta = Id::Bytes([4; 32]);
        let postas: Vec<_> = (0..MAX_POR_CONTA).map(|_| d.por(&conta, &[], &[1], false).unwrap()).collect();
        assert!(d.por(&conta, &[], &[1], false).is_none());
        drop(postas);
        let pares: Vec<_> = (0..MAX_DE_PARES as u8).map(|n| d.por(&Id::Bytes([n; 32]), &[], &[1], true).unwrap()).collect();
        assert!(d.por(&conta, &[], &[1], true).is_none());
        assert!(d.por(&conta, &[], &[1], false).is_some());
        drop(pares);
    }
}
