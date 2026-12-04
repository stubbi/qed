//! Submissions and the candidates behind them, for the submission status page.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// A submission and where it stands.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Submission {
    pub id: Uuid,
    pub via: String,
    pub created_at: DateTime<Utc>,
    pub candidate_id: Option<Uuid>,
    pub kind: Option<String>,
    pub state: Option<String>,
    pub reason: Option<String>,
    pub payload: Option<serde_json::Value>,
    pub updated_at: Option<DateTime<Utc>>,
    pub source_id: Option<String>,
    pub external_id: Option<String>,
    pub project_slug: Option<String>,
}

/// Load a submission by id.
pub async fn get(pool: &PgPool, id: Uuid) -> Result<Option<Submission>, sqlx::Error> {
    sqlx::query_as(
        "select s.id, s.via, s.created_at, s.candidate_id, c.kind, c.state, c.reason, c.payload, c.updated_at,
                c.source_id, c.external_id, p.slug as project_slug
         from submissions s
         left join candidates c on c.id = s.candidate_id
         left join projects p on p.id = c.project_id and p.visibility = 'public'
         where s.id = $1 and (c.id is null or c.visibility = 'public')",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// A candidate's verifications, newest first.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct CandidateRun {
    pub id: Uuid,
    pub result: String,
    pub reason: Option<String>,
    pub finished_at: DateTime<Utc>,
    pub kernels: serde_json::Value,
}

/// The runs for one candidate.
pub async fn runs(pool: &PgPool, candidate_id: Uuid) -> Result<Vec<CandidateRun>, sqlx::Error> {
    sqlx::query_as(
        "select id, result, reason, finished_at, kernels from verifications
         where candidate_id = $1 and visibility = 'public' order by finished_at desc limit 20",
    )
    .bind(candidate_id)
    .fetch_all(pool)
    .await
}

/// Theorems listed from a candidate's runs.
pub async fn listed_theorems(
    pool: &PgPool,
    candidate_id: Uuid,
) -> Result<Vec<(String, String, String)>, sqlx::Error> {
    sqlx::query_as(
        "select t.slug, t.name, t.status from theorems t
         join verifications v on v.id = t.latest_verification_id
         where v.candidate_id = $1 and t.visibility = 'public' order by t.name limit 100",
    )
    .bind(candidate_id)
    .fetch_all(pool)
    .await
}

/// The position of a candidate's job in the queue, if it is queued.
/// Seconds until QED runs the candidate again, while a job for it is queued or running: after a
/// fault, QED tries the run again until its last attempt. `None` when no job is pending.
pub async fn next_attempt_in(
    pool: &PgPool,
    candidate_id: Uuid,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "select ceil(greatest(0, extract(epoch from min(run_after) - now())))::bigint from jobs
          where state in ('queued', 'running') and payload->>'candidate' = $1::text
         having count(*) > 0",
    )
    .bind(candidate_id)
    .fetch_optional(pool)
    .await
}

pub async fn queue_position(pool: &PgPool, candidate_id: Uuid) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "with mine as (select priority, run_after from jobs
                       where state = 'queued' and payload->>'candidate' = $1::text
                       order by priority, run_after limit 1)
         select (select count(*) from jobs j, mine
                 where j.state = 'queued' and (j.priority, j.run_after) < (mine.priority, mine.run_after)) + 1
         from mine",
    )
    .bind(candidate_id)
    .fetch_optional(pool)
    .await
}
