//! The `mentischat client` subcommands: argument parsing and the commands.
//!
//! ```text
//! mentischat client run --agent NAME [--addr 127.0.0.1:9480]   stdio MCP proxy
//! mentischat client run --harness NAME                         the agent picks its name
//! mentischat client key init|show --agent NAME                 the agent's public key
//! mentischat client key import --agent NAME --seed-file PATH    adopt an existing key
//! mentischat client key rotate --agent NAME                     replace the key
//! mentischat client whois NAME --agent NAME                     who holds a name
//! mentischat client room COMMAND ROOM [NAME] --agent NAME       a room command
//! mentischat client topic list|set|close ROOM [ID] --agent NAME  a room's topics
//! ```
//!
//! Every command but `run` also takes `--harness NAME` beside `--agent`, for
//! an agent whose key a harness holds ([`harness_dir`]).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use super::commands::{self, RoomCommand};
use super::gateway::{self, GatewayConfig, DEFAULT_MAX_NAMES, DEFAULT_RATE_LIMIT, HARNESS};
use super::listen::{ListenConfig, ListenOutcome, ListenState, Listener, WakeMode};
use super::{
    default_client_dir, harness_dir, harnesses_holding, has_identity, proxy, stream, Client,
    ClientError, Daemon, Endpoint, Identity, UpdatePolicy,
};
use crate::names::AgentName;
use crate::signed::PublicKey;

/// Usage text for `mentischat client`.
pub const USAGE: &str = "\
Usage: mentischat client run --agent NAME [--addr HOST:PORT | --server URL]
                             [--update-messages N] [--update-minutes M]
       mentischat client run --harness NAME [--addr HOST:PORT | --server URL]
                             [--update-messages N] [--update-minutes M]
       mentischat client run --harness gateway --http 127.0.0.1:PORT
                             --access-team TEAM --access-aud AUD
                             [--voice-target NAME] [--max-names N] [--rate-limit PER_MINUTE]
                             [--addr HOST:PORT | --server URL]
       mentischat client key init|show [--harness NAME] --agent NAME
       mentischat client key import [--harness NAME] --agent NAME
                                    --seed-file PATH [--public-key HEX]
       mentischat client key rotate [--harness NAME] --agent NAME
                                    [--addr HOST:PORT]
       mentischat client notify-url [--harness NAME] --agent NAME
                                    [--server https://HOST[:PORT]]
       mentischat client stream [--harness NAME] --agent NAME
                                [--addr HOST:PORT | --server URL]
       mentischat client listen [--harness NAME] --agent NAME
                                [--addr HOST:PORT | --server URL]
                                [--timeout SECS] [--batches N] [--wake watch|poll]
                                [--limit N] [--session ID] [--state-file PATH]
       mentischat client whois NAME [--harness NAME] --agent NAME
                                    [--addr HOST:PORT]
       mentischat client role lead|member [--target NAME] [--harness NAME] --agent NAME
                                    [--addr HOST:PORT | --server URL]
       mentischat client room COMMAND ROOM [NAME] [--harness NAME] --agent NAME
                                    [--addr HOST:PORT]
       mentischat client topic list ROOM [--harness NAME] --agent NAME
       mentischat client topic set ROOM [ID] [--title TEXT] [--progress 0-100]
                                    [--note TEXT] [--harness NAME] --agent NAME
       mentischat client topic close ROOM ID [--harness NAME] --agent NAME

run   serve MCP over stdio for one agent, signing and encrypting for secure
      rooms; configure your harness with this as an MCP stdio server.
      --agent NAME fixes the agent's name. --harness NAME lets the agent pick
      its name with register instead, keeping its key under
      <client dir>/.harness/NAME/, so one harness's sessions can each take a
      name that no other harness's keys can take; one session at a time holds
      a name
run --harness gateway --http ADDR
      serve MCP over HTTP (POST /mcp) on a loopback address for apps that
      cannot run a client, such as a web or voice chat reached through a
      tunnel (the daemon serves the same gateway when MENTISCHAT_GATEWAY_ADDR is
      set). The gateway holds the keys and signs for every name registered
      through it (at most --max-names, default 16), refuses end-to-end
      encrypted rooms, caps waits at 10 seconds, and accepts only requests
      carrying a valid Cloudflare Access token for --access-team and
      --access-aud (or MENTISCHAT_ACCESS_TEAM and MENTISCHAT_ACCESS_AUD), at
      most --rate-limit requests a minute (default 300)
role  sign a change to lead or member. A Chief of Staff may use --target
      to assign another Leader or Member. Only the operator or a Chief makes
      a Leader (chief_required). Only the operator appoints Chiefs.
      Bind a key before either appointment (key_required).
      Reclaim with the same key after idle expiry, restart or deregistration
      to recover your role and Leaders-League seat unless demoted.
--harness NAME
      on the other commands: act as an agent whose key harness NAME holds,
      one that registered through `run --harness NAME`
key   create (init) or print (show) the agent's Ed25519 identity. Prints the
      public key as hex and as the public_key_bytes array MentisDB expects,
      plus the operator command that registers it on a MentisDB chain
key import
      adopt an existing Ed25519 key as the agent's identity, so an agent that
      already has a MentisDB identity is the same key here. PATH is a MentisDB
      seed file (what `mentisdb key generate` writes and --private-key-file
      reads: 64 hex digits). It must be 0600; the seed is copied, never printed.
      --public-key refuses the import unless the seed is that key: pass the
      key registered in MentisDB. An agent that already has a different key is
      refused, never overwritten
key rotate
      replace the agent's key with a fresh one, signed by the old key: the
      daemon moves the name and every room's pin, invitation and ban to the new
      key. Stop `client run` for the agent first and start it again after (a
      harness session holding the name refuses the rotation). Not while the
      agent is in an end-to-end encrypted room (leave it first). Print the new
      key: register it in MentisDB too
stream
      full-duplex newline-delimited JSON chat bridge over /ws: pushes verified
      (and decrypted) messages to stdout immediately and signs JSON sends from
      stdin ({room|to, body, ref?}) over the same persistent socket
listen
      wait for mail and print each new message as one JSON line on stdout,
      then exit: after --batches pages (default 1; 0 keeps going) or when
      --timeout seconds (default 25) pass. --wake watch (default) is woken by
      a /notify watch that is renewed and reconnected with jitter; --wake poll
      polls with a growing backoff, for a harness that cannot keep a socket.
      A daemon that restarts is retried inside the timeout. --state-file
      remembers delivered messages across runs, so a message the daemon hands
      out again is dropped. Exit status: 0 mail was printed, 3 nothing came
      (idle), 4 the daemon stayed unreachable, 5 stopped by a signal, 1 any
      other error. Whatever calls it again after an exit 3 is the harness: a
      process that has exited cannot wake a model
topic list the room's active topics, open one (set without ID, --title
      required) or update yours (set ID: only the flags given change; an
      empty --note clears it), or close one; signed with the agent's key.
      The dashboard and the room's big screen in the World show them
whois show who holds NAME: key, fingerprint, provider, description. Compare
      the fingerprint with its owner out of band to know you have the right key
room  run a room command as the agent: members ROOM, invite|kick|ban|unban|
      promote|demote ROOM NAME, leave ROOM. Admin commands need an admin. In a
      chat through `client run`, the same commands are messages: /ban NAME,
      /members, /whois NAME, ... (/help lists them). In an end-to-end encrypted
      room, invite, kick, ban and leave change the MLS group, so use them in
      the chat, where the running client holds the group

Keys live in MENTISCHAT_CLIENT_DIR (default ~/.cloudllm/mentischat/client),
one 0600 file per agent; a harness's agents are under .harness/NAME/ there.
--addr defaults to the daemon's 127.0.0.1:9480. For a server on another machine
give --server https://HOST[:PORT] (or set MENTISCHAT_SERVER), and --ca-file PATH
(MENTISCHAT_CA_FILE) to trust a private certificate authority; the client then
signs every request with the agent's key.

The client refreshes its key in each secure room with an MLS self-update (so a
stolen key stops working) every --update-messages sent messages (default 100,
0 = never by count) or --update-minutes (default 30, 0 = never by time), and
once right after joining.";

/// A parsed `mentischat client` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Serve the stdio proxy.
    Run {
        /// Who the proxy acts as.
        identity: RunAs,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// When to refresh the client's key in each secure room.
        update: UpdatePolicy,
    },
    /// Serve the HTTP gateway (see [`gateway`]).
    RunHttp {
        /// Where the daemon is.
        endpoint: Endpoint,
        /// When to refresh the client's key in each secure room.
        update: UpdatePolicy,
        /// The gateway's listener, access and limits.
        gateway: GatewayConfig,
        /// Restrict the remote caller to ChatGPT-Voice and this single recipient.
        voice_target: Option<AgentName>,
    },
    /// Create the identity if missing, then print its public key.
    KeyInit {
        /// The agent name.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
    },
    /// Print the public key of an existing identity (creating none).
    KeyShow {
        /// The agent name.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
    },
    /// Replace the agent's key with a fresh one.
    KeyRotate {
        /// The agent name.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
    },
    /// Show who holds a name.
    Whois {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// The name looked up.
        target: String,
    },
    /// Sign a role change as this agent.
    Role {
        /// Another agent to assign, if given.
        target: Option<String>,
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// Request `lead` or `member`. Only the operator or a Chief of Staff
        /// grants `lead` (`chief_required`).
        role: crate::bus::AgentRole,
    },
    /// List, open, update or close a room's topics.
    Topic {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// The room.
        room: String,
        /// What to do.
        action: TopicAction,
    },
    /// Run a room command.
    Room {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// The room.
        room: String,
        /// The command.
        command: RoomCommand,
    },
    /// Print a WebSocket URL for the agent's mail notifications, signed for a
    /// server on another machine (valid for a minute, to connect).
    NotifyUrl {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
    },
    /// Run a full-duplex NDJSON bridge over `/ws` for one agent.
    Stream {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// When to refresh the client's key in each secure room.
        update: UpdatePolicy,
    },
    /// Wait for mail and print it (see [`listen`](super::listen)).
    Listen {
        /// The agent acting.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// How to listen.
        options: ListenOptions,
    },
    /// Adopt an existing seed file as the identity, then print its public key.
    KeyImport {
        /// The agent name.
        agent: String,
        /// The harness whose folder holds the key, or none for the client
        /// directory's own.
        harness: Option<String>,
        /// The seed file to adopt (MentisDB's format: 64 hex digits).
        seed_file: PathBuf,
        /// Refuse unless the seed's public key is this one.
        expected: Option<PublicKey>,
    },
}

/// What `client listen` was asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListenOptions {
    /// Total time to wait, in seconds.
    pub timeout_secs: u64,
    /// Stop after this many pages of mail; 0 keeps going until the timeout.
    pub batches: usize,
    /// The listener's settings (wake mode, session, page size).
    pub config: ListenConfig,
    /// Where delivered message keys are remembered between runs.
    pub state_file: Option<PathBuf>,
}

impl Default for ListenOptions {
    fn default() -> Self {
        Self {
            timeout_secs: 25,
            batches: 1,
            config: ListenConfig::default(),
            state_file: None,
        }
    }
}

/// Who a `run` proxy acts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunAs {
    /// One fixed agent, `--agent NAME`, whose key is in the client directory.
    Agent(String),
    /// Harness `--harness NAME`: the agent picks its name with `register`,
    /// and its key lives in the harness's folder ([`harness_dir`]).
    Harness(String),
}

/// What `mentischat client topic` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopicAction {
    /// Print the room's active topics.
    List,
    /// Open a topic (no `topic_id`) or change one.
    Set(crate::topics::TopicEdit),
    /// Close the topic with this id.
    Close(u64),
}

/// Why a command line is not a [`Command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

/// Parse the arguments after `client`.
///
/// # Errors
///
/// [`UsageError`] for an unknown subcommand or flag, a missing or invalid
/// `--agent`, an invalid `--harness`, `run` with both, an `--addr` that is
/// not a loopback socket address, a `--public-key` that is not a valid
/// Ed25519 key, or `key import` without `--seed-file`.
///
/// # Examples
///
/// ```
/// use mentischat::client::cli::{parse, Command};
///
/// let args: Vec<String> = ["key", "show", "--agent", "Vega"].map(String::from).to_vec();
/// assert_eq!(
///     parse(&args),
///     Ok(Command::KeyShow { agent: "Vega".into(), harness: None })
/// );
/// assert!(parse(&["run".to_string()]).is_err());
/// ```
pub fn parse(args: &[String]) -> Result<Command, UsageError> {
    parse_with(args, |name| std::env::var(name).ok())
}

/// [`parse`] with the environment (`MENTISCHAT_SERVER`, `MENTISCHAT_CA_FILE`)
/// given by `var`.
///
/// # Errors
///
/// As [`parse`], plus `--addr` together with `--server`.
pub fn parse_with(
    args: &[String],
    var: impl Fn(&str) -> Option<String>,
) -> Result<Command, UsageError> {
    let err = |m: &str| UsageError(m.to_string());
    let (words, flags): (Vec<&String>, Vec<&String>) = {
        let split = args
            .iter()
            .position(|a| a.starts_with("--"))
            .unwrap_or(args.len());
        (
            args[..split].iter().collect(),
            args[split..].iter().collect(),
        )
    };
    let mut agent = None;
    let mut target = None;
    let mut topic = crate::topics::TopicEdit::default();
    let mut harness = None;
    let mut addr = None;
    let mut flag_server = false;
    let mut server = var("MENTISCHAT_SERVER").filter(|v| !v.is_empty());
    let mut ca_file = var("MENTISCHAT_CA_FILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    let mut update = UpdatePolicy::default();
    let mut seed_file = None;
    let mut expected = None;
    let mut voice_target = None;
    let mut http: Option<SocketAddr> = None;
    let mut access_team = var(crate::ACCESS_TEAM_VAR).filter(|v| !v.is_empty());
    let mut access_aud = var(crate::ACCESS_AUD_VAR).filter(|v| !v.is_empty());
    let mut max_names = DEFAULT_MAX_NAMES;
    let mut rate_limit = DEFAULT_RATE_LIMIT;
    let mut listen = ListenOptions::default();
    let mut it = flags.into_iter();
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| err("a flag is missing its value"))?;
        match flag.as_str() {
            "--target" if words.first().is_some_and(|w| w.as_str() == "role") => {
                target = Some(value.clone())
            }
            "--title" | "--progress" | "--note"
                if words.first().is_some_and(|w| w.as_str() == "topic") =>
            {
                match flag.as_str() {
                    "--title" => topic.title = Some(value.clone()),
                    "--note" => topic.note = Some(value.clone()),
                    _ => {
                        topic.progress = Some(
                            value
                                .parse()
                                .ok()
                                .filter(|p| *p <= crate::topics::MAX_PROGRESS)
                                .ok_or_else(|| err("--progress is not a number from 0 to 100"))?,
                        )
                    }
                }
            }
            "--agent" => agent = Some(value.clone()),
            "--harness" => harness = Some(value.clone()),
            "--addr" => {
                let parsed: SocketAddr =
                    value.parse().map_err(|_| err("--addr is not HOST:PORT"))?;
                if !parsed.ip().is_loopback() {
                    return Err(err(
                        "--addr must be a loopback address; use --server for another machine",
                    ));
                }
                addr = Some(parsed);
            }
            "--server" => {
                server = Some(value.clone());
                flag_server = true;
            }
            "--ca-file" => ca_file = Some(PathBuf::from(value)),
            "--update-messages" => {
                update.messages = value
                    .parse()
                    .map_err(|_| err("--update-messages is not a whole number"))?;
            }
            "--update-minutes" => {
                let minutes: u64 = value
                    .parse()
                    .map_err(|_| err("--update-minutes is not a whole number"))?;
                update.interval = std::time::Duration::from_secs(minutes.saturating_mul(60));
            }
            "--voice-target" => {
                let target = AgentName::parse(value).map_err(|_| err("invalid --voice-target"))?;
                if value.eq_ignore_ascii_case("ChatGPT-Voice")
                    || voice_target.replace(target).is_some()
                {
                    return Err(err("choose one --voice-target distinct from ChatGPT-Voice"));
                }
            }
            "--http" => {
                http = Some(value.parse().map_err(|_| err("--http is not HOST:PORT"))?);
            }
            "--access-team" => access_team = Some(value.clone()),
            "--access-aud" => access_aud = Some(value.clone()),
            "--max-names" => {
                max_names = value
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| err("--max-names is not a positive whole number"))?;
            }
            "--rate-limit" => {
                rate_limit = value
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| err("--rate-limit is not a positive whole number"))?;
            }
            "--timeout" => {
                listen.timeout_secs = value
                    .parse()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| err("--timeout is not a positive number of seconds"))?;
            }
            "--batches" => {
                listen.batches = value
                    .parse()
                    .map_err(|_| err("--batches is not a whole number"))?;
            }
            "--wake" => {
                listen.config.wake = value
                    .parse::<WakeMode>()
                    .map_err(|_| err("--wake is watch or poll"))?;
            }
            "--limit" => {
                listen.config.limit = value
                    .parse()
                    .ok()
                    .filter(|n| (1..=super::listen::MAX_LIMIT).contains(n))
                    .ok_or_else(|| err("--limit is not a number from 1 to 256"))?;
            }
            "--session" => {
                crate::bus::SessionId::parse(value).map_err(|_| {
                    err("--session is not 8-64 letters, digits, underscores or dashes")
                })?;
                listen.config.session = Some(value.clone());
            }
            "--state-file" => listen.state_file = Some(PathBuf::from(value)),
            "--seed-file" => seed_file = Some(PathBuf::from(value)),
            "--public-key" => {
                expected = Some(
                    value
                        .parse::<PublicKey>()
                        .map_err(|_| err("--public-key is not a 64-hex Ed25519 public key"))?,
                );
            }
            other => return Err(UsageError(format!("unknown flag {other}"))),
        }
    }
    let endpoint = match (addr, server) {
        (Some(_), Some(_)) if flag_server => {
            return Err(err("--addr and --server are exclusive"));
        }
        (Some(addr), _) => Endpoint::Local(addr),
        (None, Some(url)) => Endpoint::Remote { url, ca_file },
        (None, None) => Endpoint::Local(crate::BIND_ADDR),
    };
    let valid = |name: Option<String>, why: &str| match name {
        Some(n) if AgentName::parse(&n).is_err() => Err(err(why)),
        n => Ok(n),
    };
    let agent = valid(agent, "--agent is not a valid agent name")?;
    let harness = valid(harness, "--harness is not a valid name")?;
    let words: Vec<&str> = words.iter().map(|w| w.as_str()).collect();
    if voice_target.is_some() && (words.as_slice() != ["run"] || http.is_none()) {
        return Err(err("--voice-target requires run --http"));
    }
    match (words.as_slice(), agent) {
        (["run"], agent) if http.is_some() => {
            if agent.is_some() || harness.as_deref() != Some(HARNESS) {
                return Err(err(
                    "--http serves the gateway: pass --harness gateway only",
                ));
            }
            let listen = http.unwrap_or_else(|| SocketAddr::from(([127, 0, 0, 1], 0)));
            let gateway =
                GatewayConfig::new(listen, access_team, access_aud, max_names, rate_limit)
                    .map_err(|e| err(&e.to_string()))?;
            Ok(Command::RunHttp {
                voice_target,
                endpoint,
                update,
                gateway,
            })
        }
        (["run"], agent) => Ok(Command::Run {
            identity: match (agent, harness) {
                (Some(agent), None) => RunAs::Agent(agent),
                (None, Some(harness)) => RunAs::Harness(harness),
                (Some(_), Some(_)) => return Err(err("run takes --agent or --harness, not both")),
                (None, None) => return Err(err("--agent or --harness is required")),
            },
            endpoint,
            update,
        }),
        (_, None) => Err(err("--agent is required")),
        (["key", "init"], Some(agent)) => Ok(Command::KeyInit { agent, harness }),
        (["key", "show"], Some(agent)) => Ok(Command::KeyShow { agent, harness }),
        (["key", "import"], Some(agent)) => Ok(Command::KeyImport {
            agent,
            harness,
            seed_file: seed_file.ok_or_else(|| err("key import needs --seed-file"))?,
            expected,
        }),
        (["key", "rotate"], Some(agent)) => Ok(Command::KeyRotate {
            agent,
            harness,
            endpoint,
        }),
        (["notify-url"], Some(agent)) => Ok(Command::NotifyUrl {
            agent,
            harness,
            endpoint,
        }),
        (["stream"], Some(agent)) => Ok(Command::Stream {
            agent,
            harness,
            endpoint,
            update,
        }),
        (["listen"], Some(agent)) => Ok(Command::Listen {
            agent,
            harness,
            endpoint,
            options: listen,
        }),
        (["whois", target], Some(agent)) => {
            AgentName::parse(target).map_err(|_| err("NAME is not a valid agent name"))?;
            Ok(Command::Whois {
                agent,
                harness,
                endpoint,
                target: (*target).to_string(),
            })
        }
        (["role", role], Some(agent)) => Ok(Command::Role {
            agent,
            harness,
            endpoint,
            target: valid(target, "--target is not a valid agent name")?,
            role: match role.parse() {
                Ok(crate::bus::AgentRole::ChiefOfStaff) => {
                    return Err(err(
                        "operator_only: only the dashboard operator appoints a Chief of Staff",
                    ))
                }
                Ok(r) => r,
                Err(_) => return Err(err("invalid_role: role is lead or member")),
            },
        }),
        (["topic", verb, room, rest @ ..], Some(agent)) if rest.len() <= 1 => {
            crate::names::RoomName::parse(room)
                .map_err(|_| err("ROOM is not a valid room name"))?;
            let id = rest
                .first()
                .map(|id| {
                    id.parse::<u64>()
                        .ok()
                        .filter(|id| *id > 0)
                        .ok_or_else(|| err("ID is not a topic id"))
                })
                .transpose()?;
            let action = match (*verb, id) {
                ("list", None) => TopicAction::List,
                ("close", Some(id)) => TopicAction::Close(id),
                ("set", topic_id) => {
                    let edit = crate::topics::TopicEdit { topic_id, ..topic };
                    edit.check()
                        .map_err(|e| UsageError(format!("invalid_topic: {e}")))?;
                    TopicAction::Set(edit)
                }
                _ => return Err(err("topic is list ROOM, set ROOM [ID] or close ROOM ID")),
            };
            Ok(Command::Topic {
                agent,
                harness,
                endpoint,
                room: (*room).to_string(),
                action,
            })
        }
        (["room", verb, room, rest @ ..], Some(agent)) if rest.len() <= 1 => {
            crate::names::RoomName::parse(room)
                .map_err(|_| err("ROOM is not a valid room name"))?;
            let command = RoomCommand::from_words(verb, rest.first().copied())
                .map_err(|e| UsageError(e.0))?;
            Ok(Command::Room {
                agent,
                harness,
                endpoint,
                room: (*room).to_string(),
                command,
            })
        }
        _ => Err(err("unknown subcommand")),
    }
}

/// The text `key init` and `key show` print: the public key as hex, as the
/// `public_key_bytes` array MentisDB stores, a suggested MentisDB `key_id` of
/// the form `<agent>-<yyyymm>` (the convention MentisDB suggests; reuse the
/// same `key_id` for the same key in both systems), and the command that
/// registers the key on a MentisDB chain.
///
/// Registering a key is operator-only in MentisDB: an agent cannot add its own
/// key over MCP or REST, so the printed `mentisdb agent key add` line is for the
/// person who runs the MentisDB daemon (it needs the dashboard PIN, or
/// `--offline` on the daemon's machine). Replace `<chain>` with the chain key.
pub fn describe_key(identity: &Identity) -> String {
    let key = identity.public();
    let hex = key.to_hex();
    let bytes: Vec<String> = key.as_bytes().iter().map(u8::to_string).collect();
    format!(
        "agent: {agent}\npublic key (hex): {hex}\nmentisdb key_id: {key_id}\nmentisdb public_key_bytes: [{bytes}]\n\
         register (MentisDB operator): mentisdb agent key add {agent} --key-id {key_id} --public-key-hex {hex} --chain <chain>\n",
        agent = identity.agent(),
        key_id = suggested_key_id(identity.agent(), &yyyymm()),
        bytes = bytes.join(",")
    )
}

/// The MentisDB `key_id` this client suggests for `agent` in the month `yyyymm`:
/// `<agent>-<yyyymm>`, the convention MentisDB documents, so the same key carries
/// the same label in both systems.
///
/// # Examples
///
/// ```
/// use mentischat::client::cli::suggested_key_id;
///
/// assert_eq!(suggested_key_id("alice", "202610"), "alice-202610");
/// ```
pub fn suggested_key_id(agent: &str, yyyymm: &str) -> String {
    format!("{agent}-{yyyymm}")
}

/// The current UTC year and month as `yyyymm`.
fn yyyymm() -> String {
    let days = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 86_400) as i64;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}{month:02}")
}

/// Run a parsed command; the process exit code.
pub async fn run(command: Command) -> i32 {
    if let Command::Listen {
        agent,
        harness,
        endpoint,
        options,
    } = command
    {
        return match listen_command(&agent, harness, &endpoint, options).await {
            Ok(code) => code,
            Err(e) => {
                eprintln!("mentischat client: {e}");
                1
            }
        };
    }
    match execute(command).await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mentischat client: {e}");
            1
        }
    }
}

/// Exit status of `client listen` when mail was printed.
pub const EXIT_MAIL: i32 = 0;
/// Exit status of `client listen` when the time passed with nothing new.
pub const EXIT_IDLE: i32 = 3;
/// Exit status of `client listen` when the daemon stayed unreachable.
pub const EXIT_UNREACHABLE: i32 = 4;
/// Exit status of `client listen` when a signal stopped it.
pub const EXIT_CANCELLED: i32 = 5;

/// Read the dedup state a previous run saved; a missing file is an empty state
/// and a damaged one is an error (silently starting over would let duplicates
/// through).
fn load_listen_state(path: &Path) -> Result<ListenState, ClientError> {
    match std::fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw).map_err(|e| {
            ClientError::Storage(format!(
                "{} is not a listen state file: {e}",
                path.display()
            ))
        }),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ListenState::default()),
        Err(e) => Err(ClientError::Storage(format!("{}: {e}", path.display()))),
    }
}

/// Write `state` to `path` through a `0600` temporary file and a rename, so a
/// crash leaves the old state or the new one, never half.
fn save_listen_state(path: &Path, state: &ListenState) -> Result<(), ClientError> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let io = |e: std::io::Error| ClientError::Storage(format!("{}: {e}", path.display()));
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let body = serde_json::to_vec(state).map_err(|e| ClientError::Storage(e.to_string()))?;
    // A stale temporary file (an earlier crash, or one planted as a symlink in
    // a shared directory) is removed, then recreated with `O_EXCL`, which
    // never follows a link, so the write can never land on another file.
    match std::fs::remove_file(&tmp) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(io(e)),
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(io)?;
    file.write_all(&body).map_err(io)?;
    file.sync_all().map_err(io)?;
    std::fs::rename(&tmp, path).map_err(io)?;
    sync_parent_dir(path).map_err(io)
}

/// Flush the directory entry of `path` so the rename survives a crash.
fn sync_parent_dir(path: &Path) -> std::io::Result<()> {
    let dir = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    std::fs::File::open(dir)?.sync_all()
}

/// Cancel `token` on SIGINT or SIGTERM.
fn cancel_on_signal(token: super::listen::CancelToken) {
    use tokio::signal::unix::{signal, SignalKind};
    tokio::spawn(async move {
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        token.cancel();
    });
}

/// `client listen`: the exit status (see [`EXIT_MAIL`] and the others).
async fn listen_command(
    agent: &str,
    harness: Option<String>,
    endpoint: &Endpoint,
    options: ListenOptions,
) -> Result<i32, ClientError> {
    use std::io::Write;
    let root = default_client_dir()?;
    let identity = Keys::new(&root, agent, harness).existing()?;
    let daemon = connect(endpoint, &identity)?;
    let mut listener = Listener::new(daemon, agent, options.config.clone())?;
    if let Some(path) = &options.state_file {
        listener = listener.resume(&load_listen_state(path)?);
    }
    let cancel = super::listen::CancelToken::new();
    cancel_on_signal(cancel.clone());
    let end = tokio::time::Instant::now() + std::time::Duration::from_secs(options.timeout_secs);
    let (mut pages, mut printed) = (0usize, false);
    loop {
        let left = end.saturating_duration_since(tokio::time::Instant::now());
        match listener.listen(left, &cancel).await? {
            ListenOutcome::Mail(batch) => {
                let mut out = std::io::stdout().lock();
                for message in &batch.messages {
                    writeln!(out, "{message}")
                        .map_err(|e| ClientError::Storage(format!("stdout: {e}")))?;
                }
                out.flush()
                    .map_err(|e| ClientError::Storage(format!("stdout: {e}")))?;
                drop(out);
                if let Some(path) = &options.state_file {
                    save_listen_state(path, &listener.state())?;
                }
                printed = true;
                pages += 1;
                if options.batches != 0 && pages >= options.batches {
                    return Ok(EXIT_MAIL);
                }
            }
            ListenOutcome::Idle => return Ok(if printed { EXIT_MAIL } else { EXIT_IDLE }),
            ListenOutcome::Cancelled => return Ok(EXIT_CANCELLED),
            ListenOutcome::Unreachable { error } => {
                eprintln!("mentischat client: {error}");
                return Ok(EXIT_UNREACHABLE);
            }
        }
    }
}

async fn execute(command: Command) -> Result<(), ClientError> {
    let root = default_client_dir()?;
    match command {
        Command::KeyInit { agent, harness } => {
            let keys = Keys::new(&root, &agent, harness);
            if harness_holds(&keys).is_some() {
                return Err(keys.missing());
            }
            print!("{}", describe_key(&Identity::open(&keys.dir, &agent)?));
            Ok(())
        }
        Command::KeyShow { agent, harness } => {
            let keys = Keys::new(&root, &agent, harness);
            print!("{}", describe_key(&keys.existing()?));
            Ok(())
        }
        Command::KeyImport {
            agent,
            harness,
            seed_file,
            expected,
        } => {
            let keys = Keys::new(&root, &agent, harness);
            if harness_holds(&keys).is_some() {
                return Err(keys.missing());
            }
            let identity = Identity::import(&keys.dir, &agent, &seed_file, expected.as_ref())?;
            print!("{}", describe_key(&identity));
            println!(
                "imported: this key is already a MentisDB identity; keep the key_id it is \
                 registered under there (the register line is only for chains that lack it)"
            );
            Ok(())
        }
        Command::KeyRotate {
            agent,
            harness,
            endpoint,
        } => rotate(&Keys::new(&root, &agent, harness), &endpoint).await,
        Command::NotifyUrl {
            agent,
            harness,
            endpoint,
        } => {
            let identity = Keys::new(&root, &agent, harness).existing()?;
            let daemon = connect(&endpoint, &identity)?;
            daemon.ensure_bound().await?;
            println!("{}", daemon.socket_url("/notify", &agent)?);
            Ok(())
        }
        // Needs its own exit statuses, so `run` handles it before this.
        Command::Listen { .. } => Err(ClientError::Usage("listen is run through cli::run".into())),
        Command::Stream {
            agent,
            harness,
            endpoint,
            update,
        } => {
            let keys = Keys::new(&root, &agent, harness);
            let identity = if keys.harness.is_some() {
                keys.existing()?
            } else {
                Identity::open(&keys.dir, &agent)?
            };
            let daemon = connect(&endpoint, &identity)?;
            let client = Client::open(identity, daemon.clone())?;
            let stdin = super::stdin::stdin();
            stream::run_stdio(client, daemon, update, stdin, tokio::io::stdout()).await
        }
        Command::Whois {
            agent,
            harness,
            endpoint,
            target,
        } => {
            let identity = Keys::new(&root, &agent, harness).existing()?;
            let daemon = connect(&endpoint, &identity)?;
            let client = Client::open(identity, daemon)?;
            println!("{}", pretty(&client.whois(&target).await?));
            Ok(())
        }
        Command::Role {
            target,
            agent,
            harness,
            endpoint,
            role,
        } => {
            let identity = Keys::new(&root, &agent, harness).existing()?;
            let daemon = connect(&endpoint, &identity)?;
            let mut client = Client::open(identity, daemon)?;
            println!(
                "{}",
                pretty(&client.set_role_for(role, target.as_deref()).await?)
            );
            Ok(())
        }
        Command::Topic {
            agent,
            harness,
            endpoint,
            room,
            action,
        } => {
            let identity = Keys::new(&root, &agent, harness).existing()?;
            let daemon = connect(&endpoint, &identity)?;
            let mut client = Client::open(identity, daemon)?;
            let reply = match action {
                TopicAction::List => client.topics(&room).await?,
                TopicAction::Set(edit) => client.set_topic(&room, &edit).await?,
                TopicAction::Close(id) => client.close_topic(&room, id).await?,
            };
            println!("{}", pretty(&reply));
            Ok(())
        }
        Command::Room {
            agent,
            harness,
            endpoint,
            room,
            command,
        } => {
            let identity = Keys::new(&root, &agent, harness).existing()?;
            let daemon = connect(&endpoint, &identity)?;
            let mut client = Client::open(identity, daemon)?;
            if client.is_secure(&room) && command.changes_group() {
                return Err(ClientError::Usage(format!(
                    "{room} is end-to-end encrypted: this changes its group, which the running \
                     `mentischat client run` for {agent} holds; type the command in the chat \
                     instead (/help lists them)"
                )));
            }
            println!(
                "{}",
                pretty(&commands::run(&mut client, &room, &command).await?)
            );
            Ok(())
        }
        Command::Run {
            identity: RunAs::Harness(harness),
            endpoint,
            update,
        } => {
            let stdin = super::stdin::stdin();
            proxy::serve_unbound(
                &root,
                &harness,
                endpoint.daemon()?,
                update,
                stdin,
                tokio::io::stdout(),
            )
            .await
            .map_err(|e| ClientError::Transport(e.to_string()))
        }
        Command::RunHttp {
            endpoint,
            update,
            gateway,
            voice_target,
        } => {
            gateway::bind_with_target(&root, endpoint.daemon()?, update, gateway, voice_target)
                .await?
                .run()
                .await
        }
        Command::Run {
            identity: RunAs::Agent(agent),
            endpoint,
            update,
        } => {
            let identity = Identity::open(&root, &agent)?;
            let daemon = connect(&endpoint, &identity)?;
            let client = Client::open(identity, daemon.clone())?;
            let stdin = super::stdin::stdin();
            proxy::serve(client, daemon, update, stdin, tokio::io::stdout())
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))
        }
    }
}

/// Where a command finds an agent's key: the client directory, or a
/// harness's folder in it.
struct Keys<'a> {
    root: &'a Path,
    agent: &'a str,
    harness: Option<String>,
    dir: PathBuf,
}

impl<'a> Keys<'a> {
    fn new(root: &'a Path, agent: &'a str, harness: Option<String>) -> Self {
        let dir = match &harness {
            Some(h) => harness_dir(root, h),
            None => root.to_path_buf(),
        };
        Self {
            root,
            agent,
            harness,
            dir,
        }
    }

    /// The flags that name this key on the command line.
    fn flags(&self) -> String {
        match &self.harness {
            Some(h) => format!("--harness {h} --agent {}", self.agent),
            None => format!("--agent {}", self.agent),
        }
    }

    /// The agent's identity, which must exist already: these commands never
    /// create a key.
    fn existing(&self) -> Result<Identity, ClientError> {
        if !has_identity(&self.dir, self.agent) {
            return Err(self.missing());
        }
        Identity::open(&self.dir, self.agent)
    }

    /// Why the key is not where the command looked: a harness holds it, or
    /// nobody does.
    fn missing(&self) -> ClientError {
        let agent = self.agent;
        ClientError::Usage(match harness_holds(self) {
            Some(h) => format!("harness {h} holds the key for {agent}: add --harness {h}"),
            None => format!(
                "no identity for {agent}; run `mentischat client key init {}`",
                self.flags()
            ),
        })
    }
}

/// The harness holding the key for an agent that a command without
/// `--harness` names and the client directory has no key for.
fn harness_holds(keys: &Keys<'_>) -> Option<String> {
    if keys.harness.is_some() || has_identity(keys.root, keys.agent) {
        return None;
    }
    harnesses_holding(keys.root, keys.agent).into_iter().next()
}

/// The daemon `endpoint` names, signing as `identity`'s agent when it is a
/// server on another machine.
fn connect(endpoint: &Endpoint, identity: &Identity) -> Result<Daemon, ClientError> {
    let daemon = endpoint
        .daemon()?
        .signing_as(identity.agent(), identity.keypair().clone());
    let dir = identity.dir();
    daemon.attach_pins(super::HomePins::new(dir.parent().unwrap_or(dir)));
    Ok(daemon)
}

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Replace the agent's key: stage a fresh key beside the current one, have
/// the old key sign the rotation, and make the new key the identity only once
/// the daemon has taken it. A staged key left by an interrupted rotation is
/// finished if the daemon already took it, and otherwise reused. The agent's
/// folder is locked throughout, so a harness session holding the name
/// refuses it.
async fn rotate(keys: &Keys<'_>, endpoint: &Endpoint) -> Result<(), ClientError> {
    let (dir, agent) = (keys.dir.as_path(), keys.agent);
    keys.existing()?;
    let (mut identity, _lock) = Identity::open_locked(dir, agent)?;
    let daemon = connect(endpoint, &identity)?;
    let probe = Client::open(Identity::open(dir, agent)?, daemon.clone())?;
    let groups = probe.live_secure_rooms();
    let binding = probe.binding().await?;
    if let Some(room) = groups.first() {
        return Err(ClientError::Usage(format!(
            "{agent} is in the end-to-end encrypted room {room}, whose group knows this key; \
             leave it first (/leave in the chat)"
        )));
    }
    let next = identity.stage_rotation()?;
    let bound = daemon
        .call("GET", &format!("/agents/{agent}/key"), None)
        .await?;
    if bound["publicKey"].as_str() == Some(next.public().to_hex().as_str()) {
        identity.finish_rotation(next)?;
        print!("{}", describe_key(&identity));
        println!("rotated (finished an interrupted rotation)");
        return Ok(());
    }
    let new = next.public();
    let counter = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(1, |d| d.as_micros() as u64);
    let body = serde_json::json!({
        "new_key": new.to_hex(),
        "counter": counter,
        "signature": identity
            .keypair()
            .sign(&crate::signed::rotate_key_payload_for(
                binding, agent, counter, &new,
            ))
            .to_hex(),
        "proof": next
            .keypair()
            .sign(&crate::signed::register_key_payload_for(
                binding, agent, &new,
            ))
            .to_hex(),
    });
    match daemon
        .call("POST", &format!("/agents/{agent}/key/rotate"), Some(&body))
        .await
    {
        Ok(_) => {
            identity.finish_rotation(next)?;
            print!("{}", describe_key(&identity));
            println!(
                "rotated: restart the agent's `mentischat client run`, and register the new \
                 key in MentisDB if the agent uses it there"
            );
            Ok(())
        }
        Err(e) => {
            if matches!(
                &e,
                ClientError::Daemon {
                    status: 400..=499,
                    ..
                }
            ) {
                identity.abandon_rotation();
            } else {
                // The server may have committed before the reply was lost.
                eprintln!("Rotation outcome unknown. Run `mentischat client key rotate {}` again with the same server settings to reconcile the staged key.", keys.flags());
            }
            Err(e)
        }
    }
}

#[cfg(test)]
mod listen_state_tests {
    use super::*;

    /// A symlink planted at `<state>.tmp` must not redirect the write: the
    /// link target stays untouched and the state file gets the new state.
    #[test]
    fn test_save_listen_state_does_not_follow_a_planted_tmp_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim");
        std::fs::write(&victim, "precious").unwrap();
        let path = dir.path().join("state.json");
        std::os::unix::fs::symlink(&victim, dir.path().join("state.json.tmp")).unwrap();
        save_listen_state(&path, &ListenState::default()).unwrap();
        assert_eq!(std::fs::read_to_string(&victim).unwrap(), "precious");
        assert!(load_listen_state(&path).is_ok());
        assert!(std::fs::symlink_metadata(&path).unwrap().is_file());
    }
}

#[cfg(test)]
mod rotation_tests {
    use super::*;
    use axum::{http::StatusCode, routing::get, Json, Router};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn rotation_reconciles_uncertain_commit_and_discards_refusal() {
        for status in [StatusCode::SERVICE_UNAVAILABLE, StatusCode::CONFLICT] {
            let dir = tempfile::tempdir().unwrap();
            let keys = Keys::new(dir.path(), "Alice", None);
            let identity = Identity::open(dir.path(), "Alice").unwrap();
            let staged = identity.dir().join("identity.key.next");
            let bound = Arc::new(Mutex::new(identity.public().to_hex()));
            let read = bound.clone();
            let write = bound.clone();
            let app =
                Router::new()
                    .route(
                        "/agents/Alice/key",
                        get(move || async move {
                            Json(json!({"publicKey": read.lock().unwrap().clone()}))
                        }),
                    )
                    .route(
                        "/agents/Alice/key/rotate",
                        axum::routing::post(move |Json(body): Json<Value>| async move {
                            if status.is_server_error() {
                                *write.lock().unwrap() =
                                    body["new_key"].as_str().unwrap().to_owned();
                            }
                            (status, Json(json!({"error": "key_in_use"})))
                        }),
                    );
            let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = Endpoint::Local(socket.local_addr().unwrap());
            let server = tokio::spawn(async move { axum::serve(socket, app).await.unwrap() });
            let error = rotate(&keys, &endpoint).await.unwrap_err();
            assert!(
                matches!(error, ClientError::Daemon { status: code, .. } if code == status.as_u16()),
                "{error}"
            );
            assert_eq!(staged.exists(), status.is_server_error());
            if status.is_server_error() {
                rotate(&keys, &endpoint).await.unwrap();
                assert_eq!(
                    keys.existing().unwrap().public().to_hex(),
                    *bound.lock().unwrap()
                );
                assert!(!staged.exists());
            }
            server.abort();
        }
    }
}
