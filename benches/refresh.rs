//! Cost of deciding which secure rooms a pull refreshes (#40), at 1, 10 and
//! 100 rooms. The HTTP calls a pull then makes are counted end to end by
//! `tests/client_refresh_sync.rs` (`--nocapture`); this bench shows the
//! decision itself is negligible next to one call.
//!
//! Run: `cargo bench --bench refresh`
//!
//! * `idle/{n}`: a settled plan, nothing due.
//! * `one_hint/{n}`: one hinted room among `n`, then recorded done.

use std::hint::black_box;
use std::time::Instant;

use criterion::{criterion_group, criterion_main, Criterion};
use mentischat::client::refresh::RefreshPlan;

fn settled(n: usize, now: Instant) -> (RefreshPlan, Vec<String>) {
    let known: Vec<String> = (0..n).map(|i| format!("room{i:03}")).collect();
    let mut plan = RefreshPlan::default();
    loop {
        let due = plan.due(&known, now);
        if due.is_empty() {
            return (plan, known);
        }
        for room in due {
            plan.done(&room, true, now);
        }
    }
}

fn plan(c: &mut Criterion) {
    let now = Instant::now();
    let mut group = c.benchmark_group("refresh_plan");
    for n in [1usize, 10, 100] {
        let (mut idle, known) = settled(n, now);
        group.bench_function(format!("idle/{n}"), |b| {
            b.iter(|| black_box(idle.due(black_box(&known), now)))
        });
        let (mut active, known) = settled(n, now);
        group.bench_function(format!("one_hint/{n}"), |b| {
            b.iter(|| {
                active.hint("room000");
                let due = active.due(&known, now);
                for room in &due {
                    active.done(room, true, now);
                }
                black_box(due)
            })
        });
    }
    group.finish();
}

criterion_group!(benches, plan);
criterion_main!(benches);
