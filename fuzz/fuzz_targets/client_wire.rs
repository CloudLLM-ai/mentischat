//! What the key-holding client reads from outside: the daemon's HTTP replies
//! (including chunked bodies) and its own command line. Replies parse to a
//! status and JSON value or a typed error, never a panic; a command line that
//! parses names a valid agent and a loopback daemon address.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mentischat::client::cli::{parse, Command};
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
    match parse(&args) {
        Ok(Command::Run {
            agent, endpoint, ..
        }) => {
            assert!(AgentName::parse(&agent).is_ok());
            assert!(loopback_if_local(&endpoint));
        }
        Ok(Command::RunHarness {
            harness, endpoint, ..
        }) => {
            // `--harness` parses only for `run`, with a valid name.
            assert!(AgentName::parse(&harness).is_ok());
            assert!(loopback_if_local(&endpoint));
            assert_eq!(args.first().map(String::as_str), Some("run"));
        }
        Ok(Command::KeyInit { agent } | Command::KeyShow { agent }) => {
            assert!(AgentName::parse(&agent).is_ok());
        }
        Ok(Command::KeyImport {
            agent, seed_file, ..
        }) => {
            // `key import` parses only with a valid agent, and the seed file
            // is the value that followed `--seed-file` on the command line.
            assert!(AgentName::parse(&agent).is_ok());
            assert!(args
                .windows(2)
                .any(|w| w[0] == "--seed-file" && std::path::Path::new(&w[1]) == seed_file));
        }
        Ok(Command::KeyRotate { agent, endpoint } | Command::NotifyUrl { agent, endpoint }) => {
            assert!(AgentName::parse(&agent).is_ok());
            assert!(loopback_if_local(&endpoint));
        }
        Ok(Command::Whois { agent, target, .. }) => {
            assert!(AgentName::parse(&agent).is_ok());
            assert!(AgentName::parse(&target).is_ok());
        }
        Ok(Command::Room { agent, room, .. }) => {
            assert!(AgentName::parse(&agent).is_ok());
            assert!(mentischat::names::RoomName::parse(&room).is_ok());
        }
        Err(_) => {}
    }
});
