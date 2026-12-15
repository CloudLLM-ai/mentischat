//! Agent identity is the key and the name; a *session* is one running process
//! acting as it. These tests pin the inbox lease that keeps two sessions of
//! one name from draining each other's mail or cutting each other's stream in
//! a loop: takeover, cooldown, expiry, reconnect fencing, stale acks, the HTTP
//! fallback, and old clients that name no session. Time moves only by the
//! manual clock.

mod common;

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use common::{bus_with_clock, name, ManualClock};
use mentischat::bus::{
    Bus, LeaseTiming, Retention, SessionId, StreamSession, LEASE_GRACE_MS, TAKEOVER_COOLDOWN_MS,
};
use mentischat::errors::MailboxError;
use mentischat::names::RoomName;

fn sid(tag: &str) -> SessionId {
    SessionId::parse(&format!("session-{tag}")).expect("valid session id")
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

async fn setup(tag: &str) -> (tempfile::TempDir, Arc<Bus>, ManualClock) {
    let (dir, bus, clock) = bus_with_clock(tag, Retention::default());
    bus.register(&name("a")).await.unwrap();
    bus.register(&name("b")).await.unwrap();
    (dir, bus, clock)
}

fn open_as(bus: &Bus, who: &SessionId) -> Result<StreamSession, MailboxError> {
    bus.open_stream_as(&name("b"), Some(who))
}

async fn pull_as(bus: &Bus, who: Option<&SessionId>) -> Result<Vec<String>, MailboxError> {
    bus.check_inbox_as(&name("b"), 0, None, who)
        .await
        .map(|p| p.messages.into_iter().map(|m| m.body).collect())
}

async fn tell(bus: &Bus, body: &str) {
    bus.send(&name("a"), &name("b"), body.into()).await.unwrap();
}

fn is_leased(e: &MailboxError) -> bool {
    matches!(e, MailboxError::InboxLeased { .. })
}

/// A session id is 8 to 64 of letters, digits, `_` and `-`; it round-trips
/// through `Display` and `FromStr`, and a generated one is always valid.
#[test]
fn a_session_id_has_a_strict_grammar_and_round_trips() {
    for ok in ["abcdefgh", "A_b-9xyz", &"x".repeat(64)] {
        let id = SessionId::parse(ok).expect(ok);
        assert_eq!(id.to_string().parse::<SessionId>().unwrap(), id);
        assert_eq!(id.as_str(), ok);
    }
    for bad in [
        "",
        "short",
        "has space!",
        "ünïcode-id",
        &"x".repeat(65),
        "a/b/c/d/e",
    ] {
        assert!(
            matches!(SessionId::parse(bad), Err(MailboxError::InvalidBody)),
            "{bad:?}"
        );
    }
    let fresh = SessionId::generate().unwrap();
    assert_eq!(SessionId::parse(fresh.as_str()).unwrap(), fresh);
    assert_ne!(SessionId::generate().unwrap(), fresh);
}

/// The regression behind #39: the session that lost the stream used to fall
/// back to HTTP and read the mail meant for the one that has it.
#[tokio::test]
async fn a_displaced_session_cannot_drain_the_holders_mail_over_http() {
    let (_d, bus, _clock) = setup("drain").await;
    let (one, two) = (sid("one"), sid("two"));
    let stream = open_as(&bus, &one).unwrap();
    tell(&bus, "for-one").await;

    let refused = pull_as(&bus, Some(&two)).await.unwrap_err();
    assert!(is_leased(&refused), "{refused:?}");
    // The anonymous caller (an old client, a script) is fenced the same way.
    assert!(is_leased(&pull_as(&bus, None).await.unwrap_err()));

    let push = bus
        .stream_push(&stream)
        .unwrap()
        .expect("mail for the holder");
    assert_eq!(push.messages[0].body, "for-one");
    assert_eq!(
        bus.stream_ack(&stream, push.messages[0].id.parse().unwrap()),
        Ok(1)
    );
}

/// A refused pull reads nothing and changes nothing: the mail stays unread for
/// the holder and is delivered exactly once when the lease lapses.
#[tokio::test]
async fn a_refused_pull_leaves_the_mail_untouched() {
    let (_d, bus, clock) = setup("untouched").await;
    let (one, two) = (sid("one"), sid("two"));
    let stream = open_as(&bus, &one).unwrap();
    tell(&bus, "x").await;
    drop(stream);

    for _ in 0..5 {
        assert!(is_leased(&pull_as(&bus, Some(&two)).await.unwrap_err()));
    }
    assert_eq!(bus.stats().await.unwrap().unread, 1);

    // After the grace nobody holds it: the next session gets the mail once.
    clock.advance(ms(LEASE_GRACE_MS + 1));
    assert_eq!(pull_as(&bus, Some(&two)).await.unwrap(), ["x"]);
    assert!(pull_as(&bus, Some(&two)).await.unwrap().is_empty());
}

/// An unexpired lease outlives the stream by the grace, retrying the pull
/// carries a hint, and the hint is bounded.
#[tokio::test]
async fn the_lease_outlives_the_stream_by_the_grace_and_then_lapses() {
    let (_d, bus, clock) = setup("grace").await;
    let (one, two) = (sid("one"), sid("two"));
    drop(open_as(&bus, &one).unwrap());

    clock.advance(ms(LEASE_GRACE_MS - 1));
    match pull_as(&bus, Some(&two)).await.unwrap_err() {
        MailboxError::InboxLeased {
            agent,
            retry_after_ms,
        } => {
            assert!(agent.eq_ignore_ascii_case("b"), "{agent}");
            assert!(
                (1..=LEASE_GRACE_MS).contains(&retry_after_ms),
                "{retry_after_ms}"
            );
        }
        other => panic!("expected inbox_leased, got {other:?}"),
    }
    clock.advance(ms(2));
    assert!(pull_as(&bus, Some(&two)).await.is_ok());
}

/// A session that lost its connection keeps its place: nobody else reads in
/// the gap, and its unacknowledged mail comes back to it, in order, nothing
/// lost.
#[tokio::test]
async fn a_reconnecting_session_gets_its_unacknowledged_mail_back() {
    let (_d, bus, clock) = setup("reconnect").await;
    let (one, two) = (sid("one"), sid("two"));
    let first = open_as(&bus, &one).unwrap();
    tell(&bus, "m1").await;
    tell(&bus, "m2").await;
    assert_eq!(bus.stream_push(&first).unwrap().unwrap().messages.len(), 2);
    drop(first); // the connection is lost before any ack

    clock.advance(ms(1_000));
    assert!(is_leased(&pull_as(&bus, Some(&two)).await.unwrap_err()));
    let second = open_as(&bus, &one).expect("the holder reconnects at once");
    let again = bus.stream_push(&second).unwrap().unwrap();
    let got: Vec<_> = again.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(got, ["m1", "m2"]);
}

/// A stale ack from a displaced stream acknowledges nothing, whatever id it
/// names, and cannot mark the new holder's mail read.
#[tokio::test]
async fn a_stale_ack_from_a_displaced_stream_is_ignored() {
    let (_d, bus, clock) = setup("stale").await;
    let (one, two) = (sid("one"), sid("two"));
    let old = open_as(&bus, &one).unwrap();
    tell(&bus, "x").await;
    tell(&bus, "y").await;
    assert_eq!(bus.stream_push(&old).unwrap().unwrap().messages.len(), 2);

    clock.advance(ms(TAKEOVER_COOLDOWN_MS));
    let new = open_as(&bus, &two).expect("takeover after the cooldown");
    assert!(old.taken_over());
    assert_eq!(
        bus.stream_ack(&old, u64::MAX),
        Ok(0),
        "stale ack covers nothing"
    );
    assert!(
        bus.stream_push(&old).unwrap().is_none(),
        "stale push gets nothing"
    );

    let fresh = bus.stream_push(&new).unwrap().unwrap();
    assert_eq!(fresh.messages.len(), 2, "returned to the holder, unread");
    assert_eq!(bus.stream_ack(&new, u64::MAX), Ok(2));
    // The old session dropping later must not release the new holder's lease.
    drop(old);
    tell(&bus, "z").await;
    assert!(is_leased(&pull_as(&bus, Some(&one)).await.unwrap_err()));
    assert_eq!(
        bus.stream_push(&new).unwrap().unwrap().messages[0].body,
        "z"
    );
}

/// Takeover works, but not twice within the cooldown: two sessions on one name
/// change hands at most once per cooldown instead of cutting each other off
/// forever.
#[tokio::test]
async fn takeover_is_rate_limited_so_two_sessions_cannot_loop() {
    let (_d, bus, clock) = setup("loop").await;
    let sessions = [sid("one"), sid("two")];
    let mut holder = 0usize;
    let mut live = Some(open_as(&bus, &sessions[0]).unwrap());
    let mut takeovers = 0u32;
    let mut refusals = 0u32;
    for _ in 0..30 {
        clock.advance(ms(1_000));
        let challenger = 1 - holder;
        match open_as(&bus, &sessions[challenger]) {
            Ok(session) => {
                live = Some(session);
                holder = challenger;
                takeovers += 1;
            }
            Err(MailboxError::InboxLeased { retry_after_ms, .. }) => {
                assert!(retry_after_ms <= TAKEOVER_COOLDOWN_MS);
                refusals += 1;
            }
            Err(other) => panic!("unexpected {other:?}"),
        }
    }
    drop(live);
    // 30 s of attempts, one a second, cooldown 5 s: bounded, never starved.
    assert!(takeovers >= 1, "the challenger eventually gets in");
    assert!(
        takeovers <= 30 / (TAKEOVER_COOLDOWN_MS as u32 / 1_000) + 1,
        "{takeovers}"
    );
    assert_eq!(takeovers + refusals, 30);
}

/// The holder can always reopen its own stream, even within the cooldown: a
/// session is never locked out of itself.
#[tokio::test]
async fn a_session_can_always_replace_its_own_stream() {
    let (_d, bus, _clock) = setup("self").await;
    let one = sid("one");
    let first = open_as(&bus, &one).unwrap();
    let second = open_as(&bus, &one).expect("same session, no cooldown");
    assert!(first.taken_over());
    assert!(!second.taken_over());
}

/// A stream whose holder is gone (dropped, not live) can be taken by a
/// restarted session at once, but the old session cannot then take it back
/// inside the cooldown.
#[tokio::test]
async fn a_dead_holders_stream_is_taken_at_once_and_not_taken_back() {
    let (_d, bus, clock) = setup("dead").await;
    let (one, two) = (sid("one"), sid("two"));
    drop(open_as(&bus, &one).unwrap());
    clock.advance(ms(500));
    let new = open_as(&bus, &two).expect("a restart does not wait for the grace");
    clock.advance(ms(500));
    assert!(is_leased(&open_as(&bus, &one).err().expect("refused")));
    clock.advance(ms(TAKEOVER_COOLDOWN_MS));
    drop(new);
    assert!(
        open_as(&bus, &one).is_ok(),
        "no starvation once the cooldown passes"
    );
}

/// HTTP-only sessions are fenced too: the first to read holds the lease for
/// the grace, the other gets `inbox_leased`, and a session that keeps reading
/// keeps its lease.
#[tokio::test]
async fn two_http_only_sessions_fence_each_other_and_a_busy_one_keeps_its_lease() {
    let (_d, bus, clock) = setup("http").await;
    let (one, two) = (sid("one"), sid("two"));
    assert!(pull_as(&bus, Some(&one)).await.is_ok());
    for _ in 0..4 {
        clock.advance(ms(LEASE_GRACE_MS - 1_000));
        assert!(is_leased(&pull_as(&bus, Some(&two)).await.unwrap_err()));
        assert!(
            pull_as(&bus, Some(&one)).await.is_ok(),
            "renewed by reading"
        );
    }
    clock.advance(ms(LEASE_GRACE_MS + 1));
    assert!(
        pull_as(&bus, Some(&two)).await.is_ok(),
        "an idle holder lapses"
    );
}

/// Old clients name no session and see the behaviour they always had: with no
/// named session around, a second stream takes over at once and pulls are
/// never refused.
#[tokio::test]
async fn callers_that_name_no_session_behave_as_before() {
    let (_d, bus, _clock) = setup("old").await;
    let first = bus.open_stream(&name("b")).unwrap();
    let second = bus
        .open_stream(&name("b"))
        .expect("immediate takeover, as always");
    assert!(first.taken_over());
    tell(&bus, "x").await;
    assert_eq!(bus.stream_push(&second).unwrap().unwrap().messages.len(), 1);
    drop(second);
    assert_eq!(pull_as(&bus, None).await.unwrap(), ["x"]);
    // A session that names itself after the anonymous stream ended is fenced
    // only by what holds the lease now: the anonymous holder's grace.
    assert!(is_leased(
        &pull_as(&bus, Some(&sid("new"))).await.unwrap_err()
    ));
}

/// A pull parked by a session that then loses the lease fails when mail
/// arrives instead of draining it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_pull_parked_across_a_takeover_does_not_drain_the_new_holders_mail() {
    let (_d, bus, _clock) = setup("parked").await;
    let (one, two) = (sid("one"), sid("two"));
    // Session one reads over HTTP and parks.
    assert!(pull_as(&bus, Some(&one)).await.is_ok());
    let parked = {
        let bus = bus.clone();
        let one = one.clone();
        tokio::spawn(async move {
            bus.check_inbox_as(&name("b"), 30_000, None, Some(&one))
                .await
        })
    };
    while bus.list_agents().await.unwrap().agents[1].presence.pulls == 0 {
        tokio::task::yield_now().await;
    }
    // Session two opens a stream (the holder has no live stream, so it takes
    // over at once), then mail arrives.
    let stream = open_as(&bus, &two).unwrap();
    tell(&bus, "secret").await;

    let outcome = parked.await.unwrap();
    assert!(
        matches!(outcome, Err(MailboxError::InboxLeased { .. })),
        "{outcome:?}"
    );
    let push = bus
        .stream_push(&stream)
        .unwrap()
        .expect("the holder still has it");
    assert_eq!(push.messages[0].body, "secret");
}

/// Race: one holder streams and acks while other sessions hammer HTTP pulls
/// and stream opens from other threads. Every message reaches the holder
/// exactly once, the challengers read nothing, and nobody errors in any other
/// way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn racing_sessions_never_split_or_duplicate_the_holders_mail() {
    const N: usize = 200;
    let (_d, bus, _clock) = setup("race").await;
    let holder = sid("holder");
    let stream = open_as(&bus, &holder).unwrap();

    let challengers: Vec<_> = (0..3)
        .map(|i| {
            let bus = bus.clone();
            let me = sid(&format!("chal{i}"));
            tokio::spawn(async move {
                let mut stolen = Vec::new();
                for round in 0..150 {
                    match bus.check_inbox_as(&name("b"), 0, None, Some(&me)).await {
                        Ok(page) => stolen.extend(page.messages.into_iter().map(|m| m.body)),
                        Err(MailboxError::InboxLeased { .. }) => {}
                        Err(other) => panic!("unexpected {other:?}"),
                    }
                    match bus.open_stream_as(&name("b"), Some(&me)) {
                        Ok(_) => panic!("a takeover inside the cooldown must be refused"),
                        Err(MailboxError::InboxLeased { .. }) => {}
                        Err(other) => panic!("unexpected {other:?}"),
                    }
                    if round % 8 == 0 {
                        tokio::task::yield_now().await;
                    }
                }
                stolen
            })
        })
        .collect();

    let sender = {
        let bus = bus.clone();
        tokio::spawn(async move {
            for i in 0..N {
                bus.send(&name("a"), &name("b"), format!("m{i}"))
                    .await
                    .unwrap();
                if i % 16 == 0 {
                    tokio::task::yield_now().await;
                }
            }
        })
    };

    // Bounded: if a challenger could steal mail the holder would wait for it
    // forever, so give up after a deadline and let the assertions say why.
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let mut seen = Vec::new();
    while seen.len() < N && std::time::Instant::now() < deadline {
        if let Some(push) = bus.stream_push(&stream).unwrap() {
            let last = push.messages.last().unwrap().id.parse().unwrap();
            seen.extend(push.messages.into_iter().map(|m| m.body));
            bus.stream_ack(&stream, last).unwrap();
        } else {
            tokio::task::yield_now().await;
        }
    }
    sender.await.unwrap();
    for c in challengers {
        assert!(
            c.await.unwrap().is_empty(),
            "a challenger read the holder's mail"
        );
    }
    assert_eq!(seen.len(), N, "the holder received every message in time");
    let unique: HashSet<_> = seen.iter().collect();
    assert_eq!(unique.len(), N, "every message exactly once");
    assert_eq!(
        seen,
        (0..N).map(|i| format!("m{i}")).collect::<Vec<_>>(),
        "in order"
    );
}

/// Room permissions do not depend on who holds the lease: a non-member still
/// cannot read or send, a member's room mail is fenced like direct mail, and
/// the member list is unchanged by lease churn.
#[tokio::test]
async fn lease_churn_changes_no_room_permission() {
    let (_d, bus, clock) = setup("rooms").await;
    bus.register(&name("c")).await.unwrap();
    let lobby = RoomName::parse("lobby").unwrap();
    bus.create_room(&name("a"), &lobby, false, None)
        .await
        .unwrap();
    bus.join_room(&name("b"), &lobby).await.unwrap();
    let rooms = |bus: Arc<Bus>| async move {
        serde_json::to_value(bus.list_rooms(&name("a")).await.unwrap()).unwrap()
    };
    let before = rooms(bus.clone()).await;

    let (one, two) = (sid("one"), sid("two"));
    let first = open_as(&bus, &one).unwrap();
    bus.send_room(&name("a"), &lobby, "hello".into())
        .await
        .unwrap();
    assert!(is_leased(&pull_as(&bus, Some(&two)).await.unwrap_err()));
    let push = bus.stream_push(&first).unwrap().unwrap();
    assert_eq!(push.messages[0].room.as_deref(), Some("lobby"));
    clock.advance(ms(TAKEOVER_COOLDOWN_MS));
    let second = open_as(&bus, &two).unwrap();
    drop(first);

    // The non-member is refused exactly as before; the leaseholder's room mail
    // came back to the member, not to a stranger.
    assert!(matches!(
        bus.send_room(&name("c"), &lobby, "hi".into()).await,
        Err(MailboxError::NotAMember { .. })
    ));
    assert!(matches!(
        bus.room_history(&name("c"), &lobby, None).await,
        Err(MailboxError::NotAMember { .. })
    ));
    let again = bus.stream_push(&second).unwrap().unwrap();
    assert_eq!(again.messages[0].body, "hello");
    assert_eq!(rooms(bus.clone()).await, before);
}

/// Zero timing is the behaviour from before sessions existed: any session
/// takes a live stream at once, and a lease ends with its stream. The knob
/// is per bus, and the defaults are the documented constants.
#[tokio::test]
async fn zero_lease_timing_restores_immediate_takeover_and_no_grace() {
    assert_eq!(
        LeaseTiming::default(),
        LeaseTiming {
            grace_ms: LEASE_GRACE_MS,
            takeover_cooldown_ms: TAKEOVER_COOLDOWN_MS,
        }
    );
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(&dir.path().join("zero"))
        .unwrap()
        .with_lease_timing(LeaseTiming {
            grace_ms: 0,
            takeover_cooldown_ms: 0,
        });
    bus.register(&name("b")).await.unwrap();
    let (one, two) = (sid("one"), sid("two"));
    let first = open_as(&bus, &one).unwrap();
    let second = open_as(&bus, &two).expect("no cooldown");
    assert!(first.taken_over());
    drop(second);
    assert!(
        pull_as(&bus, Some(&one)).await.is_ok(),
        "no grace: the lease ended with the stream"
    );
}

/// A named pull parked for longer than the lease grace keeps its lease: the
/// park loop renews it, so another session's pull cannot take the lease and
/// drain mail meant for the parked one (the default HTTP `check_inbox` path,
/// where `MAX_WAIT_MS` exceeds `LEASE_GRACE_MS`). Virtual time drives both the
/// park and the manual bus clock.
#[tokio::test(start_paused = true)]
async fn a_parked_named_pull_keeps_its_lease_past_the_grace() {
    let (_dir, bus, clock) = setup("parked-lease").await;
    let (first, second) = (sid("first00"), sid("second0"));
    let parked = {
        let bus = bus.clone();
        let first = first.clone();
        tokio::spawn(async move {
            bus.check_inbox_as(&name("b"), 30_000, None, Some(&first))
                .await
        })
    };
    tokio::task::yield_now().await;
    // Four 5 s steps: 20 s of bus time, past the 15 s grace.
    for _ in 0..4 {
        clock.advance(ms(5_000));
        tokio::time::sleep(ms(5_000)).await;
    }
    let err = pull_as(&bus, Some(&second)).await.expect_err("leased");
    assert!(is_leased(&err), "{err:?}");
    // The holder still gets its mail when it lands.
    tell(&bus, "for first").await;
    let page = parked.await.unwrap().expect("parked pull delivers");
    assert_eq!(page.messages.len(), 1);
}
