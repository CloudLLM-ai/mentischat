//! The signed-room REST routes end to end through the real router: key
//! binding, signed operations, the plain routes' refusal, and the status codes
//! of the new errors. No sockets.

use std::sync::Arc;

use axum::Router;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use mentischat::bus::Bus;
use mentischat::rest;
use mentischat::signed::{
    deregister_payload, reclaim_payload, register_key_payload, Envelope, Keypair, SignedOp,
};

fn app() -> (tempfile::TempDir, Router) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("signed-http")).unwrap());
    (dir, rest::router(bus))
}

async fn call(app: &Router, method: &str, uri: &str, body: Option<Value>) -> (u16, Value) {
    let builder = http::Request::builder().method(method).uri(uri);
    let req = match body {
        Some(v) => builder
            .header("content-type", "application/json")
            .body(axum::body::Body::from(v.to_string()))
            .unwrap(),
        None => builder.body(axum::body::Body::empty()).unwrap(),
    };
    let resp = app.clone().oneshot(req).await.unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Register `name` and bind `keys` to it over REST.
async fn enroll(app: &Router, name: &str, keys: &Keypair) {
    call(app, "POST", "/agents", Some(json!({ "agent": name }))).await;
    let key = keys.public();
    let sig = keys.sign(&register_key_payload(name, &key));
    let (status, v) = call(
        app,
        "PUT",
        &format!("/agents/{name}/key"),
        Some(json!({ "public_key": key.to_hex(), "signature": sig.to_hex() })),
    )
    .await;
    assert_eq!(
        (status, v["publicKey"].as_str()),
        (200, Some(key.to_hex().as_str()))
    );
}

/// A signed op as the JSON body of `POST /signed/ops`.
fn op_body(keys: &Keypair, agent: &str, room: &str, counter: u64, op: &SignedOp) -> Value {
    let sig = keys.sign(&op.payload(room, agent, counter));
    let mut v = json!({
        "op": op.kind().as_str(), "agent": agent, "room": room,
        "counter": counter, "signature": sig.to_hex(),
    });
    match op {
        SignedOp::Send { body } => v["body"] = json!(body),
        SignedOp::Invite {
            invitee,
            invitee_key,
        } => {
            v["invitee"] = json!(invitee);
            v["invitee_key"] = json!(invitee_key.to_hex());
        }
        SignedOp::Remove { target }
        | SignedOp::Promote { target }
        | SignedOp::Demote { target }
        | SignedOp::Unban { target } => v["target"] = json!(target),
        SignedOp::Ban { target, target_key } => {
            v["target"] = json!(target);
            v["target_key"] = json!(target_key.map(|k| k.to_hex()));
        }
        SignedOp::Create {
            description,
            public,
        } => {
            v["description"] = json!(description);
            v["public"] = json!(public);
        }
        SignedOp::Welcome { target, welcome } => {
            v["target"] = json!(target);
            v["welcome"] = json!(mentischat::signed::hex_encode(welcome));
        }
        SignedOp::Redeem { token } => v["token"] = json!(token.to_token()),
        SignedOp::RevokeInvite { id } => v["id"] = json!(mentischat::signed::hex_encode(id)),
        SignedOp::CreateSecure { description } => {
            v["description"] = json!(description);
            v["secure"] = json!(true);
        }
        SignedOp::Join
        | SignedOp::Leave
        | SignedOp::Adopt
        | SignedOp::Pause
        | SignedOp::Resume
        | SignedOp::DeleteRoom => {}
    }
    v
}

/// The key routes: a missing key reads as null, binding shows up, a second key
/// conflicts with 409, a bad key is 400, a bad signature 401.
#[tokio::test]
async fn key_routes_bind_read_and_conflict() {
    let (_d, app) = app();
    let keys = Keypair::from_seed([1; 32]);
    call(&app, "POST", "/agents", Some(json!({ "agent": "alice" }))).await;
    let (s, v) = call(&app, "GET", "/agents/alice/key", None).await;
    assert_eq!((s, v["publicKey"].is_null()), (200, true));

    enroll(&app, "alice", &keys).await;
    let (_, v) = call(&app, "GET", "/agents/alice/key", None).await;
    assert_eq!(v["publicKey"], keys.public().to_hex());

    let rival = Keypair::from_seed([2; 32]);
    let sig = rival.sign(&register_key_payload("alice", &rival.public()));
    let body = json!({ "public_key": rival.public().to_hex(), "signature": sig.to_hex() });
    let (s, v) = call(&app, "PUT", "/agents/alice/key", Some(body)).await;
    assert_eq!((s, v["error"].as_str()), (409, Some("key_conflict")));

    let (s, v) = call(
        &app,
        "PUT",
        "/agents/alice/key",
        Some(json!({"public_key": "zz", "signature": "00"})),
    )
    .await;
    assert_eq!((s, v["error"].as_str()), (400, Some("invalid_key")));
    let body = json!({ "public_key": keys.public().to_hex(), "signature": "00" });
    let (s, v) = call(&app, "PUT", "/agents/alice/key", Some(body)).await;
    assert_eq!((s, v["error"].as_str()), (401, Some("invalid_signature")));
    let (s, v) = call(&app, "GET", "/agents/ghost/key", None).await;
    assert_eq!((s, v["error"].as_str()), (404, Some("unregistered")));
}

/// Create, invite, join, send over REST; the plain inbox shows an envelope
/// that verifies; the plain send route answers 401 `signature_required`.
#[tokio::test]
async fn a_signed_conversation_over_rest() {
    let (_d, app) = app();
    let (ak, bk) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&app, "alice", &ak).await;
    enroll(&app, "bob", &bk).await;

    let create = SignedOp::Create {
        description: "ops room".into(),
        public: false,
    };
    let (s, v) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(op_body(&ak, "alice", "ops", 1, &create)),
    )
    .await;
    assert_eq!((s, v["private"].as_bool()), (200, Some(true)), "{v}");
    let invite = SignedOp::Invite {
        invitee: "bob".into(),
        invitee_key: bk.public(),
    };
    let (s, _) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(op_body(&ak, "alice", "ops", 2, &invite)),
    )
    .await;
    assert_eq!(s, 200);
    let (s, v) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(op_body(&bk, "bob", "ops", 1, &SignedOp::Join)),
    )
    .await;
    assert_eq!((s, v["members"].as_array().map(Vec::len)), (200, Some(2)));

    let hi = SignedOp::Send {
        body: "No reply needed: hello".into(),
    };
    let (s, v) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(op_body(&ak, "alice", "ops", 3, &hi)),
    )
    .await;
    assert_eq!((s, v["room"].as_str()), (200, Some("ops")), "{v}");

    let (_, inbox) = call(&app, "GET", "/inboxes/bob", None).await;
    let text = inbox["messages"][0]["body"].as_str().unwrap();
    let env = Envelope::parse(text).unwrap();
    assert_eq!(env.body, "No reply needed: hello");
    assert!(env.verify("ops", "alice").is_ok());

    let (s, v) = call(&app, "GET", "/signed/rooms/ops?agent=bob", None).await;
    assert_eq!(s, 200);
    assert_eq!(v["members"][0]["publicKey"], ak.public().to_hex());

    let plain = json!({ "from": "alice", "room": "ops", "body": "unsigned" });
    let (s, v) = call(&app, "POST", "/messages", Some(plain)).await;
    assert_eq!((s, v["error"].as_str()), (401, Some("signature_required")));
    let (s, v) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(op_body(&ak, "alice", "ops", 3, &hi)),
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (409, Some("stale_counter")),
        "replay: {v}"
    );
    assert_eq!(v["last"], 3);
}

/// Bad request shapes: unknown op, `register_key` as a room op, a missing
/// counter, a non-hex signature, and a stranger asking for the member list.
#[tokio::test]
async fn malformed_signed_requests_are_client_errors() {
    let (_d, app) = app();
    let ak = Keypair::from_seed([1; 32]);
    enroll(&app, "alice", &ak).await;
    let good = op_body(
        &ak,
        "alice",
        "ops",
        1,
        &SignedOp::Create {
            description: String::new(),
            public: false,
        },
    );

    let mut bad = good.clone();
    bad["op"] = json!("explode");
    let (s, v) = call(&app, "POST", "/signed/ops", Some(bad)).await;
    assert_eq!((s, v["error"].as_str()), (400, Some("invalid_body")));
    let mut bad = good.clone();
    bad["op"] = json!("register_key");
    assert_eq!(call(&app, "POST", "/signed/ops", Some(bad)).await.0, 400);
    let mut bad = good.clone();
    bad.as_object_mut().unwrap().remove("counter");
    assert_eq!(call(&app, "POST", "/signed/ops", Some(bad)).await.0, 400);
    let mut bad = good.clone();
    bad["signature"] = json!("not hex");
    let (s, v) = call(&app, "POST", "/signed/ops", Some(bad)).await;
    assert_eq!((s, v["error"].as_str()), (401, Some("invalid_signature")));
    let mut bad = good.clone();
    bad["counter"] = json!("12abc");
    assert_eq!(call(&app, "POST", "/signed/ops", Some(bad)).await.0, 400);
    // An array is a batch: a bad entry fails alone, in its place.
    let (s, v) = call(&app, "POST", "/signed/ops", Some(json!([1]))).await;
    assert_eq!((s, v[0]["error"].as_str()), (200, Some("invalid_body")));
    assert_eq!(
        call(&app, "POST", "/signed/ops", Some(json!("op"))).await.0,
        400
    );

    call(&app, "POST", "/signed/ops", Some(good)).await;
    call(&app, "POST", "/agents", Some(json!({ "agent": "eve" }))).await;
    let (s, v) = call(&app, "GET", "/signed/rooms/ops?agent=eve", None).await;
    assert_eq!((s, v["error"].as_str()), (404, Some("room_not_found")));
    let (s, _) = call(&app, "GET", "/signed/rooms/ops", None).await;
    assert_eq!(s, 400);
}

/// `POST /agents` takes back a key-bound name with `counter` and `signature`
/// signed by its key, and maps each way the proof can fail to its status.
#[tokio::test]
async fn post_agents_reclaims_a_key_bound_name_with_a_signed_proof() {
    let (_d, app) = app();
    let owner = Keypair::from_seed([1; 32]);
    enroll(&app, "Vega", &owner).await;
    let body = |keys: &Keypair, counter: u64| {
        let sig = keys.sign(&reclaim_payload("vega", counter));
        json!({ "agent": "vega", "reclaim": true, "counter": counter, "signature": sig.to_hex() })
    };

    let (s, v) = call(
        &app,
        "POST",
        "/agents",
        Some(json!({"agent": "vega", "reclaim": true})),
    )
    .await;
    assert_eq!((s, v["error"].as_str()), (409, Some("name_taken")), "{v}");

    let stranger = Keypair::from_seed([9; 32]);
    let (s, v) = call(&app, "POST", "/agents", Some(body(&stranger, 5))).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (401, Some("invalid_signature")),
        "{v}"
    );

    let (s, v) = call(&app, "POST", "/agents", Some(body(&owner, 5))).await;
    assert_eq!(
        (s, v["agent"].as_str(), v["created"].as_bool()),
        (200, Some("Vega"), Some(false)),
        "{v}"
    );

    let (s, v) = call(&app, "POST", "/agents", Some(body(&owner, 5))).await;
    assert_eq!(
        (s, v["error"].as_str(), v["last"].as_u64()),
        (409, Some("stale_counter"), Some(5)),
        "{v}"
    );

    for (bad, error) in [
        (
            json!({"agent": "vega", "reclaim": true, "counter": 6}),
            "invalid_body",
        ),
        (
            json!({"agent": "vega", "reclaim": true, "signature": "00"}),
            "invalid_body",
        ),
        (
            json!({"agent": "vega", "reclaim": true, "counter": "x", "signature": "00"}),
            "invalid_body",
        ),
        (
            json!({"agent": "vega", "reclaim": true, "counter": 6, "signature": "zz"}),
            "invalid_signature",
        ),
    ] {
        let (s, v) = call(&app, "POST", "/agents", Some(bad.clone())).await;
        assert_eq!(v["error"].as_str(), Some(error), "{bad} -> {s} {v}");
    }
}

/// `DELETE /agents/{agent}` releases a key-bound name only with `counter` and
/// `signature` query parameters signed by its key, and maps each failure.
#[tokio::test]
async fn delete_agents_needs_a_signed_proof_for_a_key_bound_name() {
    let (_d, app) = app();
    let owner = Keypair::from_seed([1; 32]);
    enroll(&app, "Vega", &owner).await;
    let uri = |keys: &Keypair, counter: u64| {
        let sig = keys.sign(&deregister_payload("vega", counter));
        format!("/agents/vega?counter={counter}&signature={}", sig.to_hex())
    };

    let (s, v) = call(&app, "DELETE", "/agents/vega", None).await;
    assert_eq!(
        (s, v["error"].as_str(), v["agent"].as_str()),
        (401, Some("proof_required"), Some("Vega")),
        "{v}"
    );
    let stranger = Keypair::from_seed([9; 32]);
    let (s, v) = call(&app, "DELETE", &uri(&stranger, 5), None).await;
    assert_eq!(
        (s, v["error"].as_str()),
        (401, Some("invalid_signature")),
        "{v}"
    );
    let reclaim_sig = owner.sign(&reclaim_payload("vega", 5)).to_hex();
    let (s, v) = call(
        &app,
        "DELETE",
        &format!("/agents/vega?counter=5&signature={reclaim_sig}"),
        None,
    )
    .await;
    assert_eq!(
        (s, v["error"].as_str()),
        (401, Some("invalid_signature")),
        "{v}"
    );
    for bad in [
        "/agents/vega?counter=5",
        "/agents/vega?signature=00",
        "/agents/vega?counter=x&signature=00",
    ] {
        let (s, v) = call(&app, "DELETE", bad, None).await;
        assert_eq!(
            (s, v["error"].as_str()),
            (400, Some("invalid_body")),
            "{bad} {v}"
        );
    }

    let (s, v) = call(&app, "DELETE", &uri(&owner, 5), None).await;
    assert_eq!((s, v["agent"].as_str()), (200, Some("Vega")), "{v}");
    let (s, v) = call(&app, "GET", "/agents/vega/key", None).await;
    assert_eq!((s, v["error"].as_str()), (404, Some("unregistered")), "{v}");
}

/// Roles, bans, rotation and `whois` over REST: the role and fingerprint are
/// in the room listing, a participant's admin op is 403 `not_an_admin`, a
/// rotation answers with the new binding, and `whois` reports it.
#[tokio::test]
async fn roles_rotation_and_whois_over_rest() {
    use mentischat::signed::rotate_key_payload;
    let (_d, app) = app();
    let (alice, bob) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&app, "alice", &alice).await;
    enroll(&app, "bob", &bob).await;
    let create = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let post = |body| call(&app, "POST", "/signed/ops", Some(body));
    assert_eq!(
        post(op_body(&alice, "alice", "lobby", 1, &create)).await.0,
        200
    );
    assert_eq!(
        post(op_body(&bob, "bob", "lobby", 1, &SignedOp::Join))
            .await
            .0,
        200
    );
    let (status, v) = call(&app, "GET", "/signed/rooms/lobby?agent=bob", None).await;
    assert_eq!(status, 200);
    assert_eq!(v["public"], true);
    assert_eq!(v["admins"], json!(["Alice"]));
    assert_eq!(v["members"][1]["role"], "participant");
    assert_eq!(v["members"][1]["fingerprint"], bob.public().fingerprint());

    let promote = SignedOp::Promote {
        target: "bob".into(),
    };
    let (status, v) = post(op_body(&bob, "bob", "lobby", 2, &promote)).await;
    assert_eq!((status, v["error"].as_str()), (403, Some("not_an_admin")));

    let next = Keypair::from_seed([22; 32]);
    let new = next.public();
    let body = json!({
        "new_key": new.to_hex(),
        "counter": 5,
        "signature": bob.sign(&rotate_key_payload("bob", 5, &new)).to_hex(),
        "proof": next.sign(&register_key_payload("bob", &new)).to_hex(),
    });
    let (status, v) = call(&app, "POST", "/agents/bob/key/rotate", Some(body.clone())).await;
    assert_eq!(status, 200);
    assert_eq!(v["publicKey"], new.to_hex());
    assert_eq!(v["fingerprint"], new.fingerprint());
    // Replaying it finds the new key already bound.
    let (status, v) = call(&app, "POST", "/agents/bob/key/rotate", Some(body)).await;
    assert_eq!((status, v["error"].as_str()), (400, Some("invalid_key")));

    let (status, v) = call(&app, "GET", "/agents/bob/whois", None).await;
    assert_eq!(status, 200);
    assert_eq!(v["publicKey"], new.to_hex());
    assert_eq!(v["fingerprint"], new.fingerprint());
    let (status, _) = call(&app, "GET", "/agents/nobody/whois", None).await;
    assert_eq!(status, 404);
}

/// Malformed role, ban and rotation requests are contract errors.
#[tokio::test]
async fn malformed_role_and_rotation_requests_are_refused() {
    let (_d, app) = app();
    let alice = Keypair::from_seed([1; 32]);
    enroll(&app, "alice", &alice).await;
    let post = |body: Value| call(&app, "POST", "/signed/ops", Some(body));
    let base = |op: &str| json!({ "op": op, "agent": "alice", "room": "r", "counter": 1, "signature": "00".repeat(64) });
    let with = |mut v: Value, k: &str, x: Value| {
        v[k] = x;
        v
    };
    let cases = [
        (
            with(base("create"), "description", json!(5)),
            "invalid_description",
        ),
        (with(base("create"), "public", json!("yes")), "invalid_body"),
        (base("promote"), "invalid_body"),
        (base("demote"), "invalid_body"),
        (base("unban"), "invalid_body"),
        (
            with(
                with(base("ban"), "target", json!("x")),
                "target_key",
                json!("zz"),
            ),
            "invalid_key",
        ),
        (base("rotate_key"), "invalid_body"),
        (base("direct"), "invalid_body"),
    ];
    for (body, want) in cases {
        let (_, v) = post(body.clone()).await;
        assert_eq!(v["error"], want, "{body}");
    }
    let rotate = |body: Value| call(&app, "POST", "/agents/alice/key/rotate", Some(body));
    let key = Keypair::from_seed([2; 32]).public().to_hex();
    let sig = "00".repeat(64);
    for (body, want) in [
        (
            json!({ "counter": 1, "signature": sig, "proof": sig }),
            "invalid_body",
        ),
        (
            json!({ "new_key": key, "signature": sig, "proof": sig }),
            "invalid_body",
        ),
        (
            json!({ "new_key": key, "counter": 1, "signature": sig }),
            "invalid_body",
        ),
        (
            json!({ "new_key": key, "counter": 1, "signature": sig, "proof": "zz" }),
            "invalid_signature",
        ),
        (
            json!({ "new_key": key, "counter": 1, "signature": sig, "proof": sig }),
            "invalid_signature",
        ),
    ] {
        let (_, v) = rotate(body.clone()).await;
        assert_eq!(v["error"], want, "{body}");
    }
}

/// An array posted to `/signed/ops` applies its operations in order and
/// answers one result each: sends land in order and verify, and one bad
/// operation (a replayed counter, a forged signature, a malformed entry)
/// fails alone.
#[tokio::test]
async fn an_array_of_signed_ops_is_applied_in_order_and_fails_one_by_one() {
    let (_d, app) = app();
    let (ak, bk) = (Keypair::from_seed([1; 32]), Keypair::from_seed([2; 32]));
    enroll(&app, "alice", &ak).await;
    enroll(&app, "bob", &bk).await;
    let create = SignedOp::Create {
        description: "batch".into(),
        public: false,
    };
    let invite = SignedOp::Invite {
        invitee: "bob".into(),
        invitee_key: bk.public(),
    };
    // Control ops and sends mix in one array: the run of sends after the
    // invite is applied together.
    let send = |n: u64| SignedOp::Send {
        body: format!("No reply needed: m{n}"),
    };
    let mut forged = op_body(&ak, "alice", "ops", 6, &send(6));
    forged["body"] = json!("No reply needed: something else");
    let batch = json!([
        op_body(&ak, "alice", "ops", 1, &create),
        op_body(&ak, "alice", "ops", 2, &invite),
        op_body(&bk, "bob", "ops", 1, &SignedOp::Join),
        op_body(&ak, "alice", "ops", 3, &send(3)),
        op_body(&ak, "alice", "ops", 4, &send(4)),
        op_body(&ak, "alice", "ops", 4, &send(4)),
        op_body(&ak, "alice", "ops", 5, &send(5)),
        forged,
        json!({ "op": "send" }),
    ]);
    let (s, v) = call(&app, "POST", "/signed/ops", Some(batch)).await;
    assert_eq!(s, 200, "{v}");
    let results = v.as_array().unwrap();
    assert_eq!(results.len(), 9);
    assert_eq!(results[0]["private"], true, "{v}");
    assert_eq!(results[2]["members"].as_array().map(Vec::len), Some(2));
    for i in [3, 4, 6] {
        assert_eq!(results[i]["room"], "ops", "send {i}: {v}");
    }
    assert_eq!(results[5]["error"], "stale_counter", "{v}");
    assert_eq!(results[7]["error"], "invalid_signature", "{v}");
    assert_eq!(results[8]["error"], "invalid_body", "{v}");

    let (_, inbox) = call(&app, "GET", "/inboxes/bob?limit=10", None).await;
    let bodies: Vec<String> = inbox["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| {
            Envelope::parse(m["body"].as_str().unwrap())
                .unwrap()
                .body
                .to_string()
        })
        .collect();
    assert_eq!(
        bodies,
        [
            "No reply needed: m3",
            "No reply needed: m4",
            "No reply needed: m5"
        ]
    );

    for bad in [
        json!([]),
        Value::Array((0..300).map(|_| json!({})).collect()),
    ] {
        let (s, v) = call(&app, "POST", "/signed/ops", Some(bad)).await;
        assert_eq!((s, v["error"].as_str()), (400, Some("invalid_body")));
    }
}

/// Each signed op names its own fields, and one that does not parse is a
/// client error before any signature is looked at: a bad token, invite id,
/// key or welcome (not hex), a description that is not text, or a `public`
/// that is not a boolean.
#[tokio::test]
async fn signed_op_fields_that_do_not_parse_are_client_errors() {
    let (_d, app) = app();
    let ak = Keypair::from_seed([1; 32]);
    enroll(&app, "alice", &ak).await;
    let signed = |op: &str, extra: Value| {
        let mut body = json!({
            "op": op, "agent": "alice", "room": "ops",
            "counter": 1, "signature": ak.sign(b"anything").to_hex(),
        });
        for (k, v) in extra.as_object().unwrap() {
            body[k] = v.clone();
        }
        body
    };
    let key = Keypair::from_seed([2; 32]).public().to_hex();
    for (op, extra, expected) in [
        ("redeem", json!({ "token": "not a token" }), "invalid_body"),
        ("revoke_invite", json!({ "id": "zz" }), "invalid_body"),
        ("create", json!({ "description": 5 }), "invalid_description"),
        ("create", json!({ "public": "yes" }), "invalid_body"),
        (
            "invite",
            json!({ "invitee": "bob", "invitee_key": "zz" }),
            "invalid_key",
        ),
        (
            "ban",
            json!({ "target": "bob", "target_key": "zz" }),
            "invalid_key",
        ),
        (
            "welcome",
            json!({ "target": "bob", "welcome": "zz" }),
            "invalid_body",
        ),
        ("send", json!({ "body": 5 }), "invalid_body"),
    ] {
        let (status, v) = call(&app, "POST", "/signed/ops", Some(signed(op, extra))).await;
        assert_eq!(
            (status, v["error"].as_str()),
            (400, Some(expected)),
            "{op}: {v}"
        );
    }
    // A key that parses but is not alice's fails on the signature, not the shape.
    let (status, _) = call(
        &app,
        "POST",
        "/signed/ops",
        Some(signed(
            "invite",
            json!({ "invitee": "bob", "invitee_key": key }),
        )),
    )
    .await;
    assert_ne!(status, 400);
}
