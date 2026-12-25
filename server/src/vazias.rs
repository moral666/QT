//! Contas com a fila vazia de certeza, em memoria.
//!
//! Cada app ligada pergunta se ha mensagens de 25 em 25 segundos e depois de cada uma que recebe.
//! Quase sempre nao ha nada, e ir perguntar isso ao disco era boa parte do trabalho do relay.
//!
//! So se poe aqui uma conta quando o disco disse que a fila esta vazia. Na duvida nao esta ca, e
//! le-se o disco: uma conta a mais aqui era uma mensagem por entregar. Por isso quem tira uma conta
//! daqui (`entrou`) e a thread do escritor, logo a seguir ao COMMIT, mesmo que a ligacao de quem
//! enviou ja tenha caido.

use crate::contas::Id;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, MutexGuard};

const GAVETAS: usize = 64;
/// Contas por gaveta. Uma gaveta cheia recomeca do zero (volta-se a ler o disco).
const MAX_POR_GAVETA: usize = 2000;

#[derive(Default)]
struct Gaveta {
    vazias: HashSet<Id>,
    /// Mensagens que entraram nas contas desta gaveta. Se mudou enquanto se lia o disco, o que se
    /// leu pode ja nao ser verdade.
    entradas: u64,
}

pub(crate) struct Vazias(Vec<Mutex<Gaveta>>);

impl Default for Vazias {
    fn default() -> Self {
        Self((0..GAVETAS).map(|_| Mutex::default()).collect())
    }
}

impl Vazias {
    fn gaveta(&self, id: &Id) -> MutexGuard<'_, Gaveta> {
        let mut h = std::hash::DefaultHasher::new();
        id.hash(&mut h);
        self.0[(h.finish() % GAVETAS as u64) as usize].lock().unwrap_or_else(|e| e.into_inner())
    }

    /// `None`: a fila esta vazia de certeza. Senao e preciso ler o disco, e o numero devolvido vai
    /// para `li_vazia`.
    pub(crate) fn ver(&self, id: &Id) -> Option<u64> {
        let g = self.gaveta(id);
        (!g.vazias.contains(id)).then_some(g.entradas)
    }

    /// O disco disse que a fila esta vazia. So vale se nada entrou desde o `ver`.
    pub(crate) fn li_vazia(&self, id: Id, entradas: u64) {
        let mut g = self.gaveta(&id);
        if g.entradas == entradas {
            Self::por(&mut g, id);
        }
    }

    /// Uma confirmacao tirou a ultima mensagem. So na thread do escritor, depois do COMMIT: ai
    /// nenhuma mensagem pode ter entrado entretanto.
    pub(crate) fn ficou_vazia(&self, id: Id) {
        Self::por(&mut self.gaveta(&id), id);
    }

    /// Entrou (ou pode ter entrado) uma mensagem. So na thread do escritor, depois do COMMIT.
    pub(crate) fn entrou(&self, id: &Id) {
        let mut g = self.gaveta(id);
        g.entradas += 1;
        g.vazias.remove(id);
    }

    /// Esquece tudo: mexeu-se nas filas por outro lado.
    pub(crate) fn esquecer(&self) {
        for g in &self.0 {
            let mut g = g.lock().unwrap_or_else(|e| e.into_inner());
            g.entradas += 1;
            g.vazias.clear();
        }
    }

    fn por(g: &mut Gaveta, id: Id) {
        if g.vazias.len() >= MAX_POR_GAVETA {
            g.vazias.clear();
        }
        g.vazias.insert(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conta(n: u8) -> Id {
        Id::Bytes([n; 32])
    }

    #[test]
    fn so_conta_como_vazia_o_que_o_disco_disse() {
        let v = Vazias::default();
        let vez = v.ver(&conta(1)).expect("ainda ninguem leu o disco");
        v.li_vazia(conta(1), vez);
        assert_eq!(v.ver(&conta(1)), None);
        assert!(v.ver(&conta(2)).is_some());
        v.entrou(&conta(1));
        assert!(v.ver(&conta(1)).is_some());
    }

    /// Leu-se o disco, entrou uma mensagem, e so depois chega o resultado da leitura.
    #[test]
    fn uma_leitura_antiga_nao_esconde_uma_mensagem_nova() {
        let v = Vazias::default();
        let vez = v.ver(&conta(1)).unwrap();
        v.entrou(&conta(1));
        v.li_vazia(conta(1), vez);
        assert!(v.ver(&conta(1)).is_some(), "a mensagem nova ficava por entregar");
    }

    #[test]
    fn a_memoria_tem_um_limite_e_esquece_se_inteira() {
        let v = Vazias::default();
        for n in 0..(GAVETAS * MAX_POR_GAVETA * 2) as u64 {
            let mut id = [0u8; 32];
            id[..8].copy_from_slice(&n.to_be_bytes());
            v.ficou_vazia(Id::Bytes(id));
        }
        let quantas: usize = v.0.iter().map(|g| g.lock().unwrap().vazias.len()).sum();
        assert!(quantas <= GAVETAS * MAX_POR_GAVETA);
        v.ficou_vazia(conta(1));
        v.esquecer();
        assert!(v.ver(&conta(1)).is_some());
    }
}
