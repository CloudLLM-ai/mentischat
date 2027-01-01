//! Signed assignments and operator-only appointments.

mod common;

use common::{bind_key, name, proven_reclaim};
use mentischat::bus::AgentRole;
use mentischat::signed::{set_target_role_payload_for, Binding};
use serde_json::{json, Value};

#[tokio::test]
async fn reclaim_cannot_appoint_a_chief_and_omitting_role_preserves_it() {
    let (_d, bus) = common::fresh_bus("reclaim_role");
    let agent = name("Vega");
    bus.register(&agent).await.unwrap();
    let keys = bind_key(&bus, "Vega", 1).await;
    let mut opts = proven_reclaim(&keys, "Vega", 1);
    opts.role = Some(AgentRole::ChiefOfStaff);
    assert_eq!(
        bus.register_with(&agent, opts).await.unwrap_err().code(),
        "operator_only"
    );
    assert_eq!(bus.whois(&agent).await.unwrap().role, None);
    bus.operator_set_role(&agent, AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let out = bus
        .register_with(&agent, proven_reclaim(&keys, "Vega", 2))
        .await
        .unwrap();
    assert_eq!(out.role, Some(AgentRole::ChiefOfStaff));
}

#[tokio::test]
async fn signed_role_requires_current_chief_and_protects_peers() {
    use mentischat::signed_api::set_role;
    let (_d, bus) = common::fresh_bus("chief");
    common::register(&bus, &["Vega", "Rigel", "Orion", "Conductor"]).await;
    let keys = bind_key(&bus, "Vega", 1).await;
    bus.set_operator(
        &name("Conductor"),
        bind_key(&bus, "Conductor", 2).await.public(),
    )
    .unwrap();
    bind_key(&bus, "Orion", 3).await;
    bind_key(&bus, "Rigel", 4).await;
    let chief = AgentRole::ChiefOfStaff;
    bus.operator_set_role(&name("Orion"), chief).await.unwrap();
    let request = |target: &str, role: &str, counter: u64| {
        let payload = set_target_role_payload_for(Binding::V1, "Vega", counter, role, target);
        json!({"role":role,"target":target,"counter":counter,"signature":keys.sign(&payload).to_hex()})
    };
    let apply = |p: Value| {
        let b = &bus;
        async move { set_role(b, "Vega", &p).await.map_err(|e| e.code()) }
    };
    for role in [AgentRole::Member, AgentRole::Lead] {
        bus.operator_set_role(&name("Vega"), role).await.unwrap();
        assert_eq!(
            apply(request("Rigel", "lead", 3)).await,
            Err("chief_required")
        );
    }
    bus.operator_set_role(&name("Vega"), chief).await.unwrap();
    assert_eq!(
        apply(json!({"target":"Rigel","role":"lead"})).await,
        Err("proof_required")
    );
    assert_eq!(
        set_role(&bus, "Orion", &json!({"target":"Rigel","role":"lead"}))
            .await
            .unwrap_err()
            .code(),
        "proof_required"
    );
    for target in ["Orion", "conductor"] {
        assert_eq!(
            apply(request(target, "member", 4)).await,
            Err("role_protected")
        );
    }
    assert_eq!(
        apply(request("Rigel", "chief_of_staff", 5)).await,
        Err("operator_only")
    );
    assert_eq!(
        apply(request("Unknown", "lead", 6)).await,
        Err("unregistered")
    );
    let mut changed = request("Orion", "lead", 6);
    changed["target"] = json!("Rigel");
    assert_eq!(apply(changed).await, Err("invalid_signature"));
    for (counter, word) in [(7, "lead"), (8, "member")] {
        let result = apply(request("riGEL", word, counter)).await.unwrap();
        assert_eq!(result["agent"], "Rigel");
        assert_eq!(
            bus.live_view()
                .unwrap()
                .agents
                .iter()
                .find(|a| a.name == "Rigel")
                .unwrap()
                .lead,
            word == "lead"
        );
        assert_eq!(
            apply(request("Rigel", word, counter)).await,
            Err("stale_counter")
        );
    }
    let pending = request("Rigel", "lead", 9);
    bus.operator_set_role(&name("Vega"), AgentRole::Member)
        .await
        .unwrap();
    assert_eq!(apply(pending).await, Err("chief_required"));
}

#[tokio::test]
async fn operator_role_is_protected_on_reclaim() {
    let (_d, bus) = common::fresh_bus("protected");
    let agent = name("Boss");
    bus.register(&agent).await.unwrap();
    let keys = bind_key(&bus, "Boss", 1).await;
    bus.set_operator(&agent, keys.public()).unwrap();
    let mut opts = proven_reclaim(&keys, "Boss", 1);
    opts.role = Some(AgentRole::Lead);
    assert_eq!(
        bus.register_with(&agent, opts).await.unwrap_err().code(),
        "role_protected"
    );
}

#[tokio::test]
async fn chief_reclaim_cannot_step_down() {
    let (_d, bus) = common::fresh_bus("chief_reclaim");
    let agent = name("Vega");
    bus.register(&agent).await.unwrap();
    let keys = bind_key(&bus, "Vega", 1).await;
    bus.operator_set_role(&agent, AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    for role in [AgentRole::Member, AgentRole::Lead] {
        let mut opts = proven_reclaim(&keys, "Vega", 1);
        opts.role = Some(role);
        assert_eq!(
            bus.register_with(&agent, opts).await.unwrap_err().code(),
            "role_protected"
        );
    }
    assert_eq!(
        bus.whois(&agent).await.unwrap().role,
        Some(AgentRole::ChiefOfStaff)
    );
}

#[tokio::test]
async fn keyless_appointments_are_refused() {
    let (_d, bus) = common::fresh_bus("keyless_role");
    common::register(&bus, &["Chief", "Vega"]).await;
    let keys = bind_key(&bus, "Chief", 1).await;
    bus.operator_set_role(&name("Chief"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let payload = set_target_role_payload_for(Binding::V1, "Chief", 1, "lead", "Vega");
    let proof = mentischat::bus::KeyProof {
        counter: 1,
        signature: keys.sign(&payload),
    };
    let (chief, vega) = (name("Chief"), name("Vega"));
    let assign = || bus.set_role_for(&chief, Some(&vega), AgentRole::Lead, Some(proof));
    assert_eq!(assign().await.unwrap_err().code(), "key_required");
    for role in [AgentRole::Lead, AgentRole::ChiefOfStaff] {
        assert_eq!(
            bus.operator_set_role(&name("Vega"), role)
                .await
                .unwrap_err()
                .code(),
            "key_required"
        );
    }
    bind_key(&bus, "Vega", 2).await;
    assert_eq!(bus.whois(&name("Vega")).await.unwrap().role, None);
    assign().await.unwrap();
}
