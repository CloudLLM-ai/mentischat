//! Operator actions from the Chatrooms tab use the daemon's real signed bus.

mod common;

use common::{name, room};
use mentischat::bus::Bus;
use mentischat::dashboard::operator::Operator;
use mentischat::errors::MailboxError;
use mentischat::invite::SignedInvite;
use mentischat::signed::{hex_encode, SignedOp};
use mentischat::tui::{execute_room_action, RoomAction, RoomActionOutcome};

async fn setup() -> (tempfile::TempDir, Bus, Operator) {
    let dir = tempfile::tempdir().unwrap();
    let bus = Bus::new(dir.path()).unwrap().with_signatures_required();
    let admin = Operator::open(name("Owner"), None).unwrap();
    execute_room_action(
        &bus,
        &admin,
        RoomAction::CreateDescribedRoom {
            room: "lab".into(),
            public: true,
            description: "  A shared space  ".into(),
        },
    )
    .await
    .unwrap();
    (dir, bus, admin)
}

fn message(text: &str) -> RoomAction {
    RoomAction::SendMessage {
        room: "lab".into(),
        text: text.into(),
    }
}

fn pause() -> RoomAction {
    RoomAction::PauseRoom {
        room: "lab".into(),
        reason: "  backup  ".into(),
    }
}

/// A participant posts signed text, observes pause restrictions and receives signed notices.
#[tokio::test]
async fn participants_can_chat_but_only_admins_can_pause_and_resume() {
    let (_dir, bus, admin) = setup().await;
    let op = Operator::open(name("MyOperator"), None).unwrap();
    let lab = || async {
        bus.operator_view()
            .await
            .unwrap()
            .rooms
            .into_iter()
            .find(|room| room.room == "lab")
            .expect("created lab")
    };
    assert_eq!(lab().await.description.as_deref(), Some("A shared space"));
    assert!(execute_room_action(&bus, &op, message("outside"))
        .await
        .is_err());
    execute_room_action(&bus, &op, RoomAction::JoinRoom { room: "lab".into() })
        .await
        .unwrap();
    assert!(execute_room_action(&bus, &op, message("  ")).await.is_err());
    let text = "Hello, agents!\nHow's it going? 🦀";
    execute_room_action(&bus, &op, message(text)).await.unwrap();
    assert!(execute_room_action(&bus, &op, pause()).await.is_err());
    execute_room_action(&bus, &admin, pause()).await.unwrap();
    assert!(lab().await.paused);
    assert!(
        execute_room_action(&bus, &op, RoomAction::ResumeRoom { room: "lab".into() })
            .await
            .is_err()
    );
    assert!(execute_room_action(&bus, &op, message("blocked"))
        .await
        .is_err());
    execute_room_action(&bus, &admin, message("admin update"))
        .await
        .unwrap();
    execute_room_action(&bus, &admin, RoomAction::ResumeRoom { room: "lab".into() })
        .await
        .unwrap();
    execute_room_action(&bus, &op, message("back"))
        .await
        .unwrap();
    let log = bus.operator_room_messages(&room("lab"), 10).await.unwrap();
    assert_eq!(log.len(), 5);
    assert!(log.iter().all(|m| m.signed && m.verified));
    assert_eq!(log[0].from, "MyOperator");
    assert_eq!(log[0].text.as_deref(), Some(text));
    assert!(log[1]
        .text
        .as_deref()
        .unwrap()
        .contains("paused by Owner: backup."));
    assert!(log[3].text.as_deref().unwrap().contains("resumed by Owner"));
    assert_eq!(log[4].text.as_deref(), Some("back"));
}

/// An encrypted room (marked by its founder's signed `create`) may be paused
/// by its admin, but receives neither a plaintext post nor a notice.
#[tokio::test]
async fn encrypted_rooms_never_receive_plaintext_from_the_operator() {
    let (_dir, bus, admin) = setup().await;
    admin
        .act(
            &bus,
            &room("crypt"),
            SignedOp::CreateSecure {
                description: String::new(),
            },
        )
        .await
        .unwrap();
    let crypt = |text: &str| RoomAction::SendMessage {
        room: "crypt".into(),
        text: text.into(),
    };
    assert!(execute_room_action(&bus, &admin, crypt("plaintext"))
        .await
        .unwrap_err()
        .contains("encrypted"));
    let pause = RoomAction::PauseRoom {
        room: "crypt".into(),
        reason: "  backup  ".into(),
    };
    execute_room_action(&bus, &admin, pause).await.unwrap();
    assert!(bus
        .operator_view()
        .await
        .unwrap()
        .rooms
        .iter()
        .any(|r| r.room == "crypt" && r.paused));
    execute_room_action(
        &bus,
        &admin,
        RoomAction::ResumeRoom {
            room: "crypt".into(),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        bus.operator_room_messages(&room("crypt"), 10)
            .await
            .unwrap()
            .len(),
        0
    );
}

/// Expiring invites follow the dashboard's limits and can be revoked by token or id.
#[tokio::test]
async fn invite_expiration_and_revocation_share_dashboard_rules() {
    let (_dir, bus, admin) = setup().await;
    let invite = |expires_in_secs| RoomAction::CreateExpiringToken {
        room: "lab".into(),
        agent: None,
        expires_in_secs,
    };
    for ttl in [0, 366 * 86400 + 1, u64::MAX] {
        assert!(execute_room_action(&bus, &admin, invite(ttl))
            .await
            .is_err());
    }
    let revoke = |room: &str, token: String| RoomAction::RevokeToken {
        room: room.into(),
        token,
    };
    assert!(
        execute_room_action(&bus, &admin, revoke("lab", "bad token".into()))
            .await
            .is_err()
    );
    let guest = Operator::open(name("Guest"), None).unwrap();
    execute_room_action(
        &bus,
        &admin,
        RoomAction::CreateRoom {
            room: "other".into(),
            public: false,
        },
    )
    .await
    .unwrap();
    for by_id in [true, false] {
        let RoomActionOutcome::InviteToken { token, .. } =
            execute_room_action(&bus, &admin, invite(3600))
                .await
                .unwrap()
        else {
            panic!("expected an invite")
        };
        let signed: SignedInvite = token.parse().unwrap();
        signed.verify().unwrap();
        assert!(signed.invite.expires_ms.is_some());
        let mut forged = signed.clone();
        forged.invite.id[0] ^= 1;
        assert!(
            execute_room_action(&bus, &admin, revoke("lab", forged.to_token()))
                .await
                .is_err()
        );
        assert!(
            execute_room_action(&bus, &admin, revoke("other", token.clone()))
                .await
                .is_err()
        );
        let value = if by_id {
            hex_encode(&signed.invite.id)
        } else {
            token
        };
        execute_room_action(&bus, &admin, revoke("lab", value))
            .await
            .unwrap();
        assert!(matches!(
            guest
                .act(
                    &bus,
                    &room("lab"),
                    SignedOp::Redeem {
                        token: Box::new(signed)
                    }
                )
                .await,
            Err(MailboxError::InvalidInvite { reason: "used", .. })
        ));
    }
}
