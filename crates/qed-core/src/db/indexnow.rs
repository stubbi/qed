//! The theorem pages IndexNow has not heard about yet (migration 0444).
//!
//! Triggers queue a theorem when its status, statement or visibility changes, or its project's visibility
//! does. A sender claims queued rows for a lease, sends the public pages among them, then deletes
//! the rows it claimed. Nothing is held open while it sends: a sender that stops leaves its rows
//! to the next once the lease ends, and a change made meanwhile queues the row again with a newer
//! time, which [`done`] leaves in place.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// How long a claim keeps other senders off its rows. Longer than one send may take.
pub const LEASE_SECS: i64 = 300;

/// A queued theorem, claimed.
#[derive(Debug, Clone)]
pub struct Claimed {
    pub theorem_id: Uuid,
    queued_at: DateTime<Utc>,
    /// `project/Lean.Name`.
    pub slug: String,
    /// The path of its page (`crate::address::theorem_path`).
    pub path: String,
    /// Its page may be shown to search engines: the theorem and its project are public, and it was
    /// listed once. Only these are sent; a private theorem's name never leaves QED.
    pub public: bool,
}

/// Claim at most `limit` queued theorems, oldest change first, for `lease_secs`.
pub async fn claim(pool: &PgPool, limit: i64, lease_secs: i64) -> sqlx::Result<Vec<Claimed>> {
    let rows: Vec<(Uuid, DateTime<Utc>, String, String, String, bool)> = sqlx::query_as(
        "with c as (
             select q.theorem_id from indexnow_queue q
              where q.claimed_until is null or q.claimed_until < now()
              order by q.queued_at
              limit $1
              for update skip locked
         )
         update indexnow_queue q
            set claimed_until = now() + make_interval(secs => $2)
           from c, theorems t, projects p
          where q.theorem_id = c.theorem_id and t.id = q.theorem_id and p.id = t.project_id
         returning q.theorem_id, q.queued_at, t.slug, p.address, t.name,
                   t.visibility = 'public' and p.visibility = 'public'
                       and t.first_verified_at is not null",
    )
    .bind(limit)
    .bind(lease_secs as f64)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(theorem_id, queued_at, slug, address, name, public)| Claimed {
                theorem_id,
                queued_at,
                slug,
                path: crate::address::theorem_path(&address, &name),
                public,
            },
        )
        .collect())
}

/// The claimed rows were handled: delete them, unless a newer change queued one again.
pub async fn done(pool: &PgPool, claimed: &[Claimed]) -> sqlx::Result<()> {
    let ids: Vec<Uuid> = claimed.iter().map(|c| c.theorem_id).collect();
    let at: Vec<DateTime<Utc>> = claimed.iter().map(|c| c.queued_at).collect();
    sqlx::query(
        "delete from indexnow_queue q
          using unnest($1::uuid[], $2::timestamptz[]) as d(theorem_id, queued_at)
          where q.theorem_id = d.theorem_id and q.queued_at = d.queued_at",
    )
    .bind(&ids)
    .bind(&at)
    .execute(pool)
    .await?;
    Ok(())
}

/// The most rows [`backlog`] counts, so that a scrape stays cheap after a bulk ingest.
pub const BACKLOG_CAP: i64 = 100_000;

/// How many theorems wait, up to [`BACKLOG_CAP`], and how long the oldest has waited, in seconds.
/// Both read the `queued_at` index.
pub async fn backlog(pool: &PgPool) -> sqlx::Result<(i64, f64)> {
    sqlx::query_as(
        "select (select count(*) from (select 1 from indexnow_queue limit $1) q),
                coalesce((select extract(epoch from now() - min(queued_at))::float8
                            from indexnow_queue), 0)",
    )
    .bind(BACKLOG_CAP)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn slugs(pool: &PgPool) -> Vec<(String, bool)> {
        let mut c = claim(pool, 100, LEASE_SECS).await.unwrap();
        c.sort_by(|a, b| a.slug.cmp(&b.slug));
        let out = c.iter().map(|c| (c.slug.clone(), c.public)).collect();
        done(pool, &c).await.unwrap();
        out
    }

    /// Changes of status and visibility are queued, private pages are claimed but never public,
    /// a re-check alone queues nothing, and a change during a round survives its `done`.
    #[tokio::test]
    async fn changes_are_queued_and_private_pages_stay_private() {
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
        let open: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ('open', 'native', 'open') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let shut: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name, visibility)
             values ('shut', 'native', 'shut', 'private') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "insert into theorems (project_id, name, slug, status, first_verified_at, last_verified_at, visibility)
             values ($1, 'A', 'open/A', 'verified', now(), now(), 'public'),
                    ($1, 'Hidden', 'open/Hidden', 'verified', now(), now(), 'private'),
                    ($1, 'Never', 'open/Never', 'failed', null, null, 'public'),
                    ($2, 'B', 'shut/B', 'verified', now(), now(), 'public')",
        )
        .bind(open)
        .bind(shut)
        .execute(&pool)
        .await
        .unwrap();

        assert_eq!(
            slugs(&pool).await,
            vec![
                ("open/A".into(), true),
                ("open/Hidden".into(), false),
                ("open/Never".into(), false),
                ("shut/B".into(), false),
            ]
        );
        assert!(slugs(&pool).await.is_empty(), "handled rows are gone");

        // A re-check moves the date only: nothing to tell.
        sqlx::query("update theorems set last_verified_at = now() + interval '1 day'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(slugs(&pool).await.is_empty());

        // A new statement under the same status is a new claim on the page.
        sqlx::query("insert into statements (statement_sha256, type_sha256, type_text) values ('s2', 't2', 'True')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("update theorems set statement_sha256 = 's2' where slug = 'open/A'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(slugs(&pool).await, vec![("open/A".into(), true)]);

        // The private project turns public: its theorems' pages appear.
        sqlx::query("update projects set visibility = 'public' where id = $1")
            .bind(shut)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(slugs(&pool).await, vec![("shut/B".into(), true)]);

        // A claimed row is not claimed twice while its lease runs.
        sqlx::query("update theorems set status = 'conditional' where slug = 'open/A'")
            .execute(&pool)
            .await
            .unwrap();
        let first = claim(&pool, 100, LEASE_SECS).await.unwrap();
        assert_eq!(first.len(), 1);
        assert!(claim(&pool, 100, LEASE_SECS).await.unwrap().is_empty());

        // A change during the round queues the row again, and the round's `done` keeps it.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        sqlx::query("update theorems set status = 'verified' where slug = 'open/A'")
            .execute(&pool)
            .await
            .unwrap();
        done(&pool, &first).await.unwrap();
        assert_eq!(slugs(&pool).await, vec![("open/A".into(), true)]);

        // A sender that never finished leaves its rows to the next once the lease ends.
        sqlx::query("update theorems set status = 'conditional' where slug = 'open/A'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(claim(&pool, 100, 0).await.unwrap().len(), 1);
        assert_eq!(slugs(&pool).await, vec![("open/A".into(), true)]);
        assert_eq!(backlog(&pool).await.unwrap().0, 0);
    }
}
