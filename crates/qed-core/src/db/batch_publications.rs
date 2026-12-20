//! Publication of verified batch items (ADR 0045): a client's request, the state each item shows,
//! the worker's source checks and decisions, withdrawals, and claims of reported identities.
//!
//! The site inserts requests and withdrawals and queues `publish` jobs. The worker checks each
//! source, decides each item with [`crate::publication::decide`], and publishes a passing item by
//! recording a public copy of its private verification through `record.rs`
//! ([`crate::db::record::RecordIntent::Publication`]). No function here writes a verdict.

use std::collections::{BTreeMap, HashMap};

use chrono::{DateTime, Utc};
use qed_source::verification::{PublicationRequest, WithdrawalRequest};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use super::registry::CandidateInput;
use super::verification_batches::{Error, SealedAttempt, locked_owner};
use crate::attestation::Attestation;
use crate::project::{ProjectClaim, RepoId};
use crate::publication::{self as rules, Decision};

/// What an item's publication shows a client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct Publication {
    #[schemars(extend("enum" = ["checking_source", "source_unavailable", "source_refused", "waiting", "not_listable", "published", "not_listed", "withdrawing", "withdrawn"]))]
    pub state: String,
    /// A code that says why, where the state has one: `file_differs`, `library_replay_required`,
    /// ….
    pub reason: Option<String>,
    /// What happened and what to do next.
    pub message: String,
    pub repository: String,
    pub commit: String,
    pub requested_at: DateTime<Utc>,
    /// The SPDX identifier of the licence QED recognised at the repository's root.
    pub licence: Option<String>,
    /// The theorem's page, while QED lists it: its project's address and its name
    /// (`/leanprover-community/mathlib4/Nat.Prime.two_le`, [`crate::address::theorem_path`]).
    pub theorem: Option<String>,
    /// The address of the theorem's project, while QED lists it (`leanprover-community/mathlib4`).
    pub project_address: Option<String>,
    /// The public verification that carries the item's sealed private pass, once QED published it.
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
    job_state: Option<String>,
    verification_id: Option<Uuid>,
    /// The theorem's name and its project's address.
    theorem: Option<String>,
    theorem_address: Option<String>,
    theorem_status: Option<String>,
    theorem_public: Option<bool>,
    withdrawal_requested: Option<DateTime<Utc>>,
    withdrawal_applied: Option<DateTime<Utc>>,
}

fn shown(r: Shown) -> Publication {
    let to =
        |state: &str, reason: Option<String>, message: String| (state.to_string(), reason, message);
    // A detail starts a sentence: capitalised, unless it starts with a path.
    let detail = |d: &Option<String>| {
        d.clone()
            .map(|mut d| {
                let path = d.split(' ').next().is_some_and(|w| w.contains(['/', '.']));
                if !path && d.starts_with(|c: char| c.is_ascii_lowercase()) {
                    d[..1].make_ascii_uppercase();
                }
                format!("{d}. ")
            })
            .unwrap_or_default()
    };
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
            "source_refused" if r.row_reason.as_deref().is_some_and(rechecked) => to(
                "source_refused",
                r.row_reason.clone(),
                format!(
                    "{}Publish it again to have QED check again, or publish it from another \
                     repository and commit that hold the item's files.",
                    detail(&r.row_detail)
                ),
            ),
            "source_refused" => to(
                "source_refused",
                r.row_reason.clone(),
                format!(
                    "{}Publish it from a repository and commit that hold the item's files.",
                    detail(&r.row_detail)
                ),
            ),
            "waiting" => to(
                "waiting",
                r.row_reason.clone(),
                detail(&r.row_detail).trim_end().to_string(),
            ),
            "not_listable" => to(
                "not_listable",
                r.row_reason.clone(),
                format!("{}QED will not list it.", detail(&r.row_detail)),
            ),
            _ if r.theorem_public == Some(true)
                && matches!(r.theorem_status.as_deref(), Some("verified" | "conditional")) =>
            {
                to("published", None, "QED lists the theorem.".into())
            }
            _ => to(
                "not_listed",
                r.theorem_status.clone(),
                "QED published the item's verification, and the theorem is not listed now: a later run of the same files decides its listing.".into(),
            ),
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
            .as_deref()
            .zip(r.theorem_address.as_deref())
            .filter(|_| listed)
            .map(|(name, address)| crate::address::theorem_path(address, name)),
        project_address: r.theorem_address.filter(|_| listed),
        verification_id: r.verification_id,
    }
}

/// The publication of every requested item of a batch, by the item's key: the one in progress or
/// done, else the latest refused one.
pub(super) async fn for_batch(
    pool: &PgPool,
    batch: Uuid,
) -> Result<HashMap<String, Publication>, sqlx::Error> {
    let rows: Vec<Shown> = sqlx::query_as(
        "select distinct on (i.client_key)
                i.client_key as key, s.repository, s.commit, bp.requested_at, s.licence,
                bp.state as row_state, bp.reason as row_reason, bp.detail as row_detail,
                s.state as source_state,
                (select j.state from publication_source_jobs sj join jobs j on j.id = sj.job_id
                 where sj.source_id = s.id order by sj.created_at desc, sj.job_id desc limit 1) as job_state,
                bp.verification_id,
                t.name as theorem, tp.address as theorem_address, t.status as theorem_status, t.visibility = 'public' as theorem_public,
                w.requested_at as withdrawal_requested, w.applied_at as withdrawal_applied
         from batch_publications bp
         join verification_batch_items i on i.batch_id = bp.batch_id and i.ordinal = bp.ordinal
         join publication_sources s on s.id = bp.source_id
         left join candidates pc on pc.id = bp.candidate_id
         left join theorems t on t.project_id = pc.project_id and t.name = pc.payload->'spec'->>'target'
         left join projects tp on tp.id = t.project_id
         left join publication_withdrawals w on w.batch_id = bp.batch_id and w.ordinal = bp.ordinal
         where bp.batch_id = $1
         order by i.client_key, bp.state <> 'source_refused' desc, bp.requested_at desc",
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
    /// The source of the item's publication that is in progress or done, if it has one.
    live_repo_key: Option<String>,
    live_commit: Option<String>,
    /// Whether the item was already requested from the source of this request.
    asked_here: bool,
    /// Whether that request was refused for a reason in [`RECHECKED`], so that asking again
    /// checks again.
    refused_here: bool,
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

/// The lock a request for a source and the source's refusal take, so that no item requested
/// meanwhile waits for a source QED refused. An advisory lock: the site may not lock the row.
async fn lock_source(tx: &mut Transaction<'_, Postgres>, source: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed:publication-source:{source}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// A grant may have narrowed since submission. Under the client's lock, take the same
/// private items its current grant can see in the batch status, even for "publish all".
async fn granted_items(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    batch: Uuid,
) -> Result<Vec<i32>, Error> {
    let ordinals = sqlx::query_scalar(
        "select i.ordinal from verification_batches b
         join verification_clients v on v.owner_id = b.owner_id and v.enabled
         join verification_batch_items i on i.batch_id = b.id
         join candidates c on c.id = i.candidate_id and c.owner_id = b.owner_id and c.visibility = 'private'
         where b.id = $1 and b.owner_id = $2 and c.payload->>'environment' = any(v.environments)",
    )
    .bind(batch)
    .bind(owner)
    .fetch_all(&mut **tx)
    .await?;
    if ordinals.is_empty() {
        return Err(Error::Missing);
    }
    Ok(ordinals)
}

/// Record a client's request to publish items of its batch from a public source, and queue the
/// worker. Returns whether it recorded any item: a repeat records none. An item has one publication
/// in progress or done at a time; one whose source was refused may be asked again from another.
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
    // One request of a client at a time, so that no two requests both find an item unrequested.
    let owner = locked_owner(&mut tx, token).await?;
    let granted = granted_items(&mut tx, owner, batch).await?;
    let items: Vec<Facts> = sqlx::query_as(
        "select i.ordinal, i.client_key as key, c.kind,
                case when j.state in ('done','failed') then
                     case when j.state = 'done' and r.result in ('pass','fail') then r.result else 'fault' end end as verdict,
                case when j.state = 'done' and r.result = 'pass' and c.payload->>'expected_polarity' is not null
                     then coalesce(v.attestation #>> '{claim,polarity}' = c.payload->>'expected_polarity', false) end as matches,
                live.repo_key as live_repo_key, live.commit as live_commit,
                exists (select 1 from batch_publications bp join publication_sources s on s.id = bp.source_id
                        where bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
                          and s.repo_key = $2 and s.commit = $3) as asked_here,
                exists (select 1 from batch_publications bp join publication_sources s on s.id = bp.source_id
                        where bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
                          and s.repo_key = $2 and s.commit = $3
                          and bp.state = 'source_refused' and bp.reason = any($4)) as refused_here
         from verification_batch_items i
         join candidates c on c.id = i.candidate_id and c.visibility = 'private'
         join jobs j on j.id = i.job_id
         left join lateral (select result, verification_id from runs
                            where job_id = i.job_id and candidate_id = c.id and visibility = 'private'
                              and state = 'finished' and verification_id is not null
                            order by finished_at desc, id desc limit 1) r on true
         left join verifications v on v.id = r.verification_id and v.visibility = 'private'
         left join lateral (select s.repo_key, s.commit from batch_publications bp
                            join publication_sources s on s.id = bp.source_id
                            where bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
                              and bp.state <> 'source_refused') live on true
         where i.batch_id = $1 and i.ordinal = any($5) order by i.ordinal",
    )
    .bind(batch)
    .bind(&repo_key)
    .bind(&source.commit)
    .bind(&RECHECKED[..])
    .bind(&granted)
    .fetch_all(&mut *tx)
    .await?;
    let mut new = Vec::new();
    // Items asked again at a source that refused them for what GitHub showed.
    let again: Vec<i32> = items
        .iter()
        .filter(|f| {
            f.refused_here
                && f.live_repo_key.is_none()
                && request
                    .items
                    .as_ref()
                    .is_none_or(|keys| keys.contains(&f.key))
        })
        .map(|f| f.ordinal)
        .collect();
    match &request.items {
        Some(keys) => {
            for key in keys {
                let f = items
                    .iter()
                    .find(|f| &f.key == key)
                    .ok_or_else(|| anyhow::anyhow!("the batch has no item {key}"))?;
                if f.asked_here {
                    continue;
                } else if let (Some(k), Some(c)) = (&f.live_repo_key, &f.live_commit) {
                    return Err(Error::SourceConflict(key.clone(), format!("{k} at {c}")));
                } else if let Some(why) = f.refusal() {
                    return Err(Error::NotEligible(key.clone(), why.into()));
                } else {
                    new.push(f.ordinal);
                }
            }
        }
        None => {
            let open = |f: &&Facts| !f.asked_here && f.live_repo_key.is_none();
            new.extend(
                items
                    .iter()
                    .filter(|f| open(f) && f.refusal().is_none())
                    .map(|f| f.ordinal),
            );
            if new.is_empty() && !items.iter().any(|f| f.asked_here) {
                let first = items
                    .iter()
                    .find(|f| open(f) && f.refusal().is_some())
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
    let source_id: Uuid = sqlx::query_scalar(
        "select id from publication_sources where repo_key = $1 and commit = $2",
    )
    .bind(&repo_key)
    .bind(&source.commit)
    .fetch_one(&mut *tx)
    .await?;
    // Either a refusal of the source sees the rows this inserts, or this sees the refusal.
    lock_source(&mut tx, source_id).await?;
    let (source_state, reason, detail): (String, Option<String>, Option<String>) =
        sqlx::query_as("select state, reason, detail from publication_sources where id = $1")
            .bind(source_id)
            .fetch_one(&mut *tx)
            .await?;
    // A source QED refused refuses its new items at once, unless the refusal was about whether
    // GitHub showed the repository and commit, which may have changed: then it is checked again.
    let refused = source_state == "refused" && !reason.as_deref().is_some_and(rechecked);
    // The site may change only when an item was asked for; the worker's next check of the source
    // takes the item up again (`begin_check`).
    let asked_again = if refused || again.is_empty() {
        0
    } else {
        sqlx::query(
            "update batch_publications set requested_at = now()
             where batch_id = $1 and source_id = $2 and ordinal = any($3)
               and state = 'source_refused' and reason = any($4)",
        )
        .bind(batch)
        .bind(source_id)
        .bind(&again)
        .bind(&RECHECKED[..])
        .execute(&mut *tx)
        .await?
        .rows_affected()
    };
    if !new.is_empty() {
        sqlx::query(
            "insert into batch_publications (batch_id, ordinal, source_id, state, reason, detail)
             select $1, o, $2, $4, $5, $6 from unnest($3::int[]) as o",
        )
        .bind(batch)
        .bind(source_id)
        .bind(&new)
        .bind(if refused {
            "source_refused"
        } else {
            "checking_source"
        })
        .bind(reason.filter(|_| refused))
        .bind(detail.filter(|_| refused))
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
    if !refused && (!new.is_empty() || asked_again > 0 || (source_state == "queued" && gave_up)) {
        queue_publish_job(&mut tx, source_id).await?;
    }
    tx.commit().await?;
    Ok(!new.is_empty() || asked_again > 0)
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
    let granted = granted_items(&mut tx, owner, batch).await?;
    let mut ordinals = Vec::new();
    let mut sources = Vec::new();
    for key in &request.items {
        let found: Option<(i32, Option<Uuid>)> = sqlx::query_as(
            "select i.ordinal, bp.source_id from verification_batch_items i
             left join batch_publications bp on bp.batch_id = i.batch_id and bp.ordinal = i.ordinal
                  and bp.state <> 'source_refused'
             where i.batch_id = $1 and i.client_key = $2 and i.ordinal = any($3)",
        )
        .bind(batch)
        .bind(key)
        .bind(&granted)
        .fetch_optional(&mut *tx)
        .await?;
        match found {
            None => return Err(anyhow::anyhow!("the batch has no item {key}").into()),
            Some((_, None)) => return Err(Error::NotPublished(key.clone())),
            Some((ordinal, Some(source))) => {
                ordinals.push(ordinal);
                sources.push(source);
            }
        }
    }
    let added: Vec<i32> = sqlx::query_scalar(
        "insert into publication_withdrawals (batch_id, ordinal, reason)
         select $1, o, $3 from unnest($2::int[]) as o
         on conflict (batch_id, ordinal) do nothing returning ordinal",
    )
    .bind(batch)
    .bind(&ordinals)
    .bind(&request.reason)
    .fetch_all(&mut *tx)
    .await?;
    let mut queued: Vec<Uuid> = ordinals
        .iter()
        .zip(&sources)
        .filter(|(o, _)| added.contains(o))
        .map(|(_, s)| *s)
        .collect();
    queued.sort();
    queued.dedup();
    for source in &queued {
        queue_publish_job(&mut tx, *source).await?;
    }
    tx.commit().await?;
    Ok(!added.is_empty())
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
    pub licence_path: Option<String>,
    pub licence_blob: Option<String>,
    pub notice_path: Option<String>,
    pub notice_blob: Option<String>,
    pub checked_at: Option<DateTime<Utc>>,
}

pub async fn source(pool: &PgPool, id: Uuid) -> anyhow::Result<Option<Source>> {
    Ok(sqlx::query_as(
        "select id, repository, repo_key, commit, state, reason, detail, licence, licence_path,
                licence_blob, notice_path, notice_blob, checked_at
         from publication_sources where id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?)
}

/// Whether job `job` may check a source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Begin {
    /// Yes: a fresh `check_id`, which names the attempt's work directory.
    Check(Uuid),
    /// Another running job checks it; this one waits for that check.
    Busy,
    /// The source is not queued: confirmed, refused for its own files, or refused for what GitHub
    /// showed with nothing asked for since.
    Settled,
}

/// Refusals about what GitHub showed at the time of the check: the repository could not be read,
/// had moved, lacked the commit, or had it on no branch or tag. Each may change, so a source refused
/// for one is checked again when a client asks for it again. A refusal about the commit's own
/// files (its licence, its notice, its size) is final: a commit does not change.
pub const RECHECKED: [&str; 4] = [
    "repository_not_found",
    "repository_moved",
    "commit_not_found",
    "commit_not_on_branch_or_tag",
];

fn rechecked(reason: &str) -> bool {
    RECHECKED.contains(&reason)
}

/// Items of source `$1` that their clients asked for again since a refusal in `$2` (the reasons
/// of [`RECHECKED`]) wait for the source's check again, unless they were asked for from another
/// source meanwhile: one that is in progress or done there, or one asked for later, refused or
/// not. Every `publish` job runs it (`batch_publications_refused`).
pub(crate) const ASKED_AGAIN_SQL: &str =
    "update batch_publications bp set state = 'checking_source', reason = null, detail = null,
         updated_at = now()
     where bp.source_id = $1 and bp.state = 'source_refused' and bp.reason = any($2)
       and bp.requested_at > bp.updated_at
       and not exists (select 1 from batch_publications o
                       where o.batch_id = bp.batch_id and o.ordinal = bp.ordinal
                         and (o.state <> 'source_refused' or o.requested_at > bp.requested_at))";

/// Start job `job`'s attempt to check its source, when the source is queued. Every `publish` job
/// calls it, whatever the source's state. One job checks a source at a time: another job takes
/// over only once the one that holds the check no longer runs. An item asked for again since a
/// refusal in [`RECHECKED`] waits for the source again, and a source refused for such a reason is
/// queued again first when an item asked for since waits for it.
pub async fn begin_check(pool: &PgPool, id: Uuid, job: Uuid) -> anyhow::Result<Begin> {
    let mut tx = pool.begin().await?;
    lock_source(&mut tx, id).await?;
    sqlx::query(ASKED_AGAIN_SQL)
        .bind(id)
        .bind(&RECHECKED[..])
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update publication_sources s set state = 'queued', reason = null, detail = null,
             checked_at = null
         where s.id = $1 and s.state = 'refused' and s.reason = any($2)
           and exists (select 1 from batch_publications bp
                       where bp.source_id = s.id and bp.state = 'checking_source'
                         and bp.requested_at > s.checked_at)",
    )
    .bind(id)
    .bind(&RECHECKED[..])
    .execute(&mut *tx)
    .await?;
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "with cur as (select state, check_job from publication_sources where id = $1 for update),
         begun as (
             update publication_sources s set check_id = gen_random_uuid(), check_job = $2
             from cur
             where s.id = $1 and cur.state = 'queued'
               and (cur.check_job is null or cur.check_job = $2
                    or not exists (select 1 from jobs j where j.id = cur.check_job and j.state = 'running'))
             returning s.check_id)
         select cur.state, (select check_id from begun) from cur",
    )
    .bind(id)
    .bind(job)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(match row {
        Some((_, Some(check))) => Begin::Check(check),
        Some((state, None)) if state == "queued" => Begin::Busy,
        _ => Begin::Settled,
    })
}

/// Put job `job` back for `secs` without using an attempt: another job holds its source's check.
/// Only while it is `worker`'s under the claim of `locked_at` (`jobs::Job::locked_at`; `None`
/// matches any); false otherwise, when the lease was lost.
pub async fn defer_job(
    pool: &PgPool,
    job: Uuid,
    worker: &str,
    locked_at: Option<DateTime<Utc>>,
    secs: i64,
) -> anyhow::Result<bool> {
    Ok(sqlx::query(
        "update jobs set state = 'queued', attempts = greatest(attempts - 1, 0),
             run_after = now() + make_interval(secs => $3), locked_by = null, lease_expires_at = null,
             updated_at = now()
         where id = $1 and locked_by = $2 and state = 'running'
           and ($4::timestamptz is null or locked_at = $4)",
    )
    .bind(job)
    .bind(worker)
    .bind(secs as f64)
    .bind(locked_at)
    .execute(pool)
    .await?
    .rows_affected()
        == 1)
}

/// What a confirmed check found.
pub struct Confirmation<'a> {
    pub licence: &'a str,
    pub licence_path: &'a str,
    pub licence_blob: &'a str,
    pub licence_sha256: &'a str,
    /// The notice's path, text and blob id.
    pub notice: Option<(&'a str, &'a str, &'a str)>,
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
    if !current_check(&mut tx, id, check_id).await? {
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
             licence_blob = $4, licence_sha256 = $5, notice_path = $6, notice_text = $7,
             notice_blob = $8, files = $9, checked_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(c.licence)
    .bind(c.licence_path)
    .bind(c.licence_blob)
    .bind(c.licence_sha256)
    .bind(c.notice.map(|n| n.0))
    .bind(c.notice.map(|n| n.1))
    .bind(c.notice.map(|n| n.2))
    .bind(i32::try_from(c.files).unwrap_or(i32::MAX))
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// Whether attempt `check_id` is the one under way on a queued source; locks the source.
async fn current_check(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    check_id: Uuid,
) -> anyhow::Result<bool> {
    let current: Option<bool> = sqlx::query_scalar(
        "select state = 'queued' and check_id = $2 from publication_sources where id = $1 for update",
    )
    .bind(id)
    .bind(check_id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(current == Some(true))
}

/// Record a refused check of attempt `check_id`, and refuse every item that waits for it, in one
/// transaction: an item is never left waiting for a source QED refused. False when the source was
/// settled meanwhile.
pub async fn refuse(
    pool: &PgPool,
    id: Uuid,
    check_id: Uuid,
    reason: &str,
    detail: &str,
) -> anyhow::Result<bool> {
    let mut tx = pool.begin().await?;
    lock_source(&mut tx, id).await?;
    if !current_check(&mut tx, id, check_id).await? {
        return Ok(false);
    }
    sqlx::query(
        "update publication_sources set state = 'refused', reason = $2, detail = $3, checked_at = now()
         where id = $1",
    )
    .bind(id)
    .bind(reason)
    .bind(detail)
    .execute(&mut *tx)
    .await?;
    sqlx::query(REFUSED_ITEMS_SQL)
        .bind(id)
        .bind(reason)
        .bind(detail)
        .bind(&RECHECKED[..])
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(true)
}

/// A refusal of source `$1`, with reason `$2` and detail `$3`, reaches the items that wait for it.
/// A refusal for the source's own files (`$2` not in `$4`, the reasons of [`RECHECKED`]) is final,
/// and also replaces an earlier refusal of its items for what GitHub showed, so that no item
/// still says that asking again checks again.
pub(crate) const REFUSED_ITEMS_SQL: &str =
    "update batch_publications set state = 'source_refused', reason = $2, detail = $3,
         updated_at = now()
     where source_id = $1
       and (state = 'checking_source'
            or (state = 'source_refused' and reason = any($4) and not $2 = any($4)))";

#[derive(sqlx::FromRow)]
struct Pending {
    batch_id: Uuid,
    ordinal: i32,
    owner_id: Uuid,
    contributors: Value,
    payload: Value,
    private_run_id: Option<Uuid>,
}

/// Pick the latest finished attempt before checking its evidence. A damaged attempt must
/// settle as unlistable, never disappear from the page or fall back to an older pass.
async fn pending_items(
    tx: &mut Transaction<'_, Postgres>,
    source: Uuid,
    page: i64,
) -> Result<Vec<(Pending, Option<SealedAttempt>)>, sqlx::Error> {
    sqlx::query(
        "select bp.batch_id, bp.ordinal, b.owner_id, i.contributors, c.payload,
                r.id as private_run_id, v.id as verification_id, v.attestation_sha256, v.attestation,
                v.run_id, v.environment_id, l.seq as log_seq, l.prev, l.entry_sha256,
                l.attestation_sha256 as logged_sha256, p.entry_sha256 as previous_entry
         from batch_publications bp
         join verification_batch_items i on i.batch_id = bp.batch_id and i.ordinal = bp.ordinal
         join verification_batches b on b.id = bp.batch_id
         join candidates c on c.id = i.candidate_id and c.owner_id = b.owner_id and c.visibility = 'private'
         join jobs j on j.id = i.job_id
         left join lateral (select id, verification_id, result from runs
                            where job_id = i.job_id and candidate_id = c.id and visibility = 'private'
                              and state = 'finished' and verification_id is not null
                            order by finished_at desc, id desc limit 1) r on true
         left join verifications v on v.id = r.verification_id and v.candidate_id = c.id
             and v.run_id = r.id and v.environment_id = c.payload->>'environment'
             and v.visibility = 'private' and v.runner = 'qed'
             and j.state = 'done' and r.result = 'pass' and v.result = 'pass'
         left join log_entries l on l.verification_id = v.id
         left join log_entries p on p.seq = l.seq - 1
         where bp.source_id = $1 and bp.state = 'checking_source'
           and not exists (select 1 from publication_withdrawals w
                           where w.batch_id = bp.batch_id and w.ordinal = bp.ordinal)
         order by bp.requested_at, bp.batch_id, bp.ordinal limit $2
         for update of bp skip locked",
    )
    .bind(source)
    .bind(page)
    .try_map(|row: sqlx::postgres::PgRow| {
        let item = Pending::from_row(&row)?;
        let attempt = row
            .try_get::<Option<i64>, _>("log_seq")?
            .map(|_| SealedAttempt::from_row(&row))
            .transpose()?;
        Ok((item, attempt))
    })
    .fetch_all(&mut **tx)
    .await
}

/// How many items a settle pass moved to each state.
pub type Settled = BTreeMap<&'static str, usize>;

/// Decide every item of a checked source that waits for its check, at most `page` at a time, each
/// page in a transaction of its own. Items with a withdrawal are left alone.
pub async fn settle(pool: &PgPool, source: &Source, page: i64) -> anyhow::Result<Settled> {
    let mut settled = Settled::new();
    if source.state == "refused" {
        // A refusal settles its items; this catches any it could not see. An item asked for
        // since a refusal in [`RECHECKED`] waits for the check that begins again (`begin_check`).
        let since = source
            .checked_at
            .filter(|_| source.reason.as_deref().is_some_and(rechecked));
        let n = sqlx::query(
            "update batch_publications set state = 'source_refused', reason = $2, detail = $3,
                 updated_at = now()
             where source_id = $1 and state = 'checking_source'
               and ($4::timestamptz is null or requested_at <= $4)",
        )
        .bind(source.id)
        .bind(&source.reason)
        .bind(&source.detail)
        .bind(since)
        .execute(pool)
        .await?
        .rows_affected();
        if n > 0 {
            settled.insert("source_refused", n as usize);
        }
        return Ok(settled);
    }
    if source.state != "confirmed" {
        return Ok(settled);
    }
    loop {
        let mut tx = pool.begin().await?;
        let pending = pending_items(&mut tx, source.id, page).await?;
        if pending.is_empty() {
            tx.commit().await?;
            return Ok(settled);
        }
        for (item, attempt) in pending {
            let state = settle_one(&mut tx, source, &item, attempt).await?;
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
         where batch_id = $1 and ordinal = $2 and state = 'checking_source'",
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
    attempt: Option<SealedAttempt>,
) -> anyhow::Result<&'static str> {
    let spec = &item.payload["spec"];
    // Apply the same seal, identity and log checks as the client's evidence endpoint.
    let evidence = attempt.and_then(|a| a.validate().ok());
    if evidence.is_none() {
        tracing::error!("private batch publication evidence missing or invalid");
    }
    let private_verification = evidence.as_ref().map(|e| e.verification_id);
    let attestation: Option<Attestation> =
        evidence.and_then(|e| serde_json::from_value(e.attestation).ok());
    let expected = item.payload["expected_polarity"].as_str();
    let passed = attestation.filter(|a| {
        a.claim.result == crate::run::RunResult::Pass
            && expected.is_some()
            && a.claim.polarity.as_deref() == expected
    });
    let (Some(attestation), Some(private_verification), Some(private_run)) =
        (passed, private_verification, item.private_run_id)
    else {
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
    let files = match rules::decide(spec, &attestation, &files) {
        Decision::Refused { reason, detail } => {
            set_state(tx, item, "source_refused", reason, &detail).await?;
            return Ok("source_refused");
        }
        Decision::Waiting { reason, detail } => {
            set_state(tx, item, "waiting", reason, &detail).await?;
            return Ok("waiting");
        }
        Decision::NotListable { reason, detail } => {
            set_state(tx, item, "not_listable", &reason, &detail).await?;
            return Ok("not_listable");
        }
        Decision::Publish { files } => files,
    };
    // Everything a publication writes happens in a savepoint, so that one that would list nothing
    // leaves no public row behind, and the item says why.
    let mut sp = sqlx::Connection::begin(&mut **tx).await?;
    let candidate = public_candidate(&mut sp, source, item, spec).await?;
    if candidate.withdrawn {
        sp.rollback().await?;
        set_state(
            tx,
            item,
            "not_listable",
            "withdrawn",
            "the source asked QED to withdraw these files when another client published them",
        )
        .await?;
        return Ok("not_listable");
    }
    // The candidate is published once: a later item with the same files at the same source shares
    // its public verification.
    let verification = match candidate.published {
        Some(v) => v,
        None => {
            // A public record never names a private run (ADR 0023). A run that reused a module
            // another private run compiled names that run, so it is not recorded.
            if reused_private_module(&mut sp, &attestation).await? {
                sp.rollback().await?;
                set_state(
                    tx,
                    item,
                    "not_listable",
                    "private_module_reused",
                    "its run reused a module that another private run compiled, and a public record never names a private run (ADR 0023). A run of the item that compiles its modules itself, or reuses only public ones, can be published",
                )
                .await?;
                return Ok("not_listable");
            }
            let record = publication_record(source, &attestation, files)?;
            let declarations = private_declarations(&mut sp, private_verification).await?;
            let recorded = super::record::record_with_intent(
                &mut sp,
                private_run,
                Some(CandidateInput {
                    id: candidate.id,
                    generation: candidate.generation,
                }),
                Some(candidate.project),
                &attestation,
                &declarations,
                &[],
                super::record::RecordIntent::Publication(super::record::Publication {
                    record: &record,
                    private_verification_id: private_verification,
                    source_id: source.id,
                }),
            )
            .await?;
            let target = spec["target"].as_str().unwrap_or_default();
            let theorem: Option<(String, String, Option<Uuid>)> = sqlx::query_as(
                "select status, visibility, latest_verification_id from theorems
                 where project_id = $1 and name = $2",
            )
            .bind(candidate.project)
            .bind(target)
            .fetch_optional(&mut *sp)
            .await?;
            let listed = theorem
                .as_ref()
                .is_some_and(|(status, visibility, latest)| {
                    status == "verified"
                        && visibility == "public"
                        && *latest == Some(recorded.verification_id)
                });
            if !listed {
                sp.rollback().await?;
                // A withdrawal hides the repository's theorem of that target for good: a later
                // proof of it is not listed either (ADR 0045, section 6).
                if theorem.as_ref().is_some_and(|t| t.1 == "private") {
                    set_state(
                        tx,
                        item,
                        "not_listable",
                        "withdrawn",
                        &format!("the source asked QED to withdraw this repository's theorem {target}, and QED does not list it again"),
                    )
                    .await?;
                    return Ok("not_listable");
                }
                let status = theorem
                    .filter(|t| t.2 == Some(recorded.verification_id))
                    .map(|t| t.0)
                    .unwrap_or_else(|| "unlisted".into());
                let waits = !attestation.environment.packages.is_empty() && status == "unchecked";
                let (state, reason, detail) = if waits {
                    (
                        "waiting",
                        "library_replay_required".to_string(),
                        rules::library_replay_required(&attestation.environment.id),
                    )
                } else {
                    (
                        "not_listable",
                        status.clone(),
                        format!(
                            "the run's theorem is {status} under the listing rules, and a pair lists only as verified"
                        ),
                    )
                };
                set_state(tx, item, state, &reason, &detail).await?;
                return Ok(if waits { "waiting" } else { "not_listable" });
            }
            recorded.verification_id
        }
    };
    sp.commit().await?;
    report_credit(tx, item, candidate.id).await?;
    sqlx::query(
        "update batch_publications set state = 'published', reason = null, detail = null,
             candidate_id = $3, verification_id = $4, updated_at = now()
         where batch_id = $1 and ordinal = $2 and state = 'checking_source'",
    )
    .bind(item.batch_id)
    .bind(item.ordinal)
    .bind(candidate.id)
    .bind(verification)
    .execute(&mut **tx)
    .await?;
    Ok("published")
}

/// Whether `attestation` names a module record of a verification that is not public: a build step
/// that reused a compiled module records the run that compiled it (ADR 0023).
async fn reused_private_module(
    tx: &mut Transaction<'_, Postgres>,
    attestation: &Attestation,
) -> anyhow::Result<bool> {
    let mut named = Vec::new();
    for step in &attestation.steps {
        if !step.outputs.contains_key(crate::module::REUSED_FROM) {
            continue;
        }
        match step
            .outputs
            .get(crate::module::REUSED_VERIFICATION)
            .and_then(|v| v.as_str())
            .and_then(|v| v.parse::<Uuid>().ok())
        {
            Some(id) => named.push(id),
            None => return Ok(true),
        }
    }
    if named.is_empty() {
        return Ok(false);
    }
    let public: i64 = sqlx::query_scalar(
        "select count(distinct id) from verifications where id = any($1) and visibility = 'public'",
    )
    .bind(&named)
    .fetch_one(&mut **tx)
    .await?;
    named.sort();
    named.dedup();
    Ok(public < named.len() as i64)
}

/// The record the log seals for a publication from `source`.
fn publication_record(
    source: &Source,
    attestation: &Attestation,
    files: Vec<rules::PublishedFile>,
) -> anyhow::Result<rules::PublicationRecord> {
    let missing = || anyhow::anyhow!("confirmed source {} has no licence", source.id);
    Ok(rules::PublicationRecord {
        schema: rules::RECORD_SCHEMA.into(),
        attestation_sha256: attestation.attestation_sha256.clone(),
        repository: source.repository.clone(),
        commit: source.commit.clone(),
        files,
        licence: rules::PublishedLicence {
            path: source.licence_path.clone().ok_or_else(missing)?,
            blob: source.licence_blob.clone().ok_or_else(missing)?,
            spdx: source.licence.clone().ok_or_else(missing)?,
        },
        notice: match (&source.notice_path, &source.notice_blob) {
            (Some(path), Some(blob)) => Some(rules::PublishedNotice {
                path: path.clone(),
                blob: blob.clone(),
            }),
            _ => None,
        },
        checked_at: source
            .checked_at
            .ok_or_else(|| anyhow::anyhow!("confirmed source {} has no check time", source.id))?
            .to_rfc3339_opts(chrono::SecondsFormat::Micros, true),
    })
}

/// The declarations of a private verification, as `record.rs` writes them again for its public
/// copy. A pair has one, and it is never an open statement.
async fn private_declarations(
    tx: &mut Transaction<'_, Postgres>,
    verification: Uuid,
) -> anyhow::Result<Vec<super::record::DeclarationRow>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        name: String,
        kind: String,
        module: Option<String>,
        line: Option<i32>,
        type_text: String,
        type_sha256: String,
        statement_sha256: Option<String>,
        value_sha256: Option<String>,
        axioms: Vec<String>,
        docstring: Option<String>,
        uses: Vec<String>,
    }
    let rows: Vec<Row> = sqlx::query_as(
        "select name, kind, module, line, type_text, type_sha256, statement_sha256, value_sha256,
                axioms, docstring, uses
         from declarations where verification_id = $1 order by name",
    )
    .bind(verification)
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows
        .into_iter()
        .map(|d| super::record::DeclarationRow {
            name: d.name,
            kind: d.kind,
            module: d.module,
            line: d.line,
            type_text: d.type_text,
            type_sha256: d.type_sha256,
            statement_sha256: d.statement_sha256.unwrap_or_default(),
            value_sha256: d.value_sha256,
            axioms: d.axioms,
            docstring: d.docstring,
            uses: d.uses,
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
        })
        .collect())
}

/// The public candidate of a published item.
struct PublicCandidate {
    id: Uuid,
    project: Uuid,
    generation: i64,
    /// Its public verification, when an earlier item published it.
    published: Option<Uuid>,
    /// Withdrawn at the source's request: never listed again.
    withdrawn: bool,
}

/// The public candidate of a published item, under the repository's own project, with no owner
/// and no job: its first verification is the published one. Two clients that publish the same file
/// in the same environment at the same commit share it. The candidate is locked, as recording it
/// locks it.
async fn public_candidate(
    tx: &mut Transaction<'_, Postgres>,
    source: &Source,
    item: &Pending,
    spec: &Value,
) -> anyhow::Result<PublicCandidate> {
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
    let environment = item.payload["environment"].as_str().unwrap_or_default();
    let (public, external_id) = rules::public_spec(
        spec,
        environment,
        &source.repository,
        &source.repo_key,
        &source.commit,
    )?;
    sqlx::query(
        "insert into candidates (source_id, external_id, kind, project_id, payload, state, cost_class)
         values ($1, $2, 'pair', $3, $4, 'queued', 'M')
         on conflict (source_id, external_id) do nothing",
    )
    .bind(rules::SOURCE)
    .bind(&external_id)
    .bind(project)
    .bind(json!({"environment": environment, "spec": public}))
    .execute(&mut **tx)
    .await?;
    let (id, project, generation, state): (Uuid, Uuid, i64, String) = sqlx::query_as(
        "select id, project_id, input_generation, state from candidates
         where source_id = $1 and external_id = $2 for update",
    )
    .bind(rules::SOURCE)
    .bind(&external_id)
    .fetch_one(&mut **tx)
    .await?;
    sqlx::query(
        "insert into provenance (candidate_id, source_id, claim) values ($1, $2, $3)
         on conflict (candidate_id, source_id) do nothing",
    )
    .bind(id)
    .bind(rules::SOURCE)
    .bind(json!({"repository": source.repository, "commit": source.commit, "licence": source.licence}))
    .execute(&mut **tx)
    .await?;
    let published: Option<Uuid> = sqlx::query_scalar(
        "select v.id from publication_records p join verifications v on v.id = p.verification_id
         where v.candidate_id = $1 order by p.created_at limit 1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(PublicCandidate {
        id,
        project,
        generation,
        published,
        withdrawn: state == "skipped",
    })
}

/// Each contributor the client reported for `item`, credited on the public candidate. A GitHub
/// login becomes an unclaimed identity; another provider's handle stays text.
async fn report_credit(
    tx: &mut Transaction<'_, Postgres>,
    item: &Pending,
    candidate: Uuid,
) -> anyhow::Result<()> {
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
    Ok(())
}

/// Apply every withdrawal of a source's items that is not applied yet. It waits for a settle that
/// holds the item, so that a withdrawal never misses what that settle published. When no other client's
/// publication of the same files is left, the theorem leaves the site, the public candidate is
/// skipped so that no sweep runs it again, and the candidate's copy of the source text is removed.
/// No verdict, attestation or log entry changes.
pub async fn apply_withdrawals(pool: &PgPool, source: Uuid) -> anyhow::Result<usize> {
    let mut tx = pool.begin().await?;
    let pending: Vec<(Uuid, i32, Option<Uuid>)> = sqlx::query_as(
        "select w.batch_id, w.ordinal, bp.candidate_id from publication_withdrawals w
         join batch_publications bp on bp.batch_id = w.batch_id and bp.ordinal = w.ordinal
              and bp.state <> 'source_refused'
         where bp.source_id = $1 and w.applied_at is null
         for update of w skip locked for update of bp",
    )
    .bind(source)
    .fetch_all(&mut *tx)
    .await?;
    for (batch, ordinal, candidate) in &pending {
        sqlx::query(
            "update publication_withdrawals set applied_at = now() where batch_id = $1 and ordinal = $2",
        )
        .bind(batch)
        .bind(ordinal)
        .execute(&mut *tx)
        .await?;
        let Some(candidate) = candidate else {
            continue;
        };
        // Lock the candidate first, as recording a run of it does, so that nothing lists it again
        // between the two updates.
        sqlx::query("select 1 from candidates where id = $1 for update")
            .bind(candidate)
            .execute(&mut *tx)
            .await?;
        let held: bool = sqlx::query_scalar(
            "select exists (select 1 from batch_publications bp
                            where bp.candidate_id = $1 and bp.state = 'published'
                              and not exists (select 1 from publication_withdrawals w
                                              where w.batch_id = bp.batch_id and w.ordinal = bp.ordinal))",
        )
        .bind(candidate)
        .fetch_one(&mut *tx)
        .await?;
        if held {
            continue;
        }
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
    tx.commit().await?;
    Ok(pending.len())
}

/// The work directories of source checks under way, as the reaper reads running runs: the attempt
/// of a queued source whose checking job runs. An attempt a crashed worker left is reaped once that
/// job no longer runs.
pub const CHECKS_UNDER_WAY_SQL: &str = "select s.check_id::text from publication_sources s
     join jobs j on j.id = s.check_job and j.state = 'running'
     where s.state = 'queued' and s.check_id is not null";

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
    /// Who reported it: each client's display name, once, in order.
    pub reported_by: Vec<String>,
}

/// The reported credit of a public candidate: each contributor once, with every client that
/// reported it, in a fixed order.
pub async fn credits(pool: &PgPool, candidate: Uuid) -> Result<Vec<Credit>, sqlx::Error> {
    sqlx::query_as(
        "select rc.provider, rc.handle, min(substr(a.handle, 5)) as claimed_by,
                array_agg(distinct r.display_name order by r.display_name) as reported_by
         from reported_credits rc
         join candidates c on c.id = rc.candidate_id and c.visibility = 'public'
         join identities r on r.id = rc.reported_by
         left join reported_identity_claims cl on cl.identity_id = rc.identity_id
         left join identities a on a.id = cl.account_id
         where rc.candidate_id = $1
         group by rc.provider, rc.handle
         order by rc.provider, rc.handle",
    )
    .bind(candidate)
    .fetch_all(pool)
    .await
}

/// The publication record a public verification's log entry seals, and its SHA-256: `None` for a
/// verification that is no publication.
pub async fn record_of(
    pool: &PgPool,
    verification: Uuid,
) -> Result<Option<(Value, String)>, sqlx::Error> {
    sqlx::query_as(
        "select p.record, p.record_sha256 from publication_records p
         join verifications v on v.id = p.verification_id and v.visibility = 'public'
         where p.verification_id = $1",
    )
    .bind(verification)
    .fetch_optional(pool)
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
         where bp.candidate_id = $1 and bp.state = 'published'
         order by bp.requested_at limit 1",
    )
    .bind(candidate)
    .fetch_optional(pool)
    .await
}

#[cfg(test)]
#[path = "batch_publications/tests.rs"]
pub(crate) mod tests;
