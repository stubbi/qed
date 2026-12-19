//! Sign-in with GitHub and with an email code, against fakes of GitHub and the mail service.
mod common;

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::http::{StatusCode, header};
use common::*;
use qed_web::identity::{GitHub, GitHubUser, Mailer, ServiceError};

struct FakeGitHub {
    user: GitHubUser,
    owner_id: Option<u64>,
}

/// Logins the fake GitHub has besides the signed-in user's.
const GITHUB_LOGINS: [&str; 2] = ["ada", "leanprover-community"];

#[async_trait]
impl GitHub for FakeGitHub {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        format!("https://github.example/authorize?state={state}&redirect_uri={redirect_uri}")
    }
    async fn exchange(&self, code: &str, _: &str) -> Result<String, ServiceError> {
        if code == "good" {
            Ok("token".into())
        } else {
            Err(ServiceError::Rejected("bad code".into()))
        }
    }
    async fn user(&self, _: &str) -> Result<GitHubUser, ServiceError> {
        Ok(self.user.clone())
    }
    async fn account_id(&self, login: &str) -> Result<Option<u64>, ServiceError> {
        Ok(if login.eq_ignore_ascii_case(&self.user.login) {
            Some(self.user.id)
        } else {
            GITHUB_LOGINS
                .iter()
                .any(|l| l.eq_ignore_ascii_case(login))
                .then_some(9)
        })
    }
    async fn repo_owner_id(&self, _: &str, _: &str, _: &str) -> Result<Option<u64>, ServiceError> {
        Ok(self.owner_id)
    }
    async fn avatar(&self, github_id: &str) -> Result<Vec<u8>, ServiceError> {
        assert_eq!(github_id, self.user.id.to_string());
        Ok(std::fs::read(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/avatars/square.png"
        ))
        .expect("fixture"))
    }
}

#[derive(Default)]
struct FakeMail(Mutex<Vec<(String, String)>>);

#[async_trait]
impl Mailer for FakeMail {
    async fn send(&self, to: &str, _: &str, text: &str) -> Result<(), ServiceError> {
        self.0.lock().unwrap().push((to.into(), text.into()));
        Ok(())
    }
}

impl FakeMail {
    fn last_code(&self) -> String {
        let sent = self.0.lock().unwrap();
        let text = &sent.last().expect("an email").1;
        text.split_whitespace()
            .find(|w| {
                w.trim_end_matches('.').len() == 6
                    && w.trim_end_matches('.').bytes().all(|b| b.is_ascii_digit())
            })
            .expect("a code")
            .trim_end_matches('.')
            .to_string()
    }
}

/// The cookies a response sets, as `name=value`.
fn set_cookies(r: &Resp) -> Vec<String> {
    r.headers
        .get_all(header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .map(|v| v.split(';').next().unwrap_or("").to_string())
        .collect()
}

fn cookie(r: &Resp, name: &str) -> String {
    set_cookies(r)
        .into_iter()
        .find(|c| c.starts_with(&format!("{name}=")) && c.len() > name.len() + 1)
        .unwrap_or_else(|| panic!("no {name} cookie in {:?}", set_cookies(r)))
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

const SESSION: &str = "__Host-qed-workspace";

#[tokio::test]
async fn github_sign_in_creates_an_account_and_claims_verified_repositories() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let gh = |id: u64, login: &str, owner_id: Option<u64>| {
        Arc::new(FakeGitHub {
            user: GitHubUser {
                id,
                login: login.into(),
                name: Some("Left To Solve".into()),
            },
            owner_id,
        }) as Arc<dyn GitHub>
    };
    let a = app_with(&db.pool, |st| {
        st.github = Some(gh(1001, "LeftToSolve2", Some(1001)))
    })
    .await;

    let start = get(&a, "/auth", "").await;
    assert_eq!(start.status, StatusCode::OK);
    assert!(start.body.contains("Continue with GitHub"));
    assert!(
        !start.body.contains("Email me a code"),
        "no mailer configured"
    );
    assert!(
        start
            .body
            .contains("<meta name=\"robots\" content=\"noindex")
    );
    assert_eq!(get(&a, "/auth/me", "").await.status, StatusCode::NO_CONTENT);

    // Forms from elsewhere are refused.
    let foreign = a
        .req(
            "POST",
            "/auth/github",
            &[("origin", "https://evil.example")],
            Some(""),
        )
        .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);

    // The page starts GitHub sign-in with a link: `form-action 'self'` would stop a form whose
    // answer redirects to github.com.
    assert!(start.body.contains("href=\"/auth/github\""));
    assert!(!start.body.contains("action=\"/auth/github\""));
    let go = get(&a, "/auth/github", "").await;
    assert_eq!(go.status, StatusCode::SEE_OTHER);
    let to = go.headers[header::LOCATION].to_str().unwrap().to_string();
    assert!(to.starts_with("https://github.example/authorize?state="));
    let oauth = cookie(&go, "__Host-qed-oauth");
    let state = oauth.split('=').nth(1).unwrap().to_string();

    // A sign-in that outlived its cookie says so.
    let late = get(&a, "/auth/github/callback?code=good&state=late", "").await;
    assert_eq!(late.status, StatusCode::BAD_REQUEST);
    assert!(late.body.contains("more than ten minutes ago"));

    // A state from another browser is refused.
    let forged = get(&a, "/auth/github/callback?code=good&state=other", &oauth).await;
    assert_eq!(forged.status, StatusCode::BAD_REQUEST);

    let back = get(
        &a,
        &format!("/auth/github/callback?code=good&state={state}"),
        &oauth,
    )
    .await;
    assert_eq!(back.status, StatusCode::OK);
    assert!(back.body.contains("url=/auth/new"));
    let pending = cookie(&back, "__Host-qed-pending");

    let new = get(&a, "/auth/new", &pending).await;
    assert!(
        new.body.contains("value=\"lefttosolve2\""),
        "the login is suggested"
    );
    assert!(new.body.contains("value=\"Left To Solve\""));

    let made = post(
        &a,
        "/auth/new",
        "handle=lefttosolve2&name=Left+To+Solve",
        &pending,
    )
    .await;
    assert_eq!(made.status, StatusCode::OK, "{}", made.body);
    assert!(made.body.contains("url=/lefttosolve2"));
    let session = cookie(&made, SESSION);

    let me = get(&a, "/auth/me", &session).await;
    assert_eq!(me.status, StatusCode::OK);
    assert!(me.body.contains("\"handle\":\"lefttosolve2\""));
    assert_eq!(me.headers[header::CACHE_CONTROL], "private, no-store");

    // The GitHub picture is fetched in the background; the sign-in did not wait for it.
    let mut source = None;
    for _ in 0..100 {
        source = sqlx::query_scalar::<_, String>(
            "select a.source from avatars a join identities i on i.id = a.identity_id
             where i.handle = 'qed:lefttosolve2'",
        )
        .fetch_optional(&db.pool)
        .await
        .unwrap();
        if source.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(source.as_deref(), Some("github"));

    // The account shows the repositories GitHub confirmed it owns.
    let profile = get(&a, "/lefttosolve2", "").await;
    assert_eq!(profile.status, StatusCode::OK);
    assert!(profile.body.contains("Joined"));
    assert!(
        profile
            .body
            .contains("href=\"/lefttosolve2/open-math-agents/")
    );
    assert!(profile.body.contains("class=\"xp-card\""));

    // Signing in again finds the account by GitHub's ID, whatever the login is now.
    let again_go = post(&a, "/auth/github", "", "").await;
    let again_cookie = cookie(&again_go, "__Host-qed-oauth");
    let again_state = again_cookie.split('=').nth(1).unwrap().to_string();
    let again = get(
        &a,
        &format!("/auth/github/callback?code=good&state={again_state}"),
        &again_cookie,
    )
    .await;
    assert!(again.body.contains("url=/lefttosolve2"));
    cookie(&again, SESSION);

    // Signing out ends the session.
    let out = post(&a, "/auth/sign-out", "", &session).await;
    assert_eq!(out.status, StatusCode::SEE_OTHER);
    assert_eq!(
        get(&a, "/auth/me", &session).await.status,
        StatusCode::NO_CONTENT
    );

    // Another person cannot take the handle of a GitHub owner QED lists, or claim its work.
    let b = app_seeded(&db.pool, |st| {
        st.github = Some(gh(2002, "someone", Some(1)))
    })
    .await;
    let go = post(&b, "/auth/github", "", "").await;
    let oauth = cookie(&go, "__Host-qed-oauth");
    let state = oauth.split('=').nth(1).unwrap().to_string();
    let back = get(
        &b,
        &format!("/auth/github/callback?code=good&state={state}"),
        &oauth,
    )
    .await;
    let pending = cookie(&back, "__Host-qed-pending");
    let taken = post(
        &b,
        "/auth/new",
        "handle=leanprover-community&name=X",
        &pending,
    )
    .await;
    assert_eq!(taken.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(taken.body.contains("belongs to the GitHub account"));
    let made = post(&b, "/auth/new", "handle=someone&name=Some+One", &pending).await;
    assert!(made.body.contains("url=/someone"), "{}", made.body);
    let owner = get(&b, "/leanprover-community", "").await;
    assert!(owner.body.contains("Not claimed yet"));
    db.drop().await;
}

#[tokio::test]
async fn email_codes_sign_in_and_are_limited() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let mail = Arc::new(FakeMail::default());
    let m = mail.clone();
    let a = app_with(&db.pool, move |st| st.mailer = Some(m as Arc<dyn Mailer>)).await;

    let bad = post(&a, "/auth/email", "email=not-an-address", "").await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);

    let sent = post(&a, "/auth/email", "email=Ada%40Example.org", "").await;
    assert_eq!(sent.status, StatusCode::SEE_OTHER);
    assert_eq!(sent.headers[header::LOCATION], "/auth/code");
    let code_cookie = cookie(&sent, "__Host-qed-code");
    assert_eq!(mail.0.lock().unwrap().last().unwrap().0, "ada@example.org");
    let code = mail.last_code();

    let page = get(&a, "/auth/code", &code_cookie).await;
    assert!(page.body.contains("autocomplete=\"one-time-code\""));

    let wrong = if code == "000000" { "111111" } else { "000000" };
    let miss = post(&a, "/auth/code", &format!("code={wrong}"), &code_cookie).await;
    assert_eq!(miss.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(miss.body.contains("4 tries left"));

    let ok = post(&a, "/auth/code", &format!("code={code}"), &code_cookie).await;
    assert!(ok.body.contains("url=/auth/new"), "{}", ok.body);
    let pending = cookie(&ok, "__Host-qed-pending");
    // A code works once.
    let reused = post(&a, "/auth/code", &format!("code={code}"), &code_cookie).await;
    assert_eq!(reused.status, StatusCode::BAD_REQUEST);

    let made = post(&a, "/auth/new", "handle=ada&name=Ada+Lovelace", &pending).await;
    assert!(made.body.contains("url=/ada"), "{}", made.body);
    let profile = get(&a, "/ada", "").await;
    assert!(profile.body.contains("Ada Lovelace"));
    assert!(profile.body.contains("No results yet. Results appear here"));

    // The address now signs in to its account directly.
    let sent = post(&a, "/auth/email", "email=ada%40example.org", "").await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    let ok = post(
        &a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &code_cookie,
    )
    .await;
    assert!(ok.body.contains("url=/ada"), "{}", ok.body);
    cookie(&ok, SESSION);

    // Five codes an hour per address.
    let mut last = StatusCode::OK;
    for _ in 0..4 {
        last = post(&a, "/auth/email", "email=ada%40example.org", "")
            .await
            .status;
    }
    assert_eq!(last, StatusCode::TOO_MANY_REQUESTS);
    db.drop().await;
}

#[tokio::test]
async fn handles_that_are_github_logins_need_that_github_account() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let mail = Arc::new(FakeMail::default());
    let m = mail.clone();
    let a = app_with(&db.pool, move |st| {
        st.mailer = Some(m as Arc<dyn Mailer>);
        st.github = Some(Arc::new(FakeGitHub {
            user: GitHubUser {
                id: 3003,
                login: "unused".into(),
                name: None,
            },
            owner_id: None,
        }) as Arc<dyn GitHub>);
    })
    .await;
    let sent = post(&a, "/auth/email", "email=ada%40example.org", "").await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    let ok = post(
        &a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &code_cookie,
    )
    .await;
    let pending = cookie(&ok, "__Host-qed-pending");

    // "ada" is a GitHub account with nothing QED lists yet. Its name stays with it.
    let taken = post(&a, "/auth/new", "handle=ada&name=Ada", &pending).await;
    assert_eq!(taken.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(taken.body.contains("belongs to the GitHub account"));
    // The page offers GitHub sign-in as that account, and keeps the address.
    assert!(
        taken
            .body
            .contains("href=\"/auth/github\">Continue with GitHub as ada</a>")
    );
    assert!(
        taken
            .body
            .contains("QED keeps ada@example.org on the account.")
    );
    let made = post(&a, "/auth/new", "handle=ada-l&name=Ada", &pending).await;
    assert!(made.body.contains("url=/ada-l"), "{}", made.body);

    // A handle GitHub gave to someone later: the page shows the GitHub owner QED lists.
    sqlx::query(
        "update identities set handle = 'qed:leanprover-community' where handle = 'qed:ada-l'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let owner = get(&a, "/leanprover-community", "").await;
    assert_eq!(owner.status, StatusCode::OK);
    assert!(owner.body.contains("Not claimed yet"), "{}", owner.body);
    db.drop().await;
}

#[tokio::test]
async fn github_sign_in_keeps_the_address_proved_before_it() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let mail = Arc::new(FakeMail::default());
    let m = mail.clone();
    let a = app_with(&db.pool, move |st| {
        st.mailer = Some(m as Arc<dyn Mailer>);
        st.github = Some(Arc::new(FakeGitHub {
            user: GitHubUser {
                id: 4004,
                login: "Ada".into(),
                name: Some("Ada Lovelace".into()),
            },
            owner_id: None,
        }) as Arc<dyn GitHub>);
    })
    .await;
    let sent = post(&a, "/auth/email", "email=ada%40example.org", "").await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    let ok = post(
        &a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &code_cookie,
    )
    .await;
    let pending = cookie(&ok, "__Host-qed-pending");
    let taken = post(&a, "/auth/new", "handle=ada&name=Ada", &pending).await;
    assert!(taken.body.contains("Continue with GitHub as ada"));

    // GitHub sign-in from that page, in the same browser.
    let go = get(&a, "/auth/github", &pending).await;
    assert_eq!(go.status, StatusCode::SEE_OTHER, "{}", go.body);
    let oauth = cookie(&go, "__Host-qed-oauth");
    let state = oauth.split('=').nth(1).unwrap().to_string();
    let back = get(
        &a,
        &format!("/auth/github/callback?code=good&state={state}"),
        &format!("{oauth}; {pending}"),
    )
    .await;
    let pending = cookie(&back, "__Host-qed-pending");
    let new = get(&a, "/auth/new", &pending).await;
    assert!(new.body.contains("value=\"ada\""), "the login is suggested");
    assert!(
        new.body
            .contains("You signed in with the GitHub account Ada.")
    );
    assert!(new.body.contains("You signed in with ada@example.org."));
    let made = post(&a, "/auth/new", "handle=ada&name=Ada+Lovelace", &pending).await;
    assert!(made.body.contains("url=/ada"), "{}", made.body);

    // The address now signs in to the same account.
    let sent = post(&a, "/auth/email", "email=ada%40example.org", "").await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    let ok = post(
        &a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &code_cookie,
    )
    .await;
    assert!(ok.body.contains("url=/ada"), "{}", ok.body);
    db.drop().await;
}

#[tokio::test]
async fn work_listed_after_sign_up_is_claimed_once_github_confirms_the_account() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    // GitHub does not confirm any repository at sign-up, as when QED listed none yet.
    let a = app_with(&db.pool, |st| {
        st.github = Some(Arc::new(FakeGitHub {
            user: GitHubUser {
                id: 1001,
                login: "LeftToSolve2".into(),
                name: None,
            },
            owner_id: None,
        }) as Arc<dyn GitHub>)
    })
    .await;
    let go = get(&a, "/auth/github", "").await;
    let oauth = cookie(&go, "__Host-qed-oauth");
    let state = oauth.split('=').nth(1).unwrap().to_string();
    let back = get(
        &a,
        &format!("/auth/github/callback?code=good&state={state}"),
        &oauth,
    )
    .await;
    let pending = cookie(&back, "__Host-qed-pending");
    let made = post(&a, "/auth/new", "handle=lefttosolve2&name=L", &pending).await;
    assert!(made.body.contains("url=/lefttosolve2"), "{}", made.body);
    let claims: i64 = sqlx::query_scalar("select count(*) from owner_claims")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(claims, 0);

    // A login that GitHub gives another account now claims nothing.
    let gh = || {
        Arc::new(FakeGitHub {
            user: GitHubUser {
                id: 1001,
                login: "LeftToSolve2".into(),
                name: None,
            },
            owner_id: None,
        }) as Arc<dyn GitHub>
    };
    sqlx::query("update account_logins set subject = '5005'")
        .execute(&db.pool)
        .await
        .unwrap();
    let other = app_seeded(&db.pool, |st| st.github = Some(gh())).await;
    let page = get(&other, "/lefttosolve2", "").await;
    assert!(!page.body.contains("href=\"/lefttosolve2/open-math-agents/"));
    assert_eq!(
        sqlx::query_scalar::<_, i64>("select count(*) from owner_claims")
            .fetch_one(&db.pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("update account_logins set subject = '1001'")
        .execute(&db.pool)
        .await
        .unwrap();

    // The page asks GitHub who has the login now; the same ID, so the work is the account's.
    let page = get(&a, "/lefttosolve2", "").await;
    assert!(
        page.body.contains("href=\"/lefttosolve2/open-math-agents/"),
        "{}",
        page.body
    );
    let claimed: String =
        sqlx::query_scalar("select github_id from owner_claims where login = 'lefttosolve2'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(claimed, "1001");
    db.drop().await;
}

#[tokio::test]
async fn sign_up_refuses_a_reserved_handle() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let mail = Arc::new(FakeMail::default());
    let m = mail.clone();
    let a = app_with(&db.pool, move |st| st.mailer = Some(m as Arc<dyn Mailer>)).await;
    let sent = post(&a, "/auth/email", "email=ada%40example.org", "").await;
    let code_cookie = cookie(&sent, "__Host-qed-code");
    let ok = post(
        &a,
        "/auth/code",
        &format!("code={}", mail.last_code()),
        &code_cookie,
    )
    .await;
    let pending = cookie(&ok, "__Host-qed-pending");
    let r = post(&a, "/auth/new", "handle=explore&name=X", &pending).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("reserved for a QED page"), "{}", r.body);
    db.drop().await;
}
