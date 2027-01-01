//! `MENTISCHAT_REMOTE_BACKUP_ADMIN=1` lifts the local-only rule for backups.
//! Alone in this file because it sets a process-wide variable.
#[path = "common/backup_dash.rs"]
mod backup_dash;
use backup_dash::{call, dash};
use serde_json::json;

#[tokio::test]
async fn the_opt_in_lets_a_remote_session_make_fetch_and_delete_key_archives() {
    std::env::set_var("MENTISCHAT_REMOTE_BACKUP_ADMIN", "1");
    let d = dash().await;
    let (status, made) = call(
        &d.remote,
        &d.remote_cookie,
        "POST",
        "/backups",
        json!({"include_keys":true,"passphrase":"correct horse battery"}),
    )
    .await;
    assert_eq!(status, 200, "{made}");
    let name = made["name"].as_str().unwrap();
    let (status, _) = call(
        &d.remote,
        &d.remote_cookie,
        "GET",
        &format!("/backups/{name}"),
        json!(null),
    )
    .await;
    assert_eq!(status, 200);
    let (status, _) = call(
        &d.remote,
        &d.remote_cookie,
        "DELETE",
        &format!("/backups/{name}"),
        json!(null),
    )
    .await;
    assert_eq!(status, 200);
}
