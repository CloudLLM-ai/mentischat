//! The inbox lease under arbitrary sequences of two sessions (and one that
//! names none) opening streams, dropping them, pulling over HTTP, acking,
//! sending and letting time pass. No reference lease is reimplemented; the
//! target asserts what the contract promises whatever the order:
//!
//! - a pull by a session other than the holder of a *live* stream is always
//!   refused `inbox_leased`, and a refused call reads nothing;
//! - a message is handed out at most once (to a pull, or by a stream push that
//!   is acked), and what was sent is either delivered, in flight, or unread;
//! - a refused stream open changes nothing: the holder's stream is not
//!   taken over.
//!
//! Determinism: an injected clock the harness advances, a paused
//! current-thread runtime, and only pulls with `wait_ms` 0.
#![no_main]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};

use arbitrary::Arbitrary;
use libfuzzer_sys::fuzz_target;
use mentischat::bus::{Bus, SessionId, StreamSession};
use mentischat::errors::MailboxError;
use mentischat::names::AgentName;

const MAX_OPS: usize = 96;
const BASE_MS: u64 = 1_700_000_000_000;

/// Who acts: two named sessions and the anonymous one.
#[derive(Arbitrary, Debug, Clone, Copy, PartialEq, Eq)]
enum Who {
    One,
    Two,
    Anonymous,
}

#[derive(Arbitrary, Debug)]
enum Op {
    Open(Who),
    DropStream,
    Pull(Who),
    PushAck,
    Send,
    /// Move the clock by this many milliseconds (up to a minute).
    Advance(u16),
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .expect("runtime")
    })
}

fn session(who: Who) -> Option<SessionId> {
    match who {
        Who::One => Some(SessionId::parse("fuzz-session-one").expect("valid")),
        Who::Two => Some(SessionId::parse("fuzz-session-two").expect("valid")),
        Who::Anonymous => None,
    }
}

fn is_leased(e: &MailboxError) -> bool {
    matches!(e, MailboxError::InboxLeased { .. })
}

fuzz_target!(|ops: Vec<Op>| {
    runtime().block_on(async {
        let clock = Arc::new(AtomicU64::new(BASE_MS));
        let c = clock.clone();
        let bus = Bus::new(std::path::Path::new("/nonexistent/mentischat-fuzz"))
            .expect("bus")
            .with_clock(move || c.load(Relaxed));
        let a = AgentName::parse("a").expect("name");
        let b = AgentName::parse("b").expect("name");
        bus.register(&a).await.expect("register a");
        bus.register(&b).await.expect("register b");

        let mut sent = 0u64;
        let mut delivered: BTreeSet<String> = BTreeSet::new();
        // The live stream and who opened it.
        let mut live: Option<(StreamSession, Who)> = None;

        for op in ops.iter().take(MAX_OPS) {
            match op {
                Op::Open(who) => match bus.open_stream_as(&b, session(*who).as_ref()) {
                    Ok(stream) => live = Some((stream, *who)),
                    Err(e) => {
                        assert!(is_leased(&e), "open failed: {e:?}");
                        // A refused open changes nothing.
                        if let Some((held, _)) = &live {
                            assert!(!held.taken_over(), "a refused open took the stream");
                        }
                    }
                },
                Op::DropStream => live = None,
                Op::Pull(who) => {
                    let got = bus.check_inbox_as(&b, 0, None, session(*who).as_ref()).await;
                    match got {
                        Ok(page) => {
                            if let Some((held, holder)) = &live {
                                assert!(
                                    !held.taken_over() && *holder == *who,
                                    "a pull by {who:?} was served beside {holder:?}'s live stream"
                                );
                            }
                            for m in page.messages {
                                assert!(delivered.insert(m.id.clone()), "{} delivered twice", m.id);
                            }
                        }
                        Err(e) => assert!(is_leased(&e), "pull failed: {e:?}"),
                    }
                }
                Op::PushAck => {
                    if let Some((stream, _)) = &live {
                        if stream.taken_over() {
                            // A displaced stream pushes and acks nothing.
                            assert!(bus.stream_push(stream).expect("push").is_none());
                            assert_eq!(bus.stream_ack(stream, u64::MAX).expect("ack"), 0);
                        } else if let Some(push) = bus.stream_push(stream).expect("push") {
                            let last = push.messages.last().map(|m| m.id.clone());
                            let ids: Vec<String> = push.messages.iter().map(|m| m.id.clone()).collect();
                            let up_to = last.and_then(|id| id.parse().ok()).unwrap_or(0);
                            let acked = bus.stream_ack(stream, up_to).expect("ack");
                            assert!(acked <= ids.len());
                            for id in ids.into_iter().take(acked) {
                                assert!(delivered.insert(id.clone()), "{id} delivered twice");
                            }
                        }
                    }
                }
                Op::Send => {
                    bus.send(&a, &b, "x".into()).await.expect("send");
                    sent += 1;
                }
                Op::Advance(ms) => {
                    clock.fetch_add(u64::from(*ms) % 60_000, Relaxed);
                }
            }
        }
        // Conservation: nothing is delivered that was not sent, and the rest
        // is still held for the agent, unread.
        drop(live);
        let unread = u64::try_from(bus.stats().await.expect("stats").unread).expect("count");
        assert_eq!(sent, delivered.len() as u64 + unread, "sent = delivered + unread");
    });
});
