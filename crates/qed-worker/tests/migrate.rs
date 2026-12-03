//! A migration that cannot take its locks is tried again in the process, on a new connection,
//! until it passes: the worker never crash-loops on a busy table (review round 6, b R6-1). Needs
//! `DATABASE_URL`; skipped without it.

use std::time::{Duration, Instant};

use qed_worker::migrate::{self, Retry};
use uuid::Uuid;

#[tokio::test]
async fn a_migration_waits_for_a_held_table_and_then_passes() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let admin = qed_core::db::connect(&url, 2, 60_000).await.unwrap();
    qed_core::db::create_trgm(&admin).await.unwrap();
    let schema = format!("t_{}", Uuid::new_v4().simple());
    sqlx::query(&format!("create schema {schema}"))
        .execute(&admin)
        .await
        .unwrap();
    let sep = if url.contains('?') { '&' } else { '?' };
    let here = format!("{url}{sep}options=-csearch_path%3D{schema},public");
    let pool = qed_core::db::connect(&here, 2, 60_000).await.unwrap();
    qed_core::db::migrate(&pool).await.unwrap();
    // The schema of the release before: 3080 and 3081 not applied.
    for sql in [
        "drop materialized view web_statement_constants_stats",
        "drop trigger theorems_copy_declaration on theorems",
        "drop function theorems_copy_declaration()",
        "alter table theorems drop column statement_constants, drop column axioms",
        "alter table declarations drop column statement_constants",
        "delete from _sqlx_migrations where version in (3080, 3081)",
    ] {
        sqlx::query(sql).execute(&pool).await.expect(sql);
    }

    // Another session reads `theorems` for 4.5 s: 3080 cannot take its lock within 2 s.
    let mut holder = pool.begin().await.unwrap();
    sqlx::query("lock table theorems in access share mode")
        .execute(&mut *holder)
        .await
        .unwrap();
    let release = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(4500)).await;
        holder.commit().await.unwrap();
    });
    let start = Instant::now();
    let tries = migrate::run(
        &here,
        Retry {
            bound: Duration::from_secs(60),
            first: Duration::from_millis(500),
            max: Duration::from_secs(1),
        },
    )
    .await
    .expect("the migration passes once the table is free");
    release.await.unwrap();
    assert!(tries >= 2, "{tries} tries");
    assert!(start.elapsed() >= Duration::from_secs(4));
    let versions: Vec<i64> = sqlx::query_scalar(
        "select version from _sqlx_migrations where version in (3080, 3081) order by version",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(versions, [3080, 3081], "each applied once");
    let column: bool = sqlx::query_scalar(
        "select exists (select 1 from information_schema.columns
                        where table_schema = current_schema() and table_name = 'theorems'
                          and column_name = 'statement_constants')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(column);

    // Anything else fails at once: a migration that is wrong is not tried again.
    let err = anyhow::anyhow!("not a database error");
    assert!(!migrate::busy(&err));
    pool.close().await;
    sqlx::query(&format!("drop schema {schema} cascade"))
        .execute(&admin)
        .await
        .unwrap();
}
