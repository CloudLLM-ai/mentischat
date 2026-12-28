//! The invite token: issue, text form, and the checks a redemption makes.

use mentischat::invite::{Invite, InviteError, SignedInvite, TOKEN_PREFIX};
use mentischat::signed::Keypair;

fn admin() -> Keypair {
    Keypair::from_seed([1; 32])
}

fn invite(audience: Option<&Keypair>, expires_ms: Option<u64>) -> SignedInvite {
    Invite {
        room: "Release-1".into(),
        issuer: "Alpha".into(),
        issuer_key: admin().public(),
        id: [9; 16],
        audience: audience.map(Keypair::public),
        expires_ms,
        home: None,
    }
    .sign(&admin())
}

#[test]
fn a_token_round_trips_through_its_text_form() {
    let guest = Keypair::from_seed([2; 32]);
    for token in [
        invite(None, None),
        invite(Some(&guest), None),
        invite(None, Some(1_700_000_000_000)),
        invite(Some(&guest), Some(1)),
    ] {
        let text = token.to_token();
        assert!(text.starts_with(TOKEN_PREFIX));
        assert!(text.is_ascii() && !text.contains(['+', '/', '=', ' ']));
        assert_eq!(text.parse::<SignedInvite>().unwrap(), token);
        assert_eq!(
            format!(" {token}\n").parse::<SignedInvite>().unwrap(),
            token
        );
    }
}

#[test]
fn the_signature_covers_every_claim() {
    let token = invite(None, Some(5_000));
    token.verify().unwrap();
    let mut bytes = token.to_bytes();
    // Flip one bit in each byte before the signature in turn: every one must
    // either stop parsing or stop verifying.
    for i in 0..bytes.len() - 64 {
        bytes[i] ^= 1;
        let ok = SignedInvite::from_bytes(&bytes).is_ok_and(|t| t.verify().is_ok());
        assert!(!ok, "byte {i} is not covered");
        bytes[i] ^= 1;
    }
}

#[test]
fn names_fold_so_case_never_matters() {
    let a = invite(None, None);
    let mut b = a.clone();
    b.invite.room = "RELEASE-1".into();
    b.invite.issuer = "alpha".into();
    b.verify().unwrap();
}

#[test]
fn check_applies_expiry_and_audience() {
    let guest = Keypair::from_seed([2; 32]);
    let other = Keypair::from_seed([3; 32]);
    let bearer = invite(None, None);
    bearer.check(u64::MAX, &other.public()).unwrap();

    let timed = invite(None, Some(1_000));
    timed.check(999, &guest.public()).unwrap();
    assert_eq!(
        timed.check(1_000, &guest.public()),
        Err(InviteError::Expired)
    );

    let bound = invite(Some(&guest), None);
    bound.check(0, &guest.public()).unwrap();
    assert_eq!(bound.check(0, &other.public()), Err(InviteError::WrongKey));

    let mut forged = bearer;
    forged.invite.expires_ms = Some(u64::MAX);
    assert_eq!(
        forged.check(0, &guest.public()),
        Err(InviteError::BadSignature)
    );
}

#[test]
fn malformed_text_is_refused() {
    let good = invite(None, None).to_token();
    let long = format!("{good}A");
    let truncated = &good[..good.len() - 4];
    for bad in [
        "",
        "mci1.",
        "mci2.AAAA",
        "AAAA",
        "mci1.!!!!",
        "mci1.A",
        long.as_str(),
        truncated,
    ] {
        assert_eq!(
            bad.parse::<SignedInvite>(),
            Err(InviteError::Malformed),
            "{bad}"
        );
    }
}

#[test]
fn ids_are_random() {
    let a = mentischat::invite::random_id().unwrap();
    let b = mentischat::invite::random_id().unwrap();
    assert_ne!(a, b);
}

#[test]
fn error_messages_and_name_length_bounds_match_contract() {
    assert_eq!(
        InviteError::Malformed.to_string(),
        "not a well-formed invite"
    );
    assert_eq!(
        InviteError::BadSignature.to_string(),
        "the invite's signature does not verify"
    );
    assert_eq!(InviteError::Expired.to_string(), "the invite has expired");
    assert_eq!(
        InviteError::WrongKey.to_string(),
        "the invite is for another key"
    );

    let make = |room_len: usize| {
        Invite {
            room: "a".repeat(room_len),
            issuer: "Alpha".into(),
            issuer_key: admin().public(),
            id: [9; 16],
            audience: None,
            expires_ms: None,
            home: None,
        }
        .sign(&admin())
    };

    // Exact 63-byte name round-trips.
    let max_tok = make(63);
    assert_eq!(SignedInvite::from_bytes(&max_tok.to_bytes()), Ok(max_tok));
    // 0-byte and 64-byte names are refused as malformed.
    assert_eq!(
        SignedInvite::from_bytes(&make(0).to_bytes()),
        Err(InviteError::Malformed)
    );
    assert_eq!(
        SignedInvite::from_bytes(&make(64).to_bytes()),
        Err(InviteError::Malformed)
    );
}
