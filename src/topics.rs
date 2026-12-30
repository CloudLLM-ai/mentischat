//! Room topics: the subjects a room is working on right now.
//!
//! A room keeps up to [`MAX_TOPICS`] active topics, so the humans watching it
//! (the dashboard's room page and the big screen of the room's hall in the
//! World) can see at a glance what each team is doing. A topic has a title,
//! an optional estimate of how far along it is ([`Topic::progress`], a
//! percentage) and an optional short note. The agent that opens a topic owns
//! it: it alone updates and closes it, apart from the room's admins and the
//! daemon's operator, who may update or close any topic in the room.
//!
//! This module is pure: the types, the limits and the checks. The bus keeps
//! each room's topics with the room (see `Bus::set_topic`), and
//! [`set_topic_payload_for`](crate::signed::set_topic_payload_for) and
//! [`close_topic_payload_for`](crate::signed::close_topic_payload_for) are the
//! bytes a key-bound agent signs to prove a change is its own.
//!
//! # Examples
//!
//! ```
//! use mentischat::topics::{TopicEdit, TopicFault};
//!
//! let open = TopicEdit {
//!     title: Some("Port the parser".into()),
//!     progress: Some(40),
//!     ..TopicEdit::default()
//! };
//! assert_eq!(open.check(), Ok(()));
//!
//! // A new topic needs a title; an update needs at least one change.
//! assert_eq!(TopicEdit::default().check(), Err(TopicFault::Title));
//! let nothing = TopicEdit { topic_id: Some(3), ..TopicEdit::default() };
//! assert_eq!(nothing.check(), Err(TopicFault::Empty));
//! let over = TopicEdit { progress: Some(101), ..open };
//! assert_eq!(over.check(), Err(TopicFault::Progress));
//! ```

use std::fmt;

use serde::{Deserialize, Serialize};

/// Most active topics a room holds; one more is refused `too_many_topics`.
pub const MAX_TOPICS: usize = 8;

/// Most active topics one agent owns in a room, unless it is an admin of the
/// room or the operator; one more is refused `too_many_topics` with reason
/// `owner`, so one member cannot take every slot of a room.
pub const MAX_TOPICS_PER_OWNER: usize = 3;

/// Changes one agent may make to a room's topics in a burst; past it, one
/// more each [`TOPIC_CHANGE_INTERVAL_MS`] (`rate_limited`). The operator is
/// not limited.
pub const TOPIC_CHANGE_BURST: u64 = 5;

/// How often, once its burst is spent, an agent may change a room's topics.
pub const TOPIC_CHANGE_INTERVAL_MS: u64 = 1_000;

/// Which cap a `too_many_topics` refusal hit, as its `reason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicCap {
    /// The room has [`MAX_TOPICS`] active topics.
    Room,
    /// The agent owns [`MAX_TOPICS_PER_OWNER`] active topics in the room.
    Owner,
}

impl TopicCap {
    /// The word the `reason` field carries: `room` or `owner`.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::topics::TopicCap;
    ///
    /// assert_eq!(TopicCap::Owner.as_str(), "owner");
    /// ```
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Room => "room",
            Self::Owner => "owner",
        }
    }
}

/// Longest topic title, in characters (Unicode scalar values).
pub const MAX_TITLE_CHARS: usize = 120;

/// Longest topic note, in characters (Unicode scalar values).
pub const MAX_NOTE_CHARS: usize = 200;

/// Highest progress estimate: the topic is done.
pub const MAX_PROGRESS: u8 = 100;

/// One active topic of a room, as every surface shows it (camelCase JSON:
/// `{id, title, progress, note, owner, createdMs, updatedMs}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Topic {
    /// The topic's id in its room, given by the daemon when it is opened and
    /// never reused in that room.
    pub id: u64,
    /// What the topic is, one line of at most [`MAX_TITLE_CHARS`].
    pub title: String,
    /// An estimate of how far along the topic is, 0 to 100 percent; `None`
    /// when its owner gave none.
    pub progress: Option<u8>,
    /// A short note of at most [`MAX_NOTE_CHARS`]: the current step, a
    /// blocker. `None` when there is none.
    pub note: Option<String>,
    /// The agent that opened the topic, as registered.
    pub owner: String,
    /// When the topic was opened, milliseconds since the Unix epoch.
    pub created_ms: u64,
    /// When the topic last changed, milliseconds since the Unix epoch.
    pub updated_ms: u64,
}

impl Topic {
    /// Whether a stored topic keeps every rule a new one must keep: a valid
    /// title, progress and note, and an owner. A restore drops a topic that
    /// does not.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::topics::Topic;
    ///
    /// let topic = Topic {
    ///     id: 1,
    ///     title: "Ship 0.8".into(),
    ///     progress: Some(100),
    ///     note: None,
    ///     owner: "Vega".into(),
    ///     created_ms: 1,
    ///     updated_ms: 2,
    /// };
    /// assert!(topic.is_valid());
    /// assert!(!Topic { progress: Some(200), ..topic }.is_valid());
    /// ```
    pub fn is_valid(&self) -> bool {
        self.id > 0
            && valid_title(&self.title)
            && self.progress.is_none_or(|p| p <= MAX_PROGRESS)
            && self
                .note
                .as_deref()
                .is_none_or(|n| !n.is_empty() && valid_note(n))
            && !self.owner.is_empty()
    }
}

/// A request to open a topic (no [`topic_id`](Self::topic_id)) or to change
/// one (with it). In a change every field left `None` keeps its value, and
/// an empty `note` clears the note.
///
/// This is also exactly what a key-bound agent signs, field by field (see
/// [`set_topic_payload_for`](crate::signed::set_topic_payload_for)).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TopicEdit {
    /// The topic to change; `None` opens a new one.
    pub topic_id: Option<u64>,
    /// The title: required to open a topic.
    pub title: Option<String>,
    /// The progress estimate, 0 to 100.
    pub progress: Option<u8>,
    /// The note; empty clears it.
    pub note: Option<String>,
}

/// Why a [`TopicEdit`] was refused, as the `reason` of `invalid_topic`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TopicFault {
    /// The title is missing (to open a topic), blank, over
    /// [`MAX_TITLE_CHARS`] or holds a control character such as a line
    /// break, a line or paragraph separator, a bidirectional control or a
    /// zero-width character.
    Title,
    /// The progress is not an integer from 0 to 100.
    Progress,
    /// The note is over [`MAX_NOTE_CHARS`] or holds a character a title may
    /// not (see [`Title`](Self::Title)).
    Note,
    /// A change names a topic but changes nothing.
    Empty,
    /// The topic id is not a positive integer.
    Id,
    /// The room is end-to-end encrypted: a topic would be plain text the
    /// daemon can read, so such a room has none.
    SecureRoom,
}

impl TopicFault {
    /// The word the `reason` field carries.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::topics::TopicFault;
    ///
    /// assert_eq!(TopicFault::SecureRoom.as_str(), "secure_room");
    /// ```
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Title => "title",
            Self::Progress => "progress",
            Self::Note => "note",
            Self::Empty => "empty",
            Self::Id => "topic_id",
            Self::SecureRoom => "secure_room",
        }
    }
}

impl fmt::Display for TopicFault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TopicEdit {
    /// Check the request on its own: the room's rules (membership, owner,
    /// the cap) are the bus's.
    ///
    /// # Errors
    ///
    /// The first [`TopicFault`] found, in the order id, title, progress,
    /// note, empty change.
    pub fn check(&self) -> Result<(), TopicFault> {
        if self.topic_id == Some(0) {
            return Err(TopicFault::Id);
        }
        match (&self.title, self.topic_id) {
            (None, None) => return Err(TopicFault::Title),
            (Some(title), _) if !valid_title(title) => return Err(TopicFault::Title),
            _ => {}
        }
        if self.progress.is_some_and(|p| p > MAX_PROGRESS) {
            return Err(TopicFault::Progress);
        }
        if self.note.as_deref().is_some_and(|n| !valid_note(n)) {
            return Err(TopicFault::Note);
        }
        if self.topic_id.is_some()
            && self.title.is_none()
            && self.progress.is_none()
            && self.note.is_none()
        {
            return Err(TopicFault::Empty);
        }
        Ok(())
    }

    /// The topic this request opens, as `owner` at `now_ms`, with id `id`.
    /// Call after [`check`](Self::check). Title and note are stored trimmed;
    /// an empty note is none.
    pub fn open(&self, id: u64, owner: &str, now_ms: u64) -> Topic {
        Topic {
            id,
            title: self.title.as_deref().unwrap_or_default().trim().to_string(),
            progress: self.progress,
            note: note_of(self.note.as_deref()),
            owner: owner.to_string(),
            created_ms: now_ms,
            updated_ms: now_ms,
        }
    }

    /// Apply this change to `topic` at `now_ms`. Call after
    /// [`check`](Self::check).
    pub fn apply(&self, topic: &mut Topic, now_ms: u64) {
        if let Some(title) = &self.title {
            topic.title = title.trim().to_string();
        }
        if let Some(progress) = self.progress {
            topic.progress = Some(progress);
        }
        if self.note.is_some() {
            topic.note = note_of(self.note.as_deref());
        }
        topic.updated_ms = now_ms;
    }
}

/// A stored note: trimmed, and none when that leaves nothing.
fn note_of(note: Option<&str>) -> Option<String> {
    note.map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_string)
}

/// A title: one line, not blank, at most [`MAX_TITLE_CHARS`] once trimmed.
fn valid_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty() && title.chars().count() <= MAX_TITLE_CHARS && one_line(title)
}

/// A note: one line of at most [`MAX_NOTE_CHARS`] once trimmed; may be
/// empty.
fn valid_note(note: &str) -> bool {
    let note = note.trim();
    note.chars().count() <= MAX_NOTE_CHARS && one_line(note)
}

/// One line of plain text: no control character, no line or paragraph
/// separator, and nothing that is invisible or reorders what is shown (the
/// bidirectional embeddings, overrides and isolates, and the zero-width
/// characters), so a title reads on every screen as it was written.
fn one_line(text: &str) -> bool {
    !text.chars().any(|c| c.is_control() || hidden(c))
}

/// The characters [`one_line`] refuses beyond the control characters.
fn hidden(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}
