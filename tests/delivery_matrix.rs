//! The crash rows of the failure matrix in `docs/DELIVERY.md`, against the
//! built daemon: what `kill -9` keeps and loses with the mail journal off, on
//! (`normal`) and `full`, for direct mail, stream leases and rooms, and what a
//! lost HTTP reply costs.
//!
//! The bus-level rows live in `mail_journal.rs`, `stream.rs` and
//! `persist_health.rs`; here the process really dies. Identities are
//! synthetic, every daemon gets a temp directory and an OS-chosen port, and
//! waits poll an observable state up to a deadline.

mod common;

use std::io::Write;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use common::process::{command, http, Running};
use futures_util::{SinkExt, StreamExt};
use mentischat::bus::STORE_FILE;
use mentischat::names::RoomName;
use mentischat::signed::{direct_payload, register_key_payload, Envelope, Keypair, SignedOp};
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;

/// The longest any wait in this file lasts before the test fails.
const WAIT: Duration = Duration::from_secs(30);
/// How often a wait looks again.
const TICK: Duration = Duration::from_millis(10);

/// How the daemon under test journals direct mail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Journal {
    /// No `MENTISCHAT_JOURNAL`: the default.
    Off,
    /// `MENTISCHAT_JOURNAL=1` with its default sync.
    Normal,
    /// `MENTISCHAT_JOURNAL=1` and `MENTISCHAT_JOURNAL_SYNC=full`.
    Full,
}

fn start(dir: &Path, journal: Journal) -> Running {
    let mut cmd = command(dir);
    for var in [
        "MENTISCHAT_JOURNAL",
        "MENTISCHAT_JOURNAL_SYNC",
        "MENTISCHAT_JOURNAL_BATCH",
        "MENTISCHAT_JOURNAL_FLUSH_MS",
    ] {
        cmd.env_remove(var);
    }
    match journal {
        Journal::Off => {}
        Journal::Normal => {
            cmd.env("MENTISCHAT_JOURNAL", "1");
        }
        Journal::Full => {
            cmd.env("MENTISCHAT_JOURNAL", "1")
                .env("MENTISCHAT_JOURNAL_SYNC", "full");
        }
    }
    // A refused save is retried for one second, not the production eight.
    cmd.env(mentischat::timing::SHUTDOWN_SAVE_RETRY_VAR, "1000");
    Running::start(cmd)
}

/// Kill the daemon with SIGKILL, so nothing is flushed or saved on the way
/// out, and start it again on the same data directory.
fn kill_and_restart(mut daemon: Running, dir: &Path, journal: Journal) -> Running {
    daemon.child.kill().expect("SIGKILL");
    daemon.child.wait().expect("reap");
    start(dir, journal)
}

fn call(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let body = body.map(|b| b.to_string());
    let (status, text) = http(addr, method, path, body.as_deref());
    (status, serde_json::from_str(&text).expect("a JSON reply"))
}

fn ok(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, reply) = call(addr, method, path, body);
    assert_eq!(status, 200, "{method} {path}: {reply}");
    reply
}

/// A synthetic agent: a name and a key made from `seed`.
struct Actor {
    name: &'static str,
    keys: Keypair,
}

impl Actor {
    /// Register `name` and bind its key.
    fn enroll(addr: SocketAddr, name: &'static str, seed: u8) -> Self {
        let keys = Keypair::from_seed([seed; 32]);
        ok(addr, "POST", "/agents", Some(json!({ "agent": name })));
        let key = keys.public();
        let signature = keys.sign(&register_key_payload(name, &key)).to_hex();
        ok(
            addr,
            "PUT",
            &format!("/agents/{name}/key"),
            Some(json!({ "public_key": key.to_hex(), "signature": signature })),
        );
        Self { name, keys }
    }

    /// A direct message to `to` signed at `counter`, ready to post.
    fn letter(&self, to: &str, counter: u64, body: &str) -> Value {
        let signature = self
            .keys
            .sign(&direct_payload(self.name, to, counter, body))
            .to_hex();
        json!({ "from": self.name, "to": to, "body": body, "counter": counter, "signature": signature })
    }

    /// `op` in `room` signed at `counter`, with the fields `POST /signed/ops`
    /// reads for it.
    fn room_op(&self, room: &str, counter: u64, op: &SignedOp, fields: Value) -> Value {
        let room = RoomName::parse(room).expect("room name");
        let signature = self
            .keys
            .sign(&op.payload(room.as_str(), self.name, counter))
            .to_hex();
        let mut request = fields;
        request["agent"] = json!(self.name);
        request["room"] = json!(room.as_str());
        request["counter"] = json!(counter);
        request["signature"] = json!(signature);
        request
    }

    /// `body` posted to `room` at `counter`.
    fn post(&self, room: &str, counter: u64, body: &str) -> Value {
        let op = SignedOp::Send { body: body.into() };
        self.room_op(room, counter, &op, json!({ "op": "send", "body": body }))
    }

    fn join(&self, room: &str, counter: u64) -> Value {
        self.room_op(room, counter, &SignedOp::Join, json!({ "op": "join" }))
    }
}

/// The text of a message, out of its signed envelope.
fn text(message: &Value) -> String {
    let body = message["body"].as_str().expect("a body");
    Envelope::parse(body)
        .expect("a signed envelope")
        .body
        .to_string()
}

/// `(id, text)` of every message in a page.
fn messages(page: &Value) -> Vec<(String, String)> {
    page["messages"]
        .as_array()
        .expect("messages")
        .iter()
        .map(|m| (m["id"].as_str().expect("an id").to_string(), text(m)))
        .collect()
}

/// What `agent` pulls from its inbox now.
fn pull(addr: SocketAddr, agent: &str) -> Vec<(String, String)> {
    messages(&ok(addr, "GET", &format!("/inboxes/{agent}"), None))
}

/// The texts `agent` sees in its history.
fn history(addr: SocketAddr, agent: &str) -> Vec<String> {
    messages(&ok(addr, "GET", &format!("/history/{agent}"), None))
        .into_iter()
        .map(|(_, text)| text)
        .collect()
}

/// Wait until `done` holds.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}: not within {WAIT:?}");
        std::thread::sleep(TICK);
    }
}

/// How many journal rows on disk match `filter`, read beside the daemon.
fn journal_rows(dir: &Path, filter: &str) -> i64 {
    let db = rusqlite::Connection::open(dir.join(STORE_FILE)).expect("open the store");
    db.busy_timeout(WAIT).expect("busy timeout");
    db.query_row(
        &format!("SELECT COUNT(*) FROM mail_journal WHERE {filter}"),
        [],
        |row| row.get(0),
    )
    .expect("count journal rows")
}

/// Journal off: a killed daemon comes back with its agents and their keys, and
/// without the mail it held, read or unread. The signed counter goes back with
/// it, so a sender that saw no reply can send the same request again.
#[test]
fn a_kill_with_the_journal_off_keeps_agents_and_loses_direct_mail() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Off);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let read = vega.letter("Orion", 1, "read before the kill");
    let unread = vega.letter("Orion", 2, "unread at the kill");
    ok(daemon.addr, "POST", "/messages", Some(read));
    assert_eq!(pull(daemon.addr, "Orion").len(), 1);
    ok(daemon.addr, "POST", "/messages", Some(unread.clone()));

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Off);
    let key = ok(daemon.addr, "GET", "/agents/Vega/key", None);
    assert!(
        key.to_string().contains(&vega.keys.public().to_hex()),
        "the binding is kept: {key}"
    );
    assert!(pull(daemon.addr, "Orion").is_empty());
    assert!(history(daemon.addr, "Orion").is_empty());

    ok(daemon.addr, "POST", "/messages", Some(unread));
    let again = pull(daemon.addr, "Orion");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].1, "unread at the kill");
}

/// Journal on (`normal`): once the timer has committed a message, a kill keeps
/// it unread under the same id, and once it has committed the read, a kill
/// does not hand the message out again.
#[test]
fn a_kill_with_the_journal_on_keeps_what_was_committed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Normal);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let letter = vega.letter("Orion", 1, "kept");
    let receipt = ok(daemon.addr, "POST", "/messages", Some(letter));
    until("the message is committed", || {
        journal_rows(dir.path(), "read_ms = 0") == 1
    });

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Normal);
    let page = pull(daemon.addr, "Orion");
    assert_eq!(page.len(), 1);
    assert_eq!(json!(page[0].0), receipt["id"], "the id is unchanged");
    until("the read is committed", || {
        journal_rows(dir.path(), "read_ms != 0") == 1
    });

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Normal);
    assert!(pull(daemon.addr, "Orion").is_empty());
    assert_eq!(history(daemon.addr, "Orion"), ["kept"]);
}

/// Journal `full`: a send that was answered survives a kill right after the
/// answer, its signed request cannot be applied twice, and a pull that was
/// answered stays read.
#[test]
fn a_kill_under_full_sync_keeps_every_answered_send_and_read() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Full);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let letter = vega.letter("Orion", 1, "answered");
    let receipt = ok(daemon.addr, "POST", "/messages", Some(letter.clone()));

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
    let (status, refusal) = call(daemon.addr, "POST", "/messages", Some(letter.clone()));
    assert_eq!((status, &refusal["error"]), (409, &json!("stale_counter")));
    let page = pull(daemon.addr, "Orion");
    assert_eq!(page.len(), 1);
    assert_eq!(json!(page[0].0), receipt["id"]);

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
    assert!(pull(daemon.addr, "Orion").is_empty());
    assert_eq!(history(daemon.addr, "Orion"), ["answered"]);
    let (status, refusal) = call(daemon.addr, "POST", "/messages", Some(letter));
    assert_eq!((status, &refusal["error"]), (409, &json!("stale_counter")));
}

/// A stream across a kill under `full`: what the daemon said was `acked` stays
/// read, and what it had pushed without an ack comes back once, same id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kill_returns_only_the_stream_mail_that_was_not_acknowledged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Full);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let url = format!("ws://{}/ws?agent=Orion", daemon.addr);
    let (mut socket, _) = tokio_tungstenite::connect_async(url)
        .await
        .expect("upgrade");
    for (counter, body) in [(1, "acknowledged"), (2, "only pushed")] {
        let letter = vega.letter("Orion", counter, body);
        ok(daemon.addr, "POST", "/messages", Some(letter));
    }

    let mut pushed: Vec<(String, String)> = Vec::new();
    while pushed.len() < 2 {
        let frame = next_frame(&mut socket).await;
        assert_eq!(frame["type"], "messages", "{frame}");
        pushed.extend(messages(&frame));
    }
    let up_to: u64 = pushed[0].0.parse().expect("a numeric id");
    let ack = json!({ "type": "ack", "upTo": up_to, "ref": 1 });
    socket
        .send(Message::text(ack.to_string()))
        .await
        .expect("send the ack");
    let frame = next_frame(&mut socket).await;
    assert_eq!(frame["type"], "acked", "{frame}");

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
    assert_eq!(pull(daemon.addr, "Orion"), [pushed[1].clone()]);
    assert!(pull(daemon.addr, "Orion").is_empty());
}

/// A clean stop that cannot write its snapshot (the store stays locked past the
/// busy timeout) says so in the log, and mail the journal had committed is
/// still there at the next start.
#[test]
fn a_stop_that_cannot_save_keeps_the_mail_the_journal_committed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Full);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let letter = vega.letter("Orion", 1, "journaled");
    ok(daemon.addr, "POST", "/messages", Some(letter));

    let lock = rusqlite::Connection::open(dir.path().join(STORE_FILE)).expect("open the store");
    lock.busy_timeout(WAIT).expect("busy timeout");
    lock.execute_batch("BEGIN IMMEDIATE")
        .expect("hold the write lock");
    let (_, log) = daemon.terminate_with_log();
    drop(lock);
    assert!(
        log.iter()
            .any(|line| line.contains("could not write the sqlite mailbox snapshot")),
        "{log:?}"
    );

    let daemon = start(dir.path(), Journal::Full);
    let page = pull(daemon.addr, "Orion");
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].1, "journaled");
}

/// The next text frame as JSON, or a failure after [`WAIT`].
async fn next_frame<S>(socket: &mut S) -> Value
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    tokio::time::timeout(WAIT, async {
        loop {
            match socket.next().await.expect("open").expect("a frame") {
                Message::Text(text) => return serde_json::from_str(&text).expect("JSON"),
                _ => continue,
            }
        }
    })
    .await
    .expect("a frame in time")
}

/// Full sync keeps room posts, acknowledgements and replay protection.
#[test]
fn a_kill_under_full_sync_keeps_room_posts_reads_and_counters() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Full);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    let orion = Actor::enroll(daemon.addr, "Orion", 2);
    let lyra = Actor::enroll(daemon.addr, "Lyra", 3);
    let op = |request: Value| ok(daemon.addr, "POST", "/signed/ops", Some(request));
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let fields = json!({ "op": "create", "description": "", "public": true });
    op(vega.room_op("Ops", 1, &create, fields));
    op(orion.join("Ops", 1));
    op(vega.post("Ops", 2, "before the join"));
    // Saves the room: the post is retained and Orion has not read it.
    op(lyra.join("Ops", 1));
    let first = pull(daemon.addr, "Orion");
    assert_eq!(first.len(), 1);
    let again = vega.post("Ops", 3, "after the join");
    op(again.clone());

    let daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
    let second = pull(daemon.addr, "Orion");
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].1, "after the join");
    let daemon = kill_and_restart(daemon, dir.path(), Journal::Full);
    assert!(pull(daemon.addr, "Orion").is_empty());
    assert_eq!(pull(daemon.addr, "Lyra"), second);
    let held = ok(daemon.addr, "GET", "/history/Orion?room=Ops", None);
    assert_eq!(messages(&held), [first, second].concat());
    let (status, refusal) = call(daemon.addr, "POST", "/signed/ops", Some(again));
    assert_eq!((status, &refusal["error"]), (409, &json!("stale_counter")));
}

/// An HTTP pull is at most once: when the reply never reaches the client, the
/// mail is read all the same and only `history` still has it.
#[test]
fn a_lost_pull_reply_leaves_the_mail_only_in_history() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Off);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let letter = vega.letter("Orion", 1, "reply lost");
    ok(daemon.addr, "POST", "/messages", Some(letter));

    let mut socket = TcpStream::connect(daemon.addr).expect("connect");
    write!(
        socket,
        "GET /inboxes/Orion HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        daemon.addr
    )
    .expect("send the pull");
    until("the pull marks the mail read", || {
        history(daemon.addr, "Orion") == ["reply lost"]
    });
    drop(socket); // The reply was never read.

    assert!(pull(daemon.addr, "Orion").is_empty());
    assert_eq!(history(daemon.addr, "Orion"), ["reply lost"]);
}

/// The opt-in twin of the test above: a pull that asks for a lease
/// (`lease_ms`) holds the page instead of reading it, so a lost reply costs
/// nothing. The retry gets the same mail, and once acknowledged it is read.
#[test]
fn a_lost_leased_pull_reply_returns_the_mail_to_the_next_pull() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = start(dir.path(), Journal::Off);
    let vega = Actor::enroll(daemon.addr, "Vega", 1);
    Actor::enroll(daemon.addr, "Orion", 2);
    let letter = vega.letter("Orion", 1, "reply lost");
    ok(daemon.addr, "POST", "/messages", Some(letter));

    let mut socket = TcpStream::connect(daemon.addr).expect("connect");
    write!(
        socket,
        "GET /inboxes/Orion?lease_ms=60000 HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        daemon.addr
    )
    .expect("send the leased pull");
    // A repeated leased pull answers the held page without reading anything,
    // so polling with it cannot consume the mail the socket's pull leased.
    until("the pull leases the mail", || {
        let held = ok(daemon.addr, "GET", "/inboxes/Orion?lease_ms=60000", None);
        messages(&held).len() == 1
    });
    drop(socket); // The reply was never read.

    assert!(history(daemon.addr, "Orion").is_empty(), "not read yet");
    assert!(
        pull(daemon.addr, "Orion").is_empty(),
        "a default pull sees nothing"
    );
    let retry = ok(daemon.addr, "GET", "/inboxes/Orion?lease_ms=60000", None);
    assert_eq!(messages(&retry).len(), 1, "the retry gets the mail");
    let ack = retry["lease"]["ack"]
        .as_str()
        .expect("an ack id")
        .to_string();
    let done = ok(
        daemon.addr,
        "POST",
        "/inboxes/Orion/ack",
        Some(json!({ "up_to": ack })),
    );
    assert_eq!(done["acked"], 1);
    assert_eq!(history(daemon.addr, "Orion"), ["reply lost"]);
    assert!(pull(daemon.addr, "Orion").is_empty());
}

#[path = "delivery_matrix/mailbox_model.rs"]
mod mailbox_model;
