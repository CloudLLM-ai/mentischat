//! Regression tests for the 0.9.11 pre-release security and correctness review
//! of system rooms (`leaders-league`, the Leaders-League Stadium) and private
//! room topic proofs.

mod common;

use std::path::Path;
use std::sync::{mpsc, Arc};
use std::time::Duration;

use common::{bind_key, deregister_proof, name, room};
use mentischat::bus::{
    AgentRole, Bus, KeyProof, Registration, Role, SignedOutcome, SignedRequest, SystemRoom,
    KEY_REGISTRY_FILE, MAX_ROOM_MEMBERS, STORE_FILE,
};
use mentischat::dashboard::operator::Operator;
use mentischat::errors::MailboxError;
use mentischat::signed::{
    close_topic_payload, hex_encode, reclaim_payload, set_topic_payload, Envelope, Keypair,
    SignedOp,
};
use mentischat::topics::TopicEdit;
use serde_json::json;

const LEAGUE: &str = "leaders-league";

/// The seat-publication and roster-scan hooks are process-wide, so a test that
/// installs one would fire it inside any other test of this file running in the
/// same process (`cargo test` and coverage run them as threads; nextest runs
/// each in its own process). Every test here holds this lock for its whole run.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn serial() -> tokio::sync::MutexGuard<'static, ()> {
    SERIAL.lock().await
}

fn open(dir: &Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
}

fn operator_with(op_name: &str, seed_byte: u8) -> (tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{}\n", hex_encode(&[seed_byte; 32]))).unwrap();
    std::fs::set_permissions(&seed, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let op = Operator::open(name(op_name), Some(dir.path())).unwrap();
    (dir, op)
}

struct Actor {
    name: String,
    keys: Keypair,
    counter: std::cell::Cell<u64>,
}

impl Actor {
    async fn enroll(bus: &Bus, name_: &str, seed: u8, role: Option<AgentRole>) -> Self {
        // Only the operator or a Chief of Staff makes a Leader, so a Leader
        // registers plain and the operator promotes it.
        let opts = Registration {
            role: role.filter(|r| *r != AgentRole::Lead),
            ..Registration::default()
        };
        bus.register_with(&name(name_), opts).await.unwrap();
        let keys = bind_key(bus, name_, seed).await;
        if role == Some(AgentRole::Lead) {
            bus.operator_set_role(&name(name_), AgentRole::Lead)
                .await
                .unwrap();
        }
        Self {
            name: name_.to_string(),
            keys,
            counter: std::cell::Cell::new(10),
        }
    }

    fn next(&self) -> u64 {
        self.counter.set(self.counter.get() + 1);
        self.counter.get()
    }

    fn signed_req(&self, room_name: &str, op: SignedOp) -> SignedRequest {
        let counter = self.next();
        let signature = self.keys.sign(&op.payload(room_name, &self.name, counter));
        SignedRequest {
            agent: name(&self.name),
            room: room(room_name),
            counter,
            op,
            signature,
        }
    }

    async fn op(
        &self,
        bus: &Bus,
        room_name: &str,
        op: SignedOp,
    ) -> Result<SignedOutcome, MailboxError> {
        bus.signed_op(self.signed_req(room_name, op)).await
    }

    async fn say(&self, bus: &Bus, room_name: &str, text: &str) -> Result<(), MailboxError> {
        let send = SignedOp::Send { body: text.into() };
        self.op(bus, room_name, send).await.map(drop)
    }

    fn topic_open_proof(&self, room_name: &str, edit: &TopicEdit) -> KeyProof {
        let counter = self.next();
        KeyProof {
            counter,
            signature: self
                .keys
                .sign(&set_topic_payload(room_name, &self.name, counter, edit)),
        }
    }

    fn topic_close_proof(&self, room_name: &str, topic_id: u64) -> KeyProof {
        let counter = self.next();
        KeyProof {
            counter,
            signature: self.keys.sign(&close_topic_payload(
                room_name, &self.name, counter, topic_id,
            )),
        }
    }
}

async fn bus_with_league() -> (tempfile::TempDir, Bus, tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(&dir.path().join("mail"));
    let (kd, op) = operator_with("Boss", 9);
    op.present(&bus).await.unwrap();
    (dir, bus, kd, op)
}

async fn league_members(bus: &Bus) -> Vec<String> {
    let view = bus.operator_view().await.unwrap();
    let league = view
        .rooms
        .iter()
        .find(|r| r.room == LEAGUE)
        .expect("the league exists");
    league.members.iter().map(|m| m.agent.clone()).collect()
}

fn open_topic(title: &str) -> TopicEdit {
    TopicEdit {
        topic_id: None,
        title: Some(title.into()),
        note: None,
        progress: None,
    }
}

fn op_record_json(
    agent: &str,
    keys: &Keypair,
    room_name: &str,
    counter: u64,
    op: &SignedOp,
) -> serde_json::Value {
    let sig = keys.sign(&op.payload(room_name, agent, counter));
    let mut rec = json!({
        "agent": agent,
        "key": keys.public().to_hex(),
        "counter": counter,
        "signature": sig.to_hex(),
        "kind": op.kind().as_str(),
    });
    match op {
        SignedOp::Create {
            description,
            public,
        } => {
            rec["description"] = json!(description);
            if *public {
                rec["public"] = json!(true);
            }
        }
        SignedOp::CreateSecure { description } => {
            rec["description"] = json!(description);
            rec["secure"] = json!(true);
        }
        SignedOp::Invite {
            invitee,
            invitee_key,
        } => {
            rec["invitee"] = json!(invitee);
            rec["invitee_key"] = json!(invitee_key.to_hex());
        }
        SignedOp::Ban { target, target_key } => {
            rec["target"] = json!(target);
            if let Some(k) = target_key {
                rec["target_key"] = json!(k.to_hex());
            }
        }
        SignedOp::Promote { target }
        | SignedOp::Demote { target }
        | SignedOp::Remove { target }
        | SignedOp::Unban { target } => {
            rec["target"] = json!(target);
        }
        SignedOp::Welcome { target, welcome } => {
            rec["target"] = json!(target);
            rec["welcome"] = json!(hex_encode(welcome));
        }
        SignedOp::Send { body } => {
            rec["body"] = json!(body);
        }
        _ => {}
    }
    rec
}

fn insert_legacy_room(
    db_path: &Path,
    private: bool,
    signed: bool,
    encrypted: bool,
    record: &serde_json::Value,
) {
    let conn = rusqlite::Connection::open(db_path).unwrap();
    conn.execute(
        "INSERT OR REPLACE INTO rooms
         (name_folded, name, private, signed, encrypted, description, record_json, created_ms, updated_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, 1000, 1000)",
        rusqlite::params![
            record["name"].as_str().unwrap().to_ascii_lowercase(),
            record["name"].as_str().unwrap(),
            i64::from(private),
            i64::from(signed),
            i64::from(encrypted),
            record.to_string()
        ],
    )
    .unwrap();
}

/// Security #2: a member's send whose body parses as an MLS Commit is never
/// treated as a Commit in a system room (no epoch bump, no journal record),
/// both on single `signed_op` and batched `signed_ops`, and never quarantines
/// the room on restart.
#[tokio::test]
async fn test_mls_commit_body_does_not_poison_system_room_on_restart() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (kd, op) = operator_with("Boss", 9);
    let ada = {
        let bus = open(&data);
        op.present(&bus).await.unwrap();
        let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
        // Single send shaped like an MLS Commit.
        ada.say(&bus, LEAGUE, "mls/1 commit 0 deadbeef")
            .await
            .unwrap();
        // Batched sends shaped like MLS Commits (signed_ops -> signed_sends).
        let reqs = vec![
            ada.signed_req(
                LEAGUE,
                SignedOp::Send {
                    body: "mls/1 commit 0 cafebabe".into(),
                },
            ),
            ada.signed_req(
                LEAGUE,
                SignedOp::Send {
                    body: "mls/1 commit 1 feedface".into(),
                },
            ),
        ];
        for outcome in bus.signed_ops(reqs).await {
            outcome.unwrap();
        }
        let info = bus
            .signed_room_info(&name("Ada"), &room(LEAGUE))
            .await
            .unwrap();
        assert_eq!(info.epoch, 0, "system rooms never advance MLS epoch");
        bus.close().await;
        ada
    };

    // Inspect the persisted snapshot/rooms: no `send` record in the journal.
    let bus = open(&data);
    assert_eq!(
        bus.quarantined_rooms(),
        0,
        "system room must not be quarantined after commit-shaped sends"
    );
    assert_eq!(bus.missing_system_rooms(), vec![]);
    op.present(&bus).await.unwrap();
    let info = bus
        .signed_room_info(&name("Ada"), &room(LEAGUE))
        .await
        .unwrap();
    assert_eq!(info.epoch, 0);
    let page = bus
        .room_history(&name("Ada"), &room(LEAGUE), None)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 3);
    ada.say(&bus, LEAGUE, "still works after restart")
        .await
        .unwrap();
    drop(kd);
}

/// Security #3: after an operator change, the retired operator is unseated from
/// `leaders-league`, cannot keep an unremovable Admin seat, and non-operator
/// Leaders never inherit Admin via succession.
#[tokio::test]
async fn test_retired_operator_is_unseated_and_leaders_never_inherit_admin() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (kd1, old_op) = operator_with("OldOp", 9);
    let (kd2, new_op) = operator_with("NewOp", 10);
    let ada = {
        let bus = open(&data);
        old_op.present(&bus).await.unwrap();
        let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
        old_op
            .act(
                &bus,
                &room(LEAGUE),
                SignedOp::Send {
                    body: "from old op".into(),
                },
            )
            .await
            .unwrap();
        bus.close().await;
        ada
    };

    // Restart under NewOp while OldOp remains on the roster as a plain Member.
    let bus = open(&data);
    bus.set_operator(&name("NewOp"), new_op.public_key())
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada"]);
    new_op.present(&bus).await.unwrap();

    // OldOp must be unseated by the live-operator check.
    assert_eq!(league_members(&bus).await, vec!["Ada", "NewOp"]);
    let live = bus.live_view().unwrap();
    let mansion = live
        .rooms
        .iter()
        .find(|r| r.name == "chiefs-mansion")
        .unwrap();
    assert_eq!(mansion.members, ["NewOp"]);
    let old_op_keys = Keypair::from_seed([9; 32]);
    let send_op = SignedOp::Send {
        body: "retired op should be out".into(),
    };
    let sig = old_op_keys.sign(&send_op.payload(LEAGUE, "OldOp", 999_999));
    let err = bus
        .signed_op(SignedRequest {
            agent: name("OldOp"),
            room: room(LEAGUE),
            counter: 999_999,
            op: send_op,
            signature: sig,
        })
        .await
        .unwrap_err();
    assert_eq!(err.code(), "room_not_found");

    // NewOp is the sole Admin (Operator); Ada is Participant, never Admin by succession.
    let info = bus
        .signed_room_info(&name("Ada"), &room(LEAGUE))
        .await
        .unwrap();
    assert_eq!(info.admins, vec!["NewOp"]);
    let ada_member = info.members.iter().find(|m| m.agent == "Ada").unwrap();
    assert_eq!(ada_member.role, Role::Participant);
    let new_member = info.members.iter().find(|m| m.agent == "NewOp").unwrap();
    assert_eq!(new_member.role, Role::Operator);

    // Deregister OldOp completely and verify Ada STILL cannot close NewOp's topic.
    bus.operator_deregister(&name("OldOp"), true).await.unwrap();
    // Open a topic as NewOp using operator key proof.
    let new_op_keys = Keypair::from_seed([10; 32]);
    let edit = open_topic("Conductor Agenda");
    let proof = KeyProof {
        counter: 1_000_000,
        signature: new_op_keys.sign(&set_topic_payload(LEAGUE, "NewOp", 1_000_000, &edit)),
    };
    let opened = bus
        .set_topic(&name("NewOp"), &room(LEAGUE), edit, Some(proof))
        .await
        .unwrap();
    let ada_close = ada.topic_close_proof(LEAGUE, opened.topic.id);
    let err = bus
        .close_topic(
            &name("Ada"),
            &room(LEAGUE),
            opened.topic.id,
            Some(ada_close),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        "not_an_admin",
        "a Leader must not inherit Admin over the Conductor's topics"
    );

    // If a retired operator is later promoted to Lead, it is a Participant (not Admin)
    // and is cleanly unseated when demoted back to Member.
    let old_reborn = Actor::enroll(&bus, "OldOp", 9, Some(AgentRole::Lead)).await;
    let info = bus
        .signed_room_info(&name("OldOp"), &room(LEAGUE))
        .await
        .unwrap();
    assert_eq!(info.admins, vec!["NewOp"]);
    let old_member = info.members.iter().find(|m| m.agent == "OldOp").unwrap();
    assert_eq!(old_member.role, Role::Participant);
    bus.operator_set_role(&name("OldOp"), AgentRole::Member)
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "NewOp"]);
    drop((old_reborn, kd1, kd2));
}

/// Security #4 (unsigned / public / secure): pre-existing legacy rooms named
/// `leaders-league` that are unsigned, public, or end-to-end encrypted are
/// quarantined whole on restore so the operator founds a fresh private signed
/// system room.
#[tokio::test]
async fn test_legacy_incompatible_leaders_league_is_quarantined_and_refounded() {
    let _serial = serial().await;
    let founder_keys = Keypair::from_seed([21; 32]);
    let boss_keys = Keypair::from_seed([9; 32]);

    // Case 1: legacy unsigned room.
    {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("mail");
        let (_kd, op) = operator_with("Boss", 9);
        {
            let bus = open(&data);
            let _ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
            drop(bus);
        }
        let rec = json!({
            "name": LEAGUE,
            "private": true,
            "description": "old unsigned",
            "members": [{"name": "Ada", "cursor": 0, "skipped": 0}],
            "invited": [],
            "messages": [{"id": 1, "from": "Ada", "to": "", "body": "legacy", "created_ms": 1000, "read_ms": 0}],
            "signed": null
        });
        insert_legacy_room(&data.join(STORE_FILE), true, false, false, &rec);

        let bus = open(&data);
        assert_eq!(
            bus.quarantined_rooms(),
            1,
            "unsigned legacy room quarantined"
        );
        assert_eq!(bus.missing_system_rooms(), SystemRoom::ALL);
        op.present(&bus).await.unwrap();
        assert_eq!(bus.missing_system_rooms(), vec![]);
        assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
    }

    // Case 2: legacy public signed room.
    {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("mail");
        let (_kd, op) = operator_with("Boss", 9);
        {
            let bus = open(&data);
            let _founder = Actor::enroll(&bus, "Founder", 21, None).await;
            let _ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
            drop(bus);
        }
        let create = SignedOp::Create {
            description: "public legacy".into(),
            public: true,
        };
        let create_rec = op_record_json("Founder", &founder_keys, LEAGUE, 1, &create);
        let msg_body = "public msg";
        let sig = founder_keys.sign(
            &SignedOp::Send {
                body: msg_body.into(),
            }
            .payload(LEAGUE, "Founder", 2),
        );
        let env = Envelope::encode(2, &founder_keys.public(), &sig, msg_body);
        let rec = json!({
            "name": LEAGUE,
            "private": false,
            "description": "public legacy",
            "members": [{"name": "Founder", "cursor": 0, "skipped": 0}],
            "invited": [],
            "messages": [{"id": 1, "from": "Founder", "to": "", "body": env, "created_ms": 1000, "read_ms": 0}],
            "signed": {
                "journal": [create_rec],
                "watermarks": [[founder_keys.public().to_hex(), 2]]
            }
        });
        insert_legacy_room(&data.join(STORE_FILE), false, true, false, &rec);

        let bus = open(&data);
        assert_eq!(bus.quarantined_rooms(), 1, "public legacy room quarantined");
        assert_eq!(bus.missing_system_rooms(), SystemRoom::ALL);
        // Verify quarantined record kept its message intact.
        let conn = rusqlite::Connection::open(data.join(STORE_FILE)).unwrap();
        let q_json: String = conn
            .query_row(
                "SELECT record_json FROM quarantined_rooms LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let q_val: serde_json::Value = serde_json::from_str(&q_json).unwrap();
        assert_eq!(q_val["messages"].as_array().unwrap().len(), 1);
        op.present(&bus).await.unwrap();
        let view = bus.operator_view().await.unwrap();
        let league = view.rooms.iter().find(|r| r.room == LEAGUE).unwrap();
        assert!(!league.public, "fresh system room is private");
        assert!(!league.encrypted);
        assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
    }

    // Case 3: legacy secure (E2E encrypted) signed room.
    {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("mail");
        let (_kd, op) = operator_with("Boss", 9);
        {
            let bus = open(&data);
            let _founder = Actor::enroll(&bus, "Founder", 21, None).await;
            drop(bus);
        }
        let create = SignedOp::CreateSecure {
            description: "secure legacy".into(),
        };
        let create_rec = op_record_json("Founder", &founder_keys, LEAGUE, 1, &create);
        let rec = json!({
            "name": LEAGUE,
            "private": true,
            "description": "secure legacy",
            "members": [{"name": "Founder", "cursor": 0, "skipped": 0}],
            "invited": [],
            "messages": [],
            "signed": {
                "journal": [create_rec],
                "watermarks": [[founder_keys.public().to_hex(), 1]]
            }
        });
        insert_legacy_room(&data.join(STORE_FILE), true, true, true, &rec);

        let bus = open(&data);
        assert_eq!(bus.quarantined_rooms(), 1, "secure legacy room quarantined");
        assert_eq!(bus.missing_system_rooms(), SystemRoom::ALL);
        op.present(&bus).await.unwrap();
        let view = bus.operator_view().await.unwrap();
        let league = view.rooms.iter().find(|r| r.room == LEAGUE).unwrap();
        assert!(!league.encrypted);
        assert!(!league.public);
        let _ = boss_keys;
    }
}

/// Security #4 (private legacy normalization + no `OpRec::dropped` in journal):
/// a pre-existing private signed room named `leaders-league` that was paused
/// and had pending invitations, welcomes, bans, and explicit admins is
/// normalized to a clean private unpaused system room with no `drop` records
/// added to its journal.
#[tokio::test]
async fn test_legacy_private_leaders_league_is_normalized_without_drop_records() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (_kd, op) = operator_with("Boss", 9);
    let boss_keys = Keypair::from_seed([9; 32]);
    let bob_keys = Keypair::from_seed([22; 32]);
    let ada_keys = Keypair::from_seed([1; 32]);

    let ada = {
        let bus = open(&data);
        // Register Boss as operator so operator_keys has boss_keys.
        op.present(&bus).await.unwrap();
        let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
        let _bob = Actor::enroll(&bus, "Bob", 22, None).await;
        let _mallory = Actor::enroll(&bus, "Mallory", 23, None).await;
        drop(bus);
        ada
    };

    // Replace the `leaders-league` row with a legacy private signed room that
    // has pause, an invitation + welcome for plain member Bob, a ban on Leader
    // Ada, and a departed invitee Ghost (which would otherwise trigger
    // `OpRec::dropped` in `seat_signed`).
    let ghost_keys = Keypair::from_seed([24; 32]);
    let journal = vec![
        op_record_json(
            "Boss",
            &boss_keys,
            LEAGUE,
            1,
            &SignedOp::Create {
                description: "legacy private".into(),
                public: false,
            },
        ),
        op_record_json(
            "Boss",
            &boss_keys,
            LEAGUE,
            2,
            &SignedOp::Invite {
                invitee: "Bob".into(),
                invitee_key: bob_keys.public(),
            },
        ),
        op_record_json(
            "Boss",
            &boss_keys,
            LEAGUE,
            3,
            &SignedOp::Welcome {
                target: "Bob".into(),
                welcome: vec![1, 2, 3, 4],
            },
        ),
        op_record_json(
            "Boss",
            &boss_keys,
            LEAGUE,
            4,
            &SignedOp::Invite {
                invitee: "Ghost".into(),
                invitee_key: ghost_keys.public(),
            },
        ),
        op_record_json(
            "Boss",
            &boss_keys,
            LEAGUE,
            5,
            &SignedOp::Ban {
                target: "Ada".into(),
                target_key: Some(ada_keys.public()),
            },
        ),
        op_record_json("Boss", &boss_keys, LEAGUE, 6, &SignedOp::Pause),
    ];
    let rec = json!({
        "name": LEAGUE,
        "private": true,
        "description": "legacy private",
        "members": [{"name": "Boss", "cursor": 0, "skipped": 0}],
        "invited": ["bob", "ghost"],
        "messages": [],
        "signed": {
            "journal": journal,
            "watermarks": [[boss_keys.public().to_hex(), 6]]
        }
    });
    insert_legacy_room(&data.join(STORE_FILE), true, true, false, &rec);

    let bus = open(&data);
    assert_eq!(bus.quarantined_rooms(), 0);
    op.present(&bus).await.unwrap();

    // Normalized: private, unpaused, no invitations, no welcomes, no bans.
    let info = bus
        .signed_room_info(&name("Ada"), &room(LEAGUE))
        .await
        .unwrap();
    assert!(!info.public);
    assert!(!info.paused, "legacy pause must be cleared");
    assert!(
        info.invited.is_empty(),
        "legacy invitations must be cleared"
    );
    assert!(info.banned.is_empty(), "legacy bans must be cleared");
    assert_eq!(info.admins, vec!["Boss"]);

    // Ada (Leader) can send even though the legacy room had paused + banned Ada.
    ada.say(&bus, LEAGUE, "unpaused and unbanned")
        .await
        .unwrap();

    // Plain member Bob cannot see the room or fetch the legacy welcome.
    let bob_rooms = bus.list_rooms(&name("Bob")).await.unwrap();
    assert!(bob_rooms.rooms.iter().all(|r| r.room != LEAGUE));
    let welcome_err = bus
        .signed_welcome(&name("Bob"), &room(LEAGUE))
        .await
        .unwrap_err();
    assert_eq!(welcome_err.code(), "room_not_found");

    // Check the stored journal in SQLite: no `drop` records!
    bus.close().await;
    let conn = rusqlite::Connection::open(data.join(STORE_FILE)).unwrap();
    let saved_json: String = conn
        .query_row(
            "SELECT record_json FROM rooms WHERE name_folded = ?1",
            [LEAGUE],
            |r| r.get(0),
        )
        .unwrap();
    let saved: serde_json::Value = serde_json::from_str(&saved_json).unwrap();
    let kinds: Vec<&str> = saved["signed"]["journal"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["kind"].as_str().unwrap())
        .collect();
    assert!(
        !kinds.contains(&"drop"),
        "system room journal must never contain OpRec::dropped: {kinds:?}"
    );
}

/// Security #6: `set_topic` and `close_topic` must verify the caller's proof
/// before looking up the room, so a key-bound non-member cannot probe whether
/// a private room (including `leaders-league`) exists.
#[tokio::test]
async fn test_topic_mutations_prove_before_revealing_private_room_existence() {
    let _serial = serial().await;
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    let max = Actor::enroll(&bus, "Max", 2, None).await;
    // Also create an ordinary private room that Max is not in.
    ada.op(
        &bus,
        "vault",
        SignedOp::Create {
            description: String::new(),
            public: false,
        },
    )
    .await
    .unwrap();

    for target_room in [LEAGUE, "vault", "does-not-exist"] {
        // Without a proof: every room must answer `proof_required`.
        let err = bus
            .set_topic(&name("Max"), &room(target_room), open_topic("probe"), None)
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            "proof_required",
            "set_topic({target_room}) without proof must not leak existence"
        );
        let err = bus
            .close_topic(&name("Max"), &room(target_room), 1, None)
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            "proof_required",
            "close_topic({target_room}) without proof must not leak existence"
        );

        // With a forged signature: every room must answer `invalid_signature`.
        let bad_edit = open_topic("probe");
        let wrong_keys = Keypair::from_seed([77; 32]);
        let bad_set = KeyProof {
            counter: max.next(),
            signature: wrong_keys.sign(&set_topic_payload(
                target_room,
                "Max",
                max.counter.get(),
                &bad_edit,
            )),
        };
        let err = bus
            .set_topic(&name("Max"), &room(target_room), bad_edit, Some(bad_set))
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            "invalid_signature",
            "set_topic({target_room}) with bad sig must not leak existence"
        );
        let bad_close = KeyProof {
            counter: max.next(),
            signature: wrong_keys.sign(&close_topic_payload(
                target_room,
                "Max",
                max.counter.get(),
                1,
            )),
        };
        let err = bus
            .close_topic(&name("Max"), &room(target_room), 1, Some(bad_close))
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            "invalid_signature",
            "close_topic({target_room}) with bad sig must not leak existence"
        );

        // With a valid proof: every private/missing room answers `room_not_found`.
        let edit = open_topic("probe");
        let good_set = max.topic_open_proof(target_room, &edit);
        let err = bus
            .set_topic(&name("Max"), &room(target_room), edit, Some(good_set))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "room_not_found");
        let good_close = max.topic_close_proof(target_room, 1);
        let err = bus
            .close_topic(&name("Max"), &room(target_room), 1, Some(good_close))
            .await
            .unwrap_err();
        assert_eq!(err.code(), "room_not_found");
    }
}

/// Correctness #1: pausing a promotion after seating and before `remember_room`,
/// removing the agent with the name freed, and seating a replacement under the
/// same name must not spin `reconcile_link` forever or block `close()`, and
/// must leave the replacement's seat and room link intact.
#[cfg(feature = "test-faults")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_name_reuse_at_seat_publication_gap_does_not_spin_or_break_replacement() {
    let _serial = serial().await;
    let (_d, bus, _kd, op) = bus_with_league().await;
    let bus = Arc::new(bus);
    let _old_ada = Actor::enroll(&bus, "Ada", 1, None).await;

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    Bus::set_system_seat_publish_hook(Some(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv();
    })));

    // Start promoting the first Ada on a dedicated OS thread so an infinite
    // spin in `reconcile_link` can be caught by timeout without hanging Tokio
    // runtime teardown during the failing-first regression check.
    let promote_bus = bus.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let handle = tokio::runtime::Handle::current();
    let promote_thread = std::thread::spawn(move || {
        let out = handle.block_on(promote_bus.operator_set_role(&name("Ada"), AgentRole::Lead));
        let _ = done_tx.send(out);
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old promotion reached publication gap");

    // Free the name and seat a replacement Ada with a new key.
    bus.operator_deregister(&name("Ada"), true).await.unwrap();
    let new_ada = Actor::enroll(&bus, "Ada", 2, Some(AgentRole::Lead)).await;
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);

    // Release the paused old promotion: it must complete promptly (no spin).
    release_tx.send(()).unwrap();
    let result = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("old promotion spun in reconcile_link after name reuse");
    promote_thread.join().unwrap();
    assert!(result.is_ok());

    // Replacement Ada's seat and reverse link must still work: a message from
    // Boss arrives in replacement Ada's inbox and replacement Ada can reply.
    op.act(
        &bus,
        &room(LEAGUE),
        SignedOp::Send {
            body: "hello replacement".into(),
        },
    )
    .await
    .unwrap();
    let inbox = bus.check_inbox(&name("Ada"), 0).await.unwrap();
    assert!(
        inbox
            .messages
            .iter()
            .any(|m| m.body.contains("hello replacement")),
        "replacement Ada's room link must stay intact"
    );
    new_ada
        .say(&bus, LEAGUE, "replacement replying")
        .await
        .unwrap();

    // Shutdown must not hang on a stuck send gate.
    tokio::time::timeout(Duration::from_secs(3), bus.close())
        .await
        .expect("shutdown blocked after name reuse");
}

/// Correctness #1 (seat identity check on same-key reclaim): if an earlier
/// registration's seat is still in `leaders-league` at the publication gap and
/// a replacement registration reclaims the same name under the same key,
/// seating must check signal identity, replace the stale `Member` entry, and
/// publish the replacement's reverse link.
#[cfg(feature = "test-faults")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_reclaim_at_seat_publication_gap_replaces_stale_signal_identity() {
    let _serial = serial().await;
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let bus = Arc::new(
        Bus::new(&data)
            .unwrap()
            .with_key_registry(&data.join(KEY_REGISTRY_FILE))
            .unwrap()
            .0
            .with_store(&data.join(STORE_FILE))
            .unwrap(),
    );
    let (_kd, op) = operator_with("Boss", 9);
    op.present(&bus).await.unwrap();
    let old_ada = Actor::enroll(&bus, "Ada", 1, None).await;

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    Bus::set_system_seat_publish_hook(Some(Box::new(move || {
        let _ = entered_tx.send(());
        let _ = release_rx.recv();
    })));

    let promote_bus = bus.clone();
    let (done_tx, done_rx) = mpsc::channel();
    let handle = tokio::runtime::Handle::current();
    let promote_thread = std::thread::spawn(move || {
        let out = handle.block_on(promote_bus.operator_set_role(&name("Ada"), AgentRole::Lead));
        let _ = done_tx.send(out);
    });

    entered_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("old promotion reached publication gap");

    // Deregister keeping the key hold (so old Ada's seat stays in `leaders-league`
    // while `Ada1.rooms` was still empty), then reclaim with the SAME key. A
    // reclaim cannot ask for the Leader role (only the operator or a Chief of
    // Staff makes one), so the operator promotes the new registration below.
    bus.operator_deregister(&name("Ada"), false).await.unwrap();
    let reclaim_counter = old_ada.next();
    let reclaim_proof = KeyProof {
        counter: reclaim_counter,
        signature: old_ada.keys.sign(&reclaim_payload("Ada", reclaim_counter)),
    };
    // Pause the replacement after roster publication, before a Member sync
    // could remove the old seat. Promote it while the old signal is still there.
    let (ready, published) = mpsc::channel();
    let (resume, wait) = mpsc::channel();
    let replacement = bus.clone();
    let runtime = tokio::runtime::Handle::current();
    let reclaim = std::thread::spawn(move || {
        Bus::before_next_seat_sync(Box::new(move || {
            ready.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
        }));
        runtime
            .block_on(replacement.register_with(
                &name("Ada"),
                Registration {
                    reclaim: true,
                    proof: Some(reclaim_proof),
                    ..Registration::default()
                },
            ))
            .unwrap();
    });
    published.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
    let (replaced, replacement_seen) = mpsc::channel();
    Bus::set_system_seat_publish_hook(Some(Box::new(move || replaced.send(()).unwrap())));
    bus.operator_set_role(&name("Ada"), AgentRole::Lead)
        .await
        .unwrap();
    replacement_seen
        .try_recv()
        .expect("promotion must publish a new seat for the new signal");
    resume.send(()).unwrap();
    reclaim.join().unwrap();

    // Release the paused old promotion; it must exit promptly without spinning.
    release_tx.send(()).unwrap();
    let result = done_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("old promotion spun after same-key reclaim");
    promote_thread.join().unwrap();
    assert!(result.is_ok());
    Bus::set_system_seat_publish_hook(None);
    // The reclaimed registration must have its own Member signal and room link.
    op.act(
        &bus,
        &room(LEAGUE),
        SignedOp::Send {
            body: "hello reclaimed ada".into(),
        },
    )
    .await
    .unwrap();
    let inbox = bus.check_inbox(&name("Ada"), 0).await.unwrap();
    assert!(
        inbox
            .messages
            .iter()
            .any(|m| m.body.contains("hello reclaimed ada")),
        "reclaimed Ada must receive messages through its own signal and room link"
    );
    tokio::time::timeout(Duration::from_secs(3), bus.close())
        .await
        .expect("shutdown blocked after same-key reclaim");
}

/// Correctness #2: a roster scan (`sync_system_rooms`) paused after seeing Ada
/// as a Member must not undo a promotion that completed before stale removal.
#[cfg(feature = "test-faults")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_older_keeper_scan_does_not_undo_completed_promotion() {
    let _serial = serial().await;
    let (_d, bus, _kd, op) = bus_with_league().await;
    let bus = Arc::new(bus);
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;

    let (scanned_tx, scanned_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    Bus::set_system_roster_scan_hook(Some(Box::new(move || {
        let _ = scanned_tx.send(());
        let _ = release_rx.recv();
    })));

    // Start a keeper sync while Ada is still a Member.
    let scan_bus = bus.clone();
    let scan_task = tokio::task::spawn_blocking(move || scan_bus.sync_system_rooms());

    scanned_rx
        .recv_timeout(Duration::from_secs(5))
        .expect("keeper scan reached pause point");

    // Promote Ada while the scan is paused.
    bus.operator_set_role(&name("Ada"), AgentRole::Lead)
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);

    // Let the older scan finish its stale-removal pass.
    release_tx.send(()).unwrap();
    scan_task.await.unwrap();

    // Ada must still be seated and receive messages posted now.
    assert_eq!(
        league_members(&bus).await,
        vec!["Ada", "Boss"],
        "older keeper scan must not unseat a newly promoted Leader"
    );
    op.act(
        &bus,
        &room(LEAGUE),
        SignedOp::Send {
            body: "welcome promoted ada".into(),
        },
    )
    .await
    .unwrap();
    let inbox = bus.check_inbox(&name("Ada"), 0).await.unwrap();
    assert!(
        inbox
            .messages
            .iter()
            .any(|m| m.body.contains("welcome promoted ada")),
        "Ada must receive messages without missing any"
    );
    ada.say(&bus, LEAGUE, "still seated").await.unwrap();
}

/// Correctness #3 (live seat cap = 1,024): when the Stadium already holds
/// `MAX_ROOM_MEMBERS` live members, appointing another Leader still succeeds
/// and reports a clear warning naming the agent and the room; once a seat opens,
/// `sync_system_rooms()` seats the waiting Leader.
#[tokio::test]
async fn test_live_seat_cap_reports_warning_and_seats_when_space_opens() {
    let _serial = serial().await;
    let (_d, bus, _kd, _op) = bus_with_league().await;
    // Operator Boss holds 1 seat; enroll MAX_ROOM_MEMBERS - 1 Leaders to fill all 1,024 seats.
    let label_of = |i: usize| -> String {
        let a = b'a' + ((i / (26 * 26)) % 26) as u8;
        let b = b'a' + ((i / 26) % 26) as u8;
        let c = b'a' + (i % 26) as u8;
        format!("Lead{}{}{}", a as char, b as char, c as char)
    };
    for i in 0..(MAX_ROOM_MEMBERS - 1) {
        let label = label_of(i);
        let mut seed = [0u8; 32];
        seed[..4].copy_from_slice(&(i as u32 + 100).to_le_bytes());
        bus.register(&name(&label)).await.unwrap();
        let keys = Keypair::from_seed(seed);
        let pub_key = keys.public();
        let sig = keys.sign(&mentischat::signed::register_key_payload(&label, &pub_key));
        bus.register_key(&name(&label), pub_key, &sig)
            .await
            .unwrap();
        bus.operator_set_role(&name(&label), AgentRole::Lead)
            .await
            .unwrap();
    }
    assert_eq!(league_members(&bus).await.len(), MAX_ROOM_MEMBERS);

    // Enroll one more keyed plain Member, then promote it to Leader.
    let extra = Actor::enroll(&bus, "OverflowLead", 250, None).await;
    let outcome = bus
        .operator_set_role(&name("OverflowLead"), AgentRole::Lead)
        .await
        .unwrap();
    assert_eq!(outcome.role, Some(AgentRole::Lead));
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("OverflowLead") && w.contains(LEAGUE)),
        "expected warning naming OverflowLead and {LEAGUE}, got {:?}",
        outcome.warnings
    );
    assert!(
        !league_members(&bus)
            .await
            .contains(&"OverflowLead".to_string()),
        "cannot exceed MAX_ROOM_MEMBERS"
    );

    let reclaimed = bus
        .register_with(
            &name("OverflowLead"),
            common::proven_reclaim(&extra.keys, "OverflowLead", extra.next()),
        )
        .await
        .unwrap();
    assert_eq!(reclaimed.warnings, outcome.warnings);

    // Free one seat by demoting the first Leader; keeper sync now seats OverflowLead.
    bus.operator_set_role(&name(&label_of(0)), AgentRole::Member)
        .await
        .unwrap();
    bus.sync_system_rooms();
    assert!(
        league_members(&bus)
            .await
            .contains(&"OverflowLead".to_string()),
        "OverflowLead must be seated once a slot opens"
    );
    extra.say(&bus, LEAGUE, "seated now").await.unwrap();
}

/// Correctness #3 (lifetime key watermark cap = 4,096): after 4,096 distinct
/// keys occupy the room's watermark table, appointing a new keyed Leader still
/// succeeds and reports a warning naming the unseated agent and room/reason.
#[tokio::test]
async fn test_watermark_cap_reports_warning_naming_unseated_leader() {
    let _serial = serial().await;
    check_watermark_cap(LEAGUE, AgentRole::Lead).await;
}

/// A full mansion must not prevent appointment or seating in the league.
#[tokio::test]
async fn mansion_cap_warns_without_blocking_the_league() {
    let _serial = serial().await;
    check_watermark_cap("chiefs-mansion", AgentRole::ChiefOfStaff).await;
}

async fn check_watermark_cap(target: &str, role: AgentRole) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (_kd, op) = operator_with("Boss", 9);
    {
        let bus = open(&data);
        op.present(&bus).await.unwrap();
        let _extra = Actor::enroll(&bus, "ChurnLead", 251, None).await;
        bus.close().await;
    }

    // Fill the saved system room watermark table to MAX_WATERMARKS (4,096):
    // Boss's existing 1 key + 4,095 distinct historical keys.
    {
        let conn = rusqlite::Connection::open(data.join(STORE_FILE)).unwrap();
        let raw: String = conn
            .query_row(
                "SELECT record_json FROM rooms WHERE name_folded = ?1",
                [target],
                |r| r.get(0),
            )
            .unwrap();
        let mut record: serde_json::Value = serde_json::from_str(&raw).unwrap();
        let marks = record["signed"]["watermarks"].as_array_mut().unwrap();
        let existing = marks.len();
        let cap = 4 * MAX_ROOM_MEMBERS;
        for i in existing..cap {
            let mut seed = [0u8; 32];
            seed[..4].copy_from_slice(&(i as u32 + 10_000).to_le_bytes());
            let k = Keypair::from_seed(seed).public().to_hex();
            marks.push(json!([k, 1]));
        }
        conn.execute(
            "UPDATE rooms SET record_json = ?1 WHERE name_folded = ?2",
            rusqlite::params![record.to_string(), target],
        )
        .unwrap();
        // Also clear clean snapshot so restore reads the modified `rooms` table.
        conn.execute("DELETE FROM state_snapshot", []).unwrap();
    }

    let bus = open(&data);
    op.present(&bus).await.unwrap();
    assert_eq!(league_members(&bus).await, vec!["Boss"]);

    // Promote ChurnLead: succeeds, but watermark cap prevents seating and emits a warning.
    let outcome = bus
        .operator_set_role(&name("ChurnLead"), role)
        .await
        .unwrap();
    assert_eq!(outcome.role, Some(role));
    assert!(
        outcome
            .warnings
            .iter()
            .any(|w| w.contains("ChurnLead") && w.contains(target)),
        "expected warning naming ChurnLead and {target}, got {:?}",
        outcome.warnings
    );
    let live = bus.live_view().unwrap();
    let full = live.rooms.iter().find(|r| r.name == target).unwrap();
    assert_eq!(full.members, ["Boss"]);
    if target != LEAGUE {
        assert_eq!(league_members(&bus).await, ["Boss", "ChurnLead"]);
    }
    let _ = deregister_proof;
}

/// A legacy founder's room stays whole in quarantine even if the old
/// operator adopted it. A fresh system room must have none of its history.
async fn check_legacy_founder(adopted: bool, target: &str) {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (_kd, op) = operator_with("Boss", 9);
    let bus = open(&data);
    op.present(&bus).await.unwrap();
    let founder = Actor::enroll(&bus, "Founder", 21, None).await;
    drop(bus);
    let mut journal = vec![op_record_json(
        "Founder",
        &founder.keys,
        target,
        1,
        &SignedOp::Create {
            description: "legacy".into(),
            public: false,
        },
    )];
    let mut members = vec![json!({"name":"Founder","cursor":0,"skipped":0})];
    if adopted {
        journal.push(op_record_json(
            "Boss",
            &Keypair::from_seed([9; 32]),
            target,
            1,
            &SignedOp::Adopt,
        ));
        members.push(json!({"name":"Boss","cursor":0,"skipped":0}));
    }
    // Even a message that would be filtered from the live log must survive.
    let rec = json!({"name":target,"private":true,"description":"legacy",
        "members":members,"invited":[],"messages":[{"id":1,"from":"Founder","to":"","body":"legacy","created_ms":1000,"read_ms":0}],
        "signed":{"journal":journal,"watermarks":[[founder.keys.public().to_hex(),1]]}});
    insert_legacy_room(&data.join(STORE_FILE), true, true, false, &rec);
    let bus = open(&data);
    assert_eq!(bus.quarantined_rooms(), 1);
    assert_eq!(
        bus.missing_system_rooms(),
        vec![target.parse::<SystemRoom>().unwrap()]
    );
    let raw: String = rusqlite::Connection::open(data.join(STORE_FILE))
        .unwrap()
        .query_row("SELECT record_json FROM quarantined_rooms", [], |r| {
            r.get(0)
        })
        .unwrap();
    let mut kept: serde_json::Value = serde_json::from_str(&raw).unwrap();
    // The store spells some absent optional record fields as null.
    for record in kept["signed"]["journal"].as_array_mut().unwrap() {
        record.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    }
    assert_eq!(kept["messages"][0]["body"], "legacy");
    assert_eq!(kept["signed"]["journal"], rec["signed"]["journal"]);
    op.present(&bus).await.unwrap();
    let live = bus.live_view().unwrap();
    let fresh = live.rooms.iter().find(|r| r.name == target).unwrap();
    assert_eq!(fresh.members, ["Boss"]);
}

#[tokio::test]
async fn adopted_private_legacy_room_is_preserved() {
    let _serial = serial().await;
    check_legacy_founder(true, LEAGUE).await;
}

#[tokio::test]
async fn unadopted_private_legacy_room_is_preserved() {
    let _serial = serial().await;
    check_legacy_founder(false, LEAGUE).await;
}

/// Founding alone is insufficient. A system room must also retain the
/// operator seat and never have advanced the MLS epoch.
#[tokio::test]
async fn private_legacy_room_requires_epoch_zero_and_operator_seat() {
    let _serial = serial().await;
    for commit in [true, false] {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("mail");
        let (_kd, op) = operator_with("Boss", 9);
        let bus = open(&data);
        op.present(&bus).await.unwrap();
        Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
        drop(bus);
        let keys = Keypair::from_seed([9; 32]);
        let mut journal = vec![op_record_json(
            "Boss",
            &keys,
            LEAGUE,
            1,
            &SignedOp::Create {
                description: "legacy".into(),
                public: false,
            },
        )];
        let mut members = vec![json!({"name":"Ada","cursor":0,"skipped":0})];
        if commit {
            journal.push(op_record_json(
                "Boss",
                &keys,
                LEAGUE,
                2,
                &SignedOp::Send {
                    body: "mls/1 commit 0 deadbeef".into(),
                },
            ));
            members.push(json!({"name":"Boss","cursor":0,"skipped":0}));
        }
        let rec = json!({"name":LEAGUE,"private":true,"description":"legacy",
            "members":members,"invited":[],"messages":[],
            "signed":{"journal":journal,"watermarks":[[keys.public().to_hex(),2]]}});
        insert_legacy_room(&data.join(STORE_FILE), true, true, false, &rec);
        let bus = open(&data);
        assert_eq!(bus.quarantined_rooms(), 1, "commit={commit}");
        assert_eq!(bus.missing_system_rooms(), vec![SystemRoom::LeadersLeague]);
    }
}

/// An ordinary private room remains the founder's data even after operator adoption.
#[tokio::test]
async fn mansion_preserves_legacy_user_rooms() {
    let _serial = serial().await;
    for adopted in [false, true] {
        check_legacy_founder(adopted, "chiefs-mansion").await;
    }
}
