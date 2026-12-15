//! The work of one gateway generation.
//!
//! A generation is one run of the gateway from bind to stop. Every request it
//! admits and every tool call it detaches is counted in its [`Scope`], so the
//! supervisor can end the generation in three steps: close admission, give
//! the work a bound to finish, then cancel what is left and wait until none of
//! it remains. Only then is the generation stopped: no request of it can still
//! act, and the next generation starts with state of its own.

use std::future::Future;
use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, WaitForCancellationFuture};
use tokio_util::task::task_tracker::TaskTrackerToken;
use tokio_util::task::TaskTracker;

/// The requests and detached calls of one gateway generation.
#[derive(Debug, Clone, Default)]
pub struct Scope {
    tracker: TaskTracker,
    cancel: CancellationToken,
}

/// One admitted piece of work: held while it runs, and counted until dropped.
#[derive(Debug)]
pub struct Admitted {
    _token: TaskTrackerToken,
}

impl Scope {
    /// An open scope with no work in it.
    pub fn new() -> Self {
        Self::default()
    }

    /// Admit a piece of work, or `None` once the scope is closed.
    pub fn admit(&self) -> Option<Admitted> {
        // The token is taken first, so work admitted as the scope closes is
        // counted and the waiter sees it end.
        let token = self.tracker.token();
        if self.tracker.is_closed() {
            return None;
        }
        Some(Admitted { _token: token })
    }

    /// Run `work` as a task of this scope. It ends early, dropped at its next
    /// await, when the scope is cancelled.
    pub fn spawn<F>(&self, work: F) -> JoinHandle<()>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        let cancel = self.cancel.clone();
        self.tracker.spawn(async move {
            tokio::select! {
                biased;
                () = cancel.cancelled() => {}
                () = work => {}
            }
        })
    }

    /// Stop admitting work. Work already admitted keeps running.
    pub fn close(&self) {
        self.tracker.close();
    }

    /// Wait until the scope is closed and its work has ended.
    pub async fn wait(&self) {
        self.tracker.wait().await;
    }

    /// Wait up to `within` for the work to end; `true` when none is left.
    /// The scope must be closed, or this only times out.
    pub async fn drain(&self, within: Duration) -> bool {
        tokio::time::timeout(within, self.tracker.wait())
            .await
            .is_ok()
    }

    /// Tell the work that remains to end.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// Completes when the scope is cancelled.
    pub fn cancelled(&self) -> WaitForCancellationFuture<'_> {
        self.cancel.cancelled()
    }

    /// How many pieces of work are in the scope now.
    pub fn len(&self) -> usize {
        self.tracker.len()
    }

    /// Whether the scope holds no work now.
    pub fn is_empty(&self) -> bool {
        self.tracker.is_empty()
    }

    /// Whether admission is closed.
    pub fn is_closed(&self) -> bool {
        self.tracker.is_closed()
    }
}
