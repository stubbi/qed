//! The rows of the library image replays QED ran from 13 to 19 Dec 2026, one per root, and the
//! sets of passing roots that cover an image (`migrations/0415_library_replays.sql`, ADR 0048).
//!
//! QED no longer replays library images: ADR 0058 takes the pinned images as given and removed
//! the worker's replay loop, its holds on verify jobs and the room it kept. The rows, records and
//! sets stay as history. A run recorded while a sealed set covered its image names that set, and
//! its record and every later reading check that the database holds it ([`set_holds`]). Verify
//! jobs that a worker of an earlier release held for a replay are let go when a worker starts
//! ([`release_holds`]).

use serde_json::Value;
use sqlx::PgPool;

use crate::library_replay::{LibraryReplayRef, LibraryReplaySet};

/// What the recorded rows mean: a root's fault stayed after this many attempts (ADR 0048, decision
/// 4). The status shows it beside each root that did not pass.
pub const MAX_ATTEMPTS: i32 = 3;

/// Runs of a root that used no attempt though they ended without a record: its worker stopped,
/// or the cluster had no room for a step's retry with more memory (ADR 0048, decision 4). Once a
/// root's interruptions were used, a takeover or a refused retry used an attempt. The status shows
/// a root's interruptions beside it.
pub const MAX_INTERRUPTIONS: i32 = 40;

/// Whether the database holds the replay set `r` names, for the image and kernels it names, and no
/// root of that replay failed. Checked when a run that names it is recorded, so that a run lists
/// only on a replay QED recorded.
pub async fn set_holds<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    r: &LibraryReplayRef,
) -> anyhow::Result<bool> {
    let Some(image) = crate::library_replay::image_sha256(&r.image) else {
        return Ok(false);
    };
    if !r.valid() {
        return Ok(false);
    }
    let set: Option<Value> = sqlx::query_scalar(
        "select s.set from library_replay_sets s
         where s.sha256 = $1 and s.image_sha256 = $2 and s.kernels_sha256 = $3
           and s.modules_sha256 = $4
           and not exists (select 1 from library_replays f where f.image_sha256 = $2
                           and f.kernels_sha256 = $3 and f.state = 'fail')",
    )
    .bind(&r.set_sha256)
    .bind(image)
    .bind(&r.kernels_sha256)
    .bind(&r.modules_sha256)
    .fetch_optional(exec)
    .await?;
    let Some(set) = set else { return Ok(false) };
    let set: LibraryReplaySet = serde_json::from_value(set)?;
    Ok(set.reference()? == *r)
}

/// What a held job and its candidate said, around the environment's ID.
const HOLD_WHY: &str = "waiting for QED's replay of the library of environment ";
const HOLD_WHY_END: &str = ": a run in it is listed only once that replay is sealed";

/// Let held verify jobs go: every job a worker of an earlier release held for a library replay
/// (ADR 0048, decision 7) is due at once, and its queued candidate no longer says it waits for
/// the replay. A job claimed or put back since its hold is left as it is. The worker runs this when
/// it starts (`app::release_replay_holds`); it is idempotent, since a hold it lets go is removed.
/// Returns how many jobs are due.
pub async fn release_holds(pool: &PgPool) -> anyhow::Result<u64> {
    let due: i64 = sqlx::query_scalar(
        "with released as (
            delete from library_replay_holds
            returning job_id, environment_id, until
         ), due as (
            update jobs j set run_after = now(), last_error = null, updated_at = now()
            from released r
            where j.id = r.job_id and j.state = 'queued' and j.run_after = r.until
            returning j.payload, r.environment_id
         ), candidate as (
            update candidates c set reason = null, updated_at = now()
            from due d
            where c.id = case
                      when pg_input_is_valid(d.payload->>'candidate', 'uuid')
                      then (d.payload->>'candidate')::uuid end
              and c.state = 'queued' and c.reason = $1 || d.environment_id || $2
            returning c.id
         )
         select count(*) from due",
    )
    .bind(HOLD_WHY)
    .bind(HOLD_WHY_END)
    .fetch_one(pool)
    .await?;
    Ok(due as u64)
}

#[cfg(test)]
pub(crate) mod tests;
