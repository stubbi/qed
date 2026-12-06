//! Discussions on results: a title and comments by signed-in accounts
//! (`migrations/0313_native_discussions.sql`). Nothing here reads or writes a verdict.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// Comments one account may post in an hour.
pub const PER_HOUR: i64 = 30;

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Thread {
    pub id: i64,
    pub theorem_id: Uuid,
    pub title: String,
    pub author: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub comments: i64,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Comment {
    pub id: i64,
    pub author: String,
    pub body: String,
    pub created_at: DateTime<Utc>,
}

const THREAD: &str =
    "select d.id, d.theorem_id, d.title, substr(i.handle, 5) as author, d.created_at, d.updated_at,
        (select count(*) from discussion_comments c where c.discussion_id = d.id) as comments
     from discussions d join identities i on i.id = d.author_id";

/// The discussions on a result, most recently active first.
pub async fn on(pool: &PgPool, theorem: Uuid, limit: i64) -> Result<Vec<Thread>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{THREAD} where d.theorem_id = $1 order by d.updated_at desc limit $2"
    ))
    .bind(theorem)
    .bind(limit)
    .fetch_all(pool)
    .await
}

pub async fn thread(pool: &PgPool, id: i64) -> Result<Option<Thread>, sqlx::Error> {
    sqlx::query_as(&format!("{THREAD} where d.id = $1"))
        .bind(id)
        .fetch_optional(pool)
        .await
}

pub async fn comments(pool: &PgPool, id: i64) -> Result<Vec<Comment>, sqlx::Error> {
    sqlx::query_as(
        "select c.id, substr(i.handle, 5) as author, c.body, c.created_at from discussion_comments c
         join identities i on i.id = c.author_id where c.discussion_id = $1 order by c.id limit 500",
    )
    .bind(id)
    .fetch_all(pool)
    .await
}

/// Comments `author` posted in the past hour.
pub async fn recent(pool: &PgPool, author: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "select count(*) from discussion_comments where author_id = $1 and created_at > now() - interval '1 hour'",
    )
    .bind(author)
    .fetch_one(pool)
    .await
}

/// Start a discussion with its first comment. Returns its ID.
pub async fn start(
    pool: &PgPool,
    theorem: Uuid,
    author: Uuid,
    title: &str,
    body: &str,
) -> Result<i64, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let id: i64 = sqlx::query_scalar(
        "insert into discussions (theorem_id, author_id, title) values ($1, $2, $3) returning id",
    )
    .bind(theorem)
    .bind(author)
    .bind(title)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into discussion_comments (discussion_id, author_id, body) values ($1, $2, $3)",
    )
    .bind(id)
    .bind(author)
    .bind(body)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

/// Add a comment and mark the discussion active.
pub async fn reply(pool: &PgPool, id: i64, author: Uuid, body: &str) -> Result<(), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query(
        "insert into discussion_comments (discussion_id, author_id, body) values ($1, $2, $3)",
    )
    .bind(id)
    .bind(author)
    .bind(body)
    .execute(&mut *tx)
    .await?;
    sqlx::query("update discussions set updated_at = now() where id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
