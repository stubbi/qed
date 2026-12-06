//! `/settings`: name, ways to sign in, sessions and access tokens, for an account that signed in
//! with an email code.
mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::{StatusCode, header};
use common::*;
use qed_web::identity::{Mailer, ServiceError};

#[derive(Default)]
struct FakeMail(Mutex<Vec<String>>);

#[async_trait]
impl Mailer for FakeMail {
    async fn send(&self, _: &str, _: &str, text: &str) -> Result<(), ServiceError> {
        self.0.lock().unwrap().push(text.into());
        Ok(())
    }
}

impl FakeMail {
    fn last_code(&self) -> String {
        let sent = self.0.lock().unwrap();
        sent.last()
            .expect("an email")
            .split_whitespace()
            .map(|w| w.trim_end_matches('.'))
            .find(|w| w.len() == 6 && w.bytes().all(|b| b.is_ascii_digit()))
            .expect("a code")
            .to_string()
    }
}

const SESSION: &str = "__Host-qed-workspace";

fn cookie(r: &Resp, name: &str) -> String {
    r.headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").to_string())
        .find(|c| c.starts_with(&format!("{name}=")) && c.len() > name.len() + 1)
        .unwrap_or_else(|| panic!("no {name} cookie"))
}

async fn post(a: &App, path: &str, body: &str, cookies: &str) -> Resp {
    a.req(
        "POST",
        path,
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("origin", "https://qedsquare.com"),
            ("cookie", cookies),
        ],
        Some(body),
    )
    .await
}

async fn get(a: &App, path: &str, cookies: &str) -> Resp {
    a.req(
        "GET",
        path,
        &[("accept", "text/html"), ("cookie", cookies)],
        None,
    )
    .await
}

fn location(r: &Resp) -> &str {
    r.headers[header::LOCATION].to_str().unwrap()
}

/// Sign in with a code sent to `email`, carrying `cookies`; returns the reply.
async fn code_sign_in(a: &App, mail: &FakeMail, email: &str, cookies: &str) -> Resp {
    let sent = post(a, "/auth/email", &format!("email={email}"), cookies).await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    post(
        a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &format!("{cookies}; {code_cookie}"),
    )
    .await
}

#[tokio::test]
async fn settings_change_name_sign_in_methods_sessions_and_tokens() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let mail = Arc::new(FakeMail::default());
    let m = mail.clone();
    let a = app_with(&db.pool, move |st| st.mailer = Some(m as Arc<dyn Mailer>)).await;

    let out = get(&a, "/settings", "").await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&out), "/auth?next=settings");

    // A new account, by email.
    let ok = code_sign_in(&a, &mail, "grace%40example.org", "").await;
    let pending = cookie(&ok, "__Host-qed-pending");
    let made = post(&a, "/auth/new", "handle=grace&name=Grace", &pending).await;
    let me = cookie(&made, SESSION);

    // Signed in, the sign-in page leads to a new proof and to settings, and every page's header
    // has the New proof link for the script to show.
    let signed = get(&a, "/auth", &me).await;
    assert!(signed.body.contains("href=\"/workspace\">New proof</a>"));
    assert!(signed.body.contains("href=\"/settings\">Settings</a>"));
    assert!(signed.body.contains("data-new-proof hidden>New proof</a>"));
    assert!(
        get(&a, "/connect", "")
            .await
            .body
            .contains("href=\"/settings#st-tokens\"")
    );

    let page = get(&a, "/settings", &me).await;
    assert_eq!(page.status, StatusCode::OK);
    assert_eq!(page.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(page.body.contains("grace@example.org"));
    assert!(page.body.contains("This is your only way to sign in."));
    assert!(page.body.contains("This browser"));
    assert!(!page.body.contains("Sign out of other sessions"));
    assert!(
        page.body.contains("action=\"/settings/tokens\""),
        "a fresh sign-in may create tokens"
    );

    // The name.
    let named = post(&a, "/settings/name", "name=Grace+Hopper", &me).await;
    assert_eq!(location(&named), "/settings?done=name");
    assert!(get(&a, "/@grace", "").await.body.contains("Grace Hopper"));
    // Forms from elsewhere change nothing.
    let foreign = a
        .req(
            "POST",
            "/settings/name",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://evil.example"),
                ("cookie", &me),
            ],
            Some("name=Mallory"),
        )
        .await;
    assert_eq!(foreign.status, StatusCode::SEE_OTHER);
    assert!(!get(&a, "/@grace", "").await.body.contains("Mallory"));

    // An access token, shown once, then revoked.
    let made = post(&a, "/settings/tokens", "label=laptop", &me).await;
    assert_eq!(made.status, StatusCode::OK);
    let secret = made
        .body
        .split("<code class=\"st-secret\">")
        .nth(1)
        .and_then(|s| s.split('<').next())
        .expect("the token")
        .to_string();
    assert!(secret.starts_with("qed_") && secret.len() == 68);
    let id: uuid::Uuid = sqlx::query_scalar(
        "select id from native_tokens where token_sha256 = $1 and label = 'laptop' and not browser_only",
    )
    .bind(qed_core::sha256_hex(secret.as_bytes()))
    .fetch_one(&db.pool)
    .await
    .expect("the stored hash");
    assert!(!get(&a, "/settings", &me).await.body.contains(&secret));
    let revoked = post(&a, &format!("/settings/tokens/{id}/revoke"), "", &me).await;
    assert_eq!(location(&revoked), "/settings?done=revoked");
    assert!(
        get(&a, "/settings", &me)
            .await
            .body
            .contains("No active tokens.")
    );

    // Ten minutes after the sign-in, a token needs a new one.
    sqlx::query("update native_sessions set created_at = now() - interval '11 minutes'")
        .execute(&db.pool)
        .await
        .unwrap();
    let page = get(&a, "/settings", &me).await;
    assert!(page.body.contains("href=\"/auth?next=settings\""));
    let late = post(&a, "/settings/tokens", "label=agent", &me).await;
    assert_eq!(late.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        late.body
            .contains("Sign in again to create an access token")
    );
    // Signing in again returns to settings with a fresh session.
    let again = get(&a, "/auth?next=settings", &me).await;
    assert!(again.body.contains("Sign in again"));
    let next = cookie(&again, "__Host-qed-next");
    let back = code_sign_in(&a, &mail, "grace%40example.org", &format!("{me}; {next}")).await;
    assert!(back.body.contains("url=/settings"), "{}", back.body);
    let me = cookie(&back, SESSION);
    assert!(
        get(&a, "/settings", &me)
            .await
            .body
            .contains("action=\"/settings/tokens\"")
    );

    // A second browser, then signing it out from the first.
    let other = cookie(
        &code_sign_in(&a, &mail, "grace%40example.org", "").await,
        SESSION,
    );
    let page = get(&a, "/settings", &me).await;
    assert!(page.body.contains("Another browser"));
    let ended = post(&a, "/settings/sessions/end", "", &me).await;
    assert_eq!(location(&ended), "/settings?done=sessions");
    assert_eq!(
        get(&a, "/auth/me", &other).await.status,
        StatusCode::NO_CONTENT
    );
    assert_eq!(get(&a, "/auth/me", &me).await.status, StatusCode::OK);

    // Passkeys: removable while another way remains, never the last one.
    let grace: uuid::Uuid =
        sqlx::query_scalar("select id from identities where handle = 'qed:grace'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    for key in [&[1u8, 2, 3][..], &[4u8, 5, 6][..]] {
        sqlx::query(
            "insert into passkeys (credential_id, identity_id, alg, public_key) values ($1, $2, -8, $3)",
        )
        .bind(key)
        .bind(grace)
        .bind(vec![7u8; 32])
        .execute(&db.pool)
        .await
        .unwrap();
    }
    assert_eq!(
        get(&a, "/settings", &me)
            .await
            .body
            .matches(">Remove</button>")
            .count(),
        2
    );
    let removed = post(&a, "/settings/passkeys/remove", "id=AQID", &me).await;
    assert_eq!(location(&removed), "/settings?done=passkey");
    sqlx::query("delete from account_emails where identity_id = $1")
        .bind(grace)
        .execute(&db.pool)
        .await
        .unwrap();
    let page = get(&a, "/settings", &me).await;
    assert!(!page.body.contains(">Remove</button>"));
    let last = post(&a, "/settings/passkeys/remove", "id=BAUG", &me).await;
    assert_eq!(last.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(last.body.contains("only way to sign in"));
    let left: i64 = sqlx::query_scalar("select count(*) from passkeys where identity_id = $1")
        .bind(grace)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(left, 1);
    db.drop().await;
}
