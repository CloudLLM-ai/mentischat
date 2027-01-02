//! `provider` is the model's vendor: set from the model when it names one, else
//! kept when given, and an older client's harness-as-provider read as the
//! harness. Through `resolve` and through `register`.

mod common;

use common::{bind_key, fresh_bus, name, proven_reclaim};
use mentischat::bus::Registration;
use mentischat::names::Provider;
use mentischat::provider::{is_harness, resolve, vendor_of_model, HARNESSES};

fn p(raw: &str) -> Option<Provider> {
    Some(Provider::parse(raw).expect("valid provider"))
}

fn vendor(r: &mentischat::provider::Resolved) -> Option<&str> {
    r.provider.as_ref().map(Provider::as_str)
}

#[test]
fn every_model_prefix_names_its_vendor() {
    let rows = [
        ("claude-opus", Some("anthropic")),
        ("Claude-Sonnet", Some("anthropic")),
        ("claude", Some("anthropic")),
        ("grok-4", Some("xai")),
        ("gpt-5", Some("openai")),
        ("GPT", Some("openai")),
        ("chatgpt-4o", Some("openai")),
        ("o1", Some("openai")),
        ("o1-preview", Some("openai")),
        ("o3-mini", Some("openai")),
        ("o3_pro", Some("openai")),
        ("o4.1", Some("openai")),
        ("gemini-3-pro", Some("google")),
        (" gemini ", Some("google")),
        // A digit-ended prefix needs a boundary after it.
        ("o3x", None),
        ("o10", None),
        ("o1a", None),
        ("opus", None),
        ("o", None),
        ("llama-4", None),
        ("", None),
    ];
    for (model, want) in rows {
        assert_eq!(vendor_of_model(model), want, "{model:?}");
    }
}

#[test]
fn every_known_harness_is_listed_and_infers_no_vendor() {
    let harnesses = [
        "claude_code",
        "claude_desktop",
        "grok_build",
        "codex",
        "cursor",
        "opencode",
        "antigravity",
        "antigravity_cli",
        "claude_voice",
        "grok_voice",
        "chatgpt_voice",
        "gemini_voice",
        "voice",
        "claude_web",
        "grok_web",
        "chatgpt_web",
        "gemini_web",
        "web",
        "mentischat-dashboard",
    ];
    assert_eq!(harnesses.len(), HARNESSES.len(), "every harness is tested");
    for harness in harnesses {
        assert!(is_harness(harness), "{harness}");
        // The provider comes from the model or an explicit value only.
        let r = resolve(None, None, Some(harness.to_string()));
        assert_eq!(r.provider, None, "{harness}");
        assert_eq!(r.harness_name.as_deref(), Some(harness));
    }
    assert!(is_harness("Claude_Code"), "without case");
    assert!(!is_harness("anthropic"));
    assert!(
        !is_harness("gateway"),
        "only the listed names are harnesses"
    );
}

#[test]
fn an_explicit_provider_is_kept_when_the_model_names_no_vendor() {
    let r = resolve(p("Anthropic"), Some("some-model"), Some("codex".into()));
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name.as_deref(), Some("codex"));
    // Any value that is not a harness counts as a vendor, known or not.
    let r = resolve(p("mistral"), None, None);
    assert_eq!(vendor(&r), Some("mistral"));
    assert_eq!(r.harness_name, None);
}

#[test]
fn the_model_overrides_an_explicit_provider() {
    // A harness-like value no list covers, with a model that names the vendor.
    let r = resolve(p("claude_phone"), Some("claude-opus"), None);
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name, None);
    // A voice gateway name sent as provider is a harness, and the model names
    // the vendor.
    let r = resolve(p("claude_voice"), Some("claude-opus"), None);
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name.as_deref(), Some("claude_voice"));
    // A known harness as provider, a harness_name of its own, and a model.
    let r = resolve(p("grok_build"), Some("grok"), Some("grok_voice".into()));
    assert_eq!(vendor(&r), Some("xai"));
    assert_eq!(r.harness_name.as_deref(), Some("grok_voice"));
    // A vendor that disagrees with the model.
    let r = resolve(p("xai"), Some("claude-x"), None);
    assert_eq!(vendor(&r), Some("anthropic"));
    // A model no prefix covers leaves the explicit provider alone.
    let r = resolve(p("anthropic"), Some("unknown-model"), None);
    assert_eq!(vendor(&r), Some("anthropic"));
}

#[test]
fn the_model_names_the_vendor_whatever_the_harness() {
    let r = resolve(None, Some("gemini-3"), Some("claude_code".into()));
    assert_eq!(vendor(&r), Some("google"));
    let r = resolve(None, Some("claude-opus"), Some("opencode".into()));
    assert_eq!(vendor(&r), Some("anthropic"));
}

#[test]
fn a_harness_sent_as_provider_by_an_older_client_is_read_as_the_harness() {
    // No harness_name: the provider becomes it, and the model names the vendor.
    let r = resolve(p("Claude_Code"), Some("claude-opus"), None);
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name.as_deref(), Some("claude_code"));
    let r = resolve(p("cursor"), Some("grok-4"), None);
    assert_eq!(vendor(&r), Some("xai"));
    assert_eq!(r.harness_name.as_deref(), Some("cursor"));
    // Without a model, nothing names the vendor.
    let r = resolve(p("claude_code"), None, None);
    assert_eq!(vendor(&r), None);
    assert_eq!(r.harness_name.as_deref(), Some("claude_code"));
    // A harness_name too: it is kept and the harness-valued provider dropped.
    let r = resolve(p("claude_code"), None, Some("cursor".into()));
    assert_eq!(vendor(&r), None);
    assert_eq!(r.harness_name.as_deref(), Some("cursor"));
}

#[test]
fn nothing_to_go_on_gives_no_provider() {
    let r = resolve(None, Some("llama-4"), Some("my_own_app".into()));
    assert_eq!(r.provider, None);
    assert_eq!(r.harness_name.as_deref(), Some("my_own_app"));
    assert_eq!(resolve(None, None, None).provider, None);
}

#[tokio::test]
async fn register_stores_the_inferred_vendor_and_keeps_it_when_nothing_implies_one() {
    let (_d, bus) = fresh_bus("provider_register");
    let out = bus
        .register_with(
            &name("Vega"),
            Registration {
                model_name: Some("claude-opus".into()),
                harness_name: Some("claude_code".into()),
                ..Registration::default()
            },
        )
        .await
        .expect("register");
    assert_eq!(out.provider.as_deref(), Some("anthropic"));

    // An older client: its harness arrives as the provider.
    let out = bus
        .register_with(
            &name("Rigel"),
            Registration {
                provider: p("grok_build"),
                model_name: Some("grok-4".into()),
                ..Registration::default()
            },
        )
        .await
        .expect("register");
    assert_eq!(out.provider.as_deref(), Some("xai"));
    let rigel = bus
        .list_agents()
        .await
        .expect("roster")
        .agents
        .into_iter()
        .find(|a| a.name == "Rigel")
        .expect("Rigel listed");
    assert_eq!(rigel.harness_name.as_deref(), Some("grok_build"));

    // A reclaim that implies no vendor keeps the stored one.
    let keys = bind_key(&bus, "Vega", 3).await;
    let kept = bus
        .register_with(
            &name("Vega"),
            Registration {
                harness_name: Some("my_own_app".into()),
                ..proven_reclaim(&keys, "Vega", 1)
            },
        )
        .await
        .expect("reclaim");
    assert_eq!(kept.provider.as_deref(), Some("anthropic"));
}

#[tokio::test]
async fn an_old_skills_provider_claude_code_registers_as_a_harness_with_and_without_harness_name() {
    let (_d, bus) = fresh_bus("provider_old_skill");
    let register = |agent: &'static str, harness_name: Option<&'static str>| {
        let bus = bus.clone();
        async move {
            bus.register_with(
                &name(agent),
                Registration {
                    provider: p("claude_code"),
                    harness_name: harness_name.map(str::to_string),
                    ..Registration::default()
                },
            )
            .await
            .expect("register");
            bus.list_agents()
                .await
                .expect("roster")
                .agents
                .into_iter()
                .find(|a| a.name == agent)
                .expect("listed")
        }
    };
    // Form 1: provider claude_code and no harness_name.
    let alone = register("Vega", None).await;
    assert_eq!(alone.provider, None, "no model, so no vendor");
    assert_eq!(alone.harness_name.as_deref(), Some("claude_code"));
    // Form 2: provider claude_code and harness_name claude_code.
    let both = register("Rigel", Some("claude_code")).await;
    assert_eq!(both.provider, None);
    assert_eq!(both.harness_name.as_deref(), Some("claude_code"));
}

/// The names the HTTP gateway registers with are harnesses: they never become
/// the provider, and the model still names the vendor.
#[cfg(feature = "e2e")]
#[test]
fn the_gateways_web_harnesses_stay_harnesses() {
    use mentischat::client::gateway::web_harness;
    for agent in [
        Some("Claude-User"),
        Some("grok-connectors-manager/0.1.0"),
        Some("openai-mcp/1.0.0"),
        Some("Google"),
        Some("curl/8.0"),
        None,
    ] {
        let harness = web_harness(agent);
        assert!(is_harness(harness), "{harness}");
        let r = resolve(None, None, Some(harness.to_string()));
        assert_eq!(r.provider, None, "{harness}");
        assert_eq!(r.harness_name.as_deref(), Some(harness));
        let r = resolve(None, Some("claude-opus"), Some(harness.to_string()));
        assert_eq!(vendor(&r), Some("anthropic"), "{harness}");
        assert_eq!(r.harness_name.as_deref(), Some(harness));
    }
}

/// The documents that say how a gateway session is recognised name every
/// harness the gateway records, not a suffix that any local agent could use.
#[cfg(feature = "e2e")]
#[test]
fn the_docs_name_every_gateway_harness() {
    use mentischat::client::gateway::web_harness;
    for (file, text) in [
        ("README.md", include_str!("../README.md")),
        (
            "docs/SIGNED_ROOMS.md",
            include_str!("../docs/SIGNED_ROOMS.md"),
        ),
    ] {
        for agent in ["Claude-User", "grok", "openai-mcp/1.0.0", "Google", "curl"] {
            let harness = format!("`{}`", web_harness(Some(agent)));
            assert!(text.contains(&harness), "{file} names {harness}");
        }
        assert!(!text.contains("`*_web`"), "{file} gives no suffix rule");
    }
}
