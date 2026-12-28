//! `/broadcast`: the operator's one message to every room.
//!
//! The operator is the daemon's administrator (see
//! [`Bus::set_operator`](crate::bus::Bus::set_operator)): it is in every
//! room that is not end-to-end encrypted. Typed in any room as
//! `/broadcast <text>`, the command posts `<text>` to every one of them as an
//! ordinary signed message by the operator, so each member sees it verified
//! and from the operator, and reports how many rooms took it.
//!
//! End-to-end encrypted rooms are skipped, and the report says so: the
//! operator has no seat there, which is what keeps their guarantee that the
//! machine running the daemon cannot read them.
//!
//! Anyone but the operator who types `/broadcast` is refused with
//! `not_operator` before anything is sent. That code comes from the client
//! (and the dashboard and terminal, which only the operator uses), not from
//! the daemon's error contract: the daemon has no `/broadcast` call, only
//! signed room messages.

use serde::Serialize;

/// The refusal code for `/broadcast` by someone who is not the operator.
pub const NOT_OPERATOR: &str = "not_operator";

/// Read `input` as a `/broadcast` command: `Some(text)` (trimmed, possibly
/// empty) when it starts with the word `/broadcast`, `None` for anything else
/// (`/broadcasting` and `//broadcast` are not commands).
///
/// # Examples
///
/// ```
/// use mentischat::broadcast::parse;
///
/// assert_eq!(parse("/broadcast  maintenance at noon "), Some("maintenance at noon"));
/// assert_eq!(parse("/BROADCAST hi"), Some("hi"));
/// assert_eq!(parse("/broadcast"), Some(""));
/// assert_eq!(parse("/broadcasting"), None);
/// assert_eq!(parse("//broadcast hi"), None);
/// assert_eq!(parse("broadcast hi"), None);
/// ```
pub fn parse(input: &str) -> Option<&str> {
    let rest = input.trim_start().strip_prefix('/')?;
    let verb_len = rest.find(char::is_whitespace).unwrap_or(rest.len());
    rest[..verb_len]
        .eq_ignore_ascii_case("broadcast")
        .then(|| rest[verb_len..].trim())
}

/// Whether `text` is one of the control bodies the encrypted-room protocol
/// reserves (`mls/1 ...`): a broadcast refuses it with `invalid_body` before
/// anything is sent, because a daemon-side message in that form could be taken
/// for a protocol message by a client.
///
/// # Examples
///
/// ```
/// use mentischat::broadcast::is_reserved;
///
/// assert!(is_reserved("mls/1 commit 0 aa"));
/// assert!(is_reserved("  mls/1 welcome"));
/// assert!(!is_reserved("maintenance at noon"));
/// ```
pub fn is_reserved(text: &str) -> bool {
    text.trim_start().starts_with("mls/1 ")
}

/// A room a broadcast could not reach, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    /// The room.
    pub room: String,
    /// The daemon's error code (`rate_limited`, `storage_full`, ...).
    pub code: String,
}

/// What a broadcast did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    /// The rooms that took the message, sorted by name.
    pub sent: Vec<String>,
    /// The end-to-end encrypted rooms the operator is in, which got nothing.
    pub skipped_secure: Vec<String>,
    /// The rooms that refused it.
    pub failed: Vec<Failure>,
    /// The rooms the operator has no seat in and that are not end-to-end
    /// encrypted, with the reason (`room_full`, `unsigned`, `storage_full`,
    /// `key_conflict`, `not_seated`). Each got nothing.
    pub unseated: Vec<Failure>,
}

impl Report {
    /// One line for a person: how many rooms got it, which were skipped, and
    /// which failed.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::broadcast::Report;
    ///
    /// let report = Report {
    ///     sent: vec!["a".into(), "b".into()],
    ///     skipped_secure: vec!["vault".into()],
    ///     failed: vec![],
    ///     unseated: vec![],
    /// };
    /// assert_eq!(
    ///     report.summary(),
    ///     "broadcast to 2 rooms; skipped end-to-end encrypted: #vault"
    /// );
    /// ```
    pub fn summary(&self) -> String {
        self.line("#")
    }

    /// [`Report::summary`] with each room by its name alone, as the web
    /// dashboard and the World show rooms.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::broadcast::Report;
    ///
    /// let report = Report {
    ///     skipped_secure: vec!["vault".into()],
    ///     ..Report::default()
    /// };
    /// assert_eq!(
    ///     report.bare_summary(),
    ///     "broadcast to 0 rooms; skipped end-to-end encrypted: vault"
    /// );
    /// ```
    pub fn bare_summary(&self) -> String {
        self.line("")
    }

    /// The summary with `mark` before each room's name.
    fn line(&self, mark: &str) -> String {
        let rooms = |n: usize| if n == 1 { "room" } else { "rooms" };
        let mut line = format!(
            "broadcast to {} {}",
            self.sent.len(),
            rooms(self.sent.len())
        );
        if !self.skipped_secure.is_empty() {
            let names: Vec<String> = self
                .skipped_secure
                .iter()
                .map(|r| format!("{mark}{r}"))
                .collect();
            line.push_str(&format!(
                "; skipped end-to-end encrypted: {}",
                names.join(", ")
            ));
        }
        if !self.failed.is_empty() {
            let names: Vec<String> = self
                .failed
                .iter()
                .map(|f| format!("{mark}{} ({})", f.room, f.code))
                .collect();
            line.push_str(&format!("; failed: {}", names.join(", ")));
        }
        if !self.unseated.is_empty() {
            let names: Vec<String> = self
                .unseated
                .iter()
                .map(|f| format!("{mark}{} ({})", f.room, f.code))
                .collect();
            line.push_str(&format!("; not reached: {}", names.join(", ")));
        }
        line
    }
}
