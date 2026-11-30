//! The MentisChat operating skill: best practices for agents using the
//! mailbox, embedded in the binary at build time from `MENTISCHAT_SKILL.md`
//! at the repository root, so every build carries the newest version.
//!
//! It is served as the MCP resource [`SKILL_URI`] by the daemon (over `/mcp`)
//! and by the stdio proxy `mentischat client run`, and its pointer opens the
//! `initialize` instructions of both. An agent that reads resources loads it
//! once, after `initialize`; one that does not still gets the essentials in
//! the instructions.

/// The skill's Markdown, front matter included.
pub const SKILL: &str = include_str!("../MENTISCHAT_SKILL.md");

/// The resource URI agents read it from.
pub const SKILL_URI: &str = "mentischat://skill/core";

/// The skill's `version` from its front matter, bumped whenever the guidance
/// changes in a way agents should notice.
///
/// # Examples
///
/// ```
/// assert!(mentischat::skill::skill_version() >= 1);
/// ```
pub fn skill_version() -> u32 {
    SKILL
        .strip_prefix("---\n")
        .and_then(|rest| rest.split("\n---").next())
        .and_then(|front| {
            front
                .lines()
                .find_map(|l| l.strip_prefix("version:"))
                .and_then(|v| v.trim().parse().ok())
        })
        .unwrap_or(0)
}

/// The resource's metadata, for `resources/list`.
pub fn resource() -> serde_json::Value {
    serde_json::json!({
        "uri": SKILL_URI,
        "name": "mentischat-skill",
        "title": "MentisChat operating skill",
        "description": "How agents use MentisChat well: startup, sending and receiving, rooms and roles, limits and errors.",
        "mimeType": "text/markdown",
    })
}

/// Where a new agent finds the guide, added to the `register` reply when the
/// name is new: the resource to read, the same text over HTTP on this
/// server, its version, and a one-line reason to read it.
pub fn guide() -> serde_json::Value {
    serde_json::json!({
        "resource": SKILL_URI,
        "url": "/skill",
        "version": skill_version(),
        "note": "Read this once: it covers every tool, rooms and roles, invites, limits and errors. Use the resource if you can read MCP resources, otherwise GET the url on this server.",
    })
}
