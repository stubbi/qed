//! Access tokens an account makes for its agents and the CLI.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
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
