//! An opt-in, non-preemptive small-job borrower of the existing class reservations.
//!
//! All participating workers must use the same configured reservations and claim
//! policy. The existing global verify advisory lock serializes the capacity
//! read and lease. It does not preempt running work or alter lease ownership.

use std::collections::BTreeMap;

use anyhow::ensure;
use sqlx::{PgPool, Postgres};

use super::{Job, batch_turn, lock_claim};

/// Immutable positive class reservations for one elastic worker deployment.
/// Omitted or zero classes remain parked. Only the S verify class can borrow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ElasticClasses {
    slots: BTreeMap<String, i64>,
    total: i64,
}

impl ElasticClasses {
    pub fn new(classes: &BTreeMap<String, usize>) -> anyhow::Result<Self> {
        let mut slots = BTreeMap::new();
        let mut total = 0i64;
        for (class, &count) in classes {
            ensure!(
                ["S", "M", "L", "XL"].contains(&class.as_str()),
                "unknown elastic cost class"
            );
            let count = i64::try_from(count)?;
            total = total
                .checked_add(count)
                .ok_or_else(|| anyhow::anyhow!("elastic slot count overflow"))?;
            if count > 0 {
                slots.insert(class.clone(), count);
            }
        }
        ensure!(total <= 4096, "elastic slot count exceeds 4096");
        Ok(Self { slots, total })
    }

    pub fn total_slots(&self) -> usize {
        // The constructor bounds this to 4096.
        self.total as usize
    }

    /// An observed global count, not a per-worker claim counter. All running
    /// jobs of the class hold a reservation, whichever worker leased them.
    pub async fn borrowed_slots(&self, pool: &PgPool) -> Result<i64, sqlx::Error> {
        let Some(reserved) = self.slots.get("S") else {
            return Ok(0);
        };
        let active: i64 = sqlx::query_scalar(
            "select count(distinct coalesce(run_group, id)) from jobs
             where state = 'running' and cost_class = 'S'",
        )
        .fetch_one(pool)
        .await?;
        Ok((active - reserved).max(0))
    }
}

/// A lease through the ordinary queue, with its scheduling classification at
/// the time of the claim. Whether a currently running small job counts as an
/// excess slot can change as other running jobs finish.
#[derive(Debug)]
pub struct ElasticClaim {
    pub job: Job,
    pub borrowed: bool,
}

// One bounded index range per allowed class/kind and priority band ($5 to $6).
// Do not sort or walk the backlog of a class without a reservation. The
// skip-locked rows retain the established queue's row lock semantics, including
// concurrent completion and job updates. Keep priority ordering within each
// class. The oldest ready class candidate comes first across classes, so a room
// smaller than the sum of reservations cannot keep the older class behind new
// higher-priority arrivals in another class. Interactive jobs are a band of
// their own, taken before or after batch work ([`super::BATCH_TURN`]). At most
// 4 * 3 candidate rows are locked per take, and a claim makes at most four takes.
const ELASTIC_CLAIM: &str = "
    update jobs set state = 'running', locked_by = $1, locked_at = statement_timestamp(),
                    lease_expires_at = statement_timestamp() + make_interval(secs => $3),
                    attempts = attempts + 1, waiting_since = null, run_group = null,
                    updated_at = statement_timestamp()
    where id = (
        select reserved.id
        from unnest($4::text[]) as classes(cost_class)
        cross join lateral (
            select candidate.id, candidate.priority, candidate.run_after
            from unnest($2::text[]) as kinds(kind)
            cross join lateral (
                select j.id, j.priority, j.run_after
                from jobs j
                where j.state = 'queued' and j.run_after <= statement_timestamp()
                  and j.cost_class = classes.cost_class and j.kind = kinds.kind
                  and j.priority between $5 and $6
                order by j.priority, j.run_after, j.id
                for update skip locked
                limit 1
            ) candidate
            order by candidate.priority, candidate.run_after, candidate.id
            limit 1
        ) reserved
        order by reserved.run_after, reserved.priority, reserved.id
        limit 1
    )
    returning id, kind, payload, attempts, max_attempts";

/// Running runs per class: the members of a pair group are one run.
const RUNNING_COUNTS: &str = "select cost_class, count(distinct coalesce(run_group, id)),
        count(distinct coalesce(run_group, id)) filter (where kind = 'verify')
     from jobs where state = 'running' group by cost_class";

/// [`RUNNING_COUNTS`] of batch work only: with the interactive lane on, its runs hold the lane's
/// room and no class reservation (`super::lane`).
const RUNNING_BATCH_COUNTS: &str = "select cost_class, count(distinct coalesce(run_group, id)),
        count(distinct coalesce(run_group, id)) filter (where kind = 'verify')
     from jobs where state = 'running' and (kind <> 'verify' or priority >= 0)
     group by cost_class";

/// The priorities a take reads: interactive jobs, below zero ([`super::INTERACTIVE_PRIORITY`]), or
/// batch work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Band {
    Interactive,
    Batch,
}

impl Band {
    fn priorities(self) -> (i32, i32) {
        match self {
            Band::Interactive => (i32::MIN, -1),
            Band::Batch => (0, i32::MAX),
        }
    }
}

async fn take(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    worker: &str,
    kinds: &[String],
    classes: &[String],
    lease_secs: i64,
    band: Band,
) -> anyhow::Result<Option<Job>> {
    if kinds.is_empty() || classes.is_empty() {
        return Ok(None);
    }
    let (low, high) = band.priorities();
    let row = sqlx::query(ELASTIC_CLAIM)
        .bind(worker)
        .bind(kinds)
        .bind(lease_secs as f64)
        .bind(classes)
        .bind(low)
        .bind(high)
        .fetch_optional(&mut **tx)
        .await?;
    super::claimed_job(row)
}

/// Claim ready work within its reservation before lending any idle slots to a
/// small verification. Reserved work takes the next freed slot before a
/// borrowed small claim. Every running verify job counts against the smaller
/// of the configured total and the current global room budget, including an
/// expired lease until the existing reaper releases it. Unbounded room still
/// keeps the configured global cap. Other work only uses its reservation.
/// Interactive verify jobs ([`super::INTERACTIVE_PRIORITY`]) go before batch
/// work of every class, in the same way, except on batch work's turn
/// ([`super::BATCH_TURN`]).
/// Callers must separately limit their local task count to total_slots().
pub async fn claim_elastic(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &ElasticClasses,
    lease_secs: i64,
    room_budget: Option<i64>,
) -> anyhow::Result<Option<ElasticClaim>> {
    claim_elastic_in(pool, worker, kinds, classes, lease_secs, room_budget, false).await
}

/// [`claim_elastic`] with the interactive lane on (`super::lane`): batch work only. Only batch
/// runs hold the reservations and `room_budget`, which is what the room leaves after the lane, and
/// an interactive job is never taken here, so there is no batch turn.
pub async fn claim_elastic_batch(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &ElasticClasses,
    lease_secs: i64,
    room_budget: Option<i64>,
) -> anyhow::Result<Option<ElasticClaim>> {
    claim_elastic_in(pool, worker, kinds, classes, lease_secs, room_budget, true).await
}

async fn claim_elastic_in(
    pool: &PgPool,
    worker: &str,
    kinds: &[String],
    classes: &ElasticClasses,
    lease_secs: i64,
    room_budget: Option<i64>,
    lane: bool,
) -> anyhow::Result<Option<ElasticClaim>> {
    ensure!(
        kinds.len() <= 4
            && kinds
                .iter()
                .enumerate()
                .all(
                    |(i, kind)| ["verify", "sweep", "ingest", "publish"].contains(&kind.as_str())
                        && !kinds[..i].contains(kind)
                ),
        "unsupported elastic job kinds"
    );
    ensure!(room_budget.is_none_or(|n| n >= 0), "negative verify room");
    if classes.slots.is_empty() || kinds.is_empty() {
        return Ok(None);
    }
    let mut tx = pool.begin().await?;
    lock_claim(&mut tx).await?;
    let counts = if lane {
        RUNNING_BATCH_COUNTS
    } else {
        RUNNING_COUNTS
    };
    let active: Vec<(String, i64, i64)> = sqlx::query_as(counts).fetch_all(&mut *tx).await?;
    let verify_count: i64 = active.iter().map(|(_, _, verify)| *verify).sum();
    let verify_budget = classes.total.min(room_budget.unwrap_or(classes.total));
    let within_room = verify_count < verify_budget;
    let eligible: Vec<String> = kinds
        .iter()
        .filter(|k| within_room || *k != "verify")
        .cloned()
        .collect();
    let reserved: Vec<String> = classes
        .slots
        .iter()
        .filter(|(class, slots)| {
            active
                .iter()
                .find(|(c, _, _)| c == *class)
                .map_or(0, |(_, count, _)| *count)
                < **slots
        })
        .map(|(class, _)| class.clone())
        .collect();
    let verify = within_room && kinds.iter().any(|k| k == "verify");
    let borrow = verify && classes.slots.contains_key("S") && !reserved.iter().any(|c| c == "S");
    let bands: &[Band] = if lane {
        &[Band::Batch]
    } else if verify && batch_turn(&mut tx).await? {
        &[Band::Batch, Band::Interactive]
    } else {
        &[Band::Interactive, Band::Batch]
    };
    let only_verify = ["verify".to_string()];
    let mut claim = None;
    for &band in bands {
        // Only verify jobs are interactive.
        let wanted: &[String] = match band {
            Band::Interactive if verify => &only_verify,
            Band::Interactive => &[],
            Band::Batch => &eligible,
        };
        claim =
            take_or_borrow(&mut tx, worker, wanted, &reserved, borrow, lease_secs, band).await?;
        if claim.is_some() {
            break;
        }
    }
    tx.commit().await?;
    Ok(claim)
}

/// A job of `kinds` in `band` within the `reserved` classes, else, when `borrow`, a small
/// verification in an idle slot.
async fn take_or_borrow(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    worker: &str,
    kinds: &[String],
    reserved: &[String],
    borrow: bool,
    lease_secs: i64,
    band: Band,
) -> anyhow::Result<Option<ElasticClaim>> {
    if let Some(job) = take(tx, worker, kinds, reserved, lease_secs, band).await? {
        return Ok(Some(ElasticClaim {
            job,
            borrowed: false,
        }));
    }
    if !borrow {
        return Ok(None);
    }
    let job = take(
        tx,
        worker,
        &["verify".into()],
        &["S".into()],
        lease_secs,
        band,
    )
    .await?;
    Ok(job.map(|job| ElasticClaim {
        job,
        borrowed: true,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    // Test the exact claim statement against a large ready tie, parked backlog
    // and a no-room non-verify claim on the production indexes. The interactive
    // band reads only its own few jobs, before the batch backlog of each class.
    #[tokio::test]
    async fn elastic_claims_only_read_eligible_index_ranges() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        sqlx::query(
            "insert into jobs (kind, state, cost_class)
             select 'verify', 'queued', 'S' from generate_series(1, 100000)",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "insert into jobs (kind, state, cost_class)
             select 'verify', 'done', 'M' from generate_series(1, 100000)",
        )
        .execute(&pool)
        .await?;
        super::super::enqueue(
            &pool,
            super::super::NewJob::new("sweep", serde_json::json!({})),
        )
        .await?;
        sqlx::query(
            "insert into jobs (kind, state, cost_class, priority)
             select 'verify', 'queued', 'S', -100 from generate_series(1, 3)",
        )
        .execute(&pool)
        .await?;
        sqlx::query("analyze jobs").execute(&pool).await?;
        for (kinds, classes, band) in [
            (&["sweep"][..], &["M", "L", "S"][..], Band::Batch),
            (&["verify"][..], &["M", "L", "S"][..], Band::Batch),
            (&["verify"][..], &["M", "L", "S"][..], Band::Interactive),
        ] {
            let mut tx = pool.begin().await?;
            let (low, high) = band.priorities();
            let plan: Value = sqlx::query_scalar(&format!(
                "explain (analyze, buffers, format json) {ELASTIC_CLAIM}"
            ))
            .bind("w")
            .bind(kinds)
            .bind(60.0)
            .bind(classes)
            .bind(low)
            .bind(high)
            .fetch_one(&mut *tx)
            .await?;
            let root = &plan[0]["Plan"];
            let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
                + root["Shared Read Blocks"].as_u64().unwrap();
            let candidates = &root["Plans"][0];
            let candidate_buffers = candidates["Shared Hit Blocks"].as_u64().unwrap()
                + candidates["Shared Read Blocks"].as_u64().unwrap();
            eprintln!(
                "elastic eligible index ranges {kinds:?} {band:?}: {candidate_buffers} candidate blocks, {buffers} total blocks"
            );
            // The interactive band may also be read along `jobs_ready`: either way, few blocks.
            assert!(
                band == Band::Interactive
                    || plan.to_string().contains("jobs_ready_class_kind_ordered"),
                "{plan}"
            );
            assert!(
                candidate_buffers < 100 && buffers < 200,
                "{buffers} total, {candidate_buffers} candidate blocks: {plan}"
            );
            tx.rollback().await?;
        }
        for counts in [RUNNING_COUNTS, RUNNING_BATCH_COUNTS] {
            let plan: Value =
                sqlx::query_scalar(&format!("explain (analyze, buffers, format json) {counts}"))
                    .fetch_one(&pool)
                    .await?;
            let root = &plan[0]["Plan"];
            let buffers = root["Shared Hit Blocks"].as_u64().unwrap()
                + root["Shared Read Blocks"].as_u64().unwrap();
            eprintln!("elastic active count: {buffers} shared blocks");
            assert!(buffers < 100, "{plan}");
        }
        Ok(())
    }
}
