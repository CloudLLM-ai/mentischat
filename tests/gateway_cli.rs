//! The gateway's command line: `client run --harness gateway --http ADDR`.
#![cfg(feature = "e2e")]

use mentischat::client::cli::{parse_with, Command};
use mentischat::client::gateway::{DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT};

fn args(line: &str) -> Vec<String> {
    line.split_whitespace().map(str::to_string).collect()
}

fn no_env(_: &str) -> Option<String> {
    None
}

const BASE: &str = "run --harness gateway --http 127.0.0.1:9482";

/// The flags build the gateway's configuration, with defaults for the limits.
#[test]
fn the_http_flags_make_a_gateway_command() {
    let line = format!("{BASE} --access-team aseryx --access-aud abc123");
    let Command::RunHttp { gateway, .. } = parse_with(&args(&line), no_env).unwrap() else {
        panic!("not a gateway command");
    };
    assert_eq!(gateway.listen, "127.0.0.1:9482".parse().unwrap());
    assert_eq!(gateway.access.team, "aseryx");
    assert_eq!(gateway.access.audience, "abc123");
    assert_eq!(gateway.access.certs_url, None);
    assert_eq!(gateway.max_names, DEFAULT_MAX_NAMES);
    assert_eq!(gateway.rate_limit, DEFAULT_RATE_LIMIT);

    let line = format!("{line} --max-names 4 --rate-limit 60");
    let Command::RunHttp { gateway, .. } = parse_with(&args(&line), no_env).unwrap() else {
        panic!("not a gateway command");
    };
    assert_eq!((gateway.max_names, gateway.rate_limit), (4, 60));
}

/// The Access settings may come from the environment instead of flags.
#[test]
fn the_access_settings_may_come_from_the_environment() {
    let env = |name: &str| match name {
        "MENTISCHAT_ACCESS_TEAM" => Some("aseryx".to_string()),
        "MENTISCHAT_ACCESS_AUD" => Some("abc123".to_string()),
        _ => None,
    };
    let Command::RunHttp { gateway, .. } = parse_with(&args(BASE), env).unwrap() else {
        panic!("not a gateway command");
    };
    assert_eq!(gateway.access.team, "aseryx");
    assert_eq!(gateway.access.audience, "abc123");
}

/// There is no unguarded mode: without both Access settings the command is
/// refused.
#[test]
fn the_gateway_needs_both_access_settings() {
    for line in [
        BASE.to_string(),
        format!("{BASE} --access-team aseryx"),
        format!("{BASE} --access-aud abc123"),
    ] {
        let refused = parse_with(&args(&line), no_env).unwrap_err();
        assert!(refused.0.contains("--access-team"), "{line}: {}", refused.0);
    }
}

/// The gateway binds loopback only, serves only the gateway harness, and
/// takes no agent name.
#[test]
fn the_gateway_command_is_loopback_and_gateway_only() {
    let access = "--access-team aseryx --access-aud abc123";
    for line in [
        format!("run --harness gateway --http 0.0.0.0:9482 {access}"),
        format!("run --harness other --http 127.0.0.1:9482 {access}"),
        format!("run --agent Vega --http 127.0.0.1:9482 {access}"),
        format!("run --http 127.0.0.1:9482 {access}"),
        format!("{BASE} {access} --max-names 0"),
        format!("{BASE} {access} --rate-limit many"),
    ] {
        assert!(parse_with(&args(&line), no_env).is_err(), "{line}");
    }
}

#[test]
fn voice_mode_requires_a_single_recipient_and_http() {
    let cmd = format!("{BASE} --access-team org --access-aud aud --voice-target");
    let Command::RunHttp {
        voice_target: Some(target),
        ..
    } = parse_with(&args(&format!("{cmd} Astra")), no_env).unwrap()
    else {
        panic!("missing target")
    };
    assert_eq!(target.as_str(), "Astra");
    for bad in ["chatgpt-voice", "-name", "Astra --voice-target Vega"] {
        assert!(parse_with(&args(&format!("{cmd} {bad}")), no_env).is_err());
    }
    assert!(parse_with(&args("run --harness codex --voice-target Astra"), no_env).is_err());
}
