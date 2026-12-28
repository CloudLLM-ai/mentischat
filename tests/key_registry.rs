//! The key registry: a name bound to a public key stays reserved for that key
//! on disk, across restarts and idle expiry, while mail stays in memory. Only a
//! `reclaim` proven by the key takes the name back (bound again at once), and
//! only a deregister signed by the key releases it.

use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, SystemTime};

use mentischat::bus::{Bus, KeyProof, Registration, Retention, KEY_REGISTRY_FILE};
use mentischat::errors::{MailboxError, TakenReason};
use mentischat::names::AgentName;
use mentischat::signed::{
    deregister_payload, key_packages_payload, reclaim_payload, register_key_payload,
    rotate_key_payload, Keypair,
};

fn name(s: &str) -> AgentName {
    AgentName::parse(s).unwrap()
}

fn keys(byte: u8) -> Keypair {
    Keypair::from_seed([byte; 32])
}

/// A bus over `dir` with the registry the daemon uses attached.
fn bus(dir: &std::path::Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_key_registry(&dir.join(KEY_REGISTRY_FILE))
        .unwrap()
        .0
}

async fn bind(bus: &Bus, agent: &str, k: &Keypair) -> Result<(), MailboxError> {
    let sig = k.sign(&register_key_payload(agent, &k.public()));
    bus.register_key(&name(agent), k.public(), &sig)
        .await
        .map(|_| ())
}

async fn reclaim(bus: &Bus, agent: &str, k: &Keypair, counter: u64) -> Result<(), MailboxError> {
    let proof = KeyProof {
        counter,
        signature: k.sign(&reclaim_payload(agent, counter)),
    };
    let opts = Registration {
        reclaim: true,
        proof: Some(proof),
        ..Registration::default()
    };
    bus.register_with(&name(agent), opts).await.map(|_| ())
}

/// A restart (a new bus over the same directory) keeps the binding: the name
/// is refused with reason `bound` and the key, a reclaim signed by another
/// key fails, and one signed by the bound key succeeds and is bound at once.
#[tokio::test]
async fn binding_survives_a_restart_and_only_its_key_reclaims() {
    let dir = tempfile::tempdir().unwrap();
    let vega = keys(7);
    {
        let first = bus(dir.path());
        first.register(&name("Vega")).await.unwrap();
        bind(&first, "Vega", &vega).await.unwrap();
    } // dropped without close: as a crash would

    let file = dir.path().join(KEY_REGISTRY_FILE);
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let second = bus(dir.path());
    match second.register(&name("vega")).await.unwrap_err() {
        MailboxError::NameTaken {
            reason: TakenReason::Bound { public_key },
            suggestions,
            ..
        } => {
            assert_eq!(public_key, vega.public().to_hex());
            assert!(!suggestions.is_empty());
            assert!(!suggestions.iter().any(|s| s.eq_ignore_ascii_case("vega")));
        }
        other => panic!("expected name_taken bound, got {other:?}"),
    }
    assert!(matches!(
        reclaim(&second, "Vega", &keys(8), 1).await,
        Err(MailboxError::InvalidSignature)
    ));
    reclaim(&second, "Vega", &vega, 1).await.unwrap();
    let bound = second.agent_key(&name("Vega")).await.unwrap().unwrap();
    assert_eq!(bound.public_key, vega.public().to_hex());
    // The reclaimed registration is bound to its key: another one conflicts.
    assert!(matches!(
        bind(&second, "Vega", &keys(9)).await,
        Err(MailboxError::KeyConflict { .. })
    ));
}

/// Idle expiry and the end of the name hold free a keyless name, but not a
/// bound one.
#[tokio::test]
async fn idle_expiry_does_not_free_a_bound_name() {
    let dir = tempfile::tempdir().unwrap();
    let retention = Retention {
        read_ttl: Duration::from_secs(60),
        agent_ttl: Duration::from_secs(60),
        name_hold: Duration::from_secs(60),
    };
    let bus = Bus::with_retention(dir.path(), retention)
        .unwrap()
        .with_key_registry(&dir.path().join(KEY_REGISTRY_FILE))
        .unwrap()
        .0;
    bus.register(&name("Vega")).await.unwrap();
    bus.register(&name("Orion")).await.unwrap();
    bind(&bus, "Vega", &keys(7)).await.unwrap();

    let later = SystemTime::now() + Duration::from_secs(3600);
    bus.sweep_at(later).await.unwrap();
    let after_hold = later + Duration::from_secs(120);
    bus.sweep_at(after_hold).await.unwrap();

    // Orion had no key: free again once idle and past its hold.
    bus.register(&name("Orion")).await.unwrap();
    // Vega is still reserved for its key.
    assert!(matches!(
        bus.register(&name("Vega")).await,
        Err(MailboxError::NameTaken {
            reason: TakenReason::Bound { .. },
            ..
        })
    ));
}

/// A deregister signed by the key releases the binding for good: after a
/// restart the name is free for anyone.
#[tokio::test]
async fn a_signed_deregister_releases_the_name_durably() {
    let dir = tempfile::tempdir().unwrap();
    let vega = keys(7);
    {
        let bus = bus(dir.path());
        bus.register(&name("Vega")).await.unwrap();
        bind(&bus, "Vega", &vega).await.unwrap();
        let proof = KeyProof {
            counter: 5,
            signature: vega.sign(&deregister_payload("Vega", 5)),
        };
        bus.deregister_with(&name("Vega"), Some(proof))
            .await
            .unwrap();
    }
    let bus = bus(dir.path());
    bus.register(&name("Vega")).await.unwrap();
    bind(&bus, "Vega", &keys(9)).await.unwrap();
}

/// The counter a key signed for its name is recorded, so a proof at that
/// counter cannot be replayed after a restart.
#[tokio::test]
async fn a_used_counter_cannot_be_replayed_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let vega = keys(7);
    {
        let bus = bus(dir.path());
        bus.register(&name("Vega")).await.unwrap();
        bind(&bus, "Vega", &vega).await.unwrap();
        // Take the registered name back once, at counter 10.
        reclaim(&bus, "Vega", &vega, 10).await.unwrap();
    }
    let bus = bus(dir.path());
    assert!(matches!(
        reclaim(&bus, "Vega", &vega, 10).await,
        Err(MailboxError::StaleCounter { last: 10, .. })
    ));
    reclaim(&bus, "Vega", &vega, 11).await.unwrap();
}

/// A line whose proof does not verify is dropped on load, so editing the
/// file cannot bind a key nobody holds; the name stays free.
#[tokio::test]
async fn a_forged_binding_is_dropped_on_load() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let k = keys(7);
    let forged = format!(
        "{{\"bind\":{{\"agent\":\"Vega\",\"key\":\"{}\",\"proof\":\"{}\"}}}}\nnot json\n",
        k.public().to_hex(),
        k.sign(b"some other payload").to_hex()
    );
    std::fs::write(&file, forged).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let (bus, load) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!(load.bound, 0);
    assert_eq!(load.dropped, 2);
    bus.register(&name("Vega")).await.unwrap();
    // The file was compacted to what survived: nothing.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
}

/// Without a registry the library keeps everything in memory, as before: a
/// new bus over the same directory has forgotten the binding.
#[tokio::test]
async fn without_a_registry_bindings_stay_in_memory() {
    let dir = tempfile::tempdir().unwrap();
    {
        let bus = Bus::new(dir.path()).unwrap();
        bus.register(&name("Vega")).await.unwrap();
        bind(&bus, "Vega", &keys(7)).await.unwrap();
    }
    assert!(!dir.path().join(KEY_REGISTRY_FILE).exists());
    let bus = Bus::new(dir.path()).unwrap();
    bus.register(&name("Vega")).await.unwrap();
}

/// The reclaim proof a hand-written client signs to take back its bound name
/// after a restart, pinned for the seed `0x01..0x20`, name `alice` and counter
/// 7 (the same seed as `tests/interop_vectors.rs`), so client authors can check
/// their encoding: `mentischat/reclaim/v1\0`, an empty room (u32 0), the
/// lowercase name length-prefixed (u32 big-endian), the counter (u64
/// big-endian).
#[test]
fn reclaim_proof_vector_for_client_authors() {
    let mut seed = [0u8; 32];
    for (i, b) in seed.iter_mut().enumerate() {
        *b = i as u8 + 1;
    }
    let k = Keypair::from_seed(seed);
    let payload = reclaim_payload("alice", 7);
    assert_eq!(
        mentischat::signed::hex_encode(&payload),
        "6d656e746973636861742f7265636c61696d2f7631000000000000000005616c6963650000000000000007"
    );
    assert_eq!(
        k.sign(&payload).to_hex(),
        "c5c64aa7475ac23461747e0206eba212fb0f3d7ccff0133ec5cbd55e23e8dd56ba2e4cdd345856db29a04dd7f191d9434f7e6d98a40c96134fd7640e7dbb810a"
    );
}

/// A reclaim proven by the bound key refreshes the agent's details: a value
/// given replaces the stored one, an empty string clears it, and a counter
/// that is not above the key's last is refused as stale.
#[tokio::test]
async fn a_reclaim_updates_the_agents_details_and_refuses_a_stale_counter() {
    let dir = tempfile::tempdir().unwrap();
    let bus = bus(dir.path());
    let vega = keys(7);
    bus.register(&name("Vega")).await.unwrap();
    bind(&bus, "Vega", &vega).await.unwrap();

    let reclaim_with = |counter: u64, text: &str| {
        let text = text.to_string();
        let proof = KeyProof {
            counter,
            signature: vega.sign(&reclaim_payload("Vega", counter)),
        };
        Registration {
            reclaim: true,
            proof: Some(proof),
            provider: (!text.is_empty())
                .then(|| mentischat::names::Provider::parse("anthropic").unwrap()),
            description: Some(text.clone()),
            model_name: Some(text.clone()),
            model_version: Some(text.clone()),
            harness_name: Some(text.clone()),
            harness_version: Some(text),
            role: None,
        }
    };
    async fn row(bus: &Bus) -> mentischat::bus::RosterEntry {
        bus.list_agents().await.unwrap().agents.remove(0)
    }

    bus.register_with(&name("Vega"), reclaim_with(5, "first"))
        .await
        .unwrap();
    let entry = row(&bus).await;
    assert_eq!(entry.provider.as_deref(), Some("anthropic"));
    for value in [
        &entry.description,
        &entry.model_name,
        &entry.model_version,
        &entry.harness_name,
        &entry.harness_version,
    ] {
        assert_eq!(value.as_deref(), Some("first"));
    }

    bus.register_with(&name("Vega"), reclaim_with(6, ""))
        .await
        .unwrap();
    let entry = row(&bus).await;
    assert_eq!(entry.provider.as_deref(), Some("anthropic"), "kept");
    for value in [
        &entry.description,
        &entry.model_name,
        &entry.model_version,
        &entry.harness_name,
        &entry.harness_version,
    ] {
        assert_eq!(value, &None);
    }

    let stale = bus
        .register_with(&name("Vega"), reclaim_with(6, "again"))
        .await
        .unwrap_err();
    assert!(
        matches!(stale, MailboxError::StaleCounter { last: 6, .. }),
        "{stale:?}"
    );
}

/// Opening an unreadable registry file returns the I/O error instead of
/// treating it like a missing file and wiping it.
#[test]
fn unreadable_registry_file_fails_open() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    std::fs::write(&file, "not empty\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();

    let err = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .err()
        .expect("unreadable file must fail open");
    assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);

    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/// Deregistering a keyless name writes no release line to the registry, and
/// compacting omits `counter` when 0 while keeping non-zero counters across
/// repeated reopens.
#[tokio::test]
async fn keyless_deregister_and_compaction_preserve_exact_registry_lines() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);

    // Deregistering a keyless agent appends nothing.
    {
        let b = bus(dir.path());
        b.register(&name("Keyless")).await.unwrap();
        b.deregister(&name("Keyless")).await.unwrap();
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "");
    let (b, load) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!((load.bound, load.dropped), (0, 0));

    // A fresh bind (counter == 0) compacts to only a `bind` line, no `counter` line.
    let vega = keys(7);
    b.register(&name("Vega")).await.unwrap();
    bind(&b, "Vega", &vega).await.unwrap();
    // Re-binding the same key on a registry-backed bus is idempotent.
    bind(&b, "Vega", &vega).await.unwrap();
    drop(b);

    let (b, load) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!((load.bound, load.dropped), (1, 0));
    let compacted = std::fs::read_to_string(&file).unwrap();
    assert!(!compacted.contains("\"counter\""), "{compacted}");

    // Raising the counter to 10 survives TWO compactions in a row.
    reclaim(&b, "Vega", &vega, 10).await.unwrap();
    drop(b);
    let (_b1, load1) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!((load1.bound, load1.dropped), (1, 0));
    let compacted = std::fs::read_to_string(&file).unwrap();
    assert!(compacted.contains("\"counter\":10"), "{compacted}");

    let (b2, load2) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!((load2.bound, load2.dropped), (1, 0));
    assert!(matches!(
        reclaim(&b2, "Vega", &vega, 10).await,
        Err(MailboxError::StaleCounter { last: 10, .. })
    ));
}

/// When the registry already binds a name (or holds a newer key or higher
/// counter than the restored registration), bind, rotate and counter updates
/// respect the registry's state.
#[tokio::test]
async fn registry_guards_against_stale_snapshot_bind_rotate_and_counter() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let key1 = keys(11);
    let key2 = keys(22);
    let key3 = keys(33);

    // 1. Registry binds Vega to key1 at counter 5; snapshot has Vega unbound.
    {
        let b = bus(dir.path());
        b.register(&name("Vega")).await.unwrap();
        bind(&b, "Vega", &key1).await.unwrap();
        reclaim(&b, "Vega", &key1, 5).await.unwrap();
    }
    let unbound_snap = {
        let tmp = tempfile::tempdir().unwrap();
        let b = Bus::new(tmp.path()).unwrap();
        b.register(&name("Vega")).await.unwrap();
        b.snapshot_bytes()
    };
    let (b, _) = Bus::from_snapshot_bytes(&unbound_snap)
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    // Binding a different key on the unbound registration conflicts with the registry.
    assert!(matches!(
        bind(&b, "Vega", &key2).await,
        Err(MailboxError::KeyConflict { .. })
    ));

    // 2. Snapshot has Vega bound to key1 at key_counter 0, while registry has counter 5.
    let bound_snap = {
        let tmp = tempfile::tempdir().unwrap();
        let b = Bus::new(tmp.path()).unwrap();
        b.register(&name("Vega")).await.unwrap();
        bind(&b, "Vega", &key1).await.unwrap();
        b.snapshot_bytes()
    };
    let (b, _) = Bus::from_snapshot_bytes(&bound_snap)
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    // Rotating at counter 5 (equal to registry's 5, > snapshot's 0) must fail KeyConflict.
    let rot_sig = key1.sign(&rotate_key_payload("Vega", 5, &key2.public()));
    let rot_proof = key2.sign(&register_key_payload("Vega", &key2.public()));
    assert!(matches!(
        b.rotate_key(&name("Vega"), key2.public(), 5, &rot_sig, &rot_proof)
            .await,
        Err(MailboxError::KeyConflict { .. })
    ));
    // Publishing KeyPackages at counter 5 (== registry's 5) does not append a duplicate counter line.
    let before_len = std::fs::metadata(&file).unwrap().len();
    let pkgs = vec![vec![1u8, 2, 3]];
    let pkg_sig = key1.sign(&key_packages_payload("Vega", 5, &pkgs, None));
    b.publish_key_packages(&name("Vega"), 5, pkgs, None, &pkg_sig)
        .await
        .unwrap();
    assert_eq!(std::fs::metadata(&file).unwrap().len(), before_len);

    // 3. Registry has already rotated Vega to key2 (counter 6), while snapshot still has key1 (counter 0).
    let rot_sig6 = key1.sign(&rotate_key_payload("Vega", 6, &key2.public()));
    let rot_proof6 = key2.sign(&register_key_payload("Vega", &key2.public()));
    b.rotate_key(&name("Vega"), key2.public(), 6, &rot_sig6, &rot_proof6)
        .await
        .unwrap();
    drop(b);

    let (b, _) = Bus::from_snapshot_bytes(&bound_snap)
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    // The stale snapshot's key1 is gone: the registry is the source of truth,
    // so the roster took its key2 before anything was served, and a rotation
    // signed by key1 (counter 10 > the registry's 6) has no authority.
    let stale_rot = key1.sign(&rotate_key_payload("Vega", 10, &key3.public()));
    let proof3 = key3.sign(&register_key_payload("Vega", &key3.public()));
    let err = b
        .rotate_key(&name("Vega"), key3.public(), 10, &stale_rot, &proof3)
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            MailboxError::KeyConflict { .. } | MailboxError::InvalidSignature
        ),
        "{err:?}"
    );
    assert_eq!(
        b.agent_key(&name("Vega"))
            .await
            .unwrap()
            .unwrap()
            .public_key,
        key2.public().to_hex(),
        "the roster holds the registry's key"
    );
}

/// Replaying a duplicate `bind` for the same key keeps its counter, and a
/// `rotate` record whose counter is not strictly greater than the binding's
/// counter is dropped on load.
#[tokio::test]
async fn replay_keeps_counter_on_duplicate_bind_and_drops_non_increasing_rotate() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let key1 = keys(15);
    let key2 = keys(25);
    let bind_line = serde_json::json!({
        "bind": {
            "agent": "Vega",
            "key": key1.public().to_hex(),
            "proof": key1.sign(&register_key_payload("Vega", &key1.public())).to_hex(),
        }
    });
    let counter_line = serde_json::json!({
        "counter": { "agent": "vega", "counter": 5 }
    });
    let rotate_equal = serde_json::json!({
        "rotate": {
            "agent": "Vega",
            "old_key": key1.public().to_hex(),
            "new_key": key2.public().to_hex(),
            "counter": 5,
            "signature": key1.sign(&rotate_key_payload("Vega", 5, &key2.public())).to_hex(),
            "proof": key2.sign(&register_key_payload("Vega", &key2.public())).to_hex(),
        }
    });
    let text = format!("{bind_line}\n{counter_line}\n{bind_line}\n{rotate_equal}\n");
    std::fs::write(&file, text).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();

    let (b, load) = Bus::new(dir.path())
        .unwrap()
        .with_key_registry(&file)
        .unwrap();
    assert_eq!(load.bound, 1);
    assert_eq!(load.dropped, 1, "rotate with equal counter must be dropped");
    // Counter 5 was preserved across the duplicate bind, and key1 still owns Vega.
    assert!(matches!(
        reclaim(&b, "Vega", &key1, 5).await,
        Err(MailboxError::StaleCounter { last: 5, .. })
    ));
    assert!(matches!(
        reclaim(&b, "Vega", &key2, 6).await,
        Err(MailboxError::InvalidSignature)
    ));
    reclaim(&b, "Vega", &key1, 6).await.unwrap();
}

/// A compaction that fails must not leave a registry that silently drops
/// appends: while durability is unavailable a bind and a rotation are
/// refused `storage_unavailable` (nothing changes in memory), and once the
/// obstacle is gone the next bind heals it, a rotation works, and a restart
/// keeps both.
#[tokio::test]
async fn a_failed_compaction_refuses_changes_until_it_heals() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(KEY_REGISTRY_FILE);
    let (b, _) = Bus::new(dir.path())
        .unwrap()
        .with_staged_key_registry(&file)
        .unwrap();
    let vega = keys(7);
    for who in ["vega", "orion"] {
        b.register(&name(who)).await.unwrap();
    }
    bind(&b, "vega", &vega).await.unwrap();
    // The directory stops taking files: the commit's compaction fails.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o500)).unwrap();
    let _ = b.commit_startup();
    let orion = keys(8);
    let err = bind(&b, "orion", &orion).await.unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    let next = keys(9);
    let counter = 5;
    let sig = vega.sign(&rotate_key_payload("vega", counter, &next.public()));
    let proof = next.sign(&register_key_payload("vega", &next.public()));
    let err = b
        .rotate_key(&name("vega"), next.public(), counter, &sig, &proof)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "storage_unavailable");
    assert_eq!(
        b.agent_key(&name("vega"))
            .await
            .unwrap()
            .unwrap()
            .public_key,
        vega.public().to_hex(),
        "the refused rotation changed nothing"
    );
    // Space comes back: the next change heals the registry.
    std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    bind(&b, "orion", &orion).await.unwrap();
    b.rotate_key(&name("vega"), next.public(), counter, &sig, &proof)
        .await
        .unwrap();
    drop(b);
    let back = bus(dir.path());
    // Both names stay reserved for the keys the registry recorded: the old
    // key cannot take the rotated name back, the new one can.
    assert!(reclaim(&back, "vega", &vega, 100).await.is_err());
    reclaim(&back, "vega", &next, 100).await.unwrap();
    reclaim(&back, "orion", &orion, 100).await.unwrap();
}
