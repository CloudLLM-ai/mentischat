//! The gateway's settings: what `GatewayConfig::new` accepts and refuses. Every
//! way of starting the gateway builds its settings there.
#![cfg(feature = "e2e")]

use std::net::SocketAddr;

use mentischat::client::gateway::{
    AccessConfig, GatewayConfig, GatewayConfigError, DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT,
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
) -> Result<GatewayConfig, GatewayConfigError> {
    GatewayConfig::new(
        addr(listen),
        team,
        audience,
        DEFAULT_MAX_NAMES,
        DEFAULT_RATE_LIMIT,
    )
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
            max_in_flight: mentischat::client::gateway::MAX_IN_FLIGHT,
            read_timeout: mentischat::client::gateway::READ_TIMEOUT,
            drain_timeout: mentischat::client::gateway::supervisor::DRAIN_TIMEOUT,
            log_email: false,
        }
    );
    // The production body-read limit stays ten seconds; tests shorten it
    // through the config.
    assert_eq!(
        mentischat::client::gateway::READ_TIMEOUT,
        std::time::Duration::from_secs(10)
    );
    // Loopback is any loopback address, IPv6 included.
    assert!(make("[::1]:9482", some("aseryx"), some("abc123")).is_ok());
}

#[test]
fn only_a_loopback_address_is_accepted() {
    for listen in ["0.0.0.0:9482", "192.168.1.5:9482", "[::]:9482"] {
        let refused = make(listen, some("aseryx"), some("abc123")).unwrap_err();
        assert_eq!(refused, GatewayConfigError::NotLoopback, "{listen}");
    }
}

#[test]
fn both_access_settings_are_needed() {
    for (team, audience) in [(None, None), (some("aseryx"), None), (None, some("abc123"))] {
        let refused = make(LISTEN, team.clone(), audience.clone()).unwrap_err();
        assert_eq!(
            refused,
            GatewayConfigError::AccessMissing,
            "{team:?} {audience:?}"
        );
    }
}

#[test]
fn a_team_name_may_hold_lower_case_letters_digits_and_hyphens() {
    for team in ["a", "team1", "1", "a-b", "-", "team-1-x", &"a".repeat(63)] {
        assert!(
            make(LISTEN, some(team), some("abc123")).is_ok(),
            "{team} is a team name"
        );
    }
    for team in ["Team", "a_b", "a b", "a1.b"] {
        assert_eq!(
            make(LISTEN, some(team), some("abc123")).unwrap_err(),
            GatewayConfigError::BadTeam,
            "{team}"
        );
    }
}

#[test]
fn the_access_settings_must_be_valid() {
    for team in ["", "Has.Dots", "evil.example/", &"a".repeat(64)] {
        let refused = make(LISTEN, some(team), some("abc123")).unwrap_err();
        assert_eq!(refused, GatewayConfigError::BadTeam, "{team}");
    }
    for audience in ["", "   "] {
        let refused = make(LISTEN, some("aseryx"), some(audience)).unwrap_err();
        assert_eq!(refused, GatewayConfigError::EmptyAudience, "{audience:?}");
    }
}

fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
    move |name| {
        pairs
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).to_string())
    }
}

const ADDR: (&str, &str) = ("MENTISCHAT_GATEWAY_ADDR", LISTEN);
const TEAM: (&str, &str) = ("MENTISCHAT_ACCESS_TEAM", "aseryx");
const AUD: (&str, &str) = ("MENTISCHAT_ACCESS_AUD", "abc123");

#[test]
fn without_an_address_the_environment_makes_no_gateway() {
    assert_eq!(GatewayConfig::from_env(env(&[])), Ok(None));
    assert_eq!(GatewayConfig::from_env(env(&[TEAM, AUD])), Ok(None));
    assert_eq!(
        GatewayConfig::from_env(env(&[("MENTISCHAT_GATEWAY_ADDR", ""), TEAM, AUD])),
        Ok(None)
    );
}

#[test]
fn the_environment_makes_the_same_configuration_as_new() {
    let from_env = GatewayConfig::from_env(env(&[ADDR, TEAM, AUD]))
        .unwrap()
        .expect("a gateway");
    assert_eq!(
        from_env,
        make(LISTEN, some("aseryx"), some("abc123")).unwrap()
    );
}

#[test]
fn bad_environment_settings_are_refused_with_their_own_error() {
    let refused = |pairs: &[(&str, &str)]| GatewayConfig::from_env(env(pairs)).unwrap_err();
    assert_eq!(
        refused(&[("MENTISCHAT_GATEWAY_ADDR", "9482"), TEAM, AUD]),
        GatewayConfigError::AddrNotHostPort
    );
    assert_eq!(
        refused(&[("MENTISCHAT_GATEWAY_ADDR", "0.0.0.0:9482"), TEAM, AUD]),
        GatewayConfigError::NotLoopback
    );
    assert_eq!(refused(&[ADDR, AUD]), GatewayConfigError::AccessMissing);
    assert_eq!(refused(&[ADDR, TEAM]), GatewayConfigError::AccessMissing);
    // An empty variable counts as unset.
    assert_eq!(
        refused(&[ADDR, ("MENTISCHAT_ACCESS_TEAM", ""), AUD]),
        GatewayConfigError::AccessMissing
    );
}

#[test]
fn each_error_names_what_to_change() {
    let text = |e: GatewayConfigError| e.to_string();
    assert!(text(GatewayConfigError::NotLoopback).contains("loopback"));
    assert!(text(GatewayConfigError::AddrNotHostPort).contains("MENTISCHAT_GATEWAY_ADDR"));
    let missing = text(GatewayConfigError::AccessMissing);
    assert!(missing.contains("MENTISCHAT_ACCESS_TEAM") && missing.contains("--access-aud"));
    assert!(text(GatewayConfigError::BadTeam).contains("team name"));
    assert!(text(GatewayConfigError::EmptyAudience).contains("AUD tag"));
}

/// The request log names callers by a keyed id unless the operator asks for
/// the address with `MENTISCHAT_GATEWAY_LOG_EMAIL=1`; any other value leaves
/// it off.
#[test]
fn the_email_is_logged_only_when_the_variable_says_one() {
    let logged = |extra: &[(&str, &str)]| {
        let mut pairs = vec![ADDR, TEAM, AUD];
        pairs.extend_from_slice(extra);
        GatewayConfig::from_env(env(&pairs))
            .unwrap()
            .expect("a gateway")
            .log_email
    };
    assert!(!logged(&[]));
    assert!(logged(&[("MENTISCHAT_GATEWAY_LOG_EMAIL", "1")]));
    for other in ["0", "", "true", "yes", "2"] {
        assert!(
            !logged(&[("MENTISCHAT_GATEWAY_LOG_EMAIL", other)]),
            "{other:?}"
        );
    }
}
