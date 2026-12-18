//! Summaries of the registry: listed theorems per repository and per field, candidates by state,
//! Explore's filters and the registry totals. They live in materialized views
//! (`migrations/0103_web_scale.sql` and later) so that counts stay fast at millions of theorems;
//! `refresh` recomputes them. The namespace and module views of `0105` have no reader and are no
//! longer refreshed.

use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// The summary views, in the order `refresh` recomputes them. `web_registry_stats` is last because
/// its `refreshed_at` says when the others were computed.
pub const VIEWS: [&str; 8] = [
    "web_project_stats",
    "web_owner_stats",
    "web_project_days",
    "web_project_checks",
    "web_field_stats",
    "web_candidate_stats",
    "web_explore_stats",
    "web_registry_stats",
];

/// Summaries that read every listed declaration's uses or search vector, recomputed less often
/// than [`VIEWS`]. `web_project_usage` sums `web_usage_stats`, so it comes after it.
pub const SLOW_VIEWS: [&str; 3] = ["web_usage_stats", "web_project_usage", "web_search_words"];

/// Advisory lock keys, so that one replica refreshes each set at a time.
const LOCK: i64 = 0x5145_445f_7374_6174;
const SLOW_LOCK: i64 = 0x5145_445f_7573_6573;

/// Recompute every summary of [`VIEWS`] unless another process is doing it now. Returns whether
/// this call did.
///
/// This writes only the summary views, which are derived from the registry and hold no verdict.
/// Each refresh is concurrent, so readers see the previous numbers until the new ones are ready.
pub async fn refresh(pool: &PgPool) -> Result<bool, sqlx::Error> {
    refresh_views(pool, LOCK, &VIEWS).await
}

/// Recompute the summaries of [`SLOW_VIEWS`], as [`refresh`] does.
pub async fn refresh_slow(pool: &PgPool) -> Result<bool, sqlx::Error> {
    refresh_views(pool, SLOW_LOCK, &SLOW_VIEWS).await
}

async fn refresh_views(pool: &PgPool, lock: i64, views: &[&str]) -> Result<bool, sqlx::Error> {
    let mut conn = pool.acquire().await?;
    let got: bool = sqlx::query_scalar("select pg_try_advisory_lock($1)")
        .bind(lock)
        .fetch_one(&mut *conn)
        .await?;
    if !got {
        return Ok(false);
    }
    let mut result = Ok(true);
    for view in views {
        let sql = format!("refresh materialized view concurrently {view}");
        if let Err(e) = sqlx::query(&sql).execute(&mut *conn).await {
            result = Err(e);
            break;
        }
    }
    sqlx::query("select pg_advisory_unlock($1)")
        .bind(lock)
        .execute(&mut *conn)
        .await?;
    result
}

/// When the summaries were last computed.
pub async fn refreshed_at(pool: &PgPool) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar("select refreshed_at from web_registry_stats")
        .fetch_optional(pool)
        .await
}

/// Listed theorems in a field, counting each theorem once; a top-level field includes its areas.
pub async fn field(pool: &PgPool, id: &str) -> Result<i64, sqlx::Error> {
    let n: Option<i64> =
        sqlx::query_scalar("select theorems from web_field_stats where field = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?;
    Ok(n.unwrap_or(0))
}

/// Every field and top-level field with its listed theorems.
pub async fn fields(pool: &PgPool) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as("select field, theorems from web_field_stats order by field")
        .fetch_all(pool)
        .await
}

/// The count of one field in the result of `fields`; a top-level field already includes its areas.
pub fn count_in(fields: &[(String, i64)], id: &str) -> i64 {
    fields
        .iter()
        .find(|(f, _)| f == id)
        .map(|(_, n)| *n)
        .unwrap_or(0)
}

/// A namespace with its listed theorems.
#[derive(Debug, Clone, sqlx::FromRow, serde::Serialize)]
pub struct Namespace {
    pub namespace: String,
    pub theorems: i64,
}

/// One level of a module tree: the next segment after a prefix, with the theorems below it,
/// whether that exact module exists and whether it has modules below it.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow, serde::Serialize)]
pub struct ModuleGroup {
    pub module: String,
    pub theorems: i64,
    pub is_module: bool,
    pub children: bool,
}
