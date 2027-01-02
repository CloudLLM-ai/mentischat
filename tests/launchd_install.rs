//! `launchd/install.sh`: it stages the plist, lints it, has the binary the
//! service runs check the settings, and only then touches launchd; it keeps the
//! installed gateway settings on a re-run and puts the previous plist back when
//! launchd refuses the new one. `launchctl`, `plutil` and `PlistBuddy` are
//! stand-ins on the path that log what they are asked; the settings check is
//! the real binary.
#![cfg(all(unix, feature = "e2e"))]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_mentischat");
const AUD: &str = "SECRET-AUD-TAG-0123";

const GATEWAY: [(&str, &str); 3] = [
    ("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:9482"),
    ("MENTISCHAT_ACCESS_TEAM", "aseryx"),
    ("MENTISCHAT_ACCESS_AUD", AUD),
];

struct Sandbox {
    dir: tempfile::TempDir,
}

impl Sandbox {
    fn new() -> Self {
        let sandbox = Self {
            dir: tempfile::tempdir().expect("tempdir"),
        };
        fs::create_dir_all(sandbox.fakes()).unwrap();
        fs::create_dir_all(sandbox.state()).unwrap();
        // launchctl: log the call; `print` succeeds while "loaded" exists,
        // `bootstrap` fails once when "fail-bootstrap-once" exists.
        sandbox.fake(
            "launchctl",
            r#"echo "$@" >> "$FAKE_DIR/launchctl.log"
case "$1" in
  print) [ -f "$FAKE_DIR/loaded" ] ;;
  bootout) rm -f "$FAKE_DIR/loaded" ;;
  bootstrap)
    if [ -f "$FAKE_DIR/fail-bootstrap-once" ]; then rm "$FAKE_DIR/fail-bootstrap-once"; exit 5; fi
    touch "$FAKE_DIR/loaded" ;;
esac"#,
        );
        // plutil -lint fails while "lint-fails" exists.
        sandbox.fake(
            "plutil",
            r#"[ "$1" = -lint ] && [ ! -f "$FAKE_DIR/lint-fails" ]"#,
        );
        // PlistBuddy -c "Print :EnvironmentVariables:NAME" FILE: the string
        // after <key>NAME</key>.
        sandbox.fake(
            "PlistBuddy",
            r#"name="${2#Print :EnvironmentVariables:}"
awk -v k="<key>$name</key>" '
  seen { sub(/.*<string>/, ""); sub(/<\/string>.*/, ""); print; found = 1; exit }
  index($0, k) { seen = 1 }
  END { exit !found }' "$3""#,
        );
        sandbox
    }

    fn fakes(&self) -> PathBuf {
        self.dir.path().join("fakes")
    }

    /// Where the stand-ins keep their flags and logs.
    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn plist(&self) -> PathBuf {
        self.home()
            .join("Library/LaunchAgents/com.mentischat.plist")
    }

    fn fake(&self, name: &str, body: &str) {
        let path = self.fakes().join(name);
        fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn flag(&self, name: &str) {
        fs::write(self.state().join(name), "").unwrap();
    }

    /// The calls `launchctl` has been asked, one per line.
    fn launchctl(&self) -> String {
        fs::read_to_string(self.state().join("launchctl.log")).unwrap_or_default()
    }

    fn installed(&self) -> String {
        fs::read_to_string(self.plist()).expect("an installed plist")
    }

    /// Run the installer with `vars` and nothing else of the caller's
    /// environment, using `binary` as the mentischat the service runs.
    fn install_with(&self, binary: &str, args: &[&str], vars: &[(&str, &str)]) -> Output {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut cmd = Command::new("bash");
        cmd.arg(repo.join("launchd/install.sh"))
            .args(args)
            .env_clear()
            .env("PATH", format!("{}:/usr/bin:/bin", self.fakes().display()))
            .env("HOME", self.home())
            .env("PLIST_BUDDY", self.fakes().join("PlistBuddy"))
            .env("MENTISCHAT_BIN", binary)
            .env("FAKE_DIR", self.state());
        for (name, value) in vars {
            cmd.env(name, value);
        }
        cmd.output().expect("bash runs")
    }

    fn install(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        self.install_with(BIN, args, vars)
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The value after `<key>name</key>` in a plist.
fn plist_value(plist: &str, name: &str) -> Option<String> {
    let rest = plist.split(&format!("<key>{name}</key>")).nth(1)?;
    let value = rest.split("<string>").nth(1)?.split("</string>").next()?;
    Some(value.to_string())
}

#[test]
fn a_plain_install_has_no_gateway_and_the_exit_timeout() {
    let s = Sandbox::new();
    let out = s.install(&[], &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("gateway: off"), "{}", text(&out));
    let plist = s.installed();
    assert!(!plist.contains("EnvironmentVariables"), "{plist}");
    assert!(plist.contains("<key>ExitTimeOut</key>"), "{plist}");
    assert!(plist.contains("<integer>30</integer>"), "{plist}");
    assert!(plist.contains("/launchd/run.sh</string>"), "{plist}");
    assert_eq!(s.launchctl().lines().count(), 2, "{}", s.launchctl());
    assert!(s.launchctl().contains("bootstrap"), "{}", s.launchctl());
    // Nothing is left beside the plist, and there was nothing to back up.
    let names: Vec<_> = fs::read_dir(s.plist().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["com.mentischat.plist"]);
}

#[test]
fn gateway_settings_go_into_the_plist_and_are_never_printed() {
    let s = Sandbox::new();
    let out = s.install(&[], &GATEWAY);
    assert!(out.status.success(), "{}", text(&out));
    let plist = s.installed();
    for (name, value) in GATEWAY {
        assert_eq!(plist_value(&plist, name).as_deref(), Some(value), "{plist}");
    }
    assert!(!text(&out).contains(AUD), "{}", text(&out));
    assert!(
        text(&out).contains("gateway: 127.0.0.1:9482"),
        "{}",
        text(&out)
    );

    // Values that are XML are escaped.
    let s = Sandbox::new();
    let mut vars = GATEWAY.to_vec();
    vars[2] = ("MENTISCHAT_ACCESS_AUD", "a&b<c>");
    let out = s.install(&[], &vars);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        plist_value(&s.installed(), "MENTISCHAT_ACCESS_AUD").as_deref(),
        Some("a&amp;b&lt;c&gt;")
    );
}

#[test]
fn a_reinstall_keeps_the_gateway_settings_until_no_gateway_removes_them() {
    let s = Sandbox::new();
    assert!(s.install(&[], &GATEWAY).status.success());
    let first = s.installed();

    let out = s.install(&[], &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.installed(), first, "the settings were carried over");
    assert!(text(&out).contains("the installed plist"), "{}", text(&out));
    assert_eq!(
        fs::read_to_string(format!("{}.last-good", s.plist().display())).unwrap(),
        first,
        "the plist it replaced is kept"
    );

    let out = s.install(&["--no-gateway"], &[]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!s.installed().contains("EnvironmentVariables"));
    assert!(text(&out).contains("gateway: off"), "{}", text(&out));
    // The plist that held the gateway is the last good one.
    assert_eq!(
        fs::read_to_string(format!("{}.last-good", s.plist().display())).unwrap(),
        first
    );

    // Settings in the environment replace what is installed, and cannot be
    // combined with --no-gateway.
    let out = s.install(&["--no-gateway"], &GATEWAY);
    assert!(!out.status.success());
    assert!(text(&out).contains("contradict"), "{}", text(&out));
}

#[test]
fn settings_the_daemon_would_refuse_change_nothing() {
    let s = Sandbox::new();
    assert!(s.install(&[], &GATEWAY).status.success());
    let before = s.installed();
    let calls = s.launchctl();

    let mut broken = GATEWAY.to_vec();
    broken[0] = ("MENTISCHAT_GATEWAY_ADDR", "0.0.0.0:9482");
    let out = s.install(&[], &broken);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("loopback"), "{}", text(&out));
    assert!(text(&out).contains("Nothing was changed"), "{}", text(&out));
    assert!(!text(&out).contains(AUD), "{}", text(&out));
    assert_eq!(s.installed(), before);
    assert_eq!(s.launchctl(), calls, "launchd was not touched");
    let names: Vec<_> = fs::read_dir(s.plist().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["com.mentischat.plist"], "no backup, no staged file");
}

#[test]
fn a_binary_without_check_config_is_refused_not_skipped() {
    let s = Sandbox::new();
    let old = s.dir.path().join("old-mentischat");
    fs::write(
        &old,
        "#!/bin/sh\necho \"mentischat: unexpected argument '$1'\" >&2\nexit 2\n",
    )
    .unwrap();
    fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
    let out = s.install_with(old.to_str().unwrap(), &[], &GATEWAY);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("has no check-config"), "{}", text(&out));
    assert!(!s.plist().exists());
    assert_eq!(s.launchctl(), "");
}

#[test]
fn no_binary_at_all_is_refused() {
    let s = Sandbox::new();
    // A copy of the scripts with no build tree beside them and nothing under
    // the sandbox's home.
    let copy = s.dir.path().join("repo/launchd");
    fs::create_dir_all(&copy).unwrap();
    let launchd = Path::new(env!("CARGO_MANIFEST_DIR")).join("launchd");
    for file in ["install.sh", "binary.sh", "com.mentischat.plist"] {
        fs::copy(launchd.join(file), copy.join(file)).unwrap();
    }
    let mut cmd = Command::new("bash");
    let out = cmd
        .arg(copy.join("install.sh"))
        .env_clear()
        .env("PATH", format!("{}:/usr/bin:/bin", s.fakes().display()))
        .env("HOME", s.home())
        .env("PLIST_BUDDY", s.fakes().join("PlistBuddy"))
        .env("FAKE_DIR", s.state())
        .output()
        .expect("bash runs");
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("no mentischat binary"),
        "{}",
        text(&out)
    );
    assert!(!s.plist().exists());
    assert_eq!(s.launchctl(), "");
}

#[test]
fn a_plist_that_does_not_lint_changes_nothing() {
    let s = Sandbox::new();
    assert!(s.install(&[], &[]).status.success());
    let before = s.installed();
    let calls = s.launchctl();
    s.flag("lint-fails");
    let out = s.install(&[], &GATEWAY);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(text(&out).contains("not valid"), "{}", text(&out));
    assert_eq!(s.installed(), before);
    assert_eq!(s.launchctl(), calls);
    let leftovers = fs::read_dir(s.plist().parent().unwrap()).unwrap().count();
    assert_eq!(leftovers, 1, "no staged file is left behind");
}

#[test]
fn a_plist_launchd_will_not_load_is_replaced_by_the_previous_one() {
    let s = Sandbox::new();
    assert!(s.install(&[], &GATEWAY).status.success());
    let before = s.installed();
    s.flag("fail-bootstrap-once");
    let mut next = GATEWAY.to_vec();
    next[0] = ("MENTISCHAT_GATEWAY_ADDR", "127.0.0.1:9490");
    let out = s.install(&[], &next);
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(
        text(&out).contains("previous one is back"),
        "{}",
        text(&out)
    );
    assert_eq!(
        s.installed(),
        before,
        "the previous plist is installed again"
    );
    let bootstraps = s
        .launchctl()
        .lines()
        .filter(|l| l.starts_with("bootstrap"))
        .count();
    assert_eq!(
        bootstraps, 3,
        "the first install, the refused one and the retry"
    );
}

/// launchd gives a service no Cargo on its PATH, and an update runs `cargo`.
#[test]
fn the_service_starts_the_daemon_with_cargo_on_its_path() {
    let home = tempfile::tempdir().unwrap();
    let daemon = home.path().join("daemon");
    std::fs::write(&daemon, "#!/bin/sh\necho \"$PATH\"\n").unwrap();
    std::fs::set_permissions(&daemon, std::fs::Permissions::from_mode(0o700)).unwrap();
    let status = Command::new("/bin/bash")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/launchd/run.sh"))
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .env("MENTISCHAT_BIN", &daemon)
        .status()
        .unwrap();
    assert!(status.success());
    let log = home.path().join("Library/Logs/mentischat.stdout.log");
    let said = std::fs::read_to_string(log).unwrap();
    let cargo = format!("/usr/bin:/bin:{}/.cargo/bin", home.path().display());
    assert!(said.lines().any(|line| line == cargo), "{said}");
}
