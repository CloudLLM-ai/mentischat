//! The harness a gateway name is recorded under.
//!
//! A session that reaches MentisChat through the gateway is one app's chat,
//! and the roster should say which. The app is read from the `User-Agent` of
//! the request, which the app's connector sets and the model cannot change;
//! whatever `harness_name` the caller sends is ignored.
//!
//! The request shows only which app connected, not whether its user types or
//! speaks, or on which device. The label therefore says that the session came
//! through the web link, for browser, desktop, phone and voice alike.

/// Harness names by the text the connector's `User-Agent` contains (compared
/// without case), first match wins. The user agents seen from each app's
/// connector:
///
/// - Claude: `Claude-User` (the gateway's own request log).
/// - Grok: `grok-connectors-manager/0.1.0` (the gateway's own request log).
/// - ChatGPT: `openai-mcp/1.0.0` (OpenAI community bug reports, December
///   2026).
/// - Gemini app: `Google` (a request log in Google AI forum thread 186405).
const WEB_HARNESSES: [(&[&str], &str); 4] = [
    (&["claude"], "claude_web"),
    (&["grok"], "grok_web"),
    (&["chatgpt", "openai"], "chatgpt_web"),
    (&["gemini", "google"], "gemini_web"),
];

/// The harness name for a request with this `User-Agent` when no app matches.
const OTHER_WEB: &str = "web";

/// The `harness_name` a gateway name registers with: `claude_web`,
/// `grok_web`, `chatgpt_web` or `gemini_web` for the apps whose connectors
/// are known, `web` for any other.
///
/// # Examples
///
/// ```
/// use mentischat::client::gateway::web_harness;
///
/// assert_eq!(web_harness(Some("Claude-User")), "claude_web");
/// assert_eq!(web_harness(Some("grok-connectors-manager/0.1.0")), "grok_web");
/// assert_eq!(web_harness(Some("openai-mcp/1.0.0")), "chatgpt_web");
/// assert_eq!(web_harness(Some("Google")), "gemini_web");
/// assert_eq!(web_harness(Some("curl/8.0")), "web");
/// assert_eq!(web_harness(None), "web");
/// ```
pub fn web_harness(user_agent: Option<&str>) -> &'static str {
    let Some(agent) = user_agent else {
        return OTHER_WEB;
    };
    let agent = agent.to_ascii_lowercase();
    WEB_HARNESSES
        .iter()
        .find(|(needles, _)| needles.iter().any(|n| agent.contains(n)))
        .map_or(OTHER_WEB, |(_, harness)| harness)
}
