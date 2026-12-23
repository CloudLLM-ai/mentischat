//! Keeps the HTTP gateway serving beside the daemon.
//!
//! One task owns the gateway's life. While the gateway is wanted it binds and
//! serves; when it fails to bind, stops on its own or panics, the task waits
//! out a backoff and starts it again, and when the operator switches it off
//! (or the daemon is stopping) it closes the listener and waits for the
//! switch to turn it on. What it is doing is published on the daemon's
//! [`GatewayLink`]. This module wraps [`super::bind`] and
//! [`super::BoundGateway::run_until`].
//!
//! A generation (one run of the gateway) owns a [`Scope`] that counts every
//! request and detached tool call. Stopping it closes admission, lets the work
//! finish within [`DRAIN_TIMEOUT`], then cancels what is left and waits until
//! none of it remains; [`GatewayState::Stopped`] is published after that, and
//! the next generation starts after it.

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::{oneshot, watch};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{sleep, timeout, Instant};

use super::scope::Scope;
use super::{bind, GatewayConfig, MAX_WAIT_MS};
use crate::client::{ClientError, Daemon, UpdatePolicy};
use crate::gateway_link::{GatewayLink, GatewayState, RetryReason, Wanted};

/// The wait before the first retry, before jitter.
pub const INITIAL_BACKOFF: Duration = Duration::from_secs(1);

/// The longest wait between attempts, before jitter.
pub const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// How long a gateway must have been serving before its next failure starts
/// the backoff over.
pub const HEALTHY_AFTER: Duration = Duration::from_secs(300);

/// The longest a start may take before it counts as a failure.
pub const LAUNCH_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the work of a gateway told to stop has to finish: the longest a
/// call may wait for mail ([`MAX_WAIT_MS`]) and a margin for the daemon's
/// answer. Work that outlasts it is cancelled.
pub const DRAIN_TIMEOUT: Duration = Duration::from_millis(MAX_WAIT_MS + 2_000);

/// How long a stopped gateway's listener has to close once its work has ended
/// before its task is aborted. Either way the listener is closed when the
/// wait ends.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The longest [`Supervisor::shutdown`] waits for the gateway to stop: the
/// drain, the listener's close and a margin.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(22);

/// The waits between attempts: the step doubles from [`INITIAL_BACKOFF`] to
/// [`MAX_BACKOFF`], and each wait is a random point between half the step and
/// the step, so no wait is shorter than half a second and a failing start can
/// never spin.
#[derive(Debug, Clone)]
pub struct Backoff {
    step: Duration,
}

impl Backoff {
    /// A backoff at its first step.
    pub const fn new() -> Self {
        Self {
            step: INITIAL_BACKOFF,
        }
    }

    /// The wait before the next attempt, placed in its range by `unit` (0 for
    /// the shortest, 1 for the longest); the step then doubles.
    pub fn next_delay(&mut self, unit: f64) -> Duration {
        let step = self.step;
        self.step = (step * 2).min(MAX_BACKOFF);
        let unit = if unit.is_finite() {
            unit.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let half = step / 2;
        half + half.mul_f64(unit)
    }

    /// Start over at the first step.
    pub fn reset(&mut self) {
        self.step = INITIAL_BACKOFF;
    }
}

impl Default for Backoff {
    fn default() -> Self {
        Self::new()
    }
}

/// A gateway that is listening.
pub struct Launched {
    /// The address it listens on.
    pub addr: SocketAddr,
    /// Tells it to stop: sending, or dropping this, starts its graceful stop.
    pub stop: oneshot::Sender<()>,
    /// Its serving task, which ends when it stops or fails.
    pub task: JoinHandle<Result<(), ClientError>>,
    /// The requests and detached calls of this run.
    pub scope: Scope,
    /// How long the work of this run has to finish once it is told to stop
    /// ([`DRAIN_TIMEOUT`] unless [`GatewayConfig::drain_timeout`] says
    /// otherwise).
    pub drain_timeout: Duration,
}

/// A run of the gateway the supervisor holds. Dropped, it aborts the serving
/// task and cancels what remains in its scope, so a gateway never outlives the
/// supervisor that started it.
struct Generation {
    task: JoinHandle<Result<(), ClientError>>,
    scope: Scope,
    drain_timeout: Duration,
}

impl Generation {
    /// The run `launched` describes, and the sender that tells it to stop.
    fn of(launched: Launched) -> (Self, oneshot::Sender<()>) {
        let Launched {
            stop,
            task,
            scope,
            drain_timeout,
            ..
        } = launched;
        (
            Self {
                task,
                scope,
                drain_timeout,
            },
            stop,
        )
    }
}

impl Drop for Generation {
    fn drop(&mut self) {
        self.scope.close();
        self.scope.cancel();
        self.task.abort();
    }
}

/// Aborts the supervisor's task when dropped, so a supervisor handle that is
/// dropped, or whose [`Supervisor::shutdown`] is cancelled, never leaves the
/// task running. The task's own [`Generation`] then ends the gateway.
#[derive(Debug)]
struct TaskGuard(JoinHandle<()>);

impl Drop for TaskGuard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// The running supervisor. Dropping it ends the supervisor and the gateway at
/// once; [`Supervisor::shutdown`] is the orderly way, which lets the gateway's
/// calls finish first.
#[derive(Debug)]
pub struct Supervisor {
    link: Arc<GatewayLink>,
    task: TaskGuard,
}

impl Supervisor {
    /// Stop the gateway for good: switch it off, wait (at most
    /// [`SHUTDOWN_TIMEOUT`]) until its calls have ended and its listener is
    /// closed, then end the supervisor. The supervisor ends even if this
    /// future is dropped before it finishes.
    pub async fn shutdown(mut self) {
        self.link.begin_shutdown();
        let mut state = self.link.subscribe();
        let stopped = timeout(SHUTDOWN_TIMEOUT, async {
            state
                .wait_for(|s| matches!(s, GatewayState::Stopped))
                .await
                .is_ok()
        })
        .await;
        if !matches!(stopped, Ok(true)) {
            tracing::warn!("the gateway did not stop in time; ending it");
        }
        self.task.0.abort();
        let _ = (&mut self.task.0).await;
        announce(&self.link, GatewayState::Stopped);
    }
}

/// Supervise the gateway `config` describes: its key folder is `client_dir`
/// and it reaches the daemon on `daemon`, over its local socket when it has
/// one (see [`Daemon::discover`]).
pub fn serve(
    link: Arc<GatewayLink>,
    client_dir: PathBuf,
    daemon: SocketAddr,
    config: GatewayConfig,
) -> Supervisor {
    supervise(link, move || {
        let (dir, config) = (client_dir.clone(), config.clone());
        async move {
            let drain_timeout = config.drain_timeout;
            let bound = bind(
                &dir,
                Daemon::discover(daemon),
                UpdatePolicy::default(),
                config,
            )
            .await?;
            let addr = bound.addr()?;
            let scope = bound.scope();
            let (stop, stopped) = oneshot::channel();
            let task = tokio::spawn(bound.run_until(async move {
                let _ = stopped.await;
            }));
            Ok(Launched {
                addr,
                stop,
                task,
                scope,
                drain_timeout,
            })
        }
    })
}

/// Keep what `launch` starts running while the link wants it. `launch` runs
/// once per attempt.
pub fn supervise<L, F>(link: Arc<GatewayLink>, launch: L) -> Supervisor
where
    L: Fn() -> F + Send + 'static,
    F: Future<Output = Result<Launched, ClientError>> + Send + 'static,
{
    link.configure();
    let task = TaskGuard(tokio::spawn(run(link.clone(), launch)));
    Supervisor { link, task }
}

async fn run<L, F>(link: Arc<GatewayLink>, launch: L)
where
    L: Fn() -> F,
    F: Future<Output = Result<Launched, ClientError>>,
{
    let mut wanted = link.watch_wanted();
    let mut backoff = Backoff::new();
    // Whether a failure was logged and the gateway has not served for
    // [`HEALTHY_AFTER`], or been switched, since.
    let mut failing = false;
    loop {
        if *wanted.borrow_and_update() != Wanted::On {
            announce(&link, GatewayState::Stopped);
            if wanted.changed().await.is_err() {
                return;
            }
            continue;
        }
        announce(&link, GatewayState::Starting);
        // The start is watched against the switch: switching off abandons it
        // at once, and the future it left is dropped.
        let launching = timeout(LAUNCH_TIMEOUT, launch());
        tokio::pin!(launching);
        let launched = loop {
            tokio::select! {
                done = &mut launching => break Some(done),
                changed = wanted.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    if *wanted.borrow_and_update() != Wanted::On {
                        break None;
                    }
                }
            }
        };
        let Some(launched) = launched else {
            continue;
        };
        let (reason, detail) = match launched {
            Ok(Ok(launched)) => {
                // A start that finished as the switch went off is stopped
                // before it is ever reported serving.
                if *wanted.borrow() != Wanted::On {
                    let (mut generation, stop) = Generation::of(launched);
                    stop_generation(&mut generation, stop).await;
                    continue;
                }
                let started = Instant::now();
                announce(
                    &link,
                    GatewayState::Serving {
                        addr: launched.addr,
                    },
                );
                match serve_until(&mut wanted, launched).await {
                    Served::Switched => {
                        backoff.reset();
                        failing = false;
                        continue;
                    }
                    Served::Ended(reason, detail) => {
                        // Only a run that served for a healthy while counts as
                        // recovered; one that bound and ended at once is the
                        // same failure over again.
                        if started.elapsed() >= HEALTHY_AFTER {
                            backoff.reset();
                            failing = false;
                        }
                        (reason, detail)
                    }
                }
            }
            Ok(Err(e)) => (RetryReason::BindFailed, detail_of(&e)),
            Err(_) => (
                RetryReason::TimedOut,
                format!("no answer within {} s", LAUNCH_TIMEOUT.as_secs()),
            ),
        };
        let delay = backoff.next_delay(unit_random());
        announce_retry(&link, reason, delay, &detail, failing);
        failing = true;
        tokio::select! {
            () = sleep(delay) => {}
            changed = wanted.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

/// How serving ended.
enum Served {
    /// The gateway is no longer wanted, and its listener is closed.
    Switched,
    /// It ended on its own, for this reason and with this detail.
    Ended(RetryReason, String),
}

/// Serve until the gateway ends or is no longer wanted. Either way, when this
/// returns the generation is gone: its admission is closed, its work has
/// ended (cancelled after [`DRAIN_TIMEOUT`] if it had not) and its listener is
/// closed.
async fn serve_until(wanted: &mut watch::Receiver<Wanted>, launched: Launched) -> Served {
    let (mut generation, stop) = Generation::of(launched);
    loop {
        tokio::select! {
            done = &mut generation.task => {
                let (reason, detail) = ended(done);
                end_work(&generation.scope, "the gateway ended").await;
                return Served::Ended(reason, detail);
            }
            changed = wanted.changed() => {
                if changed.is_ok() && *wanted.borrow_and_update() == Wanted::On {
                    continue;
                }
                break;
            }
        }
    }
    stop_generation(&mut generation, stop).await;
    Served::Switched
}

/// Stop a run of the gateway: close admission, tell the server to stop, give
/// the work [`DRAIN_TIMEOUT`] to finish and cancel what remains, then close
/// the listener, aborting its task after [`STOP_TIMEOUT`].
async fn stop_generation(generation: &mut Generation, stop: oneshot::Sender<()>) {
    generation.scope.close();
    let _ = stop.send(());
    if !generation.scope.drain(generation.drain_timeout).await {
        end_work(&generation.scope, "the gateway is stopping").await;
    }
    if timeout(STOP_TIMEOUT, &mut generation.task).await.is_err() {
        tracing::warn!("the gateway did not stop in time; aborting it");
        generation.task.abort();
        let _ = (&mut generation.task).await;
    }
}

/// Close the scope, cancel the work still in it and wait until none is left.
async fn end_work(scope: &Scope, why: &str) {
    scope.close();
    if !scope.is_empty() {
        tracing::warn!(
            left = scope.len(),
            "{why}; cancelling the calls still running"
        );
    }
    scope.cancel();
    scope.wait().await;
}

/// Why a serving task finished.
fn ended(done: Result<Result<(), ClientError>, JoinError>) -> (RetryReason, String) {
    match done {
        Ok(Ok(())) => (RetryReason::Ended, "the server returned".to_string()),
        Ok(Err(e)) => (RetryReason::Ended, detail_of(&e)),
        Err(e) if e.is_panic() => (RetryReason::Panicked, e.to_string()),
        Err(e) => (RetryReason::Ended, e.to_string()),
    }
}

/// What a failure says, without the "daemon unreachable" that a transport
/// error's own text starts with: the gateway's bind and serve errors are not
/// about the daemon.
fn detail_of(e: &ClientError) -> String {
    match e {
        ClientError::Transport(m) => m.clone(),
        other => other.to_string(),
    }
}

/// A random number in `0..1`, for the backoff's jitter.
pub fn unit_random() -> f64 {
    unit_from(uuid::Uuid::new_v4().as_u128())
}

/// The fraction in `0..1` that the low 53 bits of `bits` make.
pub fn unit_from(bits: u128) -> f64 {
    const BITS: u32 = 53;
    let low = bits as u64 & ((1 << BITS) - 1);
    low as f64 / (1u64 << BITS) as f64
}

/// Publish `state` and log it when it is a change. A start is not logged:
/// what follows it, serving or a failure, is.
fn announce(link: &GatewayLink, state: GatewayState) {
    if !link.publish(state.clone()) {
        return;
    }
    match state {
        GatewayState::Serving { addr } => tracing::info!(%addr, "the gateway is serving"),
        GatewayState::Stopped => tracing::info!("the gateway is stopped"),
        _ => tracing::debug!(?state, "the gateway changed state"),
    }
}

/// Publish a retry in `delay`. The first failure since the gateway last
/// served is logged with its detail; the ones that follow are not, so a
/// gateway that cannot start does not fill the log.
fn announce_retry(
    link: &GatewayLink,
    reason: RetryReason,
    delay: Duration,
    detail: &str,
    repeat: bool,
) {
    link.publish(GatewayState::retrying(
        reason,
        detail,
        SystemTime::now() + delay,
    ));
    if repeat {
        tracing::debug!(reason = reason.as_str(), error = %detail, "the gateway is still not serving");
    } else {
        tracing::warn!(reason = reason.as_str(), error = %detail, "the gateway is not serving; it will retry");
    }
}
