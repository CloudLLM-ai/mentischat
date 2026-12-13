//! A single WebSocket owner and a crash-recoverable local queue.
//! Worker processes access SQLite independently, without opening a second stream.

use super::{
    stream::StreamKeyCache, Client, ClientError, ClientStream, Daemon, Identity, StreamEvent,
};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet, fs::OpenOptions, os::unix::fs::OpenOptionsExt, path::Path,
    time::Duration,
};
use tokio::sync::mpsc;
use uuid::Uuid;

fn storage(e: impl std::fmt::Display) -> ClientError {
    ClientError::Storage(format!("receiver: {e}"))
}

/// The local delivery operation. Tokens are random and fenced by expiration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Inspect depth without consuming work.
    Status,
    /// Lease up to this many records for five minutes.
    Claim(u16),
    /// Discard the payload of a successfully processed batch.
    Done(Uuid),
    /// Make the batch immediately available again.
    Release(Uuid),
    /// Extend a live lease.
    Renew(Uuid),
}

pub(super) fn open(identity: &Identity, daemon: &Daemon) -> Result<Connection, ClientError> {
    let namespace = format!("{}:{}", daemon.base_url(), identity.public().to_hex());
    let name = format!("inbox-{:x}.db", Sha256::digest(namespace.as_bytes()));
    database(&identity.dir().join(name))
}

fn database(path: &Path) -> Result<Connection, ClientError> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(storage)?;
    let db = Connection::open(path).map_err(storage)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(storage)?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
        PRAGMA synchronous=FULL;
        PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS inbox(
          seq INTEGER PRIMARY KEY, fingerprint BLOB UNIQUE NOT NULL, payload TEXT,
          token TEXT, expires INTEGER NOT NULL DEFAULT 0);
        CREATE INDEX IF NOT EXISTS pending ON inbox(seq) WHERE payload IS NOT NULL;
        CREATE INDEX IF NOT EXISTS claims ON inbox(token) WHERE token IS NOT NULL;",
    )
    .map_err(storage)?;
    Ok(db)
}

// A replay may have a different verification result or read status. Retain
// the original evidence. Include content and time because IDs can restart.
fn fingerprint(m: &Value) -> Vec<u8> {
    let data = json!([
        m["id"],
        m["from"],
        m["to"],
        m["room"],
        m["createdAt"],
        m["body"],
        m["encrypted"]
    ]);
    Sha256::digest(data.to_string().as_bytes()).to_vec()
}

fn persist(db: &mut Connection, messages: &[Value]) -> rusqlite::Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut inserted = 0;
    {
        let mut put = tx.prepare(
            "INSERT INTO inbox(fingerprint,payload) VALUES (?1,?2)
            ON CONFLICT(fingerprint) DO NOTHING",
        )?;
        for m in messages {
            inserted += put.execute(params![fingerprint(m), m.to_string()])?;
        }
    }
    tx.commit()?;
    Ok(inserted)
}

pub(super) fn act(db: &mut Connection, action: Action) -> Result<Value, ClientError> {
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(storage)?;
    let now: i64 = tx
        .query_row("SELECT unixepoch()", [], |r| r.get(0))
        .map_err(storage)?;
    let until = now + 300;
    let answer = match action {
        Action::Status => {
            let (pending, available, next_expiry): (i64,i64,Option<i64>) = tx.query_row(
                "SELECT count(*),count(*) FILTER(WHERE expires<=?1), min(expires) FILTER(WHERE expires>?1) FROM inbox WHERE payload IS NOT NULL",
                [now],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).map_err(storage)?;
            json!({"pending":pending,"available":available,"leased":pending-available,"nextExpiry":next_expiry})
        }
        Action::Claim(n) => {
            let token = Uuid::new_v4().to_string();
            let mut rows = Vec::new();
            let mut bytes = 0;
            {
                let mut q=tx.prepare("SELECT seq,payload FROM inbox WHERE payload IS NOT NULL AND expires<=?1 ORDER BY seq LIMIT ?2").map_err(storage)?;
                let mut pending = q.query(params![now, n.clamp(1, 256)]).map_err(storage)?;
                while let Some(row) = pending.next().map_err(storage)? {
                    let payload: String = row.get(1).map_err(storage)?;
                    bytes += payload.len();
                    if !rows.is_empty() && bytes > 4 * 1024 * 1024 {
                        break;
                    }
                    let seq: i64 = row.get(0).map_err(storage)?;
                    rows.push((
                        seq,
                        serde_json::from_str::<Value>(&payload).map_err(storage)?,
                    ));
                }
            }
            for (seq, _) in &rows {
                tx.execute(
                    "UPDATE inbox SET token=?1,expires=?2 WHERE seq=?3",
                    params![token, until, seq],
                )
                .map_err(storage)?;
            }
            let messages: Vec<_> = rows.into_iter().map(|(_, v)| v).collect();
            if messages.is_empty() {
                json!({"messages":[]})
            } else {
                json!({"messages":messages,"token":token,"expires":until})
            }
        }
        Action::Done(id) | Action::Release(id) | Action::Renew(id) => {
            let update = match action {
                Action::Done(_) => "payload=NULL,token=NULL,expires=0",
                Action::Release(_) => "token=NULL,expires=0",
                _ => "expires=?2+300",
            };
            let count = tx
                .execute(
                    &format!("UPDATE inbox SET {update} WHERE token=?1 AND expires>?2"),
                    params![id.to_string(), now],
                )
                .map_err(storage)?;
            if count == 0 {
                return Err(ClientError::Usage(
                    "unknown, completed or expired inbox token".into(),
                ));
            }
            json!({"updated":count})
        }
    };
    tx.commit().map_err(storage)?;
    Ok(answer)
}

async fn store(db: Connection, messages: Vec<Value>) -> Result<(Connection, usize), ClientError> {
    tokio::task::spawn_blocking(move || {
        let mut db = db;
        let count = persist(&mut db, &messages).map_err(storage)?;
        Ok((db, count))
    })
    .await
    .map_err(storage)?
}

// Detached I/O threads avoid tying Tokio shutdown to an indefinitely
// blocked stdio pipe. Hints coalesce when the reader falls behind.
fn pipes() -> (mpsc::Receiver<String>, mpsc::Sender<Value>) {
    use std::io::{BufRead, Write};
    let (commands, input) = mpsc::channel(16);
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if !line.trim().is_empty() && commands.blocking_send(line).is_err() {
                break;
            }
        }
    });
    let (output, mut replies) = mpsc::channel::<Value>(16);
    std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        let hello = json!({"type":"receiver","guide":crate::skill::guide()});
        if writeln!(out, "{hello}").is_err() {
            return;
        }
        while let Some(value) = replies.blocking_recv() {
            if writeln!(out, "{value}").is_err() || out.flush().is_err() {
                break;
            }
        }
    });
    (input, output)
}

async fn next_event(
    client: &mut Client,
    stream: &mut ClientStream,
    input: &mut mpsc::Receiver<String>,
    output: &mpsc::Sender<Value>,
    policy: &super::UpdatePolicy,
) -> Option<StreamEvent> {
    loop {
        tokio::select! {
            event = stream.next_event()=>return event,
            // Reserve receipt space before reading a command. A slow
            // controller cannot keep us from receiving and committing mail.
            Some((slot,line)) = async {
                let slot = output.reserve().await.ok()?;
                input.recv().await.map(|line| (slot,line))
            } => {
                let reply=super::stream::handle_stdio_command(client,stream,policy,&line).await;
                slot.send(reply);
            }
        }
    }
}

async fn ingest(
    client: &mut Client,
    keys: &mut StreamKeyCache,
    stream: &ClientStream,
    db: Connection,
    raw: Vec<Value>,
) -> Result<(Connection, usize), ClientError> {
    let mut rooms = BTreeSet::new();
    let mut plain = Vec::new();
    let mut high = 0;
    for msg in raw {
        let id = super::stream::msg_id(&msg)
            .ok_or_else(|| ClientError::Usage("missing receiver message id".into()))?;
        high = high.max(id);
        match msg["room"].as_str() {
            Some(room) if client.is_secure(room) => {
                rooms.insert(room.to_ascii_lowercase());
            }
            _ => plain.push(msg),
        }
    }
    let mut decoded = keys.unwrap_signed(client, plain).await;
    for room in &rooms {
        client.sync(room).await?;
        for m in client.peek_unread(room) {
            decoded.push(
                json!({"id":m.id.to_string(),"room":room,"from":m.from,"body":m.body,
                "createdAt":m.created_at,"verified":true,"encrypted":true}),
            );
        }
    }
    decoded.sort_by_key(super::stream::msg_id);
    let stored = store(db, decoded).await?;
    // If we die here, replay collides with the same durable fingerprints.
    for room in rooms {
        client.take_unread(&room)?;
    }
    // A lost ACK is harmless. The pump also reports closure to the loop.
    if stream.ack(high).is_err() {
        tracing::warn!("receiver ACK lost; waiting for redelivery");
    }
    Ok(stored)
}

async fn connect(client: &mut Client, daemon: &Daemon) -> Result<ClientStream, ClientError> {
    // A local socket upgrade alone does not establish ownership of a name.
    // Remote servers require an enrolled key even for authenticated reads.
    match client.registered_key(client.agent()).await {
        Ok(key) if key == client.public_key() => {}
        Ok(_) => {
            return Err(ClientError::Usage(
                "receiver name belongs to another key".into(),
            ))
        }
        Err(e)
            if e.daemon_code() == Some("unregistered")
                || (daemon.is_remote()
                    && matches!(
                        e,
                        ClientError::Daemon {
                            status: 401 | 403,
                            ..
                        }
                    )) =>
        {
            match client.register(false).await {
                Err(e) if e.daemon_code() == Some("name_taken") => {
                    client.reclaim(&json!({})).await?;
                }
                result => {
                    result?;
                }
            }
            client.enroll().await?;
        }
        Err(e) => return Err(e),
    }
    ClientStream::connect(daemon, client.agent()).await
}

pub(super) async fn run(
    mut client: Client,
    daemon: Daemon,
    mut db: Connection,
    policy: super::UpdatePolicy,
) -> Result<(), ClientError> {
    let (mut input, output) = pipes();
    let (notify, mut hints) = mpsc::channel::<()>(1);
    let signals = output.clone();
    tokio::spawn(async move {
        while hints.recv().await.is_some() {
            if signals.send(json!({"type":"drain"})).await.is_err() {
                break;
            }
        }
    });
    let _ = notify.try_send(());
    let path = db
        .path()
        .map(std::path::PathBuf::from)
        .ok_or_else(|| storage("missing queue path"))?;
    let mut delay = 250u64;
    loop {
        match connect(&mut client, &daemon).await {
            Ok(mut stream) => {
                let started = tokio::time::Instant::now();
                let mut keys = StreamKeyCache::default();
                let _ = output.try_send(json!({"type":"connected","agent":client.agent()}));
                while let Some(event) =
                    next_event(&mut client, &mut stream, &mut input, &output, &policy).await
                {
                    let added;
                    match event {
                        StreamEvent::Messages(raw) => {
                            match ingest(&mut client, &mut keys, &stream, db, raw).await {
                                Ok(result) => (db, added) = result,
                                Err(
                                    ClientError::Transport(_)
                                    | ClientError::Daemon {
                                        status: 500..=599, ..
                                    },
                                ) => {
                                    // Sync failed before the ACK. Drop this stream so the
                                    // unresolved prefix returns before the next attempt.
                                    db = database(&path)?;
                                    break;
                                }
                                Err(e) => return Err(e),
                            }
                        }
                        StreamEvent::Skipped(count) => {
                            let gap = json!({"type":"skipped","count":count,"id":Uuid::new_v4().to_string()});
                            (db, added) = store(db, vec![gap]).await?;
                        }
                        StreamEvent::Closed(_) if stream.replaced() => {
                            return Err(ClientError::InUse {
                                agent: client.agent().to_string(),
                            })
                        }
                        StreamEvent::Closed(_) => break,
                    }
                    if added > 0 {
                        let _ = notify.try_send(());
                    }
                }
                if started.elapsed() >= Duration::from_secs(30) {
                    delay = 250;
                }
            }
            Err(
                ClientError::Transport(_)
                | ClientError::Daemon {
                    status: 500..=599, ..
                },
            ) => {}
            Err(e) => return Err(e),
        }
        let jitter = (Uuid::new_v4().as_u128() % u128::from(delay / 2)) as u64;
        eprintln!("receiver disconnected, retrying in {} ms", delay + jitter);
        tokio::time::sleep(Duration::from_millis(delay + jitter)).await;
        delay = (delay * 2).min(20_000);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::tungstenite::{
        protocol::{frame::coding::CloseCode, CloseFrame},
        Message,
    };

    fn token(page: &Value) -> Uuid {
        page["token"].as_str().unwrap().parse().unwrap()
    }

    #[test]
    fn crash_replay_expiry_and_fencing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("inbox.db");
        let mut db = database(&path).unwrap();
        let raw = [
            json!({"id":"1","from":"A","to":"B","body":"dm"}),
            json!({"id":"2","from":"A","room":"private","body":"room"}),
        ];
        assert_eq!(persist(&mut db, &raw).unwrap(), 2);
        drop(db);
        let mut db = database(&path).unwrap();
        assert_eq!(persist(&mut db, &raw).unwrap(), 0);
        let mut peer = database(&path).unwrap();
        let first = act(&mut db, Action::Claim(1)).unwrap();
        assert_eq!(first["messages"][0], raw[0]);
        let second = act(&mut peer, Action::Claim(10)).unwrap();
        assert!(act(&mut peer, Action::Status).unwrap()["nextExpiry"].is_number());
        assert_eq!(second["messages"][0], raw[1]);
        act(&mut peer, Action::Done(token(&second))).unwrap();
        assert_eq!(act(&mut peer, Action::Status).unwrap()["available"], 0);
        db.execute("UPDATE inbox SET expires=1 WHERE token IS NOT NULL", [])
            .unwrap();
        let again = act(&mut peer, Action::Claim(1)).unwrap();
        assert_ne!(token(&again), token(&first));
        assert!(act(&mut db, Action::Done(token(&first))).is_err());
        act(&mut peer, Action::Renew(token(&again))).unwrap();
        act(&mut peer, Action::Release(token(&again))).unwrap();
        let last = act(&mut db, Action::Claim(1)).unwrap();
        act(&mut db, Action::Done(token(&last))).unwrap();
        assert_eq!(persist(&mut db, &raw).unwrap(), 0);
        assert_eq!(act(&mut db, Action::Status).unwrap()["pending"], 0);
        assert_eq!(
            persist(&mut db, &[json!({"id":"1","body":"after restart"})]).unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn ack_follows_atomic_commit_and_failed_insert_is_replayed() {
        let dir = tempfile::tempdir().unwrap();
        let daemon = Daemon::local();
        let identity = Identity::open(dir.path(), "Beta").unwrap();
        let mut client = Client::open(identity, daemon).unwrap();
        let path = dir.path().join("inbox.db");
        let db = database(&path).unwrap();
        db.execute_batch("CREATE TRIGGER fail_batch BEFORE INSERT ON inbox WHEN (SELECT count(*) FROM inbox)>0 BEGIN SELECT RAISE(ABORT,'full'); END;").unwrap();
        let (stream, mut peer) = super::super::stream::test_pair().await;
        let mut keys = StreamKeyCache::default();
        let batch = vec![
            json!({"id":"1","from":"Alpha","to":"Beta","body":"dm"}),
            json!({"id":"2","from":"Alpha","room":"test","body":"private"}),
        ];
        assert!(ingest(&mut client, &mut keys, &stream, db, batch.clone())
            .await
            .is_err());
        let mut db = database(&path).unwrap();
        assert_eq!(act(&mut db, Action::Status).unwrap()["pending"], 0);
        assert!(tokio::time::timeout(Duration::from_millis(30), peer.next())
            .await
            .is_err());
        db.execute_batch("DROP TRIGGER fail_batch;").unwrap();
        let (_db, n) = ingest(&mut client, &mut keys, &stream, db, batch)
            .await
            .unwrap();
        assert_eq!(n, 2);
        let ack = tokio::time::timeout(Duration::from_secs(2), peer.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(ack.to_text().unwrap()).unwrap(),
            json!({"type":"ack","upTo":2})
        );
        let mut reopened = database(&path).unwrap();
        assert_eq!(act(&mut reopened, Action::Status).unwrap()["available"], 2);
    }

    #[tokio::test]
    async fn replacement_code_is_distinct_from_a_network_drop() {
        let (mut stream, mut peer) = super::super::stream::test_pair().await;
        peer.send(Message::Close(Some(CloseFrame {
            code: CloseCode::from(4000),
            reason: "replaced".into(),
        })))
        .await
        .unwrap();
        assert!(matches!(
            stream.next_event().await,
            Some(StreamEvent::Closed(_))
        ));
        assert!(stream.replaced());
    }

    #[tokio::test]
    async fn same_socket_can_send_and_receive_after_stdin_eof() {
        let dir = tempfile::tempdir().unwrap();
        let mut client =
            Client::open(Identity::open(dir.path(), "Beta").unwrap(), Daemon::local()).unwrap();
        let (mut stream, mut peer) = super::super::stream::test_pair().await;
        let (commands, mut input) = mpsc::channel(1);
        let (output, mut replies) = mpsc::channel::<Value>(1);
        commands
            .send(json!({"to":"Alpha","body":"reply","ref":"x"}).to_string())
            .await
            .unwrap();
        drop(commands);
        let driver = async {
            let frame = peer.next().await.unwrap().unwrap();
            let msg: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
            assert_eq!(msg["to"], "Alpha");
            assert!(msg["signature"].is_string());
            peer.send(Message::text(
                json!({"type":"receipt","ref":msg["ref"],"id":"1"}).to_string(),
            ))
            .await
            .unwrap();
            assert_eq!(replies.recv().await.unwrap()["ref"], "x");
            peer.send(Message::text(r#"{"type":"skipped","count":3}"#))
                .await
                .unwrap();
        };
        let policy = super::super::UpdatePolicy::default();
        let event = next_event(&mut client, &mut stream, &mut input, &output, &policy);
        let (result, ()) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(event, driver)
        })
        .await
        .unwrap();
        assert!(matches!(result, Some(StreamEvent::Skipped(3))));
    }

    #[tokio::test]
    async fn stalled_receipt_output_cannot_block_inbound_mail() {
        let dir = tempfile::tempdir().unwrap();
        let mut client =
            Client::open(Identity::open(dir.path(), "Beta").unwrap(), Daemon::local()).unwrap();
        let (mut stream, mut peer) = super::super::stream::test_pair().await;
        let (commands, mut input) = mpsc::channel(1);
        let (output, _replies) = mpsc::channel::<Value>(1);
        output.send(Value::Null).await.unwrap();
        commands.send("{}".into()).await.unwrap();
        peer.send(Message::text(r#"{"type":"skipped","count":2}"#))
            .await
            .unwrap();
        let policy = super::super::UpdatePolicy::default();
        let event = next_event(&mut client, &mut stream, &mut input, &output, &policy);
        let result = tokio::time::timeout(Duration::from_secs(2), event)
            .await
            .unwrap();
        assert!(matches!(result, Some(StreamEvent::Skipped(2))));
        assert_eq!(input.len(), 1);
    }

    #[test]
    fn commands_require_valid_names_counts_and_tokens() {
        let parse = |args: &str| {
            super::super::cli::parse_with(
                &args
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
                |_| None,
            )
        };
        assert!(parse("receive --agent Beta").is_ok());
        assert!(parse("inbox claim 16 --agent Beta --harness codex").is_ok());
        for args in [
            "receive",
            "inbox claim 0 --agent Beta",
            "inbox claim 257 --agent Beta",
            "inbox done nope --agent Beta",
        ] {
            assert!(parse(args).is_err(), "{args}");
        }
    }
}
