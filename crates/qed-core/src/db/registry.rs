//! Sources, projects, environments, candidates, provenance and catalogue items.

use serde_json::Value;
use sqlx::{PgConnection, PgPool, Row};
use uuid::Uuid;

use crate::project::ProjectClaim;

pub async fn upsert_source(
    pool: &PgPool,
    id: &str,
    name: &str,
    kind: &str,
    url: Option<&str>,
    licence: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into sources (id, name, kind, url, licence) values ($1, $2, $3, $4, $5)
         on conflict (id) do update set name = excluded.name, kind = excluded.kind, url = excluded.url, licence = excluded.licence",
    )
    .bind(id)
    .bind(name)
    .bind(kind)
    .bind(url)
    .bind(licence)
    .execute(pool)
    .await?;
    Ok(())
}

/// The project a claim names, made when it does not exist yet. A repository's project is found by
/// the repository's key and never by its slug, and an existing row is never renamed or repointed:
/// a repository whose name looks like another project's gets a project of its own.
///
/// A new repository project takes [`crate::project::RepoId::slug`], or
/// [`crate::project::RepoId::longer_slug`] when another
/// project holds that. A registered name held by another repository is an error.
pub async fn ensure_project(
    conn: &mut PgConnection,
    source_id: &str,
    claim: &ProjectClaim,
) -> anyhow::Result<Uuid> {
    match claim {
        ProjectClaim::Repository { repo, url } => {
            if let Some(id) = project_by_key(conn, repo.key()).await? {
                return Ok(id);
            }
            for slug in [repo.slug().to_string(), repo.longer_slug()] {
                if let Some(id) = insert_project(
                    conn,
                    &slug,
                    source_id,
                    repo.display_name(),
                    Some(url),
                    Some(repo.key()),
                )
                .await?
                {
                    return Ok(id);
                }
                // Either another worker made this repository's project just now, or another
                // repository holds the slug.
                if let Some(id) = project_by_key(conn, repo.key()).await? {
                    return Ok(id);
                }
            }
            anyhow::bail!(
                "no free name for the project of {}: {} and {} belong to other projects",
                repo.key(),
                repo.slug(),
                repo.longer_slug()
            )
        }
        ProjectClaim::Registered { slug, name, repo } => {
            let key = repo.as_ref().map(|(r, _)| r.key());
            let url = repo.as_ref().map(|(_, u)| u.as_str());
            if let Some(k) = key
                && let Some(id) = project_by_key(conn, k).await?
            {
                // The repository has a project already; it keeps its name and its pages.
                sqlx::query("update projects set name = $2 where id = $1 and slug = $3")
                    .bind(id)
                    .bind(name)
                    .bind(slug)
                    .execute(&mut *conn)
                    .await?;
                return Ok(id);
            }
            if let Some(id) = insert_project(conn, slug, source_id, name, url, key).await? {
                return Ok(id);
            }
            let (id, held_by): (Uuid, Option<String>) =
                sqlx::query_as("select id, repo_key from projects where slug = $1")
                    .bind(slug)
                    .fetch_one(&mut *conn)
                    .await?;
            match (held_by.as_deref(), key) {
                (Some(h), Some(k)) if h == k => Ok(id),
                (None, None) => Ok(id),
                // A project the operator registered before projects had keys.
                (None, Some(k)) => {
                    sqlx::query("update projects set repo_key = $2, repo_url = coalesce(repo_url, $3) where id = $1 and repo_key is null")
                        .bind(id)
                        .bind(k)
                        .bind(url)
                        .execute(&mut *conn)
                        .await?;
                    Ok(id)
                }
                (Some(h), _) => anyhow::bail!(
                    "the project name {slug} belongs to the repository {h}; register {} under another name",
                    key.unwrap_or("this source")
                ),
            }
        }
    }
}

async fn project_by_key(conn: &mut PgConnection, key: &str) -> anyhow::Result<Option<Uuid>> {
    Ok(
        sqlx::query_scalar("select id from projects where repo_key = $1")
            .bind(key)
            .fetch_optional(&mut *conn)
            .await?,
    )
}

/// Insert a project, or nothing when its slug or its key is taken.
async fn insert_project(
    conn: &mut PgConnection,
    slug: &str,
    source_id: &str,
    name: &str,
    repo_url: Option<&str>,
    repo_key: Option<&str>,
) -> anyhow::Result<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "insert into projects (slug, source_id, name, repo_url, repo_key) values ($1, $2, $3, $4, $5)
         on conflict do nothing returning id",
    )
    .bind(slug)
    .bind(source_id)
    .bind(name)
    .bind(repo_url)
    .bind(repo_key)
    .fetch_optional(&mut *conn)
    .await?)
}

/// An environment and its measured kernel profile.
#[derive(Debug, Clone, Copy)]
pub struct EnvironmentRow<'a> {
    pub id: &'a str,
    pub toolchain: &'a str,
    pub packages: &'a Value,
    pub image_digest: Option<&'a str>,
    pub kernels: &'a Value,
    pub kernel_profile: &'a str,
    pub reference_sha256: &'a str,
}

/// Record an environment and its measured kernel profile.
pub async fn upsert_environment(pool: &PgPool, e: &EnvironmentRow<'_>) -> anyhow::Result<()> {
    let result = sqlx::query(
        "insert into environments (id, toolchain, packages, image_digest, kernels, kernel_profile, reference_sha256)
         values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (id) do update set kernels = excluded.kernels, kernel_profile = excluded.kernel_profile,
             reference_sha256 = excluded.reference_sha256, image_digest = coalesce(excluded.image_digest, environments.image_digest)
         where environments.toolchain = excluded.toolchain and environments.packages = excluded.packages",
    )
    .bind(e.id)
    .bind(e.toolchain)
    .bind(e.packages)
    .bind(e.image_digest)
    .bind(e.kernels)
    .bind(e.kernel_profile)
    .bind(e.reference_sha256)
    .execute(pool)
    .await?;
    anyhow::ensure!(
        result.rows_affected() == 1,
        "environment {} already identifies a different toolchain or package set; use a new ID",
        e.id
    );
    Ok(())
}

/// Store the result of an environment replay (its digest, result and roots) on the environment's
/// row. Returns false when no such environment is recorded yet.
pub async fn set_environment_replay(
    pool: &PgPool,
    id: &str,
    replay: &Value,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update environments set profile = jsonb_set(profile, '{replay}', $2) where id = $1",
    )
    .bind(id)
    .bind(replay)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What an adapter found: a candidate and what its source says about it.
#[derive(Debug, Clone)]
pub struct NewCandidate {
    pub source_id: String,
    pub external_id: String,
    pub kind: String,
    pub project_id: Option<Uuid>,
    /// The verification spec (see `qed_verify::spec::Spec`), plus whatever the adapter keeps.
    pub payload: Value,
    /// What the source claims (authors, models, its own verdict): provenance, never a verdict.
    pub provenance: Value,
}

/// Insert or update a candidate. A candidate whose payload changed is `new` again (its inputs
/// changed, so earlier runs do not cover it); an unchanged one keeps its state. Returns the id and
/// whether it needs a run.
pub async fn upsert_candidate(pool: &PgPool, c: &NewCandidate) -> anyhow::Result<(Uuid, bool)> {
    let mut tx = pool.begin().await?;
    let existing = sqlx::query("select id, payload, state from candidates where source_id = $1 and external_id = $2 for update")
        .bind(&c.source_id)
        .bind(&c.external_id)
        .fetch_optional(&mut *tx)
        .await?;
    let skip = c.payload["skip"].as_str();
    let disposition = if skip.is_some() { "skipped" } else { "new" };
    let (id, needs_run) = match existing {
        Some(r) => {
            let id: Uuid = r.try_get("id")?;
            let payload: Value = r.try_get("payload")?;
            let state: String = r.try_get("state")?;
            if payload != c.payload {
                sqlx::query("update candidates set payload = $2, state = $3, reason = $4, updated_at = now() where id = $1")
                    .bind(id)
                    .bind(&c.payload)
                    .bind(disposition)
                    .bind(skip)
                    .execute(&mut *tx)
                    .await?;
                (id, true)
            } else {
                (id, state == "new")
            }
        }
        None => {
            let r = sqlx::query(
                "insert into candidates (source_id, external_id, kind, project_id, payload, state, reason)
                 values ($1, $2, $3, $4, $5, $6, $7) returning id",
            )
            .bind(&c.source_id)
            .bind(&c.external_id)
            .bind(&c.kind)
            .bind(c.project_id)
            .bind(&c.payload)
            .bind(disposition)
            .bind(skip)
            .fetch_one(&mut *tx)
            .await?;
            (r.try_get("id")?, true)
        }
    };
    sqlx::query(
        "insert into provenance (candidate_id, source_id, claim) values ($1, $2, $3)
         on conflict (candidate_id, source_id) do update set claim = excluded.claim, fetched_at = now()",
    )
    .bind(id)
    .bind(&c.source_id)
    .bind(&c.provenance)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, needs_run && skip.is_none()))
}

/// Move a candidate along its lifecycle: new → queued → running → verified / failed / fault.
pub async fn set_candidate_state<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    id: Uuid,
    state: &str,
    reason: Option<&str>,
) -> anyhow::Result<()> {
    sqlx::query("update candidates set state = $2, reason = $3, updated_at = now() where id = $1")
        .bind(id)
        .bind(state)
        .bind(reason)
        .execute(exec)
        .await?;
    Ok(())
}

/// The inputs a verify job was queued to check. Generation zero covers jobs and records from
/// before input generations were introduced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CandidateInput {
    pub id: Uuid,
    pub generation: i64,
}

impl CandidateInput {
    pub fn initial(id: Uuid) -> Self {
        Self { id, generation: 0 }
    }
}

/// Lock the row that ingest updates so a projection can only change while its inputs are current.
pub(super) async fn lock_candidate_input(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    input: CandidateInput,
) -> anyhow::Result<(String, bool)> {
    Ok(sqlx::query_as(
        "select visibility, input_generation = $2 and state not in ('skipped', 'parked')
         from candidates where id = $1 for update",
    )
    .bind(input.id)
    .bind(input.generation)
    .fetch_one(&mut **tx)
    .await?)
}

/// The environment of the latest QED pass for these inputs. A check in another environment adds
/// evidence without moving the current listing.
pub async fn pass_environment<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    input: CandidateInput,
) -> anyhow::Result<Option<String>> {
    Ok(sqlx::query_scalar(
        "select environment_id from verifications
         where candidate_id = $1 and candidate_input_generation = $2
           and result = 'pass' and runner = 'qed' and environment_id is not null
         order by finished_at desc limit 1",
    )
    .bind(input.id)
    .bind(input.generation)
    .fetch_optional(exec)
    .await?)
}

/// Whether QED's own runs already gave these inputs a verdict, pass or fail. A later run of them
/// re-checks QED's build, so it compiles every module from source (ADR 0023).
pub async fn has_verdict(pool: &PgPool, input: CandidateInput) -> anyhow::Result<bool> {
    Ok(sqlx::query_scalar(
        "select exists (select 1 from verifications
                        where candidate_id = $1 and candidate_input_generation = $2
                          and runner = 'qed' and result in ('pass', 'fail'))",
    )
    .bind(input.id)
    .bind(input.generation)
    .fetch_one(pool)
    .await?)
}

/// Start a run if these inputs are still runnable. `None` means the job was superseded or its
/// candidate is skipped or parked. Otherwise return whether the run is in another environment.
pub async fn begin_run(
    pool: &PgPool,
    input: CandidateInput,
    environment: &str,
) -> anyhow::Result<Option<bool>> {
    let mut tx = pool.begin().await?;
    let (_, current) = lock_candidate_input(&mut tx, input).await?;
    if !current {
        return Ok(None);
    }
    let elsewhere = pass_environment(&mut *tx, input)
        .await?
        .is_some_and(|e| e != environment);
    if !elsewhere {
        set_candidate_state(&mut *tx, input.id, "running", None).await?;
    }
    tx.commit().await?;
    Ok(Some(elsewhere))
}

pub async fn skip_candidate_input(
    pool: &PgPool,
    input: CandidateInput,
    reason: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "update candidates set state = 'skipped', reason = $3, updated_at = now()
         where id = $1 and input_generation = $2 and state not in ('skipped', 'parked')",
    )
    .bind(input.id)
    .bind(input.generation)
    .bind(reason)
    .execute(pool)
    .await?;
    Ok(())
}

/// Up to `size` candidates a listed theorem rests on, at random, each with the environment its
/// listing rests on, where the daily sample re-checks it.
pub async fn sample_candidates(pool: &PgPool, size: i64) -> anyhow::Result<Vec<(Uuid, String)>> {
    let rows = sqlx::query(
        "select c.id, v.environment_id from candidates c
         join lateral (select v.environment_id from theorems t
                       join verifications v on v.id = t.latest_verification_id
                       where v.candidate_id = c.id and v.candidate_input_generation = c.input_generation
                         and t.status in ('verified', 'conditional')
                         and v.environment_id is not null
                       limit 1) v on true
         where c.state = 'verified'
         order by random() limit $1",
    )
    .bind(size)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| Ok((r.try_get("id")?, r.try_get("environment_id")?)))
        .collect()
}

#[derive(sqlx::FromRow)]
pub struct Candidate {
    pub external_id: String,
    pub project_id: Option<Uuid>,
    pub payload: Value,
    pub state: String,
    pub input_generation: i64,
}

pub async fn candidate(pool: &PgPool, id: Uuid) -> anyhow::Result<Candidate> {
    Ok(sqlx::query_as(
        "select external_id, project_id, payload, state, input_generation from candidates where id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await?)
}

/// An entry of a source's catalogue: a problem, a section, a statement. It is a description, never a
/// verdict.
#[derive(Debug, Clone, Copy)]
pub struct CatalogueRow<'a> {
    pub external_id: &'a str,
    pub kind: &'a str,
    pub parent: Option<&'a str>,
    pub title: Option<&'a str>,
    pub data: &'a Value,
    pub content_sha256: Option<&'a str>,
}

pub async fn upsert_catalogue_item(
    pool: &PgPool,
    source_id: &str,
    c: &CatalogueRow<'_>,
) -> anyhow::Result<()> {
    sqlx::query(
        "insert into catalogue_items (source_id, external_id, kind, parent_external_id, title, data, content_sha256)
         values ($1, $2, $3, $4, $5, $6, $7)
         on conflict (source_id, external_id) do update set kind = excluded.kind, parent_external_id = excluded.parent_external_id,
             title = excluded.title, data = excluded.data, content_sha256 = excluded.content_sha256, updated_at = now()",
    )
    .bind(source_id)
    .bind(c.external_id)
    .bind(c.kind)
    .bind(c.parent)
    .bind(c.title)
    .bind(c.data)
    .bind(c.content_sha256)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn cursor(pool: &PgPool, source_id: &str) -> anyhow::Result<Value> {
    let r = sqlx::query("select cursor from source_cursors where source_id = $1")
        .bind(source_id)
        .fetch_optional(pool)
        .await?;
    Ok(match r {
        Some(r) => r.try_get("cursor")?,
        None => Value::Object(Default::default()),
    })
}

pub async fn set_cursor(pool: &PgPool, source_id: &str, cursor: &Value) -> anyhow::Result<()> {
    sqlx::query(
        "insert into source_cursors (source_id, cursor) values ($1, $2)
         on conflict (source_id) do update set cursor = excluded.cursor, updated_at = now()",
    )
    .bind(source_id)
    .bind(cursor)
    .execute(pool)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::RepoId;

    const MIGRATION: &str = include_str!("../../../../migrations/0004_engine_project_identity.sql");

    /// Projects made before migration 0004 get the key `RepoId` would give their URL, and the
    /// older of two projects of one repository keeps it.
    #[tokio::test]
    async fn the_migration_keys_old_projects_as_repo_id_does() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        let urls = [
            (
                "a",
                Some("https://github.com/Leanprover-Community/Mathlib4.git/"),
            ),
            ("b", Some("https://github.com/anyone/mathlib")),
            (
                "c",
                Some("https://github.com/leanprover-community/mathlib4"),
            ),
            ("d", Some("https://gitlab.com/a/b")),
            ("e", Some("/home/x/demo")),
            ("f", None),
        ];
        for (i, (slug, url)) in urls.iter().enumerate() {
            sqlx::query("insert into projects (slug, source_id, name, repo_url, created_at) values ($1, 's', $1, $2, now() + make_interval(secs => $3))")
                .bind(slug)
                .bind(url)
                .bind(i as f64)
                .execute(&pool)
                .await
                .unwrap();
        }
        let update = &MIGRATION[MIGRATION.find("update projects").unwrap()..];
        sqlx::raw_sql(update).execute(&pool).await.unwrap();
        let keys: Vec<(String, Option<String>)> =
            sqlx::query_as("select slug, repo_key from projects order by slug")
                .fetch_all(&pool)
                .await
                .unwrap();
        let rust = |u: &str| RepoId::parse(u).unwrap().key().to_string();
        assert_eq!(
            keys,
            vec![
                ("a".into(), Some(rust(urls[0].1.unwrap()))),
                ("b".into(), Some(rust(urls[1].1.unwrap()))),
                ("c".into(), None),
                ("d".into(), None),
                ("e".into(), None),
                ("f".into(), None),
            ]
        );
    }

    #[tokio::test]
    async fn an_environment_id_cannot_change_its_toolchain_or_packages() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let packages = serde_json::json!({"library": "a".repeat(40)});
        let different = serde_json::json!({"library": "b".repeat(40)});
        let kernels = serde_json::json!([]);
        let row = EnvironmentRow {
            id: "test-library",
            toolchain: "leanprover/lean4:v4.33.1",
            packages: &packages,
            image_digest: Some("sha256:first"),
            kernels: &kernels,
            kernel_profile: "p",
            reference_sha256: "r",
        };
        upsert_environment(&pool, &row).await.unwrap();
        upsert_environment(
            &pool,
            &EnvironmentRow {
                image_digest: Some("sha256:new"),
                ..row
            },
        )
        .await
        .unwrap();
        assert!(
            upsert_environment(
                &pool,
                &EnvironmentRow {
                    packages: &different,
                    ..row
                }
            )
            .await
            .is_err()
        );
        assert!(
            upsert_environment(
                &pool,
                &EnvironmentRow {
                    toolchain: "leanprover/lean4:v4.36.0",
                    ..row
                }
            )
            .await
            .is_err()
        );
        let actual: (String, serde_json::Value, Option<String>) = sqlx::query_as(
            "select toolchain, packages, image_digest from environments where id = $1",
        )
        .bind(row.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            actual,
            (
                row.toolchain.to_string(),
                packages,
                Some("sha256:new".into())
            )
        );
    }

    /// A database that applied the site's and trust's migrations (0101 to 0202) before 0004
    /// existed takes 0004 on the next start.
    #[tokio::test]
    async fn a_database_migrated_before_0004_takes_it() {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pool = crate::db::testdb::bare_pool_at(&url).await;
        // Reproduce the actual old migration set instead of removing a column
        // from today's schema (later migrations may legitimately depend on it).
        let mut old = sqlx::migrate!("../../migrations");
        old.migrations = std::borrow::Cow::Owned(
            old.iter()
                .filter(|m| m.version <= 202 && m.version != 4)
                .cloned()
                .collect(),
        );
        old.run(&pool).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        let n: i64 = sqlx::query_scalar(
            "select count(*) from information_schema.columns where table_name = 'projects' and column_name = 'repo_key' and table_schema = current_schema()",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn a_new_repository_whose_name_is_taken_gets_the_longer_name() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let mut c = pool.acquire().await.unwrap();
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&mut *c)
            .await
            .unwrap();
        let claim = ProjectClaim::repository("https://github.com/anyone/mathlib").unwrap();
        let ProjectClaim::Repository { repo, .. } = &claim else {
            unreachable!()
        };
        // A project without a key holds the name, as one made by hand might.
        sqlx::query(
            "insert into projects (slug, source_id, name) values ('anyone.mathlib', 's', 'held')",
        )
        .execute(&mut *c)
        .await
        .unwrap();
        let id = ensure_project(&mut c, "s", &claim).await.unwrap();
        let (slug, name): (String, String) =
            sqlx::query_as("select slug, name from projects where id = $1")
                .bind(id)
                .fetch_one(&mut *c)
                .await
                .unwrap();
        assert_eq!(
            (slug, name.as_str()),
            (repo.longer_slug(), "anyone/mathlib")
        );
        let held: String =
            sqlx::query_scalar("select name from projects where slug = 'anyone.mathlib'")
                .fetch_one(&mut *c)
                .await
                .unwrap();
        assert_eq!(held, "held");
        assert_eq!(ensure_project(&mut c, "s", &claim).await.unwrap(), id);
    }
}
