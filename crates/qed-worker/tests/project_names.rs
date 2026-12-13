//! A repository's theorems land in its own project, or in the one the operator registered for it,
//! and nothing a submission brings can rename, repoint or join another project. Needs
//! `DATABASE_URL`; skipped without it.

use async_trait::async_trait;
use qed_worker::declared::{self, Repositories};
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

/// A submission of the repository at `url`, at its root.
fn candidate(url: &str, commit: &str) -> anyhow::Result<ingest::Found> {
    ingest::git_repo::project_candidate_at("submissions", url, commit, None, &[], json!({}))
}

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
        let f = candidate(url, &commit).unwrap();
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
    let f = candidate(url, &commit).unwrap();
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
            let f = candidate(url, &commit).unwrap();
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

#[tokio::test]
async fn a_declared_name_registers_the_repositorys_project() {
    let Some(pool) = pool().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let store = |lines: String| {
        let pool = pool.clone();
        async move {
            let adapter = Repositories::new(&declared::parse(&lines)?)?;
            let d = adapter.discover(&json!({}), None).await?;
            ingest::store(&pool, &adapter, &d).await
        }
    };
    let a = "a".repeat(40);
    store(format!("{MATHLIB} {a} v4.33.1-core XL name=Mathlib"))
        .await
        .unwrap();
    let (id, name, url) = project(&pool, "mathlib").await.unwrap();
    assert_eq!((name.as_str(), url.as_deref()), ("Mathlib", Some(MATHLIB)));
    assert_eq!(
        project_of_candidate(&pool, &format!("{MATHLIB}@{a}")).await,
        (id, "mathlib".to_string())
    );

    // A later commit, declared or submitted without the name, lands in the same project.
    let b = "b".repeat(40);
    store(format!("{MATHLIB} {b} v4.33.1-core XL"))
        .await
        .unwrap();
    assert_eq!(
        project_of_candidate(&pool, &format!("{MATHLIB}@{b}")).await,
        (id, "mathlib".to_string())
    );

    // Another repository cannot take the name.
    let e = store(format!(
        "https://github.com/anyone/mathlib {a} v4.33.1-core name=mathlib"
    ))
    .await
    .unwrap_err();
    assert!(e.to_string().contains("mathlib"), "{e}");
    assert_eq!(project(&pool, "mathlib").await.unwrap().0, id);
}
