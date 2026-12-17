//! The agent-facing `listen` operation (#45): wake or poll, resume, dedup,
//! cancellation, flow control and outages, against a real in-process daemon on
//! an ephemeral port. A TCP gate in front of the daemon severs connections and
//! refuses new ones, which is what a restart or a dropped watch looks like to
//! a client. Counters (pulls, wakes, connects) stand in for CPU: they are what
//! an idle listener costs, and they do not depend on the machine's speed.
#![cfg(feature = "e2e")]

mod common;

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use common::name;
use mentischat::bus::Bus;
use mentischat::client::listen::{
    backoff_delay, is_retryable, message_key, parse_wake, CancelToken, DedupWindow, ListenConfig,
    ListenOutcome, ListenState, Listener, WakeMode,
};
use mentischat::client::{ClientError, Daemon};
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

const PATIENCE: Duration = Duration::from_secs(20);

// ---- pure pieces -----------------------------------------------------------

/// `WakeMode` prints and parses as `watch` and `poll` and refuses the rest.
#[test]
fn wake_mode_round_trips_and_rejects_unknown_words() {
    for mode in [WakeMode::Watch, WakeMode::Poll] {
        assert_eq!(mode.to_string().parse::<WakeMode>(), Ok(mode));
    }
    let err = "push".parse::<WakeMode>().unwrap_err();
    assert!(err.to_string().contains("push"), "{err}");
}

/// Backoff doubles from the minimum, stops at the maximum, and jitter only
/// shortens a wait, never past the configured fraction.
#[test]
fn backoff_doubles_caps_and_only_jitters_downward() {
    let min = Duration::from_millis(100);
    let max = Duration::from_secs(2);
    let waits: Vec<_> = (0..6)
        .map(|n| backoff_delay(min, max, n, 0.0, 0.0).as_millis())
        .collect();
    assert_eq!(waits, [100, 200, 400, 800, 1600, 2000]);
    assert_eq!(backoff_delay(min, max, u32::MAX, 0.0, 0.0), max);
    for unit in [0.0, 0.25, 0.5, 0.999] {
        let d = backoff_delay(min, max, 4, 0.3, unit);
        assert!(d <= Duration::from_millis(1600), "{d:?}");
        assert!(d >= Duration::from_millis(1120), "{d:?}");
    }
    assert!(backoff_delay(Duration::ZERO, Duration::ZERO, 0, 1.0, 1.0) >= Duration::from_millis(1));
}

/// The dedup window forgets its oldest key at capacity and says no to a key it
/// still holds.
#[test]
fn dedup_window_is_bounded_and_remembers_recent_keys() {
    let mut w = DedupWindow::new(2);
    assert!(w.is_empty());
    assert!(w.fresh("a"));
    assert!(!w.fresh("a"));
    assert!(w.fresh("b"));
    assert!(w.fresh("c"), "evicts a");
    assert_eq!(w.len(), 2);
    assert!(w.fresh("a"), "a was forgotten");
    assert!(!w.fresh("c"));
}

/// A key is the id and the creation time, so ids that restart at 1 after a
/// daemon without persistence comes back are not taken for duplicates.
#[test]
fn message_key_pairs_the_id_with_its_creation_time() {
    let a = json!({"id":"5","createdAt":"2026-01-01T00:00:00Z"});
    let b = json!({"id":"5","createdAt":"2026-02-01T00:00:00Z"});
    assert_ne!(message_key(&a), message_key(&b));
    assert_eq!(message_key(&a), message_key(&a.clone()));
    assert_eq!(message_key(&json!({"body":"x"})), None);
}

/// Only a well-formed `mail` frame is a wake.
#[test]
fn only_mail_frames_parse_as_wakes() {
    let ok =
        parse_wake(r#"{"type":"mail","unread":3,"from":["A","B"],"rooms":["r"],"newest":"42"}"#)
            .expect("a mail frame");
    assert_eq!((ok.unread, ok.newest), (3, 42));
    assert_eq!(ok.from, ["A", "B"]);
    for bad in [
        "",
        "{}",
        r#"{"type":"ping"}"#,
        r#"{"type":"mail","unread":1}"#,
        r#"{"type":"mail","unread":1,"newest":"x"}"#,
    ] {
        assert!(parse_wake(bad).is_none(), "{bad}");
    }
}

/// What the daemon renders (`mail_frame`) the listener reads back unchanged:
/// the invariant the `listen_wake` fuzz target checks over arbitrary frames.
#[test]
fn a_frame_the_daemon_renders_parses_back_to_the_same_digest() {
    use mentischat::bus::MailDigest;
    let digest = MailDigest {
        unread: 7,
        from: vec!["Vega".into(), "Or\"ion".into()],
        rooms: vec!["ops".into()],
        newest: u64::MAX,
    };
    let wake = parse_wake(&mentischat::notify::mail_frame(&digest)).expect("parses");
    assert_eq!(
        (wake.unread, wake.from, wake.rooms, wake.newest),
        (7, digest.from, digest.rooms, u64::MAX)
    );
}

/// A change to a default [`ListenConfig`] and the setting it breaks.
type BadSetting = (fn(&mut ListenConfig), &'static str);

/// Settings out of range are refused up front, each naming the setting.
#[test]
fn config_validation_names_the_bad_setting() {
    assert!(ListenConfig::default().validate().is_ok());
    let cases: [BadSetting; 5] = [
        (|c| c.limit = 0, "limit"),
        (|c| c.limit = 10_000, "limit"),
        (|c| c.jitter = 1.5, "jitter"),
        (|c| c.poll_min = Duration::ZERO, "poll_min"),
        (|c| c.backoff_max = Duration::from_millis(1), "backoff_min"),
    ];
    for (tweak, word) in cases {
        let mut cfg = ListenConfig::default();
        tweak(&mut cfg);
        let err = cfg.validate().unwrap_err().to_string();
        assert!(err.contains(word), "{err}");
    }
}

/// Retrying fits a daemon that is down or going down, not a refusal.
#[test]
fn only_outages_are_retryable() {
    let daemon = |status, code: &str| ClientError::Daemon {
        status,
        code: code.into(),
        body: Value::Null,
    };
    assert!(is_retryable(&ClientError::Transport("refused".into())));
    assert!(is_retryable(&daemon(503, "shutting_down")));
    assert!(!is_retryable(&daemon(404, "unregistered")));
    assert!(!is_retryable(&daemon(409, "inbox_leased")));
    assert!(!is_retryable(&ClientError::Usage("x".into())));
}

/// A cancelled token stays cancelled for every clone and wakes waiters.
#[tokio::test]
async fn cancel_token_wakes_waiters_and_stays_cancelled() {
    let token = CancelToken::new();
    let clone = token.clone();
    let waiter = tokio::spawn(async move { clone.cancelled().await });
    assert!(!token.is_cancelled());
    token.cancel();
    tokio::time::timeout(PATIENCE, waiter)
        .await
        .expect("woken")
        .expect("joined");
    assert!(token.clone().is_cancelled());
    token.cancelled().await;
}

// ---- a daemon and a gate in front of it ------------------------------------

/// A TCP forwarder that can drop every connection and refuse new ones.
struct Gate {
    addr: SocketAddr,
    up: Arc<AtomicBool>,
    kill: watch::Sender<u64>,
}

impl Gate {
    async fn start(backend: SocketAddr) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("gate bind");
        let addr = listener.local_addr().expect("gate addr");
        let up = Arc::new(AtomicBool::new(true));
        let (kill, kill_rx) = watch::channel(0u64);
        let flag = up.clone();
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                if !flag.load(Ordering::Acquire) {
                    continue; // dropped: the peer sees a reset or EOF
                }
                // A clone still counts earlier severs as unseen: only a sever
                // after this connection opened may cut it.
                let mut kill_rx = kill_rx.clone();
                kill_rx.mark_unchanged();
                tokio::spawn(async move {
                    let Ok(mut server) = TcpStream::connect(backend).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                        _ = kill_rx.changed() => {}
                    }
                });
            }
        });
        Self { addr, up, kill }
    }

    /// Drop every open connection, as a restart or a middlebox does.
    fn sever(&self) {
        self.kill.send_modify(|n| *n += 1);
    }

    /// Refuse (`false`) or accept (`true`) new connections.
    fn set_up(&self, up: bool) {
        self.up.store(up, Ordering::Release);
    }

    fn daemon(&self) -> Daemon {
        Daemon::new(self.addr)
    }
}

struct World {
    bus: Arc<Bus>,
    gate: Gate,
    _dir: tempfile::TempDir,
}

async fn world(agents: &[&str]) -> World {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = Arc::new(Bus::new(&dir.path().join("listen")).expect("bus"));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let backend = listener.local_addr().expect("addr");
    let app = mentischat::build_router(bus.clone());
    tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .expect("serve");
    });
    for who in agents {
        bus.register(&name(who)).await.expect("register");
    }
    World {
        bus,
        gate: Gate::start(backend).await,
        _dir: dir,
    }
}

/// Short waits everywhere, so a test finishes in well under a second of
/// sleeping; nothing asserts on elapsed time.
fn quick(wake: WakeMode) -> ListenConfig {
    ListenConfig {
        wake,
        backoff_min: Duration::from_millis(20),
        backoff_max: Duration::from_millis(200),
        poll_min: Duration::from_millis(20),
        poll_max: Duration::from_millis(200),
        ..ListenConfig::default()
    }
}

async fn send(w: &World, from: &str, to: &str, body: &str) {
    w.bus
        .send(&name(from), &name(to), body.to_string())
        .await
        .expect("send");
}

fn bodies(outcome: &ListenOutcome) -> Vec<String> {
    match outcome {
        ListenOutcome::Mail(b) => b
            .messages
            .iter()
            .map(|m| m["body"].as_str().expect("body").to_string())
            .collect(),
        other => panic!("expected mail, got {other:?}"),
    }
}

async fn listen(l: &mut Listener, max_wait: Duration) -> ListenOutcome {
    tokio::time::timeout(PATIENCE, l.listen(max_wait, &CancelToken::new()))
        .await
        .expect("listen returned in time")
        .expect("listen succeeded")
}

/// Poll `cond` every few milliseconds until it holds (never a fixed sleep).
async fn until(what: &str, mut cond: impl FnMut() -> bool) {
    let waited = tokio::time::timeout(PATIENCE, async {
        while !cond() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert!(waited.is_ok(), "never became true: {what}");
}

// ---- startup races ----------------------------------------------------------

/// Mail sent before the listener exists is returned by the first pull, with a
/// watch and without, so the startup race (mail lands before the watch is up)
/// loses nothing.
#[tokio::test]
async fn mail_that_landed_before_listening_is_found_at_once() {
    for wake in [WakeMode::Watch, WakeMode::Poll] {
        let w = world(&["a", "b"]).await;
        send(&w, "a", "b", "early").await;
        let mut l = Listener::new(w.gate.daemon(), "b", quick(wake)).unwrap();
        let out = listen(&mut l, Duration::from_secs(30)).await;
        assert_eq!(bodies(&out), ["early"], "{wake}");
    }
}

/// Mail sent while the watch is still connecting is not lost either: whether
/// the connect frame, the first pull or a later wake finds it, it arrives once.
#[tokio::test]
async fn mail_sent_while_the_watch_connects_arrives_exactly_once() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let listening = tokio::spawn(async move {
        let out = listen(&mut l, Duration::from_secs(30)).await;
        (l, out)
    });
    send(&w, "a", "b", "racing").await;
    let (mut l, out) = listening.await.unwrap();
    assert_eq!(bodies(&out), ["racing"]);
    until("watch connected", || stats.snapshot().watch_connects >= 1).await;
    let again = listen(&mut l, Duration::from_millis(100)).await;
    assert_eq!(again, ListenOutcome::Idle, "not delivered twice");
}

// ---- wake and poll ----------------------------------------------------------

/// With a watch, a send wakes a parked listener: the safety poll is 30 s, so
/// only the wake can explain mail arriving in this test.
#[tokio::test]
async fn a_watch_wakes_a_parked_listener() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let cancel = CancelToken::new();
    let token = cancel.clone();
    let parked = tokio::spawn(async move {
        let out = l.listen(Duration::from_secs(60), &token).await;
        (l, out)
    });
    until("watch connected and first pull done", || {
        let s = stats.snapshot();
        s.watch_connects >= 1 && s.pulls >= 1
    })
    .await;
    send(&w, "a", "b", "wake me").await;
    let (_, out) = tokio::time::timeout(PATIENCE, parked)
        .await
        .expect("woken, not left to the 30 s safety poll")
        .unwrap();
    assert_eq!(bodies(&out.unwrap()), ["wake me"]);
    let s = stats.snapshot();
    assert!(s.wakes >= 1, "{s:?}");
    assert!(
        s.pulls <= 4,
        "a wake costs a pull or two, not a poll loop: {s:?}"
    );
}

/// Without a watch the listener still gets mail by polling, and never opens a
/// socket.
#[tokio::test]
async fn polling_delivers_without_any_watch() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Poll)).unwrap();
    let stats = l.stats();
    let bus = w.bus.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        bus.send(&name("a"), &name("b"), "polled".into())
            .await
            .unwrap();
    });
    let out = listen(&mut l, Duration::from_secs(30)).await;
    assert_eq!(bodies(&out), ["polled"]);
    let s = stats.snapshot();
    assert_eq!(
        (s.watch_connects, s.watch_failures, s.wakes),
        (0, 0, 0),
        "{s:?}"
    );
}

/// An idle listener costs almost nothing: one pull and no more while a watch
/// is up, and a poll count that backs off (far below one per minimum interval)
/// without one.
#[tokio::test]
async fn an_idle_listener_makes_few_requests() {
    let w = world(&["b"]).await;
    let mut watching = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let ws = watching.stats();
    assert_eq!(
        listen(&mut watching, Duration::from_millis(600)).await,
        ListenOutcome::Idle
    );
    let s = ws.snapshot();
    assert!(s.pulls <= 2, "watch mode idles on the watch: {s:?}");

    let cfg = ListenConfig {
        poll_min: Duration::from_millis(20),
        poll_max: Duration::from_millis(320),
        jitter: 0.0,
        ..quick(WakeMode::Poll)
    };
    let mut polling = Listener::new(w.gate.daemon(), "b", cfg).unwrap();
    let ps = polling.stats();
    assert_eq!(
        listen(&mut polling, Duration::from_millis(1500)).await,
        ListenOutcome::Idle
    );
    let pulls = ps.snapshot().pulls;
    // 20+40+80+160+320 = 620 ms for five pulls, then one per 320 ms: about
    // eight, against 75 at a fixed 20 ms.
    assert!(
        (3..=12).contains(&pulls),
        "backoff keeps polls low: {pulls}"
    );
}

// ---- watcher expiry and outages ----------------------------------------------

/// A watch whose socket is cut (a middlebox, a restart) reconnects with
/// backoff and the next send still wakes the listener.
#[tokio::test]
async fn a_severed_watch_reconnects_and_still_wakes() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let token = CancelToken::new();
    let t = token.clone();
    let parked = tokio::spawn(async move {
        let out = l.listen(Duration::from_secs(60), &t).await;
        (l, out)
    });
    until("first watch up", || stats.snapshot().watch_connects >= 1).await;
    w.gate.sever();
    until("watch reconnected", || stats.snapshot().watch_connects >= 2).await;
    send(&w, "a", "b", "after the cut").await;
    let (_, out) = tokio::time::timeout(PATIENCE, parked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bodies(&out.unwrap()), ["after the cut"]);
}

/// The watch is re-opened on schedule (`watch_ttl`) even when nothing is
/// wrong, and mail that lands in the gap between two watches is announced by
/// the new one's connect frame.
#[tokio::test]
async fn the_watch_is_renewed_before_it_can_go_stale() {
    let w = world(&["a", "b"]).await;
    let cfg = ListenConfig {
        watch_ttl: Duration::from_millis(150),
        ..quick(WakeMode::Watch)
    };
    let mut l = Listener::new(w.gate.daemon(), "b", cfg).unwrap();
    let stats = l.stats();
    let token = CancelToken::new();
    let t = token.clone();
    let parked = tokio::spawn(async move {
        let out = l.listen(Duration::from_secs(60), &t).await;
        (l, out)
    });
    until("renewed twice", || stats.snapshot().watch_connects >= 3).await;
    send(&w, "a", "b", "between watches").await;
    let (_, out) = tokio::time::timeout(PATIENCE, parked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bodies(&out.unwrap()), ["between watches"]);
}

/// While the daemon is unreachable `listen` retries inside its budget and
/// then says so; the next call, once it is back, delivers the mail that was
/// waiting, once.
#[tokio::test]
async fn a_daemon_outage_is_reported_and_the_next_listen_resumes() {
    for wake in [WakeMode::Watch, WakeMode::Poll] {
        let w = world(&["a", "b"]).await;
        send(&w, "a", "b", "kept safe").await;
        let mut l = Listener::new(w.gate.daemon(), "b", quick(wake)).unwrap();
        let stats = l.stats();
        w.gate.set_up(false);
        w.gate.sever();
        let out = listen(&mut l, Duration::from_millis(500)).await;
        assert!(
            matches!(out, ListenOutcome::Unreachable { .. }),
            "{wake}: {out:?}"
        );
        assert!(stats.snapshot().pull_failures >= 2, "retried with backoff");
        w.gate.set_up(true);
        let out = listen(&mut l, Duration::from_secs(30)).await;
        assert_eq!(bodies(&out), ["kept safe"], "{wake}");
        assert_eq!(
            listen(&mut l, Duration::from_millis(100)).await,
            ListenOutcome::Idle
        );
    }
}

/// The daemon coming back during a long `listen` is invisible to the caller:
/// one call, one batch.
#[tokio::test]
async fn a_restart_during_one_listen_is_retried_not_surfaced() {
    let w = world(&["a", "b"]).await;
    send(&w, "a", "b", "across the restart").await;
    w.gate.set_up(false);
    w.gate.sever();
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let listening = tokio::spawn(async move {
        let out = listen(&mut l, Duration::from_secs(60)).await;
        (l, out)
    });
    until("pulls failed while down", || {
        stats.snapshot().pull_failures >= 2
    })
    .await;
    w.gate.set_up(true);
    let (_, out) = listening.await.unwrap();
    assert_eq!(bodies(&out), ["across the restart"]);
}

// ---- duplicates, resume, cancellation, flow control --------------------------

/// A message the previous process already handed out (its key is in the saved
/// state) is dropped when the daemon hands it out again, which is what a
/// journal replay after a crash does; new mail beside it is delivered.
#[tokio::test]
async fn a_resumed_listener_drops_what_it_already_delivered() {
    let w = world(&["a", "b"]).await;
    send(&w, "a", "b", "old news").await;
    send(&w, "a", "b", "fresh").await;
    // What the first process saw: pull the page by hand to learn the key.
    let history = w
        .gate
        .daemon()
        .call("GET", "/history/a", None)
        .await
        .unwrap();
    let first = history["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["body"] == "old news")
        .expect("old news is in history")
        .clone();
    let state = ListenState {
        seen: vec![message_key(&first).expect("key")],
    };
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Poll))
        .unwrap()
        .resume(&state);
    let stats = l.stats();
    let out = listen(&mut l, Duration::from_secs(30)).await;
    assert_eq!(bodies(&out), ["fresh"]);
    let ListenOutcome::Mail(batch) = out else {
        unreachable!()
    };
    assert_eq!(batch.duplicates, 1);
    assert_eq!(stats.snapshot().duplicates, 1);
    // The state a caller saves holds both keys, oldest first.
    assert_eq!(l.state().seen.len(), 2);
}

/// Several wakes for several messages cost extra empty pulls at most: every
/// message is delivered once, in order, across however many batches.
#[tokio::test]
async fn a_burst_of_notifications_delivers_each_message_once() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let token = CancelToken::new();
    let t = token.clone();
    let task = tokio::spawn(async move {
        let mut got = Vec::new();
        while got.len() < 30 {
            let ListenOutcome::Mail(batch) =
                l.listen(Duration::from_secs(60), &t).await.expect("listen")
            else {
                panic!("expected mail");
            };
            got.extend(
                batch
                    .messages
                    .iter()
                    .map(|m| m["body"].as_str().unwrap().to_string()),
            );
        }
        got
    });
    for n in 0..30 {
        send(&w, "a", "b", &format!("m{n}")).await;
        if n % 7 == 0 {
            tokio::task::yield_now().await;
        }
    }
    let got = tokio::time::timeout(PATIENCE, task).await.unwrap().unwrap();
    let want: Vec<String> = (0..30).map(|n| format!("m{n}")).collect();
    assert_eq!(got, want);
    assert_eq!(stats.snapshot().delivered, 30);
    assert_eq!(stats.snapshot().duplicates, 0);
}

/// Cancelling a parked `listen` returns promptly, and mail sent afterwards is
/// delivered to the next `listen` once.
#[tokio::test]
async fn cancelling_a_parked_listen_loses_nothing() {
    let w = world(&["a", "b"]).await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Watch)).unwrap();
    let stats = l.stats();
    let token = CancelToken::new();
    let t = token.clone();
    let parked = tokio::spawn(async move {
        let out = l.listen(Duration::from_secs(60), &t).await;
        (l, out)
    });
    until("parked", || stats.snapshot().pulls >= 1).await;
    token.cancel();
    let (mut l, out) = tokio::time::timeout(PATIENCE, parked)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(out.unwrap(), ListenOutcome::Cancelled);
    send(&w, "a", "b", "after cancel").await;
    let out = listen(&mut l, Duration::from_secs(30)).await;
    assert_eq!(bodies(&out), ["after cancel"]);
}

/// Dropping the `listen` future (a harness timeout) between the daemon taking
/// the mail and the listener reading the reply must not lose the page: the
/// pull runs on its own task and the next `listen` collects it.
#[tokio::test]
async fn dropping_a_listen_future_keeps_the_pull_in_flight() {
    let w = world(&["a", "b"]).await;
    send(&w, "a", "b", "in flight").await;
    let mut l = Listener::new(w.gate.daemon(), "b", quick(WakeMode::Poll)).unwrap();
    // Poll the future exactly once, so the pull is sent, then drop it.
    {
        let token = CancelToken::new();
        let fut = l.listen(Duration::from_secs(30), &token);
        tokio::pin!(fut);
        // Exactly one poll. A zero `timeout` is not that: the timer rounds up
        // to a millisecond, and a quick pull could finish inside it.
        let polled = std::future::poll_fn(|cx| std::task::Poll::Ready(fut.as_mut().poll(cx))).await;
        assert!(polled.is_pending(), "still waiting on the pull");
    }
    let out = listen(&mut l, Duration::from_secs(30)).await;
    assert_eq!(bodies(&out), ["in flight"]);
    let pulls = l.stats().snapshot().pulls;
    assert_eq!(pulls, 1, "the second listen collected the first one's pull");
}

/// A page is at most `limit` messages, `remaining` counts what is still
/// queued, and calling `listen` again drains it without waiting.
#[tokio::test]
async fn a_backlog_drains_in_bounded_pages() {
    let w = world(&["a", "b"]).await;
    for n in 0..25 {
        send(&w, "a", "b", &format!("m{n}")).await;
    }
    let cfg = ListenConfig {
        limit: 10,
        ..quick(WakeMode::Poll)
    };
    let mut l = Listener::new(w.gate.daemon(), "b", cfg).unwrap();
    let mut sizes = Vec::new();
    let mut remaining = Vec::new();
    for _ in 0..3 {
        let ListenOutcome::Mail(b) = listen(&mut l, Duration::from_secs(30)).await else {
            panic!("mail");
        };
        sizes.push(b.messages.len());
        remaining.push(b.remaining);
    }
    assert_eq!(sizes, [10, 10, 5]);
    assert_eq!(remaining, [15, 5, 0]);
}

// ---- sessions ------------------------------------------------------------------

/// A second session for the same name is refused with `inbox_leased`; that is
/// not retried, it is the caller's answer.
#[tokio::test]
async fn another_session_holding_the_lease_is_a_hard_error() {
    let w = world(&["a", "b"]).await;
    send(&w, "a", "b", "mine").await;
    let cfg = |session: &str| ListenConfig {
        session: Some(session.to_string()),
        ..quick(WakeMode::Poll)
    };
    let mut first = Listener::new(w.gate.daemon(), "b", cfg("session-one-aaaa")).unwrap();
    let mut second = Listener::new(w.gate.daemon(), "b", cfg("session-two-bbbb")).unwrap();
    assert_eq!(
        bodies(&listen(&mut first, Duration::from_secs(30)).await),
        ["mine"]
    );
    let err = second
        .listen(Duration::from_secs(30), &CancelToken::new())
        .await
        .expect_err("the lease is held");
    assert_eq!(err.daemon_code(), Some("inbox_leased"), "{err}");
    assert_eq!(second.stats().snapshot().pull_failures, 0, "not retried");
}

/// An unregistered name is a hard error too, not an outage.
#[tokio::test]
async fn an_unregistered_name_fails_fast() {
    let w = world(&["a"]).await;
    let mut l = Listener::new(w.gate.daemon(), "ghost", quick(WakeMode::Poll)).unwrap();
    let err = l
        .listen(Duration::from_secs(30), &CancelToken::new())
        .await
        .expect_err("unregistered");
    assert_eq!(err.daemon_code(), Some("unregistered"), "{err}");
}

// ---- two synthetic agents, end to end ----------------------------------------

/// One synthetic agent: listens, and answers every `ping N` with `pong N`
/// until it has heard `rounds` messages. Returns what it heard, in order.
async fn agent(
    daemon: Daemon,
    bus: Arc<Bus>,
    me: &'static str,
    peer: &'static str,
    wake: WakeMode,
    rounds: usize,
) -> Vec<String> {
    let mut l = Listener::new(daemon, me, quick(wake)).unwrap();
    let cancel = CancelToken::new();
    let mut heard = Vec::new();
    while heard.len() < rounds {
        match l
            .listen(Duration::from_secs(60), &cancel)
            .await
            .expect("listen")
        {
            ListenOutcome::Mail(batch) => {
                for m in batch.messages {
                    let body = m["body"].as_str().expect("body").to_string();
                    if let Some(n) = body.strip_prefix("ping ") {
                        bus.send(&name(me), &name(peer), format!("pong {n}"))
                            .await
                            .expect("reply");
                    }
                    heard.push(body);
                }
            }
            ListenOutcome::Idle => {}
            other => panic!("{me}: {other:?}"),
        }
    }
    heard
}

/// Two agents, one woken by a watch and one polling, talk through the daemon
/// while the gate cuts every connection twice. Each hears every message
/// exactly once, in order.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_agents_one_watching_one_polling_survive_cuts() {
    const ROUNDS: usize = 20;
    let w = world(&["watcher", "poller"]).await;
    let watcher = tokio::spawn(agent(
        w.gate.daemon(),
        w.bus.clone(),
        "watcher",
        "poller",
        WakeMode::Watch,
        ROUNDS,
    ));
    let poller = tokio::spawn(agent(
        w.gate.daemon(),
        w.bus.clone(),
        "poller",
        "watcher",
        WakeMode::Poll,
        ROUNDS,
    ));
    // The poller opens, the watcher answers: ROUNDS pings from the poller's
    // side, so the poller hears ROUNDS pongs and the watcher ROUNDS pings.
    for n in 0..ROUNDS {
        send(&w, "poller", "watcher", &format!("ping {n}")).await;
        if n == 5 || n == 12 {
            w.gate.sever();
        }
        tokio::task::yield_now().await;
    }
    let heard_by_watcher = tokio::time::timeout(PATIENCE, watcher)
        .await
        .unwrap()
        .unwrap();
    let heard_by_poller = tokio::time::timeout(PATIENCE, poller)
        .await
        .unwrap()
        .unwrap();
    let pings: Vec<String> = (0..ROUNDS).map(|n| format!("ping {n}")).collect();
    let pongs: Vec<String> = (0..ROUNDS).map(|n| format!("pong {n}")).collect();
    assert_eq!(heard_by_watcher, pings);
    assert_eq!(heard_by_poller, pongs);
}

// ---- the command line ----------------------------------------------------------

fn parse(
    line: &str,
) -> Result<mentischat::client::cli::Command, mentischat::client::cli::UsageError> {
    let args: Vec<String> = line.split_whitespace().map(str::to_string).collect();
    mentischat::client::cli::parse_with(&args, |_| None)
}

/// `client listen` takes its timeout, page count, wake mode, page size,
/// session and state file, with a one-page 25-second watch as the default.
#[test]
fn listen_flags_build_the_options() {
    use mentischat::client::cli::Command;
    let Command::Listen { agent, options, .. } = parse("listen --agent Vega").unwrap() else {
        panic!("not a listen command");
    };
    assert_eq!(agent, "Vega");
    assert_eq!((options.timeout_secs, options.batches), (25, 1));
    assert_eq!(options.config.wake, WakeMode::Watch);
    assert_eq!(options.state_file, None);

    let line = "listen --agent Vega --timeout 90 --batches 0 --wake poll --limit 8 \
                --session abcdef0123456789 --state-file /tmp/s.json";
    let Command::Listen { options, .. } = parse(line).unwrap() else {
        panic!("not a listen command");
    };
    assert_eq!((options.timeout_secs, options.batches), (90, 0));
    assert_eq!(options.config.wake, WakeMode::Poll);
    assert_eq!(options.config.limit, 8);
    assert_eq!(options.config.session.as_deref(), Some("abcdef0123456789"));
    assert_eq!(
        options.state_file.as_deref(),
        Some(std::path::Path::new("/tmp/s.json"))
    );
}

/// Each bad value is a usage error that names the flag.
#[test]
fn listen_rejects_bad_flag_values() {
    for (flag, value) in [
        ("--timeout", "0"),
        ("--timeout", "soon"),
        ("--batches", "-1"),
        ("--wake", "push"),
        ("--limit", "0"),
        ("--limit", "257"),
        ("--session", "short"),
    ] {
        let err = parse(&format!("listen --agent Vega {flag} {value}")).unwrap_err();
        assert!(err.0.contains(flag), "{flag} {value}: {err}");
    }
    assert!(parse("listen").is_err(), "needs --agent");
}
