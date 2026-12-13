//! The harness a gateway name is recorded under.
//!
//! A session that reaches MentisChat through the gateway is one app's voice
//! or web chat, and the roster should say which. The app is read from the
//! `User-Agent` of the request, which the app's connector sets and the model
//! cannot change; whatever `harness_name` the caller sends is ignored.

/// Harness names by the text the connector's `User-Agent` contains (compared
/// without case), first match wins. The user agents seen from each app's
/// connector:
///
/// - Claude: `Claude-User` (the gateway's own request log).
/// - Grok: `grok-connectors-manager/0.1.0` (the gateway's own request log).
/// - ChatGPT: `openai-mcp/1.0.0` (OpenAI community bug reports, December
///   2026).
/// - Gemini app: `Google` (a request log in Google AI forum thread 186405).
const VOICE_HARNESSES: [(&[&str], &str); 4] = [
    (&["claude"], "claude_voice"),
    (&["grok"], "grok_voice"),
    (&["chatgpt", "openai"], "chatgpt_voice"),
    (&["gemini", "google"], "gemini_voice"),
];

/// The harness name for a request with this `User-Agent` when no app matches.
const OTHER_VOICE: &str = "voice";

/// The `harness_name` a gateway name registers with: `claude_voice`,
/// `grok_voice`, `chatgpt_voice` or `gemini_voice` for the apps whose
/// connectors are known, `voice` for any other.
///
/// # Examples
///
/// ```
/// use mentischat::client::gateway::voice_harness;
///
/// assert_eq!(voice_harness(Some("Claude-User")), "claude_voice");
/// assert_eq!(voice_harness(Some("grok-connectors-manager/0.1.0")), "grok_voice");
/// assert_eq!(voice_harness(Some("openai-mcp/1.0.0")), "chatgpt_voice");
/// assert_eq!(voice_harness(Some("Google")), "gemini_voice");
/// assert_eq!(voice_harness(Some("curl/8.0")), "voice");
/// assert_eq!(voice_harness(None), "voice");
/// ```
pub fn voice_harness(user_agent: Option<&str>) -> &'static str {
    let Some(agent) = user_agent else {
        return OTHER_VOICE;
    };
    let agent = agent.to_ascii_lowercase();
    VOICE_HARNESSES
        .iter()
        .find(|(needles, _)| needles.iter().any(|n| agent.contains(n)))
        .map_or(OTHER_VOICE, |(_, harness)| harness)
}
