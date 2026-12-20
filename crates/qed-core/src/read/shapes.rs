//! The shape index behind "has this been proved already?" (`migrations/0106_web_statement_shapes.sql`,
//! `0107_web_loose_shapes.sql`): the MD5 of each declaration's statement shape, and of the statement
//! it negates when it is a negation, each with binder types and without them. A trigger queues each declaration a theorem comes to point at; [`index_pending`]
//! computes the queued ones. qed-web runs it in the background and before each statement lookup, so
//! a theorem the worker just recorded is found by its shape at once.
//!
//! Each row also holds the constants the statement names (`super::constants::of_statement`,
//! `migrations/0439_web_statement_constants.sql`), for the structural lane of search.
//!
//! The rows are derived from `declarations.type_text` and `uses` and hold no verdict. A statement
//! longer than [`MAX_STATEMENT_BYTES`] gets no shapes and no constants, and is never loaded here.

use sqlx::PgPool;
use uuid::Uuid;

use super::statement::MAX_STATEMENT_BYTES;

/// The version of [`super::statement::shape`] and [`super::constants::of_statement`] the stored
/// rows were computed with. Raise it when a change to either changes what it gives for stored
/// text; [`requeue_stale`] then queues every older row again. 5 added the constants.
pub const VERSION: i16 = 5;

/// What the index stores for one statement: its shapes, the shapes of the statement it negates,
/// and its constants as a JSON array. All `None` when there is no text, or when the text is longer
/// than [`MAX_STATEMENT_BYTES`], which statement lookups do not read.
#[derive(Debug, Default, PartialEq)]
struct Indexed {
    shape: Option<String>,
    negates: Option<String>,
    loose: Option<String>,
    negates_loose: Option<String>,
    constants: Option<String>,
}

fn index(text: Option<&str>, uses: &[String]) -> Indexed {
    let Some(text) = text.filter(|t| t.len() <= MAX_STATEMENT_BYTES) else {
        return Indexed::default();
    };
    let s = super::statement::shapes(text);
    let n = s.as_ref().and_then(|s| s.negated());
    Indexed {
        constants: Some(
            serde_json::to_string(&super::constants::of_statement(text, uses))
                .unwrap_or_else(|_| "[]".into()),
        ),
        negates: n.as_ref().map(|n| n.strict.clone()),
        negates_loose: n.map(|n| n.loose),
        loose: s.as_ref().map(|s| s.loose.clone()),
        shape: s.map(|s| s.strict),
    }
}

/// Compute up to `limit` queued shapes. Returns how many it computed. The text and uses of a
/// statement longer than [`MAX_STATEMENT_BYTES`] are not loaded: its row gets null shapes and
/// no constants, and leaves the queue like the others.
pub async fn index_pending(pool: &PgPool, limit: i64) -> Result<usize, sqlx::Error> {
    let rows: Vec<(Uuid, Option<String>, Vec<String>)> = sqlx::query_as(
        "select s.declaration_id,
                case when octet_length(d.type_text) <= $2 then d.type_text end,
                case when octet_length(d.type_text) <= $2 then d.uses else '{}' end
         from statement_shapes s
         join declarations d on d.id = s.declaration_id
         where s.pending limit $1",
    )
    .bind(limit)
    .bind(MAX_STATEMENT_BYTES as i64)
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
        let row = index(text.as_deref(), uses);
        shapes.push(row.shape);
        negates.push(row.negates);
        loose.push(row.loose);
        negates_loose.push(row.negates_loose);
        constants.push(row.constants);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_statement_over_the_limit_is_not_indexed() {
        let body = "∀ (n : Nat), Nat.succ n ≠ 0";
        let uses = vec!["Nat".to_string(), "Nat.succ".into(), "Ne".into()];
        let padded = |len: usize| format!("{body}{}", " ".repeat(len - body.len()));

        let at = index(Some(&padded(MAX_STATEMENT_BYTES)), &uses);
        assert_eq!(
            at,
            index(Some(body), &uses),
            "trailing spaces change nothing"
        );
        assert!(at.shape.is_some() && at.loose.is_some(), "{at:?}");
        assert!(
            at.constants
                .as_deref()
                .is_some_and(|c| c.contains("Nat.succ")),
            "{at:?}"
        );

        assert_eq!(
            index(Some(&padded(MAX_STATEMENT_BYTES + 1)), &uses),
            Indexed::default()
        );
        assert_eq!(index(None, &uses), Indexed::default());
    }
}
