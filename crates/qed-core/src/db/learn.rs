//! Learners of the course on `/learn`: watched episodes, checked proofs, solved tasks and
//! certificates (`migrations/0314_native_learn.sql`, docs/learn.md).
//!
//! A proof is checked by the verification pipeline like any native revision, as a private draft
//! of the course's identity. A task is solved when that verification passed, its theorem has the
//! exported type of the same theorem in the reference draft (the task's file with `sorry` as the
//! proof), and it rests only on Lean's standard axioms, as `listing::judge` decides for the
//! registry. The type is compared because a learner's text can end the proof and declare
//! anything after it; the place of the statement in the file proves nothing.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use qed_source::Revision;
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use crate::blob::BlobStore;
use crate::db::native::{self, Account};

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
        "insert into learner_solved (learner_id, course, task, statement_sha256, check_id, solved_at)
         select $2, course, task, statement_sha256, check_id, solved_at from learner_solved
         where learner_id = $1
         on conflict (learner_id, course, task, statement_sha256) do update
            set check_id = case when excluded.solved_at < learner_solved.solved_at
                                then excluded.check_id else learner_solved.check_id end,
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
    sqlx::query("delete from learners where id = $1")
        .bind(guest)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Merged {
        episodes,
        solved,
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

/// A proof to check: the file QED builds, the reference file with `sorry` as the proof, and
/// where in the file the learner's text starts.
pub struct Submission<'a> {
    pub course: &'a str,
    pub task: &'a str,
    pub theorem: &'a str,
    /// SHA-256 of the task's preamble and statement: a solution counts for this text only.
    pub statement_sha256: &'a str,
    pub revision: &'a Revision,
    pub reference: &'a Revision,
    pub proof_line: i32,
}

/// Queue a learner's proof. The same file sent again, by anyone, shares its verification.
pub async fn submit(pool: &PgPool, learner: Uuid, s: &Submission<'_>) -> Result<Uuid, Error> {
    let owner: Uuid = sqlx::query_scalar("select id from identities where handle = $1")
        .bind(COURSE_IDENTITY)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NoIdentity)?;
    let account = Account {
        id: owner,
        name: COURSE_OWNER.into(),
    };
    let (candidate, new) = native::enqueue(pool, &account, s.course, s.revision).await?;
    let (reference, new_reference) = native::enqueue(pool, &account, s.course, s.reference).await?;
    // Course checks wait behind the registry's own work (lower priority values run first).
    for (c, created) in [(candidate, new), (reference, new_reference)] {
        if created {
            sqlx::query(
                "update jobs set priority = 300 where idempotency_key = $1 and state = 'queued'",
            )
            .bind(job_key(c))
            .execute(pool)
            .await?;
        }
    }
    for c in [candidate, reference] {
        retry_fault(pool, c).await?;
    }
    let id = sqlx::query_scalar(
        "insert into learner_checks
            (learner_id, course, task, theorem, statement_sha256, candidate_id, reference_id, proof_line)
         values ($1, $2, $3, $4, $5, $6, $7, $8) returning id",
    )
    .bind(learner)
    .bind(s.course)
    .bind(s.task)
    .bind(s.theorem)
    .bind(s.statement_sha256)
    .bind(candidate)
    .bind(reference)
    .bind(s.proof_line)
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
async fn retry_fault(pool: &PgPool, candidate: Uuid) -> Result<(), sqlx::Error> {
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
                         locked_by = null, lease_expires_at = null, updated_at = now()
         where idempotency_key = $1 and state in ('done', 'failed')",
    )
    .bind(job_key(candidate))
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

/// A check as the episode page shows it.
#[derive(Debug, Clone, Serialize)]
pub struct Check {
    pub id: Uuid,
    pub task: String,
    /// `queued`, `running` or `done`.
    pub state: String,
    pub outcome: Option<String>,
    pub detail: Option<String>,
    /// The step running now, or the step that failed, in the engine's words.
    pub step: Option<String>,
    pub steps: Vec<CheckStep>,
    /// The public log entry of the verification.
    pub log_seq: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub settled_at: Option<DateTime<Utc>>,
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
    reference_id: Uuid,
    proof_line: i32,
    created_at: DateTime<Utc>,
    outcome: Option<String>,
    verification_id: Option<Uuid>,
    detail: Option<String>,
    settled_at: Option<DateTime<Utc>>,
}

const CHECK_COLUMNS: &str = "id, learner_id, course, task, theorem, statement_sha256,
     candidate_id, reference_id, proof_line, created_at, outcome, verification_id, detail,
     settled_at";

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
    describe(pool, &row).await.map(Some)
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

async fn describe(pool: &PgPool, row: &CheckRow) -> Result<Check, sqlx::Error> {
    let (state, run): (String, Option<Uuid>) = sqlx::query_as(
        "select c.state, (select id from runs where candidate_id = c.id and visibility = 'private'
                          order by started_at desc, id desc limit 1)
         from candidates c where c.id = $1",
    )
    .bind(row.candidate_id)
    .fetch_one(pool)
    .await?;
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
    let state = if row.settled_at.is_some() {
        "done"
    } else if state == "running" || run.is_some() {
        "running"
    } else {
        "queued"
    };
    Ok(Check {
        id: row.id,
        task: row.task.clone(),
        state: state.into(),
        outcome: row.outcome.clone(),
        detail: row.detail.clone(),
        step,
        steps,
        log_seq,
        created_at: row.created_at,
        settled_at: row.settled_at,
    })
}

/// What the reference draft of a task says about its theorem.
enum Reference {
    /// Not verified yet: the check waits.
    Pending,
    /// The exported type of the task's theorem.
    Type(String),
    /// The task's own file did not verify: a fault of the course, not of the learner.
    Broken,
}

/// Whether a draft is finished, and not waiting for the worker to try a fault again.
async fn finished(pool: &PgPool, candidate: Uuid) -> Result<Option<String>, sqlx::Error> {
    let state: String = sqlx::query_scalar("select state from candidates where id = $1")
        .bind(candidate)
        .fetch_one(pool)
        .await?;
    if !matches!(state.as_str(), "verified" | "failed" | "fault" | "skipped") {
        return Ok(None);
    }
    // A fault is no verdict: the worker tries the job again after a backoff, and the check waits.
    if state == "fault" {
        let retrying: bool = sqlx::query_scalar(
            "select exists (select 1 from jobs where idempotency_key = $1
                            and state in ('queued', 'running'))",
        )
        .bind(job_key(candidate))
        .fetch_one(pool)
        .await?;
        if retrying {
            return Ok(None);
        }
    }
    Ok(Some(state))
}

/// The latest private verification QED made of a draft: its ID, result and attestation.
async fn latest(
    pool: &PgPool,
    candidate: Uuid,
) -> Result<Option<(Uuid, String, serde_json::Value)>, sqlx::Error> {
    sqlx::query_as(
        "select id, result, attestation from verifications
         where candidate_id = $1 and visibility = 'private' and runner = 'qed'
         order by finished_at desc, id desc limit 1",
    )
    .bind(candidate)
    .fetch_optional(pool)
    .await
}

async fn reference(
    pool: &PgPool,
    candidate: Uuid,
    theorem: &str,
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
    let ty: Option<String> = sqlx::query_scalar(
        "select type_sha256 from declarations
         where verification_id = $1 and name = $2 and kind = 'theorem'",
    )
    .bind(v)
    .bind(theorem)
    .fetch_optional(pool)
    .await?;
    Ok(ty
        .filter(|t| !t.is_empty())
        .map_or(Reference::Broken, Reference::Type))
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
    let (outcome, detail, verification) = match latest(pool, row.candidate_id).await? {
        None => ("fault", Some(FAULT.to_string()), None),
        Some((v, result, attestation)) if result == "pass" => {
            match reference(pool, row.reference_id, &row.theorem).await? {
                Reference::Pending => return Ok(()),
                Reference::Broken => {
                    tracing::error!(task = %row.task, reference = %row.reference_id,
                        "learn: the task's own file did not verify");
                    (
                        "fault",
                        Some("QED could not check the task's own statement. This is a fault in the course, not in your proof.".to_string()),
                        Some(v),
                    )
                }
                Reference::Type(expected) => {
                    let (o, d) = judge(pool, v, &attestation, &row.theorem, &expected).await?;
                    (o, d, Some(v))
                }
            }
        }
        Some((v, result, attestation)) if result == "fail" => (
            "failed",
            Some(lean_error(pool, blobs, v, &attestation, row.proof_line).await?),
            Some(v),
        ),
        Some((v, ..)) => ("fault", Some(FAULT.to_string()), Some(v)),
    };
    let mut tx = pool.begin().await?;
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
            "insert into learner_solved (learner_id, course, task, statement_sha256, check_id, solved_at)
             values ($1, $2, $3, $4, $5, $6) on conflict do nothing",
        )
        .bind(row.learner_id)
        .bind(&row.course)
        .bind(&row.task)
        .bind(&row.statement_sha256)
        .bind(row.id)
        .bind(at)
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

/// The outcome for the task's theorem in a passing verification, whose exported type must be
/// `expected`, the reference's.
async fn judge(
    pool: &PgPool,
    verification: Uuid,
    attestation: &serde_json::Value,
    theorem: &str,
    expected: &str,
) -> Result<(&'static str, Option<String>), sqlx::Error> {
    let found: Option<(Vec<String>, String)> = sqlx::query_as(
        "select axioms, type_sha256 from declarations
         where verification_id = $1 and name = $2 and kind = 'theorem'",
    )
    .bind(verification)
    .bind(theorem)
    .fetch_optional(pool)
    .await?;
    if let Some((_, ty)) = &found
        && ty != expected
    {
        return Ok((
            "changed",
            Some(format!(
                "The theorem {theorem} in the file does not have the task's statement. Put only the proof under the statement."
            )),
        ));
    }
    let Some((axioms, _)) = found else {
        return Ok((
            "missing",
            Some(format!(
                "The file built, but it has no theorem called {theorem}. Keep the statement as it is."
            )),
        ));
    };
    let Ok(att) = serde_json::from_value::<crate::attestation::Attestation>(attestation.clone())
    else {
        return Ok((
            "fault",
            Some("QED could not read the evidence of this check.".into()),
        ));
    };
    let kernels = crate::listing::counted_kernels(&att);
    let judgement = crate::listing::judge(&axioms, &kernels);
    Ok(match judgement.status {
        "verified" => ("solved", None),
        "incomplete" | "open" => (
            "sorry",
            Some("The proof still contains sorry. Lean accepts it and marks it unfinished.".into()),
        ),
        "conditional" => {
            let extra: Vec<&str> = axioms
                .iter()
                .map(String::as_str)
                .filter(|a| !crate::listing::STANDARD_AXIOMS.contains(a))
                .collect();
            (
                "axioms",
                Some(format!(
                    "Lean accepted the proof, but it rests on {}, beyond Lean's standard axioms.",
                    extra.join(", ")
                )),
            )
        }
        _ => (
            "fault",
            Some("Too few of QED's kernels accepted this check. Send it again later.".into()),
        ),
    })
}

/// Lean's first error in the build of a failed verification, with lines counted from the start
/// of the learner's proof.
async fn lean_error(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    verification: Uuid,
    attestation: &serde_json::Value,
    proof_line: i32,
) -> Result<String, sqlx::Error> {
    let steps = crate::read::runs::steps(pool, verification, attestation).await?;
    let failed = steps
        .iter()
        .find(|s| s.status == crate::read::runs::StepStatus::Failed);
    if let Some(step) = failed
        && let Some(log) = crate::read::runs::step_log(pool, blobs, step, attestation).await?
        && let Some(msg) = first_error(&log.text, proof_line)
    {
        return Ok(msg);
    }
    Ok("Lean could not build the file. Open it in the Lean playground to see the message.".into())
}

/// The first `error:` message of a Lean build log, its line counted from `proof_line`.
pub fn first_error(log: &str, proof_line: i32) -> Option<String> {
    let lines: Vec<&str> = log.lines().collect();
    for (i, l) in lines.iter().enumerate() {
        let Some((line, col, rest)) = position(l) else {
            continue;
        };
        let Some(msg) = rest.trim_start().strip_prefix("error:") else {
            if !l.trim_start().starts_with("error:") {
                continue;
            }
            // `error: Proof.lean:4:2: message`
            let msg = rest.trim();
            return Some(message(line, col, msg, &lines[i + 1..], proof_line));
        };
        return Some(message(line, col, msg.trim(), &lines[i + 1..], proof_line));
    }
    None
}

fn message(line: i32, col: i32, first: &str, after: &[&str], proof_line: i32) -> String {
    let mut out = if line >= proof_line {
        format!("Line {} of your proof", line - proof_line + 1)
    } else {
        format!("Line {line}, column {}, of the file", col + 1)
    };
    out.push_str(": ");
    out.push_str(first);
    for l in after.iter().take(14) {
        let t = l.trim_start();
        if position(l).is_some()
            || t.starts_with("error:")
            || t.starts_with("warning:")
            || t.starts_with('✖')
            || t.starts_with('⚠')
            || t.starts_with("Some required")
            || t.starts_with("Build completed")
        {
            break;
        }
        out.push('\n');
        out.push_str(l);
    }
    out.trim_end().to_string()
}

/// `(line, column, rest)` of a line holding `<file>.lean:<line>:<col>:`.
fn position(l: &str) -> Option<(i32, i32, &str)> {
    let i = l.find(".lean:")?;
    let rest = &l[i + ".lean:".len()..];
    let (line, rest) = rest.split_once(':')?;
    let (col, rest) = rest.split_once(':')?;
    Some((line.trim().parse().ok()?, col.trim().parse().ok()?, rest))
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

/// What a learner has done in a course.
#[derive(Debug, Default, Clone, Serialize)]
pub struct Progress {
    /// Modules whose quiz the learner passed.
    pub quizzes: Vec<String>,
    pub watched: Vec<String>,
    /// Task ID to when it was solved.
    pub solved: BTreeMap<String, DateTime<Utc>>,
    /// Checks still running, with their task.
    pub open: Vec<(Uuid, String)>,
}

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
    Ok(Progress {
        quizzes,
        watched,
        solved: solved
            .into_iter()
            .filter(|(task, sha, _)| statements.get(task) == Some(sha))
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
    pub log_seq: Option<i64>,
}

/// The solved tasks of a learner, in their current versions (`statements`, as for
/// [`progress`]), with the log entries of their verifications.
pub async fn solved(
    pool: &PgPool,
    learner: Uuid,
    course: &str,
    statements: &BTreeMap<String, String>,
) -> Result<Vec<Solved>, sqlx::Error> {
    let rows: Vec<(String, String, DateTime<Utc>, Option<i64>)> = sqlx::query_as(
        "select s.task, s.statement_sha256, s.solved_at, l.seq
         from learner_solved s join learner_checks c on c.id = s.check_id
         left join log_entries l on l.verification_id = c.verification_id
         where s.learner_id = $1 and s.course = $2 order by s.solved_at, s.task",
    )
    .bind(learner)
    .bind(course)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .filter(|(task, sha, ..)| statements.get(task) == Some(sha))
        .map(|(task, _, solved_at, log_seq)| Solved {
            task,
            solved_at,
            log_seq,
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
}

const CERT_SELECT: &str = "select c.id, c.account_id, substr(i.handle, 5) as handle, c.course,
     c.part, c.holder, c.solved, c.total, c.tasks, c.ai_use, c.shown, c.toolchain, c.issued_at,
     c.revoked_at from certificates c join identities i on i.id = c.account_id";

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
                (id, account_id, course, part, holder, solved, total, tasks, ai_use, shown, toolchain)
             values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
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
    fn the_first_error_counts_lines_from_the_proof() {
        let log = "✔ [1/3] Built Lean\n\
                   error: ./././Proof.lean:6:2: unsolved goals\n\
                   case succ\n\
                   k : Nat\n\
                   ⊢ 0 + (k + 1) = k + 1\n\
                   error: Lean exited with code 1\n\
                   Some required builds logged failures:";
        let m = first_error(log, 5).unwrap();
        assert_eq!(
            m,
            "Line 2 of your proof: unsolved goals\ncase succ\nk : Nat\n⊢ 0 + (k + 1) = k + 1"
        );
        let other = "Proof.lean:2:0: error: unknown identifier 'foo'";
        assert_eq!(
            first_error(other, 5).unwrap(),
            "Line 2, column 1, of the file: unknown identifier 'foo'"
        );
        assert!(first_error("Build completed successfully.", 5).is_none());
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
