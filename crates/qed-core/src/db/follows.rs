//! Following pages at `/{handle}`, and the people Home suggests following
//! (`migrations/0311_native_follows.sql`).

use sqlx::PgPool;
use uuid::Uuid;

use crate::read::owners;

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

/// Someone in a list of followers or of follows.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Person {
    /// The handle of an account, or the login of a GitHub owner.
    pub handle: String,
    /// The account's name, or the owner's login.
    pub name: String,
    /// The page name the picture is addressed under and its SHA-256, when there is a picture.
    pub avatar_page: Option<String>,
    pub avatar_sha256: Option<String>,
}

/// Most people one page of followers or follows lists.
pub const PAGE: i64 = 50;

/// The accounts that follow the person `identity`, or, for an owner nobody claimed, the login
/// `handle`: newest follow first, the `limit` after the follower whose handle is `after`. Read
/// through `web_follows_identity_recent` or `web_follows_handle_page`, so a page never sorts every
/// follower.
pub async fn followers_page(
    pool: &PgPool,
    identity: Option<Uuid>,
    handle: &str,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<Person>, sqlx::Error> {
    sqlx::query_as(&followers_sql(identity.is_some()))
        .bind(identity)
        .bind(handle.to_ascii_lowercase())
        .bind(after.unwrap_or(""))
        .bind(limit)
        .fetch_all(pool)
        .await
}

fn followers_sql(account: bool) -> String {
    let which = |f: &str| {
        if account {
            format!("{f}.identity_id = $1 and {f}.follower_id <> $1")
        } else {
            format!("{f}.identity_id is null and {f}.handle = $2")
        }
    };
    let (f, c) = (which("f"), which("c"));
    // An account may follow a person under an old handle and the current one. Only its newest
    // follow counts, so it is listed once.
    format!(
        "select substr(i.handle, 5) as handle, i.display_name as name,
                case when a.sha256 is not null then substr(i.handle, 5) end as avatar_page,
                a.sha256 as avatar_sha256
         from follows f
         join identities i on i.id = f.follower_id and i.handle like 'qed:%'
         left join avatars a on a.identity_id = i.id
         where {f}
           and ($3 = '' or (f.created_at, f.follower_id) < (
               select c.created_at, c.follower_id from follows c
               join identities ci on ci.id = c.follower_id
               where {c} and ci.handle = 'qed:' || $3
               order by c.created_at desc limit 1))
           and not exists (
               select 1 from follows n
               where n.follower_id = f.follower_id and n.identity_id = f.identity_id
                 and (n.created_at, n.handle) > (f.created_at, f.handle))
         order by f.created_at desc, f.follower_id desc limit $4"
    )
}

/// The handles `follower` follows, as [`following`] names them, with names and pictures: by
/// handle, the `limit` after the handle `after`. Two follows that name the same person, by an old
/// handle and the current one, are listed once. An account follows at most [`MAX_FOLLOWS`], so
/// the sort is bounded.
pub async fn following_page(
    pool: &PgPool,
    follower: Uuid,
    after: Option<&str>,
    limit: i64,
) -> Result<Vec<Person>, sqlx::Error> {
    sqlx::query_as(FOLLOWING_SQL)
        .bind(follower)
        .bind(after.unwrap_or(""))
        .bind(limit)
        .fetch_all(pool)
        .await
}

const FOLLOWING_SQL: &str = "select handle, name, avatar_page, avatar_sha256 from (
         select distinct on (r.handle collate \"C\") r.handle, r.name, r.avatar_page,
                r.avatar_sha256
         from follows f
         left join identities i on i.id = f.identity_id
         left join owner_claims c on c.login = f.handle and c.identity_id = f.identity_id
         left join avatars a on a.identity_id = f.identity_id and i.handle like 'qed:%'
         left join avatars g on g.github_id = f.handle and f.identity_id is null
         cross join lateral (
             -- An owner the person claimed is named by its login, an account by its handle.
             select case when f.identity_id is null or c.login is not null then f.handle
                         else substr(i.handle, 5) end as handle,
                    case when f.identity_id is null or c.login is not null then f.handle
                         else i.display_name end as name,
                    case when a.sha256 is not null then substr(i.handle, 5)
                         when g.sha256 is not null then f.handle end as avatar_page,
                    coalesce(a.sha256, g.sha256) as avatar_sha256) r
         where f.follower_id = $1
         order by r.handle collate \"C\", f.created_at desc) y
     where handle collate \"C\" > $2 collate \"C\"
     order by handle collate \"C\" limit $3";

/// The queries of a profile's people lists, for the performance tests.
#[derive(Clone, Copy, Debug)]
pub enum Read {
    /// The followers of an account.
    Followers,
    /// The followers of a GitHub owner nobody claimed.
    OwnerFollowers,
    /// The people an account follows.
    Following,
    /// People an account might follow.
    Suggestions,
}

/// The plan of `read` for the account `identity` or the login `handle`, as JSON text, for the
/// performance tests. `after` is a cursor, so the plan covers a page after the first.
pub async fn plan(
    conn: &mut sqlx::PgConnection,
    read: Read,
    identity: Uuid,
    handle: &str,
    after: &str,
) -> Result<String, sqlx::Error> {
    let sql = match read {
        Read::Followers => followers_sql(true),
        Read::OwnerFollowers => followers_sql(false),
        Read::Following => FOLLOWING_SQL.to_owned(),
        Read::Suggestions => suggestions_sql(),
    };
    let explain = format!("explain (format json) {sql}");
    let q = sqlx::query_scalar::<_, serde_json::Value>(&explain);
    let q = match read {
        Read::Followers | Read::OwnerFollowers => q.bind(Some(identity)).bind(handle),
        Read::Following => q.bind(identity),
        Read::Suggestions => {
            return Ok(q
                .bind(identity)
                .bind(3_i64)
                .fetch_one(conn)
                .await?
                .to_string());
        }
    };
    Ok(q.bind(after)
        .bind(PAGE + 1)
        .fetch_one(conn)
        .await?
        .to_string())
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

/// Someone the account might follow.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Suggestion {
    /// An account's handle, or a GitHub owner's login.
    pub handle: String,
    /// Verified results of the GitHub owners it claimed and of its own QED projects, each project
    /// once.
    pub verified: i64,
    /// It follows the account.
    pub follows_you: bool,
    /// The top-level field of its largest project, such as `mathematics`.
    pub field: Option<String>,
}

/// Accounts that follow the reader and are read for suggestions, newest first.
const FANS: i64 = 50;

fn suggestions_sql() -> String {
    format!(
        "with followed as materialized (
             {FOLLOWED_LOGINS}
             union select handle from follows where follower_id = $1
             union select substr(i.handle, 5) from follows f
                   join identities i on i.id = f.identity_id where f.follower_id = $1),
         mine as materialized ({OWN_LOGINS}),
         fans as materialized (
             select i.id, substr(i.handle, 5) as handle from (
                 select distinct f.follower_id from (
                     select follower_id from follows
                     where identity_id = $1 and follower_id <> $1
                     order by created_at desc limit {FANS}) f) n
             join identities i on i.id = n.follower_id and i.handle like 'qed:%'
             where not exists (
                 select 1 from follows m where m.follower_id = $1 and m.identity_id = i.id)),
         back as (
             select a.handle, true as follows_you,
                    -- Over the union of its projects, as a profile counts them, so a project
                    -- both claimed and published is counted once.
                    (select coalesce(sum(s.verified), 0)::int8 from web_project_stats s
                     where s.project_id in (
                         select p.id from owner_claims c
                         join projects p on p.repo_key like 'github.com/%'
                              and split_part(p.repo_key, '/', 2) = c.login
                         where c.identity_id = a.id and p.visibility = 'public'
                         union
                         select p.id from projects p
                         where p.owner_id = a.id and p.visibility = 'public')) as verified,
                    (select o.field from owner_claims c join web_owner_stats o on o.login = c.login
                     where c.identity_id = a.id order by o.verified desc limit 1) as field
             from fans a),
         top as (
             select o.login as handle, false as follows_you, o.verified, o.field
             from web_owner_stats o
             where o.verified > 0
               and o.login not in (select login from followed where login is not null)
               and o.login not in (select login from mine where login is not null)
               and not exists (select 1 from owner_claims c join fans a on a.id = c.identity_id
                               where c.login = o.login)
             order by o.verified desc, o.login limit $2)
         select handle, verified, follows_you, field from (
             select * from back union all select * from top) x
         order by follows_you desc, verified desc, handle limit $2"
    )
}

/// Up to `limit` people `account` might follow, never one it follows or is: accounts that follow
/// it first, then the GitHub owners with the most verified results. Read from the summaries
/// `web_owner_stats` and `web_project_stats`, at most [`FANS`] followers, and the owners walked
/// largest first through `web_owner_stats_verified` until `limit` are found.
pub async fn suggestions(
    pool: &PgPool,
    account: Uuid,
    limit: i64,
) -> Result<Vec<Suggestion>, sqlx::Error> {
    sqlx::query_as(&suggestions_sql())
        .bind(account)
        .bind(limit)
        .fetch_all(pool)
        .await
}
