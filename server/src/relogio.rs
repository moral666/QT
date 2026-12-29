//! As horas, para os prazos que se contam em memoria ou em ficheiros. Os testes adiantam-nas em vez
//! de esperar; o relay nunca o faz.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Os clones andam todos juntos.
#[derive(Clone, Debug, Default)]
pub struct Relogio(Arc<AtomicU64>);

impl Relogio {
    /// Milissegundos desde 1970.
    pub fn agora_ms(&self) -> u64 {
        crate::store::now_ms() + self.0.load(Ordering::Relaxed)
    }

    /// Para medir intervalos: nao anda para tras se acertarem as horas da maquina.
    pub fn instante(&self) -> Instant {
        Instant::now() + Duration::from_millis(self.0.load(Ordering::Relaxed))
    }

    /// So para testes.
    pub fn adiantar(&self, quanto: Duration) {
        self.0.fetch_add(quanto.as_millis() as u64, Ordering::Relaxed);
    }
}
