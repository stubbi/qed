//! A cache for identical inputs (ADR 0055 decision 7; ADR 0025 decision 3; docs/verification.md,
//! "Identical inputs").
//!
//! A check whose exact inputs QED already verified under the same verifier is answered from the
//! existing attestation instead of running again. The answer is a record of the asker's own (an
//! `input_cache_hits` row beside its draft) that names the verification, its attestation digest
//! and its date (`reused_from`). Nothing of the earlier run is copied, and no verdict is made.
//!
//! **The key.** [`key`] is the SHA-256 of a route's [`prefix`] and the input's digest. The prefix
//! binds everything a verdict depends on besides the input, as the worker that would run it
//! has it (`qed_worker::input_cache`): the verifier (the worker's own binary, which runs the
//! pipeline, the analysis and the seal; the verify image; the version; the policies that can
//! refuse an input; every verdict-relevant setting), the environment (its whole descriptor, so its
//! kernels with their arguments, the counted and advisory policy, each kernel's axiom policy, the
//! comparator; its images; the kernel profile; the reference table's digest; the library image's
//! `kernels_sha256` and the sealed library replay set the run rests on), and what the run is
//! asked for (a source, a course draft, a pair). The input is the revision's digest, which binds
//! its toolchain, every byte of its source and its citation, or a pair's
//! `replay_input_sha256`, which binds every challenge file, the solution and the comparison
//! (target, module, candidate and expected names, style).
//!
//! **Which verdicts answer.** Passes and fails of ordinary runs. A fault, a refusal among them,
//! never answers and is never cached. A later pass or fail of a candidate removes its earlier
//! rows, so a superseded verdict never answers, and queues a run of every draft it answered, so
//! no draft keeps it either ([`supersede`]). A lookup also reads only a candidate's latest pass or
//! fail, so a later verdict recorded without [`supersede`], by a worker of an earlier release
//! during a rollback, stops the answer too. A request for a fresh run never takes an answer, and
//! the worker's sweeps never look.
//!
//! **Who may be answered.** Only a native draft, whose result stays private to its owner, takes
//! an answer: from the owner's verifications of any visibility and from public ones. No request
//! whose result would be public reads the cache, and a draft answered from it is never published:
//! a release needs a run of the draft's own, so no public result rests on private evidence. A
//! lookup reads two scopes, the owner's and the public one, each by an exact digest of the scope
//! and the key ([`owner_scope`], [`public_scope`]), through its own index, so it never reads a row
//! of another owner's private scope. A private verdict of another account looks exactly like no
//! verdict: same statements, same plan, no row. A verdict is public when its verification is, or
//! when its draft has a release. The course's drafts belong to the course's own identity, which
//! shares them among learners as before (`learn::submit`).
//!
//! **Which verifier is current.** Each live worker publishes its prefixes ([`publish_routes`]),
//! once before it takes a job and then every 15 seconds. A draft takes an answer only while every
//! live worker names the same prefix for its route, so an answer never crosses a change of
//! verifier, environment, profile or policy: during a rollout the old and new workers disagree. A
//! worker that stopped without saying so counts as live for [`LIVE_SECS`]; its row only adds a
//! prefix, which can make the workers disagree and never makes them agree on another one.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::canonical::{self, CanonicalError};

/// The schema of the key. Raise it when what a prefix or an input binds changes.
pub const SCHEMA: &str = "qed.input-cache/v1";

/// How long a worker counts as live after it last published its routes. A worker publishes every
/// 15 seconds in a loop of its own, so this is four missed publications.
pub const LIVE_SECS: i64 = 60;

/// What a run is asked for, beside its input: part of every prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Request {
    /// A native source revision. `course` asks also for what the course's rules compare (the
    /// module graph and closure hashes, ADR 0014), so a course draft's run is a different request.
    Source { course: bool },
    /// A challenge and a solution checked against it.
    Pair,
}

/// The route a request takes on a worker: which environment it would choose depends on the
/// toolchain for a source and is named for a pair.
pub fn source_route(toolchain: &str, course: bool) -> String {
    let kind = if course { "course" } else { "source" };
    format!("{kind}:{}", toolchain.trim())
}

pub fn pair_route(environment: &str) -> String {
    format!("pair:{environment}")
}

/// The SHA-256 of what a verdict of `request` depends on besides its input, under `verifier` in
/// `environment` (both as the worker describes them).
pub fn prefix(
    verifier: &Value,
    environment: &Value,
    request: Request,
) -> Result<String, CanonicalError> {
    canonical::sha256_of(&json!({
        "schema": SCHEMA,
        "verifier": verifier,
        "environment": environment,
        "request": request,
    }))
}

/// The digest of a native revision as an input: its revision, the SHA-256 of its toolchain, its
/// whole source text and its citation (`qed_source::Revision`). QED generates the rest of the
/// project from it, with code that the verifier's digests bind.
pub fn source_input(revision_sha256: &str) -> Result<String, CanonicalError> {
    canonical::sha256_of(&json!({"kind": "source", "revision": revision_sha256}))
}

/// The digest of a pair as an input: its `replay_input_sha256` (qed-verify `PairSpec`), which binds
/// the challenge files in order, the solution, the target, its module, the candidate and expected
/// names and the style, and leaves out only the request's IDs and provenance.
pub fn pair_input(replay_input_sha256: &str) -> Result<String, CanonicalError> {
    canonical::sha256_of(&json!({"kind": "pair", "input": replay_input_sha256}))
}

/// The key of `input` under `prefix`.
pub fn key(prefix: &str, input: &str) -> Result<String, CanonicalError> {
    canonical::sha256_of(&json!({"schema": SCHEMA, "prefix": prefix, "input": input}))
}

/// The only digest under which `owner` finds its own verdicts of `key`.
pub fn owner_scope(owner: Uuid, key: &str) -> String {
    crate::sha256_hex(format!("{SCHEMA}\nowner\n{owner}\n{key}").as_bytes())
}

/// The only digest under which anyone finds a public verdict of `key`.
pub fn public_scope(key: &str) -> String {
    crate::sha256_hex(format!("{SCHEMA}\npublic\n{key}").as_bytes())
}

/// Replace the routes worker `worker` serves, as it runs now.
pub async fn publish_routes(
    pool: &PgPool,
    worker: &str,
    verifier_sha256: &str,
    routes: &BTreeMap<String, String>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into input_cache_workers (worker_id, verifier_sha256, routes, seen_at)
         values ($1, $2, $3, now())
         on conflict (worker_id) do update set verifier_sha256 = excluded.verifier_sha256,
             routes = excluded.routes, seen_at = excluded.seen_at",
    )
    .bind(worker)
    .bind(verifier_sha256)
    .bind(json!(routes))
    .execute(pool)
    .await?;
    Ok(())
}

/// Worker `worker` stopped: it serves no route.
pub async fn forget_worker(pool: &PgPool, worker: &str) -> Result<(), sqlx::Error> {
    sqlx::query("delete from input_cache_workers where worker_id = $1")
        .bind(worker)
        .execute(pool)
        .await?;
    Ok(())
}

/// The prefixes live workers name for `route`, distinct and sorted. An empty string stands for a
/// live worker that does not serve the route. Empty when no worker is live.
pub async fn live_prefixes(
    conn: &mut PgConnection,
    route: &str,
) -> Result<Vec<String>, sqlx::Error> {
    let verify = std::env::var("QED_IMAGE_VERIFY").ok();
    let worker = std::env::var("QED_IMAGE_WORKER").ok();
    let (Some(verify), Some(worker)) = (&verify, &worker) else {
        return if verify.is_none()
            && worker.is_none()
            && crate::build::BuildInfo::current().tag.is_none()
        {
            prefixes_for_pin(conn, route, None, None).await
        } else {
            Ok(vec![String::new()])
        };
    };
    let Some(tag) = worker
        .split_once("@sha256:")
        .and_then(|(image, _)| image.rsplit_once(':'))
        .map(|(_, tag)| tag)
        .filter(|tag| tag.starts_with("main-"))
    else {
        return Ok(vec![String::new()]);
    };
    prefixes_for_pin(conn, route, Some(verify), Some(tag)).await
}

async fn prefixes_for_pin(
    conn: &mut PgConnection,
    route: &str,
    expected: Option<&str>,
    worker_tag: Option<&str>,
) -> Result<Vec<String>, sqlx::Error> {
    // Keep a mismatching publisher in the set as a veto, even if it is the only one.
    // Unpinned local callers can only use unpinned local publications.
    sqlx::query_scalar(
        "select distinct case when (routes->>'@verify') is not distinct from $3::text
             and (routes->>'@worker') is not distinct from $4::text
             then coalesce(routes->>$1, '') else '' end as prefix from input_cache_workers
         where seen_at > now() - make_interval(secs => $2) order by 1",
    )
    .bind(route)
    .bind(LIVE_SECS as f64)
    .bind(expected)
    .bind(worker_tag)
    .fetch_all(conn)
    .await
    .map(|mut prefixes: Vec<String>| {
        // With deployment pins, no publisher is also a veto for a course recheck.
        if expected.is_some() && prefixes.is_empty() {
            prefixes.push(String::new());
        }
        prefixes
    })
}

/// The one prefix every live worker names for `route`, or `None` when no worker is live, one of
/// them does not serve it, or they disagree (a rollout).
pub async fn current_prefix(
    conn: &mut PgConnection,
    route: &str,
) -> Result<Option<String>, sqlx::Error> {
    let prefixes = live_prefixes(conn, route).await?;
    Ok(match prefixes.as_slice() {
        [one] if !one.is_empty() => Some(one.clone()),
        _ => None,
    })
}

/// A later pass or fail of `candidate` was recorded: its earlier verdicts answer no more, and
/// every draft they answered runs on its own, so it does not keep a verdict that is no longer
/// current (a recheck that failed, a sweep in a new environment). Says how many drafts were
/// queued. The worker calls it in the transaction that records the run, before [`record`].
pub async fn supersede(
    tx: &mut Transaction<'_, Postgres>,
    candidate: Uuid,
) -> Result<u64, sqlx::Error> {
    // The delete waits for an answer that holds one of the rows (`lookup` locks it), so the next
    // statement, which reads anew, sees that answer's draft.
    let removed: Vec<Uuid> = sqlx::query_scalar(
        "delete from input_cache where candidate_id = $1 returning verification_id",
    )
    .bind(candidate)
    .fetch_all(&mut **tx)
    .await?;
    if removed.is_empty() {
        return Ok(0);
    }
    // A draft answered from the cache has no verify job (`reused_from`); one with a job runs or
    // ran on its own already. The drafts are locked before their jobs are written, in the order
    // `native` queues a draft's own run (`native::run_again`, a fresh upload), so this and a
    // fresh request at the same moment wait for each other one way only, never both ways.
    let drafts: Vec<Uuid> = sqlx::query_scalar(
        "select c.id from input_cache_hits h join candidates c on c.id = h.candidate_id
         where h.verification_id = any($1)
           and not exists (select 1 from jobs j
                           where j.idempotency_key = 'verify:' || h.candidate_id || ':native')
         order by c.id
         for update of c",
    )
    .bind(&removed)
    .fetch_all(&mut **tx)
    .await?;
    if drafts.is_empty() {
        return Ok(0);
    }
    // A draft whose own run a fresh request queued while this waited keeps that run.
    let queued = sqlx::query(
        "with runs as (
             insert into jobs (kind, payload, idempotency_key, cost_class)
             select 'verify', jsonb_build_object('candidate', d.id, 'via', 'native'),
                    'verify:' || d.id || ':native', 'S'
             from unnest($1::uuid[]) as d(id)
             on conflict (idempotency_key) where idempotency_key is not null do nothing
             returning (payload->>'candidate')::uuid as id)
         update candidates set state = 'queued', reason = null, updated_at = now()
         where id in (select id from runs)",
    )
    .bind(&drafts)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if queued > 0 {
        tracing::info!(%candidate, drafts = queued, "a superseded verdict's drafts are queued to run");
    }
    Ok(queued)
}

/// Let `verification`, a sealed pass or fail of an ordinary QED run, answer later identical
/// inputs (`key`) of its candidate's owner, and of anyone when it is public already: a public
/// verification, or a run of a draft its owner published, whose release shows the latest verdict
/// of the draft (withdrawn after a fail). The worker calls it in the transaction that records the
/// run. Says whether a row was written: none for a fault, another runner, or a private
/// verification with no owner.
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    verification: Uuid,
    key: &str,
) -> Result<bool, sqlx::Error> {
    let row: Option<(Uuid, Option<Uuid>, bool)> = sqlx::query_as(
        "select v.candidate_id, c.owner_id,
                v.visibility = 'public'
                or exists (select 1 from native_releases l where l.candidate_id = c.id)
         from verifications v
         join candidates c on c.id = v.candidate_id
         where v.id = $1 and v.result in ('pass', 'fail') and v.runner = 'qed'",
    )
    .bind(verification)
    .fetch_optional(&mut **tx)
    .await?;
    let Some((candidate, owner, public)) = row else {
        return Ok(false);
    };
    let owner = owner.map(|owner| owner_scope(owner, key));
    let public = public.then(|| public_scope(key));
    if owner.is_none() && public.is_none() {
        return Ok(false);
    }
    let written = sqlx::query(
        "insert into input_cache
             (verification_id, candidate_id, key_sha256, owner_sha256, public_sha256, verified_at)
         select v.id, $2, $3, $4, $5, v.finished_at from verifications v where v.id = $1
         on conflict (verification_id) do nothing",
    )
    .bind(verification)
    .bind(candidate)
    .bind(key)
    .bind(owner)
    .bind(public)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(written == 1)
}

/// `verification` became public (a published draft's): anyone may now be answered from it.
pub async fn make_public(
    tx: &mut Transaction<'_, Postgres>,
    verification: Uuid,
) -> Result<(), sqlx::Error> {
    let key: Option<String> =
        sqlx::query_scalar("select key_sha256 from input_cache where verification_id = $1")
            .bind(verification)
            .fetch_optional(&mut **tx)
            .await?;
    if let Some(key) = key {
        sqlx::query("update input_cache set public_sha256 = $2 where verification_id = $1")
            .bind(verification)
            .bind(public_scope(&key))
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// The verdict that answers an identical input: the original verification, as `reused_from`
/// names it.
#[derive(Debug, Clone, PartialEq, sqlx::FromRow)]
pub struct Hit {
    pub verification_id: Uuid,
    pub key_sha256: String,
    /// `pass` or `fail`.
    pub result: String,
    pub reason: Option<String>,
    pub attestation_sha256: String,
    pub verified_at: chrono::DateTime<chrono::Utc>,
}

impl Hit {
    /// The draft's state for this verdict.
    pub fn state(&self) -> &'static str {
        if self.result == "pass" {
            "verified"
        } else {
            "failed"
        }
    }
}

/// The latest verdict of `key` that a private draft of `owner` may be answered from: the owner's
/// own, of any visibility, or a public one. Reads only those two scopes, by exact digest, and
/// locks the row it returns until the transaction ends, so a supersession waits for the answer
/// that reads it and then queues its draft ([`supersede`]).
pub async fn lookup(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    key: &str,
) -> Result<Option<Hit>, sqlx::Error> {
    sqlx::query_as(LOOKUP_SQL)
        .bind(owner_scope(owner, key))
        .bind(public_scope(key))
        .fetch_optional(&mut **tx)
        .await
}

/// [`lookup`]: the two scopes by exact digest, through their indexes, and nothing else. A row
/// answers only while its verification is its candidate's latest pass or fail, in the order the
/// release's `withdrawn` reads them: a later verdict that removed no row, as a worker of a release
/// before the cache records one during a rollback, stops it as [`supersede`] would.
const LOOKUP_SQL: &str = "select c.verification_id, c.key_sha256, v.result,
        nullif(v.attestation #>> '{claim,reason}', '') as reason, v.attestation_sha256,
        c.verified_at
 from input_cache c join verifications v on v.id = c.verification_id
 where (c.owner_sha256 = $1 or c.public_sha256 = $2)
   and v.result in ('pass', 'fail') and v.runner = 'qed'
   and not exists (select 1 from verifications l
                   where l.candidate_id = v.candidate_id and l.result in ('pass', 'fail')
                     and (l.finished_at, l.id) > (v.finished_at, v.id))
 order by c.verified_at desc, c.verification_id desc limit 1
 for share of c";

/// The verdict that answers `owner`'s draft of `revision` now, when there is one: the route's
/// prefix is known (every live worker names the same) and a verdict of the same key is in a scope
/// the owner may read ([`lookup`]).
pub async fn lookup_source(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    revision: &qed_source::Revision,
) -> Result<Option<Hit>, sqlx::Error> {
    let route = source_route(revision.toolchain(), false);
    let Some(prefix) = current_prefix(tx, &route).await? else {
        return Ok(None);
    };
    let key = source_input(revision.id())
        .and_then(|input| key(&prefix, &input))
        .map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    lookup(tx, owner, &key).await
}

/// Record that `hit` answers the new draft `candidate`, in the transaction that makes it.
pub async fn answer(
    tx: &mut Transaction<'_, Postgres>,
    candidate: Uuid,
    hit: &Hit,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "insert into input_cache_hits
             (candidate_id, verification_id, key_sha256, attestation_sha256, verified_at)
         values ($1, $2, $3, $4, $5)",
    )
    .bind(candidate)
    .bind(hit.verification_id)
    .bind(&hit.key_sha256)
    .bind(&hit.attestation_sha256)
    .bind(hit.verified_at)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Where a draft's answer came from, when an identical earlier verification gave it.
#[derive(Debug, Clone, PartialEq, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct ReusedVerification {
    /// The verification that answered the draft.
    pub verification_id: Uuid,
    /// Its sealed attestation's SHA-256.
    pub attestation_sha256: String,
    /// When that verification finished.
    pub verified_at: chrono::DateTime<chrono::Utc>,
}

/// The reused answer of draft `candidate`, while no run of its own was asked for: once a fresh
/// request, or the supersession of the verdict, queues its job, the draft answers from that run.
pub async fn reused_from(
    conn: &mut PgConnection,
    candidate: Uuid,
) -> Result<Option<ReusedVerification>, sqlx::Error> {
    sqlx::query_as(
        "select h.verification_id, h.attestation_sha256, h.verified_at from input_cache_hits h
         where h.candidate_id = $1
           and not exists (select 1 from jobs j
                           where j.idempotency_key = 'verify:' || h.candidate_id || ':native')",
    )
    .bind(candidate)
    .fetch_optional(conn)
    .await
}

/// A shared course draft is answered from its last verdict only while that verdict is the current
/// one for its exact input: every live worker names the prefix it was recorded under. Otherwise
/// its job is queued again at `priority`, as `learn::refresh_draft` does, at most once per draft
/// for each current verifier (`cache_key` in the job's payload). With no live worker nothing could
/// run it, so it answers as before; the first check after a worker is back runs it again when the
/// verifier changed.
pub async fn recheck_course_draft(
    pool: &PgPool,
    candidate: Uuid,
    revision: &qed_source::Revision,
    job_key: &str,
    priority: i32,
) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let latest: Option<Uuid> = sqlx::query_scalar(
        "select v.id from candidates c
         join lateral (select id, result from verifications
                       where candidate_id = c.id and visibility = 'private' and runner = 'qed'
                       order by finished_at desc, id desc limit 1) v on true
         where c.id = $1 and c.state in ('verified', 'failed') and v.result in ('pass', 'fail')
         for update of c",
    )
    .bind(candidate)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(latest) = latest else {
        return Ok(false);
    };
    let prefixes = live_prefixes(&mut tx, &source_route(revision.toolchain(), true)).await?;
    let agreed = matches!(prefixes.as_slice(), [one] if !one.is_empty());
    let wanted = match prefixes.as_slice() {
        [] => return Ok(false),
        [one] if !one.is_empty() => source_input(revision.id())
            .and_then(|input| key(one, &input))
            .map_err(|e| sqlx::Error::Encode(Box::new(e)))?,
        // Live workers disagree or one does not serve the route: no verifier is current.
        several => crate::sha256_hex(format!("mixed\n{}", several.join("\n")).as_bytes()),
    };
    let current: bool = sqlx::query_scalar(
        "select exists (select 1 from input_cache where verification_id = $1 and key_sha256 = $2)",
    )
    .bind(latest)
    .bind(&wanted)
    .fetch_one(&mut *tx)
    .await?;
    if current {
        return Ok(false);
    }
    // Conditional on the job's end and on the key it last asked for, so two checks sent at once
    // queue the draft once, and a run that could not be cached is not queued again and again.
    let requeued = sqlx::query(
        "update jobs set state = 'queued', attempts = 0, run_after = now(), finished_at = null,
                         locked_by = null, lease_expires_at = null, updated_at = now(),
                         priority = $3,
                         payload = payload || jsonb_build_object('course', true, 'cache_key', $2::text)
         where idempotency_key = $1 and state in ('done', 'failed')
           and (payload->>'cache_key' is distinct from $2
                or ($4 and exists (select 1 from input_cache
                    where verification_id = $5 and key_sha256 <> $2)))",
    )
    .bind(job_key)
    .bind(&wanted)
    .bind(priority)
    .bind(agreed)
    .bind(latest)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    if requeued == 1 {
        sqlx::query(
            "update candidates set state = 'queued', reason = null, updated_at = now()
             where id = $1",
        )
        .bind(candidate)
        .execute(&mut *tx)
        .await?;
        tracing::info!(%candidate, "learn: a draft verified under another verifier is queued again");
    }
    tx.commit().await?;
    Ok(requeued == 1)
}

#[cfg(test)]
mod tests;
