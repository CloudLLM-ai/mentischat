//! Loopback TCP against the local Unix socket and the shared ring, through
//! the real router and the real client (`Daemon`, `ClientStream`). Every
//! daemon here is in-process on port 0 and a socket in a temp folder; nothing
//! touches 9480 or `~/.cloudllm`.
//!
//! Run: `cargo bench --bench local`
//!
//! * `request/{tcp,unix}`: one `GET /health` through `Daemon::call`, a new
//!   connection each time as the client makes it.
//! * `direct/{tcp,unix,unix_ring}`: a direct message from the bus to an agent's
//!   open `/ws` stream, until the stream has it, then a plain ack: push latency.
//! * `room_16/{tcp,unix,unix_ring}`: one room message to 16 listening members,
//!   until every stream has it: fan-out.
//!
//! The push benches leave an untimed 3 ms gap before each message (see
//! [`pause`]), so they time delivery and not the daemon's coalescing window.
//!
//! After the clock stops each bench checks the work was done: every stream got
//! every message, and the ring benches read them from the ring.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use criterion::{criterion_group, criterion_main, Criterion};
use mentischat::bus::Bus;
use mentischat::client::stream::ClientStream;
use mentischat::client::Daemon;
use mentischat::local::{LocalListener, LocalTransport};
use mentischat::names::{AgentName, RoomName};
use mentischat::ring::RingWriter;

const BODY: &str = "Reply when you can: a message of ordinary length for an agent";
const ROOM_MEMBERS: usize = 16;

struct Served {
    _dir: tempfile::TempDir,
    bus: Arc<Bus>,
    tcp: SocketAddr,
    socket: PathBuf,
}

async fn serve(ring: bool) -> Served {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = Arc::new(Bus::new(&dir.path().join("daemon")).expect("bus"));
    let app = mentischat::build_router(bus.clone());
    let tcp_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let tcp = tcp_listener.local_addr().expect("addr");
    let tcp_app = app.clone();
    tokio::spawn(async move {
        let _ = axum::serve(
            mentischat::low_latency_listener(tcp_listener),
            tcp_app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let socket = dir.path().join("b.sock");
    let ring = ring.then(|| {
        Arc::new(RingWriter::create(&dir.path().join("b.ring"), 64 << 20, 1).expect("ring"))
    });
    let listener = LocalListener::bind(&socket).expect("socket");
    let local_app = app
        .layer(axum::Extension(LocalTransport { ring }))
        .into_make_service_with_connect_info::<SocketAddr>();
    tokio::spawn(async move {
        let _ = axum::serve(listener.into_serve(), local_app).await;
    });
    Served {
        _dir: dir,
        bus,
        tcp,
        socket,
    }
}

fn name(s: &str) -> AgentName {
    AgentName::parse(s).expect("name")
}

/// The three ways a local agent can be reached.
#[derive(Clone, Copy)]
enum Mode {
    Tcp,
    Unix,
    UnixRing,
}

impl Mode {
    fn label(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Unix => "unix",
            Self::UnixRing => "unix_ring",
        }
    }

    fn daemon(self, served: &Served) -> Daemon {
        match self {
            Self::Tcp => Daemon::new(served.tcp),
            Self::Unix | Self::UnixRing => Daemon::new(served.tcp).with_socket(&served.socket),
        }
    }
}

async fn open(daemon: &Daemon, agent: &str, mode: Mode) -> ClientStream {
    let stream = ClientStream::connect(daemon, agent).await.expect("stream");
    if matches!(mode, Mode::UnixRing) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !stream.reads_ring() {
            assert!(Instant::now() < deadline, "the stream never took the ring");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // Let `ring_ready` reach the daemon.
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    stream
}

/// Untimed gap between messages, longer than the daemon's 1 ms push
/// coalescing window: back to back, every push would wait out that window
/// and the bench would time the window, not the transport. Agents take
/// seconds per turn, so a lone message is the case that matters.
async fn pause() {
    tokio::time::sleep(Duration::from_millis(3)).await;
}

/// Wait until `stream` has `n` messages, ack them, and return their count.
async fn take(stream: &mut ClientStream, n: usize) -> usize {
    let mut got = 0;
    let mut top = 0;
    while got < n {
        let batch = stream
            .pull(256, Duration::from_secs(5))
            .await
            .expect("pull");
        assert!(!batch.messages.is_empty(), "a message within 5 s");
        got += batch.messages.len();
        top = top.max(batch.max_id.unwrap_or(0));
    }
    stream.ack(top).expect("ack");
    got
}

fn bench_local(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(4)
        .enable_all()
        .build()
        .expect("runtime");

    let mut group = c.benchmark_group("request");
    let served = rt.block_on(serve(false));
    for mode in [Mode::Tcp, Mode::Unix] {
        let daemon = mode.daemon(&served);
        group.bench_function(mode.label(), |b| {
            b.iter_custom(|iters| {
                rt.block_on(async {
                    let start = Instant::now();
                    for _ in 0..iters {
                        let health = daemon.call("GET", "/health", None).await.expect("health");
                        assert_eq!(health["ok"], true);
                    }
                    start.elapsed()
                })
            });
        });
    }
    group.finish();

    let mut group = c.benchmark_group("direct");
    for mode in [Mode::Tcp, Mode::Unix, Mode::UnixRing] {
        let served = rt.block_on(serve(matches!(mode, Mode::UnixRing)));
        let daemon = mode.daemon(&served);
        let mut stream = rt.block_on(async {
            served
                .bus
                .register(&name("sender"))
                .await
                .expect("register");
            served
                .bus
                .register(&name("reader"))
                .await
                .expect("register");
            open(&daemon, "reader", mode).await
        });
        let (from, to) = (name("sender"), name("reader"));
        let mut sent = 0usize;
        group.bench_function(mode.label(), |b| {
            b.iter_custom(|iters| {
                rt.block_on(async {
                    let mut total = Duration::ZERO;
                    for _ in 0..iters {
                        pause().await;
                        let start = Instant::now();
                        served
                            .bus
                            .send(&from, &to, BODY.to_string())
                            .await
                            .expect("send");
                        take(&mut stream, 1).await;
                        total += start.elapsed();
                    }
                    sent += iters as usize;
                    total
                })
            });
        });
        if matches!(mode, Mode::UnixRing) {
            assert_eq!(
                stream.ring_reads() as usize,
                sent,
                "every message came from the ring"
            );
        } else {
            assert_eq!(stream.ring_reads(), 0);
        }
    }
    group.finish();

    for (group_name, body) in [
        ("room_16", BODY.to_string()),
        ("room_16_32k", "x".repeat(32 * 1024)),
    ] {
        let mut group = c.benchmark_group(group_name);
        for mode in [Mode::Tcp, Mode::Unix, Mode::UnixRing] {
            let served = rt.block_on(serve(matches!(mode, Mode::UnixRing)));
            let daemon = mode.daemon(&served);
            let room = RoomName::parse("bench").expect("room");
            let mut streams = rt.block_on(async {
                served.bus.register(&name("host")).await.expect("register");
                served
                    .bus
                    .create_room(&name("host"), &room, false, None)
                    .await
                    .expect("create");
                let mut streams = Vec::new();
                for i in 0..ROOM_MEMBERS {
                    let member = format!("member{i}");
                    served.bus.register(&name(&member)).await.expect("register");
                    served
                        .bus
                        .join_room(&name(&member), &room)
                        .await
                        .expect("join");
                    streams.push(open(&daemon, &member, mode).await);
                }
                streams
            });
            let host = name("host");
            let mut sent = 0usize;
            group.bench_function(mode.label(), |b| {
                b.iter_custom(|iters| {
                    rt.block_on(async {
                        let mut total = Duration::ZERO;
                        for _ in 0..iters {
                            pause().await;
                            let start = Instant::now();
                            served
                                .bus
                                .send_room(&host, &room, body.clone())
                                .await
                                .expect("send");
                            let pulls = streams.iter_mut().map(|s| take(s, 1));
                            let got: usize = futures_util::future::join_all(pulls)
                                .await
                                .into_iter()
                                .sum();
                            assert_eq!(got, ROOM_MEMBERS);
                            total += start.elapsed();
                        }
                        sent += iters as usize;
                        total
                    })
                });
            });
            for s in &streams {
                let expected = if matches!(mode, Mode::UnixRing) {
                    sent as u64
                } else {
                    0
                };
                assert_eq!(s.ring_reads(), expected);
            }
        }
        group.finish();
    }
}

criterion_group!(benches, bench_local);
criterion_main!(benches);
