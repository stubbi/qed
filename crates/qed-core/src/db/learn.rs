//! Learners of the course on `/learn`: watched episodes, checked Lean files, solved tasks and
//! certificates (`migrations/0314_native_learn.sql`, docs/learn.md).
//!
//! A learner's file is checked by the verification pipeline like any native revision, as a
//! private draft of the course's identity. When the task fixes declarations (`expect`), QED also
//! checks the task's reference file (the region as the task starts, `sorry` for a proof) and
//! compares exported types with it: a learner's text can end a proof and declare anything after
//! it, so the place of a statement in the file proves nothing. What a check needs beyond that is
//! judged by [`crate::learn_rules::evaluate`] from the verification's recorded declarations, its
//! kernels and its build log. The site writes no verdict; it reads them.

use std::collections::BTreeMap;
use std::ops::Range;

use chrono::{DateTime, Utc};
use qed_source::Revision;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::blob::BlobStore;
use crate::db::jobs::{interactive_active, room_reading, share_priority};
use crate::db::native::{self, Account};
use crate::learn_rules::{self, Built, Decl, ModuleGraph, Recorded, Requirements};

/// The handle of the identity that owns the course's drafts.
const COURSE_IDENTITY: &str = "agent:qed-learn";
/// The name its drafts' projects use. It cannot be an account's handle, so no slug can clash.
const COURSE_OWNER: &str = "_learn";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Native(#[from] native::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
    #[error("the course's identity is missing; run the migrations")]
    NoIdentity,
    /// A check QED could not judge: expected names without a reference file, or a file with
    /// neither expected names nor a requirement that asks for something, which would count any
    /// verified file.
    #[error("the task names nothing to check: {0}")]
    NothingToJudge(&'static str),
}

/// The learner for an account, made on first use.
pub async fn for_account(pool: &PgPool, account: Uuid) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar(
        "insert into learners (account_id) values ($1)
         on conflict (account_id) do update set seen_at = now() returning id",
    )
    .bind(account)
    .fetch_one(pool)
    .await
}

/// The learner for a browser's secret digest; made only when `create`.
pub async fn for_guest(
    pool: &PgPool,
    guest_sha256: &str,
    create: bool,
) -> Result<Option<Uuid>, sqlx::Error> {
    if create {
        sqlx::query_scalar(
            "insert into learners (guest_sha256) values ($1)
             on conflict (guest_sha256) do update set seen_at = now() returning id",
        )
        .bind(guest_sha256)
        .fetch_one(pool)
        .await
        .map(Some)
    } else {
        sqlx::query_scalar("select id from learners where guest_sha256 = $1")
            .bind(guest_sha256)
            .fetch_optional(pool)
            .await
    }
}

/// What moved from a browser to an account.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Merged {
    pub episodes: i64,
    /// Tasks done: Lean tasks solved, questions answered and findings solved.
    pub solved: i64,
    pub checks: i64,
}

/// Move a browser's progress to `account`'s learner. A task solved in both places keeps its
/// earlier solution. The browser's learner is deleted.
pub async fn merge(
    pool: &PgPool,
    guest_sha256: &str,
    account: Uuid,
) -> Result<Merged, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let guest: Option<Uuid> =
        sqlx::query_scalar("select id from learners where guest_sha256 = $1 for update")
            .bind(guest_sha256)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(guest) = guest else {
        return Ok(Merged::default());
    };
    let to: Uuid = sqlx::query_scalar(
        "insert into learners (account_id) values ($1)
         on conflict (account_id) do update set seen_at = now() returning id",
    )
    .bind(account)
    .fetch_one(&mut *tx)
    .await?;
    let episodes: i64 =
        sqlx::query_scalar("select count(*) from learner_episodes where learner_id = $1")
            .bind(guest)
            .fetch_one(&mut *tx)
            .await?;
    let solved: i64 =
        sqlx::query_scalar("select count(*) from learner_solved where learner_id = $1")
            .bind(guest)
            .fetch_one(&mut *tx)
            .await?;
    let answered: i64 = sqlx::query_scalar(
        "select (select count(*) from learner_answers g where g.learner_id = $1
                 and not exists (select 1 from learner_answers a
                                 where a.learner_id = $2 and a.course = g.course
                                   and a.task = g.task and a.task_sha256 = g.task_sha256))
              + (select count(*) from learner_findings where learner_id = $1 and state = 'solved')",
    )
    .bind(guest)
    .bind(to)
    .fetch_one(&mut *tx)
    .await?;
    let checks = sqlx::query("update learner_checks set learner_id = $2 where learner_id = $1")
        .bind(guest)
        .bind(to)
        .execute(&mut *tx)
        .await?
        .rows_affected() as i64;
    sqlx::query(
        "insert into learner_episodes (learner_id, course, episode, watched_at)
         select $2, course, episode, watched_at from learner_episodes where learner_id = $1
         on conflict (learner_id, course, episode)
         do update set watched_at = least(learner_episodes.watched_at, excluded.watched_at)",
    )
    .bind(guest)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into learner_solved
            (learner_id, course, task, statement_sha256, check_id, solved_at, project_sha256,
             project_submitted_at)
         select $2, course, task, statement_sha256, check_id, solved_at, project_sha256,
                project_submitted_at
         from learner_solved where learner_id = $1
         on conflict (learner_id, course, task, statement_sha256) do update
            set check_id = case when excluded.solved_at < learner_solved.solved_at
                                then excluded.check_id else learner_solved.check_id end,
                project_sha256 = case when excluded.solved_at < learner_solved.solved_at
                                      then excluded.project_sha256
                                      else learner_solved.project_sha256 end,
                project_submitted_at = case when excluded.solved_at < learner_solved.solved_at
                                            then excluded.project_submitted_at
                                            else learner_solved.project_submitted_at end,
                solved_at = least(learner_solved.solved_at, excluded.solved_at)",
    )
    .bind(guest)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into learner_quizzes (learner_id, course, module, passed_at)
         select $2, course, module, passed_at from learner_quizzes where learner_id = $1
         on conflict (learner_id, course, module)
         do update set passed_at = least(learner_quizzes.passed_at, excluded.passed_at)",
    )
    .bind(guest)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "insert into learner_answers (learner_id, course, task, task_sha256, answered_at)
         select $2, course, task, task_sha256, answered_at from learner_answers where learner_id = $1
         on conflict (learner_id, course, task, task_sha256)
         do update set answered_at = least(learner_answers.answered_at, excluded.answered_at)",
    )
    .bind(guest)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query("update learner_findings set learner_id = $2 where learner_id = $1")
        .bind(guest)
        .bind(to)
        .execute(&mut *tx)
        .await?;
    sqlx::query("delete from learners where id = $1")
        .bind(guest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Merged {
        episodes,
        solved: solved + answered,
        checks,
    })
}

pub async fn set_watched(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    episode: &str,
    watched: bool,
) -> Result<(), sqlx::Error> {
    if watched {
        sqlx::query(
            "insert into learner_episodes (learner_id, course, episode) values ($1, $2, $3)
             on conflict do nothing",
        )
        .bind(learner)
        .bind(course)
        .bind(episode)
        .execute(pool)
        .await?;
    } else {
        sqlx::query(
            "delete from learner_episodes where learner_id = $1 and course = $2 and episode = $3",
        )
        .bind(learner)
        .bind(course)
        .bind(episode)
        .execute(pool)
        .await?;
    }
    Ok(())
}

/// A learner's file to check, with what the task asks of it.
pub struct Submission<'a> {
    pub course: &'a str,
    pub task: &'a str,
    /// The declaration the check is about, for the page: the first expected name, or the
    /// learner's theorem of an equivalence. Empty when the task names none.
    pub theorem: &'a str,
    /// SHA-256 of every field of the task that decides the outcome: a solution counts for this
    /// version only.
    pub statement_sha256: &'a str,
    pub revision: &'a Revision,
    /// The task's reference file, when it has expected names.
    pub reference: Option<&'a Revision>,
    /// Names the fixed parts declare, whose exported types must equal the reference's.
    pub expect: &'a [String],
    pub requirements: &'a Requirements,
    /// The lines of the file the learner wrote, counted from 1, end exclusive.
    pub region: Range<i32>,
    pub region_sha256: &'a str,
}

/// How many of a learner's checks may wait or run at `jobs::INTERACTIVE_PRIORITY` at once, guests
/// included. Past it their checks are queued at `jobs::OVERFLOW_PRIORITY`, behind every other
/// sender's share. The course's identity owns every course draft, so the share is the learner's,
/// not the owner's (`native::OWNER_SHARE`).
pub const LEARNER_SHARE: i64 = 2;

/// How many interactive verify jobs are queued or running for the drafts of the learner `$1`'s
/// open checks. Their open checks are read along `learner_checks_open`.
pub const LEARNER_ACTIVE: &str = concat!(
    "select count(*) from ",
    interactive_active!(),
    " j where exists (select 1 from learner_checks lc
                     where lc.learner_id = $1 and lc.settled_at is null
                       and lc.candidate_id::text = j.payload->>'candidate')"
);

/// Queue a learner's file. The same file sent again, by anyone, shares its verification.
pub async fn submit(pool: &PgPool, learner: Uuid, s: &Submission<'_>) -> Result<Uuid, Error> {
    // Expected names are compared with the reference. Without them, a requirement must ask for
    // something (`Requirements::judges_alone`), or any verified file would count.
    match (s.reference.is_some(), s.expect.is_empty()) {
        (true, true) => return Err(Error::NothingToJudge("a reference without expected names")),
        (false, false) => return Err(Error::NothingToJudge("expected names without a reference")),
        (false, true) if !s.requirements.judges_alone() => {
            return Err(Error::NothingToJudge(
                "neither expected names nor a requirement that asks for something",
            ));
        }
        _ => {}
    }
    let owner: Uuid = sqlx::query_scalar("select id from identities where handle = $1")
        .bind(COURSE_IDENTITY)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NoIdentity)?;
    let account = Account {
        id: owner,
        name: COURSE_OWNER.into(),
    };
    // A learner waits for the check at the screen, so its jobs go ahead of batch work, within the
    // learner's share ([`LEARNER_SHARE`]). Every queued job of a draft asks the verifier for what
    // the course's rules follow: the graph of the file's constants and their closure hashes
    // (ADR 0014), a sweep's job too.
    let active: i64 = sqlx::query_scalar(LEARNER_ACTIVE)
        .bind(learner)
        .fetch_one(pool)
        .await?;
    let priority = share_priority(active, LEARNER_SHARE);
    let course = serde_json::json!({"course": true});
    let mut drafts = vec![
        native::enqueue_at(
            pool, &account, s.course, s.revision, priority, &course, "learn",
        )
        .await?,
    ];
    if let Some(r) = s.reference {
        drafts.push(
            native::enqueue_at(pool, &account, s.course, r, priority, &course, "learn").await?,
        );
    }
    let revisions = std::iter::once(s.revision).chain(s.reference);
    for (&(c, _), revision) in drafts.iter().zip(revisions) {
        retry_fault(pool, c, priority).await?;
        refresh_draft(pool, c, priority).await?;
        // A verdict answers only under the verifier that made it (ADR 0055 decision 7).
        super::input_cache::recheck_course_draft(pool, c, revision, &job_key(c), priority).await?;
    }
    let requirements =
        serde_json::to_value(s.requirements).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    let id = sqlx::query_scalar(
        "insert into learner_checks
            (learner_id, course, task, theorem, statement_sha256, candidate_id, reference_id,
             proof_line, region_end, expect, requirements, region_sha256)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12) returning id",
    )
    .bind(learner)
    .bind(s.course)
    .bind(s.task)
    .bind(s.theorem)
    .bind(s.statement_sha256)
    .bind(drafts[0].0)
    .bind(drafts.get(1).map(|d| d.0))
    .bind(s.region.start)
    .bind(s.region.end)
    .bind(s.expect)
    .bind(requirements)
    .bind(s.region_sha256)
    .fetch_one(pool)
    .await?;
    Ok(id)
}

/// The job that verifies a course draft. `native::enqueue` names it this way.
fn job_key(candidate: Uuid) -> String {
    format!("verify:{candidate}:native")
}

/// Queue a draft again whose every attempt ended in a fault. A fault is no verdict, and drafts
/// are shared: without this, one outage would leave a common proof unchecked for everyone.
async fn retry_fault(pool: &PgPool, candidate: Uuid, priority: i32) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let faulted: bool = sqlx::query_scalar(
        "select exists (select 1 from candidates where id = $1 and state = 'fault' for update)",
    )
    .bind(candidate)
    .fetch_one(&mut *tx)
    .await?;
    if !faulted {
        return Ok(());
    }
    // The job ended `done` after its last fault, or `failed` after an error or a lost lease.
    let requeued = sqlx::query(
        "update jobs set state = 'queued', attempts = 0, run_after = now(), finished_at = null,
                         locked_by = null, lease_expires_at = null, updated_at = now(),
                         priority = $2
         where idempotency_key = $1 and state in ('done', 'failed')",
    )
    .bind(job_key(candidate))
    .bind(priority)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if requeued == 1 {
        sqlx::query(
            "update candidates set state = 'queued', reason = null, updated_at = now() where id = $1",
        )
        .bind(candidate)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await
}

/// Queue a learner or reference draft again when its verification passed before QED recorded what
/// the course's rules compare: closure hashes and the module graph (ADR 0014). Without them every
/// check of the task would fault. A course draft's verification always has a module graph since,
/// so a missing one marks an older run. The job asks for the graph this time, and is marked
/// `refreshed` so that a draft is queued again once at most: should the new run lack the graph
/// too, its checks fault instead of queueing the draft forever.
async fn refresh_draft(pool: &PgPool, candidate: Uuid, priority: i32) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    let stale: bool = sqlx::query_scalar(
        "select exists (
            select 1 from candidates c
            join lateral (select id, result from verifications
                          where candidate_id = c.id and visibility = 'private' and runner = 'qed'
                          order by finished_at desc, id desc limit 1) v on true
            where c.id = $1 and c.state = 'verified' and v.result = 'pass'
              and not exists (select 1 from module_graphs g where g.verification_id = v.id))",
    )
    .bind(candidate)
    .fetch_one(&mut *tx)
    .await?;
    if !stale {
        return Ok(());
    }
    // Both updates are conditional, so two checks sent at once queue the draft once.
    let requeued = sqlx::query(
        "update jobs set state = 'queued', attempts = 0, run_after = now(), finished_at = null,
                         locked_by = null, lease_expires_at = null, updated_at = now(),
                         priority = $2,
                         payload = payload || '{\"course\": true, \"refreshed\": true}'
         where idempotency_key = $1 and state in ('done', 'failed')
           and not (payload ? 'refreshed')",
    )
    .bind(job_key(candidate))
    .bind(priority)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if requeued == 1 {
        sqlx::query(
            "update candidates set state = 'queued', reason = null, updated_at = now()
             where id = $1 and state = 'verified'",
        )
        .bind(candidate)
        .execute(&mut *tx)
        .await?;
        tracing::info!(%candidate, "learn: a draft verified before closure hashes is queued again");
    }
    tx.commit().await
}

/// A check as the episode page shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: Uuid,
    pub task: String,
    /// `queued`, `running` or `done`.
    pub state: String,
    /// While the check waits for a sandbox as interactive work: how many interactive verify jobs
    /// are ready ahead of the one it waits for ([`AHEAD_SQL`]). `None` for batch work.
    pub ahead: Option<i64>,
    /// Why that job waits on beyond them: `room` while the cluster has no room for its run,
    /// `retry` while it waits out the backoff after a fault.
    pub waiting: Option<String>,
    pub outcome: Option<String>,
    pub detail: Option<String>,
    /// The step running now, or the step that failed, in the engine's words.
    pub step: Option<String>,
    pub steps: Vec<CheckStep>,
    /// The public log entry of the verification.
    pub log_seq: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
    /// Each kernel's verdict on the run, as the strip of a theorem page shows them; empty until
    /// the check is settled.
    pub kernels: Vec<KernelVerdict>,
    /// What `#eval` printed in the learner's lines, from the build log.
    pub outputs: Vec<String>,
    /// The theorems the check judged: the task's expected names, then the theorems of the
    /// learner's lines, without the names QED gives (`qed_…`); empty until settled.
    pub theorems: Vec<String>,
    /// Every axiom a declaration of the file rests on, `sorryAx` included; empty until settled.
    pub axioms: Vec<String>,
    /// The learner's lines as the checked file holds them, so that a message's line can be
    /// shown in them; empty until settled.
    pub region: String,
}

/// One kernel's verdict on a check's run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KernelVerdict {
    pub name: String,
    pub verdict: crate::read::kernels::Verdict,
    /// False for an advisory kernel: its verdict is shown and did not decide the run.
    pub counts: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckStep {
    pub name: String,
    pub status: String,
}

#[derive(sqlx::FromRow)]
struct CheckRow {
    id: Uuid,
    learner_id: Uuid,
    course: String,
    task: String,
    theorem: String,
    statement_sha256: String,
    candidate_id: Uuid,
    reference_id: Option<Uuid>,
    proof_line: i32,
    region_end: Option<i32>,
    expect: Option<Vec<String>>,
    requirements: serde_json::Value,
    created_at: DateTime<Utc>,
    outcome: Option<String>,
    verification_id: Option<Uuid>,
    detail: Option<String>,
    settled_at: Option<DateTime<Utc>>,
}

const CHECK_COLUMNS: &str = "id, learner_id, course, task, theorem, statement_sha256,
     candidate_id, reference_id, proof_line, region_end, expect, requirements, created_at, outcome,
     verification_id, detail, settled_at";

/// A learner's check, settled first if its verification has finished.
pub async fn check(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    learner: Uuid,
    id: Uuid,
) -> Result<Option<Check>, sqlx::Error> {
    let row: Option<CheckRow> = sqlx::query_as(&format!(
        "select {CHECK_COLUMNS} from learner_checks where id = $1 and learner_id = $2"
    ))
    .bind(id)
    .bind(learner)
    .fetch_optional(pool)
    .await?;
    let Some(mut row) = row else {
        return Ok(None);
    };
    if row.settled_at.is_none() {
        settle_one(pool, blobs, &mut row).await?;
    }
    describe(pool, blobs, &row).await.map(Some)
}

/// The candidates whose changes a learner's check follows: its draft and, for a task that checks
/// a statement, the reference. `None` when the learner has no such check. A stream of the check
/// reads it again when the database announces one of them (`jobs::CHECK_CHANNEL`).
pub async fn check_candidates(
    pool: &PgPool,
    learner: Uuid,
    id: Uuid,
) -> Result<Option<Vec<Uuid>>, sqlx::Error> {
    let row: Option<(Uuid, Option<Uuid>)> = sqlx::query_as(
        "select candidate_id, reference_id from learner_checks where id = $1 and learner_id = $2",
    )
    .bind(id)
    .bind(learner)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(draft, reference)| std::iter::once(draft).chain(reference).collect()))
}

/// Settle every open check of a learner whose verification has finished.
pub async fn settle(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    learner: Uuid,
) -> Result<(), sqlx::Error> {
    let rows: Vec<CheckRow> = sqlx::query_as(&format!(
        "select {CHECK_COLUMNS} from learner_checks
         where learner_id = $1 and settled_at is null order by created_at limit 50"
    ))
    .bind(learner)
    .fetch_all(pool)
    .await?;
    for mut row in rows {
        settle_one(pool, blobs, &mut row).await?;
    }
    Ok(())
}

/// Where the queued interactive verify job of the draft `$1` (its ID as text) stands in claim order
/// (`jobs::claim_within`): how many interactive verify jobs are ready ahead of it, and why it waits
/// on beyond them, `room` while the cluster has no room for its run (`jobs::room_reading`) and
/// `retry` while it waits out the backoff after a fault, else null. No row while the draft has no
/// queued interactive job. The job is found along `jobs_registry_recapture_active_candidate`
/// whatever its key, and only the few interactive jobs are counted (`jobs_ready`).
pub const AHEAD_SQL: &str = concat!(
    "select (select count(*) from jobs a
             where a.state = 'queued' and a.priority < 0 and a.kind = 'verify'
               and a.run_after <= now()
               and (a.priority, a.run_after, a.id) < (j.priority, j.run_after, j.id)),
            case when j.waiting_since is not null or rr.full_since is not null then 'room'
                 when j.run_after > now() then 'retry' end
     from jobs j ",
    room_reading!(),
    " where j.kind = 'verify' and j.state = 'queued' and j.priority < 0
        and j.payload->>'candidate' = $1
      order by j.priority, j.run_after, j.id limit 1"
);

async fn describe(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    row: &CheckRow,
) -> Result<Check, sqlx::Error> {
    // The verify job the check waits for: its draft's own, else the task's reference's, a running
    // one before a queued one. Found along `jobs_registry_recapture_active_candidate`.
    let (candidate_state, job, job_state, claimed): (
        String,
        Option<Uuid>,
        Option<String>,
        Option<DateTime<Utc>>,
    ) = sqlx::query_as(
        "select c.state, j.candidate, j.state, j.locked_at
         from candidates c
         left join lateral (
             select (j.payload->>'candidate')::uuid as candidate, j.state, j.locked_at
             from jobs j
             where j.kind = 'verify' and j.state in ('queued', 'running')
               and j.payload->>'candidate' in ($2, $3)
             order by j.payload->>'candidate' = $2 desc, j.state = 'running' desc,
                      j.priority, j.run_after, j.id
             limit 1) j on true
         where c.id = $1",
    )
    .bind(row.candidate_id)
    .bind(row.candidate_id.to_string())
    .bind(row.reference_id.map(|r| r.to_string()))
    .fetch_one(pool)
    .await?;
    // A draft queued again after an earlier run is queued, not running: the state is its job's.
    let state = if row.settled_at.is_some() {
        "done"
    } else if job_state.as_deref() == Some("running")
        || (job_state.is_none() && candidate_state == "running")
    {
        "running"
    } else {
        "queued"
    };
    // The steps of the run in progress, started since its job was claimed, or of the draft's last
    // run once settled; none while queued, so no earlier run's steps show.
    let run: Option<Uuid> = if state == "queued" {
        None
    } else {
        let (candidate, since) = match (state, job, claimed) {
            ("running", Some(job), since) => (job, since),
            _ => (row.candidate_id, None),
        };
        sqlx::query_scalar(
            "select id from runs where candidate_id = $1 and visibility = 'private'
               and ($2::timestamptz is null or started_at >= $2)
             order by started_at desc, id desc limit 1",
        )
        .bind(candidate)
        .bind(since)
        .fetch_optional(pool)
        .await?
    };
    let steps = match run {
        Some(run) => crate::read::runs::run_steps(pool, run)
            .await?
            .into_iter()
            .map(|s| CheckStep {
                name: s.name,
                status: s.status.label().to_ascii_lowercase(),
            })
            .collect(),
        None => Vec::new(),
    };
    let step = steps
        .iter()
        .find(|s| s.status == "running" || s.status == "failed")
        .map(|s| s.name.clone());
    let log_seq = match row.verification_id {
        Some(v) => {
            sqlx::query_scalar("select seq from log_entries where verification_id = $1")
                .bind(v)
                .fetch_optional(pool)
                .await?
        }
        None => None,
    };
    let found = match (row.settled_at, row.verification_id) {
        (Some(_), Some(v)) => evidence(pool, blobs, row, v).await?,
        _ => Evidence::default(),
    };
    let (ahead, waiting) = match (state, job) {
        ("queued", Some(job)) => sqlx::query_as(AHEAD_SQL)
            .bind(job.to_string())
            .fetch_optional(pool)
            .await?
            .map_or((None, None), |(n, why): (i64, Option<String>)| {
                (Some(n), why)
            }),
        _ => (None, None),
    };
    Ok(Check {
        id: row.id,
        task: row.task.clone(),
        state: state.into(),
        ahead,
        waiting,
        outcome: row.outcome.clone(),
        detail: row.detail.clone(),
        step,
        steps,
        log_seq,
        created_at: row.created_at,
        settled_at: row.settled_at,
        kernels: found.kernels,
        outputs: found.outputs,
        theorems: found.theorems,
        axioms: found.axioms,
        region: found.region,
    })
}

/// What a settled check's run shows beyond its outcome.
#[derive(Default)]
struct Evidence {
    kernels: Vec<KernelVerdict>,
    outputs: Vec<String>,
    theorems: Vec<String>,
    axioms: Vec<String>,
    region: String,
}

/// The kernels' verdicts on a settled check's run, read as a theorem page reads them, the
/// theorems it judged and their axioms, and what `#eval` printed in the learner's lines. The log
/// is read only when those lines hold `#eval`.
async fn evidence(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    row: &CheckRow,
    verification: Uuid,
) -> Result<Evidence, sqlx::Error> {
    let (recorded, result, attestation): (serde_json::Value, String, serde_json::Value) =
        sqlx::query_as("select kernels, result, attestation from verifications where id = $1")
            .bind(verification)
            .fetch_one(pool)
            .await?;
    let kernels = crate::read::kernels::from_json(&recorded)
        .into_iter()
        .map(|k| KernelVerdict {
            name: k.name,
            verdict: k.verdict,
            counts: k.counts,
        })
        .collect();
    let (lines, region) = learner_lines(pool, row).await?;
    let declared = declarations(pool, verification).await?;
    let expect = row.expect.clone().unwrap_or_default();
    let mut theorems: Vec<String> = expect
        .iter()
        .filter(|n| declared.iter().any(|d| &d.name == *n))
        .cloned()
        .collect();
    let mut mine: Vec<(u32, String)> = declared
        .iter()
        .filter(|d| d.kind == "theorem" && !d.name.starts_with("qed_"))
        .filter(|d| !expect.contains(&d.name))
        .filter_map(|d| {
            d.line
                .filter(|l| lines.contains(l))
                .map(|l| (l, d.name.clone()))
        })
        .collect();
    mine.sort();
    theorems.extend(mine.into_iter().map(|(_, n)| n));
    let axioms: Vec<String> = declared
        .iter()
        .flat_map(|d| d.axioms.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut found = Evidence {
        kernels,
        outputs: Vec::new(),
        theorems,
        axioms,
        region: region.clone(),
    };
    let built = match result.as_str() {
        "pass" => Built::Pass,
        "fail" => Built::Fail,
        _ => return Ok(found),
    };
    if !region.contains("#eval") {
        return Ok(found);
    }
    let (messages, _) = build_log(pool, blobs, verification, &attestation, built).await?;
    found.outputs = messages
        .into_iter()
        .filter(|m| m.severity == learn_rules::Severity::Info && lines.contains(&m.line))
        .map(|m| m.text)
        .collect();
    Ok(found)
}

/// The lines of a check's file the learner wrote, and their text.
async fn learner_lines(pool: &PgPool, row: &CheckRow) -> Result<(Range<u32>, String), sqlx::Error> {
    let source: Option<String> = sqlx::query_scalar(
        "select payload #>> '{spec,revision,source,lean}' from candidates where id = $1",
    )
    .bind(row.candidate_id)
    .fetch_one(pool)
    .await?;
    let lines = region_lines(row.proof_line, row.region_end);
    let region = source
        .as_deref()
        .unwrap_or("")
        .lines()
        .enumerate()
        .filter(|(i, _)| lines.contains(&(*i as u32 + 1)))
        .map(|(_, l)| format!("{l}\n"))
        .collect();
    Ok((lines, region))
}

/// What the reference draft of a task says about its expected names.
enum Reference {
    /// Not verified yet: the check waits.
    Pending,
    /// The reference's recorded declarations; every expected name is among them.
    Declarations(Vec<Decl>),
    /// The task's own file did not verify, or lacks a name: a fault of the course, not of the
    /// learner.
    Broken,
}

/// Whether a draft is finished, and not waiting for the worker to try a fault again. A draft that
/// has its verdict, pass or fail, and is queued or running only because a sweep verifies it again
/// is finished too: its own job is not queued or running, so the check reads the verdict it has
/// instead of waiting behind batch work. A draft whose own job runs again, after a fault or for
/// what the course's rules follow (`refresh_draft`), is waited for.
async fn finished(pool: &PgPool, candidate: Uuid) -> Result<Option<String>, sqlx::Error> {
    let (state, verdict, own): (String, bool, bool) = sqlx::query_as(
        "select c.state,
                exists (select 1 from verifications v
                        where v.candidate_id = c.id
                          and v.candidate_input_generation = c.input_generation
                          and v.runner = 'qed' and v.result in ('pass', 'fail')),
                exists (select 1 from jobs where idempotency_key = $2
                                             and state in ('queued', 'running'))
         from candidates c where c.id = $1",
    )
    .bind(candidate)
    .bind(job_key(candidate))
    .fetch_one(pool)
    .await?;
    Ok(match state.as_str() {
        "verified" | "failed" | "skipped" => Some(state),
        // A fault is no verdict: the worker tries the job again after a backoff, and the check waits.
        "fault" if !own => Some(state),
        "queued" | "running" if verdict && !own => Some(state),
        _ => None,
    })
}

/// The latest private verification QED made of a draft: its ID, result and attestation. The
/// latest verdict, pass or fail, comes before a later fault, which is no verdict: a draft that a
/// sweep verifies again keeps the verdict it has ([`finished`]).
async fn latest(
    pool: &PgPool,
    candidate: Uuid,
) -> Result<Option<(Uuid, String, serde_json::Value)>, sqlx::Error> {
    sqlx::query_as(
        "select id, result, attestation from verifications
         where candidate_id = $1 and visibility = 'private' and runner = 'qed'
         order by result in ('pass', 'fail') desc, finished_at desc, id desc limit 1",
    )
    .bind(candidate)
    .fetch_optional(pool)
    .await
}

async fn reference(
    pool: &PgPool,
    candidate: Uuid,
    names: &[String],
) -> Result<Reference, sqlx::Error> {
    if finished(pool, candidate).await?.is_none() {
        return Ok(Reference::Pending);
    }
    let Some((v, result, _)) = latest(pool, candidate).await? else {
        return Ok(Reference::Broken);
    };
    if result != "pass" {
        return Ok(Reference::Broken);
    }
    let found = declarations(pool, v).await?;
    let complete = names.iter().all(|n| {
        found
            .iter()
            .any(|d| &d.name == n && !d.type_sha256.is_empty() && !d.statement_sha256.is_empty())
    });
    Ok(if complete {
        Reference::Declarations(found)
    } else {
        Reference::Broken
    })
}

const FAULT: &str = "QED could not finish the check. Send it again in a few minutes.";

/// Record a check's outcome once its verification and the task's reference have finished. A
/// check whose verification is still going stays open.
async fn settle_one(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    row: &mut CheckRow,
) -> Result<(), sqlx::Error> {
    if finished(pool, row.candidate_id).await?.is_none() {
        return Ok(());
    }
    let (mut outcome, mut detail, verification, project) =
        match latest(pool, row.candidate_id).await? {
            None => ("fault", Some(FAULT.to_string()), None, None),
            Some((v, result, attestation)) if result == "pass" || result == "fail" => {
                let built = if result == "pass" {
                    Built::Pass
                } else {
                    Built::Fail
                };
                match judge(pool, blobs, row, v, built, &attestation).await? {
                    None => return Ok(()),
                    Some((o, d, p)) => (o, d, Some(v), p),
                }
            }
            Some((v, ..)) => ("fault", Some(FAULT.to_string()), Some(v), None),
        };
    let mut tx = pool.begin().await?;
    if outcome == "solved"
        && let Some(fp) = &project
        && let Some(at) = earlier_project(&mut tx, row, fp).await?
    {
        outcome = "same_project";
        detail = Some(format!(
            "This project's statements match a final project that another learner submitted on \
             {}. Final projects must be your own. Change or extend the statements and check again.",
            at.format("%-d %B %Y")
        ));
    }
    let settled: Option<DateTime<Utc>> = sqlx::query_scalar(
        "update learner_checks set outcome = $2, detail = $3, verification_id = $4, settled_at = now()
         where id = $1 and settled_at is null returning settled_at",
    )
    .bind(row.id)
    .bind(outcome)
    .bind(&detail)
    .bind(verification)
    .fetch_optional(&mut *tx)
    .await?;
    if let Some(at) = settled
        && outcome == "solved"
    {
        sqlx::query(
            "insert into learner_solved
                (learner_id, course, task, statement_sha256, check_id, solved_at, project_sha256,
                 project_submitted_at)
             values ($1, $2, $3, $4, $5, $6, $7, case when $7 is not null then $8 end)
             on conflict do nothing",
        )
        .bind(row.learner_id)
        .bind(&row.course)
        .bind(&row.task)
        .bind(&row.statement_sha256)
        .bind(row.id)
        .bind(at)
        .bind(&project)
        .bind(row.created_at)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    row.outcome = Some(outcome.to_string());
    row.detail = detail;
    row.verification_id = verification;
    row.settled_at = settled.or(Some(Utc::now()));
    Ok(())
}

/// When another learner first submitted the project whose fingerprint is `project`, if they did
/// so before this check was sent and their submission solved the final task. Submission time
/// decides, not the moment a check settled (a check settles when its page asks), so a copy that
/// happens to settle first does not lock out the learner who sent the project earlier. Should the
/// later submission settle first, both stand. The learner's own submissions do not count: they
/// may submit their project again. A lock on the fingerprint, held to the end of the transaction
/// that records the solve, keeps two learners who settle the same project at once from both
/// counting.
async fn earlier_project(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    row: &CheckRow,
    project: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!(
            "learn-project:{}:{}:{project}",
            row.course, row.task
        ))
        .execute(&mut **tx)
        .await?;
    sqlx::query_scalar(
        "select min(project_submitted_at) from learner_solved
         where course = $1 and task = $2 and project_sha256 = $3 and learner_id <> $4
           and project_submitted_at < $5",
    )
    .bind(&row.course)
    .bind(&row.task)
    .bind(project)
    .bind(row.learner_id)
    .bind(row.created_at)
    .fetch_one(&mut **tx)
    .await
}

/// What [`judge`] makes of a check: the outcome, what the page says about it, and for a solved
/// final submission the fingerprint of its project.
type Judged = (&'static str, Option<String>, Option<String>);

/// The outcome of a check whose verification passed or failed, or `None` while the task's
/// reference is still being verified.
async fn judge(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    row: &CheckRow,
    verification: Uuid,
    built: Built,
    attestation: &serde_json::Value,
) -> Result<Option<Judged>, sqlx::Error> {
    let Ok(req) = serde_json::from_value::<Requirements>(row.requirements.clone()) else {
        tracing::error!(check = %row.id, "learn: a check's requirements do not read");
        return Ok(Some(("fault", Some(FAULT.to_string()), None)));
    };
    // Checks from before requirements expected the one theorem they name.
    let names = match &row.expect {
        Some(e) if !e.is_empty() => e.clone(),
        _ if row.reference_id.is_some() && !row.theorem.is_empty() => vec![row.theorem.clone()],
        _ => Vec::new(),
    };
    // A failed build has no declarations to compare, so it does not wait for the reference.
    let mut fixed = Vec::new();
    if built == Built::Pass
        && let Some(r) = row.reference_id
    {
        match reference(pool, r, &names).await? {
            Reference::Pending => return Ok(None),
            Reference::Broken => {
                tracing::error!(task = %row.task, reference = %r,
                    "learn: the task's own file did not verify");
                return Ok(Some((
                    "fault",
                    Some("QED could not check the task's own statement. This is a fault in the course, not in your code.".to_string()),
                    None,
                )));
            }
            Reference::Declarations(d) => fixed = d,
        }
    }
    let kernels = if built == Built::Pass {
        match serde_json::from_value::<crate::attestation::Attestation>(attestation.clone()) {
            Ok(att) => crate::listing::counted_kernels(&att),
            Err(_) => {
                return Ok(Some((
                    "fault",
                    Some("QED could not read the evidence of this check.".into()),
                    None,
                )));
            }
        }
    } else {
        Vec::new()
    };
    let declarations = declarations(pool, verification).await?;
    let (lines, region) = learner_lines(pool, row).await?;
    // The log is read when it can decide: a failed build, or a task that wants no warnings.
    let (messages, log_complete) = if built == Built::Fail || req.clean {
        build_log(pool, blobs, verification, attestation, built).await?
    } else {
        (Vec::new(), false)
    };
    // What the file's constants refer to, for the rules that follow them. A graph that does not
    // read is treated as missing: those rules then fail closed.
    let graph = if built == Built::Pass && (!req.forbid.is_empty() || req.equivalent.is_some()) {
        let g: Option<serde_json::Value> =
            sqlx::query_scalar("select graph from module_graphs where verification_id = $1")
                .bind(verification)
                .fetch_optional(pool)
                .await?;
        g.and_then(|g| serde_json::from_value::<ModuleGraph>(g).ok())
    } else {
        None
    };
    let rec = Recorded {
        result: built,
        declarations,
        kernels,
        messages,
        log_complete,
        region_lines: lines,
        region,
        graph,
    };
    let plan = match &req.plan_of {
        Some(task) => plan(pool, row.learner_id, &row.course, task).await?,
        None => None,
    };
    let o = learn_rules::evaluate(&req, &names, &fixed, &rec, plan.as_deref());
    // The final submission's project, the theorems of this file, is compared with other
    // learners' when it settles. Changing or adding a statement makes another project.
    let project = if o.code == "solved" && req.own_project {
        learn_rules::project_sha256(&rec)
    } else {
        None
    };
    Ok(Some((o.code, o.detail, project)))
}

/// The learner's lines from a check's columns. Checks from before `region_end` ran to the end
/// of the file.
fn region_lines(start: i32, end: Option<i32>) -> Range<u32> {
    let start = u32::try_from(start).unwrap_or(1);
    let end = end.and_then(|e| u32::try_from(e).ok()).unwrap_or(u32::MAX);
    start..end.max(start)
}

#[derive(sqlx::FromRow)]
struct DeclRow {
    name: String,
    kind: String,
    type_sha256: String,
    value_sha256: Option<String>,
    statement_sha256: String,
    axioms: Vec<String>,
    uses: Vec<String>,
    closure_sha256: Option<String>,
    line: Option<i32>,
}

/// The declarations a verification recorded.
async fn declarations(pool: &PgPool, verification: Uuid) -> Result<Vec<Decl>, sqlx::Error> {
    let rows: Vec<DeclRow> = sqlx::query_as(
        "select name, kind, type_sha256, value_sha256,
                coalesce(statement_sha256, '') as statement_sha256, axioms, uses, closure_sha256, line
         from declarations where verification_id = $1 order by name",
    )
    .bind(verification)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| Decl {
            name: r.name,
            kind: r.kind,
            type_sha256: r.type_sha256,
            value_sha256: r.value_sha256,
            statement_sha256: r.statement_sha256,
            axioms: r.axioms,
            uses: r.uses,
            closure_sha256: r.closure_sha256,
            line: r.line.and_then(|l| u32::try_from(l).ok()),
        })
        .collect())
}

/// Lean's messages from the build of a verification, and whether they come from the whole log.
/// A failed run's log is that of its failed step; a passing run's, that of its build steps.
async fn build_log(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    verification: Uuid,
    attestation: &serde_json::Value,
    built: Built,
) -> Result<(Vec<learn_rules::Message>, bool), sqlx::Error> {
    use crate::read::runs::{StepStatus, step_log, steps};
    let all = steps(pool, verification, attestation).await?;
    let chosen: Vec<_> = match built {
        Built::Fail => all
            .iter()
            .find(|s| s.status == StepStatus::Failed)
            .into_iter()
            .collect(),
        Built::Pass => all.iter().filter(|s| s.key.starts_with("build")).collect(),
    };
    let mut text = String::new();
    let mut complete = !chosen.is_empty();
    for step in chosen {
        match step_log(pool, blobs, step, attestation).await? {
            Some(log) => {
                complete &= !log.truncated;
                text.push_str(&log.text);
                text.push('\n');
            }
            None => complete = false,
        }
    }
    Ok((learn_rules::messages(&text), complete))
}

/// The theorems of the learner's solved plan for `task`: those in the lines the learner wrote,
/// without the names QED gives (`qed_…`).
async fn plan(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    task: &str,
) -> Result<Option<Vec<Decl>>, sqlx::Error> {
    let solved: Option<(Option<Uuid>, i32, Option<i32>)> = sqlx::query_as(
        "select c.verification_id, c.proof_line, c.region_end
         from learner_solved s join learner_checks c on c.id = s.check_id
         where s.learner_id = $1 and s.course = $2 and s.task = $3
         order by s.solved_at desc limit 1",
    )
    .bind(learner)
    .bind(course)
    .bind(task)
    .fetch_optional(pool)
    .await?;
    let Some((Some(v), start, end)) = solved else {
        return Ok(None);
    };
    let lines = region_lines(start, end);
    Ok(Some(
        declarations(pool, v)
            .await?
            .into_iter()
            .filter(|d| d.kind == "theorem" && !d.name.starts_with("qed_"))
            .filter(|d| d.line.is_some_and(|l| lines.contains(&l)))
            .collect(),
    ))
}

/// Record that a learner passed a module's quiz.
pub async fn pass_quiz(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    module: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into learner_quizzes (learner_id, course, module) values ($1, $2, $3)
         on conflict do nothing",
    )
    .bind(learner)
    .bind(course)
    .bind(module)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record that a learner answered every question of a task right, in the version of the task
/// whose hash is `task_sha256`. The answers themselves are not kept.
pub async fn answer(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    task: &str,
    task_sha256: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into learner_answers (learner_id, course, task, task_sha256) values ($1, $2, $3, $4)
         on conflict do nothing",
    )
    .bind(learner)
    .bind(course)
    .bind(task)
    .bind(task_sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// What a learner found about a registry entry or a pull request, and what QED made of it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Finding {
    pub id: Uuid,
    pub task: String,
    #[serde(skip)]
    pub task_sha256: String,
    /// `registry` or `pull_request`.
    pub kind: String,
    /// The entry or the pull request's address, as the learner gave it.
    pub subject: String,
    #[serde(skip)]
    pub answers: serde_json::Value,
    /// `solved` or `wrong`, which are final, or `waiting` while QED cannot look yet.
    pub state: String,
    pub detail: Option<String>,
    /// The verification the finding was compared with.
    pub verification_id: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
}

const FINDING_COLUMNS: &str = "id, task, task_sha256, kind, subject, answers, state, detail,
     verification_id, created_at, settled_at";

/// A finding to record.
pub struct NewFinding<'a> {
    pub course: &'a str,
    pub task: &'a str,
    pub task_sha256: &'a str,
    /// `registry` or `pull_request`.
    pub kind: &'a str,
    pub subject: &'a str,
    pub answers: &'a serde_json::Value,
    /// `solved`, `wrong` or `waiting`.
    pub state: &'a str,
    pub detail: Option<&'a str>,
    pub verification_id: Option<Uuid>,
}

/// Record a finding. One that is `solved` or `wrong` is settled now.
pub async fn add_finding(
    pool: &PgPool,
    learner: Uuid,
    f: &NewFinding<'_>,
) -> Result<Finding, sqlx::Error> {
    sqlx::query_as(&format!(
        "insert into learner_findings
            (learner_id, course, task, task_sha256, kind, subject, answers, state, detail,
             verification_id, settled_at)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10,
                 case when $8 in ('solved', 'wrong') then now() end)
         returning {FINDING_COLUMNS}"
    ))
    .bind(learner)
    .bind(f.course)
    .bind(f.task)
    .bind(f.task_sha256)
    .bind(f.kind)
    .bind(f.subject)
    .bind(f.answers)
    .bind(f.state)
    .bind(f.detail)
    .bind(f.verification_id)
    .fetch_one(pool)
    .await
}

/// A learner's findings of `kind` that wait for QED to look again, oldest first.
pub async fn waiting_findings(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    kind: &str,
    limit: i64,
) -> Result<Vec<Finding>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {FINDING_COLUMNS} from learner_findings
         where learner_id = $1 and course = $2 and kind = $3 and state = 'waiting'
         order by created_at limit $4"
    ))
    .bind(learner)
    .bind(course)
    .bind(kind)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Settle a waiting finding as `solved` or `wrong`. A finding already settled stays as it is.
pub async fn settle_finding(
    pool: &PgPool,
    id: Uuid,
    state: &str,
    detail: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update learner_findings set state = $2, detail = $3, settled_at = now()
         where id = $1 and state = 'waiting' and $2 in ('solved', 'wrong')",
    )
    .bind(id)
    .bind(state)
    .bind(detail)
    .execute(pool)
    .await?;
    Ok(())
}

/// What a learner has done in a course.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Progress {
    /// Modules whose quiz the learner passed.
    pub quizzes: Vec<String>,
    pub watched: Vec<String>,
    /// Lean task ID to when it was solved.
    pub solved: BTreeMap<String, DateTime<Utc>>,
    /// Questions task ID to when every answer was right.
    pub answered: BTreeMap<String, DateTime<Utc>>,
    /// The learner's findings about entries and pull requests, newest first, for the current
    /// versions of their tasks (at most [`FINDINGS`]).
    pub findings: Vec<Finding>,
    /// Task ID to when a finding about it was first solved, read apart from `findings` so that
    /// no solved task is missed however many findings there are.
    pub found: BTreeMap<String, DateTime<Utc>>,
    /// Checks still running, with their task.
    pub open: Vec<(Uuid, String)>,
}

impl Progress {
    /// Whether a task is done: a Lean task solved, a questions task answered, or a finding
    /// solved.
    pub fn done(&self, task: &str) -> bool {
        self.solved.contains_key(task)
            || self.answered.contains_key(task)
            || self.found.contains_key(task)
    }
}

/// The GitHub login of an account, as GitHub named it when the account last signed in with it.
pub async fn github_login(pool: &PgPool, account: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select login from account_logins where identity_id = $1 and provider = 'github'
         order by seen_at desc limit 1",
    )
    .bind(account)
    .fetch_optional(pool)
    .await
}

/// Findings a progress read returns at most.
const FINDINGS: i64 = 200;

/// What a learner has done. `statements` maps each task to the SHA-256 of its current text; a
/// solution of an earlier version of a task does not count.
pub async fn progress(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    learner: Uuid,
    course: &str,
    statements: &BTreeMap<String, String>,
) -> Result<Progress, sqlx::Error> {
    settle(pool, blobs, learner).await?;
    let watched = sqlx::query_scalar(
        "select episode from learner_episodes where learner_id = $1 and course = $2
         order by watched_at",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let solved: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "select task, statement_sha256, solved_at from learner_solved
         where learner_id = $1 and course = $2",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let open = sqlx::query_as(
        "select id, task from learner_checks
         where learner_id = $1 and course = $2 and settled_at is null order by created_at",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let quizzes = sqlx::query_scalar(
        "select module from learner_quizzes where learner_id = $1 and course = $2 order by module",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let answered: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "select task, task_sha256, answered_at from learner_answers
         where learner_id = $1 and course = $2",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let findings: Vec<Finding> = sqlx::query_as(&format!(
        "select {FINDING_COLUMNS} from learner_findings
         where learner_id = $1 and course = $2 order by created_at desc, id limit $3"
    ))
    .bind(learner)
    .bind(course)
    .bind(FINDINGS)
    .fetch_all(pool)
    .await?;
    // The first solved finding of each task and version.
    let found: Vec<(String, String, DateTime<Utc>)> = sqlx::query_as(
        "select distinct on (task, task_sha256) task, task_sha256, coalesce(settled_at, created_at)
         from learner_findings
         where learner_id = $1 and course = $2 and state = 'solved'
         order by task, task_sha256, settled_at",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let current = |task: &str, sha: &str| statements.get(task).is_some_and(|s| s == sha);
    Ok(Progress {
        quizzes,
        watched,
        solved: solved
            .into_iter()
            .filter(|(task, sha, _)| current(task, sha))
            .map(|(task, _, at)| (task, at))
            .collect(),
        answered: answered
            .into_iter()
            .filter(|(task, sha, _)| current(task, sha))
            .map(|(task, _, at)| (task, at))
            .collect(),
        findings: findings
            .into_iter()
            .filter(|f| current(&f.task, &f.task_sha256))
            .collect(),
        found: found
            .into_iter()
            .filter(|(task, sha, _)| current(task, sha))
            .map(|(task, _, at)| (task, at))
            .collect(),
        open,
    })
}

/// A solved task as a certificate records it.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct Solved {
    pub task: String,
    pub solved_at: DateTime<Utc>,
    /// For a Lean task, the log entry of the learner's check. For a registry trace, the log
    /// entry of the entry's own verification, which QED made of someone else's work.
    pub log_seq: Option<i64>,
    /// What a finding named: the entry's slug for a registry trace, the address for a pull
    /// request. Absent for Lean and question tasks and on certificates issued before it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
}

/// A solved task as the query reads it: task, version, when, log entry, subject.
type SolvedRow = (String, String, DateTime<Utc>, Option<i64>, Option<String>);

/// The solved tasks of a learner, in their current versions (`statements`, as for
/// [`progress`]), with the log entries of their verifications.
pub async fn solved(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    statements: &BTreeMap<String, String>,
) -> Result<Vec<Solved>, sqlx::Error> {
    // Lean tasks with the log entry of their check, questions answered, and findings solved
    // with the log entry of the verification they were compared with, if any.
    // A finding's subject is the entry's slug as QED resolved it, or the pull request's address.
    let rows: Vec<SolvedRow> = sqlx::query_as(
        "select task, sha, at, seq, subject from (
            select s.task, s.statement_sha256 as sha, s.solved_at as at, l.seq,
                   null::text as subject
            from learner_solved s join learner_checks c on c.id = s.check_id
            left join log_entries l on l.verification_id = c.verification_id
            where s.learner_id = $1 and s.course = $2
          union all
            select task, task_sha256, answered_at, null::bigint, null::text from learner_answers
            where learner_id = $1 and course = $2
          union all
            select f.task, f.task_sha256, f.settled_at, l.seq,
                   case when f.kind = 'registry' then coalesce(f.answers->>'entry', f.subject)
                        else f.subject end
            from learner_findings f left join log_entries l on l.verification_id = f.verification_id
            where f.learner_id = $1 and f.course = $2 and f.state = 'solved'
         ) done order by at, task",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    let mut seen = std::collections::BTreeSet::new();
    Ok(rows
        .into_iter()
        .filter(|(task, sha, ..)| statements.get(task) == Some(sha))
        .filter(|(task, ..)| seen.insert(task.clone()))
        .map(|(task, _, solved_at, log_seq, subject)| Solved {
            task,
            solved_at,
            log_seq,
            subject,
        })
        .collect())
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Certificate {
    pub id: String,
    pub account_id: Uuid,
    pub handle: String,
    pub course: String,
    pub part: String,
    pub holder: String,
    pub solved: i32,
    pub total: i32,
    pub tasks: sqlx::types::Json<Vec<Solved>>,
    pub ai_use: Option<String>,
    pub shown: bool,
    pub toolchain: String,
    pub issued_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    /// How the work happened, as it stood at issue; absent on certificates issued before it.
    pub record: Option<sqlx::types::Json<Record>>,
}

const CERT_SELECT: &str = "select c.id, c.account_id, substr(i.handle, 5) as handle, c.course,
     c.part, c.holder, c.solved, c.total, c.tasks, c.ai_use, c.shown, c.toolchain, c.issued_at,
     c.revoked_at, c.record from certificates c join identities i on i.id = c.account_id";

/// A certificate's record of how the work happened (`migrations/0433_certificate_record.sql`):
/// facts from the learner's own rows at issue, stored so that the page never changes.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct Record {
    /// When the first and the last task on the certificate were solved.
    pub worked_from: DateTime<Utc>,
    pub worked_to: DateTime<Utc>,
    /// The checks the learner sent for tasks on the certificate's path that settled with an
    /// outcome other than `fault`.
    pub checks: i64,
    /// The Lean tasks on the path whose first check of the task as it is now, not counting
    /// faults and unsettled checks, solved it.
    pub first_check: i64,
    /// The Lean tasks on the path.
    pub lean_tasks: i64,
    /// The final project, on a certificate whose path has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
}

/// The check that submitted a learner's final project, and its title.
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq)]
pub struct ProjectRef {
    pub task: String,
    pub check: Uuid,
    /// The first theorem of the learner's plan; the course asks for no other title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// The tasks a certificate covers, as the course has them.
pub struct PathTasks<'a> {
    pub tasks: &'a [String],
    /// Those of them that are Lean tasks.
    pub lean: &'a [String],
    /// The final submission and the plan it is built on, when the path has them.
    pub project: Option<(&'a str, &'a str)>,
}

/// The record of a learner's work on a path, from their rows as they are now; `None` when
/// nothing on it is solved. `solved` is what the certificate lists.
pub async fn record(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    statements: &BTreeMap<String, String>,
    path: &PathTasks<'_>,
    solved: &[Solved],
) -> Result<Option<Record>, sqlx::Error> {
    let (Some(worked_from), Some(worked_to)) = (
        solved.iter().map(|s| s.solved_at).min(),
        solved.iter().map(|s| s.solved_at).max(),
    ) else {
        return Ok(None);
    };
    // Only checks that settled with a verdict on the learner's work count: a `fault` is QED's
    // own failure, and a check still running has no outcome yet.
    let checks: i64 = sqlx::query_scalar(
        "select count(*) from learner_checks
         where learner_id = $1 and course = $2 and task = any($3)
           and outcome is not null and outcome <> 'fault'",
    )
    .bind(learner)
    .bind(course)
    .bind(path.tasks)
    .fetch_one(pool)
    .await?;
    // Each Lean task with its current version: a task changed later is solved again, and its
    // first check is the first of that version.
    let (lean, versions): (Vec<&str>, Vec<&str>) = path
        .lean
        .iter()
        .filter_map(|t| statements.get(t).map(|v| (t.as_str(), v.as_str())))
        .unzip();
    let first_check: i64 = sqlx::query_scalar(
        "select count(*) from (
            select distinct on (c.task) c.outcome
            from learner_checks c join unnest($3::text[], $4::text[]) as t(task, sha)
              on t.task = c.task and t.sha = c.statement_sha256
            where c.learner_id = $1 and c.course = $2
              and c.outcome is not null and c.outcome <> 'fault'
            order by c.task, c.created_at, c.id
         ) first where outcome = 'solved'",
    )
    .bind(learner)
    .bind(course)
    .bind(&lean)
    .bind(&versions)
    .fetch_one(pool)
    .await?;
    let project = match path.project {
        Some((task, plan_task)) => {
            let check: Option<Uuid> = sqlx::query_scalar(
                "select check_id from learner_solved
                 where learner_id = $1 and course = $2 and task = $3 and statement_sha256 = $4",
            )
            .bind(learner)
            .bind(course)
            .bind(task)
            .bind(statements.get(task))
            .fetch_optional(pool)
            .await?;
            match check {
                Some(check) => {
                    let title = plan(pool, learner, course, plan_task)
                        .await?
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|d| d.line.map(|l| (l, d.name)))
                        .min()
                        .map(|(_, name)| name);
                    Some(ProjectRef {
                        task: task.to_string(),
                        check,
                        title,
                    })
                }
                None => None,
            }
        }
        None => None,
    };
    Ok(Some(Record {
        worked_from,
        worked_to,
        checks,
        first_check,
        lean_tasks: lean.len() as i64,
        project,
    }))
}

/// A final project as its certificate shows it: what the check that submitted it judged.
#[derive(Debug, Clone, Serialize)]
pub struct Project {
    /// The learner's theorems in the order of the file: kind, name, pretty-printed type.
    pub theorems: Vec<(String, String, String)>,
    pub outcome: Option<String>,
    /// When the verification of the check's file finished.
    pub checked_at: DateTime<Utc>,
    pub kernels: Vec<KernelVerdict>,
    /// Every axiom a declaration of the file rests on.
    pub axioms: Vec<String>,
    pub log_seq: Option<i64>,
}

/// A check as [`project`] reads it: verification, outcome, first and end line of the learner's.
type ProjectCheckRow = (Option<Uuid>, Option<String>, i32, Option<i32>);
/// A declaration as [`project`] reads it: name, kind, pretty-printed type, line, axioms.
type ProjectDeclRow = (String, String, String, Option<i32>, Vec<String>);

/// The final project a certificate's record names, by its check; `None` when the check has no
/// verification.
pub async fn project(pool: &PgPool, check: Uuid) -> Result<Option<Project>, sqlx::Error> {
    let row: Option<ProjectCheckRow> = sqlx::query_as(
        "select verification_id, outcome, proof_line, region_end from learner_checks where id = $1",
    )
    .bind(check)
    .fetch_optional(pool)
    .await?;
    let Some((Some(verification), outcome, start, end)) = row else {
        return Ok(None);
    };
    let (recorded, checked_at, log_seq): (serde_json::Value, DateTime<Utc>, Option<i64>) =
        sqlx::query_as(
            "select v.kernels, v.finished_at, l.seq from verifications v
             left join log_entries l on l.verification_id = v.id where v.id = $1",
        )
        .bind(verification)
        .fetch_one(pool)
        .await?;
    let declared: Vec<ProjectDeclRow> = sqlx::query_as(
        "select name, kind, type_text, line, axioms from declarations where verification_id = $1",
    )
    .bind(verification)
    .fetch_all(pool)
    .await?;
    let lines = region_lines(start, end);
    let mut theorems: Vec<(u32, String, String, String)> = declared
        .iter()
        .filter(|(name, kind, ..)| kind == "theorem" && !name.starts_with("qed_"))
        .filter_map(|(name, kind, ty, line, _)| {
            line.and_then(|l| u32::try_from(l).ok())
                .filter(|l| lines.contains(l))
                .map(|l| (l, kind.clone(), name.clone(), ty.clone()))
        })
        .collect();
    theorems.sort();
    let axioms = declared
        .iter()
        .flat_map(|d| d.4.iter().cloned())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok(Some(Project {
        theorems: theorems
            .into_iter()
            .map(|(_, kind, name, ty)| (kind, name, ty))
            .collect(),
        outcome,
        checked_at,
        kernels: crate::read::kernels::from_json(&recorded)
            .into_iter()
            .map(|k| KernelVerdict {
                name: k.name,
                verdict: k.verdict,
                counts: k.counts,
            })
            .collect(),
        axioms,
        log_seq,
    }))
}

/// What a new certificate says.
pub struct Issue<'a> {
    pub course: &'a str,
    /// The Lean release every listed task was checked with.
    pub toolchain: &'a str,
    pub part: &'a str,
    pub holder: &'a str,
    pub total: i32,
    pub ai_use: Option<&'a str>,
    pub shown: bool,
    pub tasks: &'a [Solved],
    pub record: Option<&'a Record>,
}

/// Issue a certificate, or return the one the account has for this course and part. Its ID is
/// eight characters of Crockford's base 32.
pub async fn issue(pool: &PgPool, account: Uuid, i: &Issue<'_>) -> Result<String, sqlx::Error> {
    if let Some(id) = sqlx::query_scalar(
        "select id from certificates where account_id = $1 and course = $2 and part = $3",
    )
    .bind(account)
    .bind(i.course)
    .bind(i.part)
    .fetch_optional(pool)
    .await?
    {
        return Ok(id);
    }
    loop {
        let id = new_id();
        let done = sqlx::query(
            "insert into certificates
                (id, account_id, course, part, holder, solved, total, tasks, ai_use, shown, toolchain,
                 record)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12)
             on conflict do nothing",
        )
        .bind(&id)
        .bind(account)
        .bind(i.course)
        .bind(i.part)
        .bind(i.holder)
        .bind(i.tasks.len() as i32)
        .bind(i.total)
        .bind(sqlx::types::Json(i.tasks))
        .bind(i.ai_use)
        .bind(i.shown)
        .bind(i.toolchain)
        .bind(i.record.map(sqlx::types::Json))
        .execute(pool)
        .await?;
        if done.rows_affected() == 1 {
            return Ok(id);
        }
        // Either the ID was taken, or another request issued this certificate meanwhile.
        if let Some(id) = sqlx::query_scalar(
            "select id from certificates where account_id = $1 and course = $2 and part = $3",
        )
        .bind(account)
        .bind(i.course)
        .bind(i.part)
        .fetch_optional(pool)
        .await?
        {
            return Ok(id);
        }
    }
}

fn new_id() -> String {
    const ALPHABET: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    use rand_core::RngCore;
    let mut b = [0u8; 8];
    rand_core::OsRng.fill_bytes(&mut b);
    b.iter()
        .map(|x| ALPHABET[(*x & 31) as usize] as char)
        .collect()
}

/// A certificate by its ID, with or without the hyphen and in any letter case.
pub async fn certificate(pool: &PgPool, id: &str) -> Result<Option<Certificate>, sqlx::Error> {
    let id: String = id
        .chars()
        .filter(|c| *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if id.len() != 8 {
        return Ok(None);
    }
    sqlx::query_as(&format!("{CERT_SELECT} where c.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

/// An account's certificates, newest first; only those it shows unless `all`.
pub async fn certificates(
    pool: &PgPool,
    account: Uuid,
    all: bool,
) -> Result<Vec<Certificate>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{CERT_SELECT} where c.account_id = $1 and c.revoked_at is null and (c.shown or $2)
         order by c.issued_at desc"
    ))
    .bind(account)
    .bind(all)
    .fetch_all(pool)
    .await
}

/// Show a certificate on its holder's profile, or not. False when it is not theirs.
pub async fn set_shown(
    pool: &PgPool,
    account: Uuid,
    id: &str,
    shown: bool,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query("update certificates set shown = $3 where id = $1 and account_id = $2")
        .bind(id)
        .bind(account)
        .bind(shown)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

/// Correct the name on a certificate. Its ID and address stay.
pub async fn rename(
    pool: &PgPool,
    account: Uuid,
    id: &str,
    holder: &str,
) -> Result<bool, sqlx::Error> {
    let r = sqlx::query("update certificates set holder = $3 where id = $1 and account_id = $2")
        .bind(id)
        .bind(account)
        .bind(holder)
        .execute(pool)
        .await?;
    Ok(r.rows_affected() == 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_outcome_is_allowed_by_the_schema() {
        let migration = include_str!("../../../../migrations/0432_learn_project_fingerprint.sql");
        for code in learn_rules::CODES {
            assert!(migration.contains(&format!("'{code}'")), "{code}");
        }
    }

    /// A check added with its column, or a constraint added without `not valid`, scans the whole
    /// table under the `alter`'s ACCESS EXCLUSIVE lock; on `declarations` every page would wait.
    #[test]
    fn the_course_migrations_add_checks_without_a_scan() {
        let migrations = [
            include_str!("../../../../migrations/0429_learn_requirements.sql"),
            include_str!("../../../../migrations/0430_learn_outcomes.sql"),
            include_str!("../../../../migrations/0431_course_module_graphs.sql"),
            include_str!("../../../../migrations/0432_learn_project_fingerprint.sql"),
            include_str!("../../../../migrations/0433_certificate_record.sql"),
        ];
        for sql in migrations {
            let code: String = sql
                .lines()
                .filter(|l| !l.trim_start().starts_with("--"))
                .collect::<Vec<_>>()
                .join("\n");
            // `check (`, not `check`: table names such as `learner_checks` hold the word.
            let checks = |s: &str| s.split_whitespace().any(|w| w == "check" || w == "check(");
            for statement in code.split(';').map(str::trim) {
                if !statement.starts_with("alter table") {
                    continue;
                }
                for clause in statement.split(",\n") {
                    assert!(
                        !(clause.contains("add column") && checks(clause)),
                        "a check added with its column scans the table: {clause}"
                    );
                }
                if statement.contains("add constraint") && checks(statement) {
                    assert!(
                        statement.ends_with("not valid"),
                        "a check is added without `not valid`: {statement}"
                    );
                }
            }
        }
    }

    #[test]
    fn older_checks_run_to_the_end_of_the_file() {
        assert_eq!(region_lines(5, Some(8)), 5..8);
        assert!(region_lines(5, None).contains(&1000));
        assert_eq!(region_lines(5, Some(3)), 5..5);
    }

    #[test]
    fn certificate_ids_use_crockford_base_32() {
        for _ in 0..100 {
            let id = new_id();
            assert_eq!(id.len(), 8);
            assert!(
                id.chars()
                    .all(|c| "0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(c))
            );
        }
    }
}
