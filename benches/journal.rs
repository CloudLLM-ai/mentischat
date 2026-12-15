//! Cost of the opt-in durable mail journal (#44) against volatile delivery:
//! the same workload (send `N` 256-byte messages, drain them with
//! `check_inbox`, commit what is queued) over a file-backed SQLite store in a
//! temporary directory.
//!
//! Run: `cargo bench --bench journal 2>&1 | tee journal-bench.txt`
//!
//! * `volatile`: no store, no journal (the mailbox as it is without
//!   `MENTISCHAT_PERSIST`).
//! * `store_only`: SQLite store attached, mail not journaled (the daemon's
//!   default): the price of persistence that does not cover mail.
//! * `journal/batch={n}/sync=normal`: the journal with `n` ops per commit.
//! * `journal/batch=256/sync={off,full}`: the sync policy at the default batch.
//!
//! Throughput is messages per second including their read marks; the
//! `latency` group times one `send` (inline commit included) in steady state.

use std::hint::black_box;
use std::time::Duration;

use criterion::{criterion_group, criterion_main, BatchSize, BenchmarkId, Criterion, Throughput};
use mentischat::bus::{Bus, JournalConfig, JournalSync, STORE_FILE};
use mentischat::names::AgentName;

const MESSAGES: u64 = 500;
const BODY: usize = 256;

fn agent(n: &str) -> AgentName {
    AgentName::parse(n).expect("valid bench name")
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("runtime")
}

/// How a bench bus is built.
#[derive(Clone, Copy)]
enum Mode {
    Volatile,
    StoreOnly,
    Journal(JournalConfig),
}

fn build(rt: &tokio::runtime::Runtime, mode: Mode) -> (tempfile::TempDir, Bus) {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = Bus::new(dir.path()).expect("bus");
    let bus = match mode {
        Mode::Volatile => bus,
        Mode::StoreOnly => bus.with_store(&dir.path().join(STORE_FILE)).expect("store"),
        Mode::Journal(config) => bus
            .with_store(&dir.path().join(STORE_FILE))
            .expect("store")
            .with_journal(config)
            .expect("journal"),
    };
    rt.block_on(async {
        bus.register(&agent("Ann")).await.expect("register");
        bus.register(&agent("Bob")).await.expect("register");
    });
    (dir, bus)
}

async fn workload(bus: &Bus, count: u64) {
    let body = "x".repeat(BODY);
    for _ in 0..count {
        bus.send(&agent("Ann"), &agent("Bob"), body.clone())
            .await
            .expect("send");
    }
    let mut drained = 0;
    while drained < count {
        let page = bus.check_inbox(&agent("Bob"), 0).await.expect("pull");
        drained += page.messages.len() as u64;
        black_box(&page);
    }
    let _ = bus.flush_journal();
}

fn cases() -> Vec<(String, Mode)> {
    let journal = |batch_max_ops, sync| {
        Mode::Journal(JournalConfig {
            batch_max_ops,
            sync,
            ..JournalConfig::default()
        })
    };
    let mut cases = vec![
        ("volatile".to_string(), Mode::Volatile),
        ("store_only".to_string(), Mode::StoreOnly),
    ];
    for batch in [1usize, 16, 256, 4096] {
        cases.push((
            format!("journal/batch={batch}/sync=normal"),
            journal(batch, JournalSync::Normal),
        ));
    }
    cases.push((
        "journal/batch=256/sync=off".into(),
        journal(256, JournalSync::Off),
    ));
    cases.push((
        "journal/batch=256/sync=full".into(),
        journal(256, JournalSync::Full),
    ));
    cases
}

fn throughput(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("mail_throughput");
    group.sample_size(10);
    group.measurement_time(Duration::from_secs(3));
    group.throughput(Throughput::Elements(MESSAGES));
    for (label, mode) in cases() {
        group.bench_function(BenchmarkId::from_parameter(label), |b| {
            b.iter_batched(
                || build(&rt, mode),
                |(dir, bus)| {
                    rt.block_on(workload(&bus, MESSAGES));
                    (dir, bus)
                },
                BatchSize::PerIteration,
            );
        });
    }
    group.finish();
}

fn latency(c: &mut Criterion) {
    let rt = runtime();
    let mut group = c.benchmark_group("send_latency");
    group.sample_size(20);
    group.measurement_time(Duration::from_secs(2));
    for (label, mode) in cases() {
        let (dir, bus) = build(&rt, mode);
        let body = "x".repeat(BODY);
        // The recipient's queue is capped, so every 256th send is followed by
        // a drain (the same cost in every mode, a small share of the mean).
        let sends = std::cell::Cell::new(0u32);
        group.bench_function(BenchmarkId::from_parameter(label), |b| {
            b.iter(|| {
                rt.block_on(async {
                    let sent = bus
                        .send(&agent("Ann"), &agent("Bob"), body.clone())
                        .await
                        .expect("send");
                    sends.set(sends.get() + 1);
                    if sends.get().is_multiple_of(256) {
                        while !bus
                            .check_inbox(&agent("Bob"), 0)
                            .await
                            .expect("pull")
                            .messages
                            .is_empty()
                        {}
                    }
                    black_box(sent)
                })
            });
        });
        drop((dir, bus));
    }
    group.finish();
}

criterion_group!(benches, throughput, latency);
criterion_main!(benches);
