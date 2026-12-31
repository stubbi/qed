//! The engine's database access: the job queue, candidates, runs and steps, sealed verifications,
//! the log and its heads, witness runs, and the "proved already?" lookup.
//!
//! Queries are checked by the integration tests against a real Postgres (`DATABASE_URL`); see
//! `docs/engine-status.md` for why they are not yet compile-time checked.

pub mod account_limits;
pub mod accounts;
#[cfg(test)]
mod address_tests;
pub mod avatars;
pub mod backup;
pub mod batch_publications;
pub mod checks;
pub mod dependency_base_capture;
pub mod dependency_evidence;
pub mod discussions;
pub mod export_checks;
pub mod follows;
pub mod indexnow;
pub mod jobs;
pub mod learn;
pub mod library_index;
pub mod library_replay;
pub mod library_requests;
pub mod log;
pub mod lookup;
pub mod modules;
pub mod native;
pub mod native_graph;
pub mod package_admission;
pub mod package_artifacts;
pub mod package_capture_retry;
pub mod private_dependencies;
pub mod profiles;
pub mod record;
pub mod refusals;
pub mod registry;
pub mod registry_entries;
#[cfg(test)]
mod roles;
pub mod runs;
pub mod settings;
pub mod signin;
pub mod slot_leases;
pub mod toolchains;
pub mod verification_batches;
pub mod witness;

use sqlx::postgres::{PgPool, PgPoolOptions};

/// Open a pool. `max` connections; every statement times out after `statement_timeout_ms`.
pub async fn connect(url: &str, max: u32, statement_timeout_ms: u64) -> anyhow::Result<PgPool> {
    let pool = PgPoolOptions::new()
        .max_connections(max)
        .acquire_timeout(std::time::Duration::from_secs(10))
        .after_connect(move |conn, _| {
            Box::pin(async move {
                sqlx::query(&format!("set statement_timeout = {statement_timeout_ms}"))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect(url)
        .await?;
    Ok(pool)
}

/// Apply the migrations in `migrations/`. A database that a later release migrated further still
/// starts this one: migrations are additive, and a rollback runs the previous binary against the
/// newer schema (docs/deployment.md).
pub async fn migrate(pool: &PgPool) -> anyhow::Result<()> {
    let mut m = sqlx::migrate!("../../migrations");
    m.set_ignore_missing(true);
    m.run(pool).await?;
    Ok(())
}

/// How often [`wait_for_schema`] looks again.
const SCHEMA_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// The versions of the migrations this binary embeds.
fn embedded_versions() -> Vec<i64> {
    sqlx::migrate!("../../migrations")
        .iter()
        .filter(|m| !m.migration_type.is_down_migration())
        .map(|m| m.version)
        .collect()
}

/// The versions in `want` that are not in `applied`, in order.
fn missing_versions(want: &[i64], applied: &[i64]) -> Vec<i64> {
    let applied: std::collections::HashSet<i64> = applied.iter().copied().collect();
    want.iter()
        .copied()
        .filter(|v| !applied.contains(v))
        .collect()
}

/// The versions recorded as applied. A database that was never migrated has no table yet.
async fn applied_versions(pool: &PgPool) -> anyhow::Result<Vec<i64>> {
    match sqlx::query_scalar("select version from _sqlx_migrations where success")
        .fetch_all(pool)
        .await
    {
        Ok(v) => Ok(v),
        Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("42P01") => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

/// Wait until every migration this binary embeds is recorded as applied. Services do not migrate:
/// `qed-worker migrate` does, as the database owner (docs/decisions/0016-database-roles.md). A
/// schema newer than the binary is fine, since a rollback runs an older binary on it (see
/// [`migrate`]). Looks every 2 seconds; after `max_wait` the error names the missing versions.
pub async fn wait_for_schema(pool: &PgPool, max_wait: std::time::Duration) -> anyhow::Result<()> {
    wait_for_versions(pool, &embedded_versions(), max_wait, SCHEMA_POLL).await
}

async fn wait_for_versions(
    pool: &PgPool,
    want: &[i64],
    max_wait: std::time::Duration,
    poll: std::time::Duration,
) -> anyhow::Result<()> {
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut logged = false;
    loop {
        let missing = applied_versions(pool)
            .await
            .map(|applied| missing_versions(want, &applied));
        let why = match missing {
            Ok(m) if m.is_empty() => return Ok(()),
            Ok(m) => format!(
                "the database lacks migrations {}",
                m.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
            ),
            Err(e) => format!("reading the applied migrations failed: {e:#}"),
        };
        if tokio::time::Instant::now() >= deadline {
            anyhow::bail!(
                "{why}, after waiting {} s. Run `qed-worker migrate` with the database owner's credentials, then start again",
                max_wait.as_secs()
            );
        }
        if !logged {
            tracing::info!(%why, "waiting for qed-worker migrate");
            logged = true;
        }
        tokio::time::sleep(poll).await;
    }
}

/// The advisory lock that serializes [`create_trgm`]; the test set-ups of qed-doi and qed-review
/// take the same one.
pub const EXTENSION_LOCK: i64 = 7340;

/// Create pg_trgm in `public` when it is missing, one caller at a time. Two concurrent
/// `create extension if not exists` on a database without it collide on pg_extension's unique
/// index; tests that set up schemas of one database in parallel call this first.
pub async fn create_trgm(pool: &PgPool) -> anyhow::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(EXTENSION_LOCK)
        .execute(&mut *tx)
        .await?;
    sqlx::query("create extension if not exists pg_trgm schema public")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(test)]
pub(crate) mod testdb {
    use super::*;

    /// Schemas older than this are left over from interrupted test runs and swept on set-up.
    const SCHEMA_MAX_AGE: u64 = 60 * 60;

    fn unix_secs() -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("the clock is after 1970")
            .as_secs()
    }

    /// When a test schema was made, from its `t_<unix_secs>_<uuid>` name.
    fn schema_created_at(name: &str) -> Option<u64> {
        let (secs, id) = name.strip_prefix("t_")?.split_once('_')?;
        if id.len() != 32 || !id.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        secs.parse().ok()
    }

    async fn sweep_old_schemas(admin: &PgPool) {
        let cutoff = unix_secs().saturating_sub(SCHEMA_MAX_AGE);
        let Ok(names) = sqlx::query_scalar::<_, String>(
            "select nspname from pg_namespace where nspname like 't\\_%'",
        )
        .fetch_all(admin)
        .await
        else {
            return;
        };
        for name in names {
            if schema_created_at(&name).is_some_and(|created| created < cutoff) {
                let _ = sqlx::query(&format!("drop schema if exists {name} cascade"))
                    .execute(admin)
                    .await;
            }
        }
    }

    async fn setup_schema(url: &str) -> String {
        let admin = connect(url, 2, 60_000)
            .await
            .expect("DATABASE_URL is set, so the database must answer");
        create_trgm(&admin).await.expect("create pg_trgm");
        sweep_old_schemas(&admin).await;
        let schema = format!("t_{}_{}", unix_secs(), uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("create schema {schema}"))
            .execute(&admin)
            .await
            .expect("create the test's schema");
        schema
    }

    fn schema_url(url: &str, schema: &str, public: bool) -> String {
        let search_path = if public {
            format!("{schema},public")
        } else {
            schema.to_string()
        };
        let sep = if url.contains('?') { '&' } else { '?' };
        format!("{url}{sep}options=-csearch_path%3D{search_path}")
    }

    async fn connect_schema(url: &str, schema: &str, public: bool) -> PgPool {
        connect(&schema_url(url, schema, public), 4, 60_000)
            .await
            .expect("connect to the test's schema")
    }

    /// A pool on a fresh schema of the database at `DATABASE_URL`, or `None` when it is not set
    /// (the test is skipped). A database that does not answer, or a migration that fails, fails the
    /// test instead of skipping it.
    pub async fn pool() -> Option<PgPool> {
        let url = std::env::var("DATABASE_URL").ok()?;
        Some(pool_at(&url).await)
    }

    /// A pool on a fresh schema of the database at `url`, with every migration applied.
    pub async fn pool_at(url: &str) -> PgPool {
        let schema = setup_schema(url).await;
        let migrations = connect_schema(url, &schema, true).await;
        migrate(&migrations)
            .await
            .expect("the migrations apply to a fresh schema");
        migrations.close().await;
        connect_schema(url, &schema, false).await
    }

    /// A pool on a fresh schema of the database at `url`, with no migration applied.
    pub async fn bare_pool_at(url: &str) -> PgPool {
        let schema = setup_schema(url).await;
        connect_schema(url, &schema, false).await
    }

    /// A pool on the schema of `pool` with `public` on the search path, for migrations whose
    /// trigram indexes name the extension's operator classes without a schema.
    pub(crate) async fn migration_pool(pool: &PgPool) -> PgPool {
        let schema: String = sqlx::query_scalar("select current_schema()")
            .fetch_one(pool)
            .await
            .expect("the test's schema");
        let options = (*pool.connect_options())
            .clone()
            .options([("search_path", format!("{schema},public"))]);
        PgPoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .expect("connect for migrations")
    }

    fn database_url(url: &str, name: &str) -> String {
        let mut u = url.to_string();
        let path_start = u.find("://").map(|i| i + 3).unwrap_or(0);
        let slash = u[path_start..]
            .find('/')
            .map(|i| i + path_start)
            .expect("a database in the URL");
        let end = u[slash..].find('?').map(|i| i + slash).unwrap_or(u.len());
        u.replace_range(slash..end, &format!("/{name}"));
        u
    }

    #[test]
    fn missing_versions_are_those_not_applied_in_order() {
        assert_eq!(
            missing_versions(&[1, 2, 101, 301], &[301, 1, 99999]),
            [2, 101]
        );
        assert!(missing_versions(&[1, 2], &[2, 1, 3]).is_empty());
        let embedded = embedded_versions();
        assert!(embedded.contains(&1) && embedded.contains(&401));
    }

    /// Two branches that pick the same number each pass alone and collide once both are in `main`:
    /// the database records one version per number, so the second file never applies.
    #[test]
    fn no_two_migrations_share_a_number() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../migrations");
        let mut seen = std::collections::HashMap::<u64, String>::new();
        for entry in std::fs::read_dir(&dir).expect("migrations/ is readable") {
            let name = entry.expect("a directory entry").file_name();
            let name = name.to_string_lossy().into_owned();
            let Some(number) = name.split('_').next().filter(|n| {
                name.ends_with(".sql") && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())
            }) else {
                continue;
            };
            // sqlx reads the prefix as a number, so 0441 and 441 are one version.
            let number: u64 = number.parse().expect("a numeric prefix");
            if let Some(other) = seen.insert(number, name.clone()) {
                panic!("migrations {other} and {name} share the number {number}");
            }
        }
        assert!(seen.len() > 50, "found {} migrations", seen.len());
    }

    /// A service waits for `qed-worker migrate` and, when the wait is over, names what is missing
    /// and what to run.
    #[tokio::test]
    async fn the_schema_is_ready_once_every_embedded_migration_is_applied() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pool = bare_pool_at(&url).await;
        let e = wait_for_schema(&pool, std::time::Duration::ZERO)
            .await
            .expect_err("a database never migrated is not ready");
        let msg = format!("{e:#}");
        assert!(
            msg.contains("lacks migrations 1, 2, 3, 4, 5, 6, 101")
                && msg.contains("qed-worker migrate"),
            "{msg}"
        );

        let migrations = migration_pool(&pool).await;
        migrate(&migrations).await.unwrap();
        migrations.close().await;
        wait_for_schema(&pool, std::time::Duration::ZERO)
            .await
            .expect("a migrated database is ready");

        sqlx::query("update _sqlx_migrations set success = false where version = 401")
            .execute(&pool)
            .await
            .unwrap();
        let e = wait_for_schema(&pool, std::time::Duration::ZERO)
            .await
            .expect_err("a failed migration is missing");
        assert!(format!("{e:#}").contains("lacks migrations 401,"), "{e:#}");

        // It is ready as soon as the migration is recorded, within one poll.
        let waiting = tokio::spawn({
            let pool = pool.clone();
            async move {
                wait_for_versions(
                    &pool,
                    &embedded_versions(),
                    std::time::Duration::from_secs(30),
                    std::time::Duration::from_millis(50),
                )
                .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        sqlx::query("update _sqlx_migrations set success = true where version = 401")
            .execute(&pool)
            .await
            .unwrap();
        waiting.await.unwrap().expect("ready once 401 is applied");

        // A newer schema, as after a rollback, is ready too.
        sqlx::query(
            "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
             values (99999, 'a later release', true, '\\x00', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        wait_for_schema(&pool, std::time::Duration::ZERO)
            .await
            .expect("a newer schema is ready");
    }

    #[tokio::test]
    async fn schemas_older_than_an_hour_are_swept() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let admin = connect(&url, 1, 60_000).await.expect("connect");
        let now = unix_secs();
        let old = format!(
            "t_{}_{}",
            now - 2 * SCHEMA_MAX_AGE,
            uuid::Uuid::new_v4().simple()
        );
        let recent = format!("t_{}_{}", now, uuid::Uuid::new_v4().simple());
        for schema in [&old, &recent] {
            sqlx::query(&format!("create schema {schema}"))
                .execute(&admin)
                .await
                .expect("create a schema");
        }
        let pool = bare_pool_at(&url).await;
        let own: String = sqlx::query_scalar("select current_schema()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let left: Vec<String> =
            sqlx::query_scalar("select nspname from pg_namespace where nspname = any($1)")
                .bind(vec![old.clone(), recent.clone()])
                .fetch_all(&admin)
                .await
                .unwrap();
        pool.close().await;
        for schema in [&recent, &own] {
            let _ = sqlx::query(&format!("drop schema if exists {schema} cascade"))
                .execute(&admin)
                .await;
        }
        assert!(!left.contains(&old), "old schema {old} was kept");
        assert!(left.contains(&recent), "recent schema {recent} was swept");
    }

    #[tokio::test]
    async fn a_migrated_public_schema_is_not_seen_by_a_fresh_test_schema() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let admin = connect(&url, 1, 60_000).await.expect("connect");
        let name = format!("qed_public_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("create database {name}"))
            .execute(&admin)
            .await
            .expect("create a database");
        let u = database_url(&url, &name);
        let public = connect(&u, 1, 60_000).await.expect("connect");
        migrate(&public).await.expect("migrate public");
        public.close().await;

        let pool = bare_pool_at(&u).await;
        let search_path: String = sqlx::query_scalar("show search_path")
            .fetch_one(&pool)
            .await
            .unwrap();
        let schema: String = sqlx::query_scalar("select current_schema()")
            .fetch_one(&pool)
            .await
            .unwrap();
        let ready = wait_for_schema(&pool, std::time::Duration::ZERO).await;
        pool.close().await;
        sqlx::query(&format!("drop database {name} with (force)"))
            .execute(&admin)
            .await
            .expect("drop the database");

        assert_eq!(search_path, schema, "the test's search_path reads public");
        let e = ready.expect_err("a fresh test schema is not migrated");
        let msg = format!("{e:#}");
        assert!(
            msg.contains("lacks migrations 1, 2, 3, 4, 5, 6, 101"),
            "{msg}"
        );
    }

    /// Tests set up their schemas in parallel, the first ones on a database that has no pg_trgm
    /// yet, as in CI. Run on a new database, so that the extension is missing.
    #[tokio::test]
    async fn many_test_schemas_set_up_at_once_on_a_new_database() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let admin = connect(&url, 1, 60_000).await.expect("connect");
        let name = format!("qed_race_{}", uuid::Uuid::new_v4().simple());
        sqlx::query(&format!("create database {name}"))
            .execute(&admin)
            .await
            .expect("create a database");
        let u = database_url(&url, &name);
        let tasks: Vec<_> = (0..16)
            .map(|_| {
                let u = u.clone();
                tokio::spawn(async move { pool_at(&u).await.close().await })
            })
            .collect();
        let mut failed = 0;
        for t in tasks {
            failed += usize::from(t.await.is_err());
        }
        sqlx::query(&format!("drop database {name} with (force)"))
            .execute(&admin)
            .await
            .expect("drop the database");
        assert_eq!(failed, 0, "{failed} of 16 set-ups failed");
    }

    /// Rolling back a release runs the older binary against a schema that a newer release
    /// migrated. The older binary must start: migrations are additive (docs/deployment.md).
    #[tokio::test]
    async fn a_database_migrated_by_a_later_release_still_starts() {
        let Some(pool) = pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query(
            "insert into _sqlx_migrations (version, description, success, checksum, execution_time)
             values (99999, 'a later release', true, '\\x00', 1)",
        )
        .execute(&pool)
        .await
        .unwrap();
        migrate(&pool)
            .await
            .expect("an unknown later migration does not stop the start");
    }
}
