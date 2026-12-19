//! The theorem pages IndexNow has not heard about yet (migration 0444).
//!
//! A round runs in one transaction: it takes a lock so that one replica sends at a time, reads
//! the pages that changed after the cursor, and moves the cursor only when [`Round::sent`] is
//! called. A round that is dropped, because the send failed or the process stopped, rolls back,
//! and the same pages go out in the next round.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// The lock that keeps a second replica from sending the same round. "QED_IDXN".
const LOCK: i64 = 0x5145_445f_4944_584e;

/// A page changed this long ago at the least before it is sent. A transaction that set its
/// `changed_at` and commits later than that would otherwise fall behind the cursor.
pub const SETTLE_SECS: i64 = 600;

/// One round: the slugs to send, in the order of their change.
pub struct Round {
    tx: Transaction<'static, Postgres>,
    /// Theorem slugs, `project/Lean.Name`.
    pub slugs: Vec<String>,
    last: Option<(DateTime<Utc>, Uuid)>,
}

/// The next round of at most `limit` pages that changed more than `settle_secs` ago, or `None`
/// when another replica holds the lock.
pub async fn next(pool: &PgPool, limit: i64, settle_secs: i64) -> sqlx::Result<Option<Round>> {
    let mut tx = pool.begin().await?;
    let got: bool = sqlx::query_scalar("select pg_try_advisory_xact_lock($1)")
        .bind(LOCK)
        .fetch_one(&mut *tx)
        .await?;
    if !got {
        return Ok(None);
    }
    let rows: Vec<(Uuid, DateTime<Utc>, String)> = sqlx::query_as(
        "select t.id, t.changed_at, t.slug
           from theorems t, indexnow_cursor c
          where t.first_verified_at is not null
            and (t.changed_at, t.id) > (c.changed_at, c.theorem_id)
            and t.changed_at < now() - make_interval(secs => $2)
          order by t.changed_at, t.id
          limit $1",
    )
    .bind(limit)
    .bind(settle_secs as f64)
    .fetch_all(&mut *tx)
    .await?;
    let last = rows.last().map(|(id, at, _)| (*at, *id));
    Ok(Some(Round {
        tx,
        slugs: rows.into_iter().map(|(_, _, slug)| slug).collect(),
        last,
    }))
}

impl Round {
    /// IndexNow took the round: move the cursor past it.
    pub async fn sent(mut self) -> sqlx::Result<()> {
        if let Some((at, id)) = self.last {
            sqlx::query("update indexnow_cursor set changed_at = $1, theorem_id = $2")
                .bind(at)
                .bind(id)
                .execute(&mut *self.tx)
                .await?;
        }
        self.tx.commit().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A listed theorem goes out once; a change of status sends it again; a dropped round sends
    /// the same pages again.
    #[tokio::test]
    async fn each_change_goes_out_once() {
        let Some(pool) = super::super::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query(
            "insert into sources (id, name, kind) values ('native', 'QED projects', 'submissions')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let project: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name)
             values ('indexnow-test', 'native', 'indexnow-test') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into theorems (project_id, name, slug, status, first_verified_at, last_verified_at)
             values ($1, 'Listed.one', 'indexnow-test/Listed.one', 'verified', now(), now()),
                    ($1, 'Never.listed', 'indexnow-test/Never.listed', 'failed', null, null)",
        )
        .bind(project)
        .execute(&pool)
        .await
        .unwrap();

        let round = next(&pool, 100, 0).await.unwrap().expect("the lock");
        assert_eq!(round.slugs, vec!["indexnow-test/Listed.one".to_string()]);
        drop(round);
        let round = next(&pool, 100, 0).await.unwrap().expect("the lock");
        assert_eq!(round.slugs, vec!["indexnow-test/Listed.one".to_string()]);
        round.sent().await.unwrap();
        let round = next(&pool, 100, 0).await.unwrap().expect("the lock");
        assert!(round.slugs.is_empty(), "{:?}", round.slugs);
        round.sent().await.unwrap();

        sqlx::query(
            "update theorems set title = 'new words' where slug = 'indexnow-test/Listed.one'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let round = next(&pool, 100, 0).await.unwrap().expect("the lock");
        assert!(round.slugs.is_empty(), "a title alone is no change");
        round.sent().await.unwrap();

        sqlx::query(
            "update theorems set status = 'conditional' where slug = 'indexnow-test/Listed.one'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let round = next(&pool, 100, 0).await.unwrap().expect("the lock");
        assert_eq!(round.slugs, vec!["indexnow-test/Listed.one".to_string()]);
        let held = next(&pool, 100, 0).await.unwrap();
        assert!(held.is_none(), "a second sender waits for the first");
        round.sent().await.unwrap();

        // Pages that changed within the settling time wait.
        sqlx::query(
            "update theorems set status = 'verified' where slug = 'indexnow-test/Listed.one'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let round = next(&pool, 100, SETTLE_SECS)
            .await
            .unwrap()
            .expect("the lock");
        assert!(round.slugs.is_empty());
    }
}
