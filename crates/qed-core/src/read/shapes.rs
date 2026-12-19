//! The shape index behind "has this been proved already?" (`migrations/0106_web_statement_shapes.sql`,
//! `0107_web_loose_shapes.sql`): the MD5 of each declaration's statement shape, and of the statement
//! it negates when it is a negation, each with binder types and without them. A trigger queues each declaration a theorem comes to point at; [`index_pending`]
//! computes the queued ones. qed-web runs it in the background and before each statement lookup, so
//! a theorem the worker just recorded is found by its shape at once.
//!
//! Each row also holds the constants the statement names (`super::constants::of_statement`,
//! `migrations/0439_web_statement_constants.sql`), for the structural lane of search.
//!
//! The rows are derived from `declarations.type_text` and `uses` and hold no verdict.

use sqlx::PgPool;
use uuid::Uuid;

/// The version of [`super::statement::shape`] and [`super::constants::of_statement`] the stored
/// rows were computed with. Raise it when a change to either changes what it gives for stored
/// text; [`requeue_stale`] then queues every older row again. 5 added the constants.
pub const VERSION: i16 = 5;

/// Compute up to `limit` queued shapes. Returns how many it computed.
pub async fn index_pending(pool: &PgPool, limit: i64) -> Result<usize, sqlx::Error> {
    let rows: Vec<(Uuid, Option<String>, Vec<String>)> = sqlx::query_as(
        "select s.declaration_id, d.type_text, d.uses from statement_shapes s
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
    let mut loose: Vec<Option<String>> = Vec::with_capacity(rows.len());
    let mut negates_loose: Vec<Option<String>> = Vec::with_capacity(rows.len());
    // One constant list per row, as text: an array of arrays must be rectangular in SQL.
    let mut constants: Vec<Option<String>> = Vec::with_capacity(rows.len());
    for (id, text, uses) in &rows {
        constants.push(text.as_deref().map(|t| {
            serde_json::to_string(&super::constants::of_statement(t, uses))
                .unwrap_or_else(|_| "[]".into())
        }));
        let s = text.as_deref().and_then(super::statement::shapes);
        let n = s.as_ref().and_then(|s| s.negated());
        negates.push(n.as_ref().map(|n| n.strict.clone()));
        negates_loose.push(n.map(|n| n.loose));
        loose.push(s.as_ref().map(|s| s.loose.clone()));
        shapes.push(s.map(|s| s.strict));
        ids.push(*id);
    }
    sqlx::query(
        "update statement_shapes s set shape_md5 = md5(x.shape), negates_md5 = md5(x.negates),
                loose_md5 = md5(x.loose), negates_loose_md5 = md5(x.negates_loose),
                constants = array(select jsonb_array_elements_text(x.constants::jsonb)),
                version = $6, pending = false
         from unnest($1::uuid[], $2::text[], $3::text[], $4::text[], $5::text[], $7::text[])
              as x(id, shape, negates, loose, negates_loose, constants)
         where s.declaration_id = x.id",
    )
    .bind(&ids)
    .bind(&shapes)
    .bind(&negates)
    .bind(&loose)
    .bind(&negates_loose)
    .bind(VERSION)
    .bind(&constants)
    .execute(pool)
    .await?;
    Ok(rows.len())
}

/// Queue again every row an older [`VERSION`] computed. Returns how many it queued. qed-web runs
/// it at start and then hourly: during a rolling update the replicas of the release before go on
/// computing queued rows with their own version. A row a newer version computed stays, so that
/// those replicas do not queue again what the new release computed.
pub async fn requeue_stale(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let queued = sqlx::query(
        "update statement_shapes set pending = true where version < $1 and not pending",
    )
    .bind(VERSION)
    .execute(pool)
    .await?;
    Ok(queued.rows_affected())
}
