//! The commands on /log check a head the worker signed, run verbatim with curl, jq and OpenSSL
//! against a running server. Needs `DATABASE_URL`; skipped without curl, jq or openssl.

mod common;

use common::*;

fn have(tool: &str) -> bool {
    std::process::Command::new("sh")
        .args(["-c", &format!("command -v {tool}")])
        .output()
        .is_ok_and(|o| o.status.success())
}

/// The text of HTML that escapes only `"`, `'`, `<`, `>` and `&`, as askama does.
fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&#60;", "<")
        .replace("&gt;", ">")
        .replace("&#62;", ">")
        .replace("&amp;", "&")
        .replace("&#38;", "&")
}

// The server runs on other threads while the commands block this one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_published_commands_check_a_head_the_worker_signed() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    if !["curl", "jq", "openssl"].iter().all(|t| have(t)) {
        eprintln!("curl, jq or openssl missing: skipped");
        return;
    }
    let pool = db.pool.clone();
    seed(&pool).await;
    // A head signed as the worker signs it (base64), by a key that is not the first one known,
    // so that a check that reads the first key of /log/key.pem fails.
    let signer = qed_core::log::LogSigner::generate();
    let entry = qed_core::db::log::latest_entry(&pool)
        .await
        .unwrap()
        .expect("the seed has log entries");
    sqlx::query("delete from log_head_anchors")
        .execute(&pool)
        .await
        .ok();
    sqlx::query("delete from log_heads")
        .execute(&pool)
        .await
        .unwrap();
    let head = signer.sign_head(entry.seq, &entry.entry_sha256);
    assert!(qed_core::db::log::insert_head(&pool, &head).await.unwrap());
    let key = signer.verifying_key().to_bytes();
    let key_id = signer.key_id();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let o2 = origin.clone();
    let app = app_seeded(&pool, move |st| {
        st.cfg.origin = o2;
        st.cfg.log_keys.insert(0, ("dev-other".into(), [7u8; 32]));
        st.cfg.log_keys.push((key_id, key));
    })
    .await;
    tokio::spawn(async move {
        axum::serve(listener, app.router).await.ok();
    });
    let page = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("{origin}/log"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    let start = page
        .find("# 1. The newest signed head")
        .expect("the commands are on /log");
    let block = &page[start..];
    let block = unescape(&block[..block.find("# 3.").expect("step 3")]);
    let dir = std::env::temp_dir().join(format!("qed-log-check-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = std::process::Command::new("bash")
        .args(["-euo", "pipefail", "-c", &block])
        .current_dir(&dir)
        .env("NO_PROXY", "127.0.0.1")
        .env("no_proxy", "127.0.0.1")
        .output()
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::remove_dir_all(&dir).ok();
    assert!(
        out.status.success() && said.contains("Signature Verified Successfully"),
        "{block}\n{said}"
    );
    db.drop().await;
}
