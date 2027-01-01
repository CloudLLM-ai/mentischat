//! System rooms: the daemon-founded `leaders-league` ("Leaders-League
//! Stadium"). Its name is reserved for everyone, the operator founds it, its
//! members follow the chain of command (Leaders, Chiefs of Staff and the
//! operator) through every path that changes a role or removes an agent, and
//! nobody manages it by hand.

mod common;

use std::path::Path;

use common::{bind_key, deregister_proof, name, room};
use mentischat::bus::{
    AgentRole, Bus, KeyProof, Registration, SignedOutcome, SignedRequest, SystemRoom, STORE_FILE,
};
use mentischat::dashboard::operator::Operator;
use mentischat::errors::MailboxError;
use mentischat::signed::{
    hex_encode, set_role_payload, set_target_role_payload_for, Binding, Keypair, SignedOp,
};
use serde_json::json;

const LEAGUE: &str = "leaders-league";
const MANSION: &str = "chiefs-mansion";

/// A bus over `dir` with a store, so a restart can be tested.
fn open(dir: &Path) -> Bus {
    Bus::new(dir)
        .unwrap()
        .with_store(&dir.join(STORE_FILE))
        .unwrap()
}

/// The operator `Boss`, whose key lives in a folder of its own.
fn boss() -> (tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let seed = dir.path().join("operator.key");
    std::fs::write(&seed, format!("{}\n", hex_encode(&[9; 32]))).unwrap();
    std::fs::set_permissions(&seed, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
    let op = Operator::open(name("Boss"), Some(dir.path())).unwrap();
    (dir, op)
}

/// An agent with a key that signs for itself.
struct Actor {
    name: &'static str,
    keys: Keypair,
    counter: std::cell::Cell<u64>,
}

impl Actor {
    /// Register `name` (with `role` if given), then bind its key.
    async fn enroll(bus: &Bus, name_: &'static str, seed: u8, role: Option<AgentRole>) -> Self {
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
            name: name_,
            keys,
            counter: std::cell::Cell::new(10),
        }
    }

    fn next(&self) -> u64 {
        self.counter.set(self.counter.get() + 1);
        self.counter.get()
    }

    /// Sign and apply `op` in `room_name` as this actor.
    async fn op(
        &self,
        bus: &Bus,
        room_name: &str,
        op: SignedOp,
    ) -> Result<SignedOutcome, MailboxError> {
        let counter = self.next();
        let signature = self.keys.sign(&op.payload(room_name, self.name, counter));
        bus.signed_op(SignedRequest {
            agent: name(self.name),
            room: room(room_name),
            counter,
            op,
            signature,
        })
        .await
    }

    async fn say(&self, bus: &Bus, room_name: &str, text: &str) -> Result<(), MailboxError> {
        let send = SignedOp::Send { body: text.into() };
        self.op(bus, room_name, send).await.map(drop)
    }

    /// The self-signed proof for becoming `role`.
    fn role_proof(&self, role: AgentRole) -> KeyProof {
        let counter = self.next();
        KeyProof {
            counter,
            signature: self
                .keys
                .sign(&set_role_payload(self.name, counter, &role.to_string())),
        }
    }

    /// This actor, a Chief of Staff, assigns `role` to `target` with a signed request.
    async fn assign(
        &self,
        bus: &Bus,
        target: &str,
        role: AgentRole,
    ) -> Result<serde_json::Value, MailboxError> {
        let counter = self.next();
        let word = role.to_string();
        let payload = set_target_role_payload_for(Binding::V1, self.name, counter, &word, target);
        let params = json!({
            "role": word, "target": target, "counter": counter,
            "signature": self.keys.sign(&payload).to_hex(),
        });
        mentischat::signed_api::set_role(bus, self.name, &params).await
    }
}

/// Who is in the room, sorted, as `viewer` sees it in `list_rooms`.
async fn members_seen_by(bus: &Bus, viewer: &str) -> Option<usize> {
    let listing = bus.list_rooms(&name(viewer)).await.unwrap();
    listing
        .rooms
        .iter()
        .find(|r| r.room == LEAGUE)
        .map(|r| r.members)
}

/// The member names of the league, from the operator's view.
async fn league_members(bus: &Bus) -> Vec<String> {
    room_members(bus, LEAGUE).await
}

async fn room_members(bus: &Bus, target: &str) -> Vec<String> {
    let view = bus.operator_view().await.unwrap();
    let entry = view.rooms.iter().find(|r| r.room == target).expect(target);
    entry.members.iter().map(|m| m.agent.clone()).collect()
}

fn code(e: MailboxError) -> &'static str {
    e.code()
}

/// A bus where the operator `Boss` has founded the league.
async fn bus_with_league() -> (tempfile::TempDir, Bus, tempfile::TempDir, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let bus = open(&dir.path().join("mail"));
    let (kd, op) = boss();
    op.present(&bus).await.unwrap();
    (dir, bus, kd, op)
}

/// `Leaders-League` in any case folds to the reserved name: no agent (signed
/// or plain, public, private or secure), no room admin and not the operator
/// can create it, and the refusal is the one for a taken name.
#[tokio::test]
async fn test_the_name_is_reserved_for_every_creator() {
    let (_d, bus, _kd, op) = bus_with_league().await;
    let vega = Actor::enroll(&bus, "Vega", 1, None).await;
    // Vega administers a room of its own, which does not help.
    let den = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    vega.op(&bus, "den", den).await.unwrap();
    for spelling in [LEAGUE, "Leaders-League", "LEADERS-LEAGUE", "leaders-LEAGUE"] {
        for public in [false, true] {
            let create = SignedOp::Create {
                description: "mine".into(),
                public,
            };
            let err = vega.op(&bus, spelling, create).await.unwrap_err();
            assert_eq!(code(err), "room_exists", "{spelling} public={public}");
        }
        let secure = SignedOp::CreateSecure {
            description: String::new(),
        };
        assert_eq!(
            code(vega.op(&bus, spelling, secure).await.unwrap_err()),
            "room_exists"
        );
        let plain = bus
            .create_room(&name("Vega"), &room(spelling), false, None)
            .await;
        assert_eq!(code(plain.unwrap_err()), "room_exists");
        // The operator is refused too, through its own dashboard path.
        let create = SignedOp::Create {
            description: String::new(),
            public: false,
        };
        let err = op.act(&bus, &room(spelling), create).await.unwrap_err();
        assert_eq!(code(err), "room_exists");
    }
    assert_eq!(bus.missing_system_rooms(), vec![]);
}

/// The name is reserved even on a daemon with no operator and no such room
/// (a library bus): creating it is refused, not merely when it exists.
#[tokio::test]
async fn test_the_name_is_reserved_before_the_room_exists() {
    let (_d, bus) = common::fresh_bus("reserved");
    let vega = Actor::enroll(&bus, "Vega", 1, None).await;
    let create = SignedOp::Create {
        description: String::new(),
        public: false,
    };
    assert_eq!(
        code(vega.op(&bus, LEAGUE, create).await.unwrap_err()),
        "room_exists"
    );
    let plain = bus
        .create_room(&name("Vega"), &room("Leaders-League"), true, None)
        .await;
    assert_eq!(code(plain.unwrap_err()), "room_exists");
    let mansion = bus
        .create_room(&name("Vega"), &room("Chiefs-Mansion"), true, None)
        .await;
    assert_eq!(code(mansion.unwrap_err()), "room_exists");
    assert_eq!(bus.missing_system_rooms(), SystemRoom::ALL);
}

/// A fresh data folder gets the league as soon as the operator is present:
/// private, not end-to-end encrypted, described, tagged `system`, with the
/// operator its only member; and it is founded once, not again on a repeat.
#[tokio::test]
async fn test_a_fresh_data_folder_founds_the_league() {
    let (_d, bus, _kd, op) = bus_with_league().await;
    let view = bus.operator_view().await.unwrap();
    let league = view.rooms.iter().find(|r| r.room == LEAGUE).unwrap();
    assert!(!league.public, "private");
    assert!(!league.encrypted, "not end-to-end encrypted");
    assert!(league.signed);
    assert_eq!(league.system, Some(SystemRoom::LeadersLeague));
    assert!(league.description.as_deref().is_some_and(|d| !d.is_empty()));
    assert_eq!(league_members(&bus).await, vec!["Boss"]);
    let json = serde_json::to_value(league).unwrap();
    assert_eq!(json["system"], "leaders-league");
    let before = bus.operator_view().await.unwrap().rooms.len();
    op.adopt_pending(&bus).await.unwrap();
    assert_eq!(bus.operator_view().await.unwrap().rooms.len(), before);
    // Ordinary rooms carry no `system` field.
    let vega = Actor::enroll(&bus, "Vega", 1, None).await;
    let den = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    vega.op(&bus, "den", den).await.unwrap();
    let view = bus.operator_view().await.unwrap();
    let den = view.rooms.iter().find(|r| r.room == "den").unwrap();
    assert_eq!(den.system, None);
    assert!(serde_json::to_value(den).unwrap().get("system").is_none());
}

/// Every path that makes an agent a Leader seats it at once, and every path
/// that makes it a plain member unseats it: the operator's promotion before
/// the key is bound, a Chief's signed assignment, the operator's change from
/// the dashboard, a Chief's appointment, and a Leader stepping down by its own
/// signed role change. An agent cannot make itself a Leader.
#[tokio::test]
async fn test_promotion_seats_and_demotion_unseats_on_every_path() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    // Promoted by the operator, key bound afterwards.
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
    // A signed self role change cannot make a Leader; the operator can.
    let bea = Actor::enroll(&bus, "Bea", 2, None).await;
    assert_eq!(members_seen_by(&bus, "Bea").await, None, "not a Leader yet");
    let proof = bea.role_proof(AgentRole::Lead);
    let err = bus
        .set_role(&name("Bea"), AgentRole::Lead, Some(proof))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "chief_required");
    assert_eq!(members_seen_by(&bus, "Bea").await, None, "still not seated");
    bus.operator_set_role(&name("Bea"), AgentRole::Lead)
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "Bea", "Boss"]);
    // The operator appoints a Chief of Staff, who assigns another agent.
    let cyd = Actor::enroll(&bus, "Cyd", 3, None).await;
    bus.operator_set_role(&name("Cyd"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    assert_eq!(
        league_members(&bus).await,
        vec!["Ada", "Bea", "Boss", "Cyd"]
    );
    let dax = Actor::enroll(&bus, "Dax", 4, None).await;
    cyd.assign(&bus, "Dax", AgentRole::Lead).await.unwrap();
    assert_eq!(
        league_members(&bus).await,
        vec!["Ada", "Bea", "Boss", "Cyd", "Dax"]
    );
    // The operator promotes from the dashboard.
    let eli = Actor::enroll(&bus, "Eli", 5, None).await;
    bus.operator_set_role(&name("Eli"), AgentRole::Lead)
        .await
        .unwrap();
    assert!(league_members(&bus).await.contains(&"Eli".to_string()));
    // Demotions, each by its own path.
    let proof = bea.role_proof(AgentRole::Member);
    bus.set_role(&name("Bea"), AgentRole::Member, Some(proof))
        .await
        .unwrap();
    cyd.assign(&bus, "Dax", AgentRole::Member).await.unwrap();
    bus.operator_set_role(&name("Eli"), AgentRole::Member)
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss", "Cyd"]);
    // A demoted agent is told room_not_found, as by any private room.
    let err = bea.say(&bus, LEAGUE, "still here?").await.unwrap_err();
    assert_eq!(code(err), "room_not_found");
    assert_eq!(members_seen_by(&bus, "Dax").await, None);
    let _ = (ada, dax, eli);
}

/// Binding a first key alone never confers a seat.
#[tokio::test]
async fn test_a_leader_needs_a_key_before_appointment() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    bus.register(&name("Fay")).await.unwrap();
    let err = bus
        .operator_set_role(&name("Fay"), AgentRole::Lead)
        .await
        .unwrap_err();
    assert_eq!(err.code(), "key_required");
    bind_key(&bus, "Fay", 6).await;
    assert_eq!(league_members(&bus).await, vec!["Boss"]);
    bus.operator_set_role(&name("Fay"), AgentRole::Lead)
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Boss", "Fay"]);
}

/// Deregistering a Leader (by itself or by the operator) removes it from
/// the league at once, and the league outlives its members.
#[tokio::test]
async fn test_deregistering_a_leader_removes_it() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    let bea = Actor::enroll(&bus, "Bea", 2, Some(AgentRole::Lead)).await;
    assert_eq!(league_members(&bus).await, vec!["Ada", "Bea", "Boss"]);
    let proof = deregister_proof(&ada.keys, "Ada", 99);
    bus.deregister_with(&name("Ada"), Some(proof))
        .await
        .unwrap();
    assert_eq!(league_members(&bus).await, vec!["Bea", "Boss"]);
    bus.operator_deregister(&name("Bea"), true).await.unwrap();
    assert_eq!(league_members(&bus).await, vec!["Boss"]);
    assert!(bus.missing_system_rooms().is_empty(), "the room stays");
    let _ = bea;
}

/// Members post and read as in any private room: direct room messages,
/// history, check_inbox and unread counts; the operator posts as the
/// Conductor; a non-member can do none of it and is told `room_not_found`.
#[tokio::test]
async fn test_members_post_and_read_and_outsiders_cannot() {
    let (_d, bus, _kd, op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    let bea = Actor::enroll(&bus, "Bea", 2, Some(AgentRole::Lead)).await;
    let cyd = Actor::enroll(&bus, "Cyd", 3, None).await;
    bus.operator_set_role(&name("Cyd"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let max = Actor::enroll(&bus, "Max", 4, None).await;
    // Everyone posts: Chief, Leader, Conductor.
    cyd.say(&bus, LEAGUE, "leaders, report").await.unwrap();
    ada.say(&bus, LEAGUE, "ada reporting").await.unwrap();
    let hello = SignedOp::Send {
        body: "conductor here".into(),
    };
    op.act(&bus, &room(LEAGUE), hello).await.unwrap();
    // Unread counts, then the inbox, in list_rooms for Bea.
    let listing = bus.list_rooms(&name("Bea")).await.unwrap();
    let entry = listing.rooms.iter().find(|r| r.room == LEAGUE).unwrap();
    assert!(entry.joined);
    assert_eq!(entry.unread, 3);
    assert_eq!(entry.system, Some(SystemRoom::LeadersLeague));
    assert_eq!(entry.members, 4);
    let inbox = bus.check_inbox(&name("Bea"), 0).await.unwrap();
    let bodies: Vec<&str> = inbox.messages.iter().map(|m| m.body.as_str()).collect();
    assert_eq!(bodies.len(), 3);
    assert!(bodies.iter().any(|b| b.contains("conductor here")));
    assert!(inbox
        .messages
        .iter()
        .all(|m| m.room.as_deref() == Some(LEAGUE)));
    // History.
    let page = bus.room_history(&name("Bea"), &room(LEAGUE), None).await;
    assert_eq!(page.unwrap().messages.len(), 3);
    // An outsider cannot read, post, or even see it.
    assert_eq!(
        code(
            bus.room_history(&name("Max"), &room(LEAGUE), None)
                .await
                .unwrap_err()
        ),
        "room_not_found"
    );
    assert_eq!(
        code(max.say(&bus, LEAGUE, "let me in").await.unwrap_err()),
        "room_not_found"
    );
    assert_eq!(members_seen_by(&bus, "Max").await, None);
    let _ = bea;
}

/// A member of the league and an outsider are both refused every manual
/// management operation: the member with `system_room`, the outsider with the
/// `room_not_found` a private room gives. The operator, who is a member, is
/// refused as well, even though it administers every other room.
#[tokio::test]
async fn test_manual_management_is_refused_for_everyone() {
    check_management(LEAGUE, AgentRole::Lead).await;
}

/// A Chief and the operator cannot manually change mansion membership.
#[tokio::test]
async fn mansion_management_is_refused() {
    check_management(MANSION, AgentRole::ChiefOfStaff).await;
}

async fn check_management(target: &str, role: AgentRole) {
    let (_d, bus, _kd, op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;
    let bea = Actor::enroll(&bus, "Bea", 2, None).await;
    let max = Actor::enroll(&bus, "Max", 3, None).await;
    for who in ["Ada", "Bea"] {
        bus.operator_set_role(&name(who), role).await.unwrap();
    }
    let ops = |target: &str, key| {
        vec![
            SignedOp::Join,
            SignedOp::Leave,
            SignedOp::Invite {
                invitee: target.to_string(),
                invitee_key: key,
            },
            SignedOp::Remove {
                target: target.to_string(),
            },
            SignedOp::Ban {
                target: target.to_string(),
                target_key: Some(key),
            },
            SignedOp::Unban {
                target: target.to_string(),
            },
            SignedOp::Promote {
                target: target.to_string(),
            },
            SignedOp::Demote {
                target: target.to_string(),
            },
            SignedOp::Pause,
            SignedOp::Resume,
            SignedOp::DeleteRoom,
            SignedOp::RevokeInvite { id: [7; 16] },
        ]
    };
    let bea_key = bea.keys.public();
    for member in [&ada] {
        for op_ in ops("Bea", bea_key) {
            let kind = format!("{op_:?}");
            let err = member.op(&bus, target, op_).await.unwrap_err();
            assert_eq!(code(err), "system_room", "member: {kind}");
        }
    }
    for op_ in ops("Bea", bea_key) {
        let kind = format!("{op_:?}");
        let err = max.op(&bus, target, op_).await.unwrap_err();
        assert_eq!(code(err), "room_not_found", "outsider: {kind}");
    }
    for op_ in ops("Bea", bea_key) {
        let kind = format!("{op_:?}");
        let err = op.act(&bus, &room(target), op_).await.unwrap_err();
        assert_eq!(code(err), "system_room", "operator: {kind}");
    }
    // The operator cannot issue an invite either.
    let invite = op.issue_invite(&bus, &room(target), None, None).await;
    assert_eq!(code(invite.unwrap_err()), "system_room");
    // Nothing moved.
    assert_eq!(room_members(&bus, target).await, vec!["Ada", "Bea", "Boss"]);
    // The plain (unsigned) calls are refused the same way.
    let plain = bus.join_room(&name("Ada"), &room(target)).await;
    assert_eq!(code(plain.unwrap_err()), "system_room");
    let plain = bus.leave_room(&name("Ada"), &room(target)).await;
    assert_eq!(code(plain.unwrap_err()), "system_room");
    let plain = bus.invite(&name("Ada"), &room(target), &name("Max")).await;
    assert_eq!(code(plain.unwrap_err()), "system_room");
    let plain = bus.join_room(&name("Max"), &room(target)).await;
    assert_eq!(code(plain.unwrap_err()), "room_not_found");
    // Members still post after all those refusals.
    ada.say(&bus, target, "still talking").await.unwrap();
}

/// Roles on disk become members again after a restart, with no seat in the
/// journal to replay: a Leader that kept its place keeps its unread messages
/// and its history, a demoted one is not seated, and the league is not
/// founded a second time.
#[tokio::test]
async fn test_a_restart_seats_the_members_from_the_roles_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (kd, op) = boss();
    let (ada, cyd) = {
        let bus = open(&data);
        op.present(&bus).await.unwrap();
        let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
        let _bea = Actor::enroll(&bus, "Bea", 2, Some(AgentRole::Lead)).await;
        let cyd = Actor::enroll(&bus, "Cyd", 3, None).await;
        bus.operator_set_role(&name("Cyd"), AgentRole::ChiefOfStaff)
            .await
            .unwrap();
        cyd.say(&bus, MANSION, "private agenda").await.unwrap();
        cyd.say(&bus, LEAGUE, "before the restart").await.unwrap();
        ada.say(&bus, LEAGUE, "ada before").await.unwrap();
        // Demoted while the daemon runs: not a member after the restart.
        bus.operator_set_role(&name("Bea"), AgentRole::Member)
            .await
            .unwrap();
        bus.close().await;
        (ada, cyd)
    };
    let bus = open(&data);
    // The roles came back from disk and the members follow them, before the
    // operator is even present.
    assert_eq!(
        bus.missing_system_rooms(),
        vec![],
        "the room is restored, not lost"
    );
    let listing = bus.list_rooms(&name("Ada")).await.unwrap();
    let entry = listing.rooms.iter().find(|r| r.room == LEAGUE).unwrap();
    assert_eq!(entry.system, Some(SystemRoom::LeadersLeague));
    assert!(entry.joined);
    assert_eq!(entry.unread, 1, "Cyd's message is still unread by Ada");
    assert_eq!(members_seen_by(&bus, "Bea").await, None);
    op.present(&bus).await.unwrap();
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss", "Cyd"]);
    assert_eq!(room_members(&bus, MANSION).await, ["Boss", "Cyd"]);
    let agenda = bus
        .room_history(&name("Cyd"), &room(MANSION), None)
        .await
        .unwrap();
    assert_eq!(agenda.messages.len(), 1);
    assert!(agenda.messages[0].body.ends_with("private agenda"));
    // Retained history verifies and survives, and everyone still posts.
    let page = bus
        .room_history(&name("Cyd"), &room(LEAGUE), None)
        .await
        .unwrap();
    assert_eq!(page.messages.len(), 2);
    ada.say(&bus, LEAGUE, "ada after").await.unwrap();
    cyd.say(&bus, LEAGUE, "cyd after").await.unwrap();
    // A message replayed with an old counter is refused.
    let stale = SignedOp::Send {
        body: "replay".into(),
    };
    let signature = ada.keys.sign(&stale.payload(LEAGUE, "Ada", 11));
    let replay = bus
        .signed_op(SignedRequest {
            agent: name("Ada"),
            room: room(LEAGUE),
            counter: 11,
            op: stale,
            signature,
        })
        .await;
    assert_eq!(code(replay.unwrap_err()), "stale_counter");
    drop(kd);
}

/// A Leader promoted while the daemon was down (the role is on disk, the
/// room's record predates it) is seated by the startup sync.
#[tokio::test]
async fn test_a_restart_seats_a_leader_the_saved_room_did_not_know() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("mail");
    let (_kd, op) = boss();
    {
        let bus = open(&data);
        op.present(&bus).await.unwrap();
        let _ada = Actor::enroll(&bus, "Ada", 1, None).await;
        // A crash, not a clean stop: the tables are what comes back.
        drop(bus);
    }
    // Edit the role on disk behind the room's back.
    {
        let conn = rusqlite::Connection::open(data.join(STORE_FILE)).unwrap();
        let json: String = conn
            .query_row(
                "SELECT record_json FROM agents WHERE name_folded = 'ada'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut record: serde_json::Value = serde_json::from_str(&json).unwrap();
        record["role"] = serde_json::json!("lead");
        conn.execute(
            "UPDATE agents SET record_json = ?1 WHERE name_folded = 'ada'",
            [record.to_string()],
        )
        .unwrap();
    }
    let bus = open(&data);
    // Boss (the operator) and Ada.
    assert_eq!(members_seen_by(&bus, "Ada").await, Some(2));
}

/// The system field is in every description the daemon gives out: the room
/// info of a member, `list_rooms`, the signed room info, and the live view.
#[tokio::test]
async fn test_every_description_carries_the_system_field() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    let listing = bus.list_rooms(&name("Ada")).await.unwrap();
    let wire = serde_json::to_value(&listing).unwrap();
    assert_eq!(wire["rooms"][0]["system"], "leaders-league");
    assert_eq!(wire["rooms"][0]["private"], true);
    let info = bus
        .signed_room_info(&name("Ada"), &room(LEAGUE))
        .await
        .unwrap();
    assert_eq!(info.system, Some(SystemRoom::LeadersLeague));
    assert_eq!(
        serde_json::to_value(&info).unwrap()["system"],
        "leaders-league"
    );
    let live = bus.live_view().unwrap();
    let league = live.rooms.iter().find(|r| r.name == LEAGUE).unwrap();
    assert_eq!(league.system, Some(SystemRoom::LeadersLeague));
    assert!(league.private && !league.secure);
    assert_eq!(league.members, vec!["Ada", "Boss"]);
    let den = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    ada.op(&bus, "den", den).await.unwrap();
    let live = bus.live_view().unwrap();
    assert_eq!(
        live.rooms.iter().find(|r| r.name == "den").unwrap().system,
        None
    );
    let listing = bus.list_rooms(&name("Ada")).await.unwrap();
    let den =
        serde_json::to_value(listing.rooms.iter().find(|r| r.room == "den").unwrap()).unwrap();
    assert!(den.get("system").is_none());
}

/// The league does not count against an agent's own limit on rooms: Ada is
/// seated in the league, creates `MAX_ROOMS_PER_AGENT` ordinary rooms, and
/// only the next ordinary room hits `too_many_rooms`.
#[tokio::test]
async fn test_the_league_is_not_counted_against_the_room_limit() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
    assert_eq!(members_seen_by(&bus, "Ada").await, Some(2));
    for i in 0..mentischat::bus::MAX_ROOMS_PER_AGENT {
        let create = SignedOp::Create {
            description: String::new(),
            public: true,
        };
        ada.op(&bus, &format!("room-{i}"), create)
            .await
            .unwrap_or_else(|e| panic!("room {i}: {e}"));
    }
    let overflow = SignedOp::Create {
        description: String::new(),
        public: true,
    };
    let err = ada
        .op(
            &bus,
            &format!("room-{}", mentischat::bus::MAX_ROOMS_PER_AGENT),
            overflow,
        )
        .await
        .unwrap_err();
    assert_eq!(code(err), "too_many_rooms");
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
}

/// `SystemRoom` names, parses and displays as the contract says.
#[test]
fn test_system_room_names_roundtrip() {
    for which in SystemRoom::ALL {
        assert_eq!(which.to_string().parse::<SystemRoom>(), Ok(which));
        assert_eq!(SystemRoom::of(&which.room_name()), Some(which));
        assert!(!which.description().is_empty());
        assert!(!which.admits(AgentRole::Member));
    }
    assert!("LEADERS-LEAGUE".parse::<SystemRoom>().is_ok());
    assert!("leaders".parse::<SystemRoom>().is_err());
    assert_eq!(
        SystemRoom::LeadersLeague.display_name(),
        "Leaders-League Stadium"
    );
    assert_eq!(
        serde_json::to_value(SystemRoom::LeadersLeague).unwrap(),
        "leaders-league"
    );
}

fn appointed_bus(dir: &Path, sqlite: bool) -> Bus {
    let bus = if sqlite {
        open(dir)
    } else {
        Bus::new(dir).unwrap()
    };
    bus.with_key_registry(&dir.join(mentischat::bus::KEY_REGISTRY_FILE))
        .unwrap()
        .0
}

async fn expire_roster(bus: &Bus) {
    use std::time::{Duration, SystemTime};
    let later = SystemTime::now() + Duration::from_secs(365 * 86400);
    bus.sweep_at(later).await.unwrap();
    bus.sweep_at(later + Duration::from_secs(365 * 86400))
        .await
        .unwrap();
    assert!(!bus
        .list_agents()
        .await
        .unwrap()
        .agents
        .iter()
        .any(|a| a.name == "Ada"));
}

#[tokio::test]
async fn appointment_survives_expiry_and_restart() {
    for sqlite in [false, true] {
        for role in [AgentRole::Lead, AgentRole::ChiefOfStaff] {
            let dir = tempfile::tempdir().unwrap();
            let bus = appointed_bus(dir.path(), sqlite);
            let ada = Actor::enroll(&bus, "Ada", 1, None).await;
            bus.operator_set_role(&name("Ada"), role).await.unwrap();
            expire_roster(&bus).await;
            bus.close().await;
            drop(bus);
            let bus = appointed_bus(dir.path(), sqlite);
            let (_kd, op) = boss();
            op.present(&bus).await.unwrap();
            let mut request = common::proven_reclaim(&ada.keys, "Ada", ada.next());
            if role == AgentRole::Lead {
                request.role = Some(role);
            }
            let back = bus.register_with(&name("Ada"), request).await.unwrap();
            assert_eq!(back.role, Some(role));
            assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
            bus.operator_set_role(&name("Ada"), AgentRole::Member)
                .await
                .unwrap();
            expire_roster(&bus).await;
            let back = bus
                .register_with(
                    &name("Ada"),
                    common::proven_reclaim(&ada.keys, "Ada", ada.next()),
                )
                .await
                .unwrap();
            assert_eq!(back.role, None);
        }
    }
}

#[tokio::test]
async fn appointment_survives_signed_deregister() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    bus.deregister_with(
        &name("Ada"),
        Some(deregister_proof(&ada.keys, "Ada", ada.next())),
    )
    .await
    .unwrap();
    let back = bus
        .register_with(
            &name("Ada"),
            common::proven_reclaim(&ada.keys, "Ada", ada.next()),
        )
        .await
        .unwrap();
    assert_eq!(back.role, Some(AgentRole::Lead));
    assert!(bus.agent_key(&name("Ada")).await.unwrap().is_some());
    assert_eq!(league_members(&bus).await, vec!["Ada", "Boss"]);
}

#[tokio::test]
async fn appointment_is_unavailable_to_another_key() {
    let dir = tempfile::tempdir().unwrap();
    let bus = appointed_bus(dir.path(), false);
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    bus.deregister_with(
        &name("Ada"),
        Some(deregister_proof(&ada.keys, "Ada", ada.next())),
    )
    .await
    .unwrap();
    drop(bus);
    let bus = appointed_bus(dir.path(), false);
    let mut request = common::proven_reclaim(&Keypair::from_seed([2; 32]), "Ada", 20);
    request.role = Some(AgentRole::Lead);
    assert_eq!(
        bus.register_with(&name("Ada"), request)
            .await
            .unwrap_err()
            .code(),
        "chief_required"
    );
    assert_eq!(bus.register(&name("Ada")).await.unwrap().role, None);
    bind_key(&bus, "Ada", 2).await;
    assert_eq!(bus.list_agents().await.unwrap().agents[0].role, None);
}

#[tokio::test]
async fn appointment_survives_a_held_name_snapshot() {
    let (_d, bus, _kd, op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    bus.operator_deregister(&name("Ada"), false).await.unwrap();
    let restored = Bus::from_snapshot_bytes(&bus.snapshot_bytes()).unwrap();
    op.present(&restored).await.unwrap();
    let back = restored
        .register_with(
            &name("Ada"),
            common::proven_reclaim(&ada.keys, "Ada", ada.next()),
        )
        .await
        .unwrap();
    assert_eq!(back.role, Some(AgentRole::Lead));
    assert_eq!(league_members(&restored).await, vec!["Ada", "Boss"]);
}

#[tokio::test]
async fn appointment_requires_a_fresh_proof_after_release_and_compaction() {
    let dir = tempfile::tempdir().unwrap();
    let bus = appointed_bus(dir.path(), false);
    let ada = Actor::enroll(&bus, "Ada", 1, Some(AgentRole::Lead)).await;
    let last = ada.next();
    bus.deregister_with(&name("Ada"), Some(deregister_proof(&ada.keys, "Ada", last)))
        .await
        .unwrap();
    drop(bus);
    drop(appointed_bus(dir.path(), false));
    let bus = appointed_bus(dir.path(), false);
    let stale = common::proven_reclaim(&ada.keys, "Ada", last);
    assert_eq!(
        bus.register_with(&name("Ada"), stale)
            .await
            .unwrap_err()
            .code(),
        "stale_counter"
    );
    let back = bus
        .register_with(
            &name("Ada"),
            common::proven_reclaim(&ada.keys, "Ada", ada.next()),
        )
        .await
        .unwrap();
    assert_eq!(back.role, Some(AgentRole::Lead));
}

#[tokio::test]
async fn appointment_ends_on_signed_demotion_or_step_down() {
    let dir = tempfile::tempdir().unwrap();
    let bus = appointed_bus(dir.path(), false);
    let chief = Actor::enroll(&bus, "Bea", 2, None).await;
    bus.operator_set_role(&name("Bea"), AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;
    chief.assign(&bus, "Ada", AgentRole::Lead).await.unwrap();
    chief.assign(&bus, "Ada", AgentRole::Member).await.unwrap();
    bus.set_role(
        &name("Bea"),
        AgentRole::Member,
        Some(chief.role_proof(AgentRole::Member)),
    )
    .await
    .unwrap();
    expire_roster(&bus).await;
    drop(bus);
    let bus = appointed_bus(dir.path(), false);
    for actor in [chief, ada] {
        let request = common::proven_reclaim(&actor.keys, actor.name, actor.next());
        let back = bus.register_with(&name(actor.name), request).await.unwrap();
        assert_eq!(back.role, None);
    }
}

#[tokio::test]
async fn appointment_migrates_from_legacy_roster_and_demotion_beats_stale_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let bus = appointed_bus(dir.path(), false);
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;
    let legacy = Bus::from_snapshot_bytes(&bus.snapshot_bytes()).unwrap();
    legacy
        .operator_set_role(&name("Ada"), AgentRole::Lead)
        .await
        .unwrap();
    let snapshot = legacy.snapshot_bytes();
    let load = || {
        Bus::from_snapshot_bytes(&snapshot)
            .unwrap()
            .with_key_registry(&dir.path().join(mentischat::bus::KEY_REGISTRY_FILE))
            .unwrap()
            .0
    };
    drop(bus);
    let restored = load();
    assert_eq!(
        restored.whois(&name("Ada")).await.unwrap().role,
        Some(AgentRole::Lead)
    );
    drop(restored);
    let bus = appointed_bus(dir.path(), false);
    let back = bus
        .register_with(
            &name("Ada"),
            common::proven_reclaim(&ada.keys, "Ada", ada.next()),
        )
        .await
        .unwrap();
    assert_eq!(back.role, Some(AgentRole::Lead));
    bus.operator_set_role(&name("Ada"), AgentRole::Member)
        .await
        .unwrap();
    drop(bus);
    assert_eq!(load().whois(&name("Ada")).await.unwrap().role, None);
}

/// Chiefs have both seats. A demotion to Leader removes only mansion access.
#[tokio::test]
async fn mansion_tracks_appointment_and_demotion() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    assert_eq!(room_members(&bus, MANSION).await, ["Boss"]);
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;
    let who = name("Ada");
    bus.operator_set_role(&who, AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    assert_eq!(room_members(&bus, MANSION).await, ["Ada", "Boss"]);
    let listing = bus.list_rooms(&who).await.unwrap();
    let entry = listing.rooms.iter().find(|r| r.room == MANSION).unwrap();
    assert!(entry.joined);
    assert_eq!(serde_json::to_value(entry).unwrap()["system"], MANSION);
    assert_eq!(entry.system.unwrap().display_name(), "Chiefs-Mansion");
    ada.say(&bus, MANSION, "agenda").await.unwrap();
    bus.operator_set_role(&who, AgentRole::Lead).await.unwrap();
    assert_eq!(league_members(&bus).await, ["Ada", "Boss"]);
    assert_eq!(room_members(&bus, MANSION).await, ["Boss"]);
    assert!(!bus
        .list_rooms(&who)
        .await
        .unwrap()
        .rooms
        .iter()
        .any(|r| r.room == MANSION));
    assert_eq!(
        bus.room_history(&who, &room(MANSION), None)
            .await
            .unwrap_err()
            .code(),
        "room_not_found"
    );
}

/// Removing a Chief vacates both seats until a proven reclaim.
#[tokio::test]
async fn mansion_reclaim_restores_both_seats() {
    let (_d, bus, _kd, _op) = bus_with_league().await;
    let ada = Actor::enroll(&bus, "Ada", 1, None).await;
    let who = name("Ada");
    bus.operator_set_role(&who, AgentRole::ChiefOfStaff)
        .await
        .unwrap();
    bus.deregister_with(&who, Some(deregister_proof(&ada.keys, "Ada", ada.next())))
        .await
        .unwrap();
    assert_eq!(room_members(&bus, MANSION).await, ["Boss"]);
    bus.register_with(&who, common::proven_reclaim(&ada.keys, "Ada", ada.next()))
        .await
        .unwrap();
    for target in [LEAGUE, MANSION] {
        assert_eq!(room_members(&bus, target).await, ["Ada", "Boss"]);
    }
}
