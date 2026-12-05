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
            ("origin", "https://qedsquare.com"),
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
    let pending = uuid::Uuid::new_v4().to_string();
    let failed_login = form(&[
        ("name", "author"),
        ("password", "wrong password"),
        ("draft", &pending),
    ]);
    let failed_login = post(&site, "/workspace/password", &failed_login, "").await;
    assert_eq!(failed_login.status, StatusCode::UNAUTHORIZED);
    assert!(failed_login.body.contains("value=\"author\""));
    assert!(
        failed_login
            .body
            .contains(&format!("name=\"draft\" value=\"{pending}\""))
    );
    let resumed = form(&[
        ("name", "author"),
        ("password", PASSWORD),
        ("draft", &pending),
    ]);
    let resumed = post(&site, "/workspace/password", &resumed, "").await;
    assert_eq!(
        resumed.headers[header::LOCATION],
        format!("/workspace/drafts/{pending}")
    );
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
    let token_id: uuid::Uuid =
        sqlx::query_scalar("select id from native_tokens where token_sha256 = $1")
            .bind(qed_core::sha256_hex(token.as_bytes()))
            .fetch_one(&db.pool)
            .await?;
    let revoke_path = format!("/workspace/account/tokens/{token_id}/revoke");
    let denied_revoke = form(&[("password", REPLACEMENT)]);
    assert_eq!(
        post(&site, &revoke_path, &denied_revoke, &cookie)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    assert!(native::authenticate(&db.pool, &token).await?.is_some());
    let duplicate_token = post(&site, "/workspace/account/tokens", &token_request, &cookie).await;
    assert_eq!(duplicate_token.status, StatusCode::BAD_REQUEST);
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
    qed_core::db::accounts::revoke_token(&db.pool, owner.id, other_token, &hash).await?;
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

#[tokio::test]
async fn an_existing_account_can_enroll_a_password_and_replace_recovery() -> anyhow::Result<()> {
    let Some(db) = fresh_db().await else {
        return Ok(());
    };
    let site = app(&db.pool).await;
    let token = format!("qed_{}", "a".repeat(64));
    native::issue_token(&db.pool, "legacy", &qed_core::sha256_hex(token.as_bytes())).await?;
    let login = post(&site, "/workspace/sign-in", &form(&[("token", &token)]), "").await;
    assert_eq!(login.status, StatusCode::SEE_OTHER);
    let cookie = session(&login);
    let settings = site
        .req("GET", "/workspace/account", &[("cookie", cookie)], None)
        .await;
    assert!(settings.body.contains("Set your account password"));
    let proof = format!("qed_enroll_{}", "c".repeat(64));
    qed_core::db::accounts::issue_enrollment(
        &db.pool,
        "legacy",
        &qed_core::sha256_hex(proof.as_bytes()),
    )
    .await?;
    let missing_proof = form(&[("password", PASSWORD), ("enrollment", "invalid")]);
    assert_eq!(
        post(&site, "/workspace/account/password", &missing_proof, cookie)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let password = form(&[("password", PASSWORD), ("enrollment", &proof)]);
    let enrolled = post(&site, "/workspace/account/password", &password, cookie).await;
    assert_eq!(enrolled.status, StatusCode::OK, "{}", enrolled.body);
    let first_code = shown_secret(&enrolled.body).to_string();
    assert_eq!(
        post(&site, "/workspace/account/password", &password, cookie)
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let token_settings = site
        .req("GET", "/workspace/account", &[("cookie", cookie)], None)
        .await;
    assert!(token_settings.body.contains("Sign in with your password"));
    assert!(
        !token_settings
            .body
            .contains("<button type=\"submit\">Create token")
    );
    assert_eq!(
        post(&site, "/workspace/account/recovery", &password, cookie)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let password_page = site
        .req("GET", "/workspace/password", &[("cookie", cookie)], None)
        .await;
    assert_eq!(password_page.status, StatusCode::OK);
    assert!(password_page.body.contains("value=\"legacy\""));
    let password_login = post(
        &site,
        "/workspace/password",
        &form(&[("name", "legacy"), ("password", PASSWORD)]),
        cookie,
    )
    .await;
    assert_eq!(password_login.status, StatusCode::SEE_OTHER);
    let cookie = session(&password_login);
    let wrong = form(&[("password", REPLACEMENT)]);
    assert_eq!(
        post(&site, "/workspace/account/recovery", &wrong, cookie)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let replacement = post(&site, "/workspace/account/recovery", &password, cookie).await;
    assert_eq!(replacement.status, StatusCode::OK);
    assert_ne!(shown_secret(&replacement.body), first_code);
    let wrong_token = form(&[("password", REPLACEMENT), ("label", "Laptop")]);
    assert_eq!(
        post(&site, "/workspace/account/tokens", &wrong_token, cookie)
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );
    let old_recovery = form(&[
        ("name", "legacy"),
        ("password", REPLACEMENT),
        ("recovery", &first_code),
    ]);
    assert_eq!(
        post(&site, "/workspace/recover", &old_recovery, "")
            .await
            .status,
        StatusCode::UNAUTHORIZED
    );

    let revoked = format!("qed_{}", "d".repeat(64));
    let (revoked_id, _) = native::issue_token(
        &db.pool,
        "revoked",
        &qed_core::sha256_hex(revoked.as_bytes()),
    )
    .await?;
    let revoked_owner = native::authenticate(&db.pool, &revoked)
        .await?
        .expect("owner");
    let enrollment = format!("qed_enroll_{}", "e".repeat(64));
    qed_core::db::accounts::issue_enrollment(
        &db.pool,
        "revoked",
        &qed_core::sha256_hex(enrollment.as_bytes()),
    )
    .await?;
    let session_secret = "2".repeat(64);
    let session_hash = qed_core::sha256_hex(session_secret.as_bytes());
    assert!(native::start_browser_session(&db.pool, &revoked, &session_hash, None, 300).await?);
    assert!(native::revoke_token(&db.pool, revoked_id).await?);
    assert!(
        !qed_core::db::accounts::enroll(
            &db.pool,
            revoked_owner.id,
            "unused password hash",
            &"3".repeat(64),
            &qed_core::sha256_hex(enrollment.as_bytes()),
            &session_hash
        )
        .await?
    );
    assert!(
        qed_core::db::accounts::credentials(&db.pool, "revoked")
            .await?
            .is_none()
    );
    let internal = format!("qed_{}", "f".repeat(64));
    let (id, _) = native::issue_token(
        &db.pool,
        "legacy",
        &qed_core::sha256_hex(internal.as_bytes()),
    )
    .await?;
    sqlx::query("update native_tokens set browser_only = true where id = $1")
        .bind(id)
        .execute(&db.pool)
        .await?;
    assert!(native::authenticate(&db.pool, &internal).await?.is_none());
    assert!(!native::start_browser_session(&db.pool, &internal, &"0".repeat(64), None, 300).await?);
    db.drop().await;
    Ok(())
}

#[tokio::test]
async fn password_attempts_share_an_account_budget_and_recovery_unblocks_it() -> anyhow::Result<()>
{
    let Some(db) = fresh_db().await else {
        return Ok(());
    };
    let site = app(&db.pool).await;
    let registered = post(
        &site,
        "/workspace/register",
        &form(&[("name", "rate-author"), ("password", PASSWORD)]),
        "",
    )
    .await;
    assert_eq!(registered.status, StatusCode::OK);
    let recovery = shown_secret(&registered.body).to_string();
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..20 {
        let pool = db.pool.clone();
        tasks.spawn(async move {
            let name = if i % 2 == 0 {
                "RATE-AUTHOR"
            } else {
                " rate-author "
            };
            qed_core::db::accounts::reserve_password_attempt(&pool, name).await
        });
    }
    let mut accepted = 0;
    while let Some(result) = tasks.join_next().await {
        if result??.is_none() {
            accepted += 1;
        }
    }
    assert_eq!(accepted, 10);
    let blocked = post(
        &site,
        "/workspace/password",
        &form(&[("name", "rate-author"), ("password", PASSWORD)]),
        "",
    )
    .await;
    assert_eq!(blocked.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(
        blocked.headers[header::RETRY_AFTER]
            .to_str()?
            .parse::<i64>()?
            > 0
    );
    assert!(
        qed_core::db::accounts::reserve_password_attempt(&db.pool, "other-author")
            .await?
            .is_none()
    );
    // Anonymous sign-in traffic cannot prevent a signed-in owner from revoking a token.
    let cookie = session(&registered);
    let created = post(
        &site,
        "/workspace/account/tokens",
        &form(&[("label", "Laptop"), ("password", PASSWORD)]),
        cookie,
    )
    .await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.body);
    let token = shown_secret(&created.body).to_string();
    let token_id: uuid::Uuid =
        sqlx::query_scalar("select id from native_tokens where token_sha256 = $1")
            .bind(qed_core::sha256_hex(token.as_bytes()))
            .fetch_one(&db.pool)
            .await?;
    let path = format!("/workspace/account/tokens/{token_id}/revoke");
    let token_login = post(&site, "/workspace/sign-in", &form(&[("token", &token)]), "").await;
    assert_eq!(token_login.status, StatusCode::SEE_OTHER);
    assert_eq!(
        post(
            &site,
            &path,
            &form(&[("password", PASSWORD)]),
            session(&token_login)
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let revoked = post(&site, &path, &form(&[("password", PASSWORD)]), cookie).await;
    assert_eq!(revoked.status, StatusCode::SEE_OTHER);
    assert!(native::authenticate(&db.pool, &token).await?.is_none());
    for _ in 0..8 {
        assert!(
            qed_core::db::accounts::reserve_confirmation_attempt(&db.pool, "rate-author")
                .await?
                .is_none()
        );
    }
    assert!(
        qed_core::db::accounts::reserve_confirmation_attempt(&db.pool, "rate-author")
            .await?
            .is_some()
    );
    let confirmation_blocked = post(
        &site,
        "/workspace/account/recovery",
        &form(&[("password", PASSWORD)]),
        cookie,
    )
    .await;
    assert_eq!(confirmation_blocked.status, StatusCode::TOO_MANY_REQUESTS);
    let reset = post(
        &site,
        "/workspace/recover",
        &form(&[
            ("name", "rate-author"),
            ("password", REPLACEMENT),
            ("recovery", &recovery),
        ]),
        "",
    )
    .await;
    assert_eq!(reset.status, StatusCode::OK);
    for _ in 0..10 {
        assert!(
            qed_core::db::accounts::reserve_password_attempt(&db.pool, "rate-author")
                .await?
                .is_none()
        );
        assert!(
            qed_core::db::accounts::reserve_confirmation_attempt(&db.pool, "rate-author")
                .await?
                .is_none()
        );
    }
    let recovered = site
        .req("GET", "/workspace", &[("cookie", session(&reset))], None)
        .await;
    assert_eq!(recovered.status, StatusCode::OK);
    assert!(recovered.body.contains("Signed in as"));
    db.drop().await;
    Ok(())
}
