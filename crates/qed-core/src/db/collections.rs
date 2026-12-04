//! Collection releases preserve an ordered list of exact public QED revisions.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use super::native::{Account, is_name};

pub const MAX_MEMBERS: usize = 100;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("use 2 to 39 lowercase letters, numbers or single hyphens for the collection name")]
    InvalidSlug,
    #[error("use a version such as v1.0 or first-release, up to 48 characters")]
    InvalidVersion,
    #[error("enter a title between 1 and 160 characters")]
    InvalidTitle,
    #[error("keep release notes to 8000 characters")]
    InvalidNotes,
    #[error(
        "add 1 to {} different release links in the order they should appear",
        MAX_MEMBERS
    )]
    InvalidMembers,
    #[error(
        "one or more release links could not be opened as a currently verified public revision"
    )]
    UnavailableMember,
    #[error("that version already exists with different contents")]
    VersionExists,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(rename = "NativeCollectionManifest")]
pub struct Manifest {
    pub slug: String,
    pub version: String,
    pub title: String,
    #[serde(default)]
    pub notes: String,
    pub releases: Vec<Uuid>,
}

fn valid_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 48
        && version
            .split(['.', '-'])
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric()))
}

impl Manifest {
    fn validate(&self) -> Result<(), Error> {
        if !is_name(&self.slug) {
            return Err(Error::InvalidSlug);
        }
        if !valid_version(&self.version) {
            return Err(Error::InvalidVersion);
        }
        if self.title.trim().is_empty()
            || self.title.chars().count() > 160
            || self.title.chars().any(char::is_control)
        {
            return Err(Error::InvalidTitle);
        }
        if self.notes.chars().count() > 8000 || self.notes.contains('\0') {
            return Err(Error::InvalidNotes);
        }
        let distinct: HashSet<_> = self.releases.iter().collect();
        if !(1..=MAX_MEMBERS).contains(&self.releases.len())
            || distinct.len() != self.releases.len()
        {
            return Err(Error::InvalidMembers);
        }
        Ok(())
    }
}

/// Repeating an identical publication returns its existing id.
pub async fn publish(
    pool: &PgPool,
    owner: &Account,
    manifest: &Manifest,
) -> Result<(Uuid, bool), Error> {
    manifest.validate()?;
    let mut tx = pool.begin().await?;
    let collection: Uuid = sqlx::query_scalar(
        "insert into native_collections (owner_id, account, slug) values ($1, $2, $3)
         on conflict (owner_id, slug) do update set slug = excluded.slug returning id",
    )
    .bind(owner.id)
    .bind(&owner.name)
    .bind(&manifest.slug)
    .fetch_one(&mut *tx)
    .await?;
    let title = manifest.title.trim();
    let notes = manifest.notes.trim();
    let inserted: Option<Uuid> = sqlx::query_scalar(
        "insert into native_collection_releases (collection_id, version, title, notes)
         values ($1, $2, $3, $4) on conflict (collection_id, version) do nothing returning id",
    )
    .bind(collection)
    .bind(&manifest.version)
    .bind(title)
    .bind(notes)
    .fetch_optional(&mut *tx)
    .await?;

    let Some(id) = inserted else {
        let (id, same): (Uuid, bool) = sqlx::query_as(
            "select r.id, r.title = $3 and r.notes = $4 and
                (select array_agg(m.release_id order by m.ordinal) from native_collection_members m
                 where m.collection_release_id = r.id) = $5
             from native_collection_releases r where r.collection_id = $1 and r.version = $2",
        )
        .bind(collection)
        .bind(&manifest.version)
        .bind(title)
        .bind(notes)
        .bind(&manifest.releases)
        .fetch_one(&mut *tx)
        .await?;
        if !same {
            return Err(Error::VersionExists);
        }
        tx.commit().await?;
        return Ok((id, false));
    };

    let inserted = sqlx::query(
        "insert into native_collection_members (collection_release_id, ordinal, release_id)
         select $1, member.ordinal::integer, member.id
         from unnest($2::uuid[]) with ordinality as member(id, ordinal)
         join native_public_releases r on r.id = member.id
         where not r.withdrawn",
    )
    .bind(id)
    .bind(&manifest.releases)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if inserted != manifest.releases.len() as u64 {
        return Err(Error::UnavailableMember);
    }

    tx.commit().await?;
    Ok((id, true))
}

#[derive(Debug, Serialize, JsonSchema, sqlx::FromRow)]
#[schemars(rename = "NativeCollectionRelease")]
pub struct Release {
    pub id: Uuid,
    pub account: String,
    pub slug: String,
    pub version: String,
    pub title: String,
    pub notes: String,
    pub published_at: DateTime<Utc>,
}

#[derive(Debug, Serialize, JsonSchema, sqlx::FromRow)]
#[schemars(rename = "NativeCollectionMember")]
pub struct Member {
    pub id: Uuid,
    pub project: String,
    pub account: String,
    pub toolchain: String,
    pub revision_sha256: String,
    pub verified_at: DateTime<Utc>,
    pub withdrawn: bool,
    pub conditional: bool,
    pub theorems: i32,
}

pub async fn release(
    pool: &PgPool,
    account: &str,
    slug: &str,
    version: &str,
) -> Result<Option<Release>, Error> {
    let row = sqlx::query_as(
        "select r.id, c.account, c.slug, r.version, r.title, r.notes, r.published_at
         from native_collections c join native_collection_releases r on r.collection_id = c.id
         where c.account = $1 and c.slug = $2 and r.version = $3",
    )
    .bind(account)
    .bind(slug)
    .bind(version)
    .fetch_optional(pool)
    .await?;
    Ok(row)
}

pub async fn members(pool: &PgPool, release_id: Uuid) -> Result<Vec<Member>, Error> {
    let rows = sqlx::query_as(
        "select r.id, r.project, r.account, r.revision #>> '{source,toolchain}' as toolchain,
                r.revision->>'revision' as revision_sha256, r.verified_at, r.withdrawn,
                r.results @> '[{\"status\":\"conditional\"}]'::jsonb as conditional,
                jsonb_array_length(r.results) as theorems
         from native_collection_members m
         join native_public_releases r on r.id = m.release_id
         where m.collection_release_id = $1 order by m.ordinal",
    )
    .bind(release_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

#[derive(Debug, sqlx::FromRow)]
pub struct ReleaseLink {
    pub account: String,
    pub slug: String,
    pub version: String,
    pub title: String,
}

pub async fn containing(pool: &PgPool, revision_id: Uuid) -> Result<Vec<ReleaseLink>, sqlx::Error> {
    let rows = sqlx::query_as(
        "select c.account, c.slug, r.version, r.title
         from native_collection_members m
         join native_collection_releases r on r.id = m.collection_release_id
         join native_collections c on c.id = r.collection_id
         where m.release_id = $1 order by r.published_at desc, r.id desc limit 12",
    )
    .bind(revision_id)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}

pub async fn versions(pool: &PgPool, account: &str, slug: &str) -> Result<Vec<ReleaseLink>, Error> {
    let rows = sqlx::query_as(
        "select c.account, c.slug, r.version, r.title
         from native_collections c join native_collection_releases r on r.collection_id = c.id
         where c.account = $1 and c.slug = $2
         order by r.published_at desc, r.id desc limit 24",
    )
    .bind(account)
    .bind(slug)
    .fetch_all(pool)
    .await?;
    Ok(rows)
}
