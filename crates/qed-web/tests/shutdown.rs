//! Kubernetes sends SIGTERM before its grace period, and terminals send SIGINT.
#![cfg(unix)]

mod common;

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

#[tokio::test]
async fn the_site_exits_cleanly_on_sigterm_and_sigint() {
    let Some(db) = common::fresh_db().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    qed_core::db::migrate(&db.pool).await.unwrap();
    let mut url = url::Url::parse(&db.admin).unwrap();
    url.set_path(&format!("/{}", db.name));
    // As the site's access role, as in production.
    url.query_pairs_mut()
        .append_pair("options", "-c role=qed_web_access");

    for (number, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGINT, "SIGINT")] {
        let mut child = Command::new(env!("CARGO_BIN_EXE_qed-web"))
            .env_clear()
            .env("DATABASE_URL", url.as_str())
            .env("QED_HTTP", "127.0.0.1:0")
            .env("RUST_LOG", "info")
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let mut log = Vec::new();
        let started = timeout(Duration::from_secs(10), async {
            while let Some(line) = lines.next_line().await.unwrap() {
                log.push(line);
                if log.last().unwrap().contains("qed-web listening") {
                    return true;
                }
            }
            false
        })
        .await;
        assert_eq!(started.ok(), Some(true), "site did not start: {log:#?}");

        let pid = child.id().unwrap() as libc::pid_t;
        // SAFETY: the child is ours and has not been reaped.
        assert_eq!(unsafe { libc::kill(pid, number) }, 0);
        let status = timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("site did not exit in time")
            .unwrap();
        assert!(status.success(), "{name} ended the site with {status}");
    }
    db.drop().await;
}
