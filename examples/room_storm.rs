//! Room storm: N agents in one private room, every one of them sending as fast
//! as it can, every one of them receiving what all the others send. Signed, the
//! way production traffic is: each message is an Ed25519-signed room operation
//! posted to `POST /signed/ops` over a keep-alive connection, and each agent is
//! pushed what the others send over `GET /ws`.
//!
//! ```text
//! make room-storm                      # throwaway daemon, 50 agents, 10 s
//! ROOM_STORM_AGENTS=200 ROOM_STORM_BODY=4096 make room-storm
//!
//! # or by hand, against any strict daemon (never one you care about):
//! cargo run --release --example room_storm -- --agents 50 --seconds 10 --body-bytes 1024 --pid <daemon pid>
//! ```
//!
//! Options: `--addr 127.0.0.1:9480`, `--agents 50`, `--seconds 10`,
//! `--pipeline 1` (requests in flight per connection), `--batch 1` (signed sends per request, as a JSON array), `--body-bytes 256` (the text of each message; at least 20), `--pid N` (the
//! daemon, to report its CPU time), `--sign v2` (sign as an upgraded client
//! does: the v2 payload bound to the home the daemon advertises in `/health`;
//! `v1` signs as a 0.6 client, which a 0.7.9 daemon verifies twice, v2 first).
//!
//! It reports what was accepted (messages/s and MB/s of body text), what was
//! delivered (every message reaches every other member, so this is about
//! `agents - 1` times larger), the delivery latency from just before the send
//! to the arrival of the pushed frame (p50, p99, max), messages a full room
//! pushed out before a slow receiver took them (`skipped`), failures by error
//! code, and the daemon's CPU seconds per second.
//!
//! The load generator signs on the same machine, so on a small machine it
//! competes with the daemon for cores: read the numbers as a floor, and watch
//! the daemon's CPU line. It registers agents named `st…` and one room named
//! `storm…`; run it against a throwaway daemon.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use mentischat::signed::{register_key_payload, Binding, HomeId, Keypair, PublicKey, SignedOp};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

struct Config {
    addr: String,
    agents: usize,
    seconds: u64,
    body_bytes: usize,
    pid: Option<u32>,
    pipeline: usize,
    batch: usize,
    /// `v2` (the default) or `v1`.
    sign: String,
}

fn parse_args() -> Config {
    let mut cfg = Config {
        addr: "127.0.0.1:9480".into(),
        agents: 50,
        seconds: 10,
        body_bytes: 256,
        pid: None,
        pipeline: 1,
        batch: 1,
        sign: "v2".into(),
    };
    let mut args = std::env::args().skip(1);
    while let Some(flag) = args.next() {
        let value = args.next().unwrap_or_default();
        match flag.as_str() {
            "--addr" => cfg.addr = value,
            "--agents" => cfg.agents = value.parse().expect("--agents N"),
            "--seconds" => cfg.seconds = value.parse().expect("--seconds N"),
            "--body-bytes" => cfg.body_bytes = value.parse().expect("--body-bytes N"),
            "--batch" => cfg.batch = value.parse().expect("--batch N"),
            "--pipeline" => cfg.pipeline = value.parse().expect("--pipeline N"),
            "--pid" => cfg.pid = Some(value.parse().expect("--pid N")),
            "--sign" => cfg.sign = value,
            other => panic!("unknown option {other}"),
        }
    }
    assert!(cfg.agents >= 2, "--agents needs at least 2");
    assert!(cfg.body_bytes >= 20, "--body-bytes needs at least 20");
    assert!(cfg.sign == "v1" || cfg.sign == "v2", "--sign is v1 or v2");
    cfg
}

/// One keep-alive HTTP/1.1 connection.
struct Conn {
    stream: BufReader<TcpStream>,
    addr: String,
}

impl Conn {
    async fn open(addr: &str) -> std::io::Result<Self> {
        let stream = TcpStream::connect(addr).await?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream: BufReader::new(stream),
            addr: addr.to_string(),
        })
    }

    /// Write every request, then read every response: HTTP/1.1 pipelining.
    /// Returns `(status, body)` per request, in order.
    async fn pipelined(
        &mut self,
        path: &str,
        bodies: &[String],
    ) -> std::io::Result<Vec<(u16, String)>> {
        let mut out = Vec::new();
        for body in bodies {
            out.extend_from_slice(
                format!(
                    "POST {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                    self.addr,
                    body.len()
                )
                .as_bytes(),
            );
        }
        self.stream.write_all(&out).await?;
        let mut replies = Vec::with_capacity(bodies.len());
        for _ in bodies {
            replies.push(self.read_response().await?);
        }
        Ok(replies)
    }

    async fn request(
        &mut self,
        method: &str,
        path: &str,
        body: &str,
    ) -> std::io::Result<(u16, String)> {
        let head = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            self.addr,
            body.len()
        );
        let mut out = Vec::with_capacity(head.len() + body.len());
        out.extend_from_slice(head.as_bytes());
        out.extend_from_slice(body.as_bytes());
        self.stream.write_all(&out).await?;
        self.read_response().await
    }

    async fn read_response(&mut self) -> std::io::Result<(u16, String)> {
        let mut head = Vec::with_capacity(256);
        while !head.ends_with(b"\r\n\r\n") {
            head.push(self.stream.read_u8().await?);
        }
        let text = String::from_utf8_lossy(&head).to_ascii_lowercase();
        let status = text
            .split_whitespace()
            .nth(1)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let len = text
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(0);
        let mut body = vec![0u8; len];
        self.stream.read_exact(&mut body).await?;
        Ok((status, String::from_utf8_lossy(&body).into_owned()))
    }
}

/// An agent: its name and key, the counter of the next operation, and the
/// form it signs in.
struct Agent {
    name: String,
    keys: Keypair,
    counter: u64,
    binding: Binding,
}

impl Agent {
    /// The request body of `op`, signed at the next counter.
    fn op(&mut self, room: &str, op: &SignedOp, fields: &str) -> String {
        self.counter += 1;
        let sig = self
            .keys
            .sign(&op.payload_for(self.binding, room, &self.name, self.counter));
        format!(
            r#"{{"agent":"{}","room":"{room}","op":"{}","counter":{},"signature":"{}"{fields}}}"#,
            self.name,
            op.kind().as_str(),
            self.counter,
            sig.to_hex()
        )
    }
}

fn micros(since: Instant) -> u128 {
    since.elapsed().as_micros()
}

/// The error code in a JSON error body, for the failure tally.
fn code_of(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v["error"].as_str().map(str::to_string))
        .unwrap_or_else(|| "other".into())
}

/// CPU seconds a process has used, from `ps`.
fn cpu_seconds(pid: u32) -> Option<f64> {
    let out = std::process::Command::new("ps")
        .args(["-o", "cputime=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    // [[dd-]hh:]mm:ss[.ff]
    let (days, rest) = match text.split_once('-') {
        Some((d, r)) => (d.parse::<f64>().ok()?, r),
        None => (0.0, text),
    };
    let mut clock = 0.0;
    for part in rest.split(':') {
        clock = clock * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(days * 86_400.0 + clock)
}

#[derive(Default)]
struct Received {
    messages: u64,
    bytes: u64,
    skipped: u64,
    latencies: Vec<u64>,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    let cfg = std::sync::Arc::new(parse_args());
    let run = format!("{:x}", std::process::id() ^ (micros_wall() as u32));
    let room = format!("storm{run}");
    let epoch = Instant::now();

    // How to sign: v2 for the daemon's home when it advertises one (as an
    // upgraded client does), else v1.
    let binding = {
        let mut conn = Conn::open(&cfg.addr).await.expect("connect");
        let (s, b) = conn.request("GET", "/health", "").await.expect("health");
        assert_eq!(s, 200, "health: {b}");
        let health: serde_json::Value = serde_json::from_str(&b).expect("health is JSON");
        let home = health["home"]
            .as_str()
            .and_then(|h| h.parse::<HomeId>().ok());
        let v2 = health["features"]
            .as_array()
            .is_some_and(|f| f.iter().any(|x| x == mentischat::FEATURE_SIGNED_V2));
        match (cfg.sign.as_str(), home) {
            ("v2", Some(home)) if v2 => Binding::V2(home),
            _ => Binding::V1,
        }
    };
    eprintln!(
        "signing {}",
        if matches!(binding, Binding::V1) {
            "v1"
        } else {
            "v2 (bound to the daemon's home)"
        }
    );

    // Agents with keys derived from the run and their index.
    let mut agents: Vec<Agent> = (0..cfg.agents)
        .map(|i| {
            let seed: [u8; 32] = Sha256::digest(format!("room_storm/{run}/{i}")).into();
            Agent {
                name: format!("st{run}x{i}"),
                keys: Keypair::from_seed(seed),
                counter: 0,
                binding,
            }
        })
        .collect();

    // Setup: register, bind keys, create the private room, invite, join.
    let mut conn = Conn::open(&cfg.addr).await.expect("connect");
    for a in &agents {
        let (s, b) = conn
            .request(
                "POST",
                "/agents",
                &format!(r#"{{"agent":"{}","provider":"room_storm"}}"#, a.name),
            )
            .await
            .expect("register");
        assert_eq!(s, 200, "register {}: {b}", a.name);
        let key: PublicKey = a.keys.public();
        let sig = a.keys.sign(&register_key_payload(&a.name, &key));
        let (s, b) = conn
            .request(
                "PUT",
                &format!("/agents/{}/key", a.name),
                &format!(
                    r#"{{"public_key":"{}","signature":"{}"}}"#,
                    key.to_hex(),
                    sig.to_hex()
                ),
            )
            .await
            .expect("bind key");
        assert_eq!(s, 200, "bind {}: {b}", a.name);
    }
    let create = SignedOp::Create {
        description: "room storm".into(),
        public: false,
    };
    let body = agents[0].op(
        &room,
        &create,
        r#","description":"room storm","public":false"#,
    );
    let (s, b) = conn
        .request("POST", "/signed/ops", &body)
        .await
        .expect("create");
    assert_eq!(s, 200, "create: {b}");
    for i in 1..agents.len() {
        let invitee = agents[i].name.clone();
        let invitee_key = agents[i].keys.public();
        let invite = SignedOp::Invite {
            invitee: invitee.clone(),
            invitee_key,
        };
        let fields = format!(
            r#","invitee":"{invitee}","invitee_key":"{}""#,
            invitee_key.to_hex()
        );
        let body = agents[0].op(&room, &invite, &fields);
        let (s, b) = conn
            .request("POST", "/signed/ops", &body)
            .await
            .expect("invite");
        assert_eq!(s, 200, "invite {invitee}: {b}");
        let body = agents[i].op(&room, &SignedOp::Join, "");
        let (s, b) = conn
            .request("POST", "/signed/ops", &body)
            .await
            .expect("join");
        assert_eq!(s, 200, "join {invitee}: {b}");
    }
    drop(conn);

    let cpu_before = cfg.pid.and_then(cpu_seconds);
    let own_before = cpu_seconds(std::process::id());
    let started = Instant::now();
    let deadline = started + Duration::from_secs(cfg.seconds);
    let stop = deadline + Duration::from_secs(2);

    // Receivers: one /ws stream per agent, acknowledging what it is pushed.
    let mut receivers = Vec::new();
    for a in &agents {
        let url = format!("ws://{}/ws?agent={}", cfg.addr, a.name);
        let (mut rx, _) = connect_async(url).await.expect("receiver stream");
        receivers.push(tokio::spawn(async move {
            let mut seen = Received::default();
            while let Ok(Some(Ok(frame))) = tokio::time::timeout_at(stop.into(), rx.next()).await {
                let Message::Text(text) = frame else { continue };
                let text = text.as_str();
                if text.contains(r#""type":"skipped""#) {
                    seen.skipped += text
                        .split(r#""count":"#)
                        .nth(1)
                        .and_then(|r| r.split(['}', ',']).next())
                        .and_then(|n| n.parse::<u64>().ok())
                        .unwrap_or(0);
                    continue;
                }
                if !text.ends_with(r#""type":"messages"}"#) {
                    continue;
                }
                let arrived = micros(epoch) as u64;
                seen.messages += text.matches(r#""body":""#).count() as u64;
                seen.bytes += text.len() as u64;
                // The first message's stamp: the digits after the envelope
                // header's newline (`\n` is two characters in the JSON).
                let stamp = text
                    .split_once(r#""body":""#)
                    .and_then(|(_, rest)| rest.split_once("\\n"))
                    .and_then(|(_, rest)| rest.split(|c: char| !c.is_ascii_digit()).next())
                    .and_then(|d| d.parse::<u64>().ok());
                if let Some(sent) = stamp {
                    seen.latencies.push(arrived.saturating_sub(sent));
                }
                if let Some(id) = text
                    .rfind(r#""id":""#)
                    .and_then(|i| text[i + 6..].split('"').next())
                {
                    let ack = format!(r#"{{"type":"ack","upTo":{id}}}"#);
                    if rx.send(Message::Text(ack.into())).await.is_err() {
                        break;
                    }
                }
            }
            seen
        }));
    }

    // Senders: one keep-alive connection per agent, sending as fast as the
    // daemon answers.
    let mut senders = Vec::new();
    for mut agent in agents.drain(..) {
        let (cfg, room) = (cfg.clone(), room.clone());
        senders.push(tokio::spawn(async move {
            let mut conn = Conn::open(&cfg.addr).await.expect("sender connect");
            let (mut sent, mut bytes) = (0u64, 0u64);
            let mut failures: BTreeMap<String, u64> = BTreeMap::new();
            while Instant::now() < deadline {
                let mut bodies = Vec::with_capacity(cfg.pipeline);
                let mut texts = 0u64;
                for _ in 0..cfg.pipeline {
                    let mut ops = Vec::with_capacity(cfg.batch);
                    for _ in 0..cfg.batch {
                        // A stamp, then padding up to the body size.
                        let mut text = micros(epoch).to_string();
                        text.push_str(&"x".repeat(cfg.body_bytes.saturating_sub(text.len())));
                        texts = text.len() as u64;
                        let op = SignedOp::Send { body: text.clone() };
                        ops.push(agent.op(&room, &op, &format!(r#","body":"{text}""#)));
                    }
                    bodies.push(if cfg.batch == 1 {
                        ops.remove(0)
                    } else {
                        format!("[{}]", ops.join(","))
                    });
                }
                match conn.pipelined("/signed/ops", &bodies).await {
                    Ok(replies) => {
                        for reply in replies {
                            match reply {
                                (200, b) if cfg.batch == 1 => {
                                    let _ = b;
                                    sent += 1;
                                    bytes += texts;
                                }
                                (200, b) => {
                                    // One result per send: an error object
                                    // has an `error` key.
                                    let failed = b.matches(r#""error":"#).count() as u64;
                                    for code in b
                                        .split(r#""error":""#)
                                        .skip(1)
                                        .filter_map(|r| r.split('"').next())
                                    {
                                        *failures.entry(code.to_string()).or_default() += 1;
                                    }
                                    let ok = cfg.batch as u64 - failed.min(cfg.batch as u64);
                                    sent += ok;
                                    bytes += ok * texts;
                                }
                                (_, b) => *failures.entry(code_of(&b)).or_default() += 1,
                            }
                        }
                    }
                    Err(_) => break,
                }
            }
            (sent, bytes, failures)
        }));
    }
    let (mut sent, mut sent_bytes) = (0u64, 0u64);
    let mut failures: BTreeMap<String, u64> = BTreeMap::new();
    for task in senders {
        let (n, b, f) = task.await.expect("sender");
        sent += n;
        sent_bytes += b;
        for (code, n) in f {
            *failures.entry(code).or_default() += n;
        }
    }
    let send_secs = started
        .elapsed()
        .as_secs_f64()
        .min(cfg.seconds as f64 + 1.0);
    let cpu_after = cfg.pid.and_then(cpu_seconds);
    let own_after = cpu_seconds(std::process::id());

    let mut all = Received::default();
    for task in receivers {
        let r = task.await.expect("receiver");
        all.messages += r.messages;
        all.bytes += r.bytes;
        all.skipped += r.skipped;
        all.latencies.extend(r.latencies);
    }
    all.latencies.sort_unstable();
    let pct = |p: f64| {
        let i =
            ((all.latencies.len() as f64 * p) as usize).min(all.latencies.len().saturating_sub(1));
        Duration::from_micros(all.latencies.get(i).copied().unwrap_or_default())
    };
    let mb = |n: u64| n as f64 / 1_000_000.0;
    println!(
        "room storm: {} agents, {}-byte messages, {:.1}s, signed",
        cfg.agents, cfg.body_bytes, send_secs
    );
    println!(
        "  accepted   {:>9.0} msg/s   {:>8.2} MB/s of text   ({:.2} MB/s per agent)",
        sent as f64 / send_secs,
        mb(sent_bytes) / send_secs,
        mb(sent_bytes) / send_secs / cfg.agents as f64
    );
    println!(
        "  delivered  {:>9.0} msg/s   {:>8.2} MB/s on the wire (fan-out x{})",
        all.messages as f64 / send_secs,
        mb(all.bytes) / send_secs,
        cfg.agents - 1
    );
    println!(
        "  latency    p50 {:?}   p99 {:?}   max {:?}   ({} frames sampled)",
        pct(0.5),
        pct(0.99),
        Duration::from_micros(all.latencies.last().copied().unwrap_or_default()),
        all.latencies.len()
    );
    println!(
        "  skipped    {} (pushed out of the room before a receiver took them)",
        all.skipped
    );
    if failures.is_empty() {
        println!("  failures   none");
    } else {
        println!("  failures   {failures:?}");
    }
    if let (Some(a), Some(b)) = (own_before, own_after) {
        println!(
            "  load generator cpu {:.2} s/s (it shares the machine with the daemon)",
            (b - a) / send_secs
        );
    }
    if let (Some(a), Some(b)) = (cpu_before, cpu_after) {
        println!(
            "  daemon cpu {:.2} s/s ({:.0}% of one core)",
            (b - a) / send_secs,
            (b - a) / send_secs * 100.0
        );
    }
}

fn micros_wall() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros())
}
