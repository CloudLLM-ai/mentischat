//! The gateway's settings: what `GatewayConfig::new` accepts and refuses. Every
//! way of starting the gateway builds its settings there.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;

use mentischat::client::gateway::{
    AccessConfig, GatewayConfig, DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT,
};

const LISTEN: &str = "127.0.0.1:9482";

fn addr(text: &str) -> SocketAddr {
    text.parse().expect("an address")
}

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

fn make(
    listen: &str,
    team: Option<String>,
    audience: Option<String>,
) -> Result<GatewayConfig, String> {
    GatewayConfig::new(
        addr(listen),
        team,
        audience,
        DEFAULT_MAX_NAMES,
        DEFAULT_RATE_LIMIT,
    )
    .map_err(|e| e.to_string())
}

#[test]
fn valid_settings_make_the_configuration() {
    let config = make(LISTEN, some("aseryx"), some("abc123")).unwrap();
    assert_eq!(
        config,
        GatewayConfig {
            listen: addr(LISTEN),
            access: AccessConfig {
                team: "aseryx".to_string(),
                audience: "abc123".to_string(),
                certs_url: None,
            },
            max_names: DEFAULT_MAX_NAMES,
            rate_limit: DEFAULT_RATE_LIMIT,
        }
    );
    // Loopback is any loopback address, IPv6 included.
    assert!(make("[::1]:9482", some("aseryx"), some("abc123")).is_ok());
}

#[test]
fn only_a_loopback_address_is_accepted() {
    for listen in ["0.0.0.0:9482", "192.168.1.5:9482", "[::]:9482"] {
        let refused = make(listen, some("aseryx"), some("abc123")).unwrap_err();
        assert!(refused.contains("loopback"), "{listen}: {refused}");
    }
}

#[test]
fn both_access_settings_are_needed() {
    for (team, audience) in [(None, None), (some("aseryx"), None), (None, some("abc123"))] {
        let refused = make(LISTEN, team.clone(), audience.clone()).unwrap_err();
        assert!(
            refused.contains("MENTISCHAT_ACCESS_TEAM") && refused.contains("--access-aud"),
            "{team:?} {audience:?}: {refused}"
        );
    }
}

#[test]
fn the_access_settings_must_be_valid() {
    for team in ["", "Has.Dots", "evil.example/", &"a".repeat(64)] {
        let refused = make(LISTEN, some(team), some("abc123")).unwrap_err();
        assert!(refused.contains("team name"), "{team}: {refused}");
    }
    for audience in ["", "   "] {
        let refused = make(LISTEN, some("aseryx"), some(audience)).unwrap_err();
        assert!(refused.contains("AUD tag"), "{audience:?}: {refused}");
    }
}
