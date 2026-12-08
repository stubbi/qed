//! Module records (ADR 0023): what the worker records from a run, and the one lookup that the API,
//! MCP and the worker's own runs read through.
//!
//! A record is seen by everyone when its verification is public, and only by the identity that
//! requested it when the verification is private. A lookup that finds nothing it may see answers
//! as if there were nothing, so a private record's existence does not leak.

use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{FromRow, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::module::{KeyInputs, MAX_COMPILED_BYTES};

/// A module record as a reader sees it, with the verification behind it.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct Record {
    pub key: String,
    pub environment_id: String,
    /// The environment's library image, or empty when it has none.
    pub environment_image: String,
    pub module: String,
    pub source_sha256: String,
    pub lean_sha256: String,
    pub imports: Vec<String>,
    pub compiled_sha256: String,
    pub compiled_bytes: i64,
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub step: String,
    pub status: String,
    pub visibility: String,
    /// The result of the verification that recorded it. Its counted kernels accepted the module
    /// whatever the result: a run can fail on the solution after its kernels accepted the
    /// statement modules.
    pub verification_result: String,
    /// When the run behind it finished.
    pub finished_at: DateTime<Utc>,
    /// For a private record from a verification batch (ADR 0017): the batch and its item, whose
    /// evidence the owner's credential reads.
    pub batch_id: Option<Uuid>,
    pub batch_item: Option<Uuid>,
}

/// What a lookup asks for: a key, or the inputs a key is made from. Inputs without
/// `lean_sha256` or `environment_image` match a record of any `lean` build or library image of the
/// environment, the newest first.
#[derive(Debug, Clone)]
pub enum Lookup<'a> {
    Key(&'a str),
    /// One immutable record rather than whichever record is preferred for the key today.
    KeyVerification {
        key: &'a str,
        verification_id: Uuid,
    },
    Inputs {
        environment: &'a str,
        module: &'a str,
        source_sha256: &'a str,
        imports: &'a [String],
        lean_sha256: Option<&'a str>,
        environment_image: Option<&'a str>,
    },
}

const COLUMNS: &str =
    "m.key, m.environment_id, m.environment_image, m.module, m.source_sha256, m.lean_sha256,
     m.imports, m.compiled_sha256, m.compiled_bytes, m.verification_id, m.attestation_sha256, m.step,
     m.status, m.visibility, v.result as verification_result, v.finished_at,
     i.batch_id, i.candidate_id as batch_item
     from matched_modules m join verifications v on v.id = m.verification_id
     left join verification_batch_items i
       on i.candidate_id = v.candidate_id and m.visibility = 'private'";

/// Limit each ownership range before joining the evidence. Otherwise a query for shared inputs
/// can read every private record of those inputs, even when the caller owns none of them.
fn lookup_sql(predicate: &str, owner_parameter: u8, order: &str) -> String {
    format!(
        "with matched_modules as (
             (select * from module_records m where {predicate} and m.owner_id is null
              order by m.created_at {order} limit 1)
             union all
             (select * from module_records m where {predicate} and m.owner_id = ${owner_parameter}
              order by m.created_at {order} limit 1)
         )
         select {COLUMNS}
         order by m.owner_id is not null, m.created_at {order} limit 1"
    )
}

fn key_sql() -> String {
    lookup_sql("m.key = $1", 2, "asc")
}

fn inputs_sql() -> String {
    lookup_sql(
        "m.environment_id = $1 and m.source_sha256 = $2 and m.module = $3
         and m.imports_digest = module_imports_digest($4) and m.imports = $4
         and ($6::text is null or m.lean_sha256 = $6)
         and ($7::text is null or m.environment_image = $7)",
        5,
        "desc",
    )
}

/// The record `lookup` names that `viewer` may see: a public one first, else the viewer's own
/// private one. An exact verification selects only that record. `viewer` is the identity of a
/// verification client, or `None` for everyone else.
pub async fn find(
    pool: &PgPool,
    lookup: &Lookup<'_>,
    viewer: Option<Uuid>,
) -> Result<Option<Record>, sqlx::Error> {
    match lookup {
        Lookup::Key(key) => {
            sqlx::query_as(&key_sql())
                .bind(key)
                .bind(viewer)
                .fetch_optional(pool)
                .await
        }
        Lookup::KeyVerification {
            key,
            verification_id,
        } => {
            sqlx::query_as(&lookup_sql(
                "m.key = $1 and m.verification_id = $3",
                2,
                "asc",
            ))
            .bind(key)
            .bind(viewer)
            .bind(verification_id)
            .fetch_optional(pool)
            .await
        }
        Lookup::Inputs {
            environment,
            module,
            source_sha256,
            imports,
            lean_sha256,
            environment_image,
        } => {
            sqlx::query_as(&inputs_sql())
                .bind(environment)
                .bind(source_sha256)
                .bind(module)
                .bind(imports)
                .bind(viewer)
                .bind(lean_sha256)
                .bind(environment_image)
                .fetch_optional(pool)
                .await
        }
    }
}

/// The sealed attestation of a verification, as recorded.
pub async fn attestation(
    pool: &PgPool,
    verification_id: Uuid,
) -> Result<Option<Value>, sqlx::Error> {
    sqlx::query_scalar("select attestation from verifications where id = $1")
        .bind(verification_id)
        .fetch_optional(pool)
        .await
}

/// A module a run built, to record.
#[derive(Debug, Clone)]
pub struct NewModule {
    pub inputs: KeyInputs,
    pub compiled_sha256: String,
    pub compiled_bytes: u64,
    /// The build step that compiled it.
    pub step: String,
}

/// Record the modules a run built, once its verification is recorded. The record
/// takes the verification's visibility. A private record keeps its pinned verification owner,
/// or the owner of its still-private candidate for older records. A key that
/// already has a record the same reader sees keeps the first one. Returns how many were added.
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    status: &str,
    modules: &[NewModule],
) -> anyhow::Result<u64> {
    let modules: Vec<&NewModule> = modules
        .iter()
        .filter(|m| {
            m.inputs.problem().is_none()
                && crate::module::is_sha256(&m.compiled_sha256)
                && (1..=MAX_COMPILED_BYTES).contains(&m.compiled_bytes)
        })
        .collect();
    if modules.is_empty() {
        return Ok(0);
    }
    let col = |f: &dyn Fn(&NewModule) -> String| modules.iter().map(|m| f(m)).collect::<Vec<_>>();
    let keys = col(&|m| m.inputs.key());
    let environments = col(&|m| m.inputs.environment.clone());
    let images = col(&|m| m.inputs.environment_image.clone());
    let names = col(&|m| m.inputs.module.clone());
    let sources = col(&|m| m.inputs.source_sha256.clone());
    let leans = col(&|m| m.inputs.lean_sha256.clone());
    let imports: Vec<Value> = modules
        .iter()
        .map(|m| serde_json::json!(m.inputs.imports))
        .collect();
    let compiled = col(&|m| m.compiled_sha256.clone());
    let bytes: Vec<i64> = modules.iter().map(|m| m.compiled_bytes as i64).collect();
    let steps = col(&|m| m.step.clone());
    let added = sqlx::query(
        "insert into module_records (key, environment_id, environment_image, module, source_sha256,
             lean_sha256, imports, compiled_sha256, compiled_bytes, verification_id,
             attestation_sha256, step, status, visibility, owner_id)
         select u.key, v.environment_id, u.image, u.module, u.source, u.lean,
                array(select jsonb_array_elements_text(u.imports)), u.compiled, u.bytes, v.id,
                v.attestation_sha256, u.step, $2, v.visibility,
                case when v.visibility = 'private' then coalesce(v.owner_id, c.owner_id) end
         from verifications v
         left join candidates c on c.id = v.candidate_id
         cross join unnest($3::text[], $4::text[], $5::text[], $6::text[], $7::text[],
                           $8::jsonb[], $9::text[], $10::bigint[], $11::text[], $12::text[])
              as u(key, environment, module, source, lean, imports, compiled, bytes, step, image)
         where v.id = $1 and v.runner = 'qed' and u.environment = v.environment_id
           and not (v.attestation ? 'research_dependency')
           and (v.visibility = 'public' or
               (v.visibility = 'private' and c.visibility = 'private' and c.owner_id is not null
                and (v.owner_id is null or v.owner_id = c.owner_id)))
           and (v.result = 'pass' or not jsonb_path_exists(v.attestation, '$.steps[*] ? (@.name == \"capture:dependency-base\")'))
         on conflict do nothing",
    )
    .bind(verification_id)
    .bind(status)
    .bind(&keys)
    .bind(&environments)
    .bind(&names)
    .bind(&sources)
    .bind(&leans)
    .bind(&imports)
    .bind(&compiled)
    .bind(&bytes)
    .bind(&steps)
    .bind(&images)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(added)
}

// Seek to the next distinct digest on either side of the built one. Even when many clients
// hold identical bytes, each step is one bounded range read of the (key, compiled_sha256) index.
const OTHER_BUILDS_SQL: &str = "with recursive lower_hashes(compiled_sha256, n) as (
         (select compiled_sha256, 1 from module_records
          where key = $1 and compiled_sha256 < $2 order by compiled_sha256 desc limit 1)
         union all
         select next.compiled_sha256, h.n + 1 from lower_hashes h
         cross join lateral (
             select compiled_sha256 from module_records
             where key = $1 and compiled_sha256 < h.compiled_sha256
             order by compiled_sha256 desc limit 1
         ) next where h.n < 4
     ), upper_hashes(compiled_sha256, n) as (
         (select compiled_sha256, 1 from module_records
          where key = $1 and compiled_sha256 > $2 order by compiled_sha256 limit 1)
         union all
         select next.compiled_sha256, h.n + 1 from upper_hashes h
         cross join lateral (
             select compiled_sha256 from module_records
             where key = $1 and compiled_sha256 > h.compiled_sha256
             order by compiled_sha256 limit 1
         ) next where h.n < 4
     )
     select compiled_sha256 from lower_hashes
     union all select compiled_sha256 from upper_hashes limit 4";

/// The compiled SHA-256s, other than `compiled_sha256`, that records of `key` hold, whoever may
/// see them. A key names everything its build reads, so another SHA-256 means a build that is not
/// reproducible or a record that is wrong: a signal for QED's operators, never shown to readers.
pub async fn other_builds(
    pool: &PgPool,
    key: &str,
    compiled_sha256: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(OTHER_BUILDS_SQL)
        .bind(key)
        .bind(compiled_sha256)
        .fetch_all(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::super::testdb;
    use super::*;

    const LEAN: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const SRC: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OLEAN: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
    const OTHER: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";
    const ENV: &str = "v4.33.1-fc-9097e2f9";

    fn new_module(module: &str, compiled: &str) -> NewModule {
        NewModule {
            inputs: KeyInputs {
                environment: ENV.into(),
                environment_image: "ghcr.io/stubbi/qed-env@sha256:1".into(),
                lean_sha256: LEAN.into(),
                module: module.into(),
                source_sha256: SRC.into(),
                imports: vec![],
            },
            compiled_sha256: compiled.into(),
            compiled_bytes: 1234,
            step: format!("build:challenge:{module}"),
        }
    }

    async fn identity(pool: &PgPool, handle: &str) -> Uuid {
        sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('agent', $1, $1) returning id",
        )
        .bind(handle)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A verification of a candidate with `visibility`, owned by `owner`.
    async fn verification(pool: &PgPool, n: u32, visibility: &str, owner: Option<Uuid>) -> Uuid {
        sqlx::query(
            "insert into sources (id, name, kind) values ('s', 's', 'library') on conflict do nothing",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into environments (id, toolchain) values ($1, 'leanprover/lean4:v4.33.1')
             on conflict do nothing",
        )
        .bind(ENV)
        .execute(pool)
        .await
        .unwrap();
        let candidate: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, visibility, owner_id)
             values ('s', $1, 'pair', $2, $3) returning id",
        )
        .bind(format!("c{n}"))
        .bind(visibility)
        .bind(owner)
        .fetch_one(pool)
        .await
        .unwrap();
        sqlx::query_scalar(
            "insert into verifications (candidate_id, environment_id, verifier_version, started_at,
                 finished_at, result, attestation, attestation_sha256, visibility)
             values ($1, $2, 'test', now(), now(), 'pass', '{}', $3, $4) returning id",
        )
        .bind(candidate)
        .bind(ENV)
        .bind(format!("{n:064x}"))
        .bind(visibility)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn record_one(pool: &PgPool, vid: Uuid, m: &NewModule) -> u64 {
        let mut tx = pool.begin().await.unwrap();
        let n = record(&mut tx, vid, "kernels_accepted", std::slice::from_ref(m))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        n
    }

    #[tokio::test]
    async fn private_module_record_cannot_change_its_pinned_verification_owner() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        let owner = identity(&pool, "pinned-owner").await;
        let other = identity(&pool, "different-owner").await;
        let vid = verification(&pool, 23, "private", Some(other)).await;
        sqlx::query("update verifications set owner_id=$1 where id=$2")
            .bind(owner)
            .bind(vid)
            .execute(&pool)
            .await
            .unwrap();
        let part = new_module("Statements.A", OLEAN);
        assert_eq!(record_one(&pool, vid, &part).await, 0);
    }

    #[tokio::test]
    async fn incomplete_private_base_capture_records_no_v1_module() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        let owner = identity(&pool, "capture-owner").await;
        let vid = verification(&pool, 24, "private", Some(owner)).await;
        sqlx::query("update verifications set result='fault', owner_id=$1, attestation=$2 where id=$3")
            .bind(owner).bind(serde_json::json!({"steps":[{"name":crate::attestation::DEPENDENCY_BASE_CAPTURE_STEP}]}))
            .bind(vid).execute(&pool).await.unwrap();
        let part = new_module("Statements.A", OLEAN);
        assert_eq!(record_one(&pool, vid, &part).await, 0);
    }

    #[tokio::test]
    async fn research_dependency_marker_excludes_v1_module_persistence() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        let vid = verification(&pool, 1, "public", None).await;
        let mut raw = serde_json::json!({});
        raw["research_dependency"] = serde_json::json!({
            "schema": "qed.research-dependency/v1",
            "bundle_sha256": "a".repeat(64),
            "check_report_sha256": "b".repeat(64),
        });
        // A disposable inconsistent fixture tests the independent v1 DB write guard.
        sqlx::query("update verifications set attestation=$1 where id=$2")
            .bind(raw)
            .bind(vid)
            .execute(&pool)
            .await
            .unwrap();
        let m = new_module("Statements.A", OLEAN);
        assert_eq!(record_one(&pool, vid, &m).await, 0);
    }

    #[tokio::test]
    async fn a_public_record_is_found_by_key_and_by_its_inputs() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let vid = verification(&pool, 1, "public", None).await;
        let m = new_module("Statements.A", OLEAN);
        assert_eq!(record_one(&pool, vid, &m).await, 1);
        let key = m.inputs.key();
        let found = find(&pool, &Lookup::Key(&key), None)
            .await
            .unwrap()
            .expect("found by key");
        assert_eq!(found.compiled_sha256, OLEAN);
        assert_eq!(found.compiled_bytes, 1234);
        assert_eq!(found.verification_id, vid);
        assert_eq!(found.attestation_sha256, format!("{:064x}", 1));
        assert_eq!(found.visibility, "public");
        assert_eq!(found.status, "kernels_accepted");
        assert_eq!(found.verification_result, "pass");
        assert_eq!(found.environment_image, "ghcr.io/stubbi/qed-env@sha256:1");
        let image = Some("ghcr.io/stubbi/qed-env@sha256:1");
        for (lean, environment_image, hit) in [
            (Some(LEAN), image, true),
            (None, None, true),
            (Some(LEAN), None, true),
            (Some(OTHER), image, false),
            (None, Some("ghcr.io/stubbi/qed-env@sha256:2"), false),
        ] {
            let by_inputs = find(
                &pool,
                &Lookup::Inputs {
                    environment: ENV,
                    module: "Statements.A",
                    source_sha256: SRC,
                    imports: &[],
                    lean_sha256: lean,
                    environment_image,
                },
                None,
            )
            .await
            .unwrap();
            assert_eq!(
                by_inputs.as_ref(),
                hit.then_some(&found),
                "lean {lean:?}, image {environment_image:?}"
            );
        }
        let other_imports = [OLEAN.to_string()];
        let miss = find(
            &pool,
            &Lookup::Inputs {
                environment: ENV,
                module: "Statements.A",
                source_sha256: SRC,
                imports: &other_imports,
                lean_sha256: None,
                environment_image: None,
            },
            None,
        )
        .await
        .unwrap();
        assert_eq!(miss, None, "other imports are another module");
    }

    /// The first record of a key stays; a later run with another compiled module adds nothing.
    #[tokio::test]
    async fn the_first_record_of_a_key_stays() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let first = verification(&pool, 1, "public", None).await;
        let second = verification(&pool, 2, "public", None).await;
        assert_eq!(
            record_one(&pool, first, &new_module("Statements.A", OLEAN)).await,
            1
        );
        assert_eq!(
            record_one(&pool, second, &new_module("Statements.A", OTHER)).await,
            0
        );
        let key = new_module("Statements.A", OLEAN).inputs.key();
        let found = find(&pool, &Lookup::Key(&key), None)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (found.verification_id, found.compiled_sha256.as_str()),
            (first, OLEAN)
        );
        // The second build's other bytes are what `other_builds` reports.
        assert_eq!(other_builds(&pool, &key, OTHER).await.unwrap(), [OLEAN]);
        assert!(other_builds(&pool, &key, OLEAN).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_private_record_is_seen_only_by_its_owner() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let alice = identity(&pool, "agent:alice").await;
        let bob = identity(&pool, "agent:bob").await;
        let vid = verification(&pool, 1, "private", Some(alice)).await;
        let m = new_module("Private.A", OLEAN);
        assert_eq!(record_one(&pool, vid, &m).await, 1);
        let key = m.inputs.key();
        let seen = |viewer| {
            let pool = pool.clone();
            let key = key.clone();
            async move { find(&pool, &Lookup::Key(&key), viewer).await.unwrap() }
        };
        let own = seen(Some(alice)).await.expect("its owner sees it");
        assert_eq!(own.visibility, "private");
        assert_eq!(seen(None).await, None, "the public does not");
        assert_eq!(seen(Some(bob)).await, None, "another client does not");
        let by_inputs = find(
            &pool,
            &Lookup::Inputs {
                environment: ENV,
                module: "Private.A",
                source_sha256: SRC,
                imports: &[],
                lean_sha256: None,
                environment_image: None,
            },
            Some(bob),
        )
        .await
        .unwrap();
        assert_eq!(by_inputs, None, "nor through its inputs");

        // Bob's own private run of the same module gets a record of its own, and a public run
        // a public one, which everyone then finds first.
        let bobs = verification(&pool, 2, "private", Some(bob)).await;
        assert_eq!(record_one(&pool, bobs, &m).await, 1);
        assert_eq!(seen(Some(bob)).await.unwrap().verification_id, bobs);
        assert_eq!(seen(Some(alice)).await.unwrap().verification_id, vid);
        let public = verification(&pool, 3, "public", None).await;
        assert_eq!(record_one(&pool, public, &m).await, 1);
        for viewer in [None, Some(alice), Some(bob)] {
            let f = seen(viewer).await.unwrap();
            assert_eq!(
                (f.verification_id, f.visibility.as_str()),
                (public, "public")
            );
        }
    }

    /// A private verification without an owner records nothing: no one could see the record.
    #[tokio::test]
    async fn a_private_record_needs_an_owner() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let vid = verification(&pool, 1, "private", None).await;
        assert_eq!(
            record_one(&pool, vid, &new_module("Private.B", OLEAN)).await,
            0
        );
    }

    /// The worker's role appends records and cannot change them; the site's only reads them.
    #[tokio::test]
    async fn records_are_appended_by_the_worker_and_read_by_the_site() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let vid = verification(&pool, 1, "public", None).await;
        let worker = super::super::roles::as_role(&pool, "qed_worker_access").await;
        let m = new_module("Statements.A", OLEAN);
        assert_eq!(record_one(&worker, vid, &m).await, 1);
        let web = super::super::roles::as_role(&pool, "qed_web_access").await;
        let key = m.inputs.key();
        assert!(
            find(&web, &Lookup::Key(&key), None)
                .await
                .unwrap()
                .is_some()
        );
        for (p, sql) in [
            (&worker, "update module_records set status = 'unchecked'"),
            (&worker, "delete from module_records"),
            (&web, "delete from module_records"),
        ] {
            let e = sqlx::query(sql).execute(p).await.unwrap_err();
            let code = e
                .as_database_error()
                .and_then(|d| d.code())
                .map(|c| c.to_string());
            assert_eq!(code.as_deref(), Some("42501"), "{sql}");
        }
    }

    /// A lookup by key reads the key's index, not the table, at millions of rows.
    #[tokio::test]
    async fn a_lookup_by_key_uses_its_index() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let vid = verification(&pool, 1, "public", None).await;
        sqlx::query(
            "insert into module_records (key, environment_id, module, source_sha256, lean_sha256,
                 compiled_sha256, compiled_bytes, verification_id, attestation_sha256, step, status,
                 visibility)
             select encode(sha256(i::text::bytea), 'hex'), $1, 'M' || i, $2, $2, $2, 1, $3, $2,
                    'build:challenge:M', 'kernels_accepted', 'public'
             from generate_series(1, 20000) i",
        )
        .bind(ENV)
        .bind(SRC)
        .bind(vid)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("analyze module_records")
            .execute(&pool)
            .await
            .unwrap();
        for (is_key, sql) in [(true, key_sql()), (false, inputs_sql())] {
            let sql = format!("explain {sql}");
            let q = sqlx::query_scalar::<_, String>(&sql);
            let q = if is_key {
                q.bind(SRC).bind(None::<Uuid>)
            } else {
                q.bind(ENV)
                    .bind(SRC)
                    .bind("M1")
                    .bind(Vec::<String>::new())
                    .bind(None::<Uuid>)
                    .bind(None::<String>)
                    .bind(None::<String>)
            };
            let plan = q.fetch_all(&pool).await.unwrap().join("\n");
            assert!(
                plan.contains("Index") && !plan.contains("Seq Scan on module_records"),
                "{plan}"
            );
        }
    }

    /// Lookups of common inputs do not scan other clients' records.
    #[tokio::test]
    async fn common_module_inputs_use_owner_specific_index_ranges() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let owner = identity(&pool, "requester").await;
        let vid = verification(&pool, 1, "private", Some(owner)).await;
        let m = new_module("Statements.Common", OLEAN);
        assert_eq!(record_one(&pool, vid, &m).await, 1);
        // Model a common challenge submitted independently by many private clients.
        // Only the module key, source, owner and the input index are relevant to this plan.
        sqlx::query(
            "with owners as (
                insert into identities (kind, handle, display_name)
                select 'agent', 'private-' || i, 'Private ' || i
                from generate_series(1, 20000) i returning id
             )
             insert into module_records (key, environment_id, module, source_sha256, lean_sha256,
                 compiled_sha256, compiled_bytes, verification_id, attestation_sha256, step,
                 status, visibility, owner_id)
             select $1, $2, $3, $4, $5, $6, 1, $7, $4,
                    'build:challenge:Statements.Common', 'kernels_accepted', 'private', id
             from owners",
        )
        .bind(m.inputs.key())
        .bind(ENV)
        .bind(&m.inputs.module)
        .bind(SRC)
        .bind(LEAN)
        .bind(OLEAN)
        .bind(vid)
        .execute(&pool)
        .await
        .unwrap();
        // Other keys prevent a skip scan of the key index from standing in for an inputs index.
        let public = verification(&pool, 2, "public", None).await;
        sqlx::query(
            "insert into module_records (key, environment_id, module, source_sha256, lean_sha256,
                 compiled_sha256, compiled_bytes, verification_id, attestation_sha256, step,
                 status, visibility)
             select encode(sha256(i::text::bytea), 'hex'), $1, 'Other' || i, $2, $2, $2, 1, $3, $2,
                    'build:challenge:Other', 'kernels_accepted', 'public'
             from generate_series(1, 20000) i",
        )
        .bind(ENV)
        .bind(SRC)
        .bind(public)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("analyze module_records")
            .execute(&pool)
            .await
            .unwrap();

        for viewer in [None, Some(owner)] {
            let plan: Value = sqlx::query_scalar(&format!(
                "explain (analyze, buffers, format json) {}",
                inputs_sql()
            ))
            .bind(ENV)
            .bind(SRC)
            .bind(&m.inputs.module)
            .bind(&m.inputs.imports)
            .bind(viewer)
            .bind(None::<String>)
            .bind(None::<String>)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_bounded_plan(&plan);
        }
    }

    // This budget measures the scan, not the planner's choice of index name.
    fn assert_bounded_plan(plan: &Value) {
        fn filtered_rows(plan: &Value) -> u64 {
            match plan {
                Value::Array(a) => a.iter().map(filtered_rows).sum(),
                Value::Object(o) => {
                    o.get("Rows Removed by Filter")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                        + o.values().map(filtered_rows).sum::<u64>()
                }
                _ => 0,
            }
        }
        let root = &plan[0]["Plan"];
        let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
            + root["Shared Read Blocks"].as_u64().unwrap();
        assert!(filtered_rows(plan) < 100 && buffers < 100, "{plan}");
    }

    /// A single requester may build the same module after many different earlier modules.
    #[tokio::test]
    async fn input_plans_are_bounded_for_distinct_imports_of_one_owner() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let owner = identity(&pool, "requester").await;
        let vid = verification(&pool, 1, "private", Some(owner)).await;
        let public = verification(&pool, 2, "public", None).await;
        let mut m = new_module("Statements.Common", OLEAN);
        m.inputs.imports = vec![SRC.into(), OLEAN.into()];
        assert_eq!(record_one(&pool, vid, &m).await, 1);
        // Public and private variants of the same inputs, each compiled after a different import.
        for (visibility, owner, verification) in
            [("public", None, public), ("private", Some(owner), vid)]
        {
            sqlx::query(
                "insert into module_records (key, environment_id, module, source_sha256,
                     lean_sha256, imports, compiled_sha256, compiled_bytes, verification_id,
                     attestation_sha256, step, status, visibility, owner_id)
                 select encode(sha256(i::text::bytea), 'hex'), $1, $2, $3, $4,
                        array[encode(sha256(i::text::bytea), 'hex'), $3], $5, 1, $6, $3,
                        'build:challenge:Statements.Common', 'kernels_accepted', $7, $8
                 from generate_series(1, 20000) i",
            )
            .bind(ENV)
            .bind(&m.inputs.module)
            .bind(SRC)
            .bind(LEAN)
            .bind(OLEAN)
            .bind(verification)
            .bind(visibility)
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("analyze module_records")
            .execute(&pool)
            .await
            .unwrap();

        // Order matters, even when the imports contain the same digests.
        for (imports, expected) in [
            (vec![SRC.into(), OLEAN.into()], Some(vid)),
            (vec![OLEAN.into(), SRC.into()], None),
        ] {
            let lookup = Lookup::Inputs {
                environment: ENV,
                module: &m.inputs.module,
                source_sha256: SRC,
                imports: &imports,
                lean_sha256: None,
                environment_image: None,
            };
            let got = find(&pool, &lookup, Some(owner)).await.unwrap();
            assert_eq!(got.map(|m| m.verification_id), expected);
            let plan: Value = sqlx::query_scalar(&format!(
                "explain (analyze, buffers, format json) {}",
                inputs_sql()
            ))
            .bind(ENV)
            .bind(SRC)
            .bind(&m.inputs.module)
            .bind(&imports)
            .bind(Some(owner))
            .bind(None::<String>)
            .bind(None::<String>)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_bounded_plan(&plan);
        }
    }

    /// Comparing a fresh build's digest does not scan the identical records of other owners.
    #[tokio::test]
    async fn other_builds_reads_only_differing_digest_ranges() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let owner = identity(&pool, "requester").await;
        let vid = verification(&pool, 1, "private", Some(owner)).await;
        let m = new_module("Statements.Common", OLEAN);
        let key = m.inputs.key();
        assert_eq!(record_one(&pool, vid, &m).await, 1);
        sqlx::query(
            "with owners as (
                insert into identities (kind, handle, display_name)
                select 'agent', 'private-' || i, 'Private ' || i
                from generate_series(1, 20000) i returning id
             )
             insert into module_records (key, environment_id, environment_image, module,
                 source_sha256, lean_sha256, compiled_sha256, compiled_bytes, verification_id,
                 attestation_sha256, step, status, visibility, owner_id)
             select $1, $2, $3, $4, $5, $6, $7, 1, $8, $5,
                    'build:challenge:Statements.Common', 'kernels_accepted', 'private', id
             from owners",
        )
        .bind(&key)
        .bind(ENV)
        .bind(&m.inputs.environment_image)
        .bind(&m.inputs.module)
        .bind(SRC)
        .bind(LEAN)
        .bind(OLEAN)
        .bind(vid)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("analyze module_records")
            .execute(&pool)
            .await
            .unwrap();
        assert!(other_builds(&pool, &key, OLEAN).await.unwrap().is_empty());
        let plan: Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {OTHER_BUILDS_SQL}"
        ))
        .bind(&key)
        .bind(OLEAN)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_bounded_plan(&plan);

        // The same large group can also be a differing digest. Skip all its duplicates.
        for compiled in [SRC, OTHER] {
            assert_eq!(
                other_builds(&pool, &key, compiled).await.unwrap(),
                vec![OLEAN.to_string()]
            );
            let plan: Value = sqlx::query_scalar(&format!(
                "explain (analyze, buffers, format json) {OTHER_BUILDS_SQL}"
            ))
            .bind(&key)
            .bind(compiled)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_bounded_plan(&plan);
        }

        // Repeated differing digests on both sides of the queried one.
        for (n, compiled) in [(1, SRC), (2, SRC), (3, OTHER), (4, OTHER)] {
            let owner = identity(&pool, &format!("different-{n}")).await;
            let vid = verification(&pool, n + 1, "private", Some(owner)).await;
            let mut different = m.clone();
            different.compiled_sha256 = compiled.into();
            assert_eq!(record_one(&pool, vid, &different).await, 1);
        }
        let mut got = other_builds(&pool, &key, OLEAN).await.unwrap();
        got.sort();
        assert_eq!(got, vec![SRC.to_string(), OTHER.to_string()]);
        let plan: Value = sqlx::query_scalar(&format!(
            "explain (analyze, buffers, format json) {OTHER_BUILDS_SQL}"
        ))
        .bind(&key)
        .bind(OLEAN)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_bounded_plan(&plan);
    }
}
