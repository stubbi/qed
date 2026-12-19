//! Profile pictures: stored by QED, served from QED under an address that names their content,
//! and fetched from GitHub in the background against a fake GitHub.
mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use axum::http::{StatusCode, header};
use common::*;
use qed_core::db::avatars::{self, AvatarOwner, Size, Source};
use qed_web::avatar;
use qed_web::config::Config;
use qed_web::identity::{GitHub, GitHubUser, ServiceError};
use qed_web::state::AppState;

fn fixture(name: &str) -> Vec<u8> {
    std::fs::read(format!(
        "{}/tests/fixtures/avatars/{name}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .expect("fixture")
}

async fn site(pool: &sqlx::PgPool, f: impl FnOnce(&mut AppState)) -> (Arc<AppState>, App) {
    seed(pool).await;
    let mut st = AppState::new(web_pool(pool).await, Config::for_tests("unused"));
    f(&mut st);
    let st = Arc::new(st);
    st.set_fixtures(true);
    let app = App {
        router: qed_web::app(st.clone()),
    };
    (st, app)
}

async fn person(pool: &sqlx::PgPool, handle: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, 'Ada') returning id",
    )
    .bind(format!("qed:{handle}"))
    .fetch_one(pool)
    .await
    .expect("an account")
}

#[tokio::test]
async fn avatars_are_served_immutable() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let (st, a) = site(&db.pool, |_| {}).await;
    let ada = person(&db.pool, "ada-lovelace").await;
    let owner = AvatarOwner::Identity(ada);
    assert_eq!(avatar::url(&st, &owner).await, None, "no picture yet");

    let first = avatar::normalise(&fixture("square.png")).expect("a picture");
    assert!(
        avatars::put(&st.db, &owner, Source::Upload, &first)
            .await
            .expect("stored")
    );
    let url = avatar::url(&st, &owner).await.expect("an address");
    assert_eq!(url, format!("/ada-lovelace/avatar/{}.png", first.sha256));

    let r = a.get(&url).await;
    assert_eq!(r.status, StatusCode::OK, "{url}");
    assert_eq!(r.headers[header::CONTENT_TYPE], "image/png");
    assert_eq!(
        r.headers[header::CACHE_CONTROL],
        "public, max-age=31536000, immutable"
    );
    assert_eq!(r.bytes, first.large.len());

    let small = avatar::small(&url);
    assert_eq!(
        small,
        format!("/ada-lovelace/avatar/{}-96.png", first.sha256)
    );
    let r = a.get(&small).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.bytes, first.small.len());

    // A new picture gets a new address; the old one is gone.
    let second = avatar::normalise(&fixture("one-pixel.png")).expect("a picture");
    assert_ne!(second.sha256, first.sha256);
    avatars::put(&st.db, &owner, Source::Upload, &second)
        .await
        .expect("stored");
    assert_eq!(a.get(&url).await.status, StatusCode::NOT_FOUND, "stale");
    let current = avatar::url(&st, &owner).await.expect("an address");
    assert_eq!(a.get(&current).await.status, StatusCode::OK);

    // Another page's name, a malformed name or file: not found.
    for wrong in [
        format!("/leanprover-community/avatar/{}.png", second.sha256),
        format!("/@ada-lovelace/avatar/{}.png", second.sha256),
        format!("/Ada-Lovelace/avatar/{}.png", second.sha256),
        format!("/ada-lovelace/avatar/{}.jpg", second.sha256),
        format!("/ada-lovelace/avatar/{}-460.png", second.sha256),
        "/ada-lovelace/avatar/..png".to_string(),
        "/ada-lovelace/avatar/x.png".to_string(),
    ] {
        assert_eq!(a.get(&wrong).await.status, StatusCode::NOT_FOUND, "{wrong}");
    }

    // An owner nobody claimed has a picture under its login.
    let org = AvatarOwner::GitHub("leanprover-community".into());
    avatars::put(&st.db, &org, Source::GitHub, &first)
        .await
        .expect("stored");
    let url = avatar::url(&st, &org).await.expect("an address");
    assert_eq!(
        url,
        format!("/leanprover-community/avatar/{}.png", first.sha256)
    );
    assert_eq!(a.get(&url).await.status, StatusCode::OK);

    // Removing a picture removes its address.
    avatars::remove(&st.db, ada).await.expect("removed");
    assert_eq!(avatar::url(&st, &owner).await, None);
    assert_eq!(a.get(&current).await.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

/// A GitHub that knows one login and serves one picture.
struct PictureGitHub {
    picture: Vec<u8>,
    fetched: AtomicUsize,
}

#[async_trait]
impl GitHub for PictureGitHub {
    fn authorize_url(&self, _: &str, _: &str) -> String {
        String::new()
    }
    async fn exchange(&self, _: &str, _: &str) -> Result<String, ServiceError> {
        Err(ServiceError::Unavailable("GitHub"))
    }
    async fn user(&self, _: &str) -> Result<GitHubUser, ServiceError> {
        Err(ServiceError::Unavailable("GitHub"))
    }
    async fn account_id(&self, login: &str) -> Result<Option<u64>, ServiceError> {
        Ok((login == "leanprover-community").then_some(4242))
    }
    async fn repo_owner_id(&self, _: &str, _: &str, _: &str) -> Result<Option<u64>, ServiceError> {
        Ok(None)
    }
    async fn avatar(&self, github_id: &str) -> Result<Vec<u8>, ServiceError> {
        assert!(["4242", "77"].contains(&github_id), "{github_id}");
        self.fetched.fetch_add(1, Ordering::SeqCst);
        Ok(self.picture.clone())
    }
}

async fn until_stored(pool: &sqlx::PgPool, owner: &AvatarOwner) -> Option<Source> {
    for _ in 0..100 {
        if let Some((_, source)) = avatars::stored_at(pool, owner).await.expect("read") {
            return Some(source);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

#[tokio::test]
async fn github_pictures_are_fetched_in_the_background_and_never_replace_an_upload() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let gh = Arc::new(PictureGitHub {
        picture: fixture("square.png"),
        fetched: AtomicUsize::new(0),
    });
    let fake = gh.clone();
    let (st, a) = site(&db.pool, move |s| s.github = Some(fake as Arc<dyn GitHub>)).await;

    // An owner nobody claimed: the login is resolved to GitHub's ID, then the picture fetched.
    let org = AvatarOwner::GitHub("leanprover-community".into());
    avatar::refresh_github(st.clone(), org.clone(), None);
    assert_eq!(until_stored(&db.pool, &org).await, Some(Source::GitHub));
    let url = avatar::url(&st, &org).await.expect("an address");
    assert_eq!(a.get(&url).await.status, StatusCode::OK);
    // Asked again at once, QED does not ask GitHub again.
    avatar::refresh_github(st.clone(), org.clone(), None);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(gh.fetched.load(Ordering::SeqCst), 1);

    // An account's upload stays.
    let ada = person(&db.pool, "ada").await;
    let owner = AvatarOwner::Identity(ada);
    let upload = avatar::normalise(&fixture("one-pixel.png")).expect("a picture");
    avatars::put(&st.db, &owner, Source::Upload, &upload)
        .await
        .expect("stored");
    sqlx::query("update avatars set stored_at = now() - interval '30 days' where identity_id = $1")
        .bind(ada)
        .execute(&db.pool)
        .await
        .expect("aged");
    let from_github = avatar::normalise(&fixture("square.png")).expect("a picture");
    assert!(
        !avatars::put(&st.db, &owner, Source::GitHub, &from_github)
            .await
            .expect("asked"),
        "a GitHub picture does not replace an upload"
    );
    avatar::refresh_github(st.clone(), owner.clone(), Some("77".into()));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (bytes, sha) = avatars::get(&st.db, &owner, Size::Large)
        .await
        .expect("read")
        .expect("a picture");
    assert_eq!(sha, upload.sha256);
    assert_eq!(bytes, upload.large);
    assert_eq!(
        gh.fetched.load(Ordering::SeqCst),
        1,
        "nothing is fetched for an account that uploaded its picture"
    );
    db.drop().await;
}

#[tokio::test]
async fn a_removed_picture_is_not_fetched_again_at_the_next_sign_in() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let gh = Arc::new(PictureGitHub {
        picture: fixture("square.png"),
        fetched: AtomicUsize::new(0),
    });
    let fake = gh.clone();
    let (st, _a) = site(&db.pool, move |s| s.github = Some(fake as Arc<dyn GitHub>)).await;
    let removed = person(&db.pool, "remover").await;
    let control = person(&db.pool, "control").await;

    avatar::refresh_github(
        st.clone(),
        AvatarOwner::Identity(control),
        Some("77".into()),
    );
    assert_eq!(
        until_stored(&db.pool, &AvatarOwner::Identity(control)).await,
        Some(Source::GitHub),
        "the fake serves pictures"
    );
    avatars::remove(&st.db, removed).await.expect("removed");
    avatar::refresh_github(
        st.clone(),
        AvatarOwner::Identity(removed),
        Some("77".into()),
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        avatars::stored_at(&db.pool, &AvatarOwner::Identity(removed))
            .await
            .expect("read"),
        None
    );
    assert_eq!(
        gh.fetched.load(Ordering::SeqCst),
        1,
        "only the control fetched"
    );
    db.drop().await;
}

#[tokio::test]
async fn the_fetch_schedule_ignores_the_case_of_a_login() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let (st, _a) = site(&db.pool, |_| {}).await;
    assert!(st.avatar_fetch_due(&AvatarOwner::GitHub("Lean-Org".into())));
    assert!(!st.avatar_fetch_due(&AvatarOwner::GitHub("lean-org".into())));
    st.avatar_fetched(&AvatarOwner::GitHub("LEAN-ORG".into()), true);
    assert!(!st.avatar_fetch_due(&AvatarOwner::GitHub("lean-org".into())));
    db.drop().await;
}
