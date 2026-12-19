//! Leases of slots (ADR 0055; ADR 0018, decision 3; docs/verification.md, "Slots").
//!
//! A lease gives one slot pod to one step of one claim of a job. It is made only while the claim
//! holds the job, in a transaction that locks it ([`jobs::lock_running`]). Its generation is
//! unique, and the slot seals its answer to the lease and the generation. The run's record is
//! written only with every lease it names recorded in the same transaction that holds the job
//! ([`record`]): a lease of an earlier claim, of another job or worker, a void one, or one whose
//! answer was never read, stops the record. A pod's name is unique among leases, so no pod serves
//! two.
//!
//! Which lease holds is decided by [`holds`], a function of the row alone, so that its every
//! condition is tested without a database.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::jobs;

/// The claim a lease is made under: the job, the worker that holds it, and the claim's
/// `jobs.locked_at`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub job: Uuid,
    pub worker: String,
    pub locked_at: Option<DateTime<Utc>>,
    pub run: Uuid,
}

/// A lease as a step's record names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Lease {
    pub id: Uuid,
    pub generation: i64,
}

/// A lease's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Leased,
    Ended,
    Recorded,
    Void,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Leased => "leased",
            State::Ended => "ended",
            State::Recorded => "recorded",
            State::Void => "void",
        }
    }

    fn parse(s: &str) -> Option<State> {
        Some(match s {
            "leased" => State::Leased,
            "ended" => State::Ended,
            "recorded" => State::Recorded,
            "void" => State::Void,
            _ => return None,
        })
    }
}

/// A row of `slot_leases`, as far as [`holds`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub id: Uuid,
    pub generation: i64,
    pub job: Uuid,
    pub claim: Option<DateTime<Utc>>,
    pub worker: String,
    pub run: Uuid,
    pub state: State,
}

/// Whether `row` is `lease`, made under `claim`, in state `want`. The reason when it is not.
pub fn holds(row: &Row, lease: &Lease, claim: &Claim, want: State) -> Result<(), String> {
    if row.id != lease.id || row.generation != lease.generation {
        return Err(format!(
            "lease {} has generation {}, not {}",
            lease.id, row.generation, lease.generation
        ));
    }
    if row.job != claim.job || row.worker != claim.worker || row.run != claim.run {
        return Err(format!(
            "lease {} is another job's, worker's or run's",
            lease.id
        ));
    }
    if row.claim != claim.locked_at {
        return Err(format!(
            "lease {} was made under an earlier claim",
            lease.id
        ));
    }
    if row.state != want {
        return Err(format!(
            "lease {} is {}, not {}",
            lease.id,
            row.state.as_str(),
            want.as_str()
        ));
    }
    Ok(())
}

/// Lease `pod` of `pool` to `step` of `claim`'s run. `None` when the claim no longer holds the job.
/// Fails when the pod was leased before.
pub async fn lease(
    pool: &PgPool,
    claim: &Claim,
    pod: &str,
    slot_pool: &str,
    step: &str,
) -> anyhow::Result<Option<Lease>> {
    let mut tx = pool.begin().await?;
    if !jobs::lock_running(&mut tx, claim.job, &claim.worker, claim.locked_at).await? {
        return Ok(None);
    }
    let id = Uuid::new_v4();
    let generation: i64 = sqlx::query_scalar(
        "insert into slot_leases (id, pod, pool, job_id, claim, worker, run_id, step)
         values ($1, $2, $3, $4, $5, $6, $7, $8)
         returning generation",
    )
    .bind(id)
    .bind(pod)
    .bind(slot_pool)
    .bind(claim.job)
    .bind(claim.locked_at)
    .bind(&claim.worker)
    .bind(claim.run)
    .bind(step)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(Lease { id, generation }))
}

/// A row of `slot_leases` as the database returns it.
type RawRow = (Uuid, i64, Uuid, Option<DateTime<Utc>>, String, Uuid, String);

async fn rows(tx: &mut Transaction<'_, Postgres>, ids: &[Uuid]) -> anyhow::Result<Vec<Row>> {
    let rows: Vec<RawRow> = sqlx::query_as(
        "select id, generation, job_id, claim, worker, run_id, state
             from slot_leases where id = any($1) order by id for update",
    )
    .bind(ids)
    .fetch_all(&mut **tx)
    .await?;
    rows.into_iter()
        .map(|(id, generation, job, claim, worker, run, state)| {
            Ok(Row {
                id,
                generation,
                job,
                claim,
                worker,
                run,
                state: State::parse(&state)
                    .ok_or_else(|| anyhow::anyhow!("lease {id} has state {state:?}"))?,
            })
        })
        .collect()
}

/// Move `leases`, each of which must hold under `claim` in state `from`, to `to`, in `tx`.
async fn advance(
    tx: &mut Transaction<'_, Postgres>,
    claim: &Claim,
    leases: &[Lease],
    from: State,
    to: State,
) -> anyhow::Result<()> {
    let ids: Vec<Uuid> = leases.iter().map(|l| l.id).collect();
    let rows = rows(tx, &ids).await?;
    for lease in leases {
        let row = rows
            .iter()
            .find(|r| r.id == lease.id)
            .ok_or_else(|| anyhow::anyhow!("no lease {}", lease.id))?;
        holds(row, lease, claim, from).map_err(anyhow::Error::msg)?;
    }
    sqlx::query(
        "update slot_leases set state = $2, ended_at = coalesce(ended_at, now())
         where id = any($1)",
    )
    .bind(&ids)
    .bind(to.as_str())
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The slot answered and the worker watched its exit: the lease's step may be recorded. False when
/// the claim no longer holds the job or the lease is not this claim's leased one; then the answer
/// counts for nothing.
pub async fn end(pool: &PgPool, claim: &Claim, lease: &Lease) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    if !jobs::lock_running(&mut tx, claim.job, &claim.worker, claim.locked_at).await? {
        return Ok(false);
    }
    if let Err(e) = advance(&mut tx, claim, &[*lease], State::Leased, State::Ended).await {
        tracing::warn!(lease = %lease.id, error = %e, "a slot's answer counts for nothing");
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

/// The lease serves nothing: its slot faulted, or its outcome was not read.
pub async fn void(pool: &PgPool, lease: &Lease) -> anyhow::Result<()> {
    sqlx::query(
        "update slot_leases set state = 'void', ended_at = coalesce(ended_at, now())
         where id = $1 and generation = $2 and state in ('leased', 'ended')",
    )
    .bind(lease.id)
    .bind(lease.generation)
    .execute(pool)
    .await?;
    Ok(())
}

/// In the transaction that records `claim`'s run, after [`jobs::lock_running`]: every lease the
/// run's record names must be this claim's and ended. They are recorded with the run. Fails, and
/// the run is not recorded, when one is not.
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    claim: &Claim,
    leases: &[Lease],
) -> anyhow::Result<()> {
    if leases.is_empty() {
        return Ok(());
    }
    advance(tx, claim, leases, State::Ended, State::Recorded).await
}

/// Forget leases made before `before`: their runs are recorded or abandoned long since.
pub async fn prune(pool: &PgPool, before: DateTime<Utc>) -> anyhow::Result<u64> {
    let done = sqlx::query("delete from slot_leases where leased_at < $1")
        .bind(before)
        .execute(pool)
        .await?;
    Ok(done.rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim() -> Claim {
        Claim {
            job: Uuid::from_u128(1),
            worker: "w1".into(),
            locked_at: Some(DateTime::from_timestamp(1_800_000_000, 0).unwrap()),
            run: Uuid::from_u128(2),
        }
    }

    fn row(state: State) -> Row {
        let c = claim();
        Row {
            id: Uuid::from_u128(3),
            generation: 7,
            job: c.job,
            claim: c.locked_at,
            worker: c.worker,
            run: c.run,
            state,
        }
    }

    const LEASE: Lease = Lease {
        id: Uuid::from_u128(3),
        generation: 7,
    };

    #[test]
    fn a_lease_holds_only_for_its_own_claim_generation_and_state() {
        assert_eq!(
            holds(&row(State::Ended), &LEASE, &claim(), State::Ended),
            Ok(())
        );
        // Each condition alone refuses.
        let stale = Lease {
            generation: 6,
            ..LEASE
        };
        assert!(holds(&row(State::Ended), &stale, &claim(), State::Ended).is_err());
        let other = Lease {
            id: Uuid::from_u128(4),
            ..LEASE
        };
        assert!(holds(&row(State::Ended), &other, &claim(), State::Ended).is_err());
        let earlier = Claim {
            locked_at: Some(DateTime::from_timestamp(1_700_000_000, 0).unwrap()),
            ..claim()
        };
        assert!(holds(&row(State::Ended), &LEASE, &earlier, State::Ended).is_err());
        for c in [
            Claim {
                job: Uuid::from_u128(9),
                ..claim()
            },
            Claim {
                worker: "w2".into(),
                ..claim()
            },
            Claim {
                run: Uuid::from_u128(9),
                ..claim()
            },
            Claim {
                locked_at: None,
                ..claim()
            },
        ] {
            assert!(
                holds(&row(State::Ended), &LEASE, &c, State::Ended).is_err(),
                "{c:?}"
            );
        }
        for state in [State::Leased, State::Recorded, State::Void] {
            assert!(holds(&row(state), &LEASE, &claim(), State::Ended).is_err());
        }
    }

    async fn pool() -> Option<PgPool> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            eprintln!("DATABASE_URL not set; skipped");
            return None;
        };
        let pool = PgPool::connect(&url).await.unwrap();
        crate::db::migrate(&pool).await.unwrap();
        Some(pool)
    }

    async fn claimed(pool: &PgPool) -> Claim {
        let (job, locked_at): (Uuid, DateTime<Utc>) = sqlx::query_as(
            "insert into jobs (kind, state, locked_by, locked_at)
             values ('verify', 'running', 'slot-test', now()) returning id, locked_at",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        Claim {
            job,
            worker: "slot-test".into(),
            locked_at: Some(locked_at),
            run: Uuid::new_v4(),
        }
    }

    async fn recorded(pool: &PgPool, claim: &Claim, leases: &[Lease]) -> anyhow::Result<()> {
        let mut tx = pool.begin().await?;
        anyhow::ensure!(
            jobs::lock_running(&mut tx, claim.job, &claim.worker, claim.locked_at).await?,
            "the claim lost the job"
        );
        record(&mut tx, claim, leases).await?;
        tx.commit().await?;
        Ok(())
    }

    #[tokio::test]
    async fn a_stale_lease_cannot_record_and_no_pod_serves_two() {
        let Some(pool) = pool().await else { return };
        let claim = claimed(&pool).await;
        let pod = format!("qed-slot-test-{}", Uuid::new_v4().simple());
        let lease = lease(&pool, &claim, &pod, "p", "kernel:a")
            .await
            .unwrap()
            .unwrap();
        // The same pod cannot be leased again, not even to the same step.
        assert!(
            super::lease(&pool, &claim, &pod, "p", "kernel:a")
                .await
                .is_err()
        );
        // Not ended: its answer was never read.
        assert!(recorded(&pool, &claim, &[lease]).await.is_err());
        assert!(end(&pool, &claim, &lease).await.unwrap());
        // Ended once only.
        assert!(!end(&pool, &claim, &lease).await.unwrap());
        // Another generation of the same lease.
        let stale = Lease {
            generation: lease.generation - 1,
            ..lease
        };
        assert!(recorded(&pool, &claim, &[stale]).await.is_err());
        // The job claimed again: the lease is the earlier claim's.
        let again: DateTime<Utc> = sqlx::query_scalar(
            "update jobs set locked_at = locked_at + interval '1 second' where id = $1
             returning locked_at",
        )
        .bind(claim.job)
        .fetch_one(&pool)
        .await
        .unwrap();
        let later = Claim {
            locked_at: Some(again),
            ..claim.clone()
        };
        assert!(recorded(&pool, &later, &[lease]).await.is_err());
        // Nor can the earlier claim record it: it no longer holds the job.
        assert!(recorded(&pool, &claim, &[lease]).await.is_err());
        // Nor lease again.
        let other = format!("qed-slot-test-{}", Uuid::new_v4().simple());
        assert!(
            super::lease(&pool, &claim, &other, "p", "kernel:a")
                .await
                .unwrap()
                .is_none()
        );
        sqlx::query("delete from jobs where id = $1")
            .bind(claim.job)
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_ended_lease_records_once_and_a_void_one_never() {
        let Some(pool) = pool().await else { return };
        let claim = claimed(&pool).await;
        let pod = |n: u8| format!("qed-slot-test-{n}-{}", Uuid::new_v4().simple());
        let a = lease(&pool, &claim, &pod(1), "p", "kernel:a")
            .await
            .unwrap()
            .unwrap();
        let b = lease(&pool, &claim, &pod(2), "p", "kernel:b")
            .await
            .unwrap()
            .unwrap();
        assert!(b.generation > a.generation, "generations grow");
        assert!(end(&pool, &claim, &a).await.unwrap());
        void(&pool, &b).await.unwrap();
        // A void lease is not ended.
        assert!(!end(&pool, &claim, &b).await.unwrap());
        assert!(recorded(&pool, &claim, &[a, b]).await.is_err());
        recorded(&pool, &claim, &[a]).await.unwrap();
        // Recorded once.
        assert!(recorded(&pool, &claim, &[a]).await.is_err());
        sqlx::query("delete from jobs where id = $1")
            .bind(claim.job)
            .execute(&pool)
            .await
            .unwrap();
    }
}
