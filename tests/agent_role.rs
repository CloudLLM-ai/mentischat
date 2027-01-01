//! An agent's role: granted by the dashboard's operator or a Chief of Staff,
//! kept or given up by the agent (signed when its name has a key), shown by
//! every listing, and kept across a restart. No agent makes itself a Leader.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::connect_info::MockConnectInfo;
use axum::Router;
use common::{bind_key, name, proven_reclaim};
use http_body_util::BodyExt;
use mentischat::bus::{AgentRole, Bus, KeyProof, Registration};
use mentischat::dashboard::DashboardConfig;
use mentischat::signed::{set_role_payload, Keypair};
use mentischat::tools::{parse_role, registration};
use serde_json::{json, Value};
use tower::ServiceExt;

fn lead() -> Registration {
    Registration {
        role: Some(AgentRole::Lead),
        ..Registration::default()
    }
}

fn role_proof(keys: &Keypair, agent: &str, counter: u64, role: &str) -> KeyProof {
    KeyProof {
        counter,
        signature: keys.sign(&set_role_payload(agent, counter, role)),
    }
}

/// Registering with `role: lead` is refused: only the operator or a Chief of
/// Staff makes a Leader. The name stays free and nothing is stored.
#[tokio::test]
async fn test_register_cannot_declare_a_lead() {
    let (_d, bus) = common::fresh_bus("declare");
    let err = bus.register_with(&name("Vega"), lead()).await.unwrap_err();
    assert_eq!(err.code(), "chief_required");
    assert!(
        bus.whois(&name("Vega")).await.is_err(),
        "nothing registered"
    );
    let out = bus.register(&name("Vega")).await.unwrap();
    assert_eq!(out.role, None);
}

/// A Leader the operator made is reported by every listing; a plain member
/// has no role field.
#[tokio::test]
async fn test_a_lead_is_reported_everywhere() {
    let (_d, bus) = common::fresh_bus("role");
    bus.register(&name("Vega")).await.unwrap();
    bind_key(&bus, "Vega", 1).await;
    let out = bus
        .operator_set_role(&name("Vega"), AgentRole::Lead)
        .await
        .unwrap();
    assert_eq!(out.role, Some(AgentRole::Lead));
    bus.register(&name("Rigel")).await.unwrap();

    let listing = bus.list_agents().await.unwrap();
    let role_of = |n: &str| listing.agents.iter().find(|a| a.name == n).unwrap().role;
    assert_eq!(role_of("Vega"), Some(AgentRole::Lead));
    assert_eq!(role_of("Rigel"), None);
    let overview = bus.overview().await.unwrap();
    assert_eq!(
        overview
            .agents
            .iter()
            .find(|a| a.name == "Vega")
            .unwrap()
            .role,
        Some(AgentRole::Lead)
    );
    let live = bus.live_view().unwrap();
    assert!(live.agents.iter().find(|a| a.name == "Vega").unwrap().lead);
    assert!(!live.agents.iter().find(|a| a.name == "Rigel").unwrap().lead);
    let wire = serde_json::to_value(&listing.agents[0]).unwrap();
    assert!(wire.get("role").is_some());
    assert_eq!(
        bus.whois(&name("Vega")).await.unwrap().role,
        Some(AgentRole::Lead)
    );
}

/// The role words parse in any case, `member` and empty clear it, anything else
/// fails `invalid_role`, and an absent role keeps the stored one.
#[test]
fn test_role_words_and_the_invalid_role_code() {
    let parse = |v: Value| parse_role(Some(&v));
    assert_eq!(parse(json!("LEAD")).unwrap(), Some(AgentRole::Lead));
    assert_eq!(parse(json!(" Lead ")).unwrap(), Some(AgentRole::Lead));
    assert_eq!(parse(json!("member")).unwrap(), Some(AgentRole::Member));
    assert_eq!(parse(json!("")).unwrap(), Some(AgentRole::Member));
    assert_eq!(parse_role(None).unwrap(), None);
    assert_eq!(parse(Value::Null).unwrap(), None);
    for bad in [json!("boss"), json!(1), json!(true), json!(["lead"])] {
        assert_eq!(parse(bad).unwrap_err().code(), "invalid_role");
    }
    let (_, opts) = registration(&json!({ "agent": "Vega", "role": "lead" })).unwrap();
    assert_eq!(opts.role, Some(AgentRole::Lead));
    let err = registration(&json!({ "agent": "Vega", "role": "chief" })).unwrap_err();
    assert_eq!(err.code(), "invalid_role");
}

/// A proven reclaim cannot make a Leader, but a Leader the operator made
/// keeps the role by asking for it or leaving it out. Only a signed role
/// change can step down.
#[tokio::test]
async fn test_reregistering_preserves_the_role() {
    let (_d, bus) = common::fresh_bus("rereg");
    bus.register(&name("Vega")).await.unwrap();
    let keys = bind_key(&bus, "Vega", 1).await;
    let with = |counter: u64, role: Option<AgentRole>| Registration {
        role,
        ..proven_reclaim(&keys, "Vega", counter)
    };
    let err = bus
        .register_with(&name("Vega"), with(4, Some(AgentRole::Lead)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "chief_required");
    assert_eq!(bus.whois(&name("Vega")).await.unwrap().role, None);
    bus.operator_set_role(&name("Vega"), AgentRole::Lead)
        .await
        .unwrap();
    let out = bus
        .register_with(&name("Vega"), with(5, Some(AgentRole::Lead)))
        .await
        .unwrap();
    assert_eq!(out.role, Some(AgentRole::Lead), "a Leader keeps it");
    let out = bus
        .register_with(&name("Vega"), with(6, None))
        .await
        .unwrap();
    assert_eq!(out.role, Some(AgentRole::Lead), "absent keeps it");
    let out = bus
        .register_with(&name("Vega"), with(7, Some(AgentRole::Member)))
        .await
        .unwrap_err();
    assert_eq!(out.code(), "role_protected");
    assert_eq!(
        bus.whois(&name("Vega")).await.unwrap().role,
        Some(AgentRole::Lead)
    );
    bus.set_role(
        &name("Vega"),
        AgentRole::Member,
        Some(role_proof(&keys, "Vega", 7, "member")),
    )
    .await
    .unwrap();
    let err = bus
        .register_with(&name("Vega"), with(8, Some(AgentRole::Lead)))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "chief_required", "no taking it back");
}

/// No agent makes itself a Leader, keyless or not. A Leader keeps or gives up
/// its own role with a proof made for that role. Another agent's signature,
/// a signature for the
/// other role and a replayed counter are all refused. Once it has stepped
/// down it cannot take the role back.
#[tokio::test]
async fn test_an_agent_changes_its_own_role_and_nobody_else_can() {
    let (_d, bus) = common::fresh_bus("self");
    bus.register(&name("Free")).await.unwrap();
    let err = bus
        .set_role(&name("Free"), AgentRole::Lead, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "chief_required");
    assert_eq!(
        bus.operator_set_role(&name("Free"), AgentRole::Lead)
            .await
            .unwrap_err()
            .code(),
        "key_required"
    );

    bus.register(&name("Vega")).await.unwrap();
    bus.register(&name("Orion")).await.unwrap();
    let vega = bind_key(&bus, "Vega", 1).await;
    let early = role_proof(&vega, "Vega", 8, "lead");
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, Some(early))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "chief_required", "a valid proof is not a grant");
    bus.operator_set_role(&name("Vega"), AgentRole::Lead)
        .await
        .unwrap();
    let orion = bind_key(&bus, "Orion", 2).await;
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "proof_required");
    // Orion cannot make Vega a lead, with its own key or a forged name.
    let by_orion = role_proof(&orion, "Vega", 9, "lead");
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, Some(by_orion))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_signature");
    // A proof for `member` does not make a lead.
    let wrong = role_proof(&vega, "Vega", 9, "member");
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, Some(wrong))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_signature");
    let ok = role_proof(&vega, "Vega", 9, "lead");
    assert_eq!(
        bus.set_role(&name("Vega"), AgentRole::Lead, Some(ok))
            .await
            .unwrap()
            .role,
        Some(AgentRole::Lead)
    );
    // The same counter again is stale.
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, Some(ok))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "stale_counter");
    let down = role_proof(&vega, "Vega", 10, "member");
    assert_eq!(
        bus.set_role(&name("Vega"), AgentRole::Member, Some(down))
            .await
            .unwrap()
            .role,
        None
    );
    let back = role_proof(&vega, "Vega", 11, "lead");
    let err = bus
        .set_role(&name("Vega"), AgentRole::Lead, Some(back))
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        "chief_required",
        "a demoted agent stays demoted"
    );
    let err = bus
        .set_role(&name("Nobody"), AgentRole::Lead, None)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "unregistered");
}

/// The role is stored with the agent: a clean restart brings it back, and a
/// registration saved without one (an older store) loads as a plain member.
#[tokio::test]
async fn test_the_role_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("role");
    let db = data.join("mentischat.db");
    {
        let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
        bus.register(&name("Vega")).await.unwrap();
        bind_key(&bus, "Vega", 1).await;
        bus.operator_set_role(&name("Vega"), AgentRole::Lead)
            .await
            .unwrap();
        bus.register(&name("Rigel")).await.unwrap();
        bind_key(&bus, "Rigel", 2).await;
        bus.operator_set_role(&name("Rigel"), AgentRole::Lead)
            .await
            .unwrap();
        bus.register(&name("Deneb")).await.unwrap();
        bus.register(&name("Altair")).await.unwrap();
        bind_key(&bus, "Altair", 3).await;
        bus.operator_set_role(&name("Altair"), "chief_of_staff".parse().unwrap())
            .await
            .unwrap();
        bus.close().await;
    }
    let bus = Bus::new(&data).unwrap().with_store(&db).unwrap();
    let listing = bus.list_agents().await.unwrap();
    let role_of = |n: &str| listing.agents.iter().find(|a| a.name == n).unwrap().role;
    assert_eq!(role_of("Vega"), Some(AgentRole::Lead));
    assert_eq!(role_of("Rigel"), Some(AgentRole::Lead));
    assert_eq!(role_of("Deneb"), None);
    assert_eq!(role_of("Altair").unwrap().to_string(), "chief_of_staff");
}

async fn dashboard() -> (tempfile::TempDir, Arc<Bus>, Router, String) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("dash");
    let bus = Arc::new(
        Bus::new(&data)
            .unwrap()
            .with_store(&data.join(mentischat::bus::STORE_FILE))
            .unwrap(),
    );
    let config = DashboardConfig {
        pin: Some("424242".into()),
        dir: Some(dir.path().join("dash")),
        operator: None,
        secure_cookies: false,
        ..Default::default()
    };
    let app = mentischat::build_router_with(bus.clone(), config)
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40000))));
    let login = http::Request::builder()
        .method("POST")
        .uri("/dashboard/login")
        .header("host", "127.0.0.1:9480")
        .header("origin", "http://127.0.0.1:9480")
        .header("content-type", "application/x-www-form-urlencoded")
        .body(axum::body::Body::from("pin=424242"))
        .unwrap();
    let resp = app.clone().oneshot(login).await.unwrap();
    let set = resp.headers()["set-cookie"].to_str().unwrap().to_string();
    (dir, bus, app, set.split(';').next().unwrap().to_string())
}

async fn post_role(app: &Router, cookie: Option<&str>, agent: &str, body: Value) -> (u16, Value) {
    let mut b = http::Request::builder()
        .method("POST")
        .uri(format!("/dashboard/api/agents/{agent}/role"))
        .header("host", "127.0.0.1:9480")
        .header("origin", "http://127.0.0.1:9480")
        .header("content-type", "application/json")
        .header("x-mentischat-dashboard", "1");
    if let Some(c) = cookie {
        b = b.header("cookie", c);
    }
    let resp = app
        .clone()
        .oneshot(b.body(axum::body::Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The dashboard's operator marks any agent as a lead and takes it away; the
/// overview and the World's event feed show it; a request without the
/// operator's session is refused, and a key-bound agent stays one the others
/// cannot change by signing.
#[tokio::test]
async fn test_the_operator_makes_and_unmakes_a_lead_from_the_dashboard() {
    let (_d, bus, app, cookie) = dashboard().await;
    common::register(&bus, &["Vega"]).await;
    bind_key(&bus, "Vega", 1).await;
    let (status, body) = post_role(&app, Some(&cookie), "Vega", json!({ "role": "lead" })).await;
    assert_eq!((status, &body["role"]), (200, &json!("lead")), "{body}");
    assert!(bus
        .live_view()
        .unwrap()
        .agents
        .iter()
        .any(|a| a.name == "Vega" && a.lead));
    let overview = bus.overview().await.unwrap();
    assert_eq!(overview.agents[0].role, Some(AgentRole::Lead));
    let (status, body) = post_role(&app, Some(&cookie), "Vega", json!({ "role": "Member" })).await;
    assert_eq!((status, &body["role"]), (200, &Value::Null), "{body}");
    assert!(!bus.live_view().unwrap().agents.iter().any(|a| a.lead));

    let (status, body) = post_role(&app, Some(&cookie), "Vega", json!({ "role": "boss" })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid_role"))
    );
    let (status, body) = post_role(&app, Some(&cookie), "Ghost", json!({ "role": "lead" })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (404, Some("unregistered"))
    );
    let (status, _) = post_role(&app, None, "Vega", json!({ "role": "lead" })).await;
    assert_eq!(status, 401, "no session, no change");
    assert!(!bus.live_view().unwrap().agents.iter().any(|a| a.lead));
}

/// The REST route behind `mentischat client role`: `PUT /agents/{agent}/role`
/// with a signature for a key-bound name.
#[tokio::test]
async fn test_put_role_route_takes_a_signed_request() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(&dir.path().join("rest")).unwrap());
    let app = mentischat::build_router(bus.clone())
        .layer(MockConnectInfo(SocketAddr::from(([127, 0, 0, 1], 40001))));
    bus.register(&name("Vega")).await.unwrap();
    let keys = bind_key(&bus, "Vega", 3).await;
    let put = |body: Value| {
        let req = http::Request::builder()
            .method("PUT")
            .uri("/agents/Vega/role")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap();
        let app = app.clone();
        async move {
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status().as_u16();
            let bytes = BodyExt::collect(resp.into_body()).await.unwrap().to_bytes();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    let (status, body) = put(json!({ "role": "lead" })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (401, Some("proof_required"))
    );
    let signature = keys.sign(&set_role_payload("Vega", 4, "lead")).to_hex();
    let (status, body) = put(json!({ "role": "lead", "counter": 4, "signature": signature })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (403, Some("chief_required")),
        "{body}"
    );
    bus.operator_set_role(&name("Vega"), AgentRole::Lead)
        .await
        .unwrap();
    let signature = keys.sign(&set_role_payload("Vega", 5, "lead")).to_hex();
    let (status, body) = put(json!({ "role": "lead", "counter": 5, "signature": signature })).await;
    assert_eq!((status, &body["role"]), (200, &json!("lead")), "{body}");
    let (status, body) = put(json!({ "role": "x", "counter": 5, "signature": signature })).await;
    assert_eq!(
        (status, body["error"].as_str()),
        (400, Some("invalid_role"))
    );
}

/// The client accepts an optional assignment target and requires a caller.
#[test]
fn test_the_client_role_command_parses() {
    use mentischat::client::cli::{parse, Command};
    let words = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let ok = parse(&words(&["role", "lead", "--agent", "Vega"])).unwrap();
    assert!(
        matches!(ok, Command::Role { ref agent, role: AgentRole::Lead, .. } if agent == "Vega")
    );
    let down = parse(&words(&["role", "Member", "--agent", "Vega"])).unwrap();
    assert!(matches!(
        down,
        Command::Role {
            role: AgentRole::Member,
            ..
        }
    ));
    assert!(parse(&words(&[
        "role", "lead", "--agent", "Vega", "--target", "Rigel"
    ]))
    .is_ok());
    assert!(parse(&words(&["role", "boss", "--agent", "Vega"])).is_err());
    assert!(parse(&words(&["role", "lead"])).is_err(), "needs --agent");
}

#[tokio::test]
async fn only_operator_appoints_chiefs() {
    let (_d, bus, app, cookie) = dashboard().await;
    bus.register(&name("Vega")).await.unwrap();
    let keys = bind_key(&bus, "Vega", 1).await;
    for word in ["chief_of_staff", "Chief-Of-Staff", "CHIEF OF STAFF"] {
        let params = json!({"agent":"Vega","role":word});
        assert_eq!(registration(&params).unwrap_err().code(), "operator_only");
        assert_eq!(
            mentischat::tools::set_role(&bus, &params)
                .await
                .unwrap_err()
                .code(),
            "operator_only"
        );
        let args = ["role", word, "--agent", "Vega"].map(String::from);
        assert!(mentischat::client::cli::parse(&args)
            .unwrap_err()
            .to_string()
            .contains("operator_only"));
        let (status, body) = post_role(&app, Some(&cookie), "Vega", params).await;
        assert_eq!(
            (status, body["role"].as_str()),
            (200, Some("chief_of_staff"))
        );
    }
    let chief = AgentRole::ChiefOfStaff;
    assert_eq!(
        bus.register_with(
            &name("New"),
            Registration {
                role: Some(chief),
                ..Default::default()
            }
        )
        .await
        .unwrap_err()
        .code(),
        "operator_only"
    );

    let proof = role_proof(&keys, "Vega", 7, "member");
    assert_eq!(
        bus.set_role(&name("Vega"), AgentRole::Member, Some(proof))
            .await
            .unwrap()
            .role,
        None
    );
}

#[tokio::test]
async fn dashboard_reports_every_role() {
    let (_d, bus, app, cookie) = dashboard().await;
    bus.register(&name("Vega")).await.unwrap();
    bind_key(&bus, "Vega", 1).await;
    for word in ["member", "chief_of_staff", "lead", "member"] {
        let (status, _) = post_role(&app, Some(&cookie), "Vega", json!({"role":word})).await;
        assert_eq!(status, 200);
        let response = app
            .clone()
            .oneshot(
                http::Request::get("/dashboard/api/overview")
                    .header("cookie", &cookie)
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body: Value =
            serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        let row = &body["agents"][0];
        assert_eq!(row["role"], word);
        assert_eq!(row["lead"], word == "lead");
    }
}

/// A failed role save is visible on every route, even though the live role changed.
#[tokio::test]
async fn role_save_warnings() {
    use mentischat::bus::{StoreFault, STORE_FILE};
    use mentischat::signed::{set_target_role_payload_for, Binding};

    let (dir, bus, app, cookie) = dashboard().await;
    common::register(&bus, &["Vega", "Rigel", "Orion"]).await;
    bind_key(&bus, "Orion", 2).await;
    let keys = bind_key(&bus, "Vega", 1).await;
    for agent in ["Vega", "Orion"] {
        bus.operator_set_role(&name(agent), AgentRole::ChiefOfStaff)
            .await
            .unwrap();
    }
    bus.inject_store_fault(Some(StoreFault::Write));
    let (status, demoted) = post_role(&app, Some(&cookie), "Orion", json!({"role":"member"})).await;
    assert_eq!(status, 200);
    assert_eq!(bus.whois(&name("Orion")).await.unwrap().role, None);
    let own = mentischat::tools::set_role(&bus, &json!({"agent":"Rigel","role":"member"}))
        .await
        .unwrap();
    let payload = set_target_role_payload_for(Binding::V1, "Vega", 3, "member", "Rigel");
    let target = mentischat::signed_api::set_role(
        &bus,
        "Vega",
        &json!({
            "role":"member","target":"Rigel","counter":3,"signature":keys.sign(&payload).to_hex()
        }),
    )
    .await
    .unwrap();
    let member = Registration {
        role: Some(AgentRole::Member),
        ..Registration::default()
    };
    let registered =
        serde_json::to_value(bus.register_with(&name("Deneb"), member).await.unwrap()).unwrap();
    bus.operator_set_role(&name("Vega"), AgentRole::Lead)
        .await
        .unwrap();
    let reclaimed = serde_json::to_value(
        bus.register_with(
            &name("Vega"),
            Registration {
                role: Some(AgentRole::Lead),
                ..proven_reclaim(&keys, "Vega", 4)
            },
        )
        .await
        .unwrap(),
    )
    .unwrap();
    for reply in [demoted, own, target, registered, reclaimed] {
        assert!(
            reply["warnings"][0]
                .as_str()
                .is_some_and(|w| w.starts_with("role_not_committed")),
            "{reply}"
        );
    }
    let data = dir.path().join("dash");
    let reopen = || {
        Bus::new(&data)
            .unwrap()
            .with_store(&data.join(STORE_FILE))
            .unwrap()
    };
    assert_eq!(
        reopen().whois(&name("Orion")).await.unwrap().role,
        Some(AgentRole::ChiefOfStaff)
    );
    bus.inject_store_fault(None);
    bus.reconcile_persistence();
    assert_eq!(reopen().whois(&name("Orion")).await.unwrap().role, None);
    let (_, saved) = post_role(&app, Some(&cookie), "Orion", json!({"role":"lead"})).await;
    assert!(saved.get("warnings").is_none());
}

#[test]
fn role_help_explains_who_can_grant_lead() {
    assert!(mentischat::client::cli::USAGE.contains("chief_required"));
    for (source, marker) in [
        (include_str!("../README.md"), "| `set_role` |"),
        (include_str!("../README.md"), "| `POST /agents` |"),
        (include_str!("../src/tools.rs"), "pub async fn set_role("),
        (
            include_str!("../src/client/session.rs"),
            "pub async fn set_role(",
        ),
        (
            include_str!("../src/client/cli.rs"),
            "role: crate::bus::AgentRole,",
        ),
    ] {
        let (before, after) = source.split_once(marker).unwrap();
        let help = if marker.starts_with('|') {
            after.lines().next().unwrap().to_string()
        } else {
            before
                .trim_end()
                .lines()
                .rev()
                .take_while(|l| l.trim_start().starts_with("///"))
                .collect::<String>()
        };
        for term in ["operator", "Chief", "chief_required"] {
            assert!(help.contains(term), "{marker} omits {term}");
        }
    }
}
