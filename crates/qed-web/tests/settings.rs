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
    assert!(get(&a, "/grace", "").await.body.contains("Grace Hopper"));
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
    assert!(!get(&a, "/grace", "").await.body.contains("Mallory"));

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

// Profile settings.

const SQUARE: &[u8] = include_bytes!("fixtures/avatars/square.png");

/// An account with a session, and the cookie that carries it.
async fn account(db: &sqlx::PgPool, handle: &str) -> (uuid::Uuid, String) {
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, 'Ada') returning id",
    )
    .bind(format!("qed:{handle}"))
    .fetch_one(db)
    .await
    .unwrap();
    let secret = format!("{id}{id}").replace('-', "");
    qed_core::db::signin::start_session(
        db,
        id,
        &qed_core::sha256_hex(handle.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    (id, format!("{SESSION}={secret}"))
}

const BOUNDARY: &str = "qedtestboundary";

async fn upload(a: &App, cookie: &str, bytes: &[u8]) -> Resp {
    let mut body = format!(
        "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"avatar\"; filename=\"me.png\"\r\nContent-Type: image/png\r\n\r\n"
    )
    .into_bytes();
    body.extend_from_slice(bytes);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    a.req_bytes(
        "POST",
        "/settings/avatar",
        &[
            (
                "content-type",
                &format!("multipart/form-data; boundary={BOUNDARY}"),
            ),
            ("origin", "https://qedsquare.com"),
            ("cookie", cookie),
        ],
        body,
    )
    .await
}

#[tokio::test]
async fn profile_fields_save_and_errors_keep_what_was_typed() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = account(&db.pool, "ada-l").await;

    let form = "biography=Proofs+and+programs&affiliation=Analytical+Society&location=London&website=https%3A%2F%2Fexample.org%2Fada&orcid=0000-0002-1825-0097";
    let saved = post(&a, "/settings/profile", form, &me).await;
    assert_eq!(saved.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&saved), "/settings?done=profile");
    let f = qed_core::db::profiles::fields(&db.pool, id).await.unwrap();
    assert_eq!(f.biography, "Proofs and programs");
    assert_eq!(f.affiliation, "Analytical Society");
    assert_eq!(f.location, "London");
    assert_eq!(f.website.as_deref(), Some("https://example.org/ada"));
    assert_eq!(f.orcid.as_deref(), Some("0000-0002-1825-0097"));
    let page = get(&a, "/settings?done=profile", &me).await;
    assert!(page.body.contains("Profile saved."));
    for shown in [
        "Proofs and programs",
        "Analytical Society",
        "London",
        "https://example.org/ada",
        "0000-0002-1825-0097",
    ] {
        assert!(page.body.contains(shown), "{shown}");
    }
    assert!(page.body.contains("maxlength=\"160\""));
    assert!(
        page.body
            .contains("href=\"/settings/pins\">Choose pinned results")
    );
    assert!(!page.body.contains("aria-invalid"));

    // A refused field: 422, the message at the field, what was typed kept, nothing saved.
    let bad = post(
        &a,
        "/settings/profile",
        "biography=New+words&affiliation=&location=&website=http%3A%2F%2Fx&orcid=",
        &me,
    )
    .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        bad.body
            .contains("Website must be an address that starts with https://")
    );
    assert!(bad.body.contains("role=\"alert\" id=\"st-website-error\""));
    assert!(bad.body.contains("aria-invalid=\"true\""));
    assert!(
        bad.body
            .contains("aria-describedby=\"st-website-error st-website-hint\"")
    );
    assert!(bad.body.contains("New words"), "the biography is kept");
    assert!(bad.body.contains("value=\"http://x\""));
    assert_eq!(
        qed_core::db::profiles::fields(&db.pool, id)
            .await
            .unwrap()
            .biography,
        "Proofs and programs"
    );
    let long = post(
        &a,
        "/settings/profile",
        &format!(
            "biography={}&affiliation=&location=&website=&orcid=",
            "a".repeat(161)
        ),
        &me,
    )
    .await;
    assert_eq!(long.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        long.body
            .contains("Biography is longer than 160 characters")
    );
    assert!(
        long.body
            .contains("aria-describedby=\"st-biography-error st-biography-hint\"")
    );

    // Without this site's origin nothing changes.
    let forged = a
        .req(
            "POST",
            "/settings/profile",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("cookie", &me),
            ],
            Some("biography=Hijacked&affiliation=&location=&website=&orcid="),
        )
        .await;
    assert_eq!(forged.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&forged), "/settings");
    assert_eq!(
        qed_core::db::profiles::fields(&db.pool, id)
            .await
            .unwrap()
            .biography,
        "Proofs and programs"
    );
    let anon = post(&a, "/settings/profile", form, "").await;
    assert_eq!(location(&anon), "/auth?next=settings");
    db.drop().await;
}

#[tokio::test]
async fn pictures_upload_and_remove_and_bad_files_say_why() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = account(&db.pool, "ada-l").await;

    let up = upload(&a, &me, SQUARE).await;
    assert_eq!(up.status, StatusCode::SEE_OTHER, "{}", up.body);
    assert_eq!(location(&up), "/settings?done=avatar");
    let source: String = sqlx::query_scalar("select source from avatars where identity_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(source, "upload");
    let page = get(&a, "/settings?done=avatar", &me).await;
    assert!(page.body.contains("Picture saved."));
    assert!(page.body.contains("/ada-l/avatar/"));
    assert!(page.body.contains("Remove picture"));

    let not_image = upload(&a, &me, b"GIF89a not a png").await;
    assert_eq!(not_image.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(not_image.body.contains("Upload a PNG or JPEG image."));
    assert!(
        not_image
            .body
            .contains("aria-describedby=\"st-avatar-error st-avatar-hint\"")
    );
    let huge = upload(&a, &me, &vec![0u8; 3 * 1024 * 1024]).await;
    assert_eq!(huge.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(huge.body.contains("The image is larger than 2 MB."));
    let n: i64 = sqlx::query_scalar("select count(*) from avatars where identity_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 1, "a refused file leaves the picture");

    let gone = post(&a, "/settings/avatar/remove", "", &me).await;
    assert_eq!(gone.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&gone), "/settings?done=avatar-removed");
    assert!(
        get(&a, "/settings?done=avatar-removed", &me)
            .await
            .body
            .contains("Picture removed.")
    );
    let n: i64 = sqlx::query_scalar("select count(*) from avatars where identity_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    assert!(qed_core::db::avatars::removed(&db.pool, id).await.unwrap());
    db.drop().await;
}

#[tokio::test]
async fn a_busy_site_says_so_instead_of_decoding_more_pictures() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let busy = Arc::new(tokio::sync::Semaphore::new(2));
    let held = busy.clone();
    let a = app_with(&db.pool, move |st| st.avatar_decodes = held).await;
    let (id, me) = account(&db.pool, "ada-l").await;
    let _both = busy.acquire_many(2).await.unwrap();
    let r = upload(&a, &me, SQUARE).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(
        r.body
            .contains("Too many pictures are being processed. Try again in a minute.")
    );
    let n: i64 = sqlx::query_scalar("select count(*) from avatars where identity_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(n, 0);
    drop(_both);
    assert_eq!(upload(&a, &me, SQUARE).await.status, StatusCode::SEE_OTHER);
    db.drop().await;
}

#[tokio::test]
async fn pins_are_chosen_from_the_accounts_verified_results_up_to_six() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = account(&db.pool, "ada-l").await;
    assert_eq!(
        location(&get(&a, "/settings/pins", "").await),
        "/auth?next=settings"
    );

    let empty = get(&a, "/settings/pins", &me).await;
    assert_eq!(empty.status, StatusCode::OK);
    assert!(
        empty
            .body
            .contains("You have no verified results to pin yet.")
    );

    sqlx::query("insert into owner_claims (login, identity_id, github_id) values ('leanprover-community', $1, '9')")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
        "select t.id from theorems t join projects p on p.id = t.project_id
         where p.repo_key like 'github.com/leanprover-community/%'
           and t.status in ('verified', 'conditional') and t.visibility = 'public'
         order by t.name limit 8",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(ids.len() >= 7, "the fixtures hold {} results", ids.len());
    let list = get(&a, "/settings/pins", &me).await;
    assert_eq!(list.status, StatusCode::OK);
    // The first page, most used first.
    let ids: Vec<uuid::Uuid> = list
        .body
        .split("name=\"pin\" value=\"")
        .skip(1)
        .map(|s| s[..36].parse().unwrap())
        .collect();
    assert!(ids.len() >= 7, "the page lists {} results", ids.len());
    assert_eq!(list.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(list.body.contains("0 of 6 chosen"));
    assert!(list.body.contains(&format!("value=\"{}\"", ids[0])));

    let pin = |ids: &[uuid::Uuid]| {
        ids.iter()
            .map(|i| format!("pin={i}"))
            .collect::<Vec<_>>()
            .join("&")
    };
    let ok = post(&a, "/settings/pins", &pin(&ids[..2]), &me).await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&ok), "/settings?done=pins");
    assert_eq!(
        qed_core::db::profiles::fields(&db.pool, id)
            .await
            .unwrap()
            .pinned,
        ids[..2].to_vec()
    );
    assert!(
        get(&a, "/settings?done=pins", &me)
            .await
            .body
            .contains("Pinned results saved.")
    );
    let again = get(&a, "/settings/pins", &me).await;
    assert!(again.body.contains("2 of 6 chosen"));
    assert!(
        again
            .body
            .contains(&format!("value=\"{}\" data-pin checked", ids[0]))
    );

    let seven = post(&a, "/settings/pins", &pin(&ids[..7]), &me).await;
    assert_eq!(seven.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(seven.body.contains("Pin at most 6 results"));
    assert!(seven.body.contains("role=\"alert\""));
    let stranger = post(
        &a,
        "/settings/pins",
        &format!("pin={}", uuid::Uuid::new_v4()),
        &me,
    )
    .await;
    assert_eq!(stranger.status, StatusCode::UNPROCESSABLE_ENTITY);
    let junk = post(&a, "/settings/pins", "pin=not-an-id", &me).await;
    assert_eq!(junk.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(
        qed_core::db::profiles::fields(&db.pool, id)
            .await
            .unwrap()
            .pinned,
        ids[..2].to_vec()
    );
    let none = post(&a, "/settings/pins", "", &me).await;
    assert_eq!(location(&none), "/settings?done=pins");
    assert!(
        qed_core::db::profiles::fields(&db.pool, id)
            .await
            .unwrap()
            .pinned
            .is_empty()
    );
    db.drop().await;
}

#[tokio::test]
async fn an_account_with_a_reserved_handle_can_rename_it_and_keeps_its_followers() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = account(&db.pool, "billing").await;
    let (fan, _) = account(&db.pool, "fan").await;
    let (_, plain) = account(&db.pool, "plain").await;
    sqlx::query(
        "insert into follows (follower_id, handle, identity_id) values ($1, 'billing', $2)",
    )
    .bind(fan)
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();

    assert_eq!(get(&a, "/@billing", "").await.status, StatusCode::OK);
    let page = get(&a, "/settings", &me).await;
    assert!(
        page.body
            .contains("Your handle @billing is now reserved for a page of QED.")
    );
    assert!(page.body.contains("action=\"/settings/handle\""));
    assert!(
        !get(&a, "/settings", &plain)
            .await
            .body
            .contains("/settings/handle")
    );

    for (bad, why) in [
        ("settings", "That name is reserved for a QED page."),
        ("Not Valid", "Use 2 to 39 lowercase letters"),
        ("fan", "That handle is taken."),
    ] {
        let r = post(
            &a,
            "/settings/handle",
            &format!("handle={}", bad.replace(' ', "+")),
            &me,
        )
        .await;
        assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
        assert!(r.body.contains(why), "{bad}: {why}");
        assert!(
            r.body
                .contains("aria-describedby=\"st-handle-error st-handle-hint\"")
        );
    }
    let r = post(&a, "/settings/handle", "handle=ada-new", &me).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), "/settings?done=handle");
    let handle: String = sqlx::query_scalar("select handle from identities where id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(handle, "qed:ada-new");
    let follow: String = sqlx::query_scalar("select handle from follows where follower_id = $1")
        .bind(fan)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(follow, "ada-new");
    assert_eq!(get(&a, "/@billing", "").await.status, StatusCode::NOT_FOUND);
    assert_eq!(get(&a, "/ada-new", "").await.status, StatusCode::OK);
    let after = get(&a, "/settings?done=handle", &me).await;
    assert!(after.body.contains("Your handle is changed."));
    assert!(!after.body.contains("/settings/handle"));

    // A handle that is not reserved cannot be changed this way.
    let refused = post(&a, "/settings/handle", "handle=other-name", &me).await;
    assert_eq!(refused.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        refused.body.contains("Only a handle that QED now reserves"),
        "{}",
        refused.body
    );
    db.drop().await;
}
