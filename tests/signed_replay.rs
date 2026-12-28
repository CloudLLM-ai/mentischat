//! The replay rules a signed room's journal must satisfy to be restored,
//! driven through `verify_signed_record` with hand-signed journals: one
//! accepted shape, then one rejection per rule, each with its reason. A
//! tampered snapshot must lose the room for exactly the reason the rule names.

use mentischat::bus::{verify_signed_record, MAX_BODY_BYTES, MAX_ROOM_MEMBERS};
use mentischat::signed::{hex_encode, rotate_key_payload, Keypair, SignedOp};
use serde_json::{json, Value};

const ROOM: &str = "den";

struct Actor {
    name: &'static str,
    keys: Keypair,
}

fn actor(name: &'static str, seed: u8) -> Actor {
    Actor {
        name,
        keys: Keypair::from_seed([seed; 32]),
    }
}

impl Actor {
    /// `op` signed by this actor at `counter`, as a journal record.
    fn rec(&self, counter: u64, op: &SignedOp) -> Value {
        let signature = self.keys.sign(&op.payload(ROOM, self.name, counter));
        let mut record = json!({
            "agent": self.name,
            "key": self.keys.public().to_hex(),
            "counter": counter,
            "signature": signature.to_hex(),
            "kind": op.kind().as_str(),
        });
        match op {
            SignedOp::Create {
                description,
                public,
            } => {
                record["description"] = json!(description);
                if *public {
                    record["public"] = json!(true);
                }
            }
            SignedOp::Invite {
                invitee,
                invitee_key,
            } => {
                record["invitee"] = json!(invitee);
                record["invitee_key"] = json!(invitee_key.to_hex());
            }
            SignedOp::CreateSecure { description } => {
                record["description"] = json!(description);
                record["secure"] = json!(true);
            }
            SignedOp::Join
            | SignedOp::Leave
            | SignedOp::Adopt
            | SignedOp::Pause
            | SignedOp::Resume
            | SignedOp::DeleteRoom => {}
            SignedOp::Remove { target }
            | SignedOp::Promote { target }
            | SignedOp::Demote { target }
            | SignedOp::Unban { target } => record["target"] = json!(target),
            SignedOp::Ban { target, target_key } => {
                record["target"] = json!(target);
                if let Some(key) = target_key {
                    record["target_key"] = json!(key.to_hex());
                }
            }
            SignedOp::Welcome { target, welcome } => {
                record["target"] = json!(target);
                record["welcome"] = json!(hex_encode(welcome));
            }
            SignedOp::Send { body } => record["body"] = json!(body),
            SignedOp::Redeem { token } => record["token"] = json!(token.to_token()),
            SignedOp::RevokeInvite { id } => record["invite_id"] = json!(hex_encode(id)),
        }
        record
    }

    fn invite(&self, who: &Actor) -> SignedOp {
        SignedOp::Invite {
            invitee: who.name.into(),
            invitee_key: who.keys.public(),
        }
    }
}

fn create(description: &str) -> SignedOp {
    SignedOp::Create {
        description: description.into(),
        public: false,
    }
}

fn verify(journal: Vec<Value>) -> Result<mentischat::bus::RecordSummary, &'static str> {
    let body = json!({ "journal": journal });
    verify_signed_record(ROOM, body.to_string().as_bytes())
}

fn rejected(journal: Vec<Value>) -> &'static str {
    verify(journal).expect_err("the journal must be rejected")
}

/// A create, an invitation, a join and a Commit replay to the room they
/// describe: members, owner, epoch and the records counted.
#[test]
fn test_a_valid_journal_replays_to_its_room() {
    let (alice, bob) = (actor("alice", 1), actor("bob", 2));
    let commit = SignedOp::Send {
        body: "mls/1 commit 0 abcd".into(),
    };
    let summary = verify(vec![
        alice.rec(1, &create("the den")),
        alice.rec(2, &alice.invite(&bob)),
        bob.rec(1, &SignedOp::Join),
        alice.rec(3, &commit),
    ])
    .expect("replays");
    assert_eq!(summary.members, ["alice", "bob"]);
    assert_eq!(summary.admins, ["alice"]);
    assert_eq!(summary.epoch, 1);
    assert!(summary.invited.is_empty());
    assert_eq!(summary.records, 4);

    let pending = verify(vec![
        alice.rec(1, &create("")),
        alice.rec(2, &alice.invite(&bob)),
    ])
    .expect("replays");
    assert_eq!(pending.invited, ["bob"]);
}

/// The last admin leaving makes the member seated longest the admin.
#[test]
fn test_last_admin_leaving_hands_the_room_to_the_longest_seated() {
    let (alice, bob) = (actor("alice", 1), actor("bob", 2));
    let summary = verify(vec![
        alice.rec(1, &create("")),
        alice.rec(2, &alice.invite(&bob)),
        bob.rec(1, &SignedOp::Join),
        alice.rec(3, &SignedOp::Leave),
    ])
    .expect("replays");
    assert_eq!(summary.members, ["bob"]);
    assert_eq!(summary.admins, ["bob"]);
}

/// The owner can remove a member and a member's Welcome is kept; both replay.
#[test]
fn test_remove_and_welcome_replay() {
    let (alice, bob) = (actor("alice", 1), actor("bob", 2));
    let welcome = SignedOp::Welcome {
        target: "bob".into(),
        welcome: vec![1, 2, 3],
    };
    let summary = verify(vec![
        alice.rec(1, &create("")),
        alice.rec(2, &alice.invite(&bob)),
        alice.rec(3, &welcome),
        bob.rec(1, &SignedOp::Join),
        alice.rec(
            4,
            &SignedOp::Remove {
                target: "bob".into(),
            },
        ),
    ])
    .expect("replays");
    assert_eq!(summary.members, ["alice"]);
}

/// Each way a journal can contradict the rules of the live daemon has its own
/// rejection reason.
#[test]
fn test_every_replay_rule_rejects_with_its_reason() {
    let (alice, bob, carol) = (actor("alice", 1), actor("bob", 2), actor("carol", 3));
    let first = || alice.rec(1, &create(""));
    let with_bob = || {
        vec![
            first(),
            alice.rec(2, &alice.invite(&bob)),
            bob.rec(1, &SignedOp::Join),
        ]
    };
    let extend = |mut base: Vec<Value>, more: Value| {
        base.push(more);
        base
    };

    assert_eq!(rejected(vec![]), "room has no members");
    assert_eq!(
        rejected(vec![alice.rec(1, &SignedOp::Join)]),
        "first record is not create"
    );
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &create(""))]),
        "create is not first"
    );
    assert_eq!(
        rejected(vec![first(), alice.rec(1, &alice.invite(&bob))]),
        "counter does not increase"
    );
    assert_eq!(
        rejected(vec![first(), carol.rec(1, &carol.invite(&bob))]),
        "invite by a non-admin or of a member"
    );
    assert_eq!(
        rejected(extend(with_bob(), alice.rec(3, &alice.invite(&bob)))),
        "invite by a non-admin or of a member"
    );
    assert_eq!(
        rejected(vec![first(), carol.rec(1, &SignedOp::Join)]),
        "join without a matching invitation"
    );
    assert_eq!(
        rejected(vec![first(), bob.rec(1, &SignedOp::Leave)]),
        "leave by a non-member"
    );
    let remove_alice = SignedOp::Remove {
        target: "alice".into(),
    };
    assert_eq!(
        rejected(extend(with_bob(), bob.rec(2, &remove_alice))),
        "admin operation not allowed"
    );
    let remove_self = SignedOp::Remove {
        target: "alice".into(),
    };
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &remove_self)]),
        "admin operation not allowed"
    );
    let welcome_unknown = SignedOp::Welcome {
        target: "carol".into(),
        welcome: vec![9],
    };
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &welcome_unknown)]),
        "welcome not allowed"
    );
    let welcome_empty = SignedOp::Welcome {
        target: "alice".into(),
        welcome: vec![],
    };
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &welcome_empty)]),
        "welcome not allowed"
    );
    let wrong_epoch = SignedOp::Send {
        body: "mls/1 commit 5 ab".into(),
    };
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &wrong_epoch)]),
        "commit out of chain"
    );
    let not_a_commit = SignedOp::Send {
        body: "hello".into(),
    };
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &not_a_commit)]),
        "commit out of chain"
    );
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &SignedOp::Leave)]),
        "room has no members"
    );
}

/// A record that is damaged rather than rule-breaking is refused before any
/// rule runs: an unparseable key or signature, an unknown kind, a missing
/// field, a name that is not a valid agent name, and a signature that does
/// not belong to the fields.
#[test]
fn test_damaged_records_are_refused() {
    let alice = actor("alice", 1);
    let good = || alice.rec(1, &create("the den"));

    let mut bad_key = good();
    bad_key["key"] = json!("zz");
    assert_eq!(rejected(vec![bad_key]), "malformed record");

    let mut bad_signature = good();
    bad_signature["signature"] = json!("00");
    assert_eq!(rejected(vec![bad_signature]), "malformed record");

    let mut bad_kind = good();
    bad_kind["kind"] = json!("explode");
    assert_eq!(rejected(vec![bad_kind]), "malformed record");

    for unjournaled in [
        "register_key",
        "reclaim",
        "deregister",
        "publish_key_packages",
    ] {
        let mut record = good();
        record["kind"] = json!(unjournaled);
        assert_eq!(rejected(vec![record]), "malformed record", "{unjournaled}");
    }

    let mut missing = good();
    missing.as_object_mut().unwrap().remove("description");
    assert_eq!(rejected(vec![missing]), "malformed record");

    let mut bad_name = good();
    bad_name["agent"] = json!("not a name!");
    assert_eq!(rejected(vec![bad_name]), "bad agent name");

    let mut forged = good();
    forged["description"] = json!("another den");
    assert_eq!(rejected(vec![forged]), "signature does not verify");

    let mut huge = good();
    huge["description"] = json!("x".repeat(100_000));
    assert!(verify(vec![huge]).is_err());
}

/// Retained messages must be signed envelopes by a key in the journal, and
/// the input itself must be the documented JSON.
#[test]
fn test_retained_messages_and_input_shape_are_checked() {
    let alice = actor("alice", 1);
    let journal = vec![alice.rec(1, &create(""))];
    let with = |retained: Value| {
        let body = json!({ "journal": journal, "retained": retained });
        verify_signed_record(ROOM, body.to_string().as_bytes())
    };

    assert!(with(json!([])).is_ok());
    assert_eq!(
        with(json!([["alice", "not an envelope"]])).unwrap_err(),
        "retained message is not an envelope"
    );
    assert_eq!(
        verify_signed_record(ROOM, b"[]").unwrap_err(),
        "not a signed record"
    );
    assert_eq!(
        verify_signed_record(ROOM, b"").unwrap_err(),
        "not a signed record"
    );

    let marks = json!({ "journal": journal, "watermarks": [["not-a-key", 3]] });
    assert_eq!(
        verify_signed_record(ROOM, marks.to_string().as_bytes()).unwrap_err(),
        "bad watermark key"
    );
}

/// A saved watermark above what the journal proves is kept (it only ever
/// raises), so the lowest acceptable counter cannot be rewound by the file.
#[test]
fn test_saved_watermarks_are_accepted_when_well_formed() {
    let alice = actor("alice", 1);
    let body = json!({
        "journal": [alice.rec(1, &create(""))],
        "watermarks": [[alice.keys.public().to_hex(), 40]],
    });
    assert!(verify_signed_record(ROOM, body.to_string().as_bytes()).is_ok());
}

/// A record carrying a field its kind does not sign (here a `body` on a
/// welcome, a `description` on a join) is refused, not silently ignored: a
/// journal that verifies has exactly the bytes that were signed.
#[test]
fn test_stray_fields_on_a_record_are_refused() {
    let (alice, bob) = (actor("alice", 1), actor("bob", 2));
    let base = || {
        vec![
            alice.rec(1, &create("")),
            alice.rec(2, &alice.invite(&bob)),
            bob.rec(1, &SignedOp::Join),
        ]
    };
    assert!(verify(base()).is_ok());
    for (index, field) in [
        (0, "body"),
        (0, "target"),
        (1, "description"),
        (2, "welcome"),
        (2, "invitee_key"),
    ] {
        let mut journal = base();
        journal[index][field] = json!("x");
        assert_eq!(
            rejected(journal),
            "malformed record",
            "{field} on record {index}"
        );
    }
}

/// A token `issuer` signs for `ROOM`, id `id`.
fn token(issuer: &Actor, id: u8) -> mentischat::invite::SignedInvite {
    mentischat::invite::Invite {
        room: ROOM.into(),
        issuer: issuer.name.into(),
        issuer_key: issuer.keys.public(),
        id: [id; 16],
        audience: None,
        expires_ms: None,
        home: None,
    }
    .sign(&issuer.keys)
}

fn redeem(token: mentischat::invite::SignedInvite) -> SignedOp {
    SignedOp::Redeem {
        token: Box::new(token),
    }
}

/// Redeeming an admin's token seats the redeemer; a token cannot be used
/// twice, after a revoke, when its issuer was never an admin, or by a member.
#[test]
fn test_redeemed_invites_replay_and_cannot_be_reused() {
    let (alice, bob, carol) = (actor("alice", 1), actor("bob", 2), actor("carol", 3));
    let first = || alice.rec(1, &create(""));
    let summary = verify(vec![first(), bob.rec(1, &redeem(token(&alice, 1)))]).expect("replays");
    assert_eq!(summary.members, ["alice", "bob"]);

    let reuse = "redeem of an invite that does not admit";
    assert_eq!(
        rejected(vec![
            first(),
            bob.rec(1, &redeem(token(&alice, 1))),
            carol.rec(1, &redeem(token(&alice, 1))),
        ]),
        reuse
    );
    let revoke = SignedOp::RevokeInvite { id: [1; 16] };
    assert_eq!(
        rejected(vec![
            first(),
            alice.rec(2, &revoke),
            bob.rec(1, &redeem(token(&alice, 1))),
        ]),
        reuse
    );
    assert_eq!(
        rejected(vec![first(), bob.rec(1, &redeem(token(&carol, 2)))]),
        reuse
    );
    assert_eq!(
        rejected(vec![first(), alice.rec(2, &redeem(token(&alice, 3)))]),
        reuse
    );
    assert_eq!(
        rejected(vec![first(), bob.rec(1, &revoke)]),
        "revoke by a non-admin"
    );
}

/// Pinned non-admin participants cannot invite, revoke invites, or pause/resume
/// during journal replay.
#[test]
fn test_pinned_non_admin_members_cannot_invite_revoke_or_pause() {
    let (alice, bob, carol) = (actor("alice", 1), actor("bob", 2), actor("carol", 3));
    let with_bob = || {
        vec![
            alice.rec(1, &create("")),
            alice.rec(2, &alice.invite(&bob)),
            bob.rec(1, &SignedOp::Join),
        ]
    };

    let mut inv = with_bob();
    inv.push(bob.rec(2, &bob.invite(&carol)));
    assert_eq!(rejected(inv), "invite by a non-admin or of a member");

    let mut rev = with_bob();
    rev.push(bob.rec(2, &SignedOp::RevokeInvite { id: [1; 16] }));
    assert_eq!(rejected(rev), "revoke by a non-admin");

    let mut pause = with_bob();
    pause.push(bob.rec(2, &SignedOp::Pause));
    assert_eq!(rejected(pause), "pause or resume by a non-admin");
}

/// Helper: deterministic actor for index `i`.
fn dyn_actor(i: usize) -> (String, Keypair) {
    let mut seed = [0u8; 32];
    seed[..8].copy_from_slice(&(i as u64 + 10_000).to_le_bytes());
    (format!("u{i}x"), Keypair::from_seed(seed))
}

/// Helper: signed journal record for any dynamic actor.
fn dyn_rec(who: &str, keys: &Keypair, counter: u64, op: &SignedOp) -> Value {
    let signature = keys.sign(&op.payload(ROOM, who, counter));
    let mut record = json!({
        "agent": who,
        "key": keys.public().to_hex(),
        "counter": counter,
        "signature": signature.to_hex(),
        "kind": op.kind().as_str(),
    });
    match op {
        SignedOp::Create {
            description,
            public,
        } => {
            record["description"] = json!(description);
            if *public {
                record["public"] = json!(true);
            }
        }
        SignedOp::Invite {
            invitee,
            invitee_key,
        } => {
            record["invitee"] = json!(invitee);
            record["invitee_key"] = json!(invitee_key.to_hex());
        }
        SignedOp::CreateSecure { description } => {
            record["description"] = json!(description);
            record["secure"] = json!(true);
        }
        SignedOp::Join
        | SignedOp::Leave
        | SignedOp::Adopt
        | SignedOp::Pause
        | SignedOp::Resume
        | SignedOp::DeleteRoom => {}
        SignedOp::Remove { target }
        | SignedOp::Promote { target }
        | SignedOp::Demote { target }
        | SignedOp::Unban { target } => record["target"] = json!(target),
        SignedOp::Ban { target, target_key } => {
            record["target"] = json!(target);
            if let Some(key) = target_key {
                record["target_key"] = json!(key.to_hex());
            }
        }
        SignedOp::Welcome { target, welcome } => {
            record["target"] = json!(target);
            record["welcome"] = json!(hex_encode(welcome));
        }
        SignedOp::Send { body } => record["body"] = json!(body),
        SignedOp::Redeem { token } => record["token"] = json!(token.to_token()),
        SignedOp::RevokeInvite { id } => record["invite_id"] = json!(hex_encode(id)),
    }
    record
}

/// Rotate records reject any stray field, do not fabricate invitations for
/// members, and refuse to touch bans that do not hold the old key.
#[test]
fn test_rotate_records_reject_stray_fields_and_unmatched_holds() {
    let (alice, bob, dave) = (actor("alice", 1), actor("bob", 2), actor("dave", 4));
    let bob_new = Keypair::from_seed([22; 32]);
    let dave_new = Keypair::from_seed([44; 32]);

    let make_rotate = |who: &str, old: &Keypair, new: &Keypair, counter: u64| {
        let sig = old.sign(&rotate_key_payload(who, counter, &new.public()));
        json!({
            "agent": who,
            "key": old.public().to_hex(),
            "counter": counter,
            "signature": sig.to_hex(),
            "kind": "rotate_key",
            "target_key": new.public().to_hex(),
        })
    };

    // Valid member rotation: bob moves to bob_new and is NOT added to `invited`.
    let base = vec![
        alice.rec(1, &create("")),
        alice.rec(2, &alice.invite(&bob)),
        bob.rec(1, &SignedOp::Join),
        make_rotate("bob", &bob.keys, &bob_new, 1),
    ];
    let summary = verify(base.clone()).expect("valid rotation replays");
    assert_eq!(summary.members, ["alice", "bob"]);
    assert!(summary.invited.is_empty());

    // Every single stray field on a rotate record is rejected.
    for (field, val) in [
        ("description", json!("x")),
        ("public", json!(true)),
        ("invitee", json!("x")),
        ("invitee_key", json!("x")),
        ("target", json!("x")),
        ("welcome", json!("00")),
        ("body", json!("x")),
    ] {
        let mut journal = base.clone();
        journal[3][field] = val;
        assert_eq!(
            rejected(journal),
            "malformed rotate record",
            "stray field {field}"
        );
    }

    // A keyless ban on dave does NOT hold dave's old key, so rotating dave fails.
    let ban_keyless = SignedOp::Ban {
        target: "dave".into(),
        target_key: None,
    };
    let unmatched = vec![
        alice.rec(1, &create("")),
        alice.rec(2, &ban_keyless),
        make_rotate("dave", &dave.keys, &dave_new, 1),
    ];
    assert_eq!(
        rejected(unmatched),
        "rotate of a key the room does not hold"
    );
}

/// Replay enforces exact boundaries for journal length (8192), room Welcome
/// bytes (1 MiB), Commit body length (`MAX_BODY_BYTES`), room member+invite
/// limits (`MAX_ROOM_MEMBERS`), redeem limits, and watermark limits
/// (`4 * MAX_ROOM_MEMBERS`).
#[test]
fn test_replay_enforces_exact_caps_for_journal_welcomes_commits_members_and_watermarks() {
    let (alice, bob, carol) = (actor("alice", 1), actor("bob", 2), actor("carol", 3));
    let max_watermarks = 4 * MAX_ROOM_MEMBERS;

    // 1. Journal length: 8192 succeeds, 8193 fails "journal too long".
    let mut long_journal = Vec::with_capacity(8193);
    long_journal.push(alice.rec(1, &create("")));
    for c in 2..=8192u64 {
        let op = if c % 2 == 0 {
            SignedOp::Pause
        } else {
            SignedOp::Resume
        };
        long_journal.push(alice.rec(c, &op));
    }
    assert_eq!(long_journal.len(), 8192);
    assert!(verify(long_journal.clone()).is_ok());
    long_journal.push(alice.rec(8193, &SignedOp::Pause));
    assert_eq!(rejected(long_journal), "journal too long");

    // 2. Room welcomes total: 16 * 64 KiB == 1 MiB succeeds, +1 byte fails.
    let max_welcome = vec![0x5au8; 64 * 1024];
    let mut w_journal = vec![alice.rec(1, &create(""))];
    let mut c = 2u64;
    for i in 0..16 {
        let (who, kp) = dyn_actor(i);
        w_journal.push(alice.rec(
            c,
            &SignedOp::Invite {
                invitee: who.clone(),
                invitee_key: kp.public(),
            },
        ));
        c += 1;
        w_journal.push(alice.rec(
            c,
            &SignedOp::Welcome {
                target: who,
                welcome: max_welcome.clone(),
            },
        ));
        c += 1;
    }
    assert!(verify(w_journal.clone()).is_ok());
    let (extra_who, extra_kp) = dyn_actor(99);
    w_journal.push(alice.rec(
        c,
        &SignedOp::Invite {
            invitee: extra_who.clone(),
            invitee_key: extra_kp.public(),
        },
    ));
    c += 1;
    w_journal.push(alice.rec(
        c,
        &SignedOp::Welcome {
            target: extra_who,
            welcome: vec![1],
        },
    ));
    assert_eq!(rejected(w_journal), "welcomes over their limit");

    // 3. Commit body length: exact MAX_BODY_BYTES succeeds, +1 fails.
    let prefix = "mls/1 commit 0 ";
    let exact_commit = format!("{prefix}{}", "a".repeat(MAX_BODY_BYTES - prefix.len()));
    assert_eq!(exact_commit.len(), MAX_BODY_BYTES);
    assert!(verify(vec![
        alice.rec(1, &create("")),
        alice.rec(2, &SignedOp::Send { body: exact_commit }),
    ])
    .is_ok());
    let over_commit = format!("{prefix}{}", "a".repeat(MAX_BODY_BYTES - prefix.len() + 1));
    assert_eq!(
        rejected(vec![
            alice.rec(1, &create("")),
            alice.rec(2, &SignedOp::Send { body: over_commit }),
        ]),
        "commit out of chain"
    );

    // 4. Members + invitations cap (and redeem cap): 2 members + (MAX_ROOM_MEMBERS - 2) invites
    //    succeeds; halfway (2 * half >= MAX_ROOM_MEMBERS) allows redeem (kills `+ -> *`);
    //    at full capacity refuses redeem and refuses one more invite.
    let mut cap_journal = vec![
        alice.rec(1, &create("")),
        alice.rec(2, &alice.invite(&bob)),
        bob.rec(1, &SignedOp::Join),
    ];
    let half = MAX_ROOM_MEMBERS / 2;
    let mut ac = 3u64;
    for i in 0..half {
        let (who, kp) = dyn_actor(200 + i);
        cap_journal.push(alice.rec(
            ac,
            &SignedOp::Invite {
                invitee: who,
                invitee_key: kp.public(),
            },
        ));
        ac += 1;
    }
    let mut redeem_at_half = cap_journal.clone();
    redeem_at_half.push(carol.rec(1, &redeem(token(&alice, 41))));
    assert!(verify(redeem_at_half).is_ok());

    for i in half..(MAX_ROOM_MEMBERS - 2) {
        let (who, kp) = dyn_actor(200 + i);
        cap_journal.push(alice.rec(
            ac,
            &SignedOp::Invite {
                invitee: who,
                invitee_key: kp.public(),
            },
        ));
        ac += 1;
    }
    assert!(verify(cap_journal.clone()).is_ok());

    let mut redeem_at_full = cap_journal.clone();
    redeem_at_full.push(carol.rec(1, &redeem(token(&alice, 42))));
    assert_eq!(rejected(redeem_at_full), "room over its limits");

    let (over_inv, over_inv_kp) = dyn_actor(50_000);
    cap_journal.push(alice.rec(
        ac,
        &SignedOp::Invite {
            invitee: over_inv,
            invitee_key: over_inv_kp.public(),
        },
    ));
    assert_eq!(rejected(cap_journal), "room over its limits");

    // 5. Watermarks cap in journal replay: 4 * MAX_ROOM_MEMBERS distinct keys succeeds,
    //    +1 fails (first 3 * MAX_ROOM_MEMBERS join+leave, then MAX_ROOM_MEMBERS - 1 stay
    //    joined so total records stay below MAX_JOURNAL = 8192).
    let mut wm_journal = vec![alice.rec(
        1,
        &SignedOp::Create {
            description: String::new(),
            public: true,
        },
    )];
    let churn = 3 * MAX_ROOM_MEMBERS;
    for i in 1..=churn {
        let (who, kp) = dyn_actor(10_000 + i);
        wm_journal.push(dyn_rec(&who, &kp, 1, &SignedOp::Join));
        wm_journal.push(dyn_rec(&who, &kp, 2, &SignedOp::Leave));
    }
    for i in (churn + 1)..max_watermarks {
        let (who, kp) = dyn_actor(10_000 + i);
        wm_journal.push(dyn_rec(&who, &kp, 1, &SignedOp::Join));
    }
    assert!(verify(wm_journal.clone()).is_ok());
    // One member leaves (pins = MAX_ROOM_MEMBERS - 1), then a brand-new key joins
    // (pins = MAX_ROOM_MEMBERS, watermarks = max_watermarks + 1).
    let (last_who, last_kp) = dyn_actor(10_000 + max_watermarks - 1);
    wm_journal.push(dyn_rec(&last_who, &last_kp, 2, &SignedOp::Leave));
    let (over_wm, over_wm_kp) = dyn_actor(60_000);
    wm_journal.push(dyn_rec(&over_wm, &over_wm_kp, 1, &SignedOp::Join));
    assert_eq!(rejected(wm_journal), "room over its limits");

    // 6. Saved watermarks merge cap: max_watermarks total succeeds, +1 fails.
    let mut saved_marks: Vec<(String, u64)> = (1..max_watermarks)
        .map(|i| (dyn_actor(30_000 + i).1.public().to_hex(), 1))
        .collect();
    let ok_marks = json!({
        "journal": [alice.rec(1, &create(""))],
        "watermarks": saved_marks,
    });
    assert!(verify_signed_record(ROOM, ok_marks.to_string().as_bytes()).is_ok());
    saved_marks.push((dyn_actor(60_001).1.public().to_hex(), 1));
    let over_marks = json!({
        "journal": [alice.rec(1, &create(""))],
        "watermarks": saved_marks,
    });
    assert_eq!(
        verify_signed_record(ROOM, over_marks.to_string().as_bytes()).unwrap_err(),
        "too many watermarks"
    );
}
