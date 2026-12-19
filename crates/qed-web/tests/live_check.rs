//! A course check and a native draft followed as server-sent events (ADR 0055, decision 4): an
//! event at once, then one for each change the database announces, well before the stream would
//! read again by itself, and the end with the verdict. A stranger gets the JSON's 404, and nothing
//! is stored.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{App, TOOLCHAIN, app_with, fresh_db};
use http_body_util::BodyExt;
use qed_core::db::native;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

const COURSE: &str = "/learn/lean-4-from-scratch";

/// Server-sent events from a response body, one at a time.
struct Events {
    body: Body,
    buf: String,
}

impl Events {
    /// The next event within `within`, as its name and its data; `None` when the stream ended.
    async fn next(&mut self, within: Duration) -> Option<(String, Value)> {
        let deadline = Instant::now() + within;
        loop {
            if let Some(i) = self.buf.find("\n\n") {
                let block: String = self.buf[..i].to_string();
                self.buf.drain(..i + 2);
                let mut name = String::from("message");
                let mut data = String::new();
                for line in block.lines() {
                    if let Some(n) = line.strip_prefix("event:") {
                        name = n.trim().to_string();
                    } else if let Some(d) = line.strip_prefix("data:") {
                        data.push_str(d.trim());
                    }
                }
                if data.is_empty() {
                    continue;
                }
                return Some((name, serde_json::from_str(&data).expect("JSON data")));
            }
            let left = deadline
                .checked_duration_since(Instant::now())
                .expect("an event in time");
            let frame = tokio::time::timeout(left, self.body.frame())
                .await
                .expect("an event in time")?
                .expect("a frame");
            if let Ok(d) = frame.into_data() {
                self.buf.push_str(&String::from_utf8_lossy(&d));
            }
        }
    }
}

async fn open(site: &App, uri: &str, headers: &[(&str, &str)]) -> (StatusCode, HeaderMap, Events) {
    let mut b = Request::get(uri).header(header::HOST, "qedsquare.com");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = site
        .router
        .clone()
        .oneshot(b.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (status, headers) = (resp.status(), resp.headers().clone());
    (
        status,
        headers,
        Events {
            body: resp.into_body(),
            buf: String::new(),
        },
    )
}

/// The site with its one listener, as `main` starts it.
async fn site(pool: &sqlx::PgPool) -> App {
    let listening = pool.clone();
    app_with(pool, move |st| {
        tokio::spawn(qed_web::live::listen(listening, Arc::clone(&st.changes)));
    })
    .await
}

/// How long the next event takes after `change` commits.
async fn after(
    events: &mut Events,
    pool: &sqlx::PgPool,
    change: &str,
    id: Uuid,
) -> (Duration, String, Value) {
    let started = Instant::now();
    sqlx::query(change).bind(id).execute(pool).await.unwrap();
    let (name, data) = events
        .next(Duration::from_secs(10))
        .await
        .expect("the stream is open");
    (started.elapsed(), name, data)
}

#[tokio::test]
async fn a_draft_is_followed_as_it_changes_until_its_verdict() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the live draft test");
        return Ok(());
    };
    let site = site(&db.pool).await;
    let owner = format!("qed_{}", "a".repeat(64));
    let other = format!("qed_{}", "b".repeat(64));
    native::issue_token(&db.pool, "alice", &qed_core::sha256_hex(owner.as_bytes())).await?;
    native::issue_token(&db.pool, "bob", &qed_core::sha256_hex(other.as_bytes())).await?;
    let (owner, other) = (format!("Bearer {owner}"), format!("Bearer {other}"));
    let proof = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem followed : True := trivial".into(),
        None,
    )?;
    let pushed = site
        .req(
            "POST",
            "/api/v1/native/projects/research/drafts",
            &[
                ("content-type", "application/json"),
                ("authorization", &owner),
            ],
            Some(&serde_json::to_string(&proof)?),
        )
        .await;
    assert_eq!(pushed.status, StatusCode::ACCEPTED, "{}", pushed.body);
    let id: Uuid = serde_json::from_str::<Value>(&pushed.body)?["id"]
        .as_str()
        .unwrap_or("")
        .parse()?;
    let url = format!("/api/v1/native/drafts/{id}/events");

    let (status, _, _) = open(&site, &url, &[]).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = open(&site, &url, &[("authorization", &other)]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, headers, mut events) = open(&site, &url, &[("authorization", &owner)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/event-stream");
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    let (name, first) = events.next(Duration::from_secs(10)).await.unwrap();
    assert_eq!(name, "draft");
    assert_eq!(first["state"], "queued", "{first}");
    let status = site
        .req(
            "GET",
            &format!("/api/v1/native/drafts/{id}"),
            &[("authorization", &owner)],
            None,
        )
        .await;
    assert_eq!(serde_json::from_str::<Value>(&status.body)?, first);

    // A stream reads by itself every 2 s while queued; an announced change arrives well before.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (took, _, running) = after(
        &mut events,
        &db.pool,
        "update candidates set state = 'running' where id = $1",
        id,
    )
    .await;
    eprintln!("draft: running announced after {took:?}");
    assert_eq!(running["state"], "running", "{running}");
    assert!(took < Duration::from_secs(1), "{took:?}");
    let (took, _, failed) = after(
        &mut events,
        &db.pool,
        "update candidates set state = 'failed' where id = $1",
        id,
    )
    .await;
    eprintln!("draft: verdict announced after {took:?}");
    assert_eq!(failed["state"], "failed", "{failed}");
    assert!(events.next(Duration::from_secs(10)).await.is_none());
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn a_course_check_is_followed_as_it_changes() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the live check test");
        return Ok(());
    };
    let site = site(&db.pool).await;
    let body = "task=1.1.1&proof=%20%20rfl";
    let sent = site
        .req(
            "POST",
            &format!("{COURSE}/checks"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://qedsquare.com"),
                ("accept", "application/json"),
            ],
            Some(body),
        )
        .await;
    assert_eq!(sent.status, StatusCode::ACCEPTED, "{}", sent.body);
    let guest = sent
        .headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|v| v.starts_with("__Host-qed-learner="))
        .map(|v| v.split(';').next().unwrap_or("").to_string())
        .expect("a guest cookie");
    let id: Uuid = serde_json::from_str::<Value>(&sent.body)?["id"]
        .as_str()
        .unwrap_or("")
        .parse()?;
    let url = format!("{COURSE}/checks/{id}/events");

    let (status, _, _) = open(&site, &url, &[]).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, headers, mut events) = open(&site, &url, &[("cookie", &guest)]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "text/event-stream");
    assert_eq!(headers[header::CACHE_CONTROL], "private, no-store");
    let (name, first) = events.next(Duration::from_secs(10)).await.unwrap();
    assert_eq!(name, "check");
    assert_eq!(first["state"], "queued", "{first}");
    assert_eq!(first["ahead"], 0, "{first}");
    let json = site
        .req(
            "GET",
            &format!("{COURSE}/checks/{id}"),
            &[("cookie", &guest), ("accept", "application/json")],
            None,
        )
        .await;
    assert_eq!(serde_json::from_str::<Value>(&json.body)?, first);

    // The lane claims the check's job: the page hears it at once.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let candidate: Uuid =
        sqlx::query_scalar("select candidate_id from learner_checks where id = $1")
            .bind(id)
            .fetch_one(&db.pool)
            .await?;
    let (took, _, running) = after(
        &mut events,
        &db.pool,
        "update jobs set state = 'running', locked_by = 'w', locked_at = now()
         where idempotency_key = 'verify:' || $1 || ':native'",
        candidate,
    )
    .await;
    eprintln!("course check: claim announced after {took:?}");
    assert_eq!(running["state"], "running", "{running}");
    assert!(took < Duration::from_secs(1), "{took:?}");
    db.drop().await;
    Ok(())
}
