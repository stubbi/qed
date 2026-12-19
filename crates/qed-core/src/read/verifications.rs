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

/// What the library a run took as given rests on, read from its sealed attestation (ADR 0021,
/// ADR 0048, ADR 0058).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunLibrary {
    /// The run took no library's compiled modules as given: a core environment, or kernels that
    /// read exports or replay the whole closure. Also a verification QED has no attestation of.
    None,
    /// The run's sealed record says QED took the library image as given and did not check its
    /// modules again (ADR 0058). `given_now` is whether the table of given images
    /// ([`crate::library_basis::GIVEN`]) still names the image: a run listed on an image that a
    /// later change took out of the table is still described by what its record says, with a
    /// note that QED no longer takes the image as given. `replay_set_sha256` names the replay of
    /// the image the run also names, when QED holds it.
    Given {
        record: crate::library_basis::LibraryRecord,
        given_now: bool,
        replay_set_sha256: Option<String>,
    },
    /// The run names a replay of its library image by its own kernels that QED holds (ADR 0048).
    Replayed { replay_set_sha256: String },
    /// Neither: the run counts no kernel, and its declarations are `unchecked`
    /// ([`crate::listing::library_without_basis`]).
    WithoutBasis,
}

impl RunLibrary {
    /// `given`, `replayed`, or `none` for a library without a basis; `None` when the run took no
    /// library as given.
    pub fn basis(&self) -> Option<&'static str> {
        match self {
            RunLibrary::None => None,
            RunLibrary::Given { .. } => Some("given"),
            RunLibrary::Replayed { .. } => Some("replayed"),
            RunLibrary::WithoutBasis => Some("none"),
        }
    }
}

/// What the library of the run sealed in `a` rests on ([`RunLibrary`]), with `set_holds` whether
/// the database holds the replay set the run names. A record of the library taken as given is
/// read from the attestation, as it was sealed: well formed and naming the image the run mounted.
/// Whether QED still takes that image as given is the table's answer now (`given_now`).
pub fn of_attestation(a: &crate::attestation::Attestation, set_holds: bool) -> RunLibrary {
    if !crate::listing::takes_library_modules(a) {
        return RunLibrary::None;
    }
    let replay_set_sha256 = match &a.library_replay {
        Some(r) if set_holds && crate::listing::names_library_replay(a) => {
            Some(r.set_sha256.clone())
        }
        _ => None,
    };
    let sealed = a
        .environment
        .library
        .clone()
        .filter(|l| l.valid() && a.environment.images.get("environment") == Some(&l.image));
    match (sealed, replay_set_sha256) {
        (Some(record), replay_set_sha256) => RunLibrary::Given {
            given_now: crate::listing::library_given(a),
            record,
            replay_set_sha256,
        },
        (None, Some(replay_set_sha256)) => RunLibrary::Replayed { replay_set_sha256 },
        (None, None) => RunLibrary::WithoutBasis,
    }
}

/// What the library run `id` took as given rests on ([`RunLibrary`], [`of_attestation`]). A
/// replay set counts only when the database holds it and no root of its replay failed, as when
/// the run was recorded (`db::library_replay::set_holds`).
pub async fn run_library(pool: &PgPool, id: Uuid) -> Result<RunLibrary, sqlx::Error> {
    let attestation: Option<serde_json::Value> =
        sqlx::query_scalar("select attestation from verifications where id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    let Some(a) =
        attestation.and_then(|a| serde_json::from_value::<crate::attestation::Attestation>(a).ok())
    else {
        return Ok(RunLibrary::None);
    };
    if !crate::listing::takes_library_modules(&a) {
        return Ok(RunLibrary::None);
    }
    let set_holds = match &a.library_replay {
        Some(r) if crate::listing::names_library_replay(&a) => {
            crate::db::library_replay::set_holds(pool, r)
                .await
                .map_err(|e| sqlx::Error::Protocol(format!("{e:#}")))?
        }
        _ => false,
    };
    Ok(of_attestation(&a, set_holds))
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

/// A run the engine has not sealed yet (running, suspended until the next worker takes it up, or
/// abandoned by a worker that stopped), in the shape of a verification so that the run page can
/// follow it. `result` is `running` or `fault`, and it has no attestation or log entry. A sealed
/// run has a verification of its own.
pub async fn unsealed_run(
    pool: &PgPool,
    run_id: Uuid,
) -> Result<Option<Verification>, sqlx::Error> {
    sqlx::query_as(
        "select r.id, r.candidate_id, null::uuid as build_id, '' as verifier_version, r.started_at,
                coalesce(r.finished_at, r.updated_at) as finished_at,
                case when r.state in ('running', 'suspended') then 'running' else 'fault' end as result,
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

/// A recent run of one of an account's projects: a sealed verification, or a candidate that waits
/// for a run (`result` `queued`) or is in one (`running`).
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct RecentRun {
    /// The verification, the running run, or else the candidate.
    pub id: Uuid,
    /// The address `/v/{run}` can show: the verification or the running run. None for a candidate
    /// that has no run.
    pub run: Option<Uuid>,
    /// `pass`, `fail`, `fault`, `queued` or `running`.
    pub result: String,
    pub reason: Option<String>,
    /// When it finished; for a waiting candidate, when it last changed.
    pub finished_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    pub project_id: Uuid,
    pub project_slug: String,
    pub project_name: String,
    pub project_repo_url: Option<String>,
    /// The commit, or the candidate's own id at its source.
    pub label: Option<String>,
    /// The kernels record (`[]` for a waiting candidate), for `pages::marks`.
    pub kernels: serde_json::Value,
    pub fixture: bool,
    pub log_seq: Option<i64>,
}

/// Runs read per project and per build or candidate before the newest are kept.
const PER_PROJECT: i64 = 5;

/// The runs of the projects `ps(id)`, defined by `projects`, then `tail`. Each project reads its
/// newest builds and candidates (`web_builds_project_recent`, `web_candidates_project_recent`,
/// `web_candidates_project_waiting`) and the newest public QED runs of each
/// (`web_verifications_build_recent`, `verifications_candidate`), never its whole history.
fn runs_sql(projects: &str, tail: &str) -> String {
    let qed = "v.visibility = 'public' and v.runner = 'qed'";
    format!(
        "with ps as materialized ({projects}),
         built as (
             select v.id from ps
             cross join lateral (
                 select b.id from builds b
                 where b.project_id = ps.id and b.visibility = 'public'
                 order by b.created_at desc limit {PER_PROJECT}) b
             cross join lateral (
                 select v.id from verifications v where v.build_id = b.id and {qed}
                 order by v.finished_at desc limit {PER_PROJECT}) v),
         cands as (
             select c.id from ps
             cross join lateral (
                 select c.id from candidates c
                 where c.project_id = ps.id and c.visibility = 'public'
                 order by c.updated_at desc limit {PER_PROJECT}) c),
         by_candidate as (
             select v.id from cands
             cross join lateral (
                 select v.id from verifications v where v.candidate_id = cands.id and {qed}
                 order by v.finished_at desc limit {PER_PROJECT}) v),
         sealed as (
             select v.id, v.id as run, v.result, v.reason, v.finished_at, v.started_at,
                    p.id as project_id, p.slug as project_slug, p.name as project_name,
                    p.repo_url as project_repo_url,
                    coalesce(b.commit, c.payload->>'commit', c.external_id) as label,
                    v.kernels,
                    (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
                    le.seq as log_seq
             from (select id from built union select id from by_candidate) ids
             join verifications v on v.id = ids.id
             left join builds b on b.id = v.build_id
             left join candidates c on c.id = v.candidate_id
             join projects p on p.id = coalesce(b.project_id, c.project_id)
             left join log_entries le on le.verification_id = v.id),
         waiting as (
             select coalesce(r.id, c.id) as id, r.id as run, c.state as result,
                    null::text as reason, c.updated_at as finished_at,
                    coalesce(r.started_at, c.updated_at) as started_at,
                    p.id as project_id, p.slug as project_slug, p.name as project_name,
                    p.repo_url as project_repo_url,
                    coalesce(c.payload->>'commit', c.external_id) as label,
                    '[]'::jsonb as kernels, false as fixture, null::bigint as log_seq
             from ps
             cross join lateral (
                 select c.id, c.state, c.updated_at, c.payload, c.external_id from candidates c
                 where c.project_id = ps.id and c.state in ('queued', 'running')
                   and c.visibility = 'public'
                 order by c.updated_at desc limit {PER_PROJECT}) c
             join projects p on p.id = ps.id
             left join lateral (
                 select r.id, r.started_at from runs r
                 where r.candidate_id = c.id and r.state = 'running' and r.visibility = 'public'
                 order by r.started_at desc limit 1) r on c.state = 'running'),
         every as (select * from sealed union all select * from waiting)
         {tail}"
    )
}

fn recent_for_sql() -> String {
    runs_sql(
        crate::read::owners::OWNED,
        "select * from every order by finished_at desc, id desc limit $3",
    )
}

fn latest_sql() -> String {
    runs_sql(
        "select p.id from projects p where p.id = any($1) and p.visibility = 'public'",
        "select distinct on (project_id) * from every
         order by project_id, finished_at desc, id desc",
    )
}

/// The newest `limit` runs of the public projects of the GitHub owners `logins` and of the projects
/// the account `native_owner` published: sealed QED runs, and candidates waiting for or in a run.
/// See [`runs_sql`] for what is read.
pub async fn recent_for(
    pool: &PgPool,
    logins: &[String],
    native_owner: Option<Uuid>,
    limit: i64,
) -> Result<Vec<RecentRun>, sqlx::Error> {
    sqlx::query_as(&recent_for_sql())
        .bind(crate::read::owners::lower(logins))
        .bind(native_owner)
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// The latest run of each of the public projects `ids`, read for each project on its own, so a
/// busy project never hides another's. Projects without a run are left out.
pub async fn latest_of(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<RecentRun>, sqlx::Error> {
    sqlx::query_as(&latest_sql())
        .bind(ids)
        .fetch_all(pool)
        .await
}

/// The plans of [`recent_for`] for the owner `login` and the account `owner`, and of
/// [`latest_of`] for six projects, as JSON text, for the performance tests.
pub async fn plan_recent_for(
    conn: &mut sqlx::PgConnection,
    login: &str,
    owner: Uuid,
) -> Result<(String, String), sqlx::Error> {
    let recent = sqlx::query_scalar::<_, serde_json::Value>(&format!(
        "explain (format json) {}",
        recent_for_sql()
    ))
    .bind(vec![login.to_ascii_lowercase()])
    .bind(Some(owner))
    .bind(30_i64)
    .fetch_one(&mut *conn)
    .await?;
    let ids: Vec<Uuid> = (0..6).map(|_| Uuid::new_v4()).collect();
    let latest = sqlx::query_scalar::<_, serde_json::Value>(&format!(
        "explain (format json) {}",
        latest_sql()
    ))
    .bind(ids)
    .fetch_one(&mut *conn)
    .await?;
    Ok((recent.to_string(), latest.to_string()))
}
