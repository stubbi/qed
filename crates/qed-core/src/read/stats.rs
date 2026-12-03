//! Summaries of the registry: listed theorems per project, field, namespace and module, and
//! candidates per source. They live in materialized views (`migrations/0103_web_scale.sql`) so that
//! lists and counts stay fast at millions of theorems; `refresh` recomputes them.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// The summary views, in the order `refresh` recomputes them. `web_registry_stats` is last because
/// its `refreshed_at` says when the others were computed.
pub const VIEWS: [&str; 7] = [
    "web_project_stats",
    "web_field_stats",
    "web_namespace_stats",
    "web_module_stats",
    "web_candidate_stats",
    "web_statement_constants_stats",
    "web_registry_stats",
];

/// Advisory lock key, so that one replica refreshes at a time.
const LOCK: i64 = 0x5145_445f_7374_6174;

/// Recompute every summary unless another process is doing it now. Returns whether this call did.
///
/// This writes only the summary views, which are derived from the registry and hold no verdict.
/// Each refresh is concurrent, so readers see the previous numbers until the new ones are ready.
/// One maintenance transaction ([`crate::db::maintenance`]) holds the lock and lifts the site's
/// statement timeout to a bound: whatever fails, the lock and the limits end with it.
pub async fn refresh(pool: &PgPool) -> Result<bool, sqlx::Error> {
    let mut tx = crate::db::maintenance(pool).await?;
    let got: bool = sqlx::query_scalar("select pg_try_advisory_xact_lock($1)")
        .bind(LOCK)
        .fetch_one(&mut *tx)
        .await?;
    if !got {
        return Ok(false);
    }
    for view in VIEWS {
        // A view of a migration the worker has not applied yet, as while a release's site starts
        // first: the others are refreshed without it.
        let exists: bool = sqlx::query_scalar("select to_regclass($1) is not null")
            .bind(view)
            .fetch_one(&mut *tx)
            .await?;
        if !exists {
            continue;
        }
        let sql = format!("refresh materialized view concurrently {view}");
        sqlx::query(&sql).execute(&mut *tx).await?;
    }
    tx.commit().await?;
    Ok(true)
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

/// The namespaces one level below `parent` (or the top level), largest first, and how many
/// there are in all.
pub async fn namespaces(
    pool: &PgPool,
    project_id: Uuid,
    parent: Option<&str>,
    limit: i64,
) -> Result<(Vec<Namespace>, i64), sqlx::Error> {
    let depth = parent.map(|p| p.split('.').count() as i32 + 1).unwrap_or(1);
    if depth > 4 {
        return Ok((vec![], 0));
    }
    let filter = "project_id = $1 and depth = $2
          and ($3::text is null or (namespace collate \"C\" > $3 || '.' and namespace collate \"C\" < $3 || '/'))";
    let rows = sqlx::query_as(&format!(
        "select namespace, theorems from web_namespace_stats where {filter}
         order by theorems desc, namespace limit $4"
    ))
    .bind(project_id)
    .bind(depth)
    .bind(parent)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let total: i64 = sqlx::query_scalar(&format!(
        "select count(*) from web_namespace_stats where {filter}"
    ))
    .bind(project_id)
    .bind(depth)
    .bind(parent)
    .fetch_one(pool)
    .await?;
    Ok((rows, total))
}

/// Listed theorems in one namespace of a project, at any depth up to 4.
pub async fn namespace_count(
    pool: &PgPool,
    project_id: Uuid,
    namespace: &str,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "select theorems from web_namespace_stats where project_id = $1 and namespace = $2",
    )
    .bind(project_id)
    .bind(namespace)
    .fetch_optional(pool)
    .await
}

/// Up to `n` namespaces or modules of a project that look like `name`, closest first.
pub async fn near(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    modules: bool,
    n: i64,
) -> Result<Vec<String>, sqlx::Error> {
    let (table, col) = if modules {
        ("web_module_stats", "module")
    } else {
        ("web_namespace_stats", "namespace")
    };
    sqlx::query_scalar(&format!(
        "select {col} from {table} where project_id = $1 and similarity({col}, $2) > 0.1
         order by similarity({col}, $2) desc, theorems desc limit $3"
    ))
    .bind(project_id)
    .bind(name)
    .bind(n)
    .fetch_all(pool)
    .await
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

/// A project's modules one segment below `prefix` (or the top level), in byte order.
pub async fn module_groups(
    pool: &PgPool,
    project_id: Uuid,
    prefix: Option<&str>,
) -> Result<Vec<ModuleGroup>, sqlx::Error> {
    sqlx::query_as(
        "select g.module, sum(g.theorems)::bigint as theorems,
                bool_or(g.leaf) as is_module, bool_or(not g.leaf) as children
         from (
           select case when $2::text is null then split_part(module, '.', 1)
                       else $2 || '.' || split_part(substr(module, length($2) + 2), '.', 1) end as module,
                  theorems,
                  position('.' in case when $2::text is null then module
                                       else substr(module, length($2) + 2) end) = 0 as leaf
           from web_module_stats
           where project_id = $1
             and ($2::text is null or (module collate \"C\" > $2 || '.' and module collate \"C\" < $2 || '/'))
         ) g
         group by g.module
         order by g.module collate \"C\"",
    )
    .bind(project_id)
    .bind(prefix)
    .fetch_all(pool)
    .await
}

/// Whether `module` is a module of the project with listed theorems.
pub async fn is_module(pool: &PgPool, project_id: Uuid, module: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from web_module_stats where project_id = $1 and module = $2)",
    )
    .bind(project_id)
    .bind(module)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    /// A refresh that fails leaves nothing behind: the next one takes the lock and runs, on the
    /// same connection. While another session holds the lock, a refresh does nothing.
    #[tokio::test]
    async fn a_failed_refresh_leaves_the_lock_free() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        assert!(super::refresh(&pool).await.expect("refresh"));
        // A concurrent refresh needs a unique index: without it, the refresh fails.
        sqlx::query("drop index web_registry_stats_key")
            .execute(&pool)
            .await
            .expect("drop the index");
        assert!(
            super::refresh(&pool).await.is_err(),
            "a view has no unique index"
        );
        sqlx::query("create unique index web_registry_stats_key on web_registry_stats (id)")
            .execute(&pool)
            .await
            .expect("index again");
        assert!(super::refresh(&pool).await.expect("refresh again"));

        // A view of a migration not applied yet is skipped, and the others are refreshed (review
        // round 5, b R5-1).
        sqlx::query("drop materialized view web_statement_constants_stats")
            .execute(&pool)
            .await
            .expect("drop the view");
        assert!(super::refresh(&pool).await.expect("refresh without it"));

        let mut other = pool.acquire().await.expect("connection");
        sqlx::query("select pg_advisory_lock($1)")
            .bind(super::LOCK)
            .execute(&mut *other)
            .await
            .expect("lock");
        assert!(
            !super::refresh(&pool).await.expect("refresh"),
            "another holds it"
        );
        sqlx::query("select pg_advisory_unlock($1)")
            .bind(super::LOCK)
            .execute(&mut *other)
            .await
            .expect("unlock");
    }
}
