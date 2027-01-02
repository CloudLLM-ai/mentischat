//! A dashboard session that is not on the daemon's machine cannot take keys off
//! it or replace the store: key archives, their download, restore and delete are
//! local only. Data-only create, list and download stay available, and the
//! passphrase rule applies to every route.
#[path = "common/backup_dash.rs"]
mod backup_dash;
use backup_dash::{call, dash};
use serde_json::json;

const STRONG: &str = "correct horse battery";

#[tokio::test]
async fn remote_dashboard_sessions_cannot_make_or_fetch_key_archives_restore_or_delete() {
    let d = dash().await;
    // The local operator makes one key archive and one data archive.
    let (status, keys) = call(
        &d.local,
        &d.local_cookie,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":STRONG}),
    )
    .await;
    assert_eq!(status, 200, "{keys}");
    let key_name = keys["name"].as_str().unwrap().to_owned();
    let (status, data) = call(&d.local, &d.local_cookie, "POST", "/backups", json!({})).await;
    assert_eq!(status, 200);
    let data_name = data["name"].as_str().unwrap().to_owned();

    // A remote session: creating with keys is refused, with a message for the page.
    let (status, refused) = call(
        &d.remote,
        &d.remote_cookie,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":STRONG}),
    )
    .await;
    assert_eq!(
        (status, refused["error"].as_str()),
        (403, Some("local_only")),
        "{refused}"
    );
    assert!(refused["message"]
        .as_str()
        .unwrap()
        .contains("this machine"));
    // Downloading the key archive, restore (named) and delete are refused.
    let (status, body) = call(
        &d.remote,
        &d.remote_cookie,
        "GET",
        &format!("/backups/{key_name}"),
        json!(null),
    )
    .await;
    assert_eq!((status, body["error"].as_str()), (403, Some("local_only")));
    let (status, body) = call(
        &d.remote,
        &d.remote_cookie,
        "POST",
        "/backups/restore",
        json!({"name":data_name}),
    )
    .await;
    assert_eq!((status, body["error"].as_str()), (403, Some("local_only")));
    for name in [&key_name, &data_name] {
        let (status, body) = call(
            &d.remote,
            &d.remote_cookie,
            "DELETE",
            &format!("/backups/{name}"),
            json!(null),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (403, Some("local_only")),
            "{name}"
        );
    }
    // Data-only create, list and download remain available to it.
    let (status, _) = call(&d.remote, &d.remote_cookie, "POST", "/backups", json!({})).await;
    assert_eq!(status, 200);
    let (status, list) = call(&d.remote, &d.remote_cookie, "GET", "/backups", json!(null)).await;
    assert_eq!(status, 200);
    assert!(list["backups"].as_array().unwrap().len() >= 3);
    let (status, _) = call(
        &d.remote,
        &d.remote_cookie,
        "GET",
        &format!("/backups/{data_name}"),
        json!(null),
    )
    .await;
    assert_eq!(status, 200);
    // The local session can still delete both.
    for name in [&key_name, &data_name] {
        let (status, _) = call(
            &d.local,
            &d.local_cookie,
            "DELETE",
            &format!("/backups/{name}"),
            json!(null),
        )
        .await;
        assert_eq!(status, 200, "{name}");
    }
}

#[tokio::test]
async fn short_passphrases_are_refused_with_the_rule() {
    let d = dash().await;
    for pass in ["a", "elevenchars"] {
        let (status, body) = call(
            &d.local,
            &d.local_cookie,
            "POST",
            "/backups",
            json!({"include_keys":true,"passphrase":pass}),
        )
        .await;
        assert_eq!(
            (status, body["error"].as_str()),
            (400, Some("passphrase_too_short")),
            "{pass}"
        );
        assert!(body["message"].as_str().unwrap().contains("12"));
    }
    let (status, _) = call(
        &d.local,
        &d.local_cookie,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":"twelve chars"}),
    )
    .await;
    assert_eq!(status, 200, "exactly 12 is accepted");
}

#[tokio::test]
async fn new_archives_get_dated_names_and_old_names_still_work() {
    let d = dash().await;
    let (status, made) = call(&d.local, &d.local_cookie, "POST", "/backups", json!({})).await;
    assert_eq!(status, 200);
    let name = made["name"].as_str().unwrap().to_owned();
    // mentischat-YYYY-MM-DD-HH-MM-SS-<6 hex>.mentischat
    let stem = name
        .strip_prefix("mentischat-")
        .and_then(|n| n.strip_suffix(".mentischat"))
        .unwrap();
    let parts: Vec<&str> = stem.split('-').collect();
    assert_eq!(parts.len(), 7, "{name}");
    assert_eq!(
        parts.iter().map(|p| p.len()).collect::<Vec<_>>(),
        [4, 2, 2, 2, 2, 2, 6],
        "{name}"
    );
    assert!(parts
        .iter()
        .all(|p| p.bytes().all(|b| b.is_ascii_hexdigit())));
    // An archive from an older daemon (long numeric name) is still listed and served.
    let folder = d._root.path().join("data/backups");
    let old = "mentischat-1798761600000000000-0123456789abcdef0123456789abcdef.mentischat";
    std::fs::copy(folder.join(&name), folder.join(old)).unwrap();
    let mut side: serde_json::Value = serde_json::from_slice(
        &std::fs::read(folder.join(name.replace(".mentischat", ".json"))).unwrap(),
    )
    .unwrap();
    side["name"] = json!(old);
    std::fs::write(
        folder.join(old.replace(".mentischat", ".json")),
        side.to_string(),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    for f in [old.to_owned(), old.replace(".mentischat", ".json")] {
        std::fs::set_permissions(folder.join(f), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let (status, list) = call(&d.local, &d.local_cookie, "GET", "/backups", json!(null)).await;
    assert_eq!(status, 200);
    let names: Vec<&str> = list["backups"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"].as_str().unwrap())
        .collect();
    assert!(
        names.contains(&old) && names.contains(&name.as_str()),
        "{names:?}"
    );
    let (status, _) = call(
        &d.local,
        &d.local_cookie,
        "GET",
        &format!("/backups/{old}"),
        json!(null),
    )
    .await;
    assert_eq!(status, 200);
}

/// The notice of a restore that did not install is dismissed like any other
/// change to the backups: from a dashboard on the daemon's own machine.
#[tokio::test]
async fn a_failed_restore_notice_is_dismissed_only_from_this_machine() {
    let d = dash().await;
    let recorded = json!({"time":"2027-01-01T00:00:00Z","cause":"no space left"});
    let file = d._root.path().join("data/restore-failed.json");
    mentischat::private::write_private_file(&file, recorded.to_string().as_bytes()).unwrap();
    let list = || call(&d.remote, &d.remote_cookie, "GET", "/backups", json!(null));
    assert_eq!(list().await.1["failed_restore"], recorded);
    let dismiss = "/backups/failed-restore";
    let (status, body) = call(&d.remote, &d.remote_cookie, "DELETE", dismiss, json!(null)).await;
    assert_eq!((status, body["error"].as_str()), (403, Some("local_only")));
    assert_eq!(list().await.1["failed_restore"], recorded);
    let (status, _) = call(&d.local, &d.local_cookie, "DELETE", dismiss, json!(null)).await;
    assert_eq!(status, 200);
    assert_eq!(list().await.1["failed_restore"], json!(null));
}
