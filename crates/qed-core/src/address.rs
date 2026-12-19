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
/// is a reserved name is written `@{name}` (ADR 0051), except `p` and `src`, which only QED's own
/// addresses start with and which are written as they are. [`address_of_path`] reads it back.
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

/// The first segment of an address, from the first (decoded) segment of a path that
/// [`project_path`] wrote; the inverse of its `@` rule. `None` when the segment cannot start a
/// project's path: a reserved name without `@` (other than `p` and `src`) is one of the site's
/// own routes, and `@` before a name that is not reserved, or before `p` or `src`, is never
/// written.
pub fn address_of_path(first_segment: &str) -> Option<&str> {
    let own = |s: &str| OWN_PREFIXES.contains(&s);
    match first_segment.strip_prefix('@') {
        Some(name) if crate::names::is_reserved(name) && !own(name) => Some(name),
        Some(_) => None,
        None if crate::names::is_reserved(first_segment) && !own(first_segment) => None,
        None => Some(first_segment),
    }
}

/// The path of the page of theorem `name` in the project at `address`.
pub fn theorem_path(address: &str, name: &str) -> String {
    format!("{}/{}", project_path(address), seg(name))
}

/// The fewest hex digits a run address has.
pub const RUN_DIGITS: usize = 8;

/// The path of a run's page: `/runs/` and the first 8 hex digits of its id. Two runs may share
/// them; that address then lists both ([`run_path_among`]).
pub fn run_path(id: Uuid) -> String {
    run_path_among(id, &[])
}

/// The path of run `id` among `alike`, the runs whose ids start with the same 8 hex digits: the
/// shortest prefix of at least 8 digits that none of the others starts with.
pub fn run_path_among(id: Uuid, alike: &[Uuid]) -> String {
    let hex = id.simple().to_string();
    let digits = alike
        .iter()
        .filter(|other| **other != id)
        .map(|other| {
            let shared = hex
                .bytes()
                .zip(other.simple().to_string().bytes())
                .take_while(|(a, b)| a == b)
                .count();
            shared + 1
        })
        .fold(RUN_DIGITS, usize::max)
        .min(hex.len());
    format!("/runs/{}", &hex[..digits])
}

/// The hex digits a run address names, in lower case: 8 to 32 of them, or a whole id with its
/// hyphens. `None` for anything else.
pub fn run_prefix(s: &str) -> Option<String> {
    let hex = match Uuid::parse_str(s) {
        Ok(id) if s.len() == 36 => id.simple().to_string(),
        _ => s.to_ascii_lowercase(),
    };
    ((RUN_DIGITS..=32).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hex)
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

    /// `address_of_path` undoes the `@` of `project_path` and rejects what it never writes.
    #[test]
    fn a_first_segment_reads_back_to_its_address() {
        for address in ["stubbi/x", "explore/x", "runs/x", "p/x", "src/gitlab.com/x"] {
            let path = project_path(address);
            let first = path[1..].split('/').next().unwrap();
            let owner = address.split('/').next().unwrap();
            assert_eq!(address_of_path(first), Some(owner), "{path}");
        }
        assert_eq!(address_of_path("explore"), None);
        assert_eq!(address_of_path("@stubbi"), None);
        assert_eq!(address_of_path("@p"), None);
        assert_eq!(address_of_path("@src"), None);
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
    fn a_run_path_grows_until_it_is_unique() {
        let id = Uuid::parse_str("d88c56c2-2f6f-4bf8-a475-a901e8673f15").unwrap();
        let near = Uuid::parse_str("d88c56c2-0000-4000-8000-000000000001").unwrap();
        let nearer = Uuid::parse_str("d88c56c2-2f60-4000-8000-000000000001").unwrap();
        assert_eq!(run_path_among(id, &[id]), "/runs/d88c56c2");
        assert_eq!(run_path_among(id, &[id, near]), "/runs/d88c56c22");
        assert_eq!(run_path_among(near, &[id, near]), "/runs/d88c56c20");
        assert_eq!(run_path_among(id, &[near, nearer]), "/runs/d88c56c22f6f");
    }

    #[test]
    fn a_run_prefix_is_eight_to_thirty_two_hex_digits() {
        assert_eq!(run_prefix("D88C56C2").as_deref(), Some("d88c56c2"));
        assert_eq!(
            run_prefix("d88c56c2-2f6f-4bf8-a475-a901e8673f15").as_deref(),
            Some("d88c56c22f6f4bf8a475a901e8673f15")
        );
        assert_eq!(run_prefix("d88c56c"), None);
        assert_eq!(run_prefix("d88c56c2-2f6f"), None);
        assert_eq!(run_prefix("zzzzzzzz"), None);
        assert_eq!(run_prefix(&"a".repeat(33)), None);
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
}
