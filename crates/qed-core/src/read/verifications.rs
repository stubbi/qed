//! Verification records: one run of the verifier on a build or a pair.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// A verification with what it ran on.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Verification {
    pub id: Uuid,
    pub candidate_id: Option<Uuid>,
    pub build_id: Option<Uuid>,
    pub verifier_version: String,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub result: String,
    pub reason: Option<String>,
    pub kernels: serde_json::Value,
    pub stats: serde_json::Value,
    pub attestation: serde_json::Value,
    pub attestation_sha256: String,
    pub created_at: DateTime<Utc>,
    pub fixture: bool,
    pub environment_id: Option<String>,
    pub toolchain: Option<String>,
    pub packages: Option<serde_json::Value>,
    pub image_digest: Option<String>,
    pub commit: Option<String>,
    pub project_slug: Option<String>,
    pub project_name: Option<String>,
    pub project_repo_url: Option<String>,
    pub source_id: Option<String>,
    pub source_name: Option<String>,
    pub candidate_kind: Option<String>,
    pub candidate_external_id: Option<String>,
    pub candidate_payload: Option<serde_json::Value>,
    pub log_seq: Option<i64>,
    pub entry_sha256: Option<String>,
    pub prev: Option<String>,
    pub logged_at: Option<DateTime<Utc>>,
    pub declarations: i64,
}

/// Load a verification by id.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<Verification>, sqlx::Error> {
    sqlx::query_as(
        "select v.id, v.candidate_id, v.build_id, v.verifier_version, v.started_at, v.finished_at, v.result,
                v.reason, v.kernels, v.stats, v.attestation, v.attestation_sha256, v.created_at,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
                coalesce(v.environment_id, b.environment_id) as environment_id,
                coalesce(e.toolchain, b.toolchain) as toolchain, e.packages, e.image_digest,
                b.commit,
                p.slug as project_slug, p.name as project_name, p.repo_url as project_repo_url,
                coalesce(p.source_id, c.source_id) as source_id, s.name as source_name,
                c.kind as candidate_kind, c.external_id as candidate_external_id, c.payload as candidate_payload,
                le.seq as log_seq, le.entry_sha256, le.prev, le.created_at as logged_at,
                (select count(*) from declarations d where d.verification_id = v.id) as declarations
         from verifications v
         left join builds b on b.id = v.build_id
         left join candidates c on c.id = v.candidate_id
         left join projects p on p.id = coalesce(b.project_id, c.project_id)
         left join sources s on s.id = coalesce(p.source_id, c.source_id)
         left join environments e on e.id = coalesce(v.environment_id, b.environment_id)
         left join log_entries le on le.verification_id = v.id
         where v.id = $1 and v.visibility = 'public'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Whether the run took a library's compiled modules as given (ADR 0021,
/// [`crate::listing::took_library_as_given`]), from its sealed attestation: it names no replay of
/// its library image, or one QED does not hold (ADR 0043). Its declarations are then `unchecked`
/// for that reason, which the page and the API say. False for a verification QED has no
/// attestation of.
pub async fn took_library_as_given(pool: &PgPool, id: Uuid) -> Result<bool, sqlx::Error> {
    let attestation: Option<serde_json::Value> =
        sqlx::query_scalar("select attestation from verifications where id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let Some(a) =
        attestation.and_then(|a| serde_json::from_value::<crate::attestation::Attestation>(a).ok())
    else {
        return Ok(false);
    };
    if !crate::listing::takes_library_modules(&a) {
        return Ok(false);
    }
    match &a.library_replay {
        Some(r) if crate::listing::names_library_replay(&a) => {
            Ok(!crate::db::library_replay::set_holds(pool, r)
                .await
                .map_err(|e| sqlx::Error::Protocol(format!("{e:#}")))?)
        }
        _ => Ok(true),
    }
}

/// A module a run used instead of compiling it (ADR 0023): the module, and the attestation and
/// verification of the earlier run that compiled it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct ReusedModule {
    pub module: String,
    pub attestation_sha256: String,
    pub verification: Option<Uuid>,
}

/// The modules a verification reused, in build order, read from its sealed attestation's build
/// steps.
pub async fn reused_modules(pool: &PgPool, id: Uuid) -> Result<Vec<ReusedModule>, sqlx::Error> {
    sqlx::query_as(
        "select substr(s.step->>'name', length($2) + 1) as module,
                s.step->'outputs'->>$3 as attestation_sha256,
                case when s.step->'outputs'->>$4 ~ '^[0-9a-f-]{36}$'
                     then (s.step->'outputs'->>$4)::uuid end as verification
         from verifications v
         cross join lateral jsonb_array_elements(
             case when jsonb_typeof(v.attestation->'steps') = 'array'
                  then v.attestation->'steps' else '[]'::jsonb end
         ) with ordinality as s(step, n)
         where v.id = $1 and s.step->>'name' like $2 || '%'
           and s.step->'outputs'->>$3 ~ '^[0-9a-f]{64}$'
         order by s.n",
    )
    .bind(id)
    .bind(crate::module::BUILD_STEP_PREFIX)
    .bind(crate::module::REUSED_FROM)
    .bind(crate::module::REUSED_VERIFICATION)
    .fetch_all(pool)
    .await
}

/// A run the engine has not sealed yet (running, or abandoned by a worker that stopped), in the
/// shape of a verification so that the run page can follow it. `result` is `running` or `fault`,
/// and it has no attestation or log entry. A sealed run has a verification of its own.
pub async fn unsealed_run(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Option<Verification>, sqlx::Error> {
    sqlx::query_as(
        "select r.id, r.candidate_id, null::uuid as build_id, '' as verifier_version, r.started_at,
                coalesce(r.finished_at, r.updated_at) as finished_at,
                case when r.state = 'running' then 'running' else 'fault' end as result,
                case when r.state = 'abandoned'
                     then 'The worker stopped before this run finished. QED runs the candidate again.' end as reason,
                '[]'::jsonb as kernels, '{}'::jsonb as stats, '{}'::jsonb as attestation,
                '' as attestation_sha256, r.started_at as created_at, false as fixture,
                r.environment_id, e.toolchain, e.packages, e.image_digest,
                c.payload->>'commit' as commit,
                p.slug as project_slug, p.name as project_name, p.repo_url as project_repo_url,
                coalesce(p.source_id, c.source_id) as source_id, s.name as source_name,
                c.kind as candidate_kind, c.external_id as candidate_external_id, c.payload as candidate_payload,
                null::bigint as log_seq, null::text as entry_sha256, null::text as prev,
                null::timestamptz as logged_at, 0::bigint as declarations
         from runs r
         left join candidates c on c.id = r.candidate_id
         left join projects p on p.id = c.project_id and p.visibility = 'public'
         left join sources s on s.id = coalesce(p.source_id, c.source_id)
         left join environments e on e.id = r.environment_id
         where r.id = $1 and r.visibility = 'public' and r.verification_id is null",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

/// The verification a sealed run produced.
pub async fn of_run(pool: &PgPool, run_id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select verification_id from runs where id = $1 and visibility = 'public' and verification_id is not null",
    )
    .bind(run_id)
    .fetch_optional(pool)
    .await
}

/// A theorem that a verification produced, with the theorem's current status.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ProducedTheorem {
    pub name: String,
    pub kind: String,
    pub module: Option<String>,
    pub axioms: Vec<String>,
    pub slug: Option<String>,
    pub status: Option<String>,
    pub is_latest: bool,
}

/// The declarations of a verification that are theorems, with their registry pages if any.
pub async fn theorems(
    pool: &PgPool,
    id: Uuid,
    limit: i64,
) -> Result<Vec<ProducedTheorem>, sqlx::Error> {
    sqlx::query_as(
        "select d.name, d.kind, d.module, d.axioms, t.slug, t.status,
                coalesce(t.latest_verification_id = d.verification_id, false) as is_latest
         from declarations d
         left join verifications v on v.id = d.verification_id
         left join builds b on b.id = v.build_id
         left join candidates c on c.id = v.candidate_id
         left join theorems t on t.name = d.name and t.project_id = coalesce(b.project_id, c.project_id)
             and t.visibility = 'public'
         where d.verification_id = $1 and v.visibility = 'public'
         order by d.name limit $2",
    )
    .bind(id)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Recent verifications for the status page and the feed of runs.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RecentRun {
    pub id: Uuid,
    pub result: String,
    pub reason: Option<String>,
    pub finished_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    pub project_slug: Option<String>,
    pub project_name: Option<String>,
    pub label: Option<String>,
    pub fixture: bool,
    pub log_seq: Option<i64>,
}

/// The latest verifications of any result.
pub async fn recent(pool: &PgPool, limit: i64) -> Result<Vec<RecentRun>, sqlx::Error> {
    sqlx::query_as(
        "select v.id, v.result, v.reason, v.finished_at, v.started_at, p.slug as project_slug, p.name as project_name,
                coalesce(b.commit, c.external_id) as label,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
                le.seq as log_seq
         from verifications v
         left join builds b on b.id = v.build_id
         left join candidates c on c.id = v.candidate_id
         left join projects p on p.id = coalesce(b.project_id, c.project_id)
         left join log_entries le on le.verification_id = v.id
         where v.visibility = 'public'
         order by v.finished_at desc limit $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await
}
