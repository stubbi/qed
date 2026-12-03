//! The shape index behind "has this been proved already?" (`migrations/0106_web_statement_shapes.sql`):
//! the MD5 of each declaration's statement shape, and of the statement it negates when it is a
//! negation. A trigger queues each declaration a theorem comes to point at; [`index_pending`]
//! computes the queued ones. qed-web runs it in the background and before each statement lookup, so
//! a theorem the worker just recorded is found by its shape at once.
//!
//! The rows are derived from `declarations.type_text` and hold no verdict.

use sqlx::PgPool;
use uuid::Uuid;

/// The version of [`super::statement::shape`] the stored rows were computed with. Raise it when a
/// change to the shape changes what it gives for stored text; [`requeue_stale`] then queues every
/// older row again.
pub const VERSION: i16 = 1;

/// Compute up to `limit` queued shapes. Returns how many it computed.
pub async fn index_pending(pool: &PgPool, limit: i64) -> Result<usize, sqlx::Error> {
    let rows: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "select s.declaration_id, d.type_text from statement_shapes s
         join declarations d on d.id = s.declaration_id
         where s.pending limit $1",
    )
    .bind(limit)
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(0);
    }
    let mut ids = Vec::with_capacity(rows.len());
    let mut shapes: Vec<Option<String>> = Vec::with_capacity(rows.len());
    let mut negates: Vec<Option<String>> = Vec::with_capacity(rows.len());
    for (id, text) in &rows {
        let s = text.as_deref().and_then(super::statement::shape);
        negates.push(s.as_deref().and_then(super::statement::negated));
        shapes.push(s);
        ids.push(*id);
    }
    sqlx::query(
        "update statement_shapes s set shape_md5 = md5(x.shape), negates_md5 = md5(x.negates),
                version = $4, pending = false
         from unnest($1::uuid[], $2::text[], $3::text[]) as x(id, shape, negates)
         where s.declaration_id = x.id",
    )
    .bind(&ids)
    .bind(&shapes)
    .bind(&negates)
    .bind(VERSION)
    .execute(pool)
    .await?;
    Ok(rows.len())
}

/// Queue again every row an older [`VERSION`] computed. Returns how many it queued.
/// One update over every row: at millions of rows it outlasts the site's statement timeout, so it
/// lifts the timeout for its own transaction.
pub async fn requeue_stale(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set local statement_timeout = 0")
        .execute(&mut *tx)
        .await?;
    let n = sqlx::query(
        "update statement_shapes set pending = true where version <> $1 and not pending",
    )
    .bind(VERSION)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(n)
}
