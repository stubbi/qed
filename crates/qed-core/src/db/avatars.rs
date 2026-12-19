//! Profile pictures, stored as PNG bytes in two sizes (`migrations/0424_native_profiles.sql`).
//! The site decodes and re-encodes every picture before it is stored, so a row holds only what
//! QED wrote: no metadata and no original.

use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

/// A picture after the site re-encoded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalised {
    /// 460 by 460 pixels.
    pub large: Vec<u8>,
    /// 96 by 96 pixels.
    pub small: Vec<u8>,
    /// SHA-256 of `large`, in lower-case hex. Addresses carry it, so a new picture gets a new one.
    pub sha256: String,
}

/// Whose picture it is.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AvatarOwner {
    /// A QED account.
    Identity(Uuid),
    /// An owner nobody claimed, by its GitHub login in lower case. The picture is that of the
    /// GitHub account that has the login now, which is whose work the owner's page lists. It is
    /// stored in the column `github_id`.
    GitHub(String),
}

/// Which of the two sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Size {
    Large,
    Small,
}

/// Where a picture came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The account's owner uploaded it.
    Upload,
    /// QED fetched it from GitHub.
    GitHub,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Source::Upload => "upload",
            Source::GitHub => "github",
        }
    }
}

fn keys(owner: &AvatarOwner) -> (Option<Uuid>, Option<String>) {
    match owner {
        AvatarOwner::Identity(id) => (Some(*id), None),
        AvatarOwner::GitHub(login) => (None, Some(login.to_ascii_lowercase())),
    }
}

/// Store `pic` as `owner`'s picture. A picture from GitHub never replaces an upload, and never
/// returns to an account that removed its picture; an upload ends that removal. The answer says
/// whether anything was stored.
pub async fn put(
    pool: &PgPool,
    owner: &AvatarOwner,
    source: Source,
    pic: &Normalised,
) -> sqlx::Result<bool> {
    let (identity, github) = keys(owner);
    let conflict = if identity.is_some() {
        "identity_id"
    } else {
        "github_id"
    };
    let mut tx = pool.begin().await?;
    let stored = sqlx::query(&format!(
        "insert into avatars (identity_id, github_id, source, large, small, sha256)
         select $1, $2, $3, $4, $5, $6
         where not ($3 = 'github' and exists (
             select 1 from identities where id = $1 and avatar_removed_at is not null))
         on conflict ({conflict}) do update
             set source = excluded.source, large = excluded.large, small = excluded.small,
                 sha256 = excluded.sha256, stored_at = now()
             where avatars.source = 'github' or excluded.source = 'upload'"
    ))
    .bind(identity)
    .bind(github)
    .bind(source.as_str())
    .bind(&pic.large)
    .bind(&pic.small)
    .bind(&pic.sha256)
    .execute(&mut *tx)
    .await?;
    if let (Some(id), Source::Upload, 1) = (identity, source, stored.rows_affected()) {
        sqlx::query("update identities set avatar_removed_at = null where id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(stored.rows_affected() == 1)
}

/// The picture's PNG bytes in `size`, with the SHA-256 that names it.
pub async fn get(
    pool: &PgPool,
    owner: &AvatarOwner,
    size: Size,
) -> sqlx::Result<Option<(Vec<u8>, String)>> {
    let (identity, github) = keys(owner);
    let column = match size {
        Size::Large => "large",
        Size::Small => "small",
    };
    sqlx::query_as(&format!(
        "select {column}, sha256 from avatars
         where identity_id = $1 or github_id = $2"
    ))
    .bind(identity)
    .bind(github)
    .fetch_optional(pool)
    .await
}

/// The page name a picture is addressed under (an account's handle, or an unclaimed owner's
/// login) and its SHA-256, if `owner` has a picture.
pub async fn address(pool: &PgPool, owner: &AvatarOwner) -> sqlx::Result<Option<(String, String)>> {
    match owner {
        AvatarOwner::Identity(id) => {
            sqlx::query_as(
                "select substr(i.handle, 5), a.sha256 from avatars a
                 join identities i on i.id = a.identity_id
                 where a.identity_id = $1 and i.handle like 'qed:%'",
            )
            .bind(id)
            .fetch_optional(pool)
            .await
        }
        AvatarOwner::GitHub(login) => {
            let login = login.to_ascii_lowercase();
            let sha: Option<String> =
                sqlx::query_scalar("select sha256 from avatars where github_id = $1")
                    .bind(&login)
                    .fetch_optional(pool)
                    .await?;
            Ok(sha.map(|s| (login, s)))
        }
    }
}

/// The pictures of the pages `owners::page(name)` for each of `names` (accounts' handles and
/// owners' logins, in lower case), as `(name, sha256)`, in one read. A name that is both an
/// account and a GitHub owner gets the account's picture when the account claimed that owner,
/// else the owner's, as the page at that address shows. Names without a picture are left out.
pub async fn by_names(pool: &PgPool, names: &[String]) -> sqlx::Result<Vec<(String, String)>> {
    let names: Vec<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
    sqlx::query_as(
        "select n.name, coalesce(
                    case when exists (select 1 from owner_claims c
                                      where c.identity_id = i.id and c.login = n.name)
                         then ai.sha256 end,
                    ag.sha256, ai.sha256) as sha256
         from (select distinct name from unnest($1::text[]) u(name)) n
         left join identities i on i.handle = 'qed:' || n.name
         left join avatars ai on ai.identity_id = i.id
         left join avatars ag on ag.github_id = n.name
         where coalesce(ai.sha256, ag.sha256) is not null",
    )
    .bind(names)
    .fetch_all(pool)
    .await
}

/// The picture whose page name is `name` and whose SHA-256 is `sha256`: an account's handle, or
/// the login of an owner nobody claimed. `None` when `sha256` is not the current picture.
pub async fn by_name(
    pool: &PgPool,
    name: &str,
    sha256: &str,
    size: Size,
) -> sqlx::Result<Option<Vec<u8>>> {
    let column = match size {
        Size::Large => "large",
        Size::Small => "small",
    };
    let name = name.to_ascii_lowercase();
    sqlx::query_scalar(&format!(
        "select a.{column} from avatars a
         where a.sha256 = $2
           and (a.identity_id = (select i.id from identities i where i.handle = 'qed:' || $1)
                or a.github_id = $1)
         limit 1"
    ))
    .bind(name)
    .bind(sha256)
    .fetch_optional(pool)
    .await
}

/// When `owner`'s picture was stored, and whether it was uploaded.
pub async fn stored_at(
    pool: &PgPool,
    owner: &AvatarOwner,
) -> sqlx::Result<Option<(DateTime<Utc>, Source)>> {
    let (identity, github) = keys(owner);
    let row: Option<(DateTime<Utc>, String)> = sqlx::query_as(
        "select stored_at, source from avatars where identity_id = $1 or github_id = $2",
    )
    .bind(identity)
    .bind(github)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|(at, s)| {
        (
            at,
            if s == "upload" {
                Source::Upload
            } else {
                Source::GitHub
            },
        )
    }))
}

/// Remove an account's picture. Its page shows initials again, and the picture GitHub holds is
/// not fetched again at the next sign-in.
pub async fn remove(pool: &PgPool, identity: Uuid) -> sqlx::Result<()> {
    let mut tx = pool.begin().await?;
    sqlx::query("delete from avatars where identity_id = $1")
        .bind(identity)
        .execute(&mut *tx)
        .await?;
    sqlx::query("update identities set avatar_removed_at = now() where id = $1")
        .bind(identity)
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

/// Whether the account removed its picture and has not uploaded one since.
pub async fn removed(pool: &PgPool, identity: Uuid) -> sqlx::Result<bool> {
    let at: Option<Option<DateTime<Utc>>> =
        sqlx::query_scalar("select avatar_removed_at from identities where id = $1")
            .bind(identity)
            .fetch_optional(pool)
            .await?;
    Ok(at.flatten().is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pic(tag: u8) -> Normalised {
        Normalised {
            large: vec![tag; 8],
            small: vec![tag; 4],
            sha256: format!("{tag:02x}").repeat(32),
        }
    }

    #[tokio::test]
    async fn a_removed_picture_is_not_fetched_again_until_an_upload() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let id: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name)
             values ('person', 'qed:remover', 'Remover') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let owner = AvatarOwner::Identity(id);
        assert!(put(&pool, &owner, Source::GitHub, &pic(1)).await.unwrap());
        remove(&pool, id).await.unwrap();
        assert!(get(&pool, &owner, Size::Large).await.unwrap().is_none());
        assert!(removed(&pool, id).await.unwrap());
        // A GitHub picture does not come back, even when a fetch started before the removal ends.
        assert!(!put(&pool, &owner, Source::GitHub, &pic(2)).await.unwrap());
        assert!(get(&pool, &owner, Size::Large).await.unwrap().is_none());
        // An upload is the account's choice and ends the removal.
        assert!(put(&pool, &owner, Source::Upload, &pic(3)).await.unwrap());
        assert!(!removed(&pool, id).await.unwrap());
        assert!(put(&pool, &owner, Source::GitHub, &pic(4)).await.is_ok());
    }
}
