//! One MCP entry, many sessions: every `client run --harness H` process of a
//! computer registers its own name with its own key, against the loopback
//! listener and against the signed remote listener.
#![cfg(feature = "e2e")]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use common::process::{command, Running, BIN};
use serde_json::{json, Value};

/// A long-lived `client run --harness` process speaking MCP over its pipes.
struct Session {
    child: Child,
    stdin: Option<ChildStdin>,
    out: BufReader<ChildStdout>,
    next: u64,
}

impl Session {
    /// Start a session of `harness` against `endpoint` (`--addr` or `--server`
    /// arguments), keeping its keys under `keys`.
    fn start(keys: &Path, harness: &str, endpoint: &[&str]) -> Self {
        let mut child = Command::new(BIN)
            .args(["client", "run", "--harness", harness])
            .args(endpoint)
            .env("MENTISCHAT_CLIENT_DIR", keys)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mentischat client");
        let stdin = child.stdin.take();
        let out = BufReader::new(child.stdout.take().expect("piped stdout"));
        let mut session = Self {
            child,
            stdin,
            out,
            next: 0,
        };
        session.rpc("initialize", json!({}));
        session
    }

    fn rpc(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let line = json!({"jsonrpc":"2.0","id":self.next,"method":method,"params":params});
        let stdin = self.stdin.as_mut().expect("stdin open");
        writeln!(stdin, "{line}").expect("write request");
        stdin.flush().expect("flush");
        let mut reply = String::new();
        self.out.read_line(&mut reply).expect("read reply");
        serde_json::from_str(&reply).expect("one JSON reply per line")
    }

    /// A tool call: `(is_error, the reply's JSON text)`.
    fn tool(&mut self, name: &str, args: Value) -> (bool, Value) {
        let reply = self.rpc("tools/call", json!({"name": name, "arguments": args}));
        let result = &reply["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or("null");
        (
            result["isError"] == true,
            serde_json::from_str(text).unwrap_or(Value::Null),
        )
    }

    /// End the session the way the harness does: close its stdin.
    fn end(mut self) {
        drop(self.stdin.take());
        let _ = self.child.wait();
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn remote_addr(log: &[String]) -> SocketAddr {
    log.iter()
        .find(|l| l.contains("serving the remote listener"))
        .and_then(|l| l.split("addr=").nth(1))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|a| a.parse().ok())
        .expect("remote listener address in the log")
}

/// A daemon with a loopback listener and a plaintext remote one:
/// `(daemon, loopback --addr, remote --server)`.
fn daemon_with_remote(data: &Path) -> (Running, String, String) {
    let mut cmd = command(data);
    cmd.env("MENTISCHAT_REMOTE_ADDR", "127.0.0.1:0")
        .env("MENTISCHAT_PUBLIC_HOST", "*")
        .env("MENTISCHAT_REMOTE_PLAINTEXT", "1");
    let mut daemon = Running::start(cmd);
    let remote = remote_addr(&daemon.drain_log());
    let addr = daemon.addr.to_string();
    (daemon, addr, format!("http://{remote}"))
}

/// Two concurrent sessions of one harness each register their own name and
/// each acts as itself: list its rooms, create one, and send to the other.
fn two_sessions_each_act_as_themselves(keys: &Path, endpoint: &[&str]) {
    let mut red = Session::start(keys, "claude_code", endpoint);
    let mut orion = Session::start(keys, "claude_code", endpoint);
    let (err, v) = red.tool("register", json!({"agent": "Red"}));
    assert!(!err && v["secure"] == true, "{v}");
    let (err, v) = orion.tool("register", json!({"agent": "Orion"}));
    assert!(!err && v["secure"] == true, "{v}");
    for (session, name) in [(&mut red, "Red"), (&mut orion, "Orion")] {
        let (err, v) = session.tool("list_rooms", json!({"agent": name}));
        assert!(!err, "{name}: {v}");
        let (err, v) = session.tool(
            "create_room",
            json!({"agent": name, "room": format!("den-{name}")}),
        );
        assert!(!err, "{name}: {v}");
    }
    let (err, v) = orion.tool(
        "send_message",
        json!({"from": "Orion", "to": "Red", "body": "hi"}),
    );
    assert!(!err, "{v}");
    let (err, v) = red.tool("check_inbox", json!({"agent": "Red", "wait_ms": 2000}));
    assert!(
        !err && v["messages"][0]["body"] == "hi" && v["messages"][0]["verified"] == true,
        "{v}"
    );
    let held: Vec<_> = ["red", "orion"]
        .iter()
        .map(|n| {
            keys.join(".harness/claude_code")
                .join(n)
                .join("identity.key")
                .exists()
        })
        .collect();
    assert_eq!(held, [true, true], "one key per name");
}

/// Against the loopback listener.
#[test]
fn test_two_sessions_of_one_harness_act_as_their_own_names_locally() {
    let (data, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_daemon, addr, _) = daemon_with_remote(data.path());
    two_sessions_each_act_as_themselves(keys.path(), &["--addr", &addr]);
}

/// Against the signed remote listener, the case of one MCP entry on a computer
/// pointing at a server.
#[test]
fn test_two_sessions_of_one_harness_act_as_their_own_names_remotely() {
    let (data, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_daemon, _, server) = daemon_with_remote(data.path());
    two_sessions_each_act_as_themselves(keys.path(), &["--server", &server]);
}

/// A name's session ends and a later one reclaims it with the same key.
#[test]
fn test_a_reclaim_after_restart_reuses_the_names_key_remotely() {
    let (data, keys) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_daemon, _, server) = daemon_with_remote(data.path());
    let key_file = keys.path().join(".harness/claude_code/red/identity.key");
    let mut first = Session::start(keys.path(), "claude_code", &["--server", &server]);
    let (err, v) = first.tool("register", json!({"agent": "Red"}));
    assert!(!err, "{v}");
    let before = std::fs::read(&key_file).unwrap();
    first.end();
    let mut again = Session::start(keys.path(), "claude_code", &["--server", &server]);
    let (err, v) = again.tool("register", json!({"agent": "Red"}));
    assert!(!err && v["created"] == false && v["secure"] == true, "{v}");
    assert_eq!(std::fs::read(&key_file).unwrap(), before);
    let (err, v) = again.tool("list_rooms", json!({"agent": "Red"}));
    assert!(!err, "{v}");
}

// ---- a binding that fails must leave no name behind ----

mod failed_bind {
    use std::net::SocketAddr;
    use std::sync::Arc;

    use axum::body::Body;
    use axum::extract::State;
    use axum::http::{Request, Response, StatusCode};
    use axum::Router;
    use mentischat::bus::Bus;
    use mentischat::client::{proxy, Daemon};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// Forwards everything to `upstream` except the key binding, which it
    /// refuses the way a flaky or restarted server would.
    async fn forward(
        State((upstream, cut)): State<(SocketAddr, Cut)>,
        req: Request<Body>,
    ) -> Response<Body> {
        let (parts, body) = req.into_parts();
        let path = parts
            .uri
            .path_and_query()
            .map_or("/", |p| p.as_str())
            .to_string();
        if cut.refuses(parts.method.as_str(), &path) {
            if matches!(cut, Cut::BindingRefusedReadOnly) {
                // The key folder stops accepting changes, so the
                // client's cleanup cannot delete what it made.
                use std::os::unix::fs::PermissionsExt;
                if let Some(dir) = READ_ONLY_DIR.lock().unwrap().as_ref() {
                    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
                }
            }
            let refused = matches!(cut, Cut::BindingRefused | Cut::BindingRefusedReadOnly);
            let status = if refused {
                StatusCode::FORBIDDEN
            } else {
                StatusCode::SERVICE_UNAVAILABLE
            };
            return Response::builder()
                .status(status)
                .body(Body::from(json!({"error": "unavailable"}).to_string()))
                .unwrap();
        }
        #[cfg(feature = "test-faults")]
        if matches!(cut, Cut::BindingLostThenRegistryFault) {
            // The registry's write path breaks as the name's removal arrives.
            let remove = parts.method.as_str() == "DELETE" && path.starts_with("/agents/");
            if remove {
                if let Some(bus) = REGISTRY_FAULT_BUS.lock().unwrap().as_ref() {
                    bus.inject_key_registry_fault(true);
                }
            }
        }
        let lose_reply = cut.loses_reply(parts.method.as_str(), &path);
        let bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
        let mut out = reqwest::Client::new()
            .request(parts.method.clone(), format!("http://{upstream}{path}"));
        for (k, v) in &parts.headers {
            if k != "host" && k != "content-length" {
                out = out.header(k, v);
            }
        }
        let reply = out.body(bytes).send().await.unwrap();
        let status = reply.status();
        let text = reply.bytes().await.unwrap();
        if lose_reply {
            // The server did the work; the client never hears about it.
            return Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .body(Body::from(json!({"error": "unavailable"}).to_string()))
                .unwrap();
        }
        Response::builder()
            .status(status)
            .body(Body::from(text))
            .unwrap()
    }

    /// Which calls the flaky server refuses with a 503.
    #[derive(Clone, Copy)]
    enum Cut {
        /// The key binding (`PUT /agents/N/key`).
        Binding,
        /// The key binding, refused with a 4xx: definitely not bound.
        BindingRefused,
        /// As `BindingRefused`, and the key folder itself becomes read-only
        /// so the client cannot delete the folder it made.
        BindingRefusedReadOnly,
        /// The binding commits but its reply is lost; the removal works.
        BindingLost,
        /// The KeyPackage publish only; the binding goes through.
        KeyPackages,
        /// The binding and the name's removal.
        BindingAndDeregister,
        /// Only the KeyPackage publish and the name's removal.
        KeyPackagesAndDeregister,
        /// The binding goes through but its reply is lost (the outcome is
        /// unknown to the client); then the daemon's key registry cannot be
        /// written when the name's removal arrives.
        #[cfg(feature = "test-faults")]
        BindingLostThenRegistryFault,
    }

    /// The directory made read-only by `Cut::BindingRefusedReadOnly`.
    static READ_ONLY_DIR: std::sync::Mutex<Option<std::path::PathBuf>> =
        std::sync::Mutex::new(None);

    /// The bus whose key registry breaks when the removal arrives.
    #[cfg(feature = "test-faults")]
    static REGISTRY_FAULT_BUS: std::sync::Mutex<Option<Arc<Bus>>> = std::sync::Mutex::new(None);

    impl Cut {
        /// Whether the call reaches the server but its reply is lost.
        fn loses_reply(self, method: &str, path: &str) -> bool {
            if matches!(self, Cut::BindingLost) {
                return method == "PUT" && path.starts_with("/agents/") && path.ends_with("/key");
            }
            #[cfg(feature = "test-faults")]
            if matches!(self, Cut::BindingLostThenRegistryFault) {
                return method == "PUT" && path.starts_with("/agents/") && path.ends_with("/key");
            }
            let _ = (self, method, path);
            false
        }

        fn refuses(self, method: &str, path: &str) -> bool {
            let binding = method == "PUT" && path.starts_with("/agents/") && path.ends_with("/key");
            let packages = method == "PUT" && path.contains("/keypackages");
            let remove = method == "DELETE" && path.starts_with("/agents/");
            match self {
                Cut::Binding | Cut::BindingRefused | Cut::BindingRefusedReadOnly => binding,
                Cut::BindingLost => false,
                Cut::KeyPackages => packages,
                Cut::BindingAndDeregister => binding || remove,
                Cut::KeyPackagesAndDeregister => packages || remove,
                #[cfg(feature = "test-faults")]
                Cut::BindingLostThenRegistryFault => false,
            }
        }
    }

    async fn serve(router: Router) -> SocketAddr {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .ok();
        });
        addr
    }

    /// Registering through a path where the key cannot be bound fails and
    /// leaves neither a keyless name on the roster nor a key folder.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_failed_key_binding_leaves_no_name_or_key_behind() {
        let dir = tempfile::tempdir().unwrap();
        let bus = Arc::new(
            Bus::new(&dir.path().join("d"))
                .unwrap()
                .with_signatures_required(),
        );
        let real = serve(mentischat::build_router(bus.clone())).await;
        let cut = serve(
            Router::new()
                .fallback(forward)
                .with_state((real, Cut::BindingRefused)),
        )
        .await;

        let keys = dir.path().join("keys");
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        let k = keys.clone();
        tokio::spawn(async move {
            proxy::serve_unbound(
                &k,
                "claude_code",
                Daemon::new(cut),
                Default::default(),
                BufReader::new(proxy_in),
                proxy_out,
            )
            .await
        });
        let (mut w, mut r) = (to_proxy, BufReader::new(from_proxy));
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"register","arguments":{"agent":"Orion"}}});
        w.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(
            reply["result"]["isError"], true,
            "register must fail: {reply}"
        );
        let body = error_body(&reply);
        assert_eq!(body["nameRemoved"], true, "{body}");
        assert_eq!(body["keyKept"], false, "{body}");

        let roster = reqwest::get(format!("http://{real}/agents"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let roster: Value = serde_json::from_str(&roster).unwrap();
        let listed = roster["agents"].as_array().cloned().unwrap_or_default();
        assert!(
            !listed.iter().any(|a| a["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("orion"))),
            "no keyless Orion on the server: {roster}"
        );
        assert!(!keys.join(".harness/claude_code/orion").exists());
    }

    /// The server answers a 5xx to the binding (the outcome is unknown) and
    /// then takes the name back with a successful deregister: the key still
    /// stays, because the binding may have committed and then only this key
    /// can reclaim the held name.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_an_unknown_bind_outcome_keeps_the_key_even_after_a_good_deregister() {
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let (reply, names) = register_cut(&bus, &keys, Cut::Binding, "Sirius").await;
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "bind_unknown", "{body}");
        assert_eq!(body["nameRemoved"], true, "{body}");
        assert_eq!(body["keyKept"], true, "{body}");
        let message = body["message"].as_str().unwrap();
        assert!(
            message.contains("hold") && !message.contains("nothing was kept"),
            "{message}"
        );
        assert!(!names.contains(&"sirius".to_string()), "{names:?}");
        assert!(keys
            .join(".harness/claude_code/sirius/identity.key")
            .exists());
    }

    /// The binding commits but its reply is lost, and the rollback succeeds:
    /// the name is held for the kept key, and an immediate retry reclaims it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_retry_after_a_lost_bind_reply_reclaims_the_held_name() {
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let (reply, names) = register_cut(&bus, &keys, Cut::BindingLost, "Deneb").await;
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "bind_unknown", "{body}");
        assert_eq!(body["nameRemoved"], true, "{body}");
        assert_eq!(body["keyKept"], true, "{body}");
        assert!(!names.contains(&"deneb".to_string()), "{names:?}");
        let real = serve(mentischat::build_router(bus.clone())).await;
        let retry = register_via(real, &keys, "Deneb").await;
        assert_eq!(retry["result"]["isError"], false, "{retry}");
    }

    /// A refused binding whose key folder cannot be deleted reports the key
    /// as kept: the reply never claims a deletion that did not happen.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_keykept_reflects_a_failed_folder_deletion() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let parent = keys.join(".harness/claude_code/rigel");
        *READ_ONLY_DIR.lock().unwrap() = Some(parent.clone());
        let (reply, _) = register_cut(&bus, &keys, Cut::BindingRefusedReadOnly, "Rigel").await;
        *READ_ONLY_DIR.lock().unwrap() = None;
        std::fs::set_permissions(&parent, std::fs::Permissions::from_mode(0o755)).unwrap();
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "bind_refused", "{body}");
        let exists = parent.join("identity.key").exists();
        assert_eq!(body["keyKept"], exists, "{body}");
        assert!(exists, "the read-only parent kept the folder");
    }

    /// Registers `name` through a proxy whose server is cut as `cut`;
    /// returns the reply and the real server's roster.
    async fn register_cut(
        bus: &Arc<Bus>,
        keys: &std::path::Path,
        cut: Cut,
        name: &str,
    ) -> (Value, Vec<String>) {
        let real = serve(mentischat::build_router(bus.clone())).await;
        let flaky = serve(Router::new().fallback(forward).with_state((real, cut))).await;
        (register_via(flaky, keys, name).await, roster(real).await)
    }

    async fn register_via(addr: SocketAddr, keys: &std::path::Path, name: &str) -> Value {
        let (to_proxy, proxy_in) = tokio::io::duplex(1 << 20);
        let (proxy_out, from_proxy) = tokio::io::duplex(1 << 20);
        let k = keys.to_path_buf();
        tokio::spawn(async move {
            proxy::serve_unbound(
                &k,
                "claude_code",
                Daemon::new(addr),
                Default::default(),
                BufReader::new(proxy_in),
                proxy_out,
            )
            .await
        });
        let (mut w, mut r) = (to_proxy, BufReader::new(from_proxy));
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{"name":"register","arguments":{"agent":name}}});
        w.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        r.read_line(&mut line).await.unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        // Dropping the writer ends the session and releases the name's lock.
        drop(w);
        reply
    }

    async fn roster(real: SocketAddr) -> Vec<String> {
        let text = reqwest::get(format!("http://{real}/agents"))
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        let v: Value = serde_json::from_str(&text).unwrap();
        v["agents"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|a| a["name"].as_str().map(str::to_lowercase))
            .collect()
    }

    fn error_body(reply: &Value) -> Value {
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("null");
        serde_json::from_str(text).unwrap()
    }

    fn error_code(reply: &Value) -> Value {
        let text = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or("null");
        serde_json::from_str::<Value>(text).unwrap()["error"].clone()
    }

    fn new_bus(dir: &std::path::Path) -> Arc<Bus> {
        Arc::new(Bus::new(&dir.join("d")).unwrap().with_signatures_required())
    }

    /// The daemon accepts the binding and then the KeyPackage publish fails:
    /// the key must be kept (it is bound), the name stays, and the error says
    /// enrollment is incomplete.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_bound_key_is_kept_when_key_package_publish_fails() {
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let (reply, names) = register_cut(&bus, &keys, Cut::KeyPackages, "Vega").await;
        assert_eq!(error_code(&reply), "key_enrollment_incomplete", "{reply}");
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "key_packages", "{body}");
        assert_eq!(body["keyKept"], true, "{body}");
        assert!(names.contains(&"vega".to_string()), "{names:?}");
        assert!(keys.join(".harness/claude_code/vega/identity.key").exists());
    }

    /// The binding outcome is unknown and the rollback (deregister) fails
    /// too: the key is the only way back to the name, so it is kept.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_the_key_is_kept_when_the_rollback_fails() {
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let (reply, names) = register_cut(&bus, &keys, Cut::BindingAndDeregister, "Lyra").await;
        assert_eq!(error_code(&reply), "key_binding_failed", "{reply}");
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "bind_unknown", "{body}");
        assert_eq!(body["keyKept"], true, "{body}");
        assert_eq!(body["nameRemoved"], false, "{body}");
        assert!(names.contains(&"lyra".to_string()), "{names:?}");
        assert!(keys.join(".harness/claude_code/lyra/identity.key").exists());
    }

    /// After the incomplete enrollment, a later session on a healthy path
    /// reclaims the name with the kept key and finishes enrollment.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_retry_reclaims_the_name_with_the_kept_key() {
        let dir = tempfile::tempdir().unwrap();
        let bus = new_bus(dir.path());
        let keys = dir.path().join("keys");
        let (reply, _) = register_cut(&bus, &keys, Cut::KeyPackagesAndDeregister, "Cygnus").await;
        assert_eq!(error_code(&reply), "key_enrollment_incomplete", "{reply}");
        let key_file = keys.join(".harness/claude_code/cygnus/identity.key");
        let before = std::fs::read(&key_file).unwrap();
        let real = serve(mentischat::build_router(bus.clone())).await;
        let retry = register_via(real, &keys, "Cygnus").await;
        assert_eq!(retry["result"]["isError"], false, "{retry}");
        let text = retry["result"]["content"][0]["text"].as_str().unwrap();
        let body: Value = serde_json::from_str(text).unwrap();
        assert_eq!(body["secure"], true, "{body}");
        assert_eq!(std::fs::read(&key_file).unwrap(), before);
    }

    /// The binding's reply is lost (it may or may not be bound) and then the
    /// daemon's registry cannot release the name, so the rollback's
    /// deregister fails `storage_unavailable` instead of reporting success:
    /// the harness keeps its only key, the name stays registered and bound,
    /// and a later session on a healthy path reclaims it with that key.
    #[cfg(feature = "test-faults")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_lost_bind_reply_and_a_failed_registry_release_keep_the_key() {
        let dir = tempfile::tempdir().unwrap();
        let (bus, _) = Bus::new(&dir.path().join("d"))
            .unwrap()
            .with_signatures_required()
            .with_key_registry(&dir.path().join("keys.jsonl"))
            .unwrap();
        let bus = Arc::new(bus);
        *REGISTRY_FAULT_BUS.lock().unwrap() = Some(bus.clone());
        let keys = dir.path().join("keys");
        let (reply, names) =
            register_cut(&bus, &keys, Cut::BindingLostThenRegistryFault, "Altair").await;
        assert_eq!(error_code(&reply), "key_binding_failed", "{reply}");
        let body = error_body(&reply);
        assert_eq!(body["secureStage"], "bind_unknown", "{body}");
        assert_eq!(body["keyKept"], true, "{body}");
        assert_eq!(body["nameRemoved"], false, "{body}");
        assert!(names.contains(&"altair".to_string()), "{names:?}");
        let key_file = keys.join(".harness/claude_code/altair/identity.key");
        assert!(key_file.exists(), "the only key survived");
        let before = std::fs::read(&key_file).unwrap();

        bus.inject_key_registry_fault(false);
        *REGISTRY_FAULT_BUS.lock().unwrap() = None;
        let real = serve(mentischat::build_router(bus.clone())).await;
        let retry = register_via(real, &keys, "Altair").await;
        assert_eq!(retry["result"]["isError"], false, "{retry}");
        assert_eq!(std::fs::read(&key_file).unwrap(), before);
    }
}
