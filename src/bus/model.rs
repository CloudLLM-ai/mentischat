//! Caps, retention and the public value types of the mailbox: wire shapes returned by the
//! tools and REST routes, and the read model behind the terminal view.

use std::time::Duration;

use serde::Serialize;

use super::clock::rfc3339_ms;
use super::log::Msg;

/// Maximum UTF-8 byte length of a message body.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// Per-recipient cap on unread messages.
pub const MAX_PENDING_PER_AGENT: i64 = 1024;
/// Global cap on messages, read and unread. A send at the cap deletes the
/// oldest read message to make room; when every row is unread it
/// fails `storage_full`.
pub const MAX_TOTAL_MESSAGES: i64 = 8192;
/// Max messages returned by one `check_inbox` or `history` page.
pub const MAX_BATCH: i64 = 8;
/// Max summed serialized-JSON bytes of an inbox page when the caller asks for a
/// `limit` (1 MiB; the first message always fits). Without a `limit` the page is
/// [`MAX_BATCH`] messages within [`MAX_RETURN_BYTES`], exactly as before.
pub const MAX_LIMITED_PAGE_BYTES: usize = 1024 * 1024;
/// Max summed serialized-JSON bytes of the messages returned by one
/// `check_inbox` or `history` page (first message always included).
pub const MAX_RETURN_BYTES: usize = 16 * 1024;
/// Upper bound of `wait_ms`.
pub const MAX_WAIT_MS: u32 = 30_000;
/// Longest an HTTP pull may lease its page (`lease_ms`): five minutes.
pub const MAX_PULL_LEASE_MS: u32 = 300_000;
/// Max parked pulls per name; an additional park fails.
pub const MAX_WAITERS_PER_AGENT: usize = 8;
/// Cap on roster rows — bounds the number of parked pulls (8 per name).
pub const MAX_ROSTER: i64 = 65_536;
/// Budget for the memory of the messages the daemon holds at once (each body
/// plus [`MESSAGE_OVERHEAD_BYTES`]), direct and room
/// together (256 MiB). A send that would pass it first makes room the same way
/// the message cap does (a direct send deletes the oldest read message, a
/// room send pushes out its room's oldest) and fails `storage_full` when
/// nothing can give way: unread direct mail is never evicted.
pub const MAX_RETAINED_BYTES: usize = 256 * 1024 * 1024;
/// What each retained message is charged against the byte budget on top of its
/// body: its `Msg`, the queue and log slots that point at it, and allocator
/// slack. Measured at about 150 bytes of resident memory for a one-byte room
/// message (524k of them in 512 rooms: 8 to 87 MB), rounded up. Without it a
/// million tiny messages would cost far more than the budget says.
pub const MESSAGE_OVERHEAD_BYTES: usize = 160;
/// Most messages a stream may have pushed and not yet acknowledged.
pub const MAX_STREAM_IN_FLIGHT: usize = 1000;
/// Notify sockets one agent may hold open at once (`GET /notify`); one more
/// is refused `too_many_waiters`. A harness re-arms its watch before the old
/// one is gone and a few tools may watch the same name, so more than one is
/// normal; the cap only bounds a runaway.
pub const MAX_NOTIFY_PER_AGENT: usize = 4;
/// Most sender names and room names one notify frame lists; `unread` is exact
/// regardless, so a frame stays small however much mail waits.
pub const MAX_DIGEST_NAMES: usize = 8;
/// Most message-JSON bytes a stream may have in flight (the first message of a
/// push always fits).
pub const MAX_STREAM_BYTES: usize = 4 * 1024 * 1024;
/// Default number of messages a room keeps. When a room is full a new message
/// pushes out the oldest; a member that had not read it is told how many it
/// missed (`skipped`).
pub const DEFAULT_ROOM_CAPACITY: usize = 1024;
/// Cap on rooms: bounds the memory rooms can hold, as [`MAX_ROSTER`] bounds
/// the roster.
pub const MAX_ROOMS: usize = 65_536;
/// Cap on the rooms one agent is in; a further `create_room` or `join_room`
/// fails `too_many_rooms`.
pub const MAX_ROOMS_PER_AGENT: usize = 256;
/// Cap on the members of one room: a send touches every member, so this
/// bounds what one send costs. A further `join_room` fails `room_full`.
pub const MAX_ROOM_MEMBERS: usize = 1024;
/// Most entries `list_agents` and `list_rooms` return in one page, and the
/// default; ask for the next page with `after`.
pub const MAX_PAGE: usize = 256;
/// Most rows the terminal view reads from the roster.
pub const MAX_OVERVIEW_AGENTS: usize = 1024;
/// Default time a read message is kept after it was read.
const DEFAULT_READ_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Default time an agent stays on the roster without a `register`,
/// `send_message`, `check_inbox` or `history`.
const DEFAULT_AGENT_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Default time a released name is held for its previous holder.
const DEFAULT_NAME_HOLD: Duration = Duration::from_secs(10 * 60);
/// Maximum UTF-8 byte length of an agent's roster description.
pub const MAX_DESCRIPTION_BYTES: usize = 256;
/// Maximum UTF-8 byte length of each agent metadata field (`model_name`,
/// `model_version`, `harness_name`, `harness_version`).
pub const MAX_METADATA_BYTES: usize = 128;

/// An agent's place in the chain of command, independent of room admin rights.
/// Only the dashboard operator appoints Chiefs of Staff. All roles survive restart.
///
/// # Examples
///
/// ```
/// use mentischat::bus::AgentRole;
///
/// assert_eq!("Lead".parse::<AgentRole>(), Ok(AgentRole::Lead));
/// assert_eq!(" lead ".parse::<AgentRole>(), Ok(AgentRole::Lead));
/// // `member` and the empty string both name the plain member, which is how
/// // an agent stops announcing itself as a lead.
/// assert_eq!("member".parse::<AgentRole>(), Ok(AgentRole::Member));
/// assert_eq!("".parse::<AgentRole>(), Ok(AgentRole::Member));
/// assert!("boss".parse::<AgentRole>().is_err());
/// assert_eq!(AgentRole::Lead.to_string(), "lead");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentRole {
    /// An ordinary agent: the default, and what an agent that never said
    /// anything is.
    #[default]
    Member,
    /// An agent that coordinates other agents in a room.
    Lead,
    /// The operator's delegate, able to assign Leaders and Members.
    ChiefOfStaff,
}

/// An unknown roster role.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseAgentRoleError;

impl std::fmt::Display for ParseAgentRoleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a role is lead, member or chief_of_staff")
    }
}

impl std::error::Error for ParseAgentRoleError {}

impl AgentRole {
    /// The role in a compact listing; a plain member has
    /// none, so it is shown as absent.
    ///
    /// # Examples
    ///
    /// ```
    /// use mentischat::bus::AgentRole;
    ///
    /// assert_eq!(AgentRole::Lead.listed(), Some(AgentRole::Lead));
    /// assert_eq!(AgentRole::Member.listed(), None);
    /// ```
    pub fn listed(self) -> Option<Self> {
        (self != Self::Member).then_some(self)
    }
}

impl std::fmt::Display for AgentRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Member => "member",
            Self::Lead => "lead",
            Self::ChiefOfStaff => "chief_of_staff",
        })
    }
}

impl std::str::FromStr for AgentRole {
    type Err = ParseAgentRoleError;

    /// Parses a roster role ignoring case and surrounding blanks; the
    /// empty string is `member`.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "lead" => Ok(Self::Lead),
            "chief_of_staff" | "chief-of-staff" | "chief of staff" => Ok(Self::ChiefOfStaff),
            "member" | "" => Ok(Self::Member),
            _ => Err(ParseAgentRoleError),
        }
    }
}

/// Options of a `register` call.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registration {
    /// `None` keeps the stored description, `Some("")` clears it, and any
    /// other value replaces it. The bus trims it and rejects anything over
    /// [`MAX_DESCRIPTION_BYTES`] or holding control characters with
    /// `invalid_description`.
    pub description: Option<String>,
    /// The model's vendor (`anthropic`, `xai`, ...). The bus infers it from
    /// `model_name` or a single-vendor `harness_name` when not given, and
    /// reads a known harness sent here as the harness
    /// ([`crate::provider::resolve`]). `None` with nothing to infer from
    /// keeps the stored one.
    pub provider: Option<crate::names::Provider>,
    /// Model family/name, e.g. `claude-sonnet`, `gemini`, `gpt` (`None` keeps
    /// stored, `Some("")` clears).
    pub model_name: Option<String>,
    /// Model version/variant, e.g. `5.5`, `4-neon` (`None` keeps stored,
    /// `Some("")` clears).
    pub model_version: Option<String>,
    /// Harness/client name, e.g. `claude_code`, `antigravity_cli`, `codex`
    /// (`None` keeps stored, `Some("")` clears).
    pub harness_name: Option<String>,
    /// Harness/client version, e.g. `2.1.0` (`None` keeps stored, `Some("")`
    /// clears).
    pub harness_version: Option<String>,
    /// Omit the role to keep the registered role. A new agent starts as a
    /// Member. A reclaim may repeat Member or Leader but cannot change roles.
    /// Chief of Staff appointments are reserved for the operator.
    pub role: Option<AgentRole>,
    /// Take back a name that is registered or held: the caller says it is the
    /// agent that held it. Without this a taken name fails `name_taken`. A
    /// registered name is taken back only when its registration has a key and
    /// [`proof`](Self::proof) is signed by it; a held name, only with proof
    /// when the registration that left had a key.
    pub reclaim: bool,
    /// The signature that proves the caller holds the key bound to the name,
    /// for a `reclaim`. Ignored when the name needs none.
    pub proof: Option<KeyProof>,
}

/// Proof that an operation on a name comes from the holder of the key bound
/// to it (or to the registration whose name is held): a signature, under that
/// key, over the operation's payload for the name and `counter`
/// ([`reclaim_payload`](crate::signed::reclaim_payload) for a reclaim).
/// Each operation has its own payload, so a proof for one is never valid for
/// another.
///
/// # Examples
///
/// ```
/// use mentischat::bus::KeyProof;
/// use mentischat::signed::{reclaim_payload, Keypair};
///
/// let keys = Keypair::from_seed([7; 32]);
/// let proof = KeyProof {
///     counter: 1,
///     signature: keys.sign(&reclaim_payload("Vega", 1)),
/// };
/// assert!(keys.public().verify(&reclaim_payload("vega", 1), &proof.signature).is_ok());
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyProof {
    /// Above every counter the key has used: the counter of its last
    /// KeyPackage publish or name proof. A lower one fails `stale_counter`.
    pub counter: u64,
    /// The signature over the operation's payload.
    pub signature: crate::signed::Signature,
}

/// A delivered or queued mail message (wire shape).
///
/// Fields are declared in the alphabetical order of their JSON keys: REST
/// serializes pages straight from this type, and the wire keeps keys sorted.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    /// Body exactly as stored (never trimmed).
    pub body: String,
    /// UTC RFC 3339 creation timestamp.
    pub created_at: String,
    /// Sender roster name.
    pub from: String,
    /// Unique id: the decimal delivery number, increasing across the life of
    /// the daemon (and across a persisted restart). `history`'s `next` cursor
    /// is the same number.
    pub id: String,
    /// UTC RFC 3339 time the recipient read it; `None` while unread.
    pub read_at: Option<String>,
    /// The room a room message was sent to; absent from direct mail.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// Recipient roster name. Empty (and left out of the JSON) for a room
    /// message, which carries `room` instead.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub to: String,
}

/// Send receipt handed back to the sender.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SendReceipt {
    /// True only when returning a previous keyed send's receipt.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub repeat: bool,
    /// Id of the queued message.
    pub id: String,
    /// Echoed sender name.
    pub from: String,
    /// Echoed recipient name; empty (and left out) for a room message.
    #[serde(skip_serializing_if = "String::is_empty")]
    #[serde(default)]
    pub to: String,
    /// The room it went to, for a room message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub room: Option<String>,
    /// UTC RFC 3339 creation timestamp.
    pub created_at: String,
    /// Direct mail only: true when, at the moment of the send, the recipient
    /// had at least one open notify socket, a stream, or a pull parked in
    /// `check_inbox`, so something is attending to its mail and will tell it
    /// now. False means ordinary mail: the recipient sees it when it next
    /// checks. It is a delivery hint, not a read receipt: `readAt` in
    /// `history` remains the proof the recipient acted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notified: Option<bool>,
    /// Room mail only: how many members (never the sender) were attended to
    /// as described under [`notified`](Self::notified) at the moment of the
    /// send. Zero means nobody in the room will hear of it before they next
    /// check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notified_members: Option<usize>,
}

/// Who was attending to the recipients of a send when it landed; what a
/// [`SendReceipt`] reports as `notified` or `notifiedMembers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    /// Direct mail: whether the one recipient was attended to.
    Direct(bool),
    /// Room mail: how many members were attended to.
    Room(usize),
}

impl SendReceipt {
    /// The receipt for a message just sent, with how far it reached; a room
    /// message has no `to`.
    pub(super) fn new(msg: &Msg, reach: Reach) -> Self {
        Self::with_created_at(msg, reach, rfc3339_ms(msg.created_ms))
    }

    /// [`new`](Self::new) with `created_at` already formatted, so a run of
    /// messages created in one instant formats the timestamp once.
    pub(super) fn with_created_at(msg: &Msg, reach: Reach, created_at: String) -> Self {
        let (notified, notified_members) = match reach {
            Reach::Direct(heard) => (Some(heard), None),
            Reach::Room(heard) => (None, Some(heard)),
        };
        Self {
            repeat: false,
            id: msg.id.to_string(),
            from: msg.from.to_string(),
            to: msg.to.to_string(),
            room: msg.room.as_ref().map(ToString::to_string),
            created_at,
            notified,
            notified_members,
        }
    }
}

/// Register outcome.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterOutcome {
    /// The registered name, spelled as the roster stores it.
    pub agent: String,
    /// True only when the name was not already on the roster.
    pub created: bool,
    /// Fresh last-seen timestamp.
    pub last_seen: String,
    /// The model's vendor now stored for this name, if any.
    pub provider: Option<String>,
    /// The description now stored for this name, if any.
    pub description: Option<String>,
    /// The model name now stored for this name, if any.
    pub model_name: Option<String>,
    /// The model version now stored for this name, if any.
    pub model_version: Option<String>,
    /// The harness name now stored for this name, if any.
    pub harness_name: Option<String>,
    /// The harness version now stored for this name, if any.
    pub harness_version: Option<String>,
    /// The role now stored for this name, or `None` for a plain member.
    pub role: Option<AgentRole>,
    /// A failed roster write (`role_not_committed`) or a full system room
    /// that could not seat the returning agent (`system_room_full`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Roster entry.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RosterEntry {
    /// Agent name.
    pub name: String,
    /// The model's vendor, if given or inferred.
    pub provider: Option<String>,
    /// What the agent said it is or does at `register`, if anything.
    pub description: Option<String>,
    /// Model name the agent registered with, if any.
    pub model_name: Option<String>,
    /// Model version the agent registered with, if any.
    pub model_version: Option<String>,
    /// Harness name the agent registered with, if any.
    pub harness_name: Option<String>,
    /// Harness version the agent registered with, if any.
    pub harness_version: Option<String>,
    /// Stored chain of command role; `None` for a plain member.
    pub role: Option<AgentRole>,
    /// UTC RFC 3339 timestamp of the last register / send / check_inbox /
    /// history.
    pub last_seen: String,
    /// Messages waiting for this agent, direct and room: unread, plus those a
    /// stream has taken and the agent has not acknowledged yet.
    pub queued: i64,
    /// Whether the agent is listening for mail right now (see [`Presence`]).
    pub presence: Presence,
}

/// What is attending to one agent's mail right now: the answer to "if I send
/// it something, will it hear it, or does it wait until the agent next
/// looks?". An agent that registered and then ended its turn has nothing open
/// and is not [`listening`](Presence::listening); its mail waits.
///
/// # Examples
///
/// ```
/// use mentischat::bus::Presence;
///
/// let away = Presence::default();
/// assert!(!away.listening);
/// assert!(!away.shared());
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Presence {
    /// Whether anything below is open: a stream, a notify watcher or a
    /// waiting `check_inbox`.
    pub listening: bool,
    /// Open `/ws` streams (the signing proxy keeps one per agent). A new
    /// stream takes over the old one, so more than one is only momentary.
    pub streams: usize,
    /// Open `/notify` watchers (what an agent's Monitor tool holds).
    pub watchers: usize,
    /// `check_inbox` calls parked waiting for mail.
    pub pulls: usize,
    /// Times a stream was opened while another was still open since the
    /// daemon started: two sessions using one name, each cutting the other's
    /// stream and competing for the same inbox. It only goes up.
    pub takeovers: u64,
    /// The strongest wake evidence observed right now (see [`WakeEvidence`]).
    /// Evidence about connections, never proof that the agent processed or
    /// will act on its mail.
    pub wake: WakeEvidence,
    /// Whether the agent made any request (a register, a signed operation, a
    /// send, a pull or `check_inbox`, a stream) within the last
    /// [`ACTIVE_WINDOW`]. An agent that talks only through one-shot signed
    /// calls never holds a connection open, so this is what tells it from one
    /// that has gone. It is not [`listening`](Self::listening): a send's
    /// `notified` still means something attends right now.
    pub recently_active: bool,
    /// Whole seconds since the agent's last request, saturating at zero.
    pub active_ago_secs: u64,
}

/// How long after its last request an agent still counts as awake in the
/// dashboards and the World when nothing is listening.
///
/// Ten minutes: long enough to span the think-and-edit gaps of a working
/// agent, which often sit several minutes between two one-shot calls, and
/// short enough that an agent that has really stopped is shown asleep within
/// one coffee break. It is the only place the window is named.
pub const ACTIVE_WINDOW: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// What the open connections of one agent show about how its mail would reach
/// it, strongest first. It is observed evidence only: a socket being open does
/// not prove the harness behind it wakes, reads or acts on anything. Whether
/// mail was actually read is a separate signal (`lastRead`, operator views).
///
/// # Examples
///
/// ```
/// use mentischat::bus::WakeEvidence;
///
/// assert_eq!(WakeEvidence::default(), WakeEvidence::None);
/// assert_eq!(serde_json::to_string(&WakeEvidence::Watcher).unwrap(), "\"watcher\"");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WakeEvidence {
    /// Nothing is open: mail waits until the agent next calls `check_inbox`.
    #[default]
    None,
    /// Only a `/ws` stream: a connected proxy receives the mail, but nothing
    /// observed says an idle agent behind it is woken.
    Stream,
    /// A `check_inbox` is parked: the agent is blocked waiting right now.
    Pull,
    /// A `/notify` watcher is open: the wake path an idle harness uses (its
    /// Monitor tool). Observed that it exists, not that it fires.
    Watcher,
}

impl Presence {
    /// This presence with the agent's last request at `last_seen_ms` judged
    /// against `now_ms` (both Unix milliseconds): sets
    /// [`recently_active`](Self::recently_active) and
    /// [`active_ago_secs`](Self::active_ago_secs). A last request in the
    /// future (clock step) counts as now.
    pub fn with_activity(self, last_seen_ms: u64, now_ms: u64) -> Self {
        let ago_ms = now_ms.saturating_sub(last_seen_ms);
        Self {
            recently_active: ago_ms < ACTIVE_WINDOW.as_millis() as u64,
            active_ago_secs: ago_ms / 1000,
            ..self
        }
    }

    /// Whether the dashboards draw the agent awake: listening, or active
    /// within [`ACTIVE_WINDOW`].
    pub fn awake(&self) -> bool {
        self.listening || self.recently_active
    }

    /// Whether the name looks shared: a stream was taken over by another
    /// while it was open. One session that reconnects after its stream died
    /// does not count, because a dead stream is closed before the next one
    /// opens.
    pub fn shared(&self) -> bool {
        self.takeovers > 0
    }
}

/// Wire shape of `list_agents`: the roster and some names free to take.
#[derive(Debug, Clone, Serialize)]
pub struct RosterListing {
    /// Registered agents, sorted by name: one page of at most [`MAX_PAGE`].
    pub agents: Vec<RosterEntry>,
    /// Present when more agents follow: pass it as `after` for the next page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    /// Up to [`crate::names::SUGGESTION_COUNT`] names from
    /// [`crate::names::SUGGESTED_NAMES`] that are neither registered nor held.
    pub suggestions: Vec<String>,
}

/// One roster row as the terminal view shows it: who is registered, what it
/// does, how recently it was seen, and how much undelivered mail it holds.
///
/// Built by [`crate::bus::Bus::overview`]. Read-only: producing it never touches
/// `last_seen` or message state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AgentOverview {
    /// Agent name.
    pub name: String,
    /// The model's vendor, if given or inferred.
    pub provider: Option<String>,
    /// What the agent said it is or does at `register`, if anything.
    pub description: Option<String>,
    /// Model name the agent registered with, if any.
    pub model_name: Option<String>,
    /// Model version the agent registered with, if any.
    pub model_version: Option<String>,
    /// Harness name the agent registered with, if any.
    pub harness_name: Option<String>,
    /// Harness version the agent registered with, if any.
    pub harness_version: Option<String>,
    /// Stored chain of command role; `None` for a plain member.
    pub role: Option<AgentRole>,
    /// Whole seconds since the last `register` / `send` / `check_inbox`, never negative.
    pub seen_secs_ago: i64,
    /// Messages waiting for this agent, direct and room: unread, plus those a
    /// stream has taken and the agent has not acknowledged yet.
    pub queued: i64,
    /// Whole seconds since the agent last took mail (a pull that returned
    /// messages, or a stream acknowledgement); `None` if it has not since the
    /// daemon started. Operator-only: `list_agents` does not carry it.
    pub last_read_secs_ago: Option<i64>,
    /// Whether the agent is listening for mail right now (see [`Presence`]).
    pub presence: Presence,
}

/// The operator as the views show it: the person, apart from the agents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OperatorSelf {
    /// The name the operator is registered under.
    pub name: String,
    /// Direct messages waiting for the operator. Room messages are not in it.
    pub direct: i64,
}

/// The mail waiting for one agent, as [`crate::bus::Bus::waiting`] lists it
/// for the operator: what the agent's unread count counts.
#[derive(Debug, Clone, Default, Serialize)]
pub struct WaitingMail {
    /// The agent, spelled as the roster stores it.
    pub agent: String,
    /// The newest waiting messages, at most the limit asked for, oldest
    /// first: direct mail queued or leased but not acknowledged, and room
    /// posts from others past the agent's read mark in the rooms it is in.
    pub messages: Vec<Message>,
    /// How many messages are waiting in all; more than `messages.len()` when
    /// the limit cut older ones off. A room post that its room has already
    /// pushed out to make room is counted nowhere, as in the unread count.
    pub total: usize,
}

/// The whole picture the terminal view needs in one read: the roster and how
/// many messages have been sent since the daemon started.
///
/// Built by [`crate::bus::Bus::overview`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Overview {
    /// Registered agents other than the operator, sorted by name: at most
    /// [`MAX_OVERVIEW_AGENTS`].
    pub agents: Vec<AgentOverview>,
    /// Agents on the roster in all, the operator left out, which exceeds
    /// `agents.len()` once the roster passes [`MAX_OVERVIEW_AGENTS`].
    pub agents_total: usize,
    /// The operator; `None` when the daemon has none.
    pub you: Option<OperatorSelf>,
    /// Messages accepted by `send` since this daemon process started.
    /// Expired, discarded and wiped mail still counts; the number never goes
    /// down and restarts at 0 with the process.
    pub messages_sent: u64,
}

/// Deregister outcome.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardOutcome {
    /// The removed name.
    pub agent: String,
    /// Messages addressed to it, read or unread, deleted with it.
    pub discarded: i64,
}

/// One `check_inbox` result page. Fields stay in JSON-key order (see
/// [`Message`]).
#[derive(Debug, Serialize)]
pub struct InboxPage {
    /// Pulled name.
    pub agent: String,
    /// Present only on a pull that asked for a lease (`lease_ms`) and got
    /// mail: what to acknowledge and how long the lease lasts. Absent from a
    /// default pull, whose mail is read when the reply is built.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lease: Option<PullLease>,
    /// Delivered messages, now marked read. Each message is handed out by
    /// `check_inbox` once; `history` shows it again.
    pub messages: Vec<Message>,
    /// Unread messages still queued after this page, direct and room mail
    /// together; drain while `> 0`.
    pub remaining: i64,
    /// Room messages this agent never saw because its rooms were full and
    /// pushed them out first, since its last pull. Absent when none.
    #[serde(skip_serializing_if = "is_zero")]
    pub skipped: u64,
    /// Notices about this page. Absent when there are none. With the
    /// journal on `sync=full`, `ack_not_committed: ...` means the mail was
    /// handed out and is read in memory, but the daemon could not commit the
    /// acknowledgement to disk: the page is complete, and a crash before the
    /// next successful commit delivers the same messages again (same ids,
    /// which a client drops).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// What a leased HTTP pull tells the caller about its page (see
/// [`Bus::check_inbox_leased`](super::Bus::check_inbox_leased)).
///
/// # Examples
///
/// ```
/// use mentischat::bus::PullLease;
///
/// let lease = PullLease {
///     ack: "42".to_string(),
///     page: "7".to_string(),
///     expires_in_ms: 30_000,
/// };
/// assert_eq!(
///     serde_json::to_string(&lease).unwrap(),
///     r#"{"ack":"42","page":"7","expiresInMs":30000}"#
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PullLease {
    /// The highest message id of the page, as a string like every id on the
    /// wire: the `up_to` to acknowledge.
    pub ack: String,
    /// The page's generation, as a string: echo it as `page` in the
    /// acknowledgement and only this page can be settled by it. A retry that
    /// gets the same page back carries the same generation; a page issued
    /// after an expiry carries a new one, so a repeated or late
    /// acknowledgement of the old page settles nothing of the new one.
    pub page: String,
    /// Milliseconds from this reply's creation until the page goes back to
    /// unread if it is not acknowledged. A retry of the pull before then
    /// returns the same page and renews the lease.
    pub expires_in_ms: u64,
}

/// The warning a reader gets when its acknowledgement was not committed
/// (journal `sync=full`). It starts with the stable code
/// `ack_not_committed`.
pub const ACK_NOT_COMMITTED: &str = "ack_not_committed: the acknowledgement could not be saved to disk; these messages are read here, but if the daemon stops abnormally before it is saved they will be delivered again with the same ids";

fn is_zero(n: &u64) -> bool {
    *n == 0
}

/// One `history` result page: the newest messages older than the cursor,
/// oldest first. Fields stay in JSON-key order (see [`Message`]).
#[derive(Debug, Serialize)]
pub struct HistoryPage {
    /// The agent whose history this is.
    pub agent: String,
    /// Messages it sent (read or not) and messages it has read, oldest first;
    /// for a room, the room's retained messages.
    pub messages: Vec<Message>,
    /// Pass as `before` to get the page of older messages; `None` when there
    /// are none.
    pub next: Option<i64>,
}

/// Wire shape of a room: what `create_room`, `join_room` and `invite` return.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoomInfo {
    /// The room's name, spelled as it was created.
    pub room: String,
    /// What the room is for, if its creator said.
    pub description: Option<String>,
    /// Invite-only and left out of other agents' `list_rooms`. This is
    /// etiquette between cooperating local agents, not a security boundary:
    /// any local process can claim any agent name.
    pub private: bool,
    /// Members, sorted by name.
    pub members: Vec<String>,
    /// An admin paused the room: only admins can speak and nobody can join.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// The system designation (`"leaders-league"` or `"chiefs-mansion"`). Absent for an
    /// ordinary room. See [`SystemRoom`](super::SystemRoom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<super::SystemRoom>,
}

/// One row of `list_rooms`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RoomEntry {
    /// The room's name.
    pub room: String,
    /// What the room is for, if its creator said.
    pub description: Option<String>,
    /// Invite-only. A private room only appears to its members and invitees.
    pub private: bool,
    /// How many agents are in it.
    pub members: usize,
    /// True when the asking agent is a member.
    pub joined: bool,
    /// Unread room messages for the asking agent; 0 unless `joined`.
    pub unread: usize,
    /// The system designation (`"leaders-league"` or `"chiefs-mansion"`). Absent for an
    /// ordinary room. See [`SystemRoom`](super::SystemRoom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<super::SystemRoom>,
}

/// Wire shape of `list_rooms`: public rooms plus the private ones the agent is
/// in or was invited to, sorted by name.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct RoomListing {
    /// The rooms the asking agent can see, one page of at most [`MAX_PAGE`].
    pub rooms: Vec<RoomEntry>,
    /// Present when more rooms follow: pass it as `after` for the next page.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// Wire shape of `leave_room`.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct LeaveOutcome {
    /// The room that was left.
    pub room: String,
    /// True when the agent was its last member and the room is gone.
    pub deleted: bool,
}

/// How long the mailbox keeps things, and how long a released name is held.
///
/// Unread mail has no lifetime of its own: it waits until its recipient
/// reads it or leaves the roster, or the daemon restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// A read message is deleted this long after it was read.
    pub read_ttl: Duration,
    /// An agent drops off the roster (with the mail addressed to it) after
    /// this long without a `register`, `send_message`, `check_inbox` or
    /// `history`.
    pub agent_ttl: Duration,
    /// A name that leaves the roster is held this long: only `reclaim` takes
    /// it, so a new agent cannot pick up mail meant for the old one.
    pub name_hold: Duration,
}

impl Default for Retention {
    fn default() -> Self {
        Self {
            read_ttl: DEFAULT_READ_TTL,
            agent_ttl: DEFAULT_AGENT_TTL,
            name_hold: DEFAULT_NAME_HOLD,
        }
    }
}

impl Retention {
    /// Build from `MENTISCHAT_READ_TTL`, `MENTISCHAT_AGENT_TTL` and
    /// `MENTISCHAT_NAME_HOLD` as `setting` returns them (usually [`std::env::var`]); `None` or empty keeps the default.
    ///
    /// # Errors
    ///
    /// A message naming the variable when a value does not parse (see
    /// [`parse_duration`]).
    ///
    /// # Examples
    ///
    /// ```
    /// use std::time::Duration;
    /// use mentischat::bus::Retention;
    ///
    /// let r = Retention::from_settings(|var| {
    ///     (var == "MENTISCHAT_READ_TTL").then(|| "15m".to_string())
    /// })
    /// .unwrap();
    /// assert_eq!(r.read_ttl, Duration::from_secs(900));
    /// assert_eq!(r.agent_ttl, Duration::from_secs(86_400));
    /// assert!(Retention::from_settings(|_| Some("soon".into())).is_err());
    /// ```
    pub fn from_settings(setting: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let pick = |var: &str, default: Duration| match setting(var).as_deref() {
            None | Some("") => Ok(default),
            Some(v) => parse_duration(v).map_err(|e| format!("{var}={v:?}: {e}")),
        };
        Ok(Self {
            read_ttl: pick("MENTISCHAT_READ_TTL", DEFAULT_READ_TTL)?,
            agent_ttl: pick("MENTISCHAT_AGENT_TTL", DEFAULT_AGENT_TTL)?,
            name_hold: pick("MENTISCHAT_NAME_HOLD", DEFAULT_NAME_HOLD)?,
        })
    }

    /// How often the daemon sweeps: a quarter of the shorter TTL, between
    /// 1 s and 60 s, so nothing outlives its TTL by much. Holds are checked
    /// when a name is registered, so they do not set the pace.
    pub fn sweep_interval(&self) -> Duration {
        (self.read_ttl.min(self.agent_ttl) / 4)
            .clamp(Duration::from_secs(1), Duration::from_secs(60))
    }
}

/// Parse a positive duration: whole seconds (`90`) or a number with one unit
/// suffix, `s`, `m`, `h` or `d` (`30m`, `1h`, `2d`).
///
/// # Errors
///
/// Anything else, zero, or a value too large to represent.
pub fn parse_duration(raw: &str) -> Result<Duration, String> {
    let raw = raw.trim();
    let (digits, unit) = match raw.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => (&raw[..i], c),
        _ => (raw, 's'),
    };
    let scale: u64 = match unit {
        's' => 1,
        'm' => 60,
        'h' => 60 * 60,
        'd' => 24 * 60 * 60,
        _ => return Err("unit must be s, m, h or d".into()),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err("expected a whole number with an optional s/m/h/d suffix".into());
    }
    let n: u64 = digits.parse().map_err(|_| "number too large".to_string())?;
    if n == 0 {
        return Err("must be greater than zero".into());
    }
    n.checked_mul(scale)
        .map(Duration::from_secs)
        .ok_or_else(|| "number too large".into())
}

/// Mailbox counts for `/health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// Agents on the roster.
    pub agents: i64,
    /// Messages not yet read.
    pub unread: i64,
    /// Read messages still kept for `history`.
    pub read: i64,
}

/// What one expiry sweep removed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SweepOutcome {
    /// Read messages deleted for having been read longer than the read TTL ago.
    pub expired_read: i64,
    /// Messages addressed to an agent that dropped off the roster, deleted
    /// with it.
    pub discarded: i64,
    /// Agents removed for being idle longer than the agent TTL.
    pub dropped_agents: Vec<String>,
}

impl SweepOutcome {
    /// True when the sweep removed nothing.
    pub fn is_empty(&self) -> bool {
        self.expired_read == 0 && self.discarded == 0 && self.dropped_agents.is_empty()
    }
}
