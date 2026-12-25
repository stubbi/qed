//! Owner-scoped native drafts and explicit releases of sealed evidence.

use std::collections::HashSet;

use chrono::{DateTime, Utc};
use qed_source::Revision;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::attestation::{Attestation, Subject};
use crate::db::account_limits::{self, Limit};
use crate::db::input_cache;
use crate::db::jobs::{interactive_active, share_priority};
use crate::witness::{DeclarationHashes, declarations_sha256};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("name must contain 2 to 39 lowercase letters, numbers or single hyphens")]
    InvalidName,
    #[error("QED has no environment for the pinned Lean release")]
    UnsupportedToolchain(String),
    #[error("QED could not find that draft for this account")]
    DraftMissing,
    #[error("this account has used its {limit} new drafts an hour")]
    DraftLimit { limit: u32, reset: u64 },
    #[error("only the latest passing verification of this revision can be published")]
    VerificationChanged,
    #[error("this revision was already published with a different verification")]
    AlreadyPublished,
    #[error("this verification has no theorem QED can list")]
    NoListableTheorems,
    #[error("the stored native verification does not match the revision")]
    InvalidEvidence,
    #[error("this draft's verdict was reused from an identical earlier verification")]
    Reused,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

#[derive(Debug, sqlx::FromRow)]
pub struct Account {
    pub id: Uuid,
    pub name: String,
}

/// Whether `name` has the form of a handle: 2 to 39 lowercase letters, numbers or single hyphens.
pub fn is_name(name: &str) -> bool {
    (2..=39).contains(&name.len())
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub async fn issue_token(
    pool: &PgPool,
    account: &str,
    token_sha256: &str,
) -> Result<(Uuid, DateTime<Utc>), Error> {
    if !is_name(account) {
        return Err(Error::InvalidName);
    }
    let mut tx = pool.begin().await?;
    let handle = format!("qed:{account}");
    let owner: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2)
         on conflict (handle) do update set handle = excluded.handle returning id",
    )
    .bind(handle)
    .bind(account)
    .fetch_one(&mut *tx)
    .await?;
    let issued = sqlx::query_as(
        "insert into native_tokens (owner_id, token_sha256, expires_at)
         values ($1, $2, now() + interval '30 days') returning id, expires_at",
    )
    .bind(owner)
    .bind(token_sha256)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(issued)
}

pub async fn revoke_token(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let result = sqlx::query(
        "update native_tokens set revoked_at = now() where id = $1 and revoked_at is null",
    )
    .bind(id)
    .execute(pool)
    .await?;
    Ok(result.rows_affected() == 1)
}

pub async fn authenticate(pool: &PgPool, token: &str) -> Result<Option<Account>, Error> {
    let Some(secret) = token.strip_prefix("qed_") else {
        return Ok(None);
    };
    if secret.len() != 64 || !secret.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return Ok(None);
    }
    sqlx::query_as(
        "select i.id, substr(i.handle, 5) as name
         from native_tokens t join identities i on i.id = t.owner_id
         where not t.browser_only and t.token_sha256 = $1 and t.revoked_at is null and t.expires_at > now()
           and i.handle like 'qed:%'",
    )
    .bind(crate::sha256_hex(token.as_bytes()))
    .fetch_optional(pool)
    .await
    .map_err(Error::from)
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Draft {
    pub id: Uuid,
    pub project: String,
    pub revision: String,
    pub state: String,
    pub reason: Option<String>,
    pub run_id: Option<Uuid>,
    pub verification_id: Option<Uuid>,
    pub release_id: Option<Uuid>,
    /// Set when an identical earlier verification answered the draft and it has no run of its own
    /// (docs/verification.md, "Identical inputs"): that verification, its attestation and its date.
    #[sqlx(skip)]
    pub reused_from: Option<input_cache::ReusedVerification>,
}

/// Whether a new draft may be answered from an identical earlier verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reuse {
    /// When the owner, or the public, has a verdict of the same exact inputs under the current
    /// verifier (`input_cache::lookup_source`).
    Allowed,
    /// Never: a request for a fresh run, or a course draft, which `learn::submit` shares itself.
    /// A draft answered from the cache earlier gets a run of its own.
    Never,
}

/// The Lean releases registered by QED's verifier.
pub async fn supported_toolchains(pool: &PgPool) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar("select distinct toolchain from environments order by toolchain")
        .fetch_all(pool)
        .await
}

/// How many of an owner's drafts may wait or run at `jobs::INTERACTIVE_PRIORITY` at once. Past
/// it their drafts are queued at `jobs::OVERFLOW_PRIORITY`, behind every other sender's share.
pub const OWNER_SHARE: i64 = 3;

/// How many interactive verify jobs of the owner `$1`'s drafts are queued or running.
pub const OWNER_ACTIVE: &str = concat!(
    "select count(*) from ",
    interactive_active!(),
    " j join candidates c on c.id = case when pg_input_is_valid(j.payload->>'candidate', 'uuid')
                                       then (j.payload->>'candidate')::uuid end
    where c.owner_id = $1"
);

/// Queue a draft of `revision` for `owner`, and say whether it is new. Someone waits for it at the
/// screen, so its verify job is interactive: at `jobs::INTERACTIVE_PRIORITY` within the owner's
/// share ([`OWNER_SHARE`]), past it at `jobs::OVERFLOW_PRIORITY`. With [`Reuse::Allowed`] a new
/// draft is answered at once from an identical earlier verification when there is one
/// (docs/verification.md, "Identical inputs"); with [`Reuse::Never`] it runs, and so does an
/// existing draft that was answered that way.
pub async fn enqueue_with(
    pool: &PgPool,
    owner: &Account,
    project: &str,
    revision: &Revision,
    reuse: Reuse,
) -> Result<(Uuid, bool), Error> {
    draft_at(
        pool,
        owner,
        project,
        revision,
        None,
        &json!({}),
        (reuse, "native"),
    )
    .await
}

/// [`enqueue_with`] at the interactive `priority` the caller chose, with `extra` in the payload of
/// the draft's verify jobs. A course check chooses by its learner's share, not the course's, which
/// owns every course draft, and asks for what the course's rules follow (`learn::submit`). Never
/// answered from the cache: `learn::submit` shares course drafts itself.
///
/// A draft sent again before its verdict waits for whichever verify job of it is queued, its own
/// or one a sweep queued after a fault (`retry_faults`): each is raised to `priority`. A draft
/// with its verdict, pass or fail, waits for nothing, so a sweep that verifies it again stays
/// batch work. Every queued verify job of the draft gets `extra` either way.
pub async fn enqueue_at(
    pool: &PgPool,
    owner: &Account,
    project: &str,
    revision: &Revision,
    priority: i32,
    extra: &Value,
    via: &str,
) -> Result<(Uuid, bool), Error> {
    draft_at(
        pool,
        owner,
        project,
        revision,
        Some(priority),
        extra,
        (Reuse::Never, via),
    )
    .await
}

/// The owner's share priority ([`OWNER_SHARE`]).
async fn owner_priority(tx: &mut PgConnection, owner: Uuid) -> Result<i32, sqlx::Error> {
    let active: i64 = sqlx::query_scalar(OWNER_ACTIVE)
        .bind(owner)
        .fetch_one(tx)
        .await?;
    Ok(share_priority(active, OWNER_SHARE))
}

/// A draft at `priority`, or at the owner's share priority when `None`, which is read only when a
/// job is queued.
async fn draft_at(
    pool: &PgPool,
    owner: &Account,
    project: &str,
    revision: &Revision,
    priority: Option<i32>,
    extra: &Value,
    (reuse, via): (Reuse, &str),
) -> Result<(Uuid, bool), Error> {
    if !is_name(project) {
        return Err(Error::InvalidName);
    }

    let mut tx = pool.begin().await?;
    sqlx::query(
        "insert into sources (id, name, kind) values ('native', 'QED projects', 'submissions')
         on conflict (id) do nothing",
    )
    .execute(&mut *tx)
    .await?;
    let slug = format!("~{}.{project}", owner.name);
    let project_id: Uuid = sqlx::query_scalar(
        "insert into projects (slug, source_id, name, owner_id, visibility)
         values ($1, 'native', $2, $3, 'private')
         on conflict (slug) do update set slug = excluded.slug
         where projects.source_id = 'native' and projects.owner_id = excluded.owner_id
         returning id",
    )
    .bind(slug)
    .bind(project)
    .bind(owner.id)
    .fetch_one(&mut *tx)
    .await?;

    let key = format!("{project_id}/{}", revision.id());
    if let Some((id, verdict)) = sqlx::query_as::<_, (Uuid, bool)>(
        "select c.id, exists (select 1 from verifications v
                              where v.candidate_id = c.id
                                and v.candidate_input_generation = c.input_generation
                                and v.runner = 'qed' and v.result in ('pass', 'fail'))
         from candidates c
         where c.source_id = 'native' and c.external_id = $1 and c.owner_id = $2",
    )
    .bind(&key)
    .bind(owner.id)
    .fetch_optional(&mut *tx)
    .await?
    {
        let priority = match priority {
            Some(p) => p,
            None => owner_priority(&mut tx, owner.id).await?,
        };
        // Acquire the cache lock before the candidate, in supersession order.
        if let Some(previous) = input_cache::reused_from(&mut tx, id).await? {
            let current = match reuse {
                Reuse::Allowed => input_cache::lookup_source(&mut tx, owner.id, revision).await?,
                Reuse::Never => None,
            };
            if current.is_none_or(|hit| hit.verification_id != previous.verification_id) {
                sqlx::query("select 1 from candidates where id = $1 for update")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
                // A concurrent recheck may already have run to completion.
                if input_cache::reused_from(&mut tx, id).await?.is_some() {
                    queue(&mut tx, id, priority, extra).await?;
                }
            }
        }
        sqlx::query(
            "update jobs set priority = case when $4 then least(priority, $2) else priority end,
                             payload = payload || $3, updated_at = now()
             where kind = 'verify' and state = 'queued' and payload->>'candidate' = $1
               and (($4 and priority > $2) or not payload @> $3)",
        )
        .bind(id.to_string())
        .bind(priority)
        .bind(extra)
        .bind(!verdict)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        return Ok((id, false));
    }

    let supported: bool =
        sqlx::query_scalar("select exists (select 1 from environments where toolchain = $1)")
            .bind(revision.toolchain())
            .fetch_one(&mut *tx)
            .await?;
    if !supported {
        // Nothing of this attempt stays: roll the project and its name back, and keep only the
        // ask, so the toolchains page can show what people want served (ADR 0052).
        tx.rollback().await?;
        // A lost ask must not turn the refusal into a server error.
        if let Err(e) =
            crate::db::toolchains::record_demand(pool, revision.toolchain(), Some(owner.id), via)
                .await
        {
            tracing::warn!(error = %e, toolchain = %revision.toolchain().trim(), "recording toolchain demand failed");
        }
        return Err(Error::UnsupportedToolchain(
            revision.toolchain().trim().to_string(),
        ));
    }

    // Two replicas can each have room in their own upload window. Serialize new drafts of the
    // same account across projects, then count in a separate statement so it sees the preceding
    // commit. A resend above creates no draft. Course checks share a course account and have
    // their own limits per learner.
    if via != "learn" {
        sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("qed:native-drafts:{}", owner.id))
            .execute(&mut *tx)
            .await?;
        let limits = account_limits::effective_with(&mut *tx, owner.id).await?;
        let limit = limits.per_window(Limit::DraftsPerHour);
        let (made, reset) = account_limits::drafts_window(&mut *tx, owner.id).await?;
        if made >= i64::from(limit) {
            return Err(Error::DraftLimit { limit, reset });
        }
    }

    // One indexed read of the owner's and the public scope (ADR 0055 decision 7). A draft's
    // result is private to its owner; a release of it needs a run of its own (`publish`).
    let hit = match reuse {
        Reuse::Allowed => input_cache::lookup_source(&mut tx, owner.id, revision).await?,
        Reuse::Never => None,
    };
    let id: Uuid = sqlx::query_scalar(
        "insert into candidates
             (source_id, external_id, kind, project_id, owner_id, payload, state, reason, visibility,
              cost_class)
         values ('native', $1, 'build', $2, $3, $4, $5, $6, 'private', 'S') returning id",
    )
    .bind(key)
    .bind(project_id)
    .bind(owner.id)
    .bind(json!({"spec":{"kind":"source","revision":revision}}))
    .bind(hit.as_ref().map_or("queued", input_cache::Hit::state))
    .bind(hit.as_ref().and_then(|hit| hit.reason.as_deref()))
    .fetch_one(&mut *tx)
    .await?;
    match &hit {
        Some(hit) => input_cache::answer(&mut tx, id, hit).await?,
        None => {
            let priority = match priority {
                Some(p) => p,
                None => owner_priority(&mut tx, owner.id).await?,
            };
            queue(&mut tx, id, priority, extra).await?;
        }
    }
    tx.commit().await?;
    Ok((id, true))
}

/// Give `owner`'s draft `id`, answered from an identical earlier verification, a run of its own,
/// as a fresh upload of the same revision does: the browser's "Run it again". Says whether it was
/// queued; a draft that has a run or a queued one already is left as it is.
pub async fn run_again(pool: &PgPool, owner: &Account, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    let found: Option<Uuid> = sqlx::query_scalar(
        "select c.id from candidates c join projects p on p.id = c.project_id
         where c.id = $1 and c.owner_id = $2 and p.owner_id = $2 and c.source_id = 'native'
         for update of c",
    )
    .bind(id)
    .bind(owner.id)
    .fetch_optional(&mut *tx)
    .await?;
    if found.is_none() {
        return Err(Error::DraftMissing);
    }
    if input_cache::reused_from(&mut tx, id).await?.is_none() {
        return Ok(false);
    }
    let priority = owner_priority(&mut tx, owner.id).await?;
    queue(&mut tx, id, priority, &json!({})).await?;
    tx.commit().await?;
    Ok(true)
}

/// Queue the verify job of draft `id`, the first or, for a draft answered from the cache, its
/// own run. The caller holds the draft's row: it made the draft, or locked it first, as
/// `input_cache::supersede` does before it queues the run of a draft whose answer it removed. So
/// two that queue the same draft at once wait for each other one way only, never both ways.
async fn queue(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    priority: i32,
    extra: &Value,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into jobs (kind, payload, idempotency_key, cost_class, priority)
         values ('verify', $1 || $4, $2, 'S', $3)
         on conflict (idempotency_key) where idempotency_key is not null do nothing",
    )
    .bind(json!({"candidate":id,"via":"native"}))
    .bind(format!("verify:{id}:native"))
    .bind(priority)
    .bind(extra)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "update candidates set state = 'queued', reason = null, updated_at = now()
         where id = $1 and state <> 'queued'",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub async fn draft(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Draft, Error> {
    // Read state and provenance from the same snapshot during a concurrent rerun.
    let mut connection = pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *connection)
        .await?;
    // A draft answered from the cache has no run until a fresh request queues one; its
    // verification is the one that answered it.
    let mut draft: Draft = sqlx::query_as(
        "select c.id, p.name as project, c.payload #>> '{spec,revision,revision}' as revision,
                c.state, c.reason, r.id as run_id, r.verification_id, l.id as release_id
         from candidates c join projects p on p.id = c.project_id
         left join lateral (
             select id, verification_id from runs
              where candidate_id = c.id and visibility = 'private'
              order by started_at desc, id desc limit 1
         ) r on true
         left join native_releases l on l.candidate_id = c.id
         where c.source_id = 'native' and c.visibility = 'private'
           and c.id = $1 and c.owner_id = $2 and p.owner_id = $2",
    )
    .bind(id)
    .bind(owner)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(Error::DraftMissing)?;
    if draft.run_id.is_none() {
        draft.reused_from = input_cache::reused_from(&mut connection, id).await?;
        if let Some(reused) = &draft.reused_from {
            draft.verification_id = Some(reused.verification_id);
        }
    }
    connection.commit().await?;
    Ok(draft)
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct DraftRun {
    pub id: Uuid,
    pub state: String,
    pub result: Option<String>,
    pub verification_id: Option<Uuid>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

pub async fn run(
    pool: &PgPool,
    owner: Uuid,
    draft_id: Uuid,
    run_id: Uuid,
) -> Result<DraftRun, Error> {
    sqlx::query_as(
        "select r.id, r.state, r.result, r.verification_id, r.started_at, r.finished_at
         from runs r join candidates c on c.id = r.candidate_id
         join projects p on p.id = c.project_id
         where c.source_id = 'native' and c.visibility = 'private' and r.visibility = 'private'
           and c.id = $1 and c.owner_id = $2 and p.owner_id = $2 and r.id = $3",
    )
    .bind(draft_id)
    .bind(owner)
    .bind(run_id)
    .fetch_optional(pool)
    .await?
    .ok_or(Error::DraftMissing)
}

pub async fn publish(
    pool: &PgPool,
    owner: Uuid,
    draft_id: Uuid,
    expected: Uuid,
) -> Result<Uuid, Error> {
    let mut tx = pool.begin().await?;
    let (state, source, account, project): (String, Value, String, String) = sqlx::query_as(
        "select c.state, c.payload #> '{spec,revision}', substr(i.handle, 5), p.name
         from candidates c join projects p on p.id = c.project_id
         join identities i on i.id = c.owner_id
         where c.source_id = 'native' and c.visibility = 'private'
           and c.id = $1 and c.owner_id = $2 and p.owner_id = $2 for update of c",
    )
    .bind(draft_id)
    .bind(owner)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::DraftMissing)?;
    if let Some((release_id, verification_id)) = existing_release(&mut tx, draft_id).await? {
        return if verification_id == expected {
            Ok(release_id)
        } else {
            Err(Error::AlreadyPublished)
        };
    }
    // A reused verdict is the earlier draft's evidence, not a run of this one. Publishing needs a
    // run of its own, which a fresh request queues.
    if input_cache::reused_from(&mut tx, draft_id).await?.is_some() {
        return Err(Error::Reused);
    }
    if state != "verified" {
        return Err(Error::VerificationChanged);
    }
    let (verification_id, result, attestation): (Uuid, String, Value) = sqlx::query_as(
        "select id, result, attestation from verifications
         where candidate_id = $1 and visibility = 'private' and runner = 'qed'
         order by finished_at desc, id desc limit 1",
    )
    .bind(draft_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::VerificationChanged)?;
    if verification_id != expected || result != "pass" {
        return Err(Error::VerificationChanged);
    }
    let attestation = release_attestation(source.clone(), attestation)?;
    let results = released_theorems(&mut tx, verification_id, &attestation).await?;
    if results.is_empty() {
        return Err(Error::NoListableTheorems);
    }

    let id = sqlx::query_scalar(
        "insert into native_releases (candidate_id, verification_id, account, project, revision, results)
         values ($1, $2, $3, $4, $5, $6) returning id",
    )
    .bind(draft_id)
    .bind(verification_id)
    .bind(account)
    .bind(project)
    .bind(source)
    .bind(json!(results))
    .fetch_one(&mut *tx)
    .await?;
    // Public now: anyone who sends the same revision may be answered from it.
    input_cache::make_public(&mut tx, verification_id).await?;
    tx.commit().await?;
    Ok(id)
}

fn release_attestation(revision: Value, attestation: Value) -> Result<Attestation, Error> {
    let attestation: Attestation =
        serde_json::from_value(attestation).map_err(|_| Error::InvalidEvidence)?;
    let revision: Revision =
        serde_json::from_value(revision).map_err(|_| Error::InvalidEvidence)?;
    if !attestation.check_seal()
        || !matches!(&attestation.subject, Subject::Source(bound)
            if bound.revision_sha256 == revision.id()
                && bound.toolchain == revision.toolchain()
                && bound.input.sha256 == crate::sha256_hex(revision.lean().as_bytes()))
        || attestation.claim.result != crate::run::RunResult::Pass
    {
        return Err(Error::InvalidEvidence);
    }
    Ok(attestation)
}

/// The canonical sealed attestation of a committed public native release.
pub struct PublicReleaseEvidence {
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub bytes: Vec<u8>,
}

/// Resume the oldest-first archive cycle after the previous selected batch, wrapping once.
/// Advance before external work so a failed release or stopped process cannot block later ones.
pub async fn pending_archive_releases(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<(Uuid, DateTime<Utc>)>, Error> {
    let mut tx = pool.begin().await?;
    let (published_at, release_id): (Option<DateTime<Utc>>, Option<Uuid>) = sqlx::query_as(
        "select published_at, release_id from native_evidence_archive_cursor
         where singleton = true for update",
    )
    .fetch_one(&mut *tx)
    .await?;
    let mut selected: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "select e.release_id, e.published_at from native_public_release_evidence e
         where (e.published_at, e.release_id) >
               (coalesce($1, '-infinity'::timestamptz), coalesce($2, '00000000-0000-0000-0000-000000000000'::uuid))
         and not exists (
             select 1 from native_evidence_archive_receipts r where r.release_id = e.release_id
         )
         order by e.published_at, e.release_id limit $3",
    )
    .bind(published_at)
    .bind(release_id)
    .bind(limit)
    .fetch_all(&mut *tx)
    .await?;
    let remaining = limit - selected.len() as i64;
    if published_at.is_some() && remaining > 0 {
        let wrapped: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
            "select e.release_id, e.published_at from native_public_release_evidence e
             where (e.published_at, e.release_id) <= ($1, $2)
             and not exists (
                 select 1 from native_evidence_archive_receipts r where r.release_id = e.release_id
             )
             order by e.published_at, e.release_id limit $3",
        )
        .bind(published_at)
        .bind(release_id)
        .bind(remaining)
        .fetch_all(&mut *tx)
        .await?;
        selected.extend(wrapped);
    }
    if let Some((id, date)) = selected.last() {
        sqlx::query(
            "update native_evidence_archive_cursor set published_at = $1, release_id = $2
             where singleton = true",
        )
        .bind(date)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(selected)
}

pub async fn public_release_evidence(
    conn: &mut PgConnection,
    release_id: Uuid,
) -> Result<Option<PublicReleaseEvidence>, Error> {
    let row: Option<(Uuid, Value, Value, String)> = sqlx::query_as(
        "select verification_id, revision, attestation, attestation_sha256
         from native_public_release_evidence where release_id = $1",
    )
    .bind(release_id)
    .fetch_optional(conn)
    .await?;
    let Some((verification_id, revision, raw, attestation_sha256)) = row else {
        return Ok(None);
    };
    let attestation = release_attestation(revision, raw)?;
    if attestation.attestation_sha256 != attestation_sha256 {
        return Err(Error::InvalidEvidence);
    }
    Ok(Some(PublicReleaseEvidence {
        verification_id,
        attestation_sha256,
        bytes: attestation
            .canonical_bytes()
            .map_err(|_| Error::InvalidEvidence)?,
    }))
}

pub async fn preview(
    pool: &PgPool,
    owner: Uuid,
    draft_id: Uuid,
    verification_id: Uuid,
) -> Result<Vec<ReleasedTheorem>, Error> {
    let mut connection = pool.acquire().await?;
    let attestation: Value = sqlx::query_scalar(
        "select v.attestation from candidates c join projects p on p.id = c.project_id
         join verifications v on v.id = $3 and v.candidate_id = c.id
         where c.id = $1 and c.owner_id = $2 and p.owner_id = $2
           and c.source_id = 'native' and c.visibility = 'private'
           and v.visibility = 'private' and v.result = 'pass' and v.runner = 'qed'",
    )
    .bind(draft_id)
    .bind(owner)
    .bind(verification_id)
    .fetch_optional(&mut *connection)
    .await?
    .ok_or(Error::DraftMissing)?;
    let attestation: Attestation =
        serde_json::from_value(attestation).map_err(|_| Error::InvalidEvidence)?;
    if !attestation.check_seal() {
        return Err(Error::InvalidEvidence);
    }
    released_theorems(&mut connection, verification_id, &attestation).await
}

async fn released_theorems(
    connection: &mut PgConnection,
    verification_id: Uuid,
    attestation: &Attestation,
) -> Result<Vec<ReleasedTheorem>, Error> {
    let declarations: Vec<DeclarationRow> = sqlx::query_as(
        "select name, kind, type_sha256, coalesce(statement_sha256, '') as statement_sha256,
                type_text, axioms, coalesce(uses, '{}') as uses
         from declarations where verification_id = $1 order by name",
    )
    .bind(verification_id)
    .fetch_all(connection)
    .await?;
    let hashes: Vec<_> = declarations.iter().map(DeclarationRow::hashes).collect();
    let sealed = &attestation.evidence.declarations;
    let digest = declarations_sha256(&hashes).map_err(|_| Error::InvalidEvidence)?;
    if sealed.count != hashes.len() as u64 || sealed.sha256 != digest {
        return Err(Error::InvalidEvidence);
    }
    let kernels = crate::listing::counted_kernels(attestation);
    let mut results: Vec<ReleasedTheorem> = declarations
        .into_iter()
        .filter(|declaration| declaration.kind == "theorem")
        .filter_map(|declaration| {
            let judgement = crate::listing::judge(&declaration.axioms, &kernels);
            judgement.listed().then_some(ReleasedTheorem {
                name: declaration.name,
                statement: declaration.type_text,
                axioms: declaration.axioms,
                status: judgement.status.into(),
                uses: declaration.uses,
            })
        })
        .collect();
    let listed: HashSet<String> = results.iter().map(|theorem| theorem.name.clone()).collect();
    for theorem in &mut results {
        theorem
            .uses
            .retain(|name| name != &theorem.name && listed.contains(name));
        theorem.uses.sort();
        theorem.uses.dedup();
    }
    Ok(results)
}

#[derive(sqlx::FromRow)]
struct DeclarationRow {
    name: String,
    kind: String,
    type_sha256: String,
    statement_sha256: String,
    type_text: String,
    axioms: Vec<String>,
    uses: Vec<String>,
}

impl DeclarationRow {
    fn hashes(&self) -> DeclarationHashes {
        DeclarationHashes {
            name: self.name.clone(),
            kind: self.kind.clone(),
            type_sha256: self.type_sha256.clone(),
            statement_sha256: self.statement_sha256.clone(),
            axioms: self.axioms.clone(),
        }
    }
}

async fn existing_release(
    tx: &mut Transaction<'_, Postgres>,
    draft: Uuid,
) -> Result<Option<(Uuid, Uuid)>, sqlx::Error> {
    sqlx::query_as("select id, verification_id from native_releases where candidate_id = $1")
        .bind(draft)
        .fetch_optional(&mut **tx)
        .await
}

#[derive(Debug, serde::Deserialize, serde::Serialize, schemars::JsonSchema)]
pub struct ReleasedTheorem {
    pub name: String,
    pub statement: String,
    pub axioms: Vec<String>,
    pub status: String,
    #[serde(default)]
    pub uses: Vec<String>,
}

#[derive(Debug, serde::Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Release {
    pub id: Uuid,
    pub project: String,
    pub account: String,
    pub published_at: DateTime<Utc>,
    pub revision: Value,
    pub attestation: Value,
    pub withdrawn: bool,
    #[sqlx(json)]
    pub results: Vec<ReleasedTheorem>,
}

pub async fn release(pool: &PgPool, id: Uuid) -> Result<Option<Release>, Error> {
    sqlx::query_as(
        "select id, project, account, published_at, revision, attestation, results, withdrawn
         from native_public_releases where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(Error::from)
}

/// The address of the project a public release belongs to (`crate::address`).
pub async fn release_address(pool: &PgPool, id: Uuid) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select p.address from native_public_releases l
         join native_releases r on r.id = l.id
         join candidates c on c.id = r.candidate_id
         join projects p on p.id = c.project_id
         where l.id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// The public release the page of the QED project at `address` shows: `release` when it is one
/// of the project's, or else nothing; without `release`, the latest.
pub async fn release_at(
    pool: &PgPool,
    address: &str,
    release: Option<Uuid>,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "select l.id from projects p
         join candidates c on c.project_id = p.id
         join native_releases r on r.candidate_id = c.id
         join native_public_releases l on l.id = r.id
         where p.address = $1 and p.source_id = 'native' and ($2::uuid is null or l.id = $2)
         order by l.published_at desc, l.id desc limit 1",
    )
    .bind(address)
    .bind(release)
    .fetch_optional(pool)
    .await
}

/// A page of the sitemap of QED's own projects: the latest public release of a project, or a
/// theorem in it. `ordinal` is 0 and `name` empty for the release's own page; a theorem's ordinal
/// is its place in the release (`native_proof_search`).
#[derive(Debug, sqlx::FromRow)]
pub struct SitemapPage {
    pub address: String,
    pub release: Uuid,
    pub ordinal: i64,
    pub name: String,
    pub published_at: DateTime<Utc>,
}

/// The latest public release of each QED project whose address is in `[$1, $3]` (`$3` null: no
/// end), the one its page shows (`release_at`), unless QED withdrew it. Older releases stay at
/// their addresses but are not listed, so each theorem has one listed page. A project is read by
/// its address index and its release by the candidates of the project, so a range costs the
/// projects in it.
const LATEST_LISTED: &str = "
    select p.address, l.id, l.published_at
    from projects p
    cross join lateral (
        select r.id, r.published_at
        from candidates c
        join native_releases r on r.candidate_id = c.id
        join verifications v on v.id = r.verification_id and v.candidate_id = r.candidate_id
        where c.project_id = p.id and v.result = 'pass'
        order by r.published_at desc, r.id desc limit 1
    ) l
    join native_public_releases pub on pub.id = l.id
    where p.source_id = 'native' and p.address >= $1 and ($3::text is null or p.address <= $3)
      and not pub.withdrawn";

/// Up to `limit` sitemap pages from `(address, ordinal)` `from` on, up to but not including `to`,
/// in address and ordinal order. Theorems are read from `native_proof_search` by its
/// `(release_id, ordinal)` index, so a shard costs about its own size.
pub async fn sitemap_pages(
    pool: &PgPool,
    from: (&str, i64),
    to: Option<(&str, i64)>,
    limit: i64,
) -> Result<Vec<SitemapPage>, sqlx::Error> {
    sqlx::query_as(&format!(
        "with latest as ({LATEST_LISTED})
         select * from (
             select address, id as release, 0::bigint as ordinal, '' as name, published_at
             from latest
             union all
             select l.address, l.id, s.ordinal, s.name, l.published_at
             from latest l join native_proof_search s on s.release_id = l.id
             -- The ends' ordinals bound the index scan of a project split over shards.
             where s.name <> ''
               and s.ordinal >= case when l.address = $1 then $2 else 0 end
               and ($3::text is null or l.address <> $3 or s.ordinal < $4)
         ) pages
         where (address, ordinal) >= ($1, $2)
           and ($3::text is null or (address, ordinal) < ($3, $4))
         order by address, ordinal limit $5"
    ))
    .bind(from.0)
    .bind(from.1)
    .bind(to.map(|t| t.0))
    .bind(to.map(|t| t.1).unwrap_or(0))
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// The first page of each sitemap shard of at most `size` pages, for the sitemap index: one row
/// per listed project with its release's last ordinal, cut by [`cut_sitemap`].
pub async fn sitemap_bounds(pool: &PgPool, size: i64) -> Result<Vec<(String, i64)>, sqlx::Error> {
    let projects: Vec<(String, i64)> = sqlx::query_as(&format!(
        "with latest as ({LATEST_LISTED})
         select l.address,
                coalesce((select max(s.ordinal) from native_proof_search s
                          where s.release_id = l.id), 0)
         from latest l order by l.address"
    ))
    .bind("")
    .bind(0_i64)
    .bind(None::<&str>)
    .fetch_all(pool)
    .await?;
    Ok(cut_sitemap(&projects, size))
}

/// Cut projects, each with pages at ordinals `0..=last` (gaps allowed), into shards of at most
/// `size` pages: the `(address, ordinal)` each shard starts at, the first at the start.
pub fn cut_sitemap(projects: &[(String, i64)], size: i64) -> Vec<(String, i64)> {
    let size = size.max(1);
    let mut bounds = Vec::new();
    let mut room = 0;
    for (address, last) in projects {
        let mut at = 0;
        while at <= *last {
            if room == 0 {
                bounds.push((address.clone(), at));
                room = size;
            }
            let take = room.min(last - at + 1);
            at += take;
            room -= take;
        }
    }
    if let Some(first) = bounds.first_mut() {
        *first = (String::new(), 0);
    }
    bounds
}

/// Whether release `id` lists a theorem named `name`.
pub async fn release_lists(pool: &PgPool, id: Uuid, name: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from native_proof_search
                        where md5(name) = md5($2) and name = $2 and release_id = $1)",
    )
    .bind(id)
    .bind(name)
    .fetch_one(pool)
    .await
}

pub async fn browser_account(
    pool: &PgPool,
    session_sha256: &str,
) -> Result<Option<Account>, Error> {
    sqlx::query_as(
        "select i.id, substr(i.handle, 5) as name from native_sessions s
         join native_tokens t on t.id = s.token_id
         join identities i on i.id = t.owner_id
         where s.session_sha256 = $1 and s.expires_at > now() and t.expires_at > now()
           and t.revoked_at is null and i.handle like 'qed:%'",
    )
    .bind(session_sha256)
    .fetch_optional(pool)
    .await
    .map_err(Error::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sitemap_is_cut_into_shards_of_at_most_size_pages() {
        let projects = [
            ("a".to_string(), 2),
            ("b".to_string(), 0),
            ("c".to_string(), 4),
        ];
        // 3 + 1 + 5 pages in shards of 4: a0-a2 b0 | c0-c3 | c4.
        assert_eq!(
            cut_sitemap(&projects, 4),
            [(String::new(), 0), ("c".into(), 0), ("c".into(), 4)]
        );
        // A project larger than a shard is split; the first shard opens at the start.
        assert_eq!(
            cut_sitemap(&projects[2..], 2),
            [(String::new(), 0), ("c".into(), 2), ("c".into(), 4)]
        );
        assert!(cut_sitemap(&[], 4).is_empty());
    }
    use crate::attestation::{InputFile, SourceSubject};
    use crate::db::native_graph;
    use crate::db::record::{self, DeclarationRow};
    use crate::run::StepVerdict;

    #[tokio::test]
    async fn a_refused_toolchain_is_counted_and_leaves_no_project() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL is required for native enqueue tests");
            return Ok(());
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('e','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await?;
        let id: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('person','asker','asker') returning id",
        )
        .fetch_one(&pool)
        .await?;
        let owner = Account {
            id,
            name: "asker".into(),
        };
        let unserved = "leanprover/lean4:v4.99.0-rc1";
        let revision = Revision::new(unserved.into(), "theorem t : True := trivial".into(), None)?;
        for _ in 0..2 {
            let refused = enqueue_with(&pool, &owner, "proj", &revision, Reuse::Never).await;
            assert!(matches!(refused, Err(Error::UnsupportedToolchain(t)) if t == unserved));
        }
        let rows: Vec<(String, Option<Uuid>, String)> =
            sqlx::query_as("select toolchain, account_id, via from toolchain_demand")
                .fetch_all(&pool)
                .await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, unserved);
        assert_eq!((rows[0].1, rows[0].2.as_str()), (Some(id), "native"));
        let kept: i64 = sqlx::query_scalar(
            "select (select count(*) from projects) + (select count(*) from candidates)",
        )
        .fetch_one(&pool)
        .await?;
        assert_eq!(kept, 0);
        Ok(())
    }

    #[tokio::test]
    async fn pending_archives_skip_drafts_and_receipts_and_resume_after_unfinished_batches()
    -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL is required for native archive selection tests");
            return Ok(());
        };
        sqlx::query(
            "insert into sources (id, name, kind) values ('native','Native','submissions')
                     on conflict (id) do nothing",
        )
        .execute(&pool)
        .await?;
        let oldest = "2026-12-01T00:00:00Z".parse::<DateTime<Utc>>()?;
        let newer = "2026-12-02T00:00:00Z".parse::<DateTime<Utc>>()?;
        let receipted = "2026-11-30T00:00:00Z".parse::<DateTime<Utc>>()?;
        for (number, published_at) in [
            (3, newer),
            (2, oldest),
            (1, oldest),
            (4, receipted),
            (5, oldest),
        ] {
            let candidate = Uuid::from_u128(200 + number);
            let verification = Uuid::from_u128(100 + number);
            let release = Uuid::from_u128(number);
            sqlx::query(
                "insert into candidates (id, source_id, external_id, kind, visibility)
                         values ($1, 'native', $2, 'build', 'private')",
            )
            .bind(candidate)
            .bind(number.to_string())
            .execute(&pool)
            .await?;
            sqlx::query(
                "insert into verifications (id, candidate_id, verifier_version, started_at,
                            finished_at, result, attestation, attestation_sha256, visibility)
                         values ($1, $2, 'test', now(), now(), 'pass', '{}', $3, 'private')",
            )
            .bind(verification)
            .bind(candidate)
            .bind(format!("{number:064x}"))
            .execute(&pool)
            .await?;
            if number != 5 {
                sqlx::query(
                    "insert into native_releases (id, candidate_id, verification_id,
                                account, project, revision, results, published_at)
                             values ($1, $2, $3, 'alice', 'test', '{}', '[]', $4)",
                )
                .bind(release)
                .bind(candidate)
                .bind(verification)
                .bind(published_at)
                .execute(&pool)
                .await?;
            }
        }
        sqlx::query(
            "insert into native_evidence_archive_receipts (release_id, verification_id,
                            attestation_sha256, stored_sha256, bucket, bucket_key, version_id,
                            retention_mode, retain_until)
                     values ($1, $2, $3, $3, 'test', 'test', 'v1', 'COMPLIANCE',
                             now() + interval '1 day')",
        )
        .bind(Uuid::from_u128(4))
        .bind(Uuid::from_u128(104))
        .bind(format!("{:064x}", 4))
        .execute(&pool)
        .await?;
        assert_eq!(
            pending_archive_releases(&pool, 1).await?,
            vec![(Uuid::from_u128(1), oldest)],
        );
        // No receipt is written: the first archive may have failed, or its process stopped.
        // The next invocation still reaches later releases, even with a batch of one.
        assert_eq!(
            pending_archive_releases(&pool, 1).await?,
            vec![(Uuid::from_u128(2), oldest)],
        );
        assert_eq!(
            pending_archive_releases(&pool, 1).await?,
            vec![(Uuid::from_u128(3), newer)],
        );
        assert_eq!(
            pending_archive_releases(&pool, 2).await?,
            vec![(Uuid::from_u128(1), oldest), (Uuid::from_u128(2), oldest)],
        );
        // Wrap once, without selecting the same release twice in a large batch.
        assert_eq!(
            pending_archive_releases(&pool, 10).await?,
            vec![
                (Uuid::from_u128(3), newer),
                (Uuid::from_u128(1), oldest),
                (Uuid::from_u128(2), oldest)
            ],
        );
        Ok(())
    }

    #[tokio::test]
    async fn a_release_selects_sealed_passing_evidence_and_keeps_the_draft_private()
    -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL is required for native publication tests");
            return Ok(());
        };
        let token = format!("qed_{}", "c".repeat(64));
        issue_token(&pool, "alice", &crate::sha256_hex(token.as_bytes())).await?;
        let alice = authenticate(&pool, &token).await?.expect("active account");
        let mut attestation = crate::attestation::tests::sample();
        let revision = Revision::new(
            attestation.environment.toolchain.clone(),
            "theorem logic.proof : True := trivial\ntheorem logic.dependent : True := logic.proof\n"
                .into(),
            None,
        )?;
        sqlx::query("insert into environments (id, toolchain) values ($1, $2)")
            .bind(&attestation.environment.id)
            .bind(revision.toolchain())
            .execute(&pool)
            .await?;
        let (candidate, _) =
            enqueue_with(&pool, &alice, "research", &revision, Reuse::Never).await?;
        assert!(matches!(
            publish(&pool, alice.id, candidate, Uuid::new_v4()).await,
            Err(Error::VerificationChanged)
        ));
        assert!(matches!(
            publish(&pool, Uuid::new_v4(), candidate, Uuid::new_v4()).await,
            Err(Error::DraftMissing)
        ));
        let project: Uuid = sqlx::query_scalar("select project_id from candidates where id = $1")
            .bind(candidate)
            .fetch_one(&pool)
            .await?;
        attestation.subject = Subject::Source(SourceSubject {
            revision_sha256: revision.id().into(),
            toolchain: revision.toolchain().into(),
            input: InputFile {
                role: "source".into(),
                module: "Proof".into(),
                path: "Proof.lean".into(),
                sha256: crate::sha256_hex(revision.lean().as_bytes()),
                bytes: revision.lean().len() as u64,
            },
            lakefile_sha256: "ab".repeat(32),
            manifest_sha256: "cd".repeat(32),
        });
        attestation.steps[0]
            .outputs
            .insert("family".into(), json!("nanoda"));
        let mut own = attestation.steps[0].clone();
        own.idx = 1;
        own.verdict = StepVerdict::Ok;
        own.name = "kernel:lean".into();
        own.outputs.insert("family".into(), json!("lean"));
        own.outputs.insert("own".into(), json!(true));
        attestation.steps.push(own);
        let theorem = DeclarationRow {
            name: "logic.proof".into(),
            kind: "theorem".into(),
            module: Some("Proof".into()),
            line: Some(1),
            type_text: "True".into(),
            type_sha256: "ab".repeat(32),
            statement_sha256: "ab".repeat(32),
            value_sha256: None,
            axioms: vec![],
            docstring: None,
            uses: vec![],
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
        };
        let dependent = DeclarationRow {
            name: "logic.dependent".into(),
            line: Some(2),
            uses: vec!["logic.proof".into(), "True".into()],
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
            ..theorem.clone()
        };
        let declarations = [theorem, dependent];
        let hashes: Vec<_> = declarations
            .iter()
            .map(|row| DeclarationHashes {
                name: row.name.clone(),
                kind: row.kind.clone(),
                type_sha256: row.type_sha256.clone(),
                statement_sha256: row.statement_sha256.clone(),
                axioms: row.axioms.clone(),
            })
            .collect();
        attestation.evidence.declarations.count = hashes.len() as u64;
        attestation.evidence.declarations.sha256 = declarations_sha256(&hashes)?;
        let attestation = attestation.seal()?;
        let run = Uuid::new_v4();
        super::super::runs::create_run(
            &pool,
            run,
            Some(candidate),
            None,
            "project",
            "qed",
            &attestation.environment.id,
        )
        .await?;
        let mut tx = pool.begin().await?;
        let verification = record::record(
            &mut tx,
            run,
            Some(crate::db::registry::CandidateInput::initial(candidate)),
            Some(project),
            &attestation,
            &declarations,
            &[],
        )
        .await?
        .verification_id;
        tx.commit().await?;

        let status = draft(&pool, alice.id, candidate).await?;
        assert_eq!(status.state, "verified");
        assert_eq!(status.verification_id, Some(verification));
        let mut evidence_reader = pool.acquire().await?;
        assert!(
            public_release_evidence(&mut evidence_reader, candidate)
                .await?
                .is_none()
        );
        assert!(
            public_release_evidence(&mut evidence_reader, verification)
                .await?
                .is_none()
        );
        use crate::read::native_search::search;
        assert!(
            search(&pool, "logic", None, None, 10)
                .await?
                .proofs
                .is_empty()
        );

        // A verified draft is not published, so the sitemap does not list its project.
        let draft_address: String =
            sqlx::query_scalar("select address from projects where id = $1")
                .bind(project)
                .fetch_one(&pool)
                .await?;
        assert!(
            !sitemap_pages(&pool, ("", 0), None, 10_000)
                .await?
                .iter()
                .any(|p| p.address == draft_address)
        );

        let id = publish(&pool, alice.id, candidate, verification).await?;
        assert_eq!(publish(&pool, alice.id, candidate, verification).await?, id);
        // The sitemap lists the release's page and each theorem in it, once.
        let listed = |pages: Vec<SitemapPage>| -> Vec<String> {
            pages
                .into_iter()
                .filter(|p| p.release == id)
                .map(|p| p.name)
                .collect()
        };
        assert_eq!(
            listed(sitemap_pages(&pool, ("", 0), None, 10_000).await?),
            ["", "logic.dependent", "logic.proof"]
        );
        let address = release_address(&pool, id).await?.expect("its project");
        let bounds = sitemap_bounds(&pool, 1).await?;
        assert!(bounds.contains(&(address.clone(), 1)), "{bounds:?}");
        assert!(bounds.contains(&(address.clone(), 2)), "{bounds:?}");
        assert_eq!(
            listed(sitemap_pages(&pool, (&address, 2), Some((&address, 3)), 10).await?),
            ["logic.proof"]
        );
        let exact = search(&pool, "logic.proof", None, None, 10).await?;
        assert_eq!(exact.proofs.len(), 1);
        assert_eq!(exact.proofs[0].release_id, id);
        assert_eq!(exact.proofs[0].name, "logic.proof");
        assert_eq!(exact.proofs[0].statement, "True");
        let first = search(&pool, "logic", None, None, 1).await?;
        let second = search(&pool, "logic", None, first.next, 1).await?;
        assert!(first.next.is_some());
        assert!(second.next.is_none());
        assert_ne!(first.proofs[0].name, second.proofs[0].name);
        assert!(
            search(&pool, "logic", Some("conditional"), None, 10)
                .await?
                .proofs
                .is_empty()
        );
        sqlx::query("update candidates set payload = '{}' where id = $1")
            .bind(candidate)
            .execute(&pool)
            .await?;
        let published = release(&pool, id).await?.expect("public release");
        assert_eq!(published.account, "alice");
        assert_eq!(published.revision["revision"], revision.id());
        assert_eq!(
            published.attestation["attestation_sha256"],
            attestation.attestation_sha256
        );
        assert_eq!(published.results[0].status, "verified");
        let archived = public_release_evidence(&mut evidence_reader, id)
            .await?
            .expect("published release evidence");
        assert_eq!(archived.verification_id, verification);
        assert_eq!(archived.attestation_sha256, attestation.attestation_sha256);
        assert_eq!(archived.bytes, attestation.canonical_bytes()?);
        drop(evidence_reader);

        sqlx::query("update declarations set uses = '{}' where verification_id = $1")
            .bind(verification)
            .execute(&pool)
            .await?;
        let premise = native_graph::get(&pool, id, "logic.proof")
            .await?
            .expect("published theorem");
        assert!(premise.uses.is_empty());
        assert_eq!(premise.used_by.len(), 1);
        assert_eq!(premise.used_by[0].name, "logic.dependent");
        let dependent = native_graph::get(&pool, id, "logic.dependent")
            .await?
            .expect("published theorem");
        assert_eq!(dependent.uses.len(), 1);
        assert_eq!(dependent.uses[0].name, "logic.proof");
        assert!(dependent.used_by.is_empty());
        assert!(
            native_graph::get(&pool, candidate, "logic.proof")
                .await?
                .is_none()
        );
        assert!(native_graph::get(&pool, id, "True").await?.is_none());

        for (result, finished, withdrawn) in [
            (crate::run::RunResult::Fail, "2026-12-02T10:01:01Z", true),
            (crate::run::RunResult::Pass, "2026-12-02T10:01:02Z", false),
        ] {
            let mut recheck = attestation.clone();
            recheck.claim.result = result;
            if withdrawn {
                recheck.steps[1].verdict = StepVerdict::Rejected;
                recheck.steps[1].exit_code = Some(1);
            }
            recheck.run.finished_at = finished.into();
            let recheck = recheck.seal()?;
            let recheck_run = Uuid::new_v4();
            super::super::runs::create_run(
                &pool,
                recheck_run,
                Some(candidate),
                None,
                "project",
                "qed",
                &recheck.environment.id,
            )
            .await?;
            let mut tx = pool.begin().await?;
            record::record(
                &mut tx,
                recheck_run,
                Some(crate::db::registry::CandidateInput::initial(candidate)),
                Some(project),
                &recheck,
                &declarations,
                &[],
            )
            .await?;
            tx.commit().await?;
            let graph = native_graph::get(&pool, id, "logic.dependent")
                .await?
                .expect("original graph");
            assert_eq!(graph.withdrawn, withdrawn);
            assert_eq!(
                sitemap_pages(&pool, ("", 0), None, 10_000)
                    .await?
                    .iter()
                    .any(|p| p.release == id),
                !withdrawn,
                "a withdrawn release leaves the sitemap"
            );
            assert_eq!(
                search(&pool, "logic", None, None, 10)
                    .await?
                    .proofs
                    .is_empty(),
                withdrawn,
            );
            assert_eq!(graph.uses[0].name, "logic.proof");
        }
        assert_eq!(
            sqlx::query_scalar::<_, String>("select visibility from runs where id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await?,
            "private"
        );
        assert!(
            crate::read::verifications::get(&pool, verification)
                .await?
                .is_none()
        );
        Ok(())
    }

    /// An account `name` and, once, an environment for the sample toolchain.
    async fn sender(pool: &PgPool, name: &str) -> anyhow::Result<Account> {
        let env = crate::attestation::tests::sample().environment;
        sqlx::query(
            "insert into environments (id, toolchain) values ($1, $2) on conflict do nothing",
        )
        .bind(&env.id)
        .bind(&env.toolchain)
        .execute(pool)
        .await?;
        let id = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('person', $1, $2)
             returning id",
        )
        .bind(format!("qed:{name}"))
        .bind(name)
        .fetch_one(pool)
        .await?;
        Ok(Account {
            id,
            name: name.into(),
        })
    }

    /// The `n`th draft of a sender: a file of its own.
    fn nth_draft(n: usize) -> anyhow::Result<Revision> {
        Revision::new(
            crate::attestation::tests::sample().environment.toolchain,
            format!("theorem t{n} : True := trivial\n"),
            None,
        )
    }

    async fn priority_of(pool: &PgPool, candidate: Uuid) -> anyhow::Result<i32> {
        Ok(sqlx::query_scalar(
            "select priority from jobs where idempotency_key = 'verify:' || $1 || ':native'",
        )
        .bind(candidate.to_string())
        .fetch_one(pool)
        .await?)
    }

    /// One owner sends five drafts, then another owner one. The first owner's share goes first,
    /// then the second owner's draft, then the first owner's other two: one sender cannot push
    /// another's first draft behind all of theirs.
    #[tokio::test]
    async fn one_owners_drafts_do_not_hold_back_anothers_first() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL is required for native queue tests");
            return Ok(());
        };
        let (agent, person) = (
            sender(&pool, "agent").await?,
            sender(&pool, "person").await?,
        );
        let mut sent = Vec::new();
        for n in 0..5 {
            sent.push(
                enqueue_with(&pool, &agent, "flood", &nth_draft(n)?, Reuse::Never)
                    .await?
                    .0,
            );
        }
        let (first, _) = enqueue_with(&pool, &person, "own", &nth_draft(0)?, Reuse::Never).await?;
        let mut priorities = Vec::new();
        for &c in &sent {
            priorities.push(priority_of(&pool, c).await?);
        }
        let (i, o) = (
            crate::db::jobs::INTERACTIVE_PRIORITY,
            crate::db::jobs::OVERFLOW_PRIORITY,
        );
        assert_eq!(priorities, [i, i, i, o, o]);
        assert_eq!(priority_of(&pool, first).await?, i);

        let mut order = Vec::new();
        while let Some(job) = crate::db::jobs::claim_within(
            &pool,
            "w",
            &["verify".into()],
            &["S".into()],
            60,
            Some(10),
        )
        .await?
        {
            order.push(Uuid::parse_str(job.payload["candidate"].as_str().unwrap())?);
        }
        assert_eq!(
            order,
            [sent[0], sent[1], sent[2], first, sent[3], sent[4]],
            "the second owner's first draft waits for the first owner's share only"
        );
        Ok(())
    }

    /// A draft sent again before its verdict raises the job it waits for, even one a sweep queued
    /// after a fault. A draft that failed has its verdict: an environment sweep that queued it
    /// again, setting it `queued`, stays batch work when its owner pushes the same file.
    #[tokio::test]
    async fn a_resend_raises_only_a_draft_without_its_verdict() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL is required for native queue tests");
            return Ok(());
        };
        let owner = sender(&pool, "client").await?;
        let (failed, _) =
            enqueue_with(&pool, &owner, "drafts", &nth_draft(0)?, Reuse::Never).await?;
        let (faulted, _) =
            enqueue_with(&pool, &owner, "drafts", &nth_draft(1)?, Reuse::Never).await?;
        sqlx::query("update jobs set state = 'done', finished_at = now() where kind = 'verify'")
            .execute(&pool)
            .await?;
        sqlx::query(
            "insert into verifications (candidate_id, verifier_version, started_at, finished_at,
                 result, attestation, attestation_sha256, visibility)
             values ($1, 'test', now(), now(), 'fail', '{}', $2, 'private'),
                    ($3, 'test', now(), now(), 'fault', '{}', $4, 'private')",
        )
        .bind(failed)
        .bind("a".repeat(64))
        .bind(faulted)
        .bind("b".repeat(64))
        .execute(&pool)
        .await?;
        // What `sweep::enqueue_verify` and `sweep::retry_faults` leave: a job under the sweep's
        // key and the draft `queued`.
        for (c, priority) in [(failed, 200), (faulted, 150)] {
            sqlx::query(
                "insert into jobs (kind, payload, priority, idempotency_key, cost_class)
                 values ('verify', $1, $2, $3, 'S')",
            )
            .bind(json!({"candidate": c, "input_generation": 0}))
            .bind(priority)
            .bind(format!("verify:{c}:sweep:0"))
            .execute(&pool)
            .await?;
            sqlx::query("update candidates set state = 'queued' where id = $1")
                .bind(c)
                .execute(&pool)
                .await?;
        }
        enqueue_with(&pool, &owner, "drafts", &nth_draft(0)?, Reuse::Never).await?;
        enqueue_with(&pool, &owner, "drafts", &nth_draft(1)?, Reuse::Never).await?;
        let swept = |c: Uuid| {
            sqlx::query_scalar::<_, i32>("select priority from jobs where idempotency_key = $1")
                .bind(format!("verify:{c}:sweep:0"))
                .fetch_one(&pool)
        };
        assert_eq!(swept(failed).await?, 200, "a draft with its verdict");
        assert_eq!(
            swept(faulted).await?,
            crate::db::jobs::INTERACTIVE_PRIORITY,
            "a draft a fault left without one"
        );
        Ok(())
    }
}
