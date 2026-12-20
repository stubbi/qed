//! Database tests of `crate::address`: the trigger and backfill of `projects.address`. They live
//! under `db`, which the verifier image never builds.

use sqlx::PgPool;
use uuid::Uuid;

const MIGRATION: &str = include_str!("../../../../migrations/0447_project_addresses.sql");

/// A project to write: slug, `repo_key`, `repo_url` and owner.
type Row<'a> = (&'a str, Option<&'a str>, Option<&'a str>, Option<Uuid>);

async fn identity(pool: &PgPool, handle: &str) -> Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $1) returning id",
    )
    .bind(handle)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn project(
    pool: &PgPool,
    slug: &str,
    repo_key: Option<&str>,
    repo_url: Option<&str>,
    owner: Option<Uuid>,
) {
    sqlx::query(
        "insert into projects (slug, source_id, name, repo_key, repo_url, owner_id)
         values ($1, 's', $1, $2, $3, $4)",
    )
    .bind(slug)
    .bind(repo_key)
    .bind(repo_url)
    .bind(owner)
    .execute(pool)
    .await
    .unwrap();
}

async fn addresses(pool: &PgPool) -> Vec<(String, String)> {
    sqlx::query_as("select slug, address from projects order by slug collate \"C\"")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn setup() -> Option<PgPool> {
    let pool = crate::db::testdb::pool().await?;
    sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
        .execute(&pool)
        .await
        .unwrap();
    Some(pool)
}

/// One project of each kind the rule names, written after the migration: the trigger gives
/// each its address, and a QED project whose `handle/project` a GitHub repository holds
/// already gets `p/{slug}`.
#[tokio::test]
async fn every_kind_of_project_gets_its_address() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let stubbi = identity(&pool, "qed:stubbi").await;
    let github = identity(&pool, "github:someone").await;
    let rows: [Row; 13] = [
        (
            "stubbi.qed-examples",
            Some("github.com/stubbi/qed-examples"),
            None,
            None,
        ),
        (
            "github-dir",
            Some("github.com/stubbi/qed-examples//registry-final"),
            None,
            Some(github),
        ),
        ("gitlab", Some("gitlab.com/group/sub/repo"), None, None),
        ("gitlab-dir", Some("gitlab.com/group/repo//a/b"), None, None),
        ("github-deep", Some("github.com/a/b/c"), None, None),
        ("p.x", Some("github.com/p/x"), None, None),
        ("local-demo", Some("file:/home/x/demo"), None, Some(alice)),
        ("~alice.demo", None, None, Some(alice)),
        (
            "mathlib",
            None,
            Some("https://github.com/Leanprover-Community/Mathlib4.git"),
            None,
        ),
        ("left-to-solve", None, None, Some(github)),
        ("~stubbi.qed-examples", None, None, Some(stubbi)),
        ("dash-dir", Some("github.com/o/r//-"), None, None),
        ("dash-repo", Some("github.com/o/-"), None, None),
    ];
    for (slug, key, url, owner) in rows {
        project(&pool, slug, key, url, owner).await;
    }
    let want: Vec<(String, String)> = [
        ("dash-dir", "p/dash-dir"),
        ("dash-repo", "p/dash-repo"),
        ("github-deep", "src/github.com/a/b/c"),
        ("github-dir", "stubbi/qed-examples/registry-final"),
        ("gitlab", "src/gitlab.com/group/sub/repo"),
        ("gitlab-dir", "src/gitlab.com/group/repo/a/b"),
        ("left-to-solve", "p/left-to-solve"),
        ("local-demo", "p/local-demo"),
        ("mathlib", "leanprover-community/mathlib4"),
        ("p.x", "src/github.com/p/x"),
        ("stubbi.qed-examples", "stubbi/qed-examples"),
        ("~alice.demo", "alice/demo"),
        ("~stubbi.qed-examples", "p/~stubbi.qed-examples"),
    ]
    .iter()
    .map(|(s, a)| (s.to_string(), a.to_string()))
    .collect();
    assert_eq!(addresses(&pool).await, want);

    // A changed key moves the address; a change elsewhere keeps it.
    sqlx::query("update projects set repo_key = 'github.com/alice/new' where slug = 'gitlab'")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("update projects set name = 'other' where slug = 'mathlib'")
        .execute(&pool)
        .await
        .unwrap();
    let now: Vec<(String, String)> = sqlx::query_as(
        "select slug, address from projects where slug in ('gitlab', 'mathlib') order by slug collate \"C\"",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        now,
        [
            ("gitlab".to_string(), "alice/new".to_string()),
            (
                "mathlib".to_string(),
                "leanprover-community/mathlib4".to_string()
            ),
        ]
    );

    let taken = sqlx::query("update projects set address = 'alice/demo' where slug = 'mathlib'")
        .execute(&pool)
        .await
        .expect_err("two projects cannot hold one address");
    assert!(taken.to_string().contains("projects_address"), "{taken}");
}

/// Two writers that compute one address at once: the second waits for the first to commit
/// and falls back to `p/{slug}`, instead of failing on the unique index.
#[tokio::test]
async fn concurrent_writers_of_one_address_both_succeed() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    // Advisory locks span the database, so a key of its own keeps parallel tests apart.
    let name = Uuid::new_v4().simple().to_string();
    let key = format!("github.com/race/{name}");
    let mut first = pool.begin().await.unwrap();
    sqlx::query(
        "insert into projects (slug, source_id, name, repo_key) values ('first', 's', 'first', $1)",
    )
    .bind(&key)
    .execute(&mut *first)
    .await
    .unwrap();
    // A registered project whose repository URL names the same address.
    let second = tokio::spawn({
        let pool = pool.clone();
        let url = format!("https://github.com/race/{name}");
        async move { project(&pool, "second", None, Some(&url), None).await }
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second writer waits for the first"
    );
    first.commit().await.unwrap();
    second.await.unwrap();
    let want: Vec<(String, String)> = vec![
        ("first".to_string(), format!("race/{name}")),
        ("second".to_string(), "p/second".to_string()),
    ];
    assert_eq!(addresses(&pool).await, want);
}

/// The site writes projects as `qed_web_access`, so the trigger runs with its privileges and
/// must read `identities` and `projects` (granted by 0401).
#[tokio::test]
async fn the_site_role_can_write_a_project() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let alice = identity(&pool, "qed:alice").await;
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("set local role qed_web_access")
        .execute(&mut *tx)
        .await
        .unwrap();
    let address: String = sqlx::query_scalar(
        "insert into projects (slug, source_id, name, owner_id) values ('~alice.demo', 's', 'demo', $1)
         returning address",
    )
    .bind(alice)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    assert_eq!(address, "alice/demo");
}

/// The backfill section of the migration, as it runs at start.
fn backfill_sql() -> &'static str {
    let start = MIGRATION.find("-- Backfill").unwrap();
    let end = MIGRATION.find("-- Constraints").unwrap();
    &MIGRATION[start..end]
}

/// 5,000 projects written before the migration: the backfill is one statement, takes no
/// advisory lock, finishes in well under a second here, and ranks each address's claimants
/// as documented.
#[tokio::test]
async fn the_backfill_is_set_based() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let o1 = identity(&pool, "qed:o1").await;
    sqlx::query("alter table projects disable trigger projects_address")
        .execute(&pool)
        .await
        .unwrap();
    // 2,000 repositories `o{i}/r`; 1,499 older registered projects whose URL names the same
    // repository; one account project that names `o1/r`; 1,498 plain projects; and two
    // registered projects of one repository, the older of which keeps it.
    sqlx::raw_sql(
        "insert into projects (slug, source_id, name, repo_key, address, created_at)
         select 'g' || i, 's', 'g', 'github.com/o' || i || '/r', 'before-g' || i, now()
         from generate_series(1, 2000) i;
         insert into projects (slug, source_id, name, repo_url, address, created_at)
         select 'u' || i, 's', 'u', 'https://github.com/o' || i || '/r', 'before-u' || i,
                now() - interval '1 day'
         from generate_series(1, 1499) i;
         insert into projects (slug, source_id, name, address, created_at)
         select 'n' || i, 's', 'n', 'before-n' || i, now()
         from generate_series(1, 1498) i;
         insert into projects (slug, source_id, name, repo_url, address, created_at) values
             ('solo-new', 's', 's', 'https://github.com/solo/x', 'before-solo-new', now()),
             ('solo-old', 's', 's', 'https://github.com/solo/x', 'before-solo-old',
              now() - interval '1 day');",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into projects (slug, source_id, name, owner_id, address)
         values ('~o1.r', 's', 'r', $1, 'before-o1')",
    )
    .bind(o1)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("alter table projects enable trigger projects_address")
        .execute(&pool)
        .await
        .unwrap();

    let mut tx = pool.begin().await.unwrap();
    let started = std::time::Instant::now();
    sqlx::raw_sql(backfill_sql())
        .execute(&mut *tx)
        .await
        .unwrap();
    let took = started.elapsed();
    let locks: i64 = sqlx::query_scalar(
        "select count(*) from pg_locks where locktype = 'advisory' and pid = pg_backend_pid()",
    )
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    eprintln!("backfill of 5,000 projects: {took:?}");
    assert_eq!(locks, 0, "the backfill takes no advisory lock");
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");

    let count = |sql: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(sql)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(count("select count(*) from projects").await, 5000);
    assert_eq!(
        count("select count(distinct address) from projects").await,
        5000
    );
    assert_eq!(
        count("select count(*) from projects where address like 'p/%'").await,
        1499 + 1498 + 1 + 1
    );
    let pick = |slug: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>("select address from projects where slug = $1")
                .bind(slug)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    assert_eq!(pick("g1").await, "o1/r");
    assert_eq!(pick("u1").await, "p/u1");
    assert_eq!(pick("~o1.r").await, "p/~o1.r");
    assert_eq!(pick("solo-old").await, "solo/x");
    assert_eq!(pick("solo-new").await, "p/solo-new");
}

/// Rows written before the migration: the backfill gives a GitHub repository its address even
/// when a QED project with the same `handle/project` is older (ADR 0013).
#[tokio::test]
async fn the_backfill_lets_the_github_owner_win() {
    let Some(pool) = setup().await else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let stubbi = identity(&pool, "qed:stubbi").await;
    sqlx::query("alter table projects disable trigger projects_address")
        .execute(&pool)
        .await
        .unwrap();
    for (slug, key, url, owner) in [
        ("~stubbi.qed-examples", None, None, Some(stubbi)),
        (
            "anyone",
            None,
            Some("https://github.com/stubbi/qed-examples"),
            None,
        ),
        (
            "stubbi.qed-examples",
            Some("github.com/stubbi/qed-examples"),
            None,
            None,
        ),
        (
            "mathlib",
            None,
            Some("https://github.com/leanprover-community/mathlib4/"),
            None,
        ),
    ] {
        sqlx::query(
            "insert into projects (slug, source_id, name, repo_key, repo_url, owner_id, address)
             values ($1, 's', $1, $2, $3, $4, 'before-' || $1)",
        )
        .bind(slug)
        .bind(key)
        .bind(url)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("alter table projects enable trigger projects_address")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::raw_sql(backfill_sql()).execute(&pool).await.unwrap();
    let want: Vec<(String, String)> = [
        ("anyone", "p/anyone"),
        ("mathlib", "leanprover-community/mathlib4"),
        ("stubbi.qed-examples", "stubbi/qed-examples"),
        ("~stubbi.qed-examples", "p/~stubbi.qed-examples"),
    ]
    .iter()
    .map(|(s, a)| (s.to_string(), a.to_string()))
    .collect();
    assert_eq!(addresses(&pool).await, want);
}
