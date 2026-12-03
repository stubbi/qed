//! A repository's theorems land in its own project, and nothing a submission brings can rename,
//! repoint or join another project. Needs `DATABASE_URL`; skipped without it.

use async_trait::async_trait;
use qed_worker::ingest::{self, Discovery, ProjectInfo, SourceAdapter, SourceInfo};
use serde_json::{Value, json};
use sqlx::PgPool;

async fn pool() -> Option<PgPool> {
    let url = std::env::var("DATABASE_URL").ok()?;
    let admin = qed_core::db::connect(&url, 2, 60_000)
        .await
        .expect("DATABASE_URL is set, so the database must answer");
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    // `scripts/dev-db.sh` prints a URL with a query of its own (`?host=…`).
    let sep = if url.contains('?') { '&' } else { '?' };
    let pool = qed_core::db::connect(
        &format!("{url}{sep}options=-csearch_path%3D{schema},public"),
        4,
        60_000,
    )
    .await
    .unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    Some(pool)
}

struct Source(SourceInfo);

#[async_trait]
impl SourceAdapter for Source {
    fn info(&self) -> SourceInfo {
        self.0.clone()
    }
    async fn discover(&self, _: &Value, _: Option<usize>) -> anyhow::Result<Discovery> {
        unreachable!()
    }
}

fn source(id: &str) -> Source {
    Source(SourceInfo {
        id: id.into(),
        name: id.into(),
        kind: "library".into(),
        url: None,
        licence: None,
    })
}

async fn project(pool: &PgPool, slug: &str) -> Option<(uuid::Uuid, String, Option<String>)> {
    sqlx::query_as("select id, name, repo_url from projects where slug = $1")
        .bind(slug)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn project_of_candidate(pool: &PgPool, external_id: &str) -> (uuid::Uuid, String) {
    sqlx::query_as(
        "select p.id, p.slug from candidates c join projects p on p.id = c.project_id where c.external_id = $1",
    )
    .bind(external_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

const MATHLIB: &str = "https://github.com/leanprover-community/mathlib4";

fn mathlib() -> ProjectInfo {
    ProjectInfo::registered("mathlib", "Mathlib", Some(MATHLIB)).unwrap()
}

#[tokio::test]
async fn a_repository_named_like_a_project_cannot_take_it_over() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let d = Discovery {
        project: Some(mathlib()),
        cursor: json!({}),
        ..Default::default()
    };
    ingest::store(&pool, &source("mathlib"), &d).await.unwrap();
    let before = project(&pool, "mathlib").await.unwrap();

    let commit = "a".repeat(40);
    for url in [
        "https://github.com/anyone/mathlib",
        "https://github.com/leanprover/community-mathlib4",
        "https://gitlab.com/leanprover-community/mathlib4",
    ] {
        let f =
            ingest::git_repo::project_candidate("submissions", url, &commit, json!({})).unwrap();
        let d = Discovery {
            candidates: vec![f],
            cursor: json!({}),
            ..Default::default()
        };
        ingest::store(&pool, &source("submissions"), &d)
            .await
            .unwrap();
        let (id, slug) = project_of_candidate(&pool, &format!("{url}@{commit}")).await;
        assert_ne!(id, before.0, "{url} joined Mathlib's project");
        assert_ne!(slug, "mathlib");
        assert_eq!(
            project(&pool, "mathlib").await.unwrap(),
            before,
            "{url} changed Mathlib's project"
        );
    }
    assert_eq!(
        project(&pool, "anyone.mathlib").await.unwrap().2.as_deref(),
        Some("https://github.com/anyone/mathlib")
    );
}

#[tokio::test]
async fn the_same_repository_is_one_project_whatever_its_url_looks_like() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let d = Discovery {
        project: Some(mathlib()),
        cursor: json!({}),
        ..Default::default()
    };
    ingest::store(&pool, &source("mathlib"), &d).await.unwrap();
    let (mathlib_id, ..) = project(&pool, "mathlib").await.unwrap();
    let commit = "b".repeat(40);
    let url = "https://github.com/LeanProver-Community/Mathlib4.git";
    let f = ingest::git_repo::project_candidate("submissions", url, &commit, json!({})).unwrap();
    let d = Discovery {
        candidates: vec![f],
        cursor: json!({}),
        ..Default::default()
    };
    ingest::store(&pool, &source("submissions"), &d)
        .await
        .unwrap();
    let (id, slug) = project_of_candidate(&pool, &format!("{url}@{commit}")).await;
    assert_eq!((id, slug.as_str()), (mathlib_id, "mathlib"));
    assert_eq!(
        project(&pool, "mathlib").await.unwrap().2.as_deref(),
        Some(MATHLIB),
        "the project keeps the URL it was registered with"
    );
}

#[tokio::test]
async fn a_registered_name_held_by_another_repository_is_refused() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let d = Discovery {
        project: Some(mathlib()),
        cursor: json!({}),
        ..Default::default()
    };
    ingest::store(&pool, &source("mathlib"), &d).await.unwrap();
    let before = project(&pool, "mathlib").await.unwrap();
    let squat = Discovery {
        project: Some(
            ProjectInfo::registered(
                "mathlib",
                "Mathlib",
                Some("https://github.com/anyone/mathlib"),
            )
            .unwrap(),
        ),
        cursor: json!({}),
        ..Default::default()
    };
    let e = ingest::store(&pool, &source("other"), &squat)
        .await
        .unwrap_err();
    assert!(e.to_string().contains("mathlib"), "{e}");
    assert_eq!(project(&pool, "mathlib").await.unwrap(), before);
    assert!(ProjectInfo::registered("anyone.mathlib", "x", None).is_err());
}

#[tokio::test]
async fn two_workers_storing_one_new_repository_make_one_project() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let url = "https://github.com/someone/fresh";
    let mut tasks = Vec::new();
    for i in 0..8 {
        let pool = pool.clone();
        tasks.push(tokio::spawn(async move {
            let commit = format!("{i:x}").repeat(40)[..40].to_string();
            let f = ingest::git_repo::project_candidate("submissions", url, &commit, json!({}))
                .unwrap();
            let d = Discovery {
                candidates: vec![f],
                cursor: json!({}),
                ..Default::default()
            };
            ingest::store(&pool, &source("submissions"), &d)
                .await
                .unwrap();
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let n: i64 = sqlx::query_scalar("select count(*) from projects where repo_key = $1")
        .bind("github.com/someone/fresh")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(n, 1);
}
