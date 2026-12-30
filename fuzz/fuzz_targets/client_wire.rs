//! What the key-holding client reads from outside: the daemon's HTTP replies
//! (including chunked bodies) and its own command line. Replies parse to a
//! status and JSON value or a typed error, never a panic; a command line that
//! parses names a valid agent (and harness, if any) and a loopback daemon
//! address.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentischat::client::cli::{parse, Command, RunAs};
use mentischat::client::http::parse_reply;
use mentischat::names::AgentName;

/// A local endpoint is always a loopback address; a remote one is a URL.
fn loopback_if_local(endpoint: &mentischat::client::Endpoint) -> bool {
    match endpoint {
        mentischat::client::Endpoint::Local(addr) => addr.ip().is_loopback(),
        mentischat::client::Endpoint::Remote { .. } => true,
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok((status, _)) = parse_reply(data) {
        // A status line carries three digits; parsing keeps what u16 holds.
        let _ = status;
    }
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let args: Vec<String> = text.split(' ').map(str::to_string).collect();
    let valid = |name: &str| AgentName::parse(name).is_ok();
    let valid_harness = |harness: &Option<String>| harness.as_deref().is_none_or(valid);
    match parse(&args) {
        Ok(Command::Run {
            identity, endpoint, ..
        }) => {
            match identity {
                RunAs::Agent(name) | RunAs::Harness(name) => assert!(valid(&name)),
            }
            assert!(loopback_if_local(&endpoint));
        }
        Ok(Command::RunHttp {
            endpoint, gateway, ..
        }) => {
            // The gateway listens on loopback only, and its limits are real.
            assert!(gateway.listen.ip().is_loopback());
            assert!(gateway.max_names > 0 && gateway.rate_limit > 0);
            assert!(loopback_if_local(&endpoint));
        }
        Ok(Command::KeyInit { agent, harness } | Command::KeyShow { agent, harness }) => {
            assert!(valid(&agent) && valid_harness(&harness));
        }
        Ok(Command::KeyImport {
            agent,
            harness,
            seed_file,
            ..
        }) => {
            // `key import` parses only with a valid agent, and the seed file
            // is the value that followed `--seed-file` on the command line.
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(args
                .windows(2)
                .any(|w| w[0] == "--seed-file" && std::path::Path::new(&w[1]) == seed_file));
        }
        Ok(
            Command::KeyRotate {
                agent,
                harness,
                endpoint,
            }
            | Command::NotifyUrl {
                agent,
                harness,
                endpoint,
            },
        ) => {
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(loopback_if_local(&endpoint));
        }
        Ok(
            Command::Stream {
                agent,
                harness,
                endpoint,
                ..
            }
            | Command::Listen {
                agent,
                harness,
                endpoint,
                ..
            },
        ) => {
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(loopback_if_local(&endpoint));
        }
        Ok(Command::Whois {
            agent,
            harness,
            target,
            ..
        }) => {
            assert!(valid(&agent) && valid_harness(&harness) && valid(&target));
        }
        Ok(Command::Role {
            agent,
            harness,
            endpoint,
            role,
            target,
        }) => {
            // `role` parses only with a valid agent and a role word, and the
            // word printed back parses to the same role.
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(loopback_if_local(&endpoint));
            assert!(target.as_deref().is_none_or(valid));
            assert_ne!(role, mentischat::bus::AgentRole::ChiefOfStaff);
            assert_eq!(role.to_string().parse(), Ok(role));
        }
        Ok(Command::Topic {
            agent,
            harness,
            endpoint,
            room,
            action,
        }) => {
            // `topic` parses only with a valid agent and room, a positive id
            // where one is given, and a topic edit that passes its own check.
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(loopback_if_local(&endpoint));
            assert!(mentischat::names::RoomName::parse(&room).is_ok());
            match action {
                mentischat::client::cli::TopicAction::List => {}
                mentischat::client::cli::TopicAction::Close(id) => assert!(id > 0),
                mentischat::client::cli::TopicAction::Set(edit) => {
                    assert!(edit.topic_id.is_none_or(|id| id > 0));
                    assert!(edit.check().is_ok());
                }
            }
        }
        Ok(Command::Room {
            agent,
            harness,
            room,
            ..
        }) => {
            assert!(valid(&agent) && valid_harness(&harness));
            assert!(mentischat::names::RoomName::parse(&room).is_ok());
        }
        Err(_) => {}
    }
});
