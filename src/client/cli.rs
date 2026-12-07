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
//! ```

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use super::commands::{self, RoomCommand};
use super::{
    default_client_dir, proxy, Client, ClientError, Daemon, Endpoint, Identity, UpdatePolicy,
};
use crate::names::AgentName;
use crate::signed::PublicKey;

/// Usage text for `mentischat client`.
pub const USAGE: &str = "\
Usage: mentischat client run --agent NAME [--addr HOST:PORT | --server URL]
                             [--update-messages N] [--update-minutes M]
       mentischat client run --harness NAME [--addr HOST:PORT | --server URL]
                             [--update-messages N] [--update-minutes M]
       mentischat client key init|show --agent NAME
       mentischat client key import --agent NAME --seed-file PATH
                                    [--public-key HEX]
       mentischat client key rotate --agent NAME [--addr HOST:PORT]
       mentischat client notify-url --agent NAME [--server https://HOST[:PORT]]
       mentischat client whois NAME --agent NAME [--addr HOST:PORT]
       mentischat client room COMMAND ROOM [NAME] --agent NAME [--addr HOST:PORT]

run   serve MCP over stdio for one agent, signing and encrypting for secure
      rooms; configure your harness with this as an MCP stdio server.
      --agent NAME fixes the agent's name. --harness NAME lets the agent pick
      its name with register instead, keeping its key under
      <client dir>/harness/NAME/, so one harness's sessions can each take a
      name that no other harness's keys can take; one session at a time holds
      a name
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
      key. Stop `client run` for the agent first and start it again after. Not
      while the agent is in an end-to-end encrypted room (leave it first). Print
      the new key: register it in MentisDB too
whois show who holds NAME: key, fingerprint, provider, description. Compare
      the fingerprint with its owner out of band to know you have the right key
room  run a room command as the agent: members ROOM, invite|kick|ban|unban|
      promote|demote ROOM NAME, leave ROOM. Admin commands need an admin. In a
      chat through `client run`, the same commands are messages: /ban NAME,
      /members, /whois NAME, ... (/help lists them). In an end-to-end encrypted
      room, invite, kick, ban and leave change the MLS group, so use them in
      the chat, where the running client holds the group

Keys live in MENTISCHAT_CLIENT_DIR (default ~/.cloudllm/mentischat/client),
one 0600 file per agent; a harness's agents are under harness/NAME/ there
(point MENTISCHAT_CLIENT_DIR at that folder to run key, whois or room for one
of them). --addr defaults to the daemon's 127.0.0.1:9480. For a server on another machine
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
        /// The agent name.
        agent: String,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// When to refresh the client's key in each secure room.
        update: UpdatePolicy,
    },
    /// Serve the stdio proxy for one harness: the agent picks its name with
    /// `register`, and its key lives in the harness's own folder,
    /// `<client dir>/harness/<harness>/<agent>/`.
    RunHarness {
        /// The harness name, which names its key folder.
        harness: String,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// When to refresh the client's key in each secure room.
        update: UpdatePolicy,
    },
    /// Create the identity if missing, then print its public key.
    KeyInit {
        /// The agent name.
        agent: String,
    },
    /// Print the public key of an existing identity (creating none).
    KeyShow {
        /// The agent name.
        agent: String,
    },
    /// Replace the agent's key with a fresh one.
    KeyRotate {
        /// The agent name.
        agent: String,
        /// Where the daemon is.
        endpoint: Endpoint,
    },
    /// Show who holds a name.
    Whois {
        /// The agent acting.
        agent: String,
        /// Where the daemon is.
        endpoint: Endpoint,
        /// The name looked up.
        target: String,
    },
    /// Run a room command.
    Room {
        /// The agent acting.
        agent: String,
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
        /// Where the daemon is.
        endpoint: Endpoint,
    },
    /// Adopt an existing seed file as the identity, then print its public key.
    KeyImport {
        /// The agent name.
        agent: String,
        /// The seed file to adopt (MentisDB's format: 64 hex digits).
        seed_file: PathBuf,
        /// Refuse unless the seed's public key is this one.
        expected: Option<PublicKey>,
    },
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
/// `--agent`, an `--addr` that is not a loopback socket address, a
/// `--public-key` that is not a valid Ed25519 key, `key import` without
/// `--seed-file`, or a `--harness` that is invalid, given with `--agent`, or
/// given to a command other than `run`.
///
/// # Examples
///
/// ```
/// use mentischat::client::cli::{parse, Command};
///
/// let args: Vec<String> = ["key", "show", "--agent", "Vega"].map(String::from).to_vec();
/// assert_eq!(parse(&args), Ok(Command::KeyShow { agent: "Vega".into() }));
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
    let mut it = flags.into_iter();
    while let Some(flag) = it.next() {
        let value = it
            .next()
            .ok_or_else(|| err("a flag is missing its value"))?;
        match flag.as_str() {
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
    if let Some(harness) = harness {
        return run_harness(&words, harness, agent.is_some(), endpoint, update);
    }
    let agent = agent.ok_or_else(|| err("--agent is required"))?;
    AgentName::parse(&agent).map_err(|_| err("--agent is not a valid agent name"))?;
    match words
        .iter()
        .map(|w| w.as_str())
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["run"] => Ok(Command::Run {
            agent,
            endpoint,
            update,
        }),
        ["key", "init"] => Ok(Command::KeyInit { agent }),
        ["key", "show"] => Ok(Command::KeyShow { agent }),
        ["key", "import"] => Ok(Command::KeyImport {
            agent,
            seed_file: seed_file.ok_or_else(|| err("key import needs --seed-file"))?,
            expected,
        }),
        ["key", "rotate"] => Ok(Command::KeyRotate { agent, endpoint }),
        ["notify-url"] => Ok(Command::NotifyUrl { agent, endpoint }),
        ["whois", target] => {
            AgentName::parse(target).map_err(|_| err("NAME is not a valid agent name"))?;
            Ok(Command::Whois {
                agent,
                endpoint,
                target: (*target).to_string(),
            })
        }
        ["room", verb, room, rest @ ..] if rest.len() <= 1 => {
            crate::names::RoomName::parse(room)
                .map_err(|_| err("ROOM is not a valid room name"))?;
            let command = RoomCommand::from_words(verb, rest.first().copied())
                .map_err(|e| UsageError(e.0))?;
            Ok(Command::Room {
                agent,
                endpoint,
                room: (*room).to_string(),
                command,
            })
        }
        _ => Err(err("unknown subcommand")),
    }
}

/// `run --harness NAME`: the only command that takes `--harness`, and not
/// together with `--agent`, since the agent picks its name at `register`.
fn run_harness(
    words: &[&String],
    harness: String,
    with_agent: bool,
    endpoint: Endpoint,
    update: UpdatePolicy,
) -> Result<Command, UsageError> {
    let err = |m: &str| UsageError(m.to_string());
    if !matches!(words, [w] if w.as_str() == "run") {
        return Err(err(
            "--harness is for run; other commands find a harness's keys with \
             MENTISCHAT_CLIENT_DIR=<client dir>/harness/<NAME>",
        ));
    }
    if with_agent {
        return Err(err(
            "--harness and --agent are exclusive: with --harness the agent picks its name at register",
        ));
    }
    AgentName::parse(&harness).map_err(|_| err("--harness is not a valid name"))?;
    Ok(Command::RunHarness {
        harness,
        endpoint,
        update,
    })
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
    match execute(command).await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("mentischat client: {e}");
            1
        }
    }
}

async fn execute(command: Command) -> Result<(), ClientError> {
    let dir = default_client_dir()?;
    match command {
        Command::KeyInit { agent } => {
            print!("{}", describe_key(&Identity::open(&dir, &agent)?));
            Ok(())
        }
        Command::KeyShow { agent } => {
            if !key_exists(&dir, &agent) {
                return Err(ClientError::Usage(format!(
                    "no identity for {agent}; run `mentischat client key init --agent {agent}`"
                )));
            }
            print!("{}", describe_key(&Identity::open(&dir, &agent)?));
            Ok(())
        }
        Command::KeyImport {
            agent,
            seed_file,
            expected,
        } => {
            let identity = Identity::import(&dir, &agent, &seed_file, expected.as_ref())?;
            print!("{}", describe_key(&identity));
            println!(
                "imported: this key is already a MentisDB identity; keep the key_id it is \
                 registered under there (the register line is only for chains that lack it)"
            );
            Ok(())
        }
        Command::KeyRotate { agent, endpoint } => rotate(&dir, &agent, &endpoint).await,
        Command::NotifyUrl { agent, endpoint } => {
            let identity = existing(&dir, &agent)?;
            let daemon = connect(&endpoint, &identity)?;
            println!("{}", daemon.socket_url("/notify", &agent)?);
            Ok(())
        }
        Command::Whois {
            agent,
            endpoint,
            target,
        } => {
            let identity = existing(&dir, &agent)?;
            let daemon = connect(&endpoint, &identity)?;
            let client = Client::open(identity, daemon)?;
            println!("{}", pretty(&client.whois(&target).await?));
            Ok(())
        }
        Command::Room {
            agent,
            endpoint,
            room,
            command,
        } => {
            let identity = existing(&dir, &agent)?;
            let daemon = connect(&endpoint, &identity)?;
            let mut client = Client::open(identity, daemon)?;
            if client.is_secure(&room) && command.changes_group() {
                return Err(ClientError::Usage(format!(
                    "{room} is end-to-end encrypted: this changes its group, which the running \
                     `mentischat client run --agent {agent}` holds; type the command in the chat \
                     instead (/help lists them)"
                )));
            }
            println!(
                "{}",
                pretty(&commands::run(&mut client, &room, &command).await?)
            );
            Ok(())
        }
        Command::RunHarness {
            harness,
            endpoint,
            update,
        } => {
            let dir = harness_dir(&dir, &harness);
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            proxy::serve_unbound(dir, endpoint.daemon()?, update, stdin, tokio::io::stdout())
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))
        }
        Command::Run {
            agent,
            endpoint,
            update,
        } => {
            let identity = Identity::open(&dir, &agent)?;
            let daemon = connect(&endpoint, &identity)?;
            let client = Client::open(identity, daemon.clone())?;
            let stdin = tokio::io::BufReader::new(tokio::io::stdin());
            proxy::serve(client, daemon, update, stdin, tokio::io::stdout())
                .await
                .map_err(|e| ClientError::Transport(e.to_string()))
        }
    }
}

/// The key folder of `harness` under the client directory `client_dir`:
/// `<client_dir>/harness/<harness>`, lowercased like agent folders.
///
/// # Examples
///
/// ```
/// use mentischat::client::cli::harness_dir;
/// use std::path::Path;
///
/// assert_eq!(
///     harness_dir(Path::new("/keys"), "Claude_Code"),
///     Path::new("/keys/harness/claude_code")
/// );
/// ```
pub fn harness_dir(client_dir: &Path, harness: &str) -> PathBuf {
    client_dir
        .join("harness")
        .join(harness.to_ascii_lowercase())
}

/// The daemon `endpoint` names, signing as `identity`'s agent when it is a
/// server on another machine.
fn connect(endpoint: &Endpoint, identity: &Identity) -> Result<Daemon, ClientError> {
    Ok(endpoint
        .daemon()?
        .signing_as(identity.agent(), identity.keypair().clone()))
}

/// The agent's identity, which must exist already.
fn existing(dir: &Path, agent: &str) -> Result<Identity, ClientError> {
    if !key_exists(dir, agent) {
        return Err(ClientError::Usage(format!(
            "no identity for {agent}; run `mentischat client key init --agent {agent}`"
        )));
    }
    Identity::open(dir, agent)
}

fn pretty(value: &serde_json::Value) -> String {
    serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
}

/// Replace the agent's key: stage a fresh key beside the current one, have
/// the old key sign the rotation, and make the new key the identity only once
/// the daemon has taken it. A staged key left by an interrupted rotation is
/// finished if the daemon already took it, and otherwise reused.
async fn rotate(dir: &Path, agent: &str, endpoint: &Endpoint) -> Result<(), ClientError> {
    let mut identity = existing(dir, agent)?;
    let daemon = connect(endpoint, &identity)?;
    let groups = Client::open(Identity::open(dir, agent)?, daemon.clone())?.live_secure_rooms();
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
            .sign(&crate::signed::rotate_key_payload(agent, counter, &new))
            .to_hex(),
        "proof": next
            .keypair()
            .sign(&crate::signed::register_key_payload(agent, &new))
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
                "rotated: restart `mentischat client run --agent {agent}`, and register the new \
                 key in MentisDB if the agent uses it there"
            );
            Ok(())
        }
        Err(e) => {
            identity.abandon_rotation();
            Err(e)
        }
    }
}

fn key_exists(dir: &Path, agent: &str) -> bool {
    dir.join(agent.to_ascii_lowercase())
        .join("identity.key")
        .exists()
}
