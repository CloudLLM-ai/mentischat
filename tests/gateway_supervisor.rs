//! The gateway supervisor: it retries a gateway that cannot bind or that
//! ends, with a backoff that cannot spin; it closes the listener when the
//! gateway is switched off and opens it again when it is switched on; and it
//! stops the gateway before the daemon exits. The retry tests run on tokio's
//! paused clock with stand-in gateways; the last ones bind real ports.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mentischat::client::gateway::scope::Scope;
use mentischat::client::gateway::supervisor::{
    supervise, unit_from, unit_random, Backoff, Launched, Supervisor, DRAIN_TIMEOUT, HEALTHY_AFTER,
    INITIAL_BACKOFF, LAUNCH_TIMEOUT, MAX_BACKOFF, SHUTDOWN_TIMEOUT, STOP_TIMEOUT,
};
use mentischat::client::gateway::{GatewayConfig, DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT};
use mentischat::client::ClientError;
use mentischat::gateway_link::{GatewayLink, GatewayState, RetryReason, SwitchError};
use tokio::sync::oneshot;

mod common;

const WAIT: Duration = Duration::from_secs(900);

/// The longest a test in real time waits for a state.
const REAL_WAIT: Duration = Duration::from_secs(30);

fn addr() -> SocketAddr {
    "127.0.0.1:9482".parse().unwrap()
}

/// The detail of a retrying state.
fn detail(state: &GatewayState) -> &str {
    match state {
        GatewayState::Retrying { detail, .. } => detail,
        other => panic!("not retrying: {other:?}"),
    }
}

/// Wait until the link's state satisfies `pred`, and return it. In a test with
/// paused time the limit is virtual and costs nothing.
async fn until(link: &GatewayLink, pred: impl Fn(&GatewayState) -> bool) -> GatewayState {
    until_within(link, pred, WAIT).await
}

/// [`until`] for a test that runs in real time, where the limit is real.
async fn until_real(link: &GatewayLink, pred: impl Fn(&GatewayState) -> bool) -> GatewayState {
    until_within(link, pred, REAL_WAIT).await
}

async fn until_within(
    link: &GatewayLink,
    pred: impl Fn(&GatewayState) -> bool,
    limit: Duration,
) -> GatewayState {
    let mut state = link.subscribe();
    let found = tokio::time::timeout(limit, state.wait_for(|s| pred(s)))
        .await
        .unwrap_or_else(|_| panic!("the state was not reached in {limit:?}"))
        .expect("the link closed");
    found.clone()
}

fn retrying(reason: RetryReason) -> impl Fn(&GatewayState) -> bool {
    move |s| matches!(s, GatewayState::Retrying { reason: r, .. } if *r == reason)
}

fn serving(s: &GatewayState) -> bool {
    matches!(s, GatewayState::Serving { .. })
}

fn stopped(s: &GatewayState) -> bool {
    matches!(s, GatewayState::Stopped)
}

/// What a stand-in gateway's task does.
enum Task {
    /// Serves until told to stop.
    Obeys,
    /// Never stops, whatever it is told.
    Stubborn,
    /// Ends by itself after the time.
    EndsAfter(Duration),
    /// Panics at once.
    Panics,
}

/// Sets its flag when dropped.
struct Mark(Arc<AtomicBool>);

impl Drop for Mark {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// A running stand-in gateway; `dropped` is set when its task is dropped.
fn launched(task: Task, dropped: Arc<AtomicBool>) -> Launched {
    launched_in(task, dropped, Scope::new())
}

/// A stand-in gateway whose requests live in `scope`.
fn launched_in(task: Task, dropped: Arc<AtomicBool>, scope: Scope) -> Launched {
    let (stop, stopped) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let _mark = Mark(dropped);
        match task {
            Task::Obeys => {
                let _ = stopped.await;
                Ok(())
            }
            Task::Stubborn => {
                std::future::pending::<()>().await;
                Ok(())
            }
            Task::EndsAfter(wait) => {
                tokio::time::sleep(wait).await;
                Ok(())
            }
            Task::Panics => panic!("the gateway task panicked"),
        }
    });
    Launched {
        addr: addr(),
        stop,
        task,
        scope,
        drain_timeout: DRAIN_TIMEOUT,
    }
}

/// Supervise stand-in gateways: attempt `n` (from 0) is whatever `make` says.
fn supervise_with(
    link: &Arc<GatewayLink>,
    make: impl Fn(usize) -> Result<Launched, ClientError> + Send + Sync + 'static,
) -> (Supervisor, Arc<AtomicUsize>) {
    common::install_capture();
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    let make = Arc::new(make);
    let supervisor = supervise(link.clone(), move || {
        let n = counter.fetch_add(1, Ordering::SeqCst);
        let make = make.clone();
        async move { make(n) }
    });
    (supervisor, attempts)
}

fn refused() -> ClientError {
    ClientError::Transport("bind 127.0.0.1:9482: address in use".into())
}

fn seconds_until(state: &GatewayState) -> Duration {
    match state {
        GatewayState::Retrying { next_at, .. } => next_at
            .duration_since(SystemTime::now())
            .unwrap_or(Duration::ZERO),
        other => panic!("not retrying: {other:?}"),
    }
}

#[test]
fn the_backoff_doubles_to_its_cap_with_jitter_and_starts_over() {
    let mut longest = Backoff::new();
    let mut shortest = Backoff::new();
    let steps: Vec<u64> = [1, 2, 4, 8, 16, 30, 30].to_vec();
    for step in steps {
        let step = Duration::from_secs(step);
        assert_eq!(longest.next_delay(1.0), step);
        assert_eq!(shortest.next_delay(0.0), step / 2);
    }
    assert_eq!(MAX_BACKOFF, Duration::from_secs(30));
    longest.reset();
    assert_eq!(longest.next_delay(1.0), INITIAL_BACKOFF);
    // Out-of-range and non-finite jitter stays inside the step.
    let mut backoff = Backoff::new();
    assert_eq!(backoff.next_delay(7.0), INITIAL_BACKOFF);
    assert_eq!(backoff.next_delay(f64::NAN), Duration::from_secs(1));
    assert_eq!(backoff.next_delay(-3.0), Duration::from_secs(2));
}

#[test]
fn only_a_configured_gateway_can_be_switched() {
    let link = GatewayLink::new();
    assert_eq!(link.state(), GatewayState::Off);
    assert_eq!(link.set_wanted(true), Err(SwitchError::NotConfigured));
    assert!(SwitchError::NotConfigured
        .to_string()
        .contains("MENTISCHAT_GATEWAY_ADDR"));
    assert!(!link.wanted());
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_cannot_start_is_retried_until_it_can() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let (supervisor, attempts) = supervise_with(&link, move |n| {
        if n < 2 {
            Err(refused())
        } else {
            Ok(launched(Task::Obeys, task_dropped.clone()))
        }
    });
    let first = until(&link, retrying(RetryReason::BindFailed)).await;
    // The detail is the bind error's own words, not the daemon's.
    assert_eq!(detail(&first), "bind 127.0.0.1:9482: address in use");
    // The first wait is half a second to a second.
    let wait = seconds_until(&first);
    assert!(wait <= INITIAL_BACKOFF, "{wait:?}");
    let state = until(&link, serving).await;
    assert_eq!(state, GatewayState::Serving { addr: addr() });
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_start_that_fails_at_once_still_waits_out_the_backoff() {
    let link = GatewayLink::new();
    let (supervisor, attempts) = supervise_with(&link, |_| Err(refused()));
    tokio::time::sleep(Duration::from_secs(60)).await;
    // Every wait is at least half its step: 0.5, 1, 2, 4, 8, 15, 15 seconds
    // add up to 45.5, so a minute holds at most eight attempts.
    let tries = attempts.load(Ordering::SeqCst);
    assert!((5..=8).contains(&tries), "{tries} attempts in a minute");
    assert!(matches!(
        link.state(),
        GatewayState::Retrying { .. } | GatewayState::Starting
    ));
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_start_that_never_finishes_counts_as_a_failure() {
    let link = GatewayLink::new();
    common::install_capture();
    let supervisor = supervise(link.clone(), std::future::pending);
    until(&link, |s| matches!(s, GatewayState::Starting)).await;
    tokio::time::sleep(LAUNCH_TIMEOUT + Duration::from_secs(1)).await;
    let state = until(&link, retrying(RetryReason::TimedOut)).await;
    assert_eq!(detail(&state), "no answer within 10 s");
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_task_that_ends_is_started_again_after_the_backoff() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, attempts) = supervise_with(&link, move |n| {
        let task = if n == 0 {
            Task::EndsAfter(Duration::from_secs(3))
        } else {
            Task::Obeys
        };
        Ok(launched(task, dropped.clone()))
    });
    until(&link, serving).await;
    let ended = until(&link, retrying(RetryReason::Ended)).await;
    assert_eq!(detail(&ended), "the server returned");
    assert!(seconds_until(&ended) <= INITIAL_BACKOFF);
    until(&link, serving).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_task_that_panics_is_started_again() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, attempts) = supervise_with(&link, move |n| {
        let task = if n == 0 { Task::Panics } else { Task::Obeys };
        Ok(launched(task, dropped.clone()))
    });
    let state = until(&link, retrying(RetryReason::Panicked)).await;
    assert!(detail(&state).contains("panicked"), "{}", detail(&state));
    until(&link, serving).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn the_backoff_starts_over_after_a_gateway_served_for_a_while() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    // Attempt 0 fails, attempt 1 serves past HEALTHY_AFTER and ends, attempt 2
    // ends at once, attempt 3 serves.
    let (supervisor, _) = supervise_with(&link, move |n| match n {
        0 => Err(refused()),
        1 => Ok(launched(
            Task::EndsAfter(HEALTHY_AFTER + Duration::from_secs(1)),
            dropped.clone(),
        )),
        2 => Ok(launched(Task::EndsAfter(Duration::ZERO), dropped.clone())),
        _ => Ok(launched(Task::Obeys, dropped.clone())),
    });
    // The first failure waits at most INITIAL_BACKOFF; the one after a long
    // service starts over, so it waits that long again, not twice as long.
    until(&link, retrying(RetryReason::BindFailed)).await;
    until(&link, serving).await;
    let after_long_service = until(&link, retrying(RetryReason::Ended)).await;
    assert!(
        seconds_until(&after_long_service) <= INITIAL_BACKOFF,
        "{after_long_service:?}"
    );
    // The next gateway ends at once, so the wait after it is the second step.
    let GatewayState::Retrying { next_at: first, .. } = after_long_service else {
        unreachable!()
    };
    let after_short_service = until(&link, |s| {
        matches!(s, GatewayState::Retrying { reason: RetryReason::Ended, next_at, .. } if *next_at != first)
    })
    .await;
    let wait = seconds_until(&after_short_service);
    assert!(
        wait >= INITIAL_BACKOFF - Duration::from_millis(50),
        "{wait:?}"
    );
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn switching_off_closes_the_gateway_and_on_starts_it_again() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let (supervisor, attempts) = supervise_with(&link, move |_| {
        Ok(launched(Task::Obeys, task_dropped.clone()))
    });
    until(&link, serving).await;
    assert!(!dropped.load(Ordering::SeqCst));

    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    assert!(dropped.load(Ordering::SeqCst), "the gateway task ended");
    // Off twice changes nothing.
    link.set_wanted(false).unwrap();
    assert_eq!(attempts.load(Ordering::SeqCst), 1);

    dropped.store(false, Ordering::SeqCst);
    link.set_wanted(true).unwrap();
    until(&link, serving).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert!(!dropped.load(Ordering::SeqCst));
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn switching_off_while_retrying_stops_the_retries() {
    let link = GatewayLink::new();
    let (supervisor, attempts) = supervise_with(&link, |_| Err(refused()));
    until(&link, retrying(RetryReason::BindFailed)).await;
    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    let tries = attempts.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_secs(120)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), tries);
    assert_eq!(link.state(), GatewayState::Stopped);
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_ignores_the_stop_is_aborted_after_the_timeout() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let (supervisor, _) = supervise_with(&link, move |_| {
        Ok(launched(Task::Stubborn, task_dropped.clone()))
    });
    until(&link, serving).await;
    let off = tokio::time::Instant::now();
    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    assert!(off.elapsed() >= STOP_TIMEOUT, "{:?}", off.elapsed());
    assert!(dropped.load(Ordering::SeqCst), "the task was aborted");
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn shutdown_returns_once_the_gateway_has_stopped() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let (supervisor, _) = supervise_with(&link, move |_| {
        Ok(launched(Task::Obeys, task_dropped.clone()))
    });
    until(&link, serving).await;
    supervisor.shutdown().await;
    assert_eq!(link.state(), GatewayState::Stopped);
    assert!(dropped.load(Ordering::SeqCst));
}

/// The jitter is the fraction the low 53 random bits make, and a fresh draw
/// is in range and varies.
#[test]
fn the_jitter_is_a_fraction_of_the_random_bits() {
    assert_eq!(unit_from(0), 0.0);
    assert_eq!(unit_from(1 << 52), 0.5);
    assert_eq!(unit_from(1), 1.0 / (1u64 << 53) as f64);
    assert_eq!(unit_from(1 << 53), 0.0, "only the low 53 bits count");
    assert_eq!(unit_from(1 << 100), 0.0);
    let top = unit_from(u128::MAX);
    assert!(top < 1.0 && top > 0.999_999_999, "{top}");
    let draws: Vec<f64> = (0..32).map(|_| unit_random()).collect();
    assert!(draws.iter().all(|d| (0.0..1.0).contains(d)), "{draws:?}");
    assert!(draws.windows(2).any(|w| w[0] != w[1]), "{draws:?}");
}

/// A gateway task that is cancelled, not panicked, is retried as ended.
#[tokio::test(start_paused = true)]
async fn a_cancelled_gateway_task_is_retried_as_ended() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let handle = Arc::new(std::sync::Mutex::new(None));
    let slot = handle.clone();
    let (supervisor, _) = supervise_with(&link, move |n| {
        let gateway = launched(Task::Obeys, dropped.clone());
        if n == 0 {
            *slot.lock().unwrap() = Some(gateway.task.abort_handle());
        }
        Ok(gateway)
    });
    until(&link, serving).await;
    handle.lock().unwrap().take().expect("a handle").abort();
    let state = until(&link, retrying(RetryReason::Ended)).await;
    assert!(detail(&state).contains("cancelled"), "{}", detail(&state));
    until(&link, serving).await;
    supervisor.shutdown().await;
}

/// The log says when the gateway serves and when it stops, and does not say
/// that it was ended when it stopped in time.
#[tokio::test(start_paused = true)]
async fn the_log_says_when_the_gateway_serves_and_stops() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, _) =
        supervise_with(&link, move |_| Ok(launched(Task::Obeys, dropped.clone())));
    until(&link, serving).await;
    supervisor.shutdown().await;
    let lines = logs.lines();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the gateway is serving") && l.contains("127.0.0.1:9482")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("the gateway is stopped")),
        "{lines:?}"
    );
    assert!(
        !lines.iter().any(|l| l.contains("did not stop in time")),
        "{lines:?}"
    );
}

/// A shutdown that the gateway outlasts ends it, says so, and leaves the
/// state stopped and its task gone. Here a piece of work in the gateway's
/// scope never ends and no cancel reaches it.
#[tokio::test(start_paused = true)]
async fn a_shutdown_the_gateway_outlasts_ends_it_and_says_so() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let scope = Scope::new();
    // Work that no cancel reaches: the scope never empties.
    let stuck = scope.admit().expect("an open scope admits work");
    let (supervisor, _) = supervise_with(&link, {
        let (dropped, scope) = (dropped.clone(), scope.clone());
        move |_| Ok(launched_in(Task::Stubborn, dropped.clone(), scope.clone()))
    });
    until(&link, serving).await;
    let began = tokio::time::Instant::now();
    supervisor.shutdown().await;
    assert!(began.elapsed() >= SHUTDOWN_TIMEOUT, "{:?}", began.elapsed());
    assert_eq!(link.state(), GatewayState::Stopped);
    for _ in 0..8 {
        tokio::task::yield_now().await;
    }
    assert!(dropped.load(Ordering::SeqCst), "the gateway task was ended");
    let lines = logs.lines();
    assert!(
        lines.iter().any(|l| l.contains("did not stop in time")),
        "{lines:?}"
    );
    drop(stuck);
}

fn config(listen: SocketAddr) -> GatewayConfig {
    GatewayConfig::new(
        listen,
        Some("aseryx".into()),
        Some("abc123".into()),
        DEFAULT_MAX_NAMES,
        DEFAULT_RATE_LIMIT,
    )
    .expect("valid settings")
}

fn listening(addr: SocketAddr) -> bool {
    std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2)).is_ok()
}

/// A port that is taken is retried until it is free, then served; switching
/// off closes it and switching on opens it again; shutdown closes it.
#[tokio::test]
async fn the_real_gateway_follows_its_port_and_its_switch() {
    let blocker = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let listen = blocker.local_addr().unwrap();
    let dir = tempfile::tempdir().expect("tempdir");
    let link = GatewayLink::new();
    let supervisor = mentischat::client::gateway::supervisor::serve(
        link.clone(),
        dir.path().to_path_buf(),
        "127.0.0.1:9".parse().unwrap(),
        config(listen),
    );

    let state = until_real(&link, retrying(RetryReason::BindFailed)).await;
    assert!(
        detail(&state).contains(&listen.to_string()),
        "the detail names the address: {}",
        detail(&state)
    );
    assert!(
        detail(&state).to_lowercase().contains("in use"),
        "{}",
        detail(&state)
    );
    drop(blocker);
    assert_eq!(
        until_real(&link, serving).await,
        GatewayState::Serving { addr: listen }
    );
    assert!(listening(listen));

    link.set_wanted(false).unwrap();
    until_real(&link, stopped).await;
    assert!(!listening(listen), "off closes the port");

    link.set_wanted(true).unwrap();
    until_real(&link, serving).await;
    assert!(listening(listen), "on opens it again");

    supervisor.shutdown().await;
    assert!(!listening(listen), "shutdown closes the port");
}

/// A stand-in generation whose scope holds `work`, started once.
fn supervise_scope(link: &Arc<GatewayLink>, scope: &Scope) -> Supervisor {
    let scope = scope.clone();
    supervise_with(link, move |_| {
        Ok(launched_in(
            Task::Obeys,
            Arc::new(AtomicBool::new(false)),
            scope.clone(),
        ))
    })
    .0
}

#[tokio::test(start_paused = true)]
async fn a_call_that_outlasts_the_drain_is_cancelled_before_stopped_is_published() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    let gone = Arc::new(AtomicBool::new(false));
    let mark = gone.clone();
    scope.spawn(async move {
        let _mark = Mark(mark);
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let supervisor = supervise_scope(&link, &scope);
    until(&link, serving).await;
    let off = tokio::time::Instant::now();
    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    // Stopped came after the drain, and the call was gone by then.
    assert!(off.elapsed() >= DRAIN_TIMEOUT, "{:?}", off.elapsed());
    assert!(gone.load(Ordering::SeqCst), "the call outlived Stopped");
    assert!(scope.is_empty());
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_call_that_finishes_within_the_drain_is_not_cancelled() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    scope.spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        done.store(true, Ordering::SeqCst);
    });
    let supervisor = supervise_scope(&link, &scope);
    until(&link, serving).await;
    let off = tokio::time::Instant::now();
    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    assert!(finished.load(Ordering::SeqCst), "the call was cut short");
    assert!(off.elapsed() < DRAIN_TIMEOUT, "{:?}", off.elapsed());
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_stopping_generation_admits_no_new_work_while_it_drains() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    let running = scope.admit().expect("an open scope admits work");
    let supervisor = supervise_scope(&link, &scope);
    until(&link, serving).await;
    link.set_wanted(false).unwrap();
    // The call in flight still holds the stop back, and nothing new gets in.
    close_began(&scope).await;
    assert!(scope.admit().is_none());
    assert_eq!(link.state(), GatewayState::Serving { addr: addr() });
    drop(running);
    until(&link, stopped).await;
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_ends_on_its_own_takes_its_calls_with_it() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    let gone = Arc::new(AtomicBool::new(false));
    let mark = gone.clone();
    scope.spawn(async move {
        let _mark = Mark(mark);
        tokio::time::sleep(Duration::from_secs(3600)).await;
    });
    let first = scope.clone();
    let (supervisor, _) = supervise_with(&link, move |n| {
        let scope = if n == 0 { first.clone() } else { Scope::new() };
        Ok(launched_in(
            if n == 0 {
                Task::EndsAfter(Duration::from_secs(1))
            } else {
                Task::Obeys
            },
            Arc::new(AtomicBool::new(false)),
            scope,
        ))
    });
    until(&link, retrying(RetryReason::Ended)).await;
    assert!(gone.load(Ordering::SeqCst), "a call outlived its gateway");
    assert!(scope.is_closed());
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn switching_off_during_a_pending_start_never_reports_serving() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let supervisor = supervise(link.clone(), move || {
        let task_dropped = task_dropped.clone();
        async move {
            // A start that takes five seconds to come up.
            tokio::time::sleep(Duration::from_secs(5)).await;
            Ok(launched(Task::Obeys, task_dropped))
        }
    });
    until(&link, |s| matches!(s, GatewayState::Starting)).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let off = tokio::time::Instant::now();
    link.set_wanted(false).unwrap();
    until(&link, stopped).await;
    // Off took hold at once, not when the start came back.
    assert!(
        off.elapsed() < Duration::from_secs(1),
        "{:?}",
        off.elapsed()
    );
    // Past the moment the start would have finished: still stopped.
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(link.state(), GatewayState::Stopped);
    let lines = logs.lines();
    assert!(
        !lines.iter().any(|l| l.contains("the gateway is serving")),
        "{lines:?}"
    );
    assert!(!dropped.load(Ordering::SeqCst), "nothing was ever started");
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_start_that_finishes_as_the_switch_goes_off_is_stopped_unreported() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let task_dropped = dropped.clone();
    let switch = link.clone();
    let supervisor = supervise(link.clone(), move || {
        let (task_dropped, switch) = (task_dropped.clone(), switch.clone());
        async move {
            // The gateway comes up at the moment the operator switches it off.
            switch.set_wanted(false).unwrap();
            Ok(launched(Task::Obeys, task_dropped))
        }
    });
    until(&link, stopped).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(
        dropped.load(Ordering::SeqCst),
        "the gateway was left running"
    );
    let lines = logs.lines();
    assert!(
        !lines.iter().any(|l| l.contains("the gateway is serving")),
        "{lines:?}"
    );
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_with_no_call_in_flight_does_not_wait_out_the_drain() {
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, _) =
        supervise_with(&link, move |_| Ok(launched(Task::Obeys, dropped.clone())));
    until(&link, serving).await;
    let began = tokio::time::Instant::now();
    supervisor.shutdown().await;
    assert_eq!(link.state(), GatewayState::Stopped);
    // Paused time moves only when everything waits, so any wait for the drain
    // shows as seconds.
    assert!(
        began.elapsed() < Duration::from_millis(500),
        "{:?}",
        began.elapsed()
    );
}

/// A real gateway on a free port, supervised and serving.
async fn real_gateway() -> (Arc<GatewayLink>, Supervisor, SocketAddr, tempfile::TempDir) {
    let probe = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
    let listen = probe.local_addr().unwrap();
    drop(probe);
    let dir = tempfile::tempdir().expect("tempdir");
    let link = GatewayLink::new();
    let supervisor = mentischat::client::gateway::supervisor::serve(
        link.clone(),
        dir.path().to_path_buf(),
        "127.0.0.1:9".parse().unwrap(),
        config(listen),
    );
    until_real(&link, serving).await;
    assert!(listening(listen));
    (link, supervisor, listen, dir)
}

/// Wait until nothing listens on `addr` and the supervisor's task has let go
/// of the link: the test's own handle is then the only one left.
async fn until_gone(link: &Arc<GatewayLink>, addr: SocketAddr) {
    for _ in 0..200 {
        if Arc::strong_count(link) == 1 && tokio::net::TcpStream::connect(addr).await.is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!(
        "the supervisor is still alive: {} handles, port {addr} listening: {}",
        Arc::strong_count(link),
        listening(addr)
    );
}

#[tokio::test]
async fn dropping_the_supervisor_ends_it_and_closes_the_port() {
    let (link, supervisor, addr, _dir) = real_gateway().await;
    drop(supervisor);
    until_gone(&link, addr).await;
}

#[tokio::test(start_paused = true)]
async fn a_shutdown_cancelled_midway_still_ends_the_supervisor_and_its_gateway() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    // A call that holds the stop back, so the shutdown is waiting when it is
    // cancelled.
    let stuck = scope.admit().expect("an open scope admits work");
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, _) = supervise_with(&link, {
        let (scope, dropped) = (scope.clone(), dropped.clone());
        move |_| Ok(launched_in(Task::Obeys, dropped.clone(), scope.clone()))
    });
    until(&link, serving).await;
    let cancelled = tokio::time::timeout(Duration::from_secs(1), supervisor.shutdown()).await;
    assert!(
        cancelled.is_err(),
        "the held call did not hold the shutdown"
    );
    // The shutdown future is gone, and with it the supervisor and its gateway.
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(Arc::strong_count(&link), 1, "the supervisor task is alive");
    assert!(
        dropped.load(Ordering::SeqCst),
        "the gateway was left running"
    );
    assert!(scope.is_closed());
    drop(stuck);
}

/// Let the supervisor run until it has closed `scope` to new work. A supervisor
/// that never does fails the test after 1000 turns instead of spinning.
async fn close_began(scope: &Scope) {
    for _ in 0..1000 {
        if scope.is_closed() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the supervisor did not close the scope to new work");
}

/// How many times the log says the gateway is not serving and will retry.
fn warnings(logs: &mentischat::tui::LogBuffer) -> usize {
    logs.lines()
        .iter()
        .filter(|l| l.contains("the gateway is not serving; it will retry"))
        .count()
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_binds_and_ends_at_once_logs_one_warning() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, attempts) = supervise_with(&link, move |_| {
        Ok(launched(
            Task::EndsAfter(Duration::from_secs(1)),
            dropped.clone(),
        ))
    });
    // Many retries: each binds, serves for a second and ends.
    tokio::time::sleep(Duration::from_secs(300)).await;
    assert!(attempts.load(Ordering::SeqCst) >= 6);
    assert_eq!(warnings(&logs), 1, "{:?}", logs.lines());
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_failure_after_a_healthy_run_is_logged_again() {
    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let dropped = Arc::new(AtomicBool::new(false));
    let (supervisor, attempts) = supervise_with(&link, move |n| match n {
        // The first attempt cannot bind: the first warning.
        0 => Err(refused()),
        // The second serves for longer than the healthy interval, then ends.
        1 => Ok(launched(
            Task::EndsAfter(HEALTHY_AFTER + Duration::from_secs(1)),
            dropped.clone(),
        )),
        // The rest cannot bind.
        _ => Err(refused()),
    });
    tokio::time::sleep(HEALTHY_AFTER + Duration::from_secs(120)).await;
    assert!(attempts.load(Ordering::SeqCst) >= 4);
    // One for the first failure, one for the end of the healthy run, and none
    // for the repeats between and after.
    assert_eq!(warnings(&logs), 2, "{:?}", logs.lines());
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn off_then_on_while_a_call_drains_ends_wanted_and_serving() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    // A call that is still running when the switch goes off.
    let call = scope.admit().expect("an open scope admits work");
    let first = scope.clone();
    let (supervisor, attempts) = supervise_with(&link, move |n| {
        Ok(launched_in(
            Task::Obeys,
            Arc::new(AtomicBool::new(false)),
            if n == 0 { first.clone() } else { Scope::new() },
        ))
    });
    until(&link, serving).await;
    link.set_wanted(false).unwrap();
    close_began(&scope).await;
    // The drain has begun: the gateway still serves, and the operator turns it
    // on again.
    link.set_wanted(true).unwrap();
    assert!(matches!(link.state(), GatewayState::Serving { .. }));
    assert_eq!(link.to_json(SystemTime::now())["wanted"], true);
    drop(call);
    // The old run ends and a new one starts: wanted and serving, never stopped.
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(attempts.load(Ordering::SeqCst), 2, "a second run began");
    assert!(link.wanted());
    assert!(matches!(link.state(), GatewayState::Serving { .. }));
    supervisor.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn drain_timeout_exceeds_max_wait_and_end_work_warns_only_when_calls_remain() {
    assert_eq!(
        DRAIN_TIMEOUT,
        Duration::from_millis(mentischat::client::gateway::MAX_WAIT_MS + 2_000)
    );

    let (logs, _guard) = common::capture_logs();
    let link = GatewayLink::new();
    let scope_empty = Scope::new();
    let scope_busy = Scope::new();
    let held_call = scope_busy.admit().expect("admit");
    let (se, sb) = (scope_empty.clone(), scope_busy.clone());
    let (supervisor, _) = supervise_with(&link, move |n| {
        let s = if n == 0 { se.clone() } else { sb.clone() };
        // Attempt 0 ends with an empty scope; attempt 1 ends with a held call.
        Ok(launched_in(
            Task::EndsAfter(Duration::from_secs(1)),
            Arc::new(AtomicBool::new(false)),
            s,
        ))
    });

    // After attempt 0 ends with 0 calls, no "cancelling the calls still running" warning.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let cancel_warns = |b: &mentischat::tui::LogBuffer| {
        b.lines()
            .iter()
            .filter(|l| l.contains("cancelling the calls still running"))
            .count()
    };
    assert_eq!(cancel_warns(&logs), 0, "{:?}", logs.lines());

    // Let attempt 1 start and end while `held_call` is still in `scope_busy`;
    // drop `held_call` once `scope_busy` is closed/cancelled so `end_work` completes.
    tokio::spawn(async move {
        scope_busy.cancelled().await;
        drop(held_call);
    });
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(cancel_warns(&logs), 1, "{:?}", logs.lines());
    supervisor.shutdown().await;
}

#[tokio::test]
#[should_panic(expected = "did not close the scope to new work")]
async fn a_supervisor_that_never_closes_the_scope_fails_the_test_instead_of_spinning() {
    close_began(&Scope::new()).await;
}

#[tokio::test(start_paused = true)]
async fn terminal_shutdown_must_prevent_new_generation() {
    let link = GatewayLink::new();
    let scope = Scope::new();
    let call = scope.admit().unwrap();
    let first = scope.clone();
    let (supervisor, attempts) = supervise_with(&link, move |n| {
        Ok(launched_in(
            Task::Obeys,
            Arc::new(AtomicBool::new(false)),
            if n == 0 { first.clone() } else { Scope::new() },
        ))
    });
    until(&link, serving).await;
    let shutdown = tokio::spawn(supervisor.shutdown());
    close_began(&scope).await;
    let switch = link.set_wanted(true);
    drop(call);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let during = link.state();
    shutdown.await.unwrap();
    assert_eq!(
        attempts.load(Ordering::SeqCst),
        1,
        "reopened during shutdown: {during:?}"
    );
    assert_eq!(switch, Err(SwitchError::ShuttingDown));
    assert!(!link.wanted());
    assert_eq!(link.state(), GatewayState::Stopped);
}
