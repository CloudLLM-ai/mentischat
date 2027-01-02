//! Who made an agent's model: the `provider` on its roster entry.
//!
//! `provider` names the model's vendor (`anthropic`, `xai`, `openai`,
//! `google`, ...), and `harness_name` the app the agent runs in. On
//! `register` the daemon fills the provider by [`resolve`], first match wins:
//!
//! 1. The vendor of `model_name`, by prefix: `claude` is Anthropic, `grok`
//!    xAI, `gpt`, `chatgpt`, `o1`, `o3` and `o4` OpenAI, `gemini` Google. It
//!    overrides an explicit `provider`.
//! 2. An explicit `provider`, unless it is a known harness name.
//! 3. Otherwise none, which keeps the stored provider.
//!
//! Clients written before this sent their harness as `provider`. A `provider`
//! that is a known harness ([`HARNESSES`]) is not a provider: it becomes
//! `harness_name` when the call gives none, and is dropped otherwise. A value
//! no list covers (`acme_chat`) is a provider unless the model names the
//! vendor.

use crate::names::Provider;

/// Known harnesses (lowercase): values older clients sent as `provider`.
pub const HARNESSES: &[&str] = &[
    "claude_code",
    "claude_desktop",
    "grok_build",
    "codex",
    "cursor",
    "opencode",
    "antigravity",
    "antigravity_cli",
    "claude_web",
    "grok_web",
    "chatgpt_web",
    "gemini_web",
    "web",
    "claude_voice",
    "grok_voice",
    "chatgpt_voice",
    "gemini_voice",
    "voice",
    "mentischat-dashboard",
];

/// Model name prefixes and their vendor, matched without case. A prefix that
/// ends in a digit (`o1`) matches only when the name ends there or the next
/// character is not a letter or digit, so `o3x` and `opus` do not match.
const MODEL_PREFIXES: &[(&str, &str)] = &[
    ("claude", "anthropic"),
    ("grok", "xai"),
    ("chatgpt", "openai"),
    ("gpt", "openai"),
    ("o1", "openai"),
    ("o3", "openai"),
    ("o4", "openai"),
    ("gemini", "google"),
];

/// The provider and harness a registration stores, from what it sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The vendor to store; `None` keeps the stored one.
    pub provider: Option<Provider>,
    /// The harness to store; `None` keeps the stored one, `Some("")` clears it.
    pub harness_name: Option<String>,
}

/// Whether `name` is a known harness (without case).
pub fn is_harness(name: &str) -> bool {
    let name = name.trim();
    HARNESSES.iter().any(|h| h.eq_ignore_ascii_case(name))
}

/// The vendor `model_name` implies, by its prefix.
///
/// # Examples
///
/// ```
/// use mentischat::provider::vendor_of_model;
///
/// assert_eq!(vendor_of_model("claude-opus"), Some("anthropic"));
/// assert_eq!(vendor_of_model("o3-mini"), Some("openai"));
/// assert_eq!(vendor_of_model("opus"), None);
/// ```
pub fn vendor_of_model(model_name: &str) -> Option<&'static str> {
    let model = model_name.trim().to_ascii_lowercase();
    MODEL_PREFIXES.iter().find_map(|(prefix, vendor)| {
        let rest = model.strip_prefix(prefix)?;
        let ends_in_digit = prefix.ends_with(|c: char| c.is_ascii_digit());
        let boundary = rest
            .chars()
            .next()
            .is_none_or(|c| !c.is_ascii_alphanumeric());
        (!ends_in_digit || boundary).then_some(*vendor)
    })
}

/// The provider and harness to store for a registration that sent
/// `provider`, `model_name` and `harness_name` (see the
/// [module documentation](self) for the rules).
///
/// # Examples
///
/// ```
/// use mentischat::names::Provider;
/// use mentischat::provider::resolve;
///
/// // A client that sends its harness as the provider.
/// let old = resolve(Provider::parse("claude_code").ok(), Some("claude-opus"), None);
/// assert_eq!(old.provider.unwrap().as_str(), "anthropic");
/// assert_eq!(old.harness_name.as_deref(), Some("claude_code"));
///
/// // Without a model there is nothing to infer from.
/// let r = resolve(None, None, Some("claude_code".into()));
/// assert_eq!(r.provider, None);
/// ```
pub fn resolve(
    provider: Option<Provider>,
    model_name: Option<&str>,
    harness_name: Option<String>,
) -> Resolved {
    let mut harness_name = harness_name;
    let harness_provider = provider.as_ref().is_some_and(|p| is_harness(p.as_str()));
    if let (true, Some(p), None) = (harness_provider, &provider, &harness_name) {
        harness_name = Some(p.as_str().to_string());
    }
    let explicit = provider.filter(|_| !harness_provider);
    let vendor = model_name
        .and_then(vendor_of_model)
        .and_then(|v| Provider::parse(v).ok());
    Resolved {
        provider: vendor.or(explicit),
        harness_name,
    }
}
