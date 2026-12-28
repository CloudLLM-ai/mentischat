//! Runtime configuration tests: enum roundtrips, live Bus updates, restart
//! staging, secret masking, single-variable and cross-variable validation, and
//! restart planning.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use mentischat::bus::{Bus, TrafficLog};
use mentischat::config::{
    plain_mode_enabled, traffic_log, ApplyMode, ConfigError, EnvKey, RuntimeConfig, ValueKind,
    REDACTED_DISPLAY,
};
use tokio::sync::Notify;

/// Every `ApplyMode`, `ValueKind` and `EnvKey` round-trips through `Display`
/// and `FromStr`, and rejects unknown inputs with a typed error.
#[test]
fn enum_display_and_from_str_roundtrips() {
    for mode in [ApplyMode::Live, ApplyMode::Restart] {
        let s = mode.to_string();
        assert_eq!(s.parse::<ApplyMode>().unwrap(), mode);
        let json = serde_json::to_string(&mode).unwrap();
        assert_eq!(serde_json::from_str::<ApplyMode>(&json).unwrap(), mode);
    }
    assert!("invalid".parse::<ApplyMode>().is_err());

    for kind in [
        ValueKind::Bool,
        ValueKind::Observe,
        ValueKind::Duration,
        ValueKind::Port,
        ValueKind::SocketAddr,
        ValueKind::Path,
        ValueKind::AgentName,
        ValueKind::Text,
        ValueKind::Secret,
    ] {
        let s = kind.to_string();
        assert_eq!(s.parse::<ValueKind>().unwrap(), kind);
        let json = serde_json::to_string(&kind).unwrap();
        assert_eq!(serde_json::from_str::<ValueKind>(&json).unwrap(), kind);
    }
    assert!("unknown".parse::<ValueKind>().is_err());

    for &key in EnvKey::ALL {
        let s = key.to_string();
        assert_eq!(s, key.as_str());
        assert_eq!(s.parse::<EnvKey>().unwrap(), key);
        assert!(!key.default_display().is_empty());
        assert!(!key.description().is_empty());
        let json = serde_json::to_string(&key).unwrap();
        assert_eq!(serde_json::from_str::<EnvKey>(&json).unwrap(), key);
    }
    assert!("MENTISCHAT_NONEXISTENT".parse::<EnvKey>().is_err());
}

/// Live-mode variables (`OBSERVE`, `READ_TTL`, `AGENT_TTL`, `NAME_HOLD`,
/// `PERSIST`) take effect immediately on the attached `Bus` and persist flag
/// without marking a restart pending.
#[tokio::test]
async fn live_env_updates_apply_immediately_without_requiring_restart() {
    let dir = tempfile::tempdir().unwrap();
    let bus = Arc::new(Bus::new(dir.path()).unwrap());
    let cfg = RuntimeConfig::from_env(|_| None, true);
    cfg.attach_bus(bus.clone());

    assert!(!cfg.needs_restart());
    assert!(cfg.persist(), "MENTISCHAT_PERSIST defaults to 1");

    // MENTISCHAT_OBSERVE updates Bus::traffic_log live.
    let e = cfg.set(EnvKey::Observe, Some("0".into())).unwrap();
    assert_eq!(e.apply_mode, ApplyMode::Live);
    assert!(!e.pending_restart);
    assert_eq!(bus.traffic_log(), TrafficLog::Metadata);

    cfg.set(EnvKey::Observe, Some("1".into())).unwrap();
    assert_eq!(bus.traffic_log(), TrafficLog::WithPreviews);

    cfg.set(EnvKey::Observe, None).unwrap();
    assert_eq!(bus.traffic_log(), TrafficLog::WithPreviews);

    // Retention updates apply live and wake `retention_changed`.
    let notified = bus.retention_changed();
    tokio::pin!(notified);
    notified.as_mut().enable();
    cfg.set(EnvKey::ReadTtl, Some("15m".into())).unwrap();
    tokio::time::timeout(Duration::from_millis(50), notified)
        .await
        .expect("retention_changed wakes immediately");
    assert_eq!(bus.retention().read_ttl, Duration::from_secs(900));

    cfg.set(EnvKey::AgentTtl, Some("2h".into())).unwrap();
    assert_eq!(bus.retention().agent_ttl, Duration::from_secs(7200));

    cfg.set(EnvKey::NameHold, Some("30s".into())).unwrap();
    assert_eq!(bus.retention().name_hold, Duration::from_secs(30));

    // Resetting back to default restores default duration.
    cfg.set(EnvKey::ReadTtl, None).unwrap();
    assert_eq!(bus.retention().read_ttl, Duration::from_secs(24 * 3600));

    // MENTISCHAT_PERSIST updates the shared AtomicBool live (defaults to 1).
    let flag = cfg.persist_flag();
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    cfg.set(EnvKey::Persist, Some("0".into())).unwrap();
    assert!(!cfg.persist());
    assert!(!flag.load(std::sync::atomic::Ordering::Relaxed));
    cfg.set(EnvKey::Persist, Some("1".into())).unwrap();
    assert!(cfg.persist());
    assert!(flag.load(std::sync::atomic::Ordering::Relaxed));
    // Resetting back to default restores persistent mode (1).
    cfg.set(EnvKey::Persist, None).unwrap();
    assert!(cfg.persist());

    assert!(!cfg.needs_restart());
    assert!(cfg.pending_restart_keys().is_empty());
}

/// Restart-mode variables mark `needs_restart` when they diverge from boot and
/// clear it again if returned to their boot value.
#[test]
fn restart_env_updates_stage_pending_restart_and_clear_when_reverted() {
    let cfg = RuntimeConfig::from_env(
        |k| match k {
            "MENTISCHAT_OPERATOR" => Some("ops".into()),
            "MENTISCHAT_PLAIN" => Some("0".into()),
            _ => None,
        },
        false,
    );
    assert!(!cfg.needs_restart());
    assert!(!cfg.entry(EnvKey::Plain).is_set);

    let entry = cfg.set(EnvKey::ListenPort, Some("9499".into())).unwrap();
    assert_eq!(entry.apply_mode, ApplyMode::Restart);
    assert!(entry.pending_restart);
    assert!(cfg.needs_restart());
    assert_eq!(cfg.pending_restart_keys(), vec![EnvKey::ListenPort]);

    // Reverting to default (boot value) clears pending restart.
    let entry = cfg.set(EnvKey::ListenPort, None).unwrap();
    assert!(!entry.pending_restart);
    assert!(!cfg.needs_restart());

    // Changing MENTISCHAT_OPERATOR from boot value marks pending; setting back clears it.
    assert!(
        cfg.set(EnvKey::Operator, Some("admin_bot".into()))
            .unwrap()
            .pending_restart
    );
    assert!(
        !cfg.set(EnvKey::Operator, Some("ops".into()))
            .unwrap()
            .pending_restart
    );

    // MENTISCHAT_PLAIN=0 unsets the var in restart overrides so TTY boots into TUI.
    cfg.set(EnvKey::Plain, Some("0".into())).unwrap();
    let overrides = cfg.restart_env_overrides();
    let plain = overrides
        .iter()
        .find(|(k, _)| *k == "MENTISCHAT_PLAIN")
        .unwrap();
    assert_eq!(plain.1, None);
    assert!(!plain_mode_enabled(None));
    assert!(!plain_mode_enabled(Some("0")));
    assert!(plain_mode_enabled(Some("1")));
}

/// `MENTISCHAT_DASHBOARD_PIN` is masked in snapshots and `Debug`, while the
/// real value is preserved for `restart_env_overrides`.
#[test]
fn secret_pin_is_masked_in_entries_and_debug_output() {
    let cfg = RuntimeConfig::from_env(|_| None, true);
    let entry = cfg
        .set(EnvKey::DashboardPin, Some("super-secret-pin-123".into()))
        .unwrap();
    assert!(entry.secret);
    assert!(entry.is_set);
    assert_eq!(entry.current.as_deref(), Some(REDACTED_DISPLAY));
    assert_eq!(entry.effective, REDACTED_DISPLAY);
    assert!(entry.pending_restart);

    let dbg = format!("{cfg:?}");
    assert!(!dbg.contains("super-secret-pin-123"), "{dbg}");

    let overrides = cfg.restart_env_overrides();
    let pin = overrides
        .iter()
        .find(|(k, _)| *k == "MENTISCHAT_DASHBOARD_PIN")
        .unwrap();
    assert_eq!(pin.1.as_deref(), Some("super-secret-pin-123"));
}

/// Per-variable validation rejects malformed inputs, and cross-variable
/// restart validation refuses combinations that would fail on boot.
#[tokio::test]
async fn validation_rejects_bad_values_and_incoherent_restart_configs() {
    let cfg = RuntimeConfig::from_env(|_| None, false);

    assert!(matches!(
        cfg.set_by_name("MENTISCHAT_BOGUS", Some("1".into())),
        Err(ConfigError::UnknownKey(_))
    ));
    assert!(cfg.set(EnvKey::Observe, Some("yes".into())).is_err());
    assert!(cfg.set(EnvKey::ReadTtl, Some("0s".into())).is_err());
    assert!(cfg.set(EnvKey::AgentTtl, Some("soon".into())).is_err());
    assert!(cfg.set(EnvKey::Persist, Some("true".into())).is_err());
    assert!(cfg.set(EnvKey::ListenPort, Some("70000".into())).is_err());
    assert!(cfg.set(EnvKey::Operator, Some("-bad name".into())).is_err());
    assert!(cfg.set(EnvKey::DashboardPin, Some("123".into())).is_err());
    assert!(cfg
        .set(EnvKey::RemoteAddr, Some("not-a-sock".into()))
        .is_err());
    assert!(cfg.set(EnvKey::Dir, Some("/tmp/\x1bbad".into())).is_err());
    assert!(traffic_log(false, Some("2")).is_err());
    assert_eq!(traffic_log(false, None).unwrap(), TrafficLog::Off);
    assert_eq!(traffic_log(false, Some("1")).unwrap(), TrafficLog::Metadata);

    // Restart without daemon attached fails RestartUnavailable.
    assert_eq!(
        cfg.request_restart(false),
        Err(ConfigError::RestartUnavailable)
    );

    // Cross-variable checks: remote addr without TLS or plaintext.
    cfg.set(EnvKey::RemoteAddr, Some("127.0.0.1:9481".into()))
        .unwrap();
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(_))
    ));

    // Add plaintext, but combine with UNSIGNED=1 -> refused.
    cfg.set(EnvKey::RemotePlaintext, Some("1".into())).unwrap();
    cfg.set(EnvKey::Unsigned, Some("1".into())).unwrap();
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(_))
    ));

    // Drop UNSIGNED=1, enable remote dashboard with short PIN -> refused.
    cfg.set(EnvKey::Unsigned, Some("0".into())).unwrap();
    cfg.set(EnvKey::RemoteDashboard, Some("1".into())).unwrap();
    assert!(cfg.set(EnvKey::DashboardPin, Some("short".into())).is_err());
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(_))
    ));

    // A six-character PIN makes the restart config coherent.
    cfg.set(EnvKey::DashboardPin, Some("654321".into()))
        .unwrap();
    // The remote listener also needs the host clients dial.
    assert!(cfg.validate_for_restart().is_err());
    cfg.set(EnvKey::PublicHost, Some("chat.example.com".into()))
        .unwrap();
    assert!(cfg.validate_for_restart().is_ok());

    // Attach daemon notifier and verify RestartPlan + trigger.
    let quit = Arc::new(Notify::new());
    let bound: SocketAddr = "127.0.0.1:9480".parse().unwrap();
    cfg.attach_daemon(quit.clone(), bound);
    assert!(cfg.can_restart());
    assert_eq!(
        cfg.dashboard_url().as_deref(),
        Some("http://127.0.0.1:9480/dashboard")
    );

    cfg.set(EnvKey::ListenPort, Some("9495".into())).unwrap();
    let plan = cfg.request_restart(true).unwrap();
    assert!(plan.restarting);
    assert_eq!(
        plan.next_url.as_deref(),
        Some("http://127.0.0.1:9495/dashboard")
    );
    assert!(cfg.restart_requested());
    tokio::time::timeout(Duration::from_millis(50), quit.notified())
        .await
        .expect("quit notified on immediate restart");
}

/// The HTTP gateway's variables are in the registry, restart-required, and
/// staging them marks a restart pending.
#[test]
fn the_gateway_variables_are_listed_and_staged_for_restart() {
    let names = [
        "MENTISCHAT_GATEWAY_ADDR",
        "MENTISCHAT_ACCESS_TEAM",
        "MENTISCHAT_ACCESS_AUD",
    ];
    for name in names {
        let key: EnvKey = name.parse().expect("a registered variable");
        assert!(EnvKey::ALL.contains(&key), "{name}");
        assert_eq!(key.apply_mode(), ApplyMode::Restart, "{name}");
        assert!(!key.is_secret(), "{name}");
    }
    assert_eq!(EnvKey::GatewayAddr.value_kind(), ValueKind::SocketAddr);
    assert_eq!(EnvKey::AccessTeam.value_kind(), ValueKind::Text);

    let cfg = RuntimeConfig::from_env(|_| None, false);
    assert!(cfg.set(EnvKey::GatewayAddr, Some("9482".into())).is_err());
    let entry = cfg
        .set(EnvKey::AccessTeam, Some("aseryx".into()))
        .expect("a team name");
    assert!(entry.pending_restart);
    assert_eq!(entry.current.as_deref(), Some("aseryx"));
    cfg.set(EnvKey::AccessAud, Some("abc123".into())).unwrap();
    cfg.set(EnvKey::GatewayAddr, Some("127.0.0.1:9482".into()))
        .unwrap();
    let overrides = cfg.restart_env_overrides();
    for (name, value) in [
        ("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:9482"),
        ("MENTISCHAT_ACCESS_TEAM", "aseryx"),
        ("MENTISCHAT_ACCESS_AUD", "abc123"),
    ] {
        let found = overrides.iter().find(|(k, _)| *k == name).expect(name);
        assert_eq!(found.1.as_deref(), Some(value), "{name}");
    }
}

/// A gateway address without both Access settings, or on a non-loopback
/// address, is refused before the restart: the daemon would exit 2 on boot.
#[cfg(feature = "e2e")]
#[test]
fn restart_validation_refuses_gateway_settings_the_daemon_would_refuse() {
    let cfg = RuntimeConfig::from_env(|_| None, false);
    assert!(cfg.validate_for_restart().is_ok());

    cfg.set(EnvKey::GatewayAddr, Some("127.0.0.1:9482".into()))
        .unwrap();
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(m)) if m.contains("Access")
    ));
    cfg.set(EnvKey::AccessTeam, Some("aseryx".into())).unwrap();
    assert!(cfg.validate_for_restart().is_err());
    cfg.set(EnvKey::AccessAud, Some("abc123".into())).unwrap();
    assert!(cfg.validate_for_restart().is_ok());

    cfg.set(EnvKey::GatewayAddr, Some("0.0.0.0:9482".into()))
        .unwrap();
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(m)) if m.contains("loopback")
    ));
    cfg.set(EnvKey::GatewayAddr, Some("127.0.0.1:9482".into()))
        .unwrap();
    cfg.set(EnvKey::AccessTeam, Some("Not A Team".into()))
        .unwrap();
    assert!(cfg.validate_for_restart().is_err());
}

/// A build without the client refuses a gateway address before the restart, as
/// the daemon would at boot.
#[cfg(not(feature = "e2e"))]
#[test]
fn restart_validation_refuses_a_gateway_this_build_cannot_serve() {
    let cfg = RuntimeConfig::from_env(|_| None, false);
    cfg.set(EnvKey::GatewayAddr, Some("127.0.0.1:9482".into()))
        .unwrap();
    assert!(matches!(
        cfg.validate_for_restart(),
        Err(ConfigError::InvalidRestartConfig(m)) if m.contains("needs the client")
    ));
}

/// Each variable has a description of its own, and the gateway's say what the
/// variable is for.
#[test]
fn every_variable_has_its_own_description() {
    let all: Vec<&str> = EnvKey::ALL.iter().map(|k| k.description()).collect();
    assert!(all.iter().all(|d| !d.is_empty()));
    let mut unique = all.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), all.len(), "{all:?}");
    assert!(EnvKey::GatewayAddr.description().contains("loopback"));
    assert!(EnvKey::AccessTeam.description().contains("Access"));
    assert!(EnvKey::AccessAud.description().contains("Access"));
}

/// The environment panel and the terminal view take the operator's name from
/// this default, so it is the daemon's own.
#[test]
fn the_operator_default_is_the_daemons() {
    assert_eq!(
        EnvKey::Operator.default_display(),
        mentischat::dashboard::operator::DEFAULT_OPERATOR
    );
}

/// One value that every variable accepts and, where the daemon refuses
/// anything, one it refuses: `check-config`, the dashboard's restart check
/// (`validate_for_restart`) and startup share these answers. A variable the
/// daemon takes any text for has no refusal.
fn accepted_and_refused(key: &str) -> (&'static str, Option<&'static str>) {
    match key {
        "MENTISCHAT_OBSERVE" => ("1", None),
        "MENTISCHAT_READ_TTL" | "MENTISCHAT_AGENT_TTL" | "MENTISCHAT_NAME_HOLD" => {
            ("2h", Some("soon"))
        }
        "MENTISCHAT_PERSIST" | "MENTISCHAT_PLAIN" => ("1", None),
        "MENTISCHAT_LISTEN_PORT" => ("9490", Some("nine")),
        "MENTISCHAT_DIR" | "MENTISCHAT_TLS_CERT" | "MENTISCHAT_TLS_KEY" => ("/tmp/x", None),
        "MENTISCHAT_UNSIGNED" => ("1", Some("maybe")),
        "MENTISCHAT_OPERATOR" => ("Operator", Some("bad name")),
        "MENTISCHAT_DASHBOARD_PIN" => ("abcdef", Some("abcde")),
        "MENTISCHAT_REMOTE_ADDR"
        | "MENTISCHAT_REMOTE_PLAINTEXT"
        | "MENTISCHAT_REMOTE_DASHBOARD" => ("", None),
        "MENTISCHAT_ACCEPT_V1_REMOTE" => ("0", Some("maybe")),
        "MENTISCHAT_PUBLIC_HOST" => ("chat.example.com:9481", Some("https://chat.example.com")),
        "MENTISCHAT_JOURNAL" => ("1", Some("yes")),
        "MENTISCHAT_JOURNAL_BATCH" => ("64", Some("0")),
        "MENTISCHAT_JOURNAL_FLUSH_MS" => ("20", Some("fast")),
        "MENTISCHAT_JOURNAL_SYNC" => ("full", Some("always")),
        "MENTISCHAT_GATEWAY_ADDR" | "MENTISCHAT_ACCESS_TEAM" | "MENTISCHAT_ACCESS_AUD" => {
            ("", None)
        }
        "MENTISCHAT_SOCKET" => (
            "/tmp/mentischat-test.sock",
            Some("/tmp/a-socket-path-far-longer-than-any-operating-system-lets-a-unix-domain-socket-path-be-named/in-any-folder/mentischat.sock"),
        ),
        "MENTISCHAT_RING_MB" => ("16", Some("lots")),
        other => panic!("{other} has no row: add it to this table"),
    }
}

/// Every variable in the dashboard's list is in the table; the values it
/// accepts pass the restart validation and the ones the daemon refuses fail it,
/// naming the variable and never echoing a long value.
#[test]
fn the_restart_check_refuses_exactly_what_startup_refuses_for_every_variable() {
    use mentischat::config::{EnvKey, RuntimeConfig};
    for key in EnvKey::ALL {
        let name = key.as_str();
        let (good, bad) = accepted_and_refused(name);
        let with = |value: &'static str| {
            RuntimeConfig::from_env(
                move |var| (var == name && !value.is_empty()).then(|| value.to_string()),
                false,
            )
        };
        assert!(with(good).validate_for_restart().is_ok(), "{name}={good}");
        if let Some(bad) = bad {
            let err = with(bad)
                .validate_for_restart()
                .expect_err(&format!("{name}={bad} must be refused"))
                .to_string();
            assert!(
                err.contains(name) || key.value_kind() != mentischat::config::ValueKind::Text,
                "{name}: {err}"
            );
        }
    }
    let long = "x".repeat(500);
    let cfg = RuntimeConfig::from_env(
        |var| (var == "MENTISCHAT_JOURNAL_SYNC").then(|| long.clone()),
        false,
    );
    let err = cfg.validate_for_restart().unwrap_err().to_string();
    assert!(err.len() < 200, "a long value is cut: {err}");
}

/// The journal variables are in the dashboard's list (restart mode).
#[test]
fn the_journal_variables_are_listed_for_the_dashboard() {
    use mentischat::config::{ApplyMode, EnvKey};
    for name in [
        "MENTISCHAT_JOURNAL",
        "MENTISCHAT_JOURNAL_BATCH",
        "MENTISCHAT_JOURNAL_FLUSH_MS",
        "MENTISCHAT_JOURNAL_SYNC",
    ] {
        let key: EnvKey = name.parse().expect(name);
        assert_eq!(key.apply_mode(), ApplyMode::Restart);
        assert!(!key.description().is_empty());
    }
}

/// A remote listener needs `MENTISCHAT_PUBLIC_HOST` (or `*`), as startup and
/// the restart check both say; loopback alone does not.
#[test]
fn the_remote_listener_needs_a_public_host() {
    use mentischat::config::RuntimeConfig;
    let check = |public: Option<&'static str>, remote: bool| {
        RuntimeConfig::from_env(
            move |var| match var {
                "MENTISCHAT_REMOTE_ADDR" if remote => Some("0.0.0.0:9481".to_string()),
                "MENTISCHAT_REMOTE_PLAINTEXT" if remote => Some("1".to_string()),
                "MENTISCHAT_PUBLIC_HOST" => public.map(str::to_string),
                _ => None,
            },
            false,
        )
        .validate_for_restart()
    };
    let err = check(None, true).expect_err("refused").to_string();
    assert!(err.contains("MENTISCHAT_PUBLIC_HOST"), "{err}");
    assert!(err.contains("chat.example.com:9481"), "{err}");
    assert!(check(Some("chat.example.com:9481"), true).is_ok());
    assert!(check(Some("*"), true).is_ok());
    assert!(check(None, false).is_ok());
}
