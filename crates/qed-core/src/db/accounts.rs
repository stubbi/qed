//! Account credentials and owner-authorized access tokens.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::native::{Account, is_name};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Use 2 to 39 lowercase letters, numbers or single hyphens.")]
    InvalidName,
    #[error("That account name is already in use.")]
    NameTaken,
    #[error("Your credentials changed. Sign in again.")]
    CredentialsChanged,
    #[error("Revoke an existing access token before creating another.")]
    TokenLimit,
    #[error("That active token name is in use. Choose another name.")]
    TokenNameTaken,
    #[error(
        "Sign in again to create an access token. QED asks for a sign-in from the last ten minutes."
    )]
    SignInAgain,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(sqlx::FromRow)]
pub struct Credentials {
    pub owner_id: Uuid,
    pub password_hash: String,
}

fn account_key(name: &str) -> String {
    crate::sha256_hex(
        format!(
            "qed-password-attempts/v1\n{}",
            name.trim().to_ascii_lowercase()
        )
        .as_bytes(),
    )
}

fn confirmation_key(name: &str) -> String {
    crate::sha256_hex(
        format!(
            "qed-password-confirmation/v1\n{}",
            name.trim().to_ascii_lowercase()
        )
        .as_bytes(),
    )
}

/// Reserve before hashing so concurrent requests and replicas share the same limit.
/// A successful password recovery clears the window independently.
pub async fn reserve_password_attempt(pool: &PgPool, name: &str) -> Result<Option<i64>, Error> {
    reserve_attempt(pool, account_key(name)).await
}

/// Only password-backed browser sessions may reserve this independent budget.
pub async fn reserve_confirmation_attempt(pool: &PgPool, name: &str) -> Result<Option<i64>, Error> {
    reserve_attempt(pool, confirmation_key(name)).await
}

async fn reserve_attempt(pool: &PgPool, key: String) -> Result<Option<i64>, Error> {
    let accepted: Option<i32> = sqlx::query_scalar(
        "insert into native_password_attempts (account_sha256, attempts) values ($1, 1)
         on conflict (account_sha256) do update set
             attempts = case when native_password_attempts.window_started <= now() - interval '10 minutes'
                 then 1 else native_password_attempts.attempts + 1 end,
             window_started = case when native_password_attempts.window_started <= now() - interval '10 minutes'
                 then now() else native_password_attempts.window_started end
         where native_password_attempts.window_started <= now() - interval '10 minutes'
            or native_password_attempts.attempts < 10
         returning attempts",
    )
    .bind(&key)
    .fetch_optional(pool)
    .await?;
    sqlx::query(
        "delete from native_password_attempts where account_sha256 in (
             select account_sha256 from native_password_attempts
             where window_started < now() - interval '20 minutes'
             order by window_started limit 100 for update skip locked
         )",
    )
    .execute(pool)
    .await?;
    if accepted.is_some() {
        return Ok(None);
    }
    let retry: i64 = sqlx::query_scalar(
        "select coalesce(max(ceil(extract(epoch from window_started + interval '10 minutes' - now())))::bigint, 1)
         from native_password_attempts where account_sha256 = $1",
    )
    .bind(key)
    .fetch_one(pool)
    .await?;
    Ok(Some(retry.max(1)))
}

pub async fn credentials(pool: &PgPool, name: &str) -> Result<Option<Credentials>, Error> {
    Ok(sqlx::query_as(
        "select c.owner_id, c.password_hash from native_credentials c
         join identities i on i.id = c.owner_id where i.handle = $1",
    )
    .bind(format!("qed:{name}"))
    .fetch_optional(pool)
    .await?)
}

pub async fn password_session(
    pool: &PgPool,
    session_sha256: &str,
) -> Result<Option<Account>, Error> {
    Ok(sqlx::query_as(
        "select i.id, substr(i.handle, 5) as name from native_sessions s
         join native_tokens t on t.id = s.token_id
         join identities i on i.id = t.owner_id
         join native_credentials c on c.owner_id = i.id
         where s.session_sha256 = $1 and s.expires_at > now() and t.expires_at > now()
           and t.revoked_at is null and t.browser_only and i.handle like 'qed:%'",
    )
    .bind(session_sha256)
    .fetch_optional(pool)
    .await?)
}

pub async fn register(
    pool: &PgPool,
    name: &str,
    password_hash: &str,
    recovery_sha256: &str,
) -> Result<Account, Error> {
    if !is_name(name) {
        return Err(Error::InvalidName);
    }
    let mut tx = pool.begin().await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2)
         on conflict (handle) do nothing returning id",
    )
    .bind(format!("qed:{name}"))
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let owner = owner.ok_or(Error::NameTaken)?;
    sqlx::query(
        "insert into native_credentials (owner_id, password_hash, recovery_sha256)
         values ($1, $2, $3)",
    )
    .bind(owner)
    .bind(password_hash)
    .bind(recovery_sha256)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Account {
        id: owner,
        name: name.into(),
    })
}

pub async fn start_session(
    pool: &PgPool,
    owner: Uuid,
    expected_password_hash: &str,
    token_sha256: &str,
    session_sha256: &str,
    previous: Option<&str>,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    // Serialize password recovery and session creation so an old password cannot
    // create a fresh session after recovery has revoked the previous sessions.
    lock_credentials(&mut tx, owner, expected_password_hash).await?;
    let token: Uuid = sqlx::query_scalar(
        "insert into native_tokens (owner_id, token_sha256, expires_at, label, browser_only)
         values ($1, $2, now() + interval '8 hours', 'Browser session', true) returning id",
    )
    .bind(owner)
    .bind(token_sha256)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into native_sessions (session_sha256, token_id, expires_at)
         values ($1, $2, now() + interval '8 hours')",
    )
    .bind(session_sha256)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    if let Some(previous) = previous {
        sqlx::query("delete from native_sessions where session_sha256 = $1")
            .bind(previous)
            .execute(&mut *tx)
            .await?;
    }
    // Expired browser credentials carry no authority and can be pruned in bounded batches.
    sqlx::query(
        "delete from native_sessions where token_id in (
             select id from native_tokens where owner_id = $1 and browser_only
             and expires_at <= now() order by expires_at limit 100
         )",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "delete from native_tokens where id in (
             select t.id from native_tokens t where t.owner_id = $1 and t.browser_only
             and t.expires_at <= now() and not exists (
                 select 1 from native_sessions s where s.token_id = t.id
             ) order by t.expires_at limit 100
         )",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn recover(
    pool: &PgPool,
    name: &str,
    recovery_sha256: &str,
    password_hash: &str,
    replacement_sha256: &str,
) -> Result<Option<Uuid>, Error> {
    let mut tx = pool.begin().await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        "update native_credentials c set password_hash = $3, recovery_sha256 = $4
         from identities i where i.id = c.owner_id and i.handle = $1
         and c.recovery_sha256 = $2 returning c.owner_id",
    )
    .bind(format!("qed:{name}"))
    .bind(recovery_sha256)
    .bind(password_hash)
    .bind(replacement_sha256)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(owner) = owner else {
        return Ok(None);
    };
    sqlx::query(
        "update native_tokens set revoked_at = now() where owner_id = $1 and revoked_at is null",
    )
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    sqlx::query("delete from native_password_attempts where account_sha256 in ($1, $2)")
        .bind(account_key(name))
        .bind(confirmation_key(name))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(owner))
}

#[derive(sqlx::FromRow)]
pub struct Token {
    pub id: Uuid,
    pub label: String,
    pub expires_at: DateTime<Utc>,
}

pub async fn tokens(pool: &PgPool, owner: Uuid) -> Result<Vec<Token>, Error> {
    Ok(sqlx::query_as(
        "select id, label, expires_at from native_tokens
         where owner_id = $1 and not browser_only and revoked_at is null and expires_at > now()
         order by created_at desc, id desc",
    )
    .bind(owner)
    .fetch_all(pool)
    .await?)
}

pub async fn create_token(
    pool: &PgPool,
    owner: Uuid,
    expected_password_hash: &str,
    token_sha256: &str,
    label: &str,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    lock_credentials(&mut tx, owner, expected_password_hash).await?;
    insert_token(&mut tx, owner, token_sha256, label).await?;
    tx.commit().await?;
    Ok(())
}

/// How long after a browser sign-in its session may create an access token.
pub const RECENT_SIGN_IN_MINUTES: i32 = 10;

/// Create an access token for the account of a browser session that signed in within the last
/// [`RECENT_SIGN_IN_MINUTES`]. A token acts for the account for 30 days, so a session someone left
/// open cannot make one.
pub async fn create_token_after_sign_in(
    pool: &PgPool,
    owner: Uuid,
    session_sha256: &str,
    token_sha256: &str,
    label: &str,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let recent: bool = sqlx::query_scalar(
        "select exists (select 1 from native_sessions s join native_tokens t on t.id = s.token_id
         where s.session_sha256 = $1 and t.owner_id = $2 and t.browser_only
           and t.revoked_at is null and s.expires_at > now()
           and s.created_at > now() - make_interval(mins => $3))",
    )
    .bind(session_sha256)
    .bind(owner)
    .bind(RECENT_SIGN_IN_MINUTES)
    .fetch_one(&mut *tx)
    .await?;
    if !recent {
        return Err(Error::SignInAgain);
    }
    insert_token(&mut tx, owner, token_sha256, label).await?;
    tx.commit().await?;
    Ok(())
}

/// Revoke one of the account's access tokens. Revoking only takes access away, so a signed-in
/// session may do it at any time.
pub async fn revoke_own_token(pool: &PgPool, owner: Uuid, token: Uuid) -> Result<bool, Error> {
    let done = sqlx::query(
        "update native_tokens set revoked_at = now()
         where owner_id = $1 and id = $2 and not browser_only and revoked_at is null",
    )
    .bind(owner)
    .bind(token)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

async fn insert_token(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    token_sha256: &str,
    label: &str,
) -> Result<(), Error> {
    // One token at a time per account, so two requests cannot both pass the limit.
    sqlx::query("select 1 from identities where id = $1 for update")
        .bind(owner)
        .execute(&mut **tx)
        .await?;
    let count: i64 = sqlx::query_scalar(
        "select count(*) from native_tokens where owner_id = $1 and not browser_only
         and revoked_at is null and expires_at > now()",
    )
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?;
    if count >= 20 {
        return Err(Error::TokenLimit);
    }
    let duplicate: bool = sqlx::query_scalar(
        "select exists (select 1 from native_tokens where owner_id = $1
         and not browser_only and revoked_at is null and expires_at > now()
         and lower(label) = lower($2))",
    )
    .bind(owner)
    .bind(label)
    .fetch_one(&mut **tx)
    .await?;
    if duplicate {
        return Err(Error::TokenNameTaken);
    }
    sqlx::query(
        "insert into native_tokens (owner_id, token_sha256, expires_at, label)
         values ($1, $2, now() + interval '30 days', $3)",
    )
    .bind(owner)
    .bind(token_sha256)
    .bind(label)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn lock_credentials(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    expected: &str,
) -> Result<(), Error> {
    let stored: Option<String> = sqlx::query_scalar(
        "select password_hash from native_credentials where owner_id = $1 for update",
    )
    .bind(owner)
    .fetch_optional(&mut **tx)
    .await?;
    if stored.as_deref() != Some(expected) {
        return Err(Error::CredentialsChanged);
    }
    Ok(())
}

pub async fn revoke_token(
    pool: &PgPool,
    owner: Uuid,
    token: Uuid,
    expected_password_hash: &str,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    lock_credentials(&mut tx, owner, expected_password_hash).await?;
    sqlx::query(
        "update native_tokens set revoked_at = now()
         where owner_id = $1 and id = $2 and not browser_only and revoked_at is null",
    )
    .bind(owner)
    .bind(token)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn replace_recovery(
    pool: &PgPool,
    owner: Uuid,
    expected_password_hash: &str,
    recovery_sha256: &str,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    lock_credentials(&mut tx, owner, expected_password_hash).await?;
    sqlx::query("update native_credentials set recovery_sha256 = $2 where owner_id = $1")
        .bind(owner)
        .bind(recovery_sha256)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn enroll(
    pool: &PgPool,
    owner: Uuid,
    password_hash: &str,
    recovery_sha256: &str,
    enrollment_sha256: &str,
    session_sha256: &str,
) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    let proof: Option<Uuid> = sqlx::query_scalar(
        "update native_enrollments e set consumed_at = now()
         where e.owner_id = $1 and e.token_sha256 = $2 and e.expires_at > now()
         and e.consumed_at is null and exists (
             select 1 from native_sessions s join native_tokens t on t.id = s.token_id
             where s.session_sha256 = $3 and t.owner_id = $1 and t.revoked_at is null
             and t.expires_at > now() and s.expires_at > now()
         ) returning e.id",
    )
    .bind(owner)
    .bind(enrollment_sha256)
    .bind(session_sha256)
    .fetch_optional(&mut *tx)
    .await?;
    if proof.is_none() {
        return Ok(false);
    }
    let done = sqlx::query(
        "insert into native_credentials (owner_id, password_hash, recovery_sha256)
         select id, $2, $3 from identities where id = $1 and handle like 'qed:%'
         on conflict (owner_id) do nothing",
    )
    .bind(owner)
    .bind(password_hash)
    .bind(recovery_sha256)
    .execute(&mut *tx)
    .await?;
    if done.rows_affected() != 1 {
        return Ok(false);
    }
    tx.commit().await?;
    Ok(true)
}

pub async fn issue_enrollment(
    pool: &PgPool,
    name: &str,
    token_sha256: &str,
) -> Result<(Uuid, DateTime<Utc>), Error> {
    let issued = sqlx::query_as(
        "insert into native_enrollments (owner_id, token_sha256)
         select i.id, $2 from identities i where i.handle = $1 and not exists (
             select 1 from native_credentials c where c.owner_id = i.id
         ) returning id, expires_at",
    )
    .bind(format!("qed:{name}"))
    .bind(token_sha256)
    .fetch_optional(pool)
    .await?;
    issued.ok_or(Error::CredentialsChanged)
}

pub async fn revoke_enrollment(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    sqlx::query("update native_enrollments set consumed_at = now() where id = $1")
        .bind(id)
        .execute(pool)
        .await?;
    Ok(())
}
