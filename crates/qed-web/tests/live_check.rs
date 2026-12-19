//! A course check and a native draft followed as server-sent events (ADR 0055, decision 4): an
//! event at once, then one for each change the database announces, well before the stream would
//! read again by itself, and the end with the verdict. A stranger gets the JSON's 404, and nothing
//! is stored. Streams are bounded per learner or account and per process, end when the site
//! stops, when the token that opened one is revoked, and when a draft waits for its owner.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{App, TOOLCHAIN, app_with, fresh_db};
use http_body_util::BodyExt;
use qed_core::db::native;
use qed_web::live::{Changes, PER_FOLLOWER, RECHECK_READS};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
    site_with(pool, Changes::default()).await.0
}

/// The site with `changes`, its limits, and the changes for the test to stop.
async fn site_with(pool: &sqlx::PgPool, changes: Changes) -> (App, Arc<Changes>) {
    let listening = pool.clone();
    let changes = Arc::new(changes);
    let held = Arc::clone(&changes);
    let app = app_with(pool, move |st| {
        st.changes = held;
        tokio::spawn(qed_web::live::listen(listening, Arc::clone(&st.changes)));
    })
    .await;
    (app, changes)
}

/// A draft of `account` pushed with a token of its own: the `Authorization` header, the token's
/// SHA-256 and the draft's id.
async fn draft(site: &App, pool: &sqlx::PgPool, account: &str) -> (String, String, Uuid) {
    let token = format!("qed_{}", Uuid::new_v4().simple().to_string().repeat(2));
    let sha = qed_core::sha256_hex(token.as_bytes());
    native::issue_token(pool, account, &sha).await.unwrap();
    let auth = format!("Bearer {token}");
    let proof = qed_source::Revision::new(
        TOOLCHAIN.into(),
        format!(
            "theorem followed_{} : True := trivial",
            Uuid::new_v4().simple()
        ),
        None,
    )
    .unwrap();
    let pushed = site
        .req(
            "POST",
            "/api/v1/native/projects/research/drafts",
            &[
                ("content-type", "application/json"),
                ("authorization", &auth),
            ],
            Some(&serde_json::to_string(&proof).unwrap()),
        )
        .await;
    assert_eq!(pushed.status, StatusCode::ACCEPTED, "{}", pushed.body);
    let id = serde_json::from_str::<Value>(&pushed.body).unwrap()["id"]
        .as_str()
        .unwrap_or("")
        .parse()
        .unwrap();
    (auth, sha, id)
}

/// A course check sent from a new browser: its guest cookie and the check's id.
async fn course_check(site: &App) -> (String, Uuid) {
    let sent = site
        .req(
            "POST",
            &format!("{COURSE}/checks"),
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://qedsquare.com"),
                ("accept", "application/json"),
            ],
            Some("task=1.1.1&proof=%20%20rfl"),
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
    let id = serde_json::from_str::<Value>(&sent.body).unwrap()["id"]
        .as_str()
        .unwrap_or("")
        .parse()
        .unwrap();
    (guest, id)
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

/// One learner or account holds at most `PER_FOLLOWER` streams; one more is refused with 429, and
/// a stream that ends gives its place back. A process holds at most its own number in all; one
/// more is refused with 503. Each refusal says when to try again, and the page polls meanwhile.
#[tokio::test]
async fn streams_are_bounded_per_follower_and_per_process() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the stream limit test");
        return Ok(());
    };
    let (site, _) = site_with(
        &db.pool,
        Changes::with_limits(PER_FOLLOWER + 2, PER_FOLLOWER),
    )
    .await;
    let (auth, _, id) = draft(&site, &db.pool, "alice").await;
    let url = format!("/api/v1/native/drafts/{id}/events");
    let mut open_streams = vec![];
    for _ in 0..PER_FOLLOWER {
        let (status, _, events) = open(&site, &url, &[("authorization", &auth)]).await;
        assert_eq!(status, StatusCode::OK);
        open_streams.push(events);
    }
    let refused = site
        .req("GET", &url, &[("authorization", &auth)], None)
        .await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.body
    );
    assert_eq!(refused.headers[header::RETRY_AFTER], "30");
    let body: Value = serde_json::from_str(&refused.body)?;
    assert_eq!(body["error"]["code"], "too_many_streams", "{body}");
    assert!(
        body["error"]["next"]
            .as_str()
            .is_some_and(|n| n.contains(&format!("/api/v1/native/drafts/{id}"))),
        "{body}"
    );
    // A client that goes gives its place back.
    drop(open_streams.pop());
    let (status, _, events) = open(&site, &url, &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::OK);
    open_streams.push(events);

    // A learner is bounded the same way, on its own.
    let (guest, check) = course_check(&site).await;
    let check_url = format!("{COURSE}/checks/{check}/events");
    let mut checks = vec![];
    for i in 0..PER_FOLLOWER {
        let (status, headers, events) = open(&site, &check_url, &[("cookie", &guest)]).await;
        if i < 2 {
            assert_eq!(status, StatusCode::OK);
            checks.push(events);
        } else {
            // The process holds PER_FOLLOWER + 2 streams in all: the rest are refused with 503.
            assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(headers[header::RETRY_AFTER], "30");
        }
    }
    drop(open_streams.drain(..2));
    for _ in 0..2 {
        let (status, _, events) = open(&site, &check_url, &[("cookie", &guest)]).await;
        assert_eq!(status, StatusCode::OK);
        checks.push(events);
    }
    let refused = site
        .req(
            "GET",
            &check_url,
            &[("cookie", &guest), ("accept", "application/json")],
            None,
        )
        .await;
    assert_eq!(
        refused.status,
        StatusCode::TOO_MANY_REQUESTS,
        "{}",
        refused.body
    );
    let body: Value = serde_json::from_str(&refused.body)?;
    assert_eq!(body["error"], "too_many_streams", "{body}");
    db.drop().await;
    Ok(())
}

/// A site that stops ends its streams at once and opens no more: a rollout does not wait 30
/// minutes for them, and their pages poll until they open a stream on a process that runs.
#[tokio::test]
async fn a_site_that_stops_ends_its_streams_at_once() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the stopping stream test");
        return Ok(());
    };
    let (site, changes) = site_with(&db.pool, Changes::default()).await;
    let (auth, _, id) = draft(&site, &db.pool, "alice").await;
    let url = format!("/api/v1/native/drafts/{id}/events");

    // As `main` serves it: the shutdown signal stops the streams, and the server returns.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (signal, signalled) = tokio::sync::oneshot::channel::<()>();
    let stopping = Arc::clone(&changes);
    let server = tokio::spawn(qed_web::send_timeout::serve(
        listener,
        qed_web::send_timeout::SEND_TIMEOUT,
        site.router.clone(),
        async move {
            let _ = signalled.await;
            stopping.stop();
        },
    ));
    let mut client = tokio::net::TcpStream::connect(addr).await?;
    client
        .write_all(
            format!("GET {url} HTTP/1.1\r\nhost: qedsquare.com\r\nauthorization: {auth}\r\n\r\n")
                .as_bytes(),
        )
        .await?;
    let mut received = String::new();
    let mut buf = [0u8; 4096];
    tokio::time::timeout(Duration::from_secs(10), async {
        while !received.contains("event: draft") {
            let n = client.read(&mut buf).await.unwrap();
            assert!(n > 0, "{received}");
            received.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    })
    .await
    .expect("the first event");
    assert!(received.starts_with("HTTP/1.1 200"), "{received}");
    let stopped = Instant::now();
    signal.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the server stops once its streams end")??;
    eprintln!(
        "stopping: the server returned {:?} after the signal",
        stopped.elapsed()
    );
    assert!(stopped.elapsed() < Duration::from_secs(2));
    // The client read the stream's end: the connection closed.
    let mut rest = vec![];
    tokio::time::timeout(Duration::from_secs(5), client.read_to_end(&mut rest))
        .await
        .expect("the connection closes")?;

    // And a process that is stopping opens no stream.
    let refused = site
        .req("GET", &url, &[("authorization", &auth)], None)
        .await;
    assert_eq!(
        refused.status,
        StatusCode::SERVICE_UNAVAILABLE,
        "{}",
        refused.body
    );
    db.drop().await;
    Ok(())
}

/// A stream asks every `RECHECK_READS` reads whether its token still holds: a revoked token's
/// stream ends. A draft that waits for its owner, new or parked, ends its stream too.
#[tokio::test]
async fn a_revoked_token_or_a_parked_draft_ends_the_stream() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for the revoked stream test");
        return Ok(());
    };
    let site = site(&db.pool).await;
    let (auth, sha, id) = draft(&site, &db.pool, "alice").await;
    let url = format!("/api/v1/native/drafts/{id}/events");
    let (status, _, mut events) = open(&site, &url, &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(events.next(Duration::from_secs(10)).await.is_some());
    sqlx::query("update native_tokens set revoked_at = now() where token_sha256 = $1")
        .bind(&sha)
        .execute(&db.pool)
        .await?;
    // Each change is announced and read; within RECHECK_READS reads the stream ends.
    let mut reads = 0;
    let ended = loop {
        reads += 1;
        if reads > RECHECK_READS + 1 {
            break false;
        }
        let state = if reads % 2 == 1 { "running" } else { "queued" };
        sqlx::query("update candidates set state = $2 where id = $1")
            .bind(id)
            .bind(state)
            .execute(&db.pool)
            .await?;
        if events.next(Duration::from_secs(10)).await.is_none() {
            break true;
        }
    };
    eprintln!("revoked token: the stream ended after {reads} reads");
    assert!(ended, "the stream of a revoked token went on");

    let (auth, _, _) = draft(&site, &db.pool, "alice").await;
    let (status, _, mut events) = open(&site, &url, &[("authorization", &auth)]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(events.next(Duration::from_secs(10)).await.is_some());
    let (_, name, parked) = after(
        &mut events,
        &db.pool,
        "update candidates set state = 'parked' where id = $1",
        id,
    )
    .await;
    assert_eq!(
        (name.as_str(), &parked["state"]),
        ("draft", &Value::from("parked"))
    );
    assert!(events.next(Duration::from_secs(10)).await.is_none());
    db.drop().await;
    Ok(())
}
