//! Publication of verified batch items (ADR 0045): a client's request, the state each item shows,
//! the worker's source checks and decisions, withdrawals, and claims of reported identities.
//!
//! The site inserts requests and withdrawals and queues `publish` jobs. The worker checks each
//! source, decides each item with [`crate::publication::decide`], and makes the public candidate
//! whose run `record.rs` lists. No function here writes a verdict.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use qed_source::verification::{PublicationRequest, WithdrawalRequest};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::verification_batches::{Error, locked_owner};
use crate::attestation::Attestation;
use crate::project::{ProjectClaim, RepoId};
use crate::publication::{self as rules, Decision};

/// What an item's publication shows a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Publication {
    #[schemars(extend("enum" = ["checking_source", "source_unavailable", "source_refused", "waiting", "not_listable", "verifying", "published", "not_listed", "failed", "withdrawing", "withdrawn"]))]
    pub state: String,
    /// A code that says why, where the state has one: `file_differs`, `library_replay_required`, ….
    pub reason: Option<String>,
    /// What happened and what to do next.
    pub message: String,
    pub repository: String,
    pub commit: String,
    pub requested_at: DateTime<Utc>,
    /// The SPDX identifier of the licence QED recognised at the repository's root.
    pub licence: Option<String>,
    /// The theorem's page, once QED lists it: `/t/{project}/{name}`.
    pub theorem: Option<String>,
    /// The public run behind the publication, once it finished.
    pub verification_id: Option<Uuid>,
}

#[derive(Debug, Clone, Default, sqlx::FromRow)]
struct Shown {
    key: String,
    repository: String,
    commit: String,
    requested_at: DateTime<Utc>,
    licence: Option<String>,
    row_state: String,
    row_reason: Option<String>,
    row_detail: Option<String>,
    source_state: String,
    source_reason: Option<String>,
    source_detail: Option<String>,
    job_state: Option<String>,
    verification_id: Option<Uuid>,
    result: Option<String>,
    theorem: Option<String>,
    theorem_status: Option<String>,
    theorem_public: Option<bool>,
    withdrawal_requested: Option<DateTime<Utc>>,
    withdrawal_applied: Option<DateTime<Utc>>,
}

fn shown(r: Shown) -> Publication {
    let to =
        |state: &str, reason: Option<String>, message: String| (state.to_string(), reason, message);
    let detail = |d: &Option<String>| d.clone().map(|d| format!("{d}. ")).unwrap_or_default();
    let (state, reason, message) = if r.withdrawal_applied.is_some() {
        to("withdrawn", None, "QED withdrew this item at the source's request. Its verdicts and attestations are unchanged.".into())
    } else if r.withdrawal_requested.is_some() {
        to(
            "withdrawing",
            None,
            "QED is withdrawing this item at the source's request.".into(),
        )
    } else {
        match r.row_state.as_str() {
            "checking_source" if r.source_state == "refused" => to(
                "source_refused",
                r.source_reason.clone(),
                format!(
                    "{}Publish from a repository and commit that hold the item's files.",
                    detail(&r.source_detail)
                ),
            ),
            "checking_source"
                if r.source_state == "queued" && r.job_state.as_deref() == Some("failed") =>
            {
                to(
                    "source_unavailable",
                    None,
                    "QED could not read the repository at that commit. Publish again to retry."
                        .into(),
                )
            }
            "checking_source" => to(
                "checking_source",
                None,
                "QED is comparing the item's files with the repository at that commit.".into(),
            ),
            "source_refused" => to(
                "source_refused",
                r.row_reason.clone(),
                format!(
                    "{}Publish from a repository and commit that hold the item's files.",
                    detail(&r.row_detail)
                ),
            ),
            "waiting" => to(
                "waiting",
                r.row_reason.clone(),
                format!("{}QED continues on its own.", detail(&r.row_detail)),
            ),
            "not_listable" => to(
                "not_listable",
                r.row_reason.clone(),
                format!("{}QED will not list it.", detail(&r.row_detail)),
            ),
            _ => match r.result.as_deref() {
                Some("pass")
                    if r.theorem_public == Some(true)
                        && matches!(
                            r.theorem_status.as_deref(),
                            Some("verified" | "conditional")
                        ) =>
                {
                    to("published", None, "QED lists the theorem.".into())
                }
                Some("pass") => to(
                    "not_listed",
                    r.theorem_status.clone(),
                    "The public run passed and listed nothing under the listing rules.".into(),
                ),
                Some("fail") => to(
                    "failed",
                    None,
                    "The public run of the same files failed. Its verification says why.".into(),
                ),
                Some(_) => to(
                    "verifying",
                    Some("fault".into()),
                    "The public run ended in a fault. QED runs it again.".into(),
                ),
                None => to(
                    "verifying",
                    None,
                    "QED queued a public run of the item's files.".into(),
                ),
            },
        }
    };
    let listed = state == "published";
    Publication {
        state,
        reason,
        message,
        repository: r.repository,
        commit: r.commit,
        requested_at: r.requested_at,
        licence: r.licence,
        theorem: r
            .theorem
            .filter(|_| listed)
            .map(|slug| format!("/t/{slug}")),
        verification_id: r.verification_id.filter(|_| r.row_state == "verifying"),
    }
}

/// The publication of every requested item of a batch, by the item's key.
pub(super) async fn for_batch(
    pool: &PgPool,
    batch: Uuid,
) -> Result<HashMap<String, Publication>, sqlx::Error> {
    let rows: Vec<Shown> = sqlx::query_as(
        "select i.client_key as key, s.repository, s.commit, bp.requested_at, s.licence,
                bp.state as row_state, bp.reason as row_reason, bp.detail as row_detail,
                s.state as source_state, s.reason as source_reason, s.detail as source_detail,
                (select j.state from publication_source_jobs sj join jobs j on j.id = sj.job_id
                 where sj.source_id = s.id order by sj.created_at desc, sj.job_id desc limit 1) as job_state,
                v.id as verification_id, v.result,
                t.slug as theorem, t.status as theorem_status, t.visibility = 'public' as theorem_public,
                w.requested_at as withdrawal_requested, w.applied_at as withdrawal_applied
         from batch_publications bp
         join verification_batch_items i on i.batch_id = bp.batch_id and i.ordinal = bp.ordinal
         join publication_sources s on s.id = bp.source_id
         left join candidates pc on pc.id = bp.candidate_id
         left join lateral (select v.id, v.result from verifications v
                            where v.candidate_id = pc.id and v.visibility = 'public' and v.runner = 'qed'
                            order by v.finished_at desc, v.id desc limit 1) v on true
         left join theorems t on t.project_id = pc.project_id and t.name = pc.payload->'spec'->>'target'
         left join publication_withdrawals w on w.batch_id = bp.batch_id and w.ordinal = bp.ordinal
         where bp.batch_id = $1",
    )
    .bind(batch)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| (r.key.clone(), shown(r)))
        .collect())
}

/// One item of a batch as a publication request sees it.
#[derive(Debug, sqlx::FromRow)]
struct Facts {
    ordinal: i32,
    key: String,
    kind: String,
    verdict: Option<String>,
    matches: Option<bool>,
    repo_key: Option<String>,
    commit: Option<String>,
}

impl Facts {
    /// Why the item cannot be published, from what the batch's status says of it.
    fn refusal(&self) -> Option<&'static str> {
        if self.kind != "pair" {
            return Some(
                "is no pair; only a pair's challenge and solution files can be compared with a repository",
            );
        }
        match self.verdict.as_deref() {
            None => Some("has not finished; publish it once its verdict is pass"),
            Some("fail") => Some("failed its verification"),
            Some("pass") if self.matches == Some(true) => None,
            Some("pass") => Some("passed with another polarity than its request named"),
            Some(_) => Some("ended in a fault; submit it again"),
        }
    }
}

async fn queue_publish_job(tx: &mut Transaction<'_, Postgres>, source: Uuid) -> Result<(), Error> {
    let job: Uuid = sqlx::query_scalar(
        "insert into jobs (kind, payload, idempotency_key, cost_class, priority, max_attempts)
         values ('publish', $1, $2, 'S', 110, 5) returning id",
    )
    .bind(json!({"source": source}))
    .bind(format!("publish:{source}:{}", Uuid::new_v4()))
    .fetch_one(&mut **tx)
    .await?;
    sqlx::query("insert into publication_source_jobs (job_id, source_id) values ($1, $2)")
        .bind(job)
        .bind(source)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn owned_batch(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    batch: Uuid,
) -> Result<(), Error> {
    let found: bool = sqlx::query_scalar(
        "select exists (select 1 from verification_batches where id = $1 and owner_id = $2)",
    )
    .bind(batch)
    .bind(owner)
    .fetch_one(&mut **tx)
    .await?;
    if found { Ok(()) } else { Err(Error::Missing) }
}

/// Record a client's request to publish items of its batch from a public source, and queue the
/// worker. Returns whether it recorded any item: a repeat records none.
pub async fn publish(
    pool: &PgPool,
    token: &str,
    batch: Uuid,
    request: &PublicationRequest,
) -> Result<bool, Error> {
    request.validate()?;
    let source = &request.source;
    let repo_key = RepoId::parse(&source.repository)
        .map_err(|e| anyhow::anyhow!("{e}"))?
        .key()
        .to_string();
    let mut tx = pool.begin().await?;
    let owner = locked_owner(&mut tx, token).await?;
    owned_batch(&mut tx, owner, batch).await?;
    let items: Vec<Facts> = sqlx::query_as(
        "select i.ordinal, i.client_key as key, c.kind,
                case when j.state in ('done','failed') then
                     case when j.state = 'done' and r.result in ('pass','fail') then r.result else 'fault' end end as verdict,
                case when j.state = 'done' and r.result = 'pass' and c.payload->>'expected_polarity' is not null
                     then coalesce(v.attestation #>> '{claim,polarity}' = c.payload->>'expected_polarity', false) end as matches,
                s.repo_key, s.commit
         from verification_batch_items i
         join candidates c on c.id = i.candidate_id and c.visibility = 'private'
         join jobs j on j.id = i.job_id
         left join lateral (select result, verification_id from runs
                            where job_id = i.job_id and candidate_id = c.id and visibility = 'private'
                              and state = 'finished' and verification_id is not null
                            order by finished_at desc, id desc limit 1) r on true
         left join verifications v on v.id = r.verification_id and v.visibility = 'private'
         left join batch_publications bp on bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
         left join publication_sources s on s.id = bp.source_id
         where i.batch_id = $1 order by i.ordinal",
    )
    .bind(batch)
    .fetch_all(&mut *tx)
    .await?;
    let same = |f: &Facts| {
        f.repo_key.as_deref() == Some(&repo_key) && f.commit.as_deref() == Some(&source.commit)
    };
    let mut new = Vec::new();
    match &request.items {
        Some(keys) => {
            for key in keys {
                let f = items
                    .iter()
                    .find(|f| &f.key == key)
                    .ok_or_else(|| anyhow::anyhow!("the batch has no item {key}"))?;
                if same(f) {
                    continue;
                } else if let (Some(k), Some(c)) = (&f.repo_key, &f.commit) {
                    return Err(Error::SourceConflict(key.clone(), format!("{k} at {c}")));
                } else if let Some(why) = f.refusal() {
                    return Err(Error::NotEligible(key.clone(), why.into()));
                } else {
                    new.push(f.ordinal);
                }
            }
        }
        None => {
            new.extend(
                items
                    .iter()
                    .filter(|f| f.repo_key.is_none() && f.refusal().is_none())
                    .map(|f| f.ordinal),
            );
            if new.is_empty() && !items.iter().any(same) {
                let first = items
                    .iter()
                    .find(|f| f.repo_key.is_none() && f.refusal().is_some())
                    .or(items.first())
                    .ok_or(Error::Missing)?;
                let why = first
                    .refusal()
                    .unwrap_or("was already requested for publication from another source");
                return Err(Error::NotEligible(first.key.clone(), why.into()));
            }
        }
    }
    sqlx::query(
        "insert into publication_sources (repository, repo_key, commit) values ($1, $2, $3)
         on conflict (repo_key, commit) do nothing",
    )
    .bind(&source.repository)
    .bind(&repo_key)
    .bind(&source.commit)
    .execute(&mut *tx)
    .await?;
    let (source_id, source_state): (Uuid, String) = sqlx::query_as(
        "select id, state from publication_sources where repo_key = $1 and commit = $2",
    )
    .bind(&repo_key)
    .bind(&source.commit)
    .fetch_one(&mut *tx)
    .await?;
    if !new.is_empty() {
        sqlx::query(
            "insert into batch_publications (batch_id, ordinal, source_id)
             select $1, o, $2 from unnest($3::int[]) as o",
        )
        .bind(batch)
        .bind(source_id)
        .bind(&new)
        .execute(&mut *tx)
        .await?;
    }
    // A source whose last check gave up gets another job when the client asks again.
    let gave_up: bool = sqlx::query_scalar(
        "select coalesce((select j.state = 'failed' from publication_source_jobs sj join jobs j on j.id = sj.job_id
                          where sj.source_id = $1 order by sj.created_at desc, sj.job_id desc limit 1), false)",
    )
    .bind(source_id)
    .fetch_one(&mut *tx)
    .await?;
    if !new.is_empty() || (source_state == "queued" && gave_up) {
        queue_publish_job(&mut tx, source_id).await?;
    }
    tx.commit().await?;
    Ok(!new.is_empty())
}

/// Record a source's request, relayed by the client, to withdraw published items, and queue the
/// worker that applies it. Returns whether it recorded any.
pub async fn withdraw(
    pool: &PgPool,
    token: &str,
    batch: Uuid,
    request: &WithdrawalRequest,
) -> Result<bool, Error> {
    request.validate()?;
    let mut tx = pool.begin().await?;
    let owner = locked_owner(&mut tx, token).await?;
    owned_batch(&mut tx, owner, batch).await?;
    let mut ordinals = Vec::new();
    for key in &request.items {
        let found: Option<(i32, Option<Uuid>)> = sqlx::query_as(
            "select i.ordinal, bp.source_id from verification_batch_items i
             left join batch_publications bp on bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
             where i.batch_id = $1 and i.client_key = $2",
        )
        .bind(batch)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await?;
        match found {
            None => return Err(anyhow::anyhow!("the batch has no item {key}").into()),
            Some((_, None)) => return Err(Error::NotPublished(key.clone())),
            Some((ordinal, Some(_))) => ordinals.push(ordinal),
        }
    }
    let sources: Vec<Uuid> = sqlx::query_scalar(
        "with added as (
             insert into publication_withdrawals (batch_id, ordinal, reason)
             select $1, o, $3 from unnest($2::int[]) as o
             on conflict (batch_id, ordinal) do nothing returning ordinal)
         select distinct bp.source_id from batch_publications bp join added a on a.ordinal = bp.ordinal
         where bp.batch_id = $1",
    )
    .bind(batch)
    .bind(&ordinals)
    .bind(&request.reason)
    .fetch_all(&mut *tx)
    .await?;
    for source in &sources {
        queue_publish_job(&mut tx, *source).await?;
    }
    tx.commit().await?;
    Ok(!sources.is_empty())
}

// The worker's side.

/// A repository at a commit, as the worker checks it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Source {
    pub id: Uuid,
    pub repository: String,
    pub repo_key: String,
    pub commit: String,
    pub state: String,
    pub reason: Option<String>,
    pub detail: Option<String>,
    pub licence: Option<String>,
}

pub async fn source(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<Source>> {
    Ok(sqlx::query_as(
        "select id, repository, repo_key, commit, state, reason, detail, licence
         from publication_sources where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// Start an attempt to check a queued source: a fresh `check_id`, which names the attempt's work
/// directory. `None` when the source is no longer queued.
pub async fn begin_check(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<Uuid>> {
    Ok(sqlx::query_scalar(
        "update publication_sources set check_id = gen_random_uuid()
         where id = $1 and state = 'queued' returning check_id",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// What a confirmed check found.
pub struct Confirmation<'a> {
    pub licence: &'a str,
    pub licence_path: &'a str,
    pub licence_blob: &'a str,
    pub licence_sha256: &'a str,
    pub notice: Option<(&'a str, &'a str)>,
    pub files: usize,
    pub lean_files: &'a BTreeMap<String, String>,
}

/// Rows per insert of a source's files.
const FILES_PER_INSERT: usize = 5000;

/// Record a confirmed check of attempt `check_id`. False when the source was settled meanwhile.
pub async fn confirm(
    pool: &PgPool,
    id: Uuid,
    check_id: Uuid,
    c: &Confirmation<'_>,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    let current: Option<bool> = sqlx::query_scalar(
        "select state = 'queued' and check_id = $2 from publication_sources where id = $1 for update",
    )
    .bind(id)
    .bind(check_id)
    .fetch_optional(&mut *tx)
    .await?;
    if current != Some(true) {
        return Ok(false);
    }
    let files: Vec<(&String, &String)> = c.lean_files.iter().collect();
    for chunk in files.chunks(FILES_PER_INSERT) {
        let paths: Vec<&str> = chunk.iter().map(|(p, _)| p.as_str()).collect();
        let blobs: Vec<&str> = chunk.iter().map(|(_, b)| b.as_str()).collect();
        sqlx::query(
            "insert into publication_source_files (source_id, path, blob)
             select $1, p, b from unnest($2::text[], $3::text[]) as u(p, b)
             on conflict do nothing",
        )
        .bind(id)
        .bind(&paths)
        .bind(&blobs)
        .execute(&mut *tx)
        .await?;
    }
    sqlx::query(
        "update publication_sources set state = 'confirmed', licence = $2, licence_path = $3,
             licence_blob = $4, licence_sha256 = $5, notice_path = $6, notice_text = $7, files = $8,
             checked_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(c.licence)
    .bind(c.licence_path)
    .bind(c.licence_blob)
    .bind(c.licence_sha256)
    .bind(c.notice.map(|n| n.0))
    .bind(c.notice.map(|n| n.1))
    .bind(i32::try_from(c.files).unwrap_or(i32::MAX))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Record a refused check of attempt `check_id`. False when the source was settled meanwhile.
pub async fn refuse(
    pool: &PgPool,
    id: Uuid,
    check_id: Uuid,
    reason: &str,
    detail: &str,
) -> anyhow::Result<bool> {
    Ok(sqlx::query(
        "update publication_sources set state = 'refused', reason = $3, detail = $4, checked_at = now()
         where id = $1 and state = 'queued' and check_id = $2",
    )
    .bind(id)
    .bind(check_id)
    .bind(reason)
    .bind(detail)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

#[derive(sqlx::FromRow)]
struct Pending {
    batch_id: Uuid,
    ordinal: i32,
    owner_id: Uuid,
    contributors: Value,
    payload: Value,
    attestation: Option<Value>,
}

/// How many items a settle pass moved to each state.
pub type Settled = BTreeMap<&'static str, usize>;

/// Decide every item of a checked source that waits for its check, at most `page` at a time, each
/// page in a transaction of its own. Items with a withdrawal are left alone.
pub async fn settle(pool: &PgPool, source: &Source, page: i64) -> anyhow::Result<Settled> {
    let mut settled = Settled::new();
    if source.state == "queued" {
        return Ok(settled);
    }
    loop {
        let mut tx = pool.begin().await?;
        let pending: Vec<Pending> = sqlx::query_as(
            "select bp.batch_id, bp.ordinal, b.owner_id, i.contributors, c.payload,
                    (select v.attestation from runs r join verifications v on v.id = r.verification_id
                     where r.job_id = i.job_id and r.candidate_id = c.id and r.visibility = 'private'
                       and r.state = 'finished' and v.visibility = 'private' and v.runner = 'qed'
                     order by r.finished_at desc, r.id desc limit 1) as attestation
             from batch_publications bp
             join verification_batch_items i on i.batch_id = bp.batch_id and i.ordinal = bp.ordinal
             join verification_batches b on b.id = bp.batch_id
             join candidates c on c.id = i.candidate_id and c.owner_id = b.owner_id and c.visibility = 'private'
             where bp.source_id = $1 and bp.state = 'checking_source'
               and not exists (select 1 from publication_withdrawals w
                               where w.batch_id = bp.batch_id and w.ordinal = bp.ordinal)
             order by bp.requested_at, bp.batch_id, bp.ordinal limit $2
             for update of bp skip locked",
        )
        .bind(source.id)
        .bind(page)
        .fetch_all(&mut *tx)
        .await?;
        if pending.is_empty() {
            tx.commit().await?;
            return Ok(settled);
        }
        for item in &pending {
            let state = settle_one(&mut tx, source, item).await?;
            *settled.entry(state).or_default() += 1;
        }
        tx.commit().await?;
    }
}

async fn set_state(
    tx: &mut Transaction<'_, Postgres>,
    item: &Pending,
    state: &str,
    reason: &str,
    detail: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "update batch_publications set state = $3, reason = $4, detail = $5, updated_at = now()
         where batch_id = $1 and ordinal = $2",
    )
    .bind(item.batch_id)
    .bind(item.ordinal)
    .bind(state)
    .bind(reason)
    .bind(detail)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn settle_one(
    tx: &mut Transaction<'_, Postgres>,
    source: &Source,
    item: &Pending,
) -> anyhow::Result<&'static str> {
    if source.state == "refused" {
        set_state(
            tx,
            item,
            "source_refused",
            source.reason.as_deref().unwrap_or("source_refused"),
            source.detail.as_deref().unwrap_or_default(),
        )
        .await?;
        return Ok("source_refused");
    }
    let spec = &item.payload["spec"];
    // The private pass, read again and checked by its seal: the site's check at request time is
    // not taken on trust.
    let attestation: Option<Attestation> = item
        .attestation
        .clone()
        .and_then(|a| serde_json::from_value(a).ok())
        .filter(|a: &Attestation| a.check_seal());
    let expected = item.payload["expected_polarity"].as_str();
    let Some(attestation) = attestation.filter(|a| {
        a.claim.result == crate::run::RunResult::Pass
            && expected.is_some()
            && a.claim.polarity.as_deref() == expected
    }) else {
        set_state(
            tx,
            item,
            "not_listable",
            "not_passed",
            "the item has no sealed pass that matches its requested claim",
        )
        .await?;
        return Ok("not_listable");
    };
    let mut paths: Vec<String> = spec["challenge"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["path"].as_str().map(String::from))
        .collect();
    paths.extend(spec["solution"]["path"].as_str().map(String::from));
    let files: BTreeMap<String, String> = sqlx::query_as::<_, (String, String)>(
        "select path, blob from publication_source_files where source_id = $1 and path = any($2)",
    )
    .bind(source.id)
    .bind(&paths)
    .fetch_all(&mut **tx)
    .await?
    .into_iter()
    .collect();
    match rules::decide(spec, &attestation, &files) {
        Decision::Refused { reason, detail } => {
            set_state(tx, item, "source_refused", reason, &detail).await?;
            Ok("source_refused")
        }
        Decision::Waiting { reason, detail } => {
            set_state(tx, item, "waiting", reason, &detail).await?;
            Ok("waiting")
        }
        Decision::NotListable { reason, detail } => {
            set_state(tx, item, "not_listable", &reason, &detail).await?;
            Ok("not_listable")
        }
        Decision::Publish => {
            let candidate = public_candidate(tx, source, item, spec).await?;
            sqlx::query(
                "update batch_publications set state = 'verifying', reason = null, detail = null,
                     candidate_id = $3, updated_at = now()
                 where batch_id = $1 and ordinal = $2",
            )
            .bind(item.batch_id)
            .bind(item.ordinal)
            .bind(candidate)
            .execute(&mut **tx)
            .await?;
            Ok("verifying")
        }
    }
}

/// The public candidate of a published item, under the repository's own project, with its
/// reported credit and its verify job. Two clients that publish the same file at the same commit
/// share it, and only the first queues a run.
async fn public_candidate(
    tx: &mut Transaction<'_, Postgres>,
    source: &Source,
    item: &Pending,
    spec: &Value,
) -> anyhow::Result<Uuid> {
    sqlx::query(
        "insert into sources (id, name, kind, licence) values ($1, 'Published batch items', 'repository', 'per repository')
         on conflict (id) do nothing",
    )
    .bind(rules::SOURCE)
    .execute(&mut **tx)
    .await?;
    let project = super::registry::ensure_project(
        tx,
        rules::SOURCE,
        &ProjectClaim::repository(&source.repository).map_err(|e| anyhow::anyhow!("{e}"))?,
    )
    .await?;
    sqlx::query("update projects set licence = $2 where id = $1 and licence is null")
        .bind(project)
        .bind(&source.licence)
        .execute(&mut **tx)
        .await?;
    let (public, external_id) =
        rules::public_spec(spec, &source.repository, &source.repo_key, &source.commit)?;
    let environment = item.payload["environment"].clone();
    let created: Option<Uuid> = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, project_id, payload, state, cost_class)
         values ($1, $2, 'pair', $3, $4, 'queued', 'M')
         on conflict (source_id, external_id) do nothing returning id",
    )
    .bind(rules::SOURCE)
    .bind(&external_id)
    .bind(project)
    .bind(json!({"environment": environment, "spec": public}))
    .fetch_optional(&mut **tx)
    .await?;
    let candidate = match created {
        Some(id) => id,
        None => {
            sqlx::query_scalar(
                "select id from candidates where source_id = $1 and external_id = $2",
            )
            .bind(rules::SOURCE)
            .bind(&external_id)
            .fetch_one(&mut **tx)
            .await?
        }
    };
    if created.is_some() {
        sqlx::query(
            "insert into provenance (candidate_id, source_id, claim) values ($1, $2, $3)
             on conflict (candidate_id, source_id) do nothing",
        )
        .bind(candidate)
        .bind(rules::SOURCE)
        .bind(json!({"repository": source.repository, "commit": source.commit, "licence": source.licence}))
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "insert into jobs (kind, payload, idempotency_key, cost_class, priority)
             values ('verify', $1, $2, 'M', 130) on conflict (idempotency_key) where idempotency_key is not null do nothing",
        )
        .bind(json!({"candidate": candidate, "via": "publication"}))
        .bind(format!("verify:{candidate}:published"))
        .execute(&mut **tx)
        .await?;
    }
    for c in item.contributors.as_array().into_iter().flatten() {
        let (Some(provider), Some(handle)) = (c["provider"].as_str(), c["handle"].as_str()) else {
            continue;
        };
        let (handle, identity) = if provider == "github" {
            let login = handle.to_ascii_lowercase();
            sqlx::query(
                "insert into identities (kind, handle, display_name) values ('person', $1, $2)
                 on conflict (handle) do nothing",
            )
            .bind(format!("github:{login}"))
            .bind(handle)
            .execute(&mut **tx)
            .await?;
            let id: Uuid = sqlx::query_scalar("select id from identities where handle = $1")
                .bind(format!("github:{login}"))
                .fetch_one(&mut **tx)
                .await?;
            (login, Some(id))
        } else {
            (handle.to_string(), None)
        };
        sqlx::query(
            "insert into reported_credits (candidate_id, provider, handle, identity_id, reported_by, batch_id, ordinal)
             values ($1, $2, $3, $4, $5, $6, $7) on conflict do nothing",
        )
        .bind(candidate)
        .bind(provider)
        .bind(&handle)
        .bind(identity)
        .bind(item.owner_id)
        .bind(item.batch_id)
        .bind(item.ordinal)
        .execute(&mut **tx)
        .await?;
    }
    Ok(candidate)
}

/// Apply every withdrawal of a source's items that is not applied yet. A published item's theorem
/// leaves the site, its public candidate is skipped so that no sweep runs it again, and the
/// candidate's copy of the source text is removed. No verdict, attestation or log entry changes.
pub async fn apply_withdrawals(pool: &PgPool, source: Uuid) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let pending: Vec<(Uuid, i32, Option<Uuid>)> = sqlx::query_as(
        "select w.batch_id, w.ordinal, bp.candidate_id from publication_withdrawals w
         join batch_publications bp on bp.batch_id = w.batch_id and bp.ordinal = w.ordinal
         where bp.source_id = $1 and w.applied_at is null
         for update of w skip locked",
    )
    .bind(source)
    .fetch_all(&mut *tx)
    .await?;
    for (batch, ordinal, candidate) in &pending {
        if let Some(candidate) = candidate {
            sqlx::query(
                "update theorems t set visibility = 'private'
                 from candidates c
                 where c.id = $1 and t.project_id = c.project_id and t.name = c.payload->'spec'->>'target'
                   and t.latest_verification_id in (select id from verifications where candidate_id = c.id)",
            )
            .bind(candidate)
            .execute(&mut *tx)
            .await?;
            sqlx::query(
                "update candidates set state = 'skipped', reason = 'withdrawn at the source''s request',
                     payload = jsonb_set(jsonb_set(payload, '{spec,solution,text}', '\"\"'), '{spec,challenge}',
                         coalesce((select jsonb_agg(jsonb_set(x, '{text}', '\"\"'))
                                   from jsonb_array_elements(payload->'spec'->'challenge') x), '[]'::jsonb)),
                     updated_at = now()
                 where id = $1",
            )
            .bind(candidate)
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "update publication_withdrawals set applied_at = now() where batch_id = $1 and ordinal = $2",
        )
        .bind(batch)
        .bind(ordinal)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(pending.len())
}

/// The work directories of source checks under way, as the reaper reads running runs: an attempt
/// of a queued source whose `publish` job is running. An attempt a crashed worker left is reaped
/// once no job of its source runs.
pub const CHECKS_UNDER_WAY_SQL: &str = "select s.check_id::text from publication_sources s
     where s.state = 'queued' and s.check_id is not null
       and exists (select 1 from publication_source_jobs sj join jobs j on j.id = sj.job_id
                   where sj.source_id = s.id and j.state = 'running')";

// Reported credit.

/// Claim every unclaimed reported identity of the GitHub login `login` for `account`, which just
/// signed in with GitHub as the account with numeric ID `github_id`. Letter case is ignored, as
/// GitHub ignores it. Returns how many it claimed.
pub async fn claim_reported<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    account: Uuid,
    github_id: &str,
    login: &str,
) -> Result<u64, sqlx::Error> {
    Ok(sqlx::query(
        "insert into reported_identity_claims (identity_id, account_id, github_id)
         select id, $1, $2 from identities where handle = 'github:' || lower($3)
         on conflict (identity_id) do nothing",
    )
    .bind(account)
    .bind(github_id)
    .bind(login)
    .execute(exec)
    .await?
    .rows_affected())
}

/// One reported contributor of a published theorem.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Credit {
    pub provider: String,
    /// As reported; a GitHub login in lower case.
    pub handle: String,
    /// The QED account that claimed the identity, by its handle.
    pub claimed_by: Option<String>,
    /// Who reported it: the client's display name.
    pub reported_by: String,
}

/// The reported credit of a public candidate, in a fixed order.
pub async fn credits(pool: &PgPool, candidate: Uuid) -> Result<Vec<Credit>, sqlx::Error> {
    sqlx::query_as(
        "select rc.provider, rc.handle, substr(a.handle, 5) as claimed_by, r.display_name as reported_by
         from reported_credits rc
         join candidates c on c.id = rc.candidate_id and c.visibility = 'public'
         join identities r on r.id = rc.reported_by
         left join reported_identity_claims cl on cl.identity_id = rc.identity_id
         left join identities a on a.id = cl.account_id
         where rc.candidate_id = $1
         order by rc.provider, rc.handle, r.display_name",
    )
    .bind(candidate)
    .fetch_all(pool)
    .await
}

/// Where a published theorem's files were confirmed.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Confirmed {
    pub repository: String,
    pub commit: String,
    pub licence: Option<String>,
    pub licence_path: Option<String>,
    pub notice_path: Option<String>,
    pub notice_text: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

/// The confirmed source of a public candidate, if it is a published item's.
pub async fn confirmed_source(
    pool: &PgPool,
    candidate: Uuid,
) -> Result<Option<Confirmed>, sqlx::Error> {
    sqlx::query_as(
        "select s.repository, s.commit, s.licence, s.licence_path, s.notice_path, s.notice_text, s.checked_at
         from batch_publications bp join publication_sources s on s.id = bp.source_id
         join candidates c on c.id = bp.candidate_id and c.visibility = 'public'
         where bp.candidate_id = $1 and s.state = 'confirmed'
         order by bp.requested_at limit 1",
    )
    .bind(candidate)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
#[path = "batch_publications/tests.rs"]
mod tests;
