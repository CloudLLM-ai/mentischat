//! v2 signed payloads bind every signature to the destination home (server) identity.

use mentischat::signed::{
    deregister_payload_for, direct_payload_for, domain_tag, domain_tag_for,
    key_packages_payload_for, reclaim_payload_for, register_key_payload_for,
    rotate_key_payload_for, send_payload_for, set_role_payload_for, set_target_role_payload_for,
    verify_bound, Binding, BindingError, Envelope, HomeId, Keypair, OpKind, SignedOp,
};

fn home(byte: u8) -> HomeId {
    HomeId::from_bytes([byte; 32])
}

/// Every builder's v2 form is the v2 tag, the 32 home bytes, then exactly the v1 bytes after the v1 tag.
#[test]
fn test_v2_payload_is_tag_home_then_v1_fields() {
    let key = Keypair::from_seed([1; 32]).public();
    let h = home(9);
    let pkgs = vec![vec![1u8, 2, 3]];
    let pairs: Vec<(OpKind, Vec<u8>, Vec<u8>)> = vec![
        (
            OpKind::Send,
            send_payload_for(Binding::V1, "r", "a", 3, "hi"),
            send_payload_for(Binding::V2(h), "r", "a", 3, "hi"),
        ),
        (
            OpKind::Direct,
            direct_payload_for(Binding::V1, "a", "b", 3, "hi"),
            direct_payload_for(Binding::V2(h), "a", "b", 3, "hi"),
        ),
        (
            OpKind::RegisterKey,
            register_key_payload_for(Binding::V1, "a", &key),
            register_key_payload_for(Binding::V2(h), "a", &key),
        ),
        (
            OpKind::Reclaim,
            reclaim_payload_for(Binding::V1, "a", 4),
            reclaim_payload_for(Binding::V2(h), "a", 4),
        ),
        (
            OpKind::Deregister,
            deregister_payload_for(Binding::V1, "a", 4),
            deregister_payload_for(Binding::V2(h), "a", 4),
        ),
        (
            OpKind::SetRole,
            set_role_payload_for(Binding::V1, "a", 4, "lead"),
            set_role_payload_for(Binding::V2(h), "a", 4, "lead"),
        ),
        (
            OpKind::SetRole,
            set_target_role_payload_for(Binding::V1, "a", 4, "lead", "B"),
            set_target_role_payload_for(Binding::V2(h), "a", 4, "lead", "b"),
        ),
        (
            OpKind::RotateKey,
            rotate_key_payload_for(Binding::V1, "a", 4, &key),
            rotate_key_payload_for(Binding::V2(h), "a", 4, &key),
        ),
        (
            OpKind::PublishKeyPackages,
            key_packages_payload_for(Binding::V1, "a", 4, &pkgs, None),
            key_packages_payload_for(Binding::V2(h), "a", 4, &pkgs, None),
        ),
        (
            OpKind::Join,
            SignedOp::Join.payload_for(Binding::V1, "r", "a", 5),
            SignedOp::Join.payload_for(Binding::V2(h), "r", "a", 5),
        ),
    ];
    for (kind, v1, v2) in pairs {
        let t1 = domain_tag(kind).len();
        assert_eq!(
            v2[..t1].to_vec(),
            domain_tag_for(Binding::V2(h), kind).into_bytes()
        );
        assert_eq!(&v2[t1..t1 + 32], h.as_bytes(), "{kind:?}");
        assert_eq!(&v2[t1 + 32..], &v1[t1..], "{kind:?}");
    }
}

/// A signature made for one home never verifies as v2 for another, and v1 is
/// refused when the caller disallows it.
#[test]
fn test_verify_bound_rejects_other_home_and_gates_v1() {
    let keys = Keypair::from_seed([2; 32]);
    let key = keys.public();
    let build = |b| send_payload_for(b, "den", "vega", 1, "hello");
    let for_a = keys.sign(&build(Binding::V2(home(1))));
    assert_eq!(
        verify_bound(&key, &for_a, Some(home(1)), false, build),
        Ok(Binding::V2(home(1)))
    );
    assert_eq!(
        verify_bound(&key, &for_a, Some(home(2)), true, build),
        Err(BindingError::Bad)
    );
    assert_eq!(
        verify_bound(&key, &for_a, None, true, build),
        Err(BindingError::Bad)
    );
    let v1 = keys.sign(&build(Binding::V1));
    assert_eq!(
        verify_bound(&key, &v1, Some(home(2)), false, build),
        Err(BindingError::V1Refused)
    );
    assert_eq!(
        verify_bound(&key, &v1, Some(home(2)), true, build),
        Ok(Binding::V1)
    );
}

/// A stored v2 envelope reads as authentic only for the home that stored it.
#[test]
fn test_envelope_verify_in_matches_home() {
    let keys = Keypair::from_seed([3; 32]);
    let sig = keys.sign(&send_payload_for(Binding::V2(home(7)), "r", "a", 9, "hi"));
    let text = Envelope::encode(9, &keys.public(), &sig, "hi");
    let env = Envelope::parse(&text).expect("envelope parses");
    assert_eq!(
        env.verify_in(Some(home(7)), "r", "a"),
        Ok(Binding::V2(home(7)))
    );
    assert!(env.verify_in(Some(home(8)), "r", "a").is_err());
    assert!(env.verify("r", "a").is_err());
}

/// Home ids round-trip through hex and reject malformed text.
#[test]
fn test_home_id_hex_roundtrip_and_rejects_bad_input() {
    let h = home(0xab);
    assert_eq!(h.to_hex().parse::<HomeId>(), Ok(h));
    assert_eq!(h.to_hex().to_uppercase().parse::<HomeId>(), Ok(h));
    assert!("".parse::<HomeId>().is_err());
    assert!("zz".repeat(32).parse::<HomeId>().is_err());
    assert!("ab".repeat(31).parse::<HomeId>().is_err());
}
