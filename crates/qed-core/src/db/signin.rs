//! Sign-in for people: GitHub accounts by their immutable ID, email addresses proved with a code,
//! accounts created from either, browser sessions, and claims on GitHub owners
//! (`migrations/0310_native_sign_in.sql`).

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::native::{Account, is_name};

/// How long a sign-in session lasts.
pub const SESSION_DAYS: i32 = 30;
/// How long a code is good for, and how many tries it allows.
pub const CODE_MINUTES: i32 = 10;
pub const CODE_TRIES: i32 = 5;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Use 2 to 39 lowercase letters, numbers or single hyphens.")]
    InvalidHandle,
    #[error("That handle is taken.")]
    HandleTaken,
    #[error(
        "That handle belongs to the GitHub account of the same name. Sign in with that account to use it."
    )]
    HandleReserved,
    #[error("That name is reserved for a QED page. Choose another handle.")]
    NameReserved,
    #[error("Only a handle that QED now reserves for a page can be changed here.")]
    NotReserved,
    #[error("This sign-in has expired. Start again.")]
    Expired,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// The stored form of a code sent to `email`.
pub fn code_hash(email: &str, code: &str) -> String {
    crate::sha256_hex(format!("qed-sign-in-code/v1\n{email}\n{code}").as_bytes())
}

/// What a sign-in proved about someone: a GitHub account, an email address, or both.
#[derive(Debug, Clone, Default, PartialEq, Eq, sqlx::FromRow)]
pub struct Proof {
    pub provider: Option<String>,
    pub subject: Option<String>,
    pub login: Option<String>,
    pub email: Option<String>,
    pub name: Option<String>,
    /// A GitHub owner this account owns, checked with GitHub: its repositories are claimed with
    /// the account.
    pub claim_login: Option<String>,
}

/// The account a GitHub account signs in to, updating the login it goes by.
pub async fn account_for_github(
    pool: &PgPool,
    github_id: &str,
    login: &str,
) -> Result<Option<Account>, Error> {
    Ok(sqlx::query_as(
        "update account_logins l set login = $2, seen_at = now()
         from identities i
         where l.provider = 'github' and l.subject = $1 and i.id = l.identity_id
         returning i.id, substr(i.handle, 5) as name",
    )
    .bind(github_id)
    .bind(login)
    .fetch_optional(pool)
    .await?)
}

/// The account an email address signs in to.
pub async fn account_for_email(pool: &PgPool, email: &str) -> Result<Option<Account>, Error> {
    Ok(sqlx::query_as(
        "select i.id, substr(i.handle, 5) as name from account_emails e
         join identities i on i.id = e.identity_id where e.email = $1",
    )
    .bind(email)
    .fetch_optional(pool)
    .await?)
}

/// Store a new code for `email`. Returns its ID and how many were sent to the address in the
/// past hour, this one included.
pub async fn new_code(pool: &PgPool, email: &str, code_sha256: &str) -> Result<(Uuid, i64), Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("delete from sign_in_codes where expires_at < now() - interval '1 day'")
        .execute(&mut *tx)
        .await?;
    let id: Uuid = sqlx::query_scalar(
        "insert into sign_in_codes (email, code_sha256, expires_at)
         values ($1, $2, now() + make_interval(mins => $3)) returning id",
    )
    .bind(email)
    .bind(code_sha256)
    .bind(CODE_MINUTES)
    .fetch_one(&mut *tx)
    .await?;
    let recent: i64 = sqlx::query_scalar(
        "select count(*) from sign_in_codes where email = $1 and created_at > now() - interval '1 hour'",
    )
    .bind(email)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok((id, recent))
}

/// The outcome of entering a code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CodeCheck {
    /// It matched: the address it was sent to.
    Proved(String),
    /// It did not match; this many tries are left.
    Wrong(i32),
    /// The code expired, was used, or ran out of tries.
    Gone,
}

/// Check `code` against the code `id`. A wrong code uses a try; the fifth wrong one ends it.
pub async fn use_code(pool: &PgPool, id: Uuid, code: &str) -> Result<CodeCheck, Error> {
    let mut tx = pool.begin().await?;
    let row: Option<(String, String, i32)> = sqlx::query_as(
        "select email, code_sha256, attempts from sign_in_codes
         where id = $1 and used_at is null and expires_at > now() and attempts < $2 for update",
    )
    .bind(id)
    .bind(CODE_TRIES)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((email, want, attempts)) = row else {
        return Ok(CodeCheck::Gone);
    };
    let code_sha256 = code_hash(&email, code);
    // Both are hashes of a salted code, so comparing them leaks nothing about the code.
    let ok = want == code_sha256;
    let outcome = if ok {
        sqlx::query(
            "update sign_in_codes set used_at = now() where email = $1 and used_at is null",
        )
        .bind(&email)
        .execute(&mut *tx)
        .await?;
        CodeCheck::Proved(email)
    } else {
        sqlx::query("update sign_in_codes set attempts = attempts + 1 where id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        match CODE_TRIES - attempts - 1 {
            0 => CodeCheck::Gone,
            left => CodeCheck::Wrong(left),
        }
    };
    tx.commit().await?;
    Ok(outcome)
}

/// Hold what a sign-in proved until its person chooses a handle.
pub async fn hold(pool: &PgPool, token_sha256: &str, proof: &Proof) -> Result<(), Error> {
    sqlx::query("delete from sign_in_pending where expires_at < now()")
        .execute(pool)
        .await?;
    sqlx::query(
        "insert into sign_in_pending (token_sha256, provider, subject, login, email, name, claim_login, expires_at)
         values ($1, $2, $3, $4, $5, $6, $7, now() + interval '1 hour')",
    )
    .bind(token_sha256)
    .bind(&proof.provider)
    .bind(&proof.subject)
    .bind(&proof.login)
    .bind(&proof.email)
    .bind(&proof.name)
    .bind(&proof.claim_login)
    .execute(pool)
    .await?;
    Ok(())
}

/// What a held sign-in proved, while it lasts.
pub async fn held(pool: &PgPool, token_sha256: &str) -> Result<Option<Proof>, Error> {
    Ok(sqlx::query_as(
        "select provider, subject, login, email, name, claim_login from sign_in_pending
         where token_sha256 = $1 and expires_at > now()",
    )
    .bind(token_sha256)
    .fetch_optional(pool)
    .await?)
}

/// Whether `handle` is free for the person a sign-in proved. A handle that is the login of a
/// GitHub account owning verified repositories stays that account's.
pub async fn handle_free(pool: &PgPool, handle: &str, proof: &Proof) -> Result<(), Error> {
    if !is_name(handle) {
        return Err(Error::InvalidHandle);
    }
    if crate::names::is_reserved(handle) {
        return Err(Error::NameReserved);
    }
    let taken: bool =
        sqlx::query_scalar("select exists (select 1 from identities where handle = $1)")
            .bind(format!("qed:{handle}"))
            .fetch_one(pool)
            .await?;
    if taken {
        return Err(Error::HandleTaken);
    }
    let owns = proof
        .login
        .as_deref()
        .is_some_and(|l| l.eq_ignore_ascii_case(handle));
    let reserved: bool = sqlx::query_scalar(
        "select exists (select 1 from projects where repo_key like $1 and visibility = 'public')",
    )
    .bind(format!("github.com/{handle}/%"))
    .fetch_one(pool)
    .await?;
    if reserved && !owns {
        return Err(Error::HandleReserved);
    }
    Ok(())
}

/// Create the account a held sign-in proved, with `handle` and `name`, and drop the hold.
pub async fn create_account(
    pool: &PgPool,
    token_sha256: &str,
    handle: &str,
    name: &str,
) -> Result<Account, Error> {
    let mut tx = pool.begin().await?;
    let proof: Option<Proof> = sqlx::query_as(
        "delete from sign_in_pending where token_sha256 = $1 and expires_at > now()
         returning provider, subject, login, email, name, claim_login",
    )
    .bind(token_sha256)
    .fetch_optional(&mut *tx)
    .await?;
    let proof = proof.ok_or(Error::Expired)?;
    handle_free(pool, handle, &proof).await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2)
         on conflict (handle) do nothing returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(name)
    .fetch_optional(&mut *tx)
    .await?;
    let id = id.ok_or(Error::HandleTaken)?;
    link(&mut tx, id, &proof).await?;
    if let (Some(login), Some(subject)) = (&proof.claim_login, &proof.subject) {
        sqlx::query(
            "insert into owner_claims (login, identity_id, github_id) values ($1, $2, $3)
             on conflict (login) do nothing",
        )
        .bind(login.to_ascii_lowercase())
        .bind(id)
        .bind(subject)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Account {
        id,
        name: handle.to_string(),
    })
}

/// Link what a sign-in proved to an account. A GitHub account or an address already linked to
/// another account stays there.
pub async fn link(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    proof: &Proof,
) -> Result<(), Error> {
    if let (Some("github"), Some(subject), Some(login)) =
        (proof.provider.as_deref(), &proof.subject, &proof.login)
    {
        sqlx::query(
            "insert into account_logins (provider, subject, identity_id, login)
             values ('github', $1, $2, $3) on conflict do nothing",
        )
        .bind(subject)
        .bind(id)
        .bind(login)
        .execute(&mut **tx)
        .await?;
        let holds: bool = sqlx::query_scalar(
            "select exists (select 1 from account_logins
                            where provider = 'github' and subject = $1 and identity_id = $2)",
        )
        .bind(subject)
        .bind(id)
        .fetch_one(&mut **tx)
        .await?;
        // Credit reported for this login goes to the account that holds the GitHub account.
        if holds {
            super::batch_publications::claim_reported(&mut **tx, id, subject, login).await?;
        }
    }
    if let Some(email) = &proof.email {
        sqlx::query("insert into account_emails (email, identity_id) values ($1, $2) on conflict do nothing")
            .bind(email)
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Start a browser session for `owner`: a browser-only token and its session.
pub async fn start_session(
    pool: &PgPool,
    owner: Uuid,
    token_sha256: &str,
    session_sha256: &str,
    previous: Option<&str>,
) -> Result<(), Error> {
    let mut tx = pool.begin().await?;
    let token: Uuid = sqlx::query_scalar(
        "insert into native_tokens (owner_id, token_sha256, expires_at, label, browser_only)
         values ($1, $2, now() + make_interval(days => $3), 'Browser sign-in', true) returning id",
    )
    .bind(owner)
    .bind(token_sha256)
    .bind(SESSION_DAYS)
    .fetch_one(&mut *tx)
    .await?;
    sqlx::query(
        "insert into native_sessions (session_sha256, token_id, expires_at)
         values ($1, $2, now() + make_interval(days => $3))",
    )
    .bind(session_sha256)
    .bind(token)
    .bind(SESSION_DAYS)
    .execute(&mut *tx)
    .await?;
    if let Some(previous) = previous {
        sqlx::query("delete from native_sessions where session_sha256 = $1")
            .bind(previous)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// End a browser session and revoke its token.
pub async fn end_session(pool: &PgPool, session_sha256: &str) -> Result<(), Error> {
    sqlx::query(
        "with s as (delete from native_sessions where session_sha256 = $1 returning token_id)
         update native_tokens set revoked_at = now()
         where id in (select token_id from s) and browser_only and revoked_at is null",
    )
    .bind(session_sha256)
    .execute(pool)
    .await?;
    Ok(())
}

/// Record that `owner` claimed the GitHub account `login` (ID `github_id`), whose repositories
/// QED attributes to it. A claim already made stays with its account.
pub async fn claim(
    pool: &PgPool,
    owner: Uuid,
    login: &str,
    github_id: &str,
) -> Result<bool, Error> {
    let done = sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ($1, $2, $3)
         on conflict (login) do nothing",
    )
    .bind(login.to_ascii_lowercase())
    .bind(owner)
    .bind(github_id)
    .execute(pool)
    .await?;
    let claimed = done.rows_affected() == 1;
    if claimed {
        // Follows of the owner from before the claim now point at the account.
        sqlx::query(
            "update follows set identity_id = $1 where identity_id is null and handle = $2",
        )
        .bind(owner)
        .bind(login.to_ascii_lowercase())
        .execute(pool)
        .await?;
    }
    Ok(claimed)
}

/// A QED account as its profile shows it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Profile {
    pub id: Uuid,
    pub handle: String,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    /// The GitHub logins it claimed, in lower case.
    pub claims: Vec<String>,
    /// The GitHub login it signs in with, as GitHub last wrote it.
    pub github: Option<String>,
    /// `person`, `organisation` or `agent`.
    pub kind: String,
}

/// The account with `handle`, if there is one.
pub async fn profile(pool: &PgPool, handle: &str) -> Result<Option<Profile>, sqlx::Error> {
    sqlx::query_as(
        "select i.id, substr(i.handle, 5) as handle, i.display_name as name, i.created_at,
                coalesce((select array_agg(c.login order by c.login) from owner_claims c where c.identity_id = i.id), '{}') as claims,
                (select l.login from account_logins l where l.identity_id = i.id and l.provider = 'github' order by l.seen_at desc limit 1) as github,
                i.kind
         from identities i where i.handle = $1",
    )
    .bind(format!("qed:{}", handle.to_ascii_lowercase()))
    .fetch_optional(pool)
    .await
}

/// The account that claimed the GitHub owner `login`, if any.
/// The account that signs in as the GitHub login `login`, as GitHub last wrote it, with GitHub's
/// ID for that account.
pub async fn github_holder(
    pool: &PgPool,
    login: &str,
) -> Result<Option<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(
        "select identity_id, subject from account_logins
         where provider = 'github' and lower(login) = lower($1)
         order by seen_at desc limit 1",
    )
    .bind(login)
    .fetch_optional(pool)
    .await
}

pub async fn claimed_by(pool: &PgPool, login: &str) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select substr(i.handle, 5) from owner_claims c join identities i on i.id = c.identity_id
         where c.login = $1",
    )
    .bind(login.to_ascii_lowercase())
    .fetch_optional(pool)
    .await
}

/// Change an account's display name.
pub async fn rename(pool: &PgPool, owner: Uuid, name: &str) -> Result<(), Error> {
    sqlx::query("update identities set display_name = $2 where id = $1")
        .bind(owner)
        .bind(name)
        .execute(pool)
        .await?;
    Ok(())
}

/// Change the handle of an account whose handle is now reserved for a QED page (ADR 0051). The
/// new handle is checked as at sign-up; `github_login` is the GitHub login the account signs in
/// with, which may take a handle of the same name. Follows that point at the account move to the
/// new handle. The old address is not redirected, so a later holder of the name is not
/// mistaken for the account.
pub async fn rename_handle(
    pool: &PgPool,
    id: Uuid,
    new: &str,
    github_login: Option<&str>,
) -> Result<(), Error> {
    let old: String = sqlx::query_scalar("select substr(handle, 5) from identities where id = $1")
        .bind(id)
        .fetch_one(pool)
        .await?;
    if !crate::names::is_reserved(&old) {
        return Err(Error::NotReserved);
    }
    let proof = Proof {
        login: github_login.map(str::to_string),
        ..Proof::default()
    };
    handle_free(pool, new, &proof).await?;
    let mut tx = pool.begin().await?;
    let moved = sqlx::query("update identities set handle = $2 where id = $1 and handle = $3")
        .bind(id)
        .bind(format!("qed:{new}"))
        .bind(format!("qed:{old}"))
        .execute(&mut *tx)
        .await;
    match moved {
        Ok(r) if r.rows_affected() == 1 => {}
        Ok(_) => return Err(Error::HandleTaken),
        Err(sqlx::Error::Database(e)) if e.is_unique_violation() => {
            return Err(Error::HandleTaken);
        }
        Err(e) => return Err(e.into()),
    }
    // A follower who already has a row for the new name keeps a single row, the one that points at
    // the account: the other row goes, whatever it pointed at.
    sqlx::query(
        "delete from follows g where g.handle = $3 and g.identity_id is distinct from $1
         and exists (select 1 from follows f where f.follower_id = g.follower_id
                     and f.identity_id = $1 and f.handle = $2)",
    )
    .bind(id)
    .bind(&old)
    .bind(new)
    .execute(&mut *tx)
    .await?;
    // A row already bound to the account under the new name stays; the old-name one is the extra.
    sqlx::query(
        "delete from follows f where f.identity_id = $1 and f.handle = $2
         and exists (select 1 from follows g where g.follower_id = f.follower_id
                     and g.handle = $3 and g.identity_id = $1)",
    )
    .bind(id)
    .bind(&old)
    .bind(new)
    .execute(&mut *tx)
    .await?;
    sqlx::query("update follows set handle = $3 where identity_id = $1 and handle = $2")
        .bind(id)
        .bind(&old)
        .bind(new)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Hand out a passkey challenge for five minutes: for registering, with the account; for signing
/// in, without one.
pub async fn new_challenge(
    pool: &PgPool,
    challenge: &[u8],
    owner: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from passkey_challenges where expires_at < now()")
        .execute(pool)
        .await?;
    sqlx::query(
        "insert into passkey_challenges (challenge, identity_id, expires_at)
         values ($1, $2, now() + interval '5 minutes')",
    )
    .bind(challenge)
    .bind(owner)
    .execute(pool)
    .await?;
    Ok(())
}

/// Use a challenge once. True when QED handed it out for `owner` (or for signing in) and it is
/// still valid.
pub async fn take_challenge(
    pool: &PgPool,
    challenge: &[u8],
    owner: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "delete from passkey_challenges
         where challenge = $1 and identity_id is not distinct from $2 and expires_at > now()",
    )
    .bind(challenge)
    .bind(owner)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// A stored passkey.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Passkey {
    pub credential_id: Vec<u8>,
    pub identity_id: Uuid,
    pub alg: i32,
    pub public_key: Vec<u8>,
    pub sign_count: i64,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn add_passkey(
    pool: &PgPool,
    owner: Uuid,
    credential_id: &[u8],
    alg: i64,
    public_key: &[u8],
    count: u32,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "insert into passkeys (credential_id, identity_id, alg, public_key, sign_count)
         select $1, $2, $3, $4, $5 where (select count(*) from passkeys where identity_id = $2) < 20
         on conflict do nothing",
    )
    .bind(credential_id)
    .bind(owner)
    .bind(alg as i32)
    .bind(public_key)
    .bind(i64::from(count))
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

pub async fn passkey(pool: &PgPool, credential_id: &[u8]) -> Result<Option<Passkey>, sqlx::Error> {
    sqlx::query_as("select * from passkeys where credential_id = $1")
        .bind(credential_id)
        .fetch_optional(pool)
        .await
}

pub async fn passkeys(pool: &PgPool, owner: Uuid) -> Result<Vec<Passkey>, sqlx::Error> {
    sqlx::query_as("select * from passkeys where identity_id = $1 order by created_at")
        .bind(owner)
        .fetch_all(pool)
        .await
}

/// Record a sign-in with a passkey: its counter moves only forwards.
pub async fn passkey_used(
    pool: &PgPool,
    credential_id: &[u8],
    count: u32,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "update passkeys set sign_count = $2, last_used_at = now()
         where credential_id = $1 and (sign_count < $2 or ($2 = 0 and sign_count = 0))",
    )
    .bind(credential_id)
    .bind(i64::from(count))
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// The account's own passkey, removed.
pub async fn remove_passkey(
    pool: &PgPool,
    owner: Uuid,
    credential_id: &[u8],
) -> Result<(), sqlx::Error> {
    sqlx::query("delete from passkeys where identity_id = $1 and credential_id = $2")
        .bind(owner)
        .bind(credential_id)
        .execute(pool)
        .await?;
    Ok(())
}

/// The account an ID belongs to, as a signed-in account.
pub async fn account(pool: &PgPool, id: Uuid) -> Result<Option<Account>, sqlx::Error> {
    sqlx::query_as("select id, substr(handle, 5) as name from identities where id = $1 and handle like 'qed:%'")
        .bind(id)
        .fetch_optional(pool)
        .await
}

#[cfg(test)]
mod handle_tests {
    use super::*;

    async fn account(pool: &PgPool, handle: &str) -> Uuid {
        sqlx::query_scalar(
            "insert into identities (kind, handle, display_name)
             values ('person', $1, 'Someone') returning id",
        )
        .bind(format!("qed:{handle}"))
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_reserved_handle_is_renamed_and_the_followers_stay() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let me = account(&pool, "billing").await;
        let fan = account(&pool, "fan").await;
        let other = account(&pool, "other").await;
        // Two followers of the account; one already follows the name the account takes next.
        for who in [fan, other] {
            sqlx::query(
                "insert into follows (follower_id, handle, identity_id) values ($1, 'billing', $2)",
            )
            .bind(who)
            .bind(me)
            .execute(&pool)
            .await
            .unwrap();
        }
        sqlx::query("insert into follows (follower_id, handle) values ($1, 'ada')")
            .bind(other)
            .execute(&pool)
            .await
            .unwrap();
        // `other` followed "ada" as an unclaimed login before; the row has no identity.
        // A follow of the same name that did not mean the account.
        let third = account(&pool, "third").await;
        sqlx::query("insert into follows (follower_id, handle) values ($1, 'billing')")
            .bind(third)
            .execute(&pool)
            .await
            .unwrap();

        for (bad, e) in [
            ("A", "InvalidHandle"),
            ("settings", "NameReserved"),
            ("fan", "HandleTaken"),
        ] {
            let err = rename_handle(&pool, me, bad, None).await.unwrap_err();
            assert!(format!("{err:?}").starts_with(e), "{bad}: {err:?}");
        }
        rename_handle(&pool, me, "ada", None).await.unwrap();
        let handle: String = sqlx::query_scalar("select handle from identities where id = $1")
            .bind(me)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(handle, "qed:ada");
        // Both followers follow the account's new handle; `other` already did, and keeps one row.
        let mut followers: Vec<Uuid> =
            sqlx::query_scalar("select follower_id from follows where handle = 'ada'")
                .fetch_all(&pool)
                .await
                .unwrap();
        followers.sort();
        let mut both = vec![fan, other];
        both.sort();
        assert_eq!(followers, both);
        // One row each, and it points at the account.
        let rows: Vec<(Uuid, Option<Uuid>)> = sqlx::query_as(
            "select follower_id, identity_id from follows where handle = 'ada' order by 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|(_, i)| *i == Some(me)), "{rows:?}");
        assert_eq!(
            crate::db::follows::followers_of(&pool, Some(me), "ada")
                .await
                .unwrap(),
            2
        );
        // The follow of the old name by someone who did not follow the account is untouched.
        let n: i64 = sqlx::query_scalar("select count(*) from follows where handle = 'billing'")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1);
        // A handle that is not reserved cannot be changed here.
        let again = rename_handle(&pool, me, "ada-two", None).await;
        assert!(matches!(again, Err(Error::NotReserved)), "{again:?}");
    }
}
