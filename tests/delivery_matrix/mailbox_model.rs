//! A small state machine against the full-sync daemon. Run longer with
//! `PROPTEST_CASES=256 cargo test --all-features --test delivery_matrix mailbox_model`.
//! Each step waits for pushes so a pull never races a lease. The trace fits
//! in a page and below the stream window, so open means all unread mail is held.

use super::*;
use proptest::prelude::*;

#[derive(Clone, Copy, Debug)]
enum Step {
    Direct,
    Post,
    Open,
    Drop,
    Read,
    Ack(bool),
    Restart,
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        4 => Just(Step::Direct),
        4 => Just(Step::Post),
        3 => Just(Step::Open),
        2 => Just(Step::Drop),
        2 => Just(Step::Read),
        3 => any::<bool>().prop_map(Step::Ack),
        1 => Just(Step::Restart),
    ]
}

/// A unique body identifies each send independently of the daemon's ids.
/// Remember the first id seen to check that redelivery preserves it.
#[derive(Default)]
struct Model {
    unread: Vec<String>,
    held: usize,
    ids: std::collections::HashMap<String, String>,
}

impl Model {
    fn compare(&mut self, page: Vec<(String, String)>) {
        assert_eq!(page.len(), self.unread.len() - self.held);
        for ((id, body), expected) in page.into_iter().zip(&self.unread[self.held..]) {
            assert_eq!(&body, expected);
            assert_eq!(self.ids.entry(body).or_insert_with(|| id.clone()), &id);
        }
    }

    fn read(&mut self, addr: SocketAddr) {
        self.compare(messages(&ok(addr, "GET", "/inboxes/Orion?limit=32", None)));
        self.unread.truncate(self.held);
    }
}

fn receiver(addr: SocketAddr) -> Value {
    ok(addr, "GET", "/agents", None)["agents"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["name"] == "Orion")
        .expect("receiver")
        .clone()
}

async fn exercise(steps: &[Step]) {
    let dir = tempfile::tempdir().unwrap();
    let mut daemon = start(dir.path(), Journal::Full);
    let sender = Actor::enroll(daemon.addr, "Vega", 1);
    let reader = Actor::enroll(daemon.addr, "Orion", 2);
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let fields = json!({"op":"create","description":"","public":true});
    ok(
        daemon.addr,
        "POST",
        "/signed/ops",
        Some(sender.room_op("Ops", 1, &create, fields)),
    );
    ok(
        daemon.addr,
        "POST",
        "/signed/ops",
        Some(reader.join("Ops", 1)),
    );

    let mut model = Model::default();
    let mut socket = None;
    // Drain even a trace ending in an unacknowledged push, then check for duplicates.
    for (index, step) in steps
        .iter()
        .copied()
        .chain([Step::Drop, Step::Read, Step::Read])
        .enumerate()
    {
        let addr = daemon.addr;
        match step {
            Step::Direct | Step::Post => {
                let counter = index as u64 + 2;
                let body = format!("{step:?}-{counter}");
                let (path, request) = if matches!(step, Step::Direct) {
                    ("/messages", sender.letter("Orion", counter, &body))
                } else {
                    ("/signed/ops", sender.post("Ops", counter, &body))
                };
                ok(addr, "POST", path, Some(request));
                model.unread.push(body);
            }
            Step::Open if socket.is_none() => {
                let url = format!("ws://{addr}/ws?agent=Orion");
                socket = Some(tokio_tungstenite::connect_async(url).await.unwrap().0);
                until("open", || receiver(addr)["presence"]["streams"] == 1);
            }
            Step::Drop if socket.is_some() => {
                drop(socket.take());
                until("release", || receiver(addr)["presence"]["streams"] == 0);
                model.held = 0;
            }
            Step::Read => model.read(addr),
            Step::Ack(all) if model.held > 0 => {
                let n = if all { model.held } else { 1 };
                let id: u64 = model.ids[&model.unread[n - 1]].parse().unwrap();
                let ack = json!({"type":"ack","upTo":id,"ref":index});
                let wire = socket.as_mut().unwrap();
                wire.send(Message::text(ack.to_string())).await.unwrap();
                let reply = next_frame(wire).await;
                assert_eq!(reply["type"], "acked", "{reply}");
                assert!(reply["warning"].is_null(), "{reply}");
                model.unread.drain(..n);
                model.held -= n;
            }
            Step::Restart => {
                daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
                socket = None;
                model.held = 0;
            }
            _ => {}
        }
        if let Some(wire) = &mut socket {
            if model.held < model.unread.len() {
                let mut pushed = Vec::new();
                while pushed.len() + model.held < model.unread.len() {
                    let frame = next_frame(wire).await;
                    assert_eq!(frame["type"], "messages", "{frame}");
                    pushed.extend(messages(&frame));
                }
                model.compare(pushed);
                model.held = model.unread.len();
            }
        }
        assert_eq!(
            receiver(daemon.addr)["queued"],
            model.unread.len(),
            "after step {index}: {step:?}"
        );
    }
}

proptest! {
    #![proptest_config(ProptestConfig {
        failure_persistence: Some(Box::new(proptest::test_runner::FileFailurePersistence::WithSource("proptest-regressions"))),
        cases: std::env::var("PROPTEST_CASES").map_or(8, |s| s.parse().expect("case count")),
        ..ProptestConfig::default()
    })]

    /// Queued and unacknowledged mail survives drops and crashes exactly once.
    #[test]
    fn unread_matches_daemon(steps in prop::collection::vec(step(), 12..25)) {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(exercise(&steps));
    }
}
