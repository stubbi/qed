//! What an account's settings page reads and changes: its ways to sign in, its passkeys and its
//! browser sessions. Every query is scoped to the account that asks.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, sqlx::FromRow)]
pub struct GitHubLogin {
    pub login: String,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Email {
    pub email: String,
    pub verified_at: DateTime<Utc>,
}

#[derive(Debug, sqlx::FromRow)]
pub struct Passkey {
    pub credential_id: Vec<u8>,
    pub name: String,
    pub created_at: DateTime<Utc>,
    pub last_used_at: Option<DateTime<Utc>>,
}

/// Every way an account can sign in.
#[derive(Debug)]
pub struct Methods {
    pub github: Option<GitHubLogin>,
    pub emails: Vec<Email>,
    pub passkeys: Vec<Passkey>,
    /// A workspace password, from before GitHub and email sign-in.
    pub password: bool,
}

impl Methods {
    pub fn count(&self) -> usize {
        usize::from(self.github.is_some())
            + self.emails.len()
            + self.passkeys.len()
            + usize::from(self.password)
    }
}

pub async fn methods(pool: &PgPool, id: Uuid) -> Result<Methods, sqlx::Error> {
    let github = sqlx::query_as(
        "select login, created_at from account_logins
         where identity_id = $1 and provider = 'github' order by created_at limit 1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let emails = sqlx::query_as(
        "select email, verified_at from account_emails where identity_id = $1 order by verified_at",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let passkeys = sqlx::query_as(
        "select credential_id, name, created_at, last_used_at from passkeys
         where identity_id = $1 order by created_at",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    let password =
        sqlx::query_scalar("select exists (select 1 from native_credentials where owner_id = $1)")
            .bind(id)
            .fetch_one(pool)
            .await?;
    Ok(Methods {
        github,
        emails,
        passkeys,
        password,
    })
}

#[derive(Debug, thiserror::Error)]
pub enum RemoveError {
    #[error("This passkey is your only way to sign in. Add another way before you remove it.")]
    Last,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Remove one of the account's passkeys, unless it is the account's last way to sign in. Returns
/// whether the account had that passkey.
pub async fn remove_passkey(
    pool: &PgPool,
    id: Uuid,
    credential_id: &[u8],
) -> Result<bool, RemoveError> {
    let mut tx = pool.begin().await?;
    // Two removals at once must not leave the account with nothing.
    sqlx::query("select 1 from identities where id = $1 for update")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let methods: i64 = sqlx::query_scalar(
        "select (select count(*) from account_logins where identity_id = $1)
              + (select count(*) from account_emails where identity_id = $1)
              + (select count(*) from passkeys where identity_id = $1)
              + (select count(*) from native_credentials where owner_id = $1)",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    let removed = sqlx::query("delete from passkeys where identity_id = $1 and credential_id = $2")
        .bind(id)
        .bind(credential_id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if removed > 0 && methods <= 1 {
        return Err(RemoveError::Last);
    }
    tx.commit().await?;
    Ok(removed > 0)
}

#[derive(Debug, sqlx::FromRow)]
pub struct Session {
    /// The session of the browser that asks.
    pub current: bool,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// The account's open browser sessions, the asking one first.
pub async fn sessions(
    pool: &PgPool,
    id: Uuid,
    current_sha256: &str,
) -> Result<Vec<Session>, sqlx::Error> {
    sqlx::query_as(
        "select s.session_sha256 = $2 as current, s.created_at, s.expires_at
         from native_sessions s join native_tokens t on t.id = s.token_id
         where t.owner_id = $1 and t.browser_only and t.revoked_at is null and s.expires_at > now()
         order by current desc, s.created_at desc
         limit 50",
    )
    .bind(id)
    .bind(current_sha256)
    .fetch_all(pool)
    .await
}

/// End every browser session of the account except the asking one. Returns how many ended.
pub async fn end_other_sessions(
    pool: &PgPool,
    id: Uuid,
    current_sha256: &str,
) -> Result<u64, sqlx::Error> {
    let ended = sqlx::query(
        "with s as (
             delete from native_sessions s using native_tokens t
             where t.id = s.token_id and t.owner_id = $1 and t.browser_only
               and s.session_sha256 <> $2
             returning s.token_id)
         update native_tokens set revoked_at = now()
         where id in (select token_id from s) and browser_only and revoked_at is null",
    )
    .bind(id)
    .bind(current_sha256)
    .execute(pool)
    .await?;
    Ok(ended.rows_affected())
}

/// When the asking browser signed in.
pub async fn signed_in_at(
    pool: &PgPool,
    session_sha256: &str,
) -> Result<Option<DateTime<Utc>>, sqlx::Error> {
    sqlx::query_scalar("select created_at from native_sessions where session_sha256 = $1")
        .bind(session_sha256)
        .fetch_optional(pool)
        .await
}
