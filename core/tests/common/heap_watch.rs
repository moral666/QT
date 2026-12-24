//! Para testes: ve se um bloco de memoria devolvido ao sistema ainda leva um segredo.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::SeqCst};

const MAX: usize = 8;
static SECRETS: [[AtomicU8; 32]; MAX] = [const { [const { AtomicU8::new(0) }; 32] }; MAX];
static WATCHED: AtomicUsize = AtomicUsize::new(0);
static LEFT_BEHIND: AtomicUsize = AtomicUsize::new(0);

struct HeapWatch;

// Sem `realloc` proprio: o de origem copia para um bloco novo e devolve o antigo por `dealloc`.
unsafe impl GlobalAlloc for HeapWatch {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // A zeros: o que se ve num bloco devolvido foi mesmo escrito la.
        System.alloc_zeroed(layout)
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        let n = WATCHED.load(SeqCst);
        if n > 0 && layout.size() >= 32 {
            let block = std::slice::from_raw_parts(ptr, layout.size());
            for s in &SECRETS[..n] {
                let first = s[0].load(SeqCst);
                if block.windows(32).any(|w| w[0] == first && w.iter().zip(s).all(|(a, b)| *a == b.load(SeqCst))) {
                    LEFT_BEHIND.fetch_add(1, SeqCst);
                }
            }
        }
        System.dealloc(ptr, layout)
    }
}

#[global_allocator]
static HEAP: HeapWatch = HeapWatch;

/// Corre `f` e diz quantos blocos foram devolvidos com algum destes segredos.
pub fn left_behind<T>(secrets: &[[u8; 32]], f: impl FnOnce() -> T) -> usize {
    assert!(secrets.len() <= MAX);
    for (slot, s) in SECRETS.iter().zip(secrets) {
        slot.iter().zip(s).for_each(|(a, b)| a.store(*b, SeqCst));
    }
    LEFT_BEHIND.store(0, SeqCst);
    WATCHED.store(secrets.len(), SeqCst);
    drop(f());
    WATCHED.store(0, SeqCst);
    LEFT_BEHIND.load(SeqCst)
}
