//! Following pages at `/@handle`, and the results Home shows for them
//! (`migrations/0311_native_follows.sql`).

use sqlx::PgPool;
use uuid::Uuid;

use crate::read::theorems::{ROW_SELECT, TheoremRow};
use crate::read::{LISTED_SQL, owners};

/// Most handles one account follows.
pub const MAX_FOLLOWS: i64 = 1000;

/// The names that are the account itself, in lower case: its handle, the GitHub login it signs
/// in with, and the GitHub owners it claimed.
pub async fn selves(pool: &PgPool, id: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select substr(handle, 5) from identities where id = $1 and handle like 'qed:%'
         union select lower(login) from account_logins where identity_id = $1
         union select login from owner_claims where identity_id = $1",
    )
    .bind(id)
    .fetch_all(pool)
    .await
}

/// Follow `handle`. Returns false when the account follows too many already, or when `handle` is
/// the account itself.
pub async fn follow(pool: &PgPool, follower: Uuid, handle: &str) -> Result<bool, sqlx::Error> {
    let handle = handle.to_ascii_lowercase();
    if !owners::valid_login(&handle) {
        return Ok(false);
    }
    if selves(pool, follower).await?.contains(&handle) {
        // A follow of itself from before this rule goes too.
        unfollow(pool, follower, &handle).await?;
        return Ok(false);
    }
    let done = sqlx::query(
        "insert into follows (follower_id, handle)
         select $1, $2 where (select count(*) from follows where follower_id = $1) < $3
         on conflict do nothing",
    )
    .bind(follower)
    .bind(&handle)
    .bind(MAX_FOLLOWS)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1 || following(pool, follower).await?.contains(&handle))
}

pub async fn unfollow(pool: &PgPool, follower: Uuid, handle: &str) -> Result<(), sqlx::Error> {
    sqlx::query("delete from follows where follower_id = $1 and handle = $2")
        .bind(follower)
        .bind(handle.to_ascii_lowercase())
        .execute(pool)
        .await?;
    Ok(())
}

/// The handles an account follows, in order.
pub async fn following(pool: &PgPool, follower: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("select handle from follows where follower_id = $1 order by handle")
        .bind(follower)
        .fetch_all(pool)
        .await
}

/// How many accounts follow `handle`.
pub async fn followers(pool: &PgPool, handle: &str) -> Result<i64, sqlx::Error> {
    // Not the account itself, should it have followed its own page before that was refused.
    sqlx::query_scalar(
        "select count(*) from follows f where f.handle = $1
         and not exists (select 1 from identities i where i.id = f.follower_id and i.handle = 'qed:' || $1)",
    )
        .bind(handle.to_ascii_lowercase())
        .fetch_one(pool)
        .await
}

/// Results first verified in the past `days` days in repositories of what `follower` follows:
/// GitHub owners directly, accounts through the owners they claimed. Newest first.
pub async fn feed(
    pool: &PgPool,
    follower: Uuid,
    days: i32,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "with logins as (
             select f.handle as login from follows f where f.follower_id = $1
             union
             select c.login from follows f
             join identities i on i.handle = 'qed:' || f.handle
             join owner_claims c on c.identity_id = i.id
             where f.follower_id = $1
             except
             select login from owner_claims where identity_id = $1
             except
             select lower(login) from account_logins where identity_id = $1
         )
         {ROW_SELECT}
         where t.status in {LISTED_SQL} and t.visibility = 'public'
           and t.first_verified_at > now() - make_interval(days => $2)
           and p.repo_key like 'github.com/%'
           and split_part(p.repo_key, '/', 2) in (select login from logins)
         order by t.first_verified_at desc, t.id desc limit $3"
    );
    sqlx::query_as(&sql)
        .bind(follower)
        .bind(days)
        .bind(limit)
        .fetch_all(pool)
        .await
}
