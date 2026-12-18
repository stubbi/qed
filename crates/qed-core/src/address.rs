//! The page paths of projects, theorems and runs, built from a project's address.
//!
//! A project's address (`projects.address`) is set by the database when the project is written
//! (`migrations/0434_project_addresses.sql`): `owner/repo` for a GitHub repository,
//! `owner/repo/dir` for a Lake project in one of its directories, `handle/project` for a QED
//! project, `src/host/path` for other hosts and `p/slug` for the rest. Every path the site
//! links to is built here, so that the address has one encoding.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use uuid::Uuid;

/// Characters kept as they are in a path segment. Everything else, `'` and non-ASCII included,
/// is percent-encoded, so a Lean name is always one unambiguous segment.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

/// First segments of addresses that QED itself gives: the fallback `p/{slug}` and other hosts'
/// `src/{host}/…`. No owner address starts with them (the migration sees to that), so they are
/// written without the `@` that other reserved names get.
const OWN_PREFIXES: &[&str] = &["p", "src"];

/// Percent-encode one path segment.
pub fn seg(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

/// The path of a project's page: `/` and its address, each segment encoded. A first segment that
/// is a reserved name is written `@{name}` (ADR 0051).
pub fn project_path(address: &str) -> String {
    let mut path = String::with_capacity(address.len() + 2);
    for (i, part) in address.split('/').enumerate() {
        path.push('/');
        if i == 0 && crate::names::is_reserved(part) && !OWN_PREFIXES.contains(&part) {
            path.push('@');
        }
        path.push_str(&seg(part));
    }
    path
}

/// The path of the page of theorem `name` in the project at `address`.
pub fn theorem_path(address: &str, name: &str) -> String {
    format!("{}/{}", project_path(address), seg(name))
}

/// The path of a run's page: `/runs/` and the first 8 hex digits of its id.
pub fn run_path(id: Uuid) -> String {
    let hex = id.simple().to_string();
    format!("/runs/{}", &hex[..8])
}

/// The path of the list of a project's runs.
pub fn project_runs_path(address: &str) -> String {
    format!("{}/-/runs", project_path(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_path_is_its_address() {
        assert_eq!(project_path("stubbi/qed-examples"), "/stubbi/qed-examples");
        assert_eq!(
            project_path("stubbi/qed-examples/registry-final"),
            "/stubbi/qed-examples/registry-final"
        );
    }

    #[test]
    fn a_reserved_owner_is_written_with_an_at() {
        assert_eq!(project_path("explore/x"), "/@explore/x");
        assert_eq!(project_path("Settings/x"), "/@Settings/x");
        assert_eq!(project_path("runs/x"), "/@runs/x");
    }

    #[test]
    fn qeds_own_prefixes_stay_as_they_are() {
        assert_eq!(project_path("p/mathlib"), "/p/mathlib");
        assert_eq!(
            project_path("src/gitlab.com/group/repo"),
            "/src/gitlab.com/group/repo"
        );
    }

    #[test]
    fn segments_are_encoded() {
        assert_eq!(project_path("p/~stubbi.demo"), "/p/~stubbi.demo");
        assert_eq!(project_path("a b/c"), "/a%20b/c");
    }

    #[test]
    fn a_theorem_path_adds_the_name() {
        assert_eq!(
            theorem_path("stubbi/qed-examples/registry-final", "total_swap_shift"),
            "/stubbi/qed-examples/registry-final/total_swap_shift"
        );
        assert_eq!(
            theorem_path("leanprover-community/mathlib4", "Nat.Prime.two_le"),
            "/leanprover-community/mathlib4/Nat.Prime.two_le"
        );
    }

    /// Names are encoded as `/t/` addresses encode them: one segment, dots kept, the rest escaped.
    #[test]
    fn a_theorem_name_is_one_encoded_segment() {
        assert_eq!(
            theorem_path("a/b", "foo bar«x/y»'"),
            "/a/b/foo%20bar%C2%ABx%2Fy%C2%BB%27"
        );
        assert_eq!(seg("«x»"), "%C2%ABx%C2%BB");
    }

    #[test]
    fn a_run_path_uses_eight_hex_digits() {
        let id = Uuid::parse_str("d88c56c2-2f6f-4bf8-a475-a901e8673f15").unwrap();
        assert_eq!(run_path(id), "/runs/d88c56c2");
    }

    #[test]
    fn a_project_runs_path_is_under_the_dash() {
        assert_eq!(project_runs_path("stubbi/qed"), "/stubbi/qed/-/runs");
        assert_eq!(project_runs_path("explore/x"), "/@explore/x/-/runs");
    }
}

#[cfg(all(test, feature = "db"))]
mod db_tests {
    use sqlx::PgPool;
    use uuid::Uuid;

    const MIGRATION: &str = include_str!("../../../migrations/0434_project_addresses.sql");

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
        sqlx::query_as("select slug, address from projects order by slug")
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
        let rows: [Row; 11] = [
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
        ];
        for (slug, key, url, owner) in rows {
            project(&pool, slug, key, url, owner).await;
        }
        let want: Vec<(String, String)> = [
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
            "select slug, address from projects where slug in ('gitlab', 'mathlib') order by slug",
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

        let taken =
            sqlx::query("update projects set address = 'alice/demo' where slug = 'mathlib'")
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
        let start = MIGRATION.find("-- Backfill").unwrap();
        let end = MIGRATION.find("-- Constraints").unwrap();
        sqlx::raw_sql(&MIGRATION[start..end])
            .execute(&pool)
            .await
            .unwrap();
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
}
