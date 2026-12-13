//! `provider` is the model's vendor: kept when given, inferred from the model
//! or a single-vendor harness, and an older client's harness-as-provider read
//! as the harness. Through `resolve` and through `register`.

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
fn every_single_vendor_harness_names_its_vendor() {
    let rows = [
        ("claude_code", Some("anthropic")),
        ("claude_desktop", Some("anthropic")),
        ("grok_build", Some("xai")),
        ("codex", Some("openai")),
        ("cursor", None),
        ("opencode", None),
        ("antigravity", None),
        ("antigravity_cli", None),
        ("gateway", None),
        ("mentischat-dashboard", None),
    ];
    assert_eq!(rows.len(), HARNESSES.len(), "every harness is tested");
    for (harness, want) in rows {
        assert!(is_harness(harness), "{harness}");
        let r = resolve(None, None, Some(harness.to_string()));
        assert_eq!(vendor(&r), want, "{harness}");
        assert_eq!(r.harness_name.as_deref(), Some(harness));
    }
    assert!(is_harness("Claude_Code"), "without case");
    assert!(!is_harness("anthropic"));
}

#[test]
fn an_explicit_vendor_is_kept_whatever_the_model_or_harness() {
    let r = resolve(p("Anthropic"), Some("gpt-5"), Some("codex".into()));
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name.as_deref(), Some("codex"));
    // Any value that is not a harness counts as a vendor, known or not.
    let r = resolve(p("mistral"), None, None);
    assert_eq!(vendor(&r), Some("mistral"));
    assert_eq!(r.harness_name, None);
}

#[test]
fn the_model_decides_before_the_harness() {
    let r = resolve(None, Some("gemini-3"), Some("claude_code".into()));
    assert_eq!(vendor(&r), Some("google"));
    let r = resolve(None, Some("claude-opus"), Some("opencode".into()));
    assert_eq!(vendor(&r), Some("anthropic"));
}

#[test]
fn a_harness_sent_as_provider_by_an_older_client_is_read_as_the_harness() {
    // No harness_name: the provider becomes it.
    let r = resolve(p("Claude_Code"), None, None);
    assert_eq!(vendor(&r), Some("anthropic"));
    assert_eq!(r.harness_name.as_deref(), Some("claude_code"));
    let r = resolve(p("cursor"), Some("grok-4"), None);
    assert_eq!(vendor(&r), Some("xai"));
    assert_eq!(r.harness_name.as_deref(), Some("cursor"));
    let r = resolve(p("opencode"), None, None);
    assert_eq!(vendor(&r), None, "a multi-vendor harness infers nothing");
    assert_eq!(r.harness_name.as_deref(), Some("opencode"));
    // A harness_name too: it is kept and the harness-valued provider dropped.
    let r = resolve(p("claude_code"), None, Some("cursor".into()));
    assert_eq!(vendor(&r), None);
    assert_eq!(r.harness_name.as_deref(), Some("cursor"));
    let r = resolve(p("grok_build"), None, Some("grok_build".into()));
    assert_eq!(vendor(&r), Some("xai"));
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
