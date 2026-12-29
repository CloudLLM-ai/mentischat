//! The gate [`Bus::close`](super::Bus::close) uses to wait for operations in
//! flight, built so that using it does not slow them down.
//!
//! Every send, pull and ack enters the gate, so a single lock would have all
//! cores writing one cache line, and throughput would stop growing with the
//! number of cores. The gate is split into shards, each on cache lines of its
//! own: an operation enters the shard of its thread, and closing passes
//! through all of them.

use parking_lot::{RwLock, RwLockReadGuard};

use super::sharded::thread_index;

/// Shards in a gate. More threads than this share shards, which costs speed,
/// never correctness.
const SHARDS: usize = 32;

/// One shard, aligned so that no two share a cache line (128 bytes covers
/// Apple silicon and the adjacent-line prefetch of x86).
#[derive(Debug, Default)]
#[repr(align(128))]
struct Shard(RwLock<()>);

/// See the [module](self) docs.
#[derive(Debug, Default)]
pub(super) struct Gate {
    shards: [Shard; SHARDS],
}

impl Gate {
    /// Enter the gate; the operation is in flight until the guard is dropped.
    ///
    /// Check the `closed` flag *after* entering: either this entry comes
    /// before [`wait_for_all`](Self::wait_for_all) reaches its shard, which
    /// then waits for it, or it comes after, and the shard's lock makes the
    /// flag set before the wait visible.
    pub(super) fn enter(&self) -> RwLockReadGuard<'_, ()> {
        self.shards[thread_index() % SHARDS].0.read()
    }

    /// Whether the shard the calling thread enters is held right now: a test
    /// asks it from inside an operation to see that it is in the gate.
    #[cfg(test)]
    pub(super) fn is_entered_here(&self) -> bool {
        self.shards[thread_index() % SHARDS].0.is_locked()
    }

    /// Wait until every operation that entered before this call has left. The
    /// caller sets its `closed` flag first, so operations that enter later
    /// see it and do nothing.
    pub(super) fn wait_for_all(&self) {
        for shard in &self.shards {
            drop(shard.0.write());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};
    use std::time::Duration;

    /// Whatever shard an operation is in, the wait does not end before it.
    #[test]
    fn the_wait_covers_operations_on_every_shard() {
        for _ in 0..SHARDS {
            let gate = Arc::new(Gate::default());
            let left = Arc::new(AtomicBool::new(false));
            let (entered, wait_entered) = mpsc::channel();
            let worker = {
                let (gate, left) = (gate.clone(), left.clone());
                std::thread::spawn(move || {
                    let guard = gate.enter();
                    entered.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(5));
                    left.store(true, Ordering::Relaxed);
                    drop(guard);
                })
            };
            wait_entered.recv().unwrap();
            gate.wait_for_all();
            assert!(left.load(Ordering::Relaxed), "the wait ended too early");
            worker.join().unwrap();
        }
    }

    /// An entry after the wait sees the flag that was set before it.
    #[test]
    fn an_operation_that_enters_after_the_wait_sees_the_flag() {
        let gate = Arc::new(Gate::default());
        let closed = Arc::new(AtomicBool::new(false));
        closed.store(true, Ordering::Relaxed);
        gate.wait_for_all();
        for _ in 0..SHARDS {
            let (gate, closed) = (gate.clone(), closed.clone());
            std::thread::spawn(move || {
                let _guard = gate.enter();
                assert!(closed.load(Ordering::Relaxed));
            })
            .join()
            .unwrap();
        }
    }
}
