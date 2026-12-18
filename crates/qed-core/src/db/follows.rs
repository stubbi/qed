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
        "insert into follows (follower_id, handle, identity_id)
         select $1, $2, coalesce((select id from identities where handle = 'qed:' || $2),
                                 (select identity_id from owner_claims where login = $2))
         where (select count(*) from follows where follower_id = $1) < $3
         on conflict do nothing",
    )
    .bind(follower)
    .bind(&handle)
    .bind(MAX_FOLLOWS)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1 || following(pool, follower).await?.contains(&handle))
}

/// The account a handle means: the account with that handle, else the account that claimed the
/// GitHub owner of that name.
pub async fn identity_of(pool: &PgPool, handle: &str) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar::<_, Option<Uuid>>(
        "select coalesce((select id from identities where handle = 'qed:' || $1),
                         (select identity_id from owner_claims where login = $1))",
    )
    .bind(handle.to_ascii_lowercase())
    .fetch_one(pool)
    .await
}

pub async fn unfollow(pool: &PgPool, follower: Uuid, handle: &str) -> Result<(), sqlx::Error> {
    // By the name the follower sees: an account that changed its handle is found by the new one.
    let handle = handle.to_ascii_lowercase();
    sqlx::query(
        "delete from follows f where f.follower_id = $1
         and (f.handle = $2 and f.identity_id is null
              or f.identity_id = (select id from identities where handle = 'qed:' || $2)
              or f.handle = $2 and exists (
                  select 1 from owner_claims c where c.login = $2 and c.identity_id = f.identity_id))",
    )
    .bind(follower)
    .bind(handle)
    .execute(pool)
    .await?;
    Ok(())
}

/// The handles an account follows, in order. A follow of an account shows the account's handle as
/// it is now; a follow of a claimed owner shows the owner's login.
pub async fn following(pool: &PgPool, follower: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select case when f.identity_id is null
                       or exists (select 1 from owner_claims c
                                  where c.login = f.handle and c.identity_id = f.identity_id)
                     then f.handle else substr(i.handle, 5) end as handle
         from follows f left join identities i on i.id = f.identity_id
         where f.follower_id = $1 order by 1",
    )
    .bind(follower)
    .fetch_all(pool)
    .await
}

/// How many accounts an account follows.
pub async fn following_count(pool: &PgPool, follower: Uuid) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("select count(*) from follows where follower_id = $1")
        .bind(follower)
        .fetch_one(pool)
        .await
}

/// How many accounts follow `handle`.
pub async fn followers(pool: &PgPool, handle: &str) -> Result<i64, sqlx::Error> {
    let identity = identity_of(pool, handle).await?;
    followers_of(pool, identity, handle).await
}

/// How many accounts follow the person `identity`, or, for an owner nobody claimed, the login
/// `handle`. Not the account itself, should it have followed its own page before that was refused.
pub async fn followers_of(
    pool: &PgPool,
    identity: Option<Uuid>,
    handle: &str,
) -> Result<i64, sqlx::Error> {
    let handle = handle.to_ascii_lowercase();
    match identity {
        Some(id) => {
            sqlx::query_scalar(
                "select count(distinct follower_id) from follows
                 where identity_id = $1 and follower_id <> $1",
            )
            .bind(id)
            .fetch_one(pool)
            .await
        }
        None => {
            sqlx::query_scalar(
                "select count(distinct follower_id) from follows
                 where identity_id is null and handle = $1",
            )
            .bind(handle)
            .fetch_one(pool)
            .await
        }
    }
}

/// The GitHub owners the account `$1` follows, as a query of one column `login`: owners it follows
/// directly, and the owners claimed by accounts it follows; never the account's own.
pub(crate) const FOLLOWED_LOGINS: &str = "
    select f.handle as login from follows f
    where f.follower_id = $1 and f.identity_id is null
    union
    select c.login from follows f
    join owner_claims c on c.identity_id = f.identity_id
    where f.follower_id = $1
    except
    select login from owner_claims where identity_id = $1
    except
    select lower(login) from account_logins where identity_id = $1";

/// The GitHub owners that are the account `$1`, as a query of one column `login`: the owners it
/// claimed and the login it signs in with.
pub(crate) const OWN_LOGINS: &str = "
    select login from owner_claims where identity_id = $1
    union
    select lower(login) from account_logins where identity_id = $1";

/// Results first verified in the past `days` days in repositories of what `follower` follows:
/// GitHub owners directly, accounts through the owners they claimed. Newest first.
pub async fn feed(
    pool: &PgPool,
    follower: Uuid,
    days: i32,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let sql = format!(
        "with logins as ({FOLLOWED_LOGINS})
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
