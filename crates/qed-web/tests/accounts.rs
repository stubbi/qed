mod common;

use axum::http::{StatusCode, header};
use common::{App, app, fresh_db};
use qed_core::db::native;

const PASSWORD: &str = "A long account test password!";
const REPLACEMENT: &str = "A different account password!";

fn form(pairs: &[(&str, &str)]) -> String {
    let mut encoded = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        encoded.append_pair(name, value);
    }
    encoded.finish()
}

async fn post(app: &App, path: &str, body: &str, cookie: &str) -> common::Resp {
    app.req(
        "POST",
        path,
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("origin", "https://qed.so"),
            ("cookie", cookie),
        ],
        Some(body),
    )
    .await
}

fn shown_secret(body: &str) -> &str {
    body.split("readonly value=\"")
        .nth(1)
        .expect("credential")
        .split('"')
        .next()
        .expect("credential value")
}

fn session(response: &common::Resp) -> &str {
    response.headers[header::SET_COOKIE]
        .to_str()
        .expect("session")
        .split(';')
        .next()
        .expect("cookie")
}

#[tokio::test]
async fn a_new_author_can_register_issue_tokens_and_recover_access() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is required for account tests");
        return Ok(());
    };
    let site = app(&db.pool).await;
    let body = form(&[("name", "author"), ("password", PASSWORD)]);
    let wrong = site
        .req(
            "POST",
            "/workspace/register",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("origin", "https://example.test"),
            ],
            Some(&body),
        )
        .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let registered = post(&site, "/workspace/register", &body, "").await;
    assert_eq!(registered.status, StatusCode::OK, "{}", registered.body);
    assert_eq!(
        registered.headers[header::CACHE_CONTROL],
        "private, no-store"
    );
    assert!(!registered.body.contains(PASSWORD));
    let recovery = shown_secret(&registered.body).to_string();
    assert!(recovery.starts_with("qed_recovery_"));
    let cookie = session(&registered).to_string();
    let private = site
        .req("GET", "/workspace", &[("cookie", &cookie)], None)
        .await;
    assert!(private.body.contains("Signed in as"));
    let hash: String = sqlx::query_scalar("select password_hash from native_credentials limit 1")
        .fetch_one(&db.pool)
        .await?;
    assert!(hash.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
    assert!(!hash.contains(PASSWORD));
    let duplicate = post(&site, "/workspace/register", &body, "").await;
    assert_eq!(duplicate.status, StatusCode::CONFLICT);

    let token_request = form(&[("label", "Laptop"), ("password", PASSWORD)]);
    let created = post(&site, "/workspace/account/tokens", &token_request, &cookie).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let token = shown_secret(&created.body).to_string();
    let owner = native::authenticate(&db.pool, &token)
        .await?
        .expect("active token");
    let settings = site
        .req("GET", "/workspace/account", &[("cookie", &cookie)], None)
        .await;
    assert!(settings.body.contains("Laptop"));
    assert!(!settings.body.contains(&token));
    assert!(!settings.body.contains(&recovery));

    let other = format!("qed_{}", "b".repeat(64));
    let (other_token, _) =
        native::issue_token(&db.pool, "other", &qed_core::sha256_hex(other.as_bytes())).await?;
    qed_core::db::accounts::revoke_token(&db.pool, owner.id, other_token).await?;
    assert!(native::authenticate(&db.pool, &other).await?.is_some());

    let wrong_reset = form(&[
        ("name", "author"),
        ("password", REPLACEMENT),
        (
            "recovery",
            "qed_recovery_0000000000000000000000000000000000000000000000000000000000000000",
        ),
    ]);
    assert_eq!(
        post(&site, "/workspace/recover", &wrong_reset, "")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert!(native::authenticate(&db.pool, &token).await?.is_some());
    let reset_body = form(&[
        ("name", "author"),
        ("password", REPLACEMENT),
        ("recovery", &recovery),
    ]);
    let reset = post(&site, "/workspace/recover", &reset_body, "").await;
    assert_eq!(reset.status, StatusCode::OK, "{}", reset.body);
    assert_ne!(shown_secret(&reset.body), recovery);
    assert!(native::authenticate(&db.pool, &token).await?.is_none());
    let signed_out = site
        .req("GET", "/workspace/account", &[("cookie", &cookie)], None)
        .await;
    assert_eq!(signed_out.status, StatusCode::SEE_OTHER);
    assert_eq!(
        post(&site, "/workspace/recover", &reset_body, "")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let stale = post(&site, "/workspace/password", &body, "").await;
    assert_eq!(stale.status, StatusCode::UNAUTHORIZED);
    let updated = form(&[("name", "author"), ("password", REPLACEMENT)]);
    let login = post(&site, "/workspace/password", &updated, "").await;
    assert_eq!(login.status, StatusCode::SEE_OTHER, "{}", login.body);
    assert!(session(&login).starts_with("__Host-qed-workspace="));
    let old_race = qed_core::db::accounts::start_session(
        &db.pool,
        owner.id,
        &hash,
        &"0".repeat(64),
        &"1".repeat(64),
        None,
    )
    .await;
    assert!(matches!(
        old_race,
        Err(qed_core::db::accounts::Error::CredentialsChanged)
    ));
    db.drop().await;
    Ok(())
}
