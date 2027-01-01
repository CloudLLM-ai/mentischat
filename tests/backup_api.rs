//! Signed backup management and in-place recovery.
mod common;
use common::{
    bind_key, name,
    process::{http, http_with, Running},
    register,
};
use mentischat::{
    bus::{AgentRole, Bus},
    home::Home,
    remote::authorization_for,
    signed::{hex_decode, Binding, Keypair},
};
use serde_json::{json, Value};
use std::{fs, sync::Arc, time::SystemTime};
use tower::ServiceExt;

fn auth(
    who: &str,
    keys: &Keypair,
    binding: Binding,
    host: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> String {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    authorization_for(
        binding,
        who,
        keys,
        (host, method, path),
        body,
        (now, *uuid::Uuid::new_v4().as_bytes()),
    )
}

#[tokio::test]
async fn signed_backup_roles() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(
        Bus::new(&dir)
            .unwrap()
            .with_journaled_store(&dir.join(mentischat::bus::STORE_FILE), Default::default())
            .unwrap(),
    );
    register(&bus, &["Owner", "Chief", "Lead", "Member"]).await;
    let app = mentischat::rest::router(bus.clone());
    for (i, who) in ["Owner", "Chief", "Lead", "Member", "Unknown"]
        .into_iter()
        .enumerate()
    {
        let keys = if who == "Unknown" {
            Keypair::from_seed([i as u8; 32])
        } else {
            bind_key(&bus, who, i as u8).await
        };
        match who {
            "Owner" => {
                bus.set_operator(&name(who), keys.public()).unwrap();
            }
            "Chief" | "Lead" => {
                bus.operator_set_role(
                    &name(who),
                    if who == "Chief" {
                        AgentRole::ChiefOfStaff
                    } else {
                        AgentRole::Lead
                    },
                )
                .await
                .unwrap();
            }
            _ => {}
        }
        for (method, path) in [
            ("POST", "/backups"),
            ("GET", "/backups"),
            ("GET", "/backups/missing.mentischat"),
            ("DELETE", "/backups/missing.mentischat"),
            ("POST", "/restore"),
        ] {
            let host = mentischat::BIND_ADDR.to_string();
            let signature = auth(who, &keys, Binding::V1, &host, method, path, b"");
            let req = http::Request::builder()
                .method(method)
                .uri(path)
                .header("host", host)
                .header("authorization", signature)
                .body(axum::body::Body::empty())
                .unwrap();
            let res = app.clone().oneshot(req).await.unwrap();
            let denied = i > 1 || (i == 1 && (method == "DELETE" || path == "/restore"));
            let expected = if denied {
                403
            } else if path == "/backups" {
                200
            } else if path == "/restore" {
                400
            } else {
                404
            };
            assert_eq!(res.status().as_u16(), expected, "{who} {method} {path}");
        }
    }
}

#[tokio::test]
async fn retention_and_restore_restart() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("live");
    let (mut daemon, _) = Running::start_on_free_port(&dir, |cmd| {
        cmd.env("MENTISCHAT_BACKUP_KEEP", "2")
            .env("MENTISCHAT_OPERATOR", "Owner");
    });
    let keys = Keypair::from_seed(
        hex_decode(fs::read_to_string(dir.join("operator.key")).unwrap().trim()).unwrap(),
    );
    let binding = Binding::V2(Home::open(&dir).unwrap().id());
    let call = |method: &str, path: &str, body: &str, expected: u16| {
        let sig = auth(
            "Owner",
            &keys,
            binding,
            &daemon.addr.to_string(),
            method,
            path,
            body.as_bytes(),
        );
        let (status, reply) = http_with(
            daemon.addr,
            method,
            path,
            &[("Authorization", &sig)],
            Some(body),
        );
        assert_eq!(status, expected, "{method} {path} {reply}");
        serde_json::from_str::<Value>(&reply).unwrap()
    };
    assert_eq!(http(daemon.addr, "GET", "/backups", None).0, 403);
    assert_eq!(
        http(daemon.addr, "GET", "/dashboard/api/backups", None).0,
        401
    );
    let first = call("POST", "/backups", "{}", 200);
    let pass = uuid::Uuid::new_v4().to_string();
    let body = json!({"include_keys":true,"passphrase":pass}).to_string();
    let second = call("POST", "/backups", &body, 200);
    assert_eq!(second["encrypted"], true);
    assert!(!second.to_string().contains(&pass));
    let saved = call("POST", "/backups", "{}", 200);
    call("POST", "/backups", "{}", 200);
    let list = call("GET", "/backups", "", 200);
    // Keep is 2 data archives; the key archive is never pruned, so 3 remain.
    assert_eq!(list["backups"].as_array().unwrap().len(), 3);
    assert!(list.to_string().contains(second["name"].as_str().unwrap()));
    assert!(!list.to_string().contains(first["name"].as_str().unwrap()));
    call("POST", "/restore", r#"{"upload":"broken"}"#, 400);
    assert_eq!(list, call("GET", "/backups", "", 200));
    assert_eq!(
        http(
            daemon.addr,
            "POST",
            "/agents",
            Some(r#"{"agent":"AfterSnapshot"}"#)
        )
        .0,
        200
    );
    assert!(http(daemon.addr, "GET", "/agents", None)
        .1
        .contains("AfterSnapshot"));
    let response = call(
        "POST",
        "/restore",
        &json!({"name":saved["name"]}).to_string(),
        200,
    );
    assert!(response["before"]["name"].is_string());
    assert!(!daemon.drain_log().join("").contains(&pass));
    daemon.wait_for_log("serving MCP");
    assert!(!http(daemon.addr, "GET", "/agents", None)
        .1
        .contains("AfterSnapshot"));
    // Upload the automatic pre-restore copy to recover the later registration.
    let archive = fs::read(
        dir.join("backups")
            .join(response["before"]["name"].as_str().unwrap()),
    )
    .unwrap();
    let mut upload = b"{}\n".to_vec();
    upload.extend_from_slice(&archive);
    let sig = auth(
        "Owner",
        &keys,
        binding,
        &daemon.addr.to_string(),
        "POST",
        "/restore",
        &upload,
    );
    let digest = mentischat::signed::hex_encode(&<sha2::Sha256 as sha2::Digest>::digest(&upload));
    let reply = reqwest::Client::new()
        .post(format!("http://{}/restore", daemon.addr))
        .header("Authorization", sig)
        .header("Content-Type", "application/octet-stream")
        .header("X-Backup-Sha256", digest)
        .body(upload)
        .send()
        .await
        .unwrap();
    assert_eq!(reply.status(), 200);
    daemon.wait_for_log("serving MCP");
    assert!(http(daemon.addr, "GET", "/agents", None)
        .1
        .contains("AfterSnapshot"));
    let (status, logs) = daemon.terminate_with_log();
    assert!(status.success());
    assert!(!logs.join("").contains(&pass));
}

#[tokio::test]
async fn chief_can_read_private_room_data_but_cannot_access_identity_archives() {
    use http_body_util::BodyExt;
    use sha2::Digest;
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("data");
    Home::open(&dir).unwrap();
    let bus = Arc::new(
        Bus::new(&dir)
            .unwrap()
            .with_journaled_store(&dir.join(mentischat::bus::STORE_FILE), Default::default())
            .unwrap(),
    );
    register(&bus, &["Owner", "Chief", "Writer"]).await;
    let owner = bind_key(&bus, "Owner", 1).await;
    let chief = bind_key(&bus, "Chief", 2).await;
    bus.set_operator(&name("Owner"), owner.public()).unwrap();
    bus.operator_set_role(&name("Chief"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let room = common::room("hidden");
    bus.create_room(&name("Writer"), &room, true, None)
        .await
        .unwrap();
    let marker = uuid::Uuid::new_v4().to_string();
    bus.send_room(&name("Writer"), &room, marker.clone())
        .await
        .unwrap();

    let app = mentischat::rest::router(bus);
    let request = |operator: bool, method: &str, path: &str, data: Vec<u8>| {
        let (who, keys) = if operator {
            ("Owner", &owner)
        } else {
            ("Chief", &chief)
        };
        let host = mentischat::BIND_ADDR.to_string();
        let signature = auth(who, keys, Binding::V1, &host, method, path, &data);
        let mut req = http::Request::builder()
            .method(method)
            .uri(path)
            .header("host", host)
            .header("authorization", signature);
        if path == "/restore" {
            req = req
                .header("content-type", "application/octet-stream")
                .header(
                    "x-backup-sha256",
                    mentischat::signed::hex_encode(&sha2::Sha256::digest(&data)),
                );
        }
        let req = req.body(axum::body::Body::from(data)).unwrap();
        let app = app.clone();
        async move {
            let res = app.oneshot(req).await.unwrap();
            (
                res.status().as_u16(),
                res.into_body().collect().await.unwrap().to_bytes(),
            )
        }
    };
    let secret = json!({"include_keys":true,"passphrase":uuid::Uuid::new_v4().to_string()})
        .to_string()
        .into_bytes();
    assert_eq!(
        request(false, "POST", "/backups", secret.clone()).await.0,
        403
    );
    let (status, bytes) = request(true, "POST", "/backups", secret).await;
    assert_eq!(status, 200);
    let path = |data: &[u8]| {
        format!(
            "/backups/{}",
            serde_json::from_slice::<Value>(data).unwrap()["name"]
                .as_str()
                .unwrap()
        )
    };
    let protected = path(&bytes);
    assert_eq!(request(false, "GET", &protected, vec![]).await.0, 403);
    assert_eq!(request(false, "DELETE", &protected, vec![]).await.0, 403);
    let list = || request(false, "GET", "/backups", vec![]);
    assert_eq!(
        serde_json::from_slice::<Value>(&list().await.1).unwrap()["backups"],
        json!([])
    );
    let (_, created) = request(false, "POST", "/backups", vec![]).await;
    let data = path(&created);
    let (status, archive) = request(false, "GET", &data, vec![]).await;
    assert_eq!(status, 200);
    assert!(archive
        .windows(marker.len())
        .any(|w| w == marker.as_bytes()));
    let mut upload = b"{}\n".to_vec();
    upload.extend_from_slice(&archive);
    let before = list().await;
    upload[128] ^= 1;
    assert_eq!(request(true, "POST", "/restore", upload).await.0, 400);
    assert_eq!(before, list().await);
    assert_eq!(request(true, "DELETE", &protected, vec![]).await.0, 200);
    assert_eq!(request(true, "GET", &protected, vec![]).await.0, 404);
}
