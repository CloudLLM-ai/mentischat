//! Backup retention, creation rate limit, audit trail and damaged-file
//! handling through the signed REST surface. One test: it sets a process-wide
//! retention variable and a global log capture.
mod common;
use common::{bind_key, name, register};
use http_body_util::BodyExt;
use mentischat::{
    bus::{AgentRole, Bus},
    home::Home,
    remote::authorization_for,
    signed::{Binding, Keypair},
};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    sync::{Arc, Mutex},
    time::SystemTime,
};
use tower::ServiceExt;

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);
impl Write for Capture {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn call(
    app: &axum::Router,
    who: &str,
    keys: &Keypair,
    method: &str,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let data = if body.is_null() {
        vec![]
    } else {
        body.to_string().into_bytes()
    };
    let host = mentischat::BIND_ADDR.to_string();
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let sig = authorization_for(
        Binding::V1,
        who,
        keys,
        (&host, method, path),
        &data,
        (now, *uuid::Uuid::new_v4().as_bytes()),
    );
    let req = http::Request::builder()
        .method(method)
        .uri(path)
        .header("host", host)
        .header("authorization", sig)
        .body(axum::body::Body::from(data))
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status().as_u16();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn retention_rate_limit_audit_and_damaged_files() {
    std::env::set_var("MENTISCHAT_BACKUP_KEEP", "2");
    let log = Capture::default();
    let sink = log.clone();
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || sink.clone())
        .init();
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(
        Bus::new(&dir)
            .unwrap()
            .with_journaled_store(&dir.join(mentischat::bus::STORE_FILE), Default::default())
            .unwrap(),
    );
    register(&bus, &["Owner", "Chief"]).await;
    let owner = bind_key(&bus, "Owner", 1).await;
    let chief = bind_key(&bus, "Chief", 2).await;
    bus.set_operator(&name("Owner"), owner.public()).unwrap();
    bus.operator_set_role(&name("Chief"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let app = mentischat::rest::router(bus);
    let strong = uuid::Uuid::new_v4().to_string();

    // Operator: one key archive, then data archives; a Chief adds one of its own.
    let (s, key) = call(
        &app,
        "Owner",
        &owner,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":strong}),
    )
    .await;
    assert_eq!(s, 200, "{key}");
    let mut operator_data = vec![];
    for _ in 0..2 {
        let (s, v) = call(&app, "Owner", &owner, "POST", "/backups", json!({})).await;
        assert_eq!(s, 200);
        operator_data.push(v["name"].as_str().unwrap().to_owned());
    }
    let (s, chiefs) = call(&app, "Chief", &chief, "POST", "/backups", json!({})).await;
    assert_eq!(s, 200, "{chiefs}");
    // A second Chief archive inside a minute is refused; the operator is not limited.
    let (s, limited) = call(&app, "Chief", &chief, "POST", "/backups", json!({})).await;
    assert_eq!(
        (s, limited["error"].as_str()),
        (429, Some("backup_rate_limited"))
    );
    for _ in 0..3 {
        let (s, v) = call(&app, "Owner", &owner, "POST", "/backups", json!({})).await;
        assert_eq!(s, 200);
        operator_data.push(v["name"].as_str().unwrap().to_owned());
    }
    // Keep is 2 per class: only the newest two operator data archives remain,
    // the Chief's archive and the key archive are untouched.
    let (_, list) = call(&app, "Owner", &owner, "GET", "/backups", Value::Null).await;
    let names: Vec<&str> = list["backups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&key["name"].as_str().unwrap()),
        "key archive is never pruned"
    );
    assert!(
        names.contains(&chiefs["name"].as_str().unwrap()),
        "operator creates do not evict a Chief's archive"
    );
    let keep: Vec<&String> = operator_data.iter().rev().take(2).collect();
    for n in &operator_data {
        assert_eq!(names.contains(&n.as_str()), keep.contains(&n), "{n}");
    }

    // A Chief's creates cannot evict the operator's: backdate its limit by using the
    // key archive class check above; here prove a Chief sees no key archive.
    let (_, chief_list) = call(&app, "Chief", &chief, "GET", "/backups", Value::Null).await;
    assert!(!chief_list
        .to_string()
        .contains(key["name"].as_str().unwrap()));

    // One corrupt sidecar does not hide the others or fail a create.
    let victim = names
        .iter()
        .find(|n| {
            n.as_bytes() != key["name"].as_str().unwrap().as_bytes()
                && **n != chiefs["name"].as_str().unwrap()
        })
        .unwrap()
        .to_string();
    fs::write(
        dir.join("backups")
            .join(victim.replace(".mentischat", ".json")),
        b"{not json",
    )
    .unwrap();
    let (s, list) = call(&app, "Owner", &owner, "GET", "/backups", Value::Null).await;
    assert_eq!(s, 200, "a damaged sidecar must not fail the list");
    assert!(!list.to_string().contains(&victim));
    assert!(list["backups"].as_array().unwrap().len() >= 2);
    // An archive without a sidecar is kept (never deleted) at the next creation.
    let orphan = dir.join("backups").join("mentischat-1-orphan.mentischat");
    fs::write(&orphan, b"leftover").unwrap();
    let (s, _) = call(&app, "Owner", &owner, "POST", "/backups", json!({})).await;
    assert_eq!(s, 200, "a damaged sidecar must not fail a create");
    assert!(
        orphan.exists(),
        "an archive without a sidecar is never deleted"
    );

    // A weak passphrase is refused on the signed route too.
    let (s, body) = call(
        &app,
        "Owner",
        &owner,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":"short"}),
    )
    .await;
    assert_eq!(
        (s, body["error"].as_str()),
        (400, Some("passphrase_too_short"))
    );

    // An unknown signer is refused and audited.
    let stranger = Keypair::from_seed([99; 32]);
    let (s, _) = call(&app, "Stranger", &stranger, "GET", "/backups", Value::Null).await;
    assert_eq!(s, 403);

    // Audit: actor, action, archive, key flag and outcome, never the passphrase.
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let audit: Vec<&str> = text
        .lines()
        .filter(|l| l.contains("mentischat::backup::audit"))
        .collect();
    assert!(
        audit.iter().any(|l| l.contains("actor=Owner")
            && l.contains("action=\"create\"")
            && l.contains("includes_keys=Some(true)")
            && l.contains("outcome=\"ok\"")),
        "{text}"
    );
    assert!(
        audit.iter().any(|l| l.contains("actor=Chief")
            && l.contains("action=\"create\"")
            && l.contains("backup_rate_limited")),
        "{text}"
    );
    assert!(audit.iter().any(|l| l.contains("action=\"list\"")));
    assert!(audit
        .iter()
        .any(|l| l.contains("without a valid operator or Chief signature")));
    assert!(!text.contains(&strong), "the passphrase is never logged");
}
