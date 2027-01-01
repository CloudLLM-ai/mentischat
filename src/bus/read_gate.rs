//! Test seam and tests for the shutdown gate on role writes and read marks
//! ([`Bus::mark_room_read`] and [`Bus::read_direct_mail`]): a read mark made
//! while [`Bus::close`] runs is either in the snapshot close writes or
//! refused, never applied after it.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use super::Bus;
use crate::names::{AgentName, RoomName};

thread_local! {
    static HOOK: RefCell<Option<Box<dyn FnMut()>>> = const { RefCell::new(None) };
}

/// Run the installed hook, if any: called by writers once they hold the
/// gate and have found the bus open, before they change anything.
pub(super) fn checkpoint() {
    // Taken out while it runs so a hook that reaches back in does not loop.
    if let Some(mut hook) = HOOK.with(|h| h.borrow_mut().take()) {
        hook();
        HOOK.with(|h| *h.borrow_mut() = Some(hook));
    }
}

fn set_hook(hook: impl FnMut() + 'static) {
    HOOK.with(|h| *h.borrow_mut() = Some(Box::new(hook)));
}

fn who(raw: &str) -> AgentName {
    AgentName::parse(raw).expect("name")
}

/// Boss and Vega in `lobby`, over a bus that snapshots to its directory.
async fn party() -> (tempfile::TempDir, Arc<Bus>, RoomName) {
    let dir = tempfile::tempdir().expect("tempdir");
    let bus = Arc::new(Bus::new(dir.path()).expect("bus"));
    let room = RoomName::parse("lobby").expect("room");
    for n in ["Boss", "Vega"] {
        bus.register(&who(n)).await.expect("register");
    }
    bus.create_room(&who("Vega"), &room, false, None)
        .await
        .expect("create");
    bus.join_room(&who("Boss"), &room).await.expect("join");
    (dir, bus, room)
}

/// Start `close` on another thread and return once the bus is marked closed,
/// which is as far as it gets while an operation holds the gate.
fn close_in_background(bus: &Arc<Bus>) -> std::thread::JoinHandle<()> {
    let closer = {
        let bus = bus.clone();
        std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("runtime")
                .block_on(bus.close());
        })
    };
    while !bus.state.closed.load(Ordering::Relaxed) {
        assert!(!closer.is_finished(), "close ended without closing");
        std::thread::yield_now();
    }
    closer
}

/// Bodies `name` finds unread after a restart from the directory's snapshot.
async fn unread_after_restart(dir: &std::path::Path, name: &str) -> Vec<String> {
    let bus = Bus::new(dir).expect("restart");
    let page = bus
        .check_inbox_limit(&who(name), 0, Some(256))
        .await
        .expect("inbox");
    page.messages.iter().map(|m| m.body.to_string()).collect()
}

/// A room read mark holds the gate when it looks at the bus, so a close that
/// starts then waits for it.
#[tokio::test]
async fn a_room_read_mark_is_in_the_gate_when_it_checks_the_bus() {
    let (_dir, bus, room) = party().await;
    let id: u64 = bus
        .send_room(&who("Vega"), &room, "one".into())
        .await
        .expect("post")
        .id
        .parse()
        .expect("id");
    let watched = bus.clone();
    set_hook(move || assert!(watched.send_gate.is_entered_here(), "not in the gate"));

    bus.mark_room_read(&who("Boss"), &room, id).expect("mark");
}

/// A close that starts while a room is being marked read waits for the mark,
/// so the snapshot holds it and a restart does not bring the post back.
#[tokio::test]
async fn a_room_read_mark_made_while_closing_is_in_the_snapshot() {
    let (dir, bus, room) = party().await;
    let id: u64 = bus
        .send_room(&who("Vega"), &room, "one".into())
        .await
        .expect("post")
        .id
        .parse()
        .expect("id");
    let closer = Arc::new(std::sync::Mutex::new(None));
    let (hooked, slot) = (bus.clone(), closer.clone());
    set_hook(move || {
        *slot.lock().expect("slot") = Some(close_in_background(&hooked));
    });

    bus.mark_room_read(&who("Boss"), &room, id).expect("mark");
    closer
        .lock()
        .expect("slot")
        .take()
        .expect("hook ran")
        .join()
        .expect("close");
    drop(bus);

    assert!(unread_after_restart(dir.path(), "Boss").await.is_empty());
}

/// A mark that finds the bus already closed is refused and changes nothing.
#[tokio::test]
async fn a_room_read_mark_after_close_is_refused() {
    let (dir, bus, room) = party().await;
    let id: u64 = bus
        .send_room(&who("Vega"), &room, "one".into())
        .await
        .expect("post")
        .id
        .parse()
        .expect("id");
    bus.close().await;

    let refused = bus.mark_room_read(&who("Boss"), &room, id).unwrap_err();
    assert_eq!(refused.code(), "shutting_down");
    drop(bus);
    assert_eq!(unread_after_restart(dir.path(), "Boss").await, ["one"]);
}

/// A close that lands between two pages of direct mail stops the read: it
/// reports `shutting_down` and what the later pages held stays unread in the
/// snapshot, instead of being read past it.
#[tokio::test]
async fn reading_direct_mail_stops_at_a_close_between_pages() {
    let (dir, bus, _room) = party().await;
    for n in 0..80 {
        bus.send(&who("Vega"), &who("Boss"), format!("direct {n}"))
            .await
            .expect("send");
    }
    let closer = Arc::new(std::sync::Mutex::new(None));
    let (hooked, slot) = (bus.clone(), closer.clone());
    let mut first = true;
    set_hook(move || {
        if std::mem::take(&mut first) {
            *slot.lock().expect("slot") = Some(close_in_background(&hooked));
        }
    });

    let result = bus.read_direct_mail(&who("Boss")).await;
    closer
        .lock()
        .expect("slot")
        .take()
        .expect("hook ran")
        .join()
        .expect("close");
    drop(bus);

    assert_eq!(result.unwrap_err().code(), "shutting_down");
    let unread = unread_after_restart(dir.path(), "Boss").await;
    assert!(
        !unread.is_empty() && unread.len() < 80,
        "the first page was read and the rest was not: {}",
        unread.len()
    );
}

/// Role writers that pass the open check must finish before either final snapshot.
#[tokio::test]
async fn role_writers_drain_before_close() {
    for route in ["self", "operator", "register"] {
        check_draining_writer(route).await;
    }
}

#[tokio::test]
async fn role_writers_drain_keeper() {
    check_draining_writer("keeper").await;
}

#[tokio::test]
async fn role_writers_drain_key_binding() {
    check_draining_writer("bind").await;
}

async fn check_draining_writer(route: &'static str) {
    use super::{AgentRole, Registration, STORE_FILE};
    use crate::signed::{register_key_payload, set_role_payload, Keypair};

    for sqlite in [false, true] {
        let dir = tempfile::tempdir().expect("tempdir");
        let open = || {
            let bus = Bus::new(dir.path()).expect("bus");
            if sqlite {
                bus.with_store(&dir.path().join(STORE_FILE)).expect("store")
            } else {
                bus
            }
        };
        let bus = Arc::new(open());
        let agent = who("Vega");
        if route != "register" {
            bus.register(&agent).await.expect("register");
        }
        let keys = Keypair::from_seed([1; 32]);
        let key = keys.public();
        let signature = keys.sign(&register_key_payload("Vega", &key));
        if matches!(route, "self" | "operator") {
            crate::dashboard::operator::Operator::open(who("Boss"), Some(dir.path()))
                .unwrap()
                .present(&bus)
                .await
                .unwrap();
            bus.register_key(&agent, key, &signature).await.unwrap();
        }
        // An agent cannot make itself a Leader, so the self route is a
        // Chief stepping down and the register route asks for Member.
        if route == "self" {
            bus.operator_set_role(&agent, AgentRole::ChiefOfStaff)
                .await
                .expect("promote");
        }
        let expected = match route {
            "operator" => Some(AgentRole::ChiefOfStaff),
            _ => None,
        };
        let write = || async {
            match route {
                "bind" => bus.register_key(&agent, key, &signature).await.map(drop),
                "keeper" => {
                    bus.sync_system_rooms();
                    Ok(())
                }
                "self" => bus
                    .set_role(
                        &agent,
                        AgentRole::Member,
                        Some(super::KeyProof {
                            counter: 1,
                            signature: keys.sign(&set_role_payload("Vega", 1, "member")),
                        }),
                    )
                    .await
                    .map(drop),
                "operator" => bus
                    .operator_set_role(&agent, AgentRole::ChiefOfStaff)
                    .await
                    .map(drop),
                _ => bus
                    .register_with(
                        &agent,
                        Registration {
                            role: Some(AgentRole::Member),
                            ..Registration::default()
                        },
                    )
                    .await
                    .map(drop),
            }
        };
        let closer = Arc::new(std::sync::Mutex::new(None));
        let (hooked, slot) = (bus.clone(), closer.clone());
        set_hook(move || {
            assert!(hooked.send_gate.is_entered_here(), "{route} outside gate");
            *slot.lock().expect("slot") = Some(close_in_background(&hooked));
        });
        write().await.expect("accepted");
        closer
            .lock()
            .expect("slot")
            .take()
            .expect("hook ran")
            .join()
            .expect("close");
        if matches!(route, "self" | "operator") {
            for which in super::SystemRoom::ALL {
                let room = bus.state.system_room(which).expect("founded");
                assert_eq!(
                    room.inner.lock().members.contains_key("vega"),
                    expected.is_some_and(|role| which.admits(role)),
                    "{route} in {which}"
                );
            }
        }
        if route != "keeper" {
            assert_eq!(write().await.unwrap_err().code(), "shutting_down");
        }
        set_hook(|| {});
        drop(bus);
        assert_eq!(
            open().whois(&agent).await.expect("restored").role,
            expected,
            "{route}"
        );
    }
}

type JournalHook = Box<dyn Fn(&str)>;
thread_local! {
    static JOURNAL_HOOK: RefCell<Option<JournalHook>> = const { RefCell::new(None) };
}

pub(super) fn journal_checkpoint(stage: &str) {
    JOURNAL_HOOK.with(|h| {
        if let Some(hook) = h.borrow().as_ref() {
            hook(stage);
        }
    });
}

/// Hold the first mark on either side of the queue. A duplicate must wait or
/// warn, even when the pending queue is empty and the live cursor has moved.
#[tokio::test]
async fn duplicate_full_sync_reads_never_confirm_an_inflight_mark() {
    use super::{JournalConfig, JournalSync, StoreFault, STORE_FILE};
    use std::sync::mpsc;
    use std::time::Duration;

    for direct in [false, true] {
        for stage in ["before enqueue", "after dequeue"] {
            let dir = tempfile::tempdir().unwrap();
            let bus = Arc::new(
                Bus::new(dir.path())
                    .unwrap()
                    .with_store(&dir.path().join(STORE_FILE))
                    .unwrap()
                    .with_journal(JournalConfig {
                        sync: JournalSync::Full,
                        ..Default::default()
                    })
                    .unwrap(),
            );
            let room = RoomName::parse("lobby").unwrap();
            let (sender, reader) = (who("Vega"), who("Boss"));
            bus.register(&sender).await.unwrap();
            bus.register(&reader).await.unwrap();
            if direct {
                bus.send(&sender, &reader, "one".into()).await.unwrap();
            } else {
                bus.create_room(&sender, &room, false, None).await.unwrap();
                bus.join_room(&reader, &room).await.unwrap();
                bus.send_room(&sender, &room, "one".into()).await.unwrap();
            }
            let mark = move |bus: Arc<Bus>| {
                let (room, reader) = (room.clone(), reader.clone());
                async move {
                    if direct {
                        bus.read_direct_mail(&reader).await.unwrap()
                    } else {
                        bus.mark_room_read(&reader, &room, u64::MAX).unwrap()
                    }
                }
            };
            bus.inject_store_fault(Some(StoreFault::Write));
            let (start, go) = mpsc::channel();
            let (report, observed) = mpsc::channel();
            let duplicate = {
                let (bus, mark) = (bus.clone(), mark.clone());
                std::thread::spawn(move || {
                    go.recv_timeout(Duration::from_secs(10)).unwrap();
                    let waiting = report.clone();
                    JOURNAL_HOOK.with(|h| {
                        *h.borrow_mut() = Some(Box::new(move |at| {
                            if at == "waiting" {
                                waiting.send(false).unwrap();
                            }
                        }))
                    });
                    let result = tokio::runtime::Builder::new_current_thread()
                        .build()
                        .unwrap()
                        .block_on(mark(bus));
                    let _ = report.send(result.is_durable());
                    result
                })
            };
            JOURNAL_HOOK.with(|h| {
                *h.borrow_mut() = Some(Box::new(move |at| {
                    if at == stage {
                        start.send(()).unwrap();
                        assert!(
                            !observed.recv_timeout(Duration::from_secs(10)).unwrap(),
                            "confirmed {stage}, direct={direct}"
                        );
                    }
                }))
            });
            assert!(!mark(bus.clone()).await.is_durable());
            JOURNAL_HOOK.with(|h| *h.borrow_mut() = None);
            assert!(!duplicate.join().unwrap().is_durable());
            bus.inject_store_fault(None);
            assert!(mark(bus).await.is_durable());
        }
    }
}
