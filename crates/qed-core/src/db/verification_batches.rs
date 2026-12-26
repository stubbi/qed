//! Private, bounded submissions. Only operator-provisioned clients are admitted.
use chrono::{DateTime, Utc};
use qed_source::verification::{Batch, Comparison, Input, Item};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{PgPool, Row};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("a current verification client credential is required")]
    Unauthorized,
    #[error("verification batch not found")]
    Missing,
    #[error("request ID was already used with different inputs")]
    Conflict,
    #[error("the client verification quota is full")]
    Quota,
    #[error("environment is not available to this client")]
    UnsupportedEnvironment,
    /// A source item pins a toolchain no environment serves; the toolchain, trimmed.
    #[error("QED does not check {0}")]
    UnservedToolchain(String),
    #[error("source repository is not supported")]
    UnsupportedRepository,
    /// An item cannot be published: its key, then why.
    #[error("item {0} cannot be published: it {1}")]
    NotEligible(String, String),
    /// An item was already requested for publication from another source.
    #[error("item {0} was already requested for publication from {1}")]
    SourceConflict(String, String),
    /// An item has no publication to withdraw.
    #[error("item {0} has not been requested for publication")]
    NotPublished(String),
    /// A check item names an export its client did not upload (ADR 0056, Work 7).
    #[error("item {0} names an export this client did not upload")]
    ExportNotUploaded(String),
    #[error(transparent)]
    Invalid(#[from] anyhow::Error),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

impl Error {
    /// The message for the client: a refused request's whole chain, so it reads the cause
    /// ("origin of k: use an owner/repository locator") with the item it concerns. A database
    /// error's text stays on the server.
    pub fn client_message(&self) -> String {
        match self {
            Error::Invalid(e) => format!("{e:#}"),
            Error::Database(_) => "QED could not complete the request".into(),
            other => other.to_string(),
        }
    }
}

/// A client's grant: who it is and where it may run. Its limits are its account's
/// (`db::account_limits`).
#[derive(Debug, sqlx::FromRow)]
struct Client {
    owner_id: Uuid,
    environments: Vec<String>,
}

/// Items and bytes of the batches the client `$1` sent in the last hour: what its hourly limits
/// count, here and in `GET /api/v1/account/limits`.
pub(crate) const RECENT: &str = "select coalesce(sum(item_count),0)::bigint, coalesce(sum(body_bytes),0)::bigint from verification_batches where owner_id = $1 and created_at >= now() - interval '1 hour'";

/// The client `$1`'s batch items that are queued or running: what its limit in flight counts. It
/// starts from the batch jobs in flight (index `jobs_verification_batch_in_flight`, migration
/// 0459), at most the in-flight limits of the granted accounts together, and looks up each one's
/// item and batch by key. It never reads an account's finished items, so the read does not grow
/// with its history. The lateral subquery with its limit cannot be flattened, so no plan joins
/// the whole of `verification_batch_items` instead.
/// A batch export waits for admission in `verification_batch_checks`. Once admitted it starts
/// immediately, even if its job waits for room. Only non-batch checks enter the 'queued' state
/// in `export_checks`. Both counts below read partial indexes, independent of ended checks.
pub(crate) const ACTIVE: &str = "select (select count(*) from jobs j
    cross join lateral (
        select b.owner_id from verification_batch_items i
        join verification_batches b on b.id = i.batch_id
        where i.job_id = j.id
        limit 1
    ) item
    where j.state in ('queued', 'running') and j.payload->>'via' = 'verification-batch'
      and item.owner_id = $1)
    + (select count(*) from export_checks where owner_id = $1 and via = 'batch' and state = 'started')
    + (select count(*) from verification_batch_checks c join verification_batches b on b.id = c.batch_id where b.owner_id = $1 and c.settled_at is null)";

pub(super) fn token_hash(token: &str) -> Result<String, Error> {
    let valid = token
        .strip_prefix("qedv_")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
    if !valid {
        return Err(Error::Unauthorized);
    }
    Ok(crate::sha256_hex(token.as_bytes()))
}

pub async fn owner(pool: &PgPool, token: &str) -> Result<Uuid, Error> {
    sqlx::query_scalar("select c.owner_id from verification_clients c join verification_client_tokens t on t.owner_id = c.owner_id where t.token_sha256 = $1 and c.enabled and t.revoked_at is null and t.expires_at > statement_timestamp()")
        .bind(token_hash(token)?).fetch_optional(pool).await?.ok_or(Error::Unauthorized)
}

/// The client a current credential belongs to, and the environments its grant names.
pub async fn client(pool: &PgPool, token: &str) -> Result<(Uuid, Vec<String>), Error> {
    sqlx::query_as("select c.owner_id, c.environments from verification_clients c join verification_client_tokens t on t.owner_id = c.owner_id where t.token_sha256 = $1 and c.enabled and t.revoked_at is null and t.expires_at > statement_timestamp()")
        .bind(token_hash(token)?).fetch_optional(pool).await?.ok_or(Error::Unauthorized)
}

/// Map the public contract to the verifier's existing input protocol. No
/// observer assertion of an external contributor goes into the attestation.
fn spec(item: &Item, id: Uuid) -> Result<(Value, &'static str, &'static str), Error> {
    const SOURCE: &str = "verification-requests";
    Ok(match &item.input {
        Input::Source { revision } => (json!({"kind":"source","revision":revision}), "build", "S"),
        Input::Pair {
            challenge,
            solution,
            comparison,
        } => {
            let (module, target, candidates, style, theorems) = match comparison {
                Comparison::Statement {
                    module,
                    target,
                    result,
                    ..
                } => (
                    module.as_str(),
                    target.as_str(),
                    vec![result.as_str()],
                    "statement",
                    Vec::<&str>::new(),
                ),
                Comparison::SameName { module, theorems } => (
                    module.as_str(),
                    theorems
                        .first()
                        .ok_or_else(|| anyhow::anyhow!("empty comparison"))?
                        .as_str(),
                    Vec::new(),
                    "same_name",
                    theorems.iter().map(String::as_str).collect(),
                ),
            };
            (
                json!({"kind":"pair","source":SOURCE,"external_id":id.to_string(),"challenge":challenge,"solution":{"module":"QedSubmission","path":solution.path,"text":solution.text},"target":target,"target_module":module,"candidates":candidates,"style":style,"theorem_names":theorems}),
                "pair",
                "M",
            )
        }
        Input::Export(_) => {
            return Err(
                anyhow::anyhow!("a check item is recorded as a check, not a candidate").into(),
            );
        }
        Input::Project {
            repository,
            commit,
            path,
            comparators,
        } => {
            if !repository
                .strip_prefix("https://github.com/")
                .is_some_and(|path| path.split('/').count() == 2)
            {
                return Err(Error::UnsupportedRepository);
            }
            (
                json!({"kind":"project","source":SOURCE,"external_id":id.to_string(),"repo":repository,"commit":commit,"path":path,"comparators":comparators}),
                "build",
                "L",
            )
        }
    })
}

#[derive(Debug, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct ItemStatus {
    pub key: String,
    pub id: Uuid,
    pub environment: String,
    pub state: String,
    pub verdict: Option<String>,
    pub reason: Option<String>,
    pub accepted_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub latest_started_at: Option<DateTime<Utc>>,
    pub attempts: i32,
    /// Set while the item is queued because QED's cluster had no room for its run, or has room for
    /// no run: when that wait began. `reason` says what is full. A wait uses no attempt.
    pub waiting_for_room_since: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub verification_id: Option<Uuid>,
    pub attribution: String,
    pub contributors: Value,
    pub origin: Option<Value>,
    pub requested_polarity: Option<String>,
    pub polarity: Option<String>,
    pub matches_requested_claim: Option<bool>,
    /// Null until the item is requested for publication (ADR 0045).
    #[sqlx(skip)]
    pub publication: Option<super::batch_publications::Publication>,
}

#[derive(Debug, Serialize, schemars::JsonSchema)]
pub struct BatchStatus {
    pub id: Uuid,
    /// The items QED builds and checks: sources, pairs and projects.
    pub items: Vec<ItemStatus>,
    /// The items that are checks of submitted exports (`kind: "export"`, ADR 0056), in item
    /// order. Present only when the batch has some.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<super::checks::BatchCheck>,
}

/// Serialize admission and operator changes per client across replicas without
/// giving the website UPDATE privileges on client grants or credentials.
pub(super) async fn client_lock(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    owner: Uuid,
) -> Result<(), Error> {
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed:verification-client:{owner}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The client a current credential belongs to, with the client's lock taken in `tx`. The
/// credential is checked again under the lock, as `submit` does, so a revocation is never missed.
pub(super) async fn locked_owner(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    token: &str,
) -> Result<Uuid, Error> {
    const CURRENT: &str = "select t.owner_id from verification_client_tokens t join verification_clients c on c.owner_id=t.owner_id where t.token_sha256=$1 and c.enabled and t.revoked_at is null and t.expires_at > statement_timestamp()";
    let token_sha256 = token_hash(token)?;
    let owner: Uuid = sqlx::query_scalar(CURRENT)
        .bind(&token_sha256)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(Error::Unauthorized)?;
    client_lock(tx, owner).await?;
    let still: Option<Uuid> = sqlx::query_scalar(CURRENT)
        .bind(&token_sha256)
        .fetch_optional(&mut **tx)
        .await?;
    if still != Some(owner) {
        return Err(Error::Unauthorized);
    }
    Ok(owner)
}

pub async fn submit(pool: &PgPool, token: &str, batch: &Batch) -> Result<(Uuid, bool), Error> {
    // Check structure and aggregate bounds before taking a connection. Defer only
    // the owner-specific exception to the authenticated grant below.
    let extended = batch.items.iter().any(|i| matches!(&i.input,
        qed_source::verification::Input::Export(spec) if spec.fields.source.len() > qed_source::check::MAX_SOURCE_BYTES));
    batch.validate_for_owner(extended)?;
    let request_id = Uuid::parse_str(&batch.request_id).map_err(|e| anyhow::anyhow!(e))?;
    let bytes = serde_json::to_vec(batch).map_err(anyhow::Error::from)?;
    let digest = crate::sha256_hex(&bytes);
    let mut tx = pool.begin().await?;
    // Look up the owner, take the same transactional lock used by issue and
    // revoke, then recheck the credential and current grant. Retried requests
    // are looked up before charging quota.
    let token_sha256 = token_hash(token)?;
    let owner: Uuid = sqlx::query_scalar(
        "select t.owner_id from verification_client_tokens t join verification_clients c on c.owner_id=t.owner_id where t.token_sha256=$1 and c.enabled and t.revoked_at is null and t.expires_at > statement_timestamp()",
    )
    .bind(&token_sha256)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(Error::Unauthorized)?;
    client_lock(&mut tx, owner).await?;
    let client: Client = sqlx::query_as("select c.owner_id, c.environments from verification_clients c join verification_client_tokens t on t.owner_id = c.owner_id where t.token_sha256 = $1 and c.owner_id = $2 and c.enabled and t.revoked_at is null and t.expires_at > statement_timestamp()")
        .bind(&token_sha256).bind(owner).fetch_optional(&mut *tx).await?.ok_or(Error::Unauthorized)?;
    if extended
        && !crate::export_check::qualification_owner(owner, qed_source::check::FC_ENVIRONMENT)
    {
        batch.validate()?;
    }
    // A replay must not disclose an earlier batch outside the current grant.
    if batch
        .items
        .iter()
        .any(|item| !client.environments.contains(&item.environment))
    {
        return Err(Error::UnsupportedEnvironment);
    }
    if let Some(row) = sqlx::query("select id, request_sha256 from verification_batches where owner_id = $1 and request_id = $2")
        .bind(client.owner_id).bind(request_id).fetch_optional(&mut *tx).await? {
        let saved: String = row.try_get("request_sha256")?;
        if saved != digest { return Err(Error::Conflict); }
        let id = row.try_get("id")?;
        tx.commit().await?;
        return Ok((id, false));
    }
    let (recent, recent_bytes): (i64, i64) = sqlx::query_as(RECENT)
        .bind(client.owner_id)
        .fetch_one(&mut *tx)
        .await?;
    let active: i64 = sqlx::query_scalar(ACTIVE)
        .bind(client.owner_id)
        .fetch_one(&mut *tx)
        .await?;
    // The account's limits (`account_limits`): counted from the rows above, so they hold across
    // replicas, and read through the cache on the transaction's own connection.
    let limits = crate::db::account_limits::effective_with(&mut *tx, client.owner_id).await?;
    use crate::db::account_limits::Limit;
    let count = batch.items.len() as i64;
    if recent + count > limits.get(Limit::BatchItemsPerHour)
        || active + count > limits.get(Limit::BatchItemsInFlight)
        || recent_bytes + bytes.len() as i64 > limits.get(Limit::BatchBytesPerHour)
    {
        return Err(Error::Quota);
    }
    // Resolve qualified, operator-allowed environment IDs. Source revisions
    // must match their exact toolchain. The worker still checks its own image.
    for item in &batch.items {
        let pin: Option<String> =
            sqlx::query_scalar("select toolchain from environments where id = $1")
                .bind(&item.environment)
                .fetch_optional(&mut *tx)
                .await?;
        let Some(pin) = pin else {
            return Err(Error::UnsupportedEnvironment);
        };
        if let Input::Source { revision } = &item.input
            && revision.toolchain() != pin
        {
            // A toolchain no environment serves is demand (ADR 0052). Release the batch
            // transaction first; the ask is recorded on its own and the batch stays refused.
            let served: bool = sqlx::query_scalar(
                "select exists (select 1 from environments where toolchain = $1)",
            )
            .bind(revision.toolchain())
            .fetch_one(&mut *tx)
            .await?;
            if !served {
                let toolchain = revision.toolchain().trim().to_string();
                tx.rollback().await?;
                // A lost ask must not turn the refusal into a server error.
                if let Err(e) = crate::db::toolchains::record_demand(
                    pool,
                    &toolchain,
                    Some(client.owner_id),
                    "batch",
                )
                .await
                {
                    tracing::warn!(error = %e, %toolchain, "recording toolchain demand failed");
                }
                return Err(Error::UnservedToolchain(toolchain));
            }
            return Err(Error::UnsupportedEnvironment);
        }
    }
    let id: Uuid = sqlx::query_scalar("insert into verification_batches(owner_id,request_id,request_sha256,item_count,body_bytes) values ($1,$2,$3,$4,$5) returning id")
        .bind(client.owner_id).bind(request_id).bind(digest).bind(count as i32).bind(bytes.len() as i64).fetch_one(&mut *tx).await?;
    sqlx::query("insert into sources(id,name,kind) values ('verification-requests','Private verification requests','submissions') on conflict (id) do nothing")
        .execute(&mut *tx).await?;
    let mut checks = Vec::new();
    for (ordinal, item) in batch.items.iter().enumerate() {
        if let Input::Export(spec) = &item.input {
            checks.push(super::checks::BatchItem {
                ordinal: ordinal as i32,
                key: &item.key,
                environment: &item.environment,
                spec,
            });
            continue;
        }
        let candidate = Uuid::new_v4();
        let (spec, kind, class) = spec(item, candidate)?;
        let expected = match &item.input {
            Input::Pair {
                comparison: Comparison::Statement { polarity, .. },
                ..
            } => Some(polarity.as_str()),
            Input::Pair {
                comparison: Comparison::SameName { .. },
                ..
            } => Some("proof"),
            _ => None,
        };
        sqlx::query("insert into candidates(id,source_id,external_id,kind,owner_id,payload,state,visibility,cost_class) values ($1,'verification-requests',$2,$3,$4,$5,'queued','private',$6)")
            .bind(candidate).bind(candidate.to_string()).bind(kind).bind(client.owner_id)
            .bind(json!({"environment":item.environment,"spec":spec,"expected_polarity":expected})).bind(class).execute(&mut *tx).await?;
        // A statement pair may join a pair group of this account in its environment (ADR 0046).
        let group = matches!(
            &item.input,
            Input::Pair {
                comparison: Comparison::Statement { .. },
                ..
            }
        );
        let job: Uuid = sqlx::query_scalar("insert into jobs(kind,payload,idempotency_key,cost_class,priority,group_owner,group_environment) values ('verify',$1,$2,$3,120,$4,$5) returning id")
            .bind(json!({"candidate":candidate,"via":"verification-batch"}))
            .bind(format!("verify:{candidate}:batch")).bind(class)
            .bind(group.then_some(client.owner_id)).bind(group.then_some(&item.environment))
            .fetch_one(&mut *tx).await?;
        let origin = item
            .origin
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(anyhow::Error::from)?;
        sqlx::query("insert into verification_batch_items(batch_id,ordinal,client_key,candidate_id,job_id,origin,contributors) values ($1,$2,$3,$4,$5,$6,$7)")
            .bind(id).bind(ordinal as i32).bind(&item.key).bind(candidate).bind(job).bind(origin).bind(serde_json::to_value(&item.contributors).map_err(anyhow::Error::from)?).execute(&mut *tx).await?;
    }
    if let Some(key) = super::checks::record_batch(&mut tx, client.owner_id, id, &checks).await? {
        return Err(Error::ExportNotUploaded(key));
    }
    tx.commit().await?;
    Ok((id, true))
}

pub async fn status(pool: &PgPool, token: &str, id: Uuid) -> Result<BatchStatus, Error> {
    let (owner, environments) = client(pool, token).await?;
    use crate::db::jobs::{room_hold_why, room_reading, room_wait_since};
    let items: Vec<ItemStatus> = sqlx::query_as(concat!("select i.client_key as key, c.id, c.payload->>'environment' as environment,
        case when j.state in ('done','failed') then 'finished' else j.state end as state,
        case when j.state in ('done','failed') then case when j.state = 'done' and r.result in ('pass','fail') then r.result else 'fault' end end as verdict,
        coalesce(", room_hold_why!(), ", c.reason) as reason, b.created_at as accepted_at, first.started_at, first.latest_started_at, j.attempts,
        ", room_wait_since!(), " as waiting_for_room_since,
        case when j.state in ('done','failed') then j.updated_at end as finished_at,
        case when j.state in ('done','failed') then r.verification_id end as verification_id,
        case when jsonb_array_length(i.contributors) > 0 then 'reported' else 'none' end as attribution, i.contributors, i.origin,
        c.payload->>'expected_polarity' as requested_polarity,
        case when j.state in ('done','failed') then v.attestation #>> '{claim,polarity}' end as polarity,
        case when j.state = 'done' and r.result = 'pass' and c.payload->>'expected_polarity' is not null
            then coalesce(v.attestation #>> '{claim,polarity}' = c.payload->>'expected_polarity',false) end as matches_requested_claim
        from verification_batches b join verification_batch_items i on i.batch_id = b.id
        join candidates c on c.id = i.candidate_id and c.owner_id = b.owner_id and c.visibility = 'private'
        join jobs j on j.id = i.job_id
        ", room_reading!(), "
        left join lateral (select min(started_at) as started_at, max(started_at) as latest_started_at from runs where job_id = i.job_id and candidate_id = c.id and visibility = 'private') first on true
        left join lateral (select started_at, result, verification_id from runs where job_id = i.job_id and candidate_id = c.id and visibility = 'private' and state = 'finished' and verification_id is not null order by finished_at desc, id desc limit 1) r on true
        left join verifications v on v.id = r.verification_id and v.visibility = 'private'
        where b.id = $1 and b.owner_id = $2 and c.payload->>'environment' = any($3) order by i.ordinal"))
        .bind(id).bind(owner).bind(&environments).fetch_all(pool).await?;
    let checks = super::checks::of_batch(pool, owner, id, &environments).await?;
    if items.is_empty() && checks.is_empty() {
        return Err(Error::Missing);
    }
    let mut items = items;
    let mut shown = super::batch_publications::for_batch(pool, id).await?;
    for item in &mut items {
        item.publication = shown.remove(&item.key);
    }
    Ok(BatchStatus { id, items, checks })
}

#[derive(Debug, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Evidence {
    pub verification_id: Uuid,
    pub attestation_sha256: String,
    pub attestation: Value,
    /// The public log link committing to this private attempt. A client must still check
    /// the chain to a signed head under its pinned key.
    pub log_seq: i64,
    pub entry_sha256: String,
    pub prev: String,
}

#[derive(sqlx::FromRow)]
pub(super) struct SealedAttempt {
    #[sqlx(flatten)]
    evidence: Evidence,
    run_id: Uuid,
    environment_id: String,
    logged_sha256: String,
    previous_entry: Option<String>,
}

impl SealedAttempt {
    pub(super) fn validate(self) -> anyhow::Result<Evidence> {
        use crate::{attestation, log, module};
        use anyhow::{Context, ensure};
        use serde::Deserialize;

        let e = self.evidence;
        let a = attestation::Attestation::deserialize(&e.attestation)?;
        // Deserializing ignores extra fields. Never send unsealed JSON with a valid digest.
        ensure!(
            a.check_seal()
                && a.attestation_sha256 == e.attestation_sha256
                && serde_json::to_value(&a)? == e.attestation
                && a.run.run_id == self.run_id.to_string()
                && a.environment.id == self.environment_id,
            "stored verification evidence has an invalid seal or attempt"
        );
        let seq = u64::try_from(e.log_seq)?;
        let prev = if seq == 1 {
            log::GENESIS
        } else {
            self.previous_entry
                .as_deref()
                .context("missing previous log entry")?
        };
        ensure!(
            seq > 0
                && module::is_sha256(prev)
                && prev == e.prev
                && self.logged_sha256 == e.attestation_sha256
                && log::entry_sha256(seq, prev, &e.attestation_sha256) == e.entry_sha256,
            "invalid private verification log entry"
        );
        Ok(e)
    }
}

pub async fn evidence(
    pool: &PgPool,
    token: &str,
    batch: Uuid,
    item: Uuid,
) -> Result<Evidence, Error> {
    evidence_for_attempt(pool, token, batch, item, None).await
}

/// With a verification id, read that finished attempt even if its job is waiting for a retry.
/// Without one, read the latest finished attempt of a completed item, as before.
pub async fn evidence_for_attempt(
    pool: &PgPool,
    token: &str,
    batch: Uuid,
    item: Uuid,
    verification: Option<Uuid>,
) -> Result<Evidence, Error> {
    let (owner, environments) = client(pool, token).await?;
    let result: SealedAttempt = sqlx::query_as("select v.id as verification_id, v.attestation_sha256, v.attestation,
            v.run_id, v.environment_id, l.seq as log_seq, l.prev, l.entry_sha256,
            l.attestation_sha256 as logged_sha256, p.entry_sha256 as previous_entry
        from verification_batches b join verification_batch_items i on i.batch_id = b.id
        join candidates c on c.id = i.candidate_id and c.owner_id = b.owner_id and c.visibility = 'private'
        join jobs j on j.id = i.job_id and (j.state in ('done','failed') or $4::uuid is not null)
        join lateral (select id, verification_id from runs where job_id = i.job_id and candidate_id = c.id and visibility = 'private' and state = 'finished' and verification_id is not null
            and ($4::uuid is null or verification_id = $4) order by finished_at desc, id desc limit 1) r on true
        join verifications v on v.id = r.verification_id and v.candidate_id = c.id and v.visibility = 'private'
            and v.run_id = r.id and v.environment_id = c.payload->>'environment'
        join log_entries l on l.verification_id = v.id
        left join log_entries p on p.seq = l.seq - 1
        where b.id = $1 and b.owner_id = $2 and i.candidate_id = $3 and v.environment_id = any($5)")
        .bind(batch).bind(owner).bind(item).bind(verification).bind(&environments).fetch_optional(pool).await?.ok_or(Error::Missing)?;
    result.validate().map_err(|_| {
        // Never reflect untrusted stored fields in an API error or a diagnostic.
        tracing::error!("private batch evidence failed its integrity check");
        Error::Missing
    })
}

/// Operator-only grant. The environment names are explicitly selected by the operator;
/// neither the public API nor a verification client can change this allocation. The grant is
/// access; the batch limits are the account's (`db::account_limits`). A limit given here is set on
/// the account as an override, and one left out keeps what the account has.
pub struct Grant<'a> {
    pub owner: Uuid,
    pub environments: &'a [String],
    pub items_per_hour: Option<i64>,
    pub in_flight: Option<i64>,
    pub bytes_per_hour: Option<i64>,
    /// Who issues the grant, kept with any limit it sets (`account_limit_changes`).
    pub by: &'a str,
}

impl From<crate::db::account_limits::Error> for Error {
    fn from(e: crate::db::account_limits::Error) -> Error {
        match e {
            crate::db::account_limits::Error::Database(e) => Error::Database(e),
            other => Error::Invalid(anyhow::anyhow!(other)),
        }
    }
}

pub async fn issue(
    pool: &PgPool,
    grant: Grant<'_>,
    token_sha256: &str,
) -> Result<(Uuid, DateTime<Utc>), Error> {
    use crate::db::account_limits::{self as limits, Change, Limit, Target};
    let mut tx = pool.begin().await?;
    client_lock(&mut tx, grant.owner).await?;
    for env in grant.environments {
        let exists: bool =
            sqlx::query_scalar("select exists (select 1 from environments where id=$1)")
                .bind(env)
                .fetch_one(&mut *tx)
                .await?;
        if !exists {
            return Err(Error::UnsupportedEnvironment);
        }
    }
    let values: Vec<(Limit, i64)> = [
        (Limit::BatchItemsPerHour, grant.items_per_hour),
        (Limit::BatchItemsInFlight, grant.in_flight),
        (Limit::BatchBytesPerHour, grant.bytes_per_hour),
    ]
    .into_iter()
    .filter_map(|(l, v)| v.map(|v| (l, v)))
    .collect();
    if !values.is_empty() {
        let change = Change {
            values,
            ..Change::default()
        };
        let target = Target::Account {
            id: grant.owner,
            handle: None,
        };
        limits::set_in(&mut tx, &target, &change, grant.by).await?;
    }
    // The grant's own limit columns are read by no current code: they get the account's limits
    // (`account_limits::mirror_clients`), for a replica on older code during a rollout.
    sqlx::query("insert into verification_clients(owner_id,environments,items_per_hour,in_flight,bytes_per_hour,enabled) values($1,$2,0,0,0,true)
        on conflict(owner_id) do update set environments=excluded.environments,enabled=true")
        .bind(grant.owner).bind(grant.environments)
        .execute(&mut *tx).await?;
    limits::mirror_clients(&mut tx, Some(grant.owner)).await?;
    let issued = sqlx::query_as("insert into verification_client_tokens(owner_id,token_sha256,expires_at) values($1,$2,clock_timestamp()+interval '30 days') returning id,expires_at")
        .bind(grant.owner).bind(token_sha256).fetch_one(&mut *tx).await?;
    tx.commit().await?;
    Ok(issued)
}

pub async fn revoke(pool: &PgPool, id: Uuid) -> Result<bool, Error> {
    let mut tx = pool.begin().await?;
    let owner: Option<Uuid> =
        sqlx::query_scalar("select owner_id from verification_client_tokens where id=$1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(owner) = owner else {
        return Ok(false);
    };
    client_lock(&mut tx, owner).await?;
    let changed = sqlx::query(
        "update verification_client_tokens set revoked_at=clock_timestamp() where id=$1 and owner_id=$2 and revoked_at is null",
    )
    .bind(id)
    .bind(owner)
    .execute(&mut *tx)
    .await?
    .rows_affected() == 1;
    tx.commit().await?;
    Ok(changed)
}

/// Operator-only: give the queued jobs of one batch `priority` (lower runs first, and a batch
/// item is queued at 120). Running and ended jobs keep theirs; a job of the batch queued again
/// later keeps the new one. Returns how many jobs changed. A qualification cohort uses it to run
/// ahead of a backlog of its own class (ADR 0047). It changes when a run starts, never a verdict.
pub async fn set_queued_priority(pool: &PgPool, batch: Uuid, priority: i32) -> Result<u64, Error> {
    Ok(sqlx::query(
        "update jobs j set priority = $2, updated_at = now()
         from verification_batch_items i
         where i.batch_id = $1 and j.id = i.job_id and j.state = 'queued'",
    )
    .bind(batch)
    .bind(priority)
    .execute(pool)
    .await?
    .rows_affected())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Batches of `owner` whose `per_batch` items each have a job in `state`, as `submit` makes them.
    async fn items(
        pool: &PgPool,
        owner: Uuid,
        batches: i32,
        per_batch: i32,
        state: &str,
    ) -> anyhow::Result<()> {
        sqlx::query(
            "with b as (
                 insert into verification_batches
                     (owner_id, request_id, request_sha256, item_count, body_bytes, created_at)
                 select $1, gen_random_uuid(), repeat('a', 64), $3, 1000, now() - interval '2 days'
                 from generate_series(1, $2)
                 returning id
             ), slots as materialized (
                 select b.id as batch_id, o as ordinal, gen_random_uuid() as candidate,
                        gen_random_uuid() as job
                 from b cross join generate_series(0, $3 - 1) o
             ), c as (
                 insert into candidates
                     (id, source_id, external_id, kind, owner_id, state, visibility, cost_class)
                 select candidate, 'verification-requests', candidate::text, 'pair', $1,
                        case when $4 = 'done' then 'verified' else 'queued' end, 'private', 'S'
                 from slots
             ), j as (
                 insert into jobs (id, kind, state, payload, cost_class, priority, locked_by,
                                   lease_expires_at)
                 select job, 'verify', $4,
                        jsonb_build_object('candidate', candidate, 'via', 'verification-batch'),
                        'S', 120,
                        case when $4 = 'running' then 'w' end,
                        case when $4 = 'running' then now() + interval '1 hour' end
                 from slots
             )
             insert into verification_batch_items (batch_id, ordinal, client_key, candidate_id, job_id)
             select batch_id, ordinal, 'k' || ordinal, candidate, job from slots",
        )
        .bind(owner)
        .bind(batches)
        .bind(per_batch)
        .bind(state)
        .execute(pool)
        .await?;
        Ok(())
    }

    /// Shared blocks `ACTIVE` reads for `owner`, and its plan.
    async fn active_blocks(pool: &PgPool, owner: Uuid) -> anyhow::Result<(u64, String)> {
        let plan: Value =
            sqlx::query_scalar(&format!("explain (analyze, buffers, format json) {ACTIVE}"))
                .bind(owner)
                .fetch_one(pool)
                .await?;
        let root = &plan[0]["Plan"];
        let blocks = root["Shared Hit Blocks"].as_u64().unwrap_or(0)
            + root["Shared Read Blocks"].as_u64().unwrap_or(0);
        Ok((blocks, plan.to_string()))
    }

    /// The limit in flight counts an account's batch items whose jobs are queued or running. With
    /// 100,000 finished items of its own and 100,000 queued jobs of other kinds, the count reads
    /// only the batch jobs in flight: a benchmark of 66,260 items does not slow its own batches.
    #[tokio::test]
    async fn the_count_in_flight_does_not_read_an_accounts_history() -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            return Ok(());
        };
        sqlx::query("insert into sources(id,name,kind) values ('verification-requests','Private verification requests','submissions') on conflict (id) do nothing")
            .execute(&pool)
            .await?;
        let mut owners = Vec::new();
        for handle in ["qed:bench", "qed:run"] {
            let id: Uuid = sqlx::query_scalar(
                "insert into identities(kind,handle,display_name) values ('person',$1,$1) returning id",
            )
            .bind(handle)
            .fetch_one(&pool)
            .await?;
            sqlx::query(
                "insert into verification_clients
                     (owner_id, environments, items_per_hour, in_flight, bytes_per_hour, enabled)
                 values ($1, array['test'], 10000, 10000, 1073741824, true)",
            )
            .bind(id)
            .execute(&pool)
            .await?;
            owners.push(id);
        }
        let (bench, run) = (owners[0], owners[1]);
        // In flight: 40 queued and 10 running items of the benchmark, 30 queued of the other.
        items(&pool, bench, 1, 40, "queued").await?;
        items(&pool, bench, 1, 10, "running").await?;
        items(&pool, run, 1, 30, "queued").await?;
        sqlx::query("analyze jobs, candidates, verification_batches, verification_batch_items")
            .execute(&pool)
            .await?;
        let (before, _) = active_blocks(&pool, bench).await?;
        // The history: 100,000 finished items of the benchmark, and a registry backlog of 100,000
        // queued verify jobs that are no batch's.
        items(&pool, bench, 1000, 100, "done").await?;
        sqlx::query(
            "insert into jobs (kind, state, cost_class, payload)
             select 'verify', 'queued', 'S', jsonb_build_object('candidate', gen_random_uuid())
             from generate_series(1, 100000)",
        )
        .execute(&pool)
        .await?;
        sqlx::query("analyze jobs, candidates, verification_batches, verification_batch_items")
            .execute(&pool)
            .await?;

        // The same answer as the statement it replaces, which joined the whole history.
        let old = "select count(*) from verification_batch_items i join verification_batches b on b.id = i.batch_id join jobs j on j.id = i.job_id where b.owner_id = $1 and j.state in ('queued','running')";
        for (owner, in_flight) in [(bench, 50), (run, 30)] {
            let new: i64 = sqlx::query_scalar(ACTIVE)
                .bind(owner)
                .fetch_one(&pool)
                .await?;
            let was: i64 = sqlx::query_scalar(old).bind(owner).fetch_one(&pool).await?;
            assert_eq!((new, was), (in_flight, in_flight));
        }

        let (after, plan) = active_blocks(&pool, bench).await?;
        let old_plan: Value =
            sqlx::query_scalar(&format!("explain (analyze, buffers, format json) {old}"))
                .bind(bench)
                .fetch_one(&pool)
                .await?;
        let old_blocks = old_plan[0]["Plan"]["Shared Hit Blocks"]
            .as_u64()
            .unwrap_or(0)
            + old_plan[0]["Plan"]["Shared Read Blocks"]
                .as_u64()
                .unwrap_or(0);
        eprintln!(
            "batch items in flight: {before} shared blocks with 80 items in flight and no history, \
             {after} with 100,000 finished items and 100,000 other queued jobs; \
             the statement before 0459 read {old_blocks}"
        );
        assert!(plan.contains("jobs_verification_batch_in_flight"), "{plan}");
        // 80 batch items in flight, a few index pages each: the history adds only index depth.
        assert!(after < 2000, "{after} shared blocks: {plan}");
        assert!(
            after < before + 800,
            "{before} -> {after} shared blocks: {plan}"
        );

        // The account also has 20,000 ended exports and one active batch export. The other
        // account's active REST checks distinguish the batch index from all started checks.
        // Give every started check its own job, as admission does. A single repeated job ID
        // compresses into a tiny index and rewards scanning every other account's active work.
        sqlx::query(
            "insert into environments(id, toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "with slots as (
                 select n, case when n <= 0 then gen_random_uuid() end as job_id
                 from generate_series(-3000,20000) n
             ), jobs_created as (
                 insert into jobs(id, kind, state, cost_class, payload)
                 select job_id, 'export_check', 'queued', 'S', '{}' from slots where job_id is not null
             )
             insert into export_checks(owner_id, environment_id, request, export_sha256,
                     via, kernel_time, visibility, state, path, job_id, outcome, ended_at)
             select case when n < 0 then $2 else $1 end, 'test', '{}', repeat('a',64),
                    case when n < 0 then 'rest' else 'batch' end, 'check', 'private',
                    case when n <= 0 then 'started' else 'ended' end, 'batch',
                    job_id,
                    case when n > 0 then 'pass' end, case when n > 0 then now() end
             from slots",
        )
        .bind(bench)
        .bind(run)
        .execute(&pool)
        .await?;
        sqlx::query("analyze export_checks").execute(&pool).await?;
        let count: i64 = sqlx::query_scalar(ACTIVE)
            .bind(bench)
            .fetch_one(&pool)
            .await?;
        assert_eq!(count, 51);
        let (with_exports, plan) = active_blocks(&pool, bench).await?;
        assert!(plan.contains("export_checks_batch_started"), "{plan}");
        assert!(
            with_exports < after + 100,
            "{after} -> {with_exports} shared blocks: {plan}"
        );
        Ok(())
    }

    fn batch() -> Batch {
        serde_json::from_value(json!({"schema":"qed.verification-batch/v1","request_id":"2e5b7247-030f-435a-8b56-3641e59461b0","items":[{
            "key":"example","environment":"test","input":{"kind":"pair",
            "challenge":[{"module":"Stmt","path":"Stmt.lean","text":"theorem main : True := sorry"}],
            "solution":{"path":"Proof.lean","text":"import Stmt\ntheorem solution : True := True.intro"},
            "comparison":{"kind":"statement","module":"Stmt","target":"main","result":"solution","polarity":"proof"}},
            "origin":{"kind":"github_pull_request","repository":"owner/repo","number":1,"head":"a".repeat(40),"path":"Proof.lean"},"contributors":[{"provider":"github","handle":"alice"}]}]})).unwrap()
    }

    #[tokio::test]
    async fn production_roles_can_submit_and_revoke_without_editing_client_grants() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('person','benchmark-role','Benchmark') returning id"
        ).fetch_one(&pool).await.unwrap();
        let worker = crate::db::roles::as_role(&pool, "qed_worker_access").await;
        let web = crate::db::roles::as_role(&pool, "qed_web_access").await;
        let token = format!("qedv_{}", "a".repeat(64));
        let (token_id, _) = issue(
            &worker,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(2),
                in_flight: Some(1),
                bytes_per_hour: Some(100000),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        // A rollout with a live pilot token must be refused. The migration
        // is transactional; no old and new lock implementations may overlap.
        let mut transition = pool.begin().await.unwrap();
        let error = sqlx::raw_sql(include_str!(
            "../../../../migrations/0402_verification_batch_roles.sql"
        ))
        .execute(&mut *transition)
        .await
        .unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("P0001")
        );
        transition.rollback().await.unwrap();
        let request = batch();
        let (a, b) = tokio::join!(
            submit(&web, &token, &request),
            submit(&web, &token, &request)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a.0, b.0);
        assert_ne!(a.1, b.1);
        assert_eq!(status(&web, &token, a.0).await.unwrap().items.len(), 1);
        for forbidden in [
            "update verification_clients set items_per_hour=10000",
            // Nor raise an account's limits.
            "update account_limits set batch_items_per_hour=100000",
            "insert into account_limits(account_id) select id from identities",
            "update limit_plans set batch_items_per_hour=100000",
            "delete from account_limit_changes",
            "update verification_client_tokens set revoked_at=null",
            "delete from verification_batches",
            "update verification_batch_items set contributors='[]'",
        ] {
            let error = sqlx::query(forbidden).execute(&web).await.unwrap_err();
            assert_eq!(
                error.as_database_error().unwrap().code().as_deref(),
                Some("42501")
            );
        }
        assert!(revoke(&worker, token_id).await.unwrap());
        assert!(matches!(
            submit(&web, &token, &request).await,
            Err(Error::Unauthorized)
        ));
        assert!(matches!(
            status(&web, &token, a.0).await,
            Err(Error::Unauthorized)
        ));
    }

    #[tokio::test]
    async fn private_batches_are_atomic_idempotent_and_quota_bound() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let mut tokens = Vec::new();
        for n in 0..2 {
            let owner: Uuid = sqlx::query_scalar("insert into identities(kind,handle,display_name) values ('person',$1,$1) returning id").bind(format!("observer-{n}")).fetch_one(&pool).await.unwrap();
            let token = format!(
                "qedv_{}",
                if n == 0 {
                    "a".repeat(64)
                } else {
                    "b".repeat(64)
                }
            );
            issue(
                &pool,
                Grant {
                    owner,
                    environments: &["test".into()],
                    items_per_hour: Some(1),
                    in_flight: Some(1),
                    bytes_per_hour: Some(100000),
                    by: "test",
                },
                &crate::sha256_hex(token.as_bytes()),
            )
            .await
            .unwrap();
            tokens.push(token);
        }
        let request = batch();
        let (a, b) = tokio::join!(
            submit(&pool, &tokens[0], &request),
            submit(&pool, &tokens[0], &request)
        );
        let a = a.unwrap();
        let b = b.unwrap();
        assert_eq!(a.0, b.0);
        assert_ne!(a.1, b.1);
        let status = status(&pool, &tokens[0], a.0).await.unwrap();
        assert_eq!(status.items.len(), 1);
        assert_eq!(status.items[0].state, "queued");
        assert_eq!(status.items[0].attribution, "reported");
        assert_eq!(status.items[0].contributors[0]["handle"], "alice");
        assert!(matches!(
            super::status(&pool, &tokens[1], a.0).await,
            Err(Error::Missing)
        ));
        assert!(matches!(
            evidence(&pool, &tokens[1], a.0, status.items[0].id).await,
            Err(Error::Missing)
        ));
        assert!(matches!(
            super::status(&pool, "qed_invalid", a.0).await,
            Err(Error::Unauthorized)
        ));
        let mut changed = request.clone();
        changed.items[0].key = "different".into();
        assert!(matches!(
            submit(&pool, &tokens[0], &changed).await,
            Err(Error::Conflict)
        ));
        changed.request_id = "3e5b7247-030f-435a-8b56-3641e59461b0".into();
        assert!(matches!(
            submit(&pool, &tokens[0], &changed).await,
            Err(Error::Quota)
        ));
        let total: i64 = sqlx::query_scalar("select count(*) from verification_batch_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(total, 1);
        let candidate = status.items[0].id;
        let job: Uuid =
            sqlx::query_scalar("select job_id from verification_batch_items where candidate_id=$1")
                .bind(candidate)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(status.items[0].waiting_for_room_since, None);
        // While the quotas leave room for no run, the item says so; when the room comes back, it no
        // longer does.
        let all: Vec<String> = ["S", "M", "L", "XL"].map(String::from).into();
        crate::db::jobs::note_room(&pool, &all, Some("full"), 25.0)
            .await
            .unwrap();
        let held = super::status(&pool, &tokens[0], a.0).await.unwrap();
        assert!(held.items[0].waiting_for_room_since.is_some());
        assert_eq!(
            held.items[0].reason.as_deref(),
            Some("waiting for room in QED's cluster: full")
        );
        crate::db::jobs::note_room(&pool, &all, None, 25.0)
            .await
            .unwrap();
        let back = super::status(&pool, &tokens[0], a.0).await.unwrap();
        assert_eq!(back.items[0].waiting_for_room_since, None);
        assert_eq!(back.items[0].reason, None);
        // A run the cluster had no room for leaves the item queued, says since when it waits and
        // why, and uses no attempt.
        let classes: Vec<String> = ["S", "M", "L", "XL"].map(String::from).into();
        crate::db::jobs::claim(&pool, "w", &["verify".to_string()], &classes, 60)
            .await
            .unwrap()
            .unwrap();
        crate::db::jobs::wait_for_room(&pool, job, "w", "exceeded quota: qed-verify", 0, 3600)
            .await
            .unwrap()
            .unwrap();
        let waiting = super::status(&pool, &tokens[0], a.0).await.unwrap();
        let item = &waiting.items[0];
        assert_eq!((item.state.as_str(), item.attempts), ("queued", 0));
        assert!(item.waiting_for_room_since.is_some());
        assert_eq!(
            item.reason.as_deref(),
            Some("waiting for room in QED's cluster: exceeded quota: qed-verify")
        );
        let run = Uuid::new_v4();
        crate::db::runs::create_run(
            &pool,
            run,
            Some(candidate),
            Some(job),
            "pair",
            "qed",
            "test",
        )
        .await
        .unwrap();
        let mut att = crate::attestation::tests::sample();
        att.environment.id = "test".into();
        att.run.run_id = run.to_string();
        att.claim.polarity = Some("disproof".into());
        let att = att.seal().unwrap();
        let mut tx = pool.begin().await.unwrap();
        let result = crate::db::record::record(
            &mut tx,
            run,
            Some(crate::db::registry::CandidateInput::initial(candidate)),
            None,
            &att,
            &[],
            &[],
        )
        .await
        .unwrap();
        sqlx::query("update jobs set state='done',attempts=1,updated_at=now() where id=$1")
            .bind(job)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        // A late abandoned attempt must not hide the finished result of this job.
        let late = Uuid::new_v4();
        crate::db::runs::create_run(
            &pool,
            late,
            Some(candidate),
            Some(job),
            "pair",
            "qed",
            "test",
        )
        .await
        .unwrap();
        sqlx::query(
            "update runs set state='abandoned',started_at=now()+interval '1 second' where id=$1",
        )
        .bind(late)
        .execute(&pool)
        .await
        .unwrap();
        let finished = super::status(&pool, &tokens[0], a.0).await.unwrap();
        let item = &finished.items[0];
        assert_eq!(
            item.waiting_for_room_since, None,
            "a finished item waits for nothing"
        );
        assert_eq!(item.verdict.as_deref(), Some("pass"));
        assert_eq!(item.polarity.as_deref(), Some("disproof"));
        assert_eq!(item.matches_requested_claim, Some(false));
        assert_eq!(item.verification_id, Some(result.verification_id));
        let sealed = evidence(&pool, &tokens[0], a.0, candidate).await.unwrap();
        assert_eq!(sealed.verification_id, result.verification_id);
        assert_eq!(sealed.attestation_sha256, att.attestation_sha256);
        assert_eq!(
            sealed.entry_sha256,
            crate::log::entry_sha256(sealed.log_seq as u64, &sealed.prev, &att.attestation_sha256)
        );
        sqlx::query(
            "update verification_clients set environments = array['other'] where owner_id = $1",
        )
        .bind(super::owner(&pool, &tokens[0]).await.unwrap())
        .execute(&pool)
        .await
        .unwrap();
        assert!(matches!(
            super::status(&pool, &tokens[0], a.0).await,
            Err(Error::Missing)
        ));
        assert!(matches!(
            evidence(&pool, &tokens[0], a.0, candidate).await,
            Err(Error::Missing)
        ));
    }

    #[test]
    fn only_a_sealed_attempt_and_its_own_intact_link_are_returned() {
        let run_id = Uuid::new_v4();
        let mut a = crate::attestation::tests::sample();
        a.run.run_id = run_id.to_string();
        let a = a.seal().unwrap();
        let link = |seq: i64| {
            let prev = if seq == 1 {
                crate::log::GENESIS.to_owned()
            } else {
                "a".repeat(64)
            };
            SealedAttempt {
                run_id,
                environment_id: a.environment.id.clone(),
                logged_sha256: a.attestation_sha256.clone(),
                previous_entry: (seq > 1).then(|| prev.clone()),
                evidence: Evidence {
                    verification_id: Uuid::new_v4(),
                    attestation_sha256: a.attestation_sha256.clone(),
                    attestation: serde_json::to_value(&a).unwrap(),
                    log_seq: seq,
                    entry_sha256: crate::log::entry_sha256(
                        seq as u64,
                        &prev,
                        &a.attestation_sha256,
                    ),
                    prev,
                },
            }
        };
        assert!(link(1).validate().is_ok());
        assert!(link(2).validate().is_ok());
        let mut row = link(1);
        row.evidence.attestation["extra"] = json!(true);
        assert!(row.validate().is_err());
        let mut row = link(2);
        row.previous_entry = None;
        assert!(row.validate().is_err());
        let mut row = link(2);
        row.previous_entry = Some("b".repeat(64));
        assert!(row.validate().is_err());
        let mut row = link(2);
        row.logged_sha256 = "c".repeat(64);
        assert!(row.validate().is_err());
        let mut row = link(2);
        row.evidence.entry_sha256 = "d".repeat(64);
        assert!(row.validate().is_err());
        let mut row = link(2);
        row.run_id = Uuid::new_v4();
        assert!(row.validate().is_err());
    }

    /// The batch quota is the account's (`account_limits`), not the grant's old columns, and a
    /// grant that gives no limit keeps what the account has.
    #[tokio::test]
    async fn the_batch_quota_is_the_accounts_limit() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('agent','qed:bench','Bench') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        use crate::db::account_limits::{self as limits, Change, Limit, Target};
        limits::set(
            &pool,
            &Target::Account {
                id: owner,
                handle: None,
            },
            &Change {
                values: vec![(Limit::BatchItemsPerHour, 1)],
                ..Change::default()
            },
            "test",
        )
        .await
        .unwrap();
        let token = format!("qedv_{}", "e".repeat(64));
        issue(
            &pool,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: None,
                in_flight: None,
                bytes_per_hour: None,
                by: "",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        // The grant kept the account's limit, and its own column says the same for older code.
        let mirrored: i32 =
            sqlx::query_scalar("select items_per_hour from verification_clients where owner_id=$1")
                .bind(owner)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(mirrored, 1);
        assert_eq!(
            limits::load(&pool, owner)
                .await
                .unwrap()
                .get(Limit::BatchItemsPerHour),
            1
        );
        // A column nothing reads any more does not raise it.
        sqlx::query("update verification_clients set items_per_hour=10000 where owner_id=$1")
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
        submit(&pool, &token, &batch()).await.unwrap();
        let mut second = batch();
        second.request_id = "3e5b7247-030f-435a-8b56-3641e59461b0".into();
        second.items[0].key = "second".into();
        assert!(matches!(
            submit(&pool, &token, &second).await,
            Err(Error::Quota)
        ));
        // A grant that sets a limit with nobody named refuses before anything changes.
        assert!(matches!(
            issue(
                &pool,
                Grant {
                    owner,
                    environments: &["test".into()],
                    items_per_hour: Some(5),
                    in_flight: None,
                    bytes_per_hour: None,
                    by: " ",
                },
                &crate::sha256_hex(format!("qedv_{}", "f".repeat(64)).as_bytes()),
            )
            .await,
            Err(Error::Invalid(_))
        ));
        assert_eq!(
            limits::load(&pool, owner)
                .await
                .unwrap()
                .get(Limit::BatchItemsPerHour),
            1
        );
    }

    #[tokio::test]
    async fn a_refused_source_toolchain_is_counted_without_a_batch() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0'),
                    ('old','leanprover/lean4:v4.30.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar("insert into identities(kind,handle,display_name) values ('person','asker','asker') returning id").fetch_one(&pool).await.unwrap();
        let token = format!("qedv_{}", "c".repeat(64));
        issue(
            &pool,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(5),
                in_flight: Some(5),
                bytes_per_hour: Some(100000),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        let source = |toolchain: &str| -> Batch {
            let revision = qed_source::Revision::new(
                toolchain.into(),
                "theorem t : True := trivial".into(),
                None,
            )
            .unwrap();
            serde_json::from_value(json!({"schema":"qed.verification-batch/v1",
                "request_id":"2e5b7247-030f-435a-8b56-3641e59461b0","items":[{
                "key":"k","environment":"test","input":{"kind":"source","revision":revision},
                "origin":{"kind":"github_pull_request","repository":"owner/repo","number":1,"head":"a".repeat(40),"path":"A.lean"},
                "contributors":[{"provider":"github","handle":"alice"}]}]}))
            .unwrap()
        };
        // Served by another environment: refused as before, and not demand.
        assert!(matches!(
            submit(&pool, &token, &source("leanprover/lean4:v4.30.0")).await,
            Err(Error::UnsupportedEnvironment)
        ));
        let none: i64 = sqlx::query_scalar("select count(*) from toolchain_demand")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(none, 0);
        // Served by none: refused, counted once per account, and no batch exists.
        for _ in 0..2 {
            assert!(matches!(
                submit(&pool, &token, &source("leanprover/lean4:v4.99.0")).await,
                Err(Error::UnservedToolchain(t)) if t == "leanprover/lean4:v4.99.0"
            ));
        }
        let rows: Vec<(String, Option<Uuid>, String)> =
            sqlx::query_as("select toolchain, account_id, via from toolchain_demand")
                .fetch_all(&pool)
                .await
                .unwrap();
        assert_eq!(
            rows,
            [(
                "leanprover/lean4:v4.99.0".into(),
                Some(owner),
                "batch".into()
            )]
        );
        let batches: i64 = sqlx::query_scalar("select count(*) from verification_batches")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(batches, 0);
        // The quota counters read these rows, so a refusal spends none of the client's allowance.
        let items: i64 = sqlx::query_scalar("select count(*) from verification_batch_items")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(items, 0);
    }

    /// A statement pair's job carries its account and environment, the key a pair group claims
    /// by (ADR 0046); a same-name pair's job carries none.
    #[tokio::test]
    async fn only_a_statement_pair_gets_a_group_key() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('person','groups','Groups') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let token = format!("qedv_{}", "d".repeat(64));
        issue(
            &pool,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(10),
                in_flight: Some(10),
                bytes_per_hour: Some(1_000_000),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        let statement = submit(&pool, &token, &batch()).await.unwrap().0;
        let mut named = batch();
        named.request_id = "5e5b7247-030f-435a-8b56-3641e59461b0".into();
        let mut value = serde_json::to_value(&named).unwrap();
        value["items"][0]["input"]["comparison"] =
            json!({"kind": "same_name", "module": "Stmt", "theorems": ["main"]});
        let named: Batch = serde_json::from_value(value).unwrap();
        let named = submit(&pool, &token, &named).await.unwrap().0;
        let key = |batch: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Option<Uuid>, Option<String>)>(
                    "select j.group_owner, j.group_environment from jobs j
                     join verification_batch_items i on i.job_id = j.id where i.batch_id = $1",
                )
                .bind(batch)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(key(statement).await, (Some(owner), Some("test".into())));
        assert_eq!(key(named).await, (None, None));
    }

    #[tokio::test]
    async fn an_operator_moves_the_queued_jobs_of_one_batch_ahead() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        sqlx::query(
            "insert into environments(id,toolchain) values ('test','leanprover/lean4:v4.36.0')",
        )
        .execute(&pool)
        .await
        .unwrap();
        let owner: Uuid = sqlx::query_scalar(
            "insert into identities(kind,handle,display_name) values ('person','cohort','Cohort') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let token = format!("qedv_{}", "c".repeat(64));
        issue(
            &pool,
            Grant {
                owner,
                environments: &["test".into()],
                items_per_hour: Some(10),
                in_flight: Some(10),
                bytes_per_hour: Some(1_000_000),
                by: "test",
            },
            &crate::sha256_hex(token.as_bytes()),
        )
        .await
        .unwrap();
        // The backlog first, then the cohort, each one item in class M at the batch priority.
        let backlog = submit(&pool, &token, &batch()).await.unwrap().0;
        let mut later = batch();
        later.request_id = "4e5b7247-030f-435a-8b56-3641e59461b0".into();
        let cohort = submit(&pool, &token, &later).await.unwrap().0;
        let job = |batch: Uuid| {
            let pool = pool.clone();
            async move {
                sqlx::query_as::<_, (Uuid, i32)>(
                    "select j.id, j.priority from jobs j join verification_batch_items i on i.job_id = j.id where i.batch_id = $1",
                )
                .bind(batch)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let (backlog_job, before) = job(backlog).await;
        let (cohort_job, _) = job(cohort).await;
        assert_eq!(before, 120);
        // The production worker's credentials can do it.
        let worker = crate::db::roles::as_role(&pool, "qed_worker_access").await;
        assert_eq!(set_queued_priority(&worker, cohort, 110).await.unwrap(), 1);
        assert_eq!(job(cohort).await.1, 110);
        assert_eq!(
            job(backlog).await.1,
            120,
            "another batch keeps its priority"
        );
        let classes: Vec<String> = ["S", "M", "L", "XL"].map(String::from).into();
        let kinds = ["verify".to_string()];
        let first = crate::db::jobs::claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            first.id, cohort_job,
            "the cohort runs ahead of the older backlog"
        );
        // A running job keeps its priority, and an unknown batch changes nothing.
        assert_eq!(set_queued_priority(&worker, cohort, 50).await.unwrap(), 0);
        assert_eq!(job(cohort).await.1, 110);
        assert_eq!(
            set_queued_priority(&worker, Uuid::new_v4(), 50)
                .await
                .unwrap(),
            0
        );
        let next = crate::db::jobs::claim(&pool, "w", &kinds, &classes, 60)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(next.id, backlog_job);
    }

    #[test]
    fn an_invalid_request_says_why() {
        let mut v = serde_json::to_value(batch()).unwrap();
        v["items"][0]["origin"]["repository"] = json!("https://github.com/owner/repo");
        let request: Batch = serde_json::from_value(v).unwrap();
        let message = Error::from(request.validate().unwrap_err()).client_message();
        assert_eq!(
            message,
            "origin of example: use an owner/repository locator"
        );
        let database = Error::from(sqlx::Error::Protocol("relation secret_table".into()));
        assert!(!database.client_message().contains("secret_table"));
    }

    #[test]
    fn maps_pair_without_asserting_contributor_identity() {
        let request = batch();
        request.validate().unwrap();
        let (spec, kind, class) = spec(&request.items[0], Uuid::nil()).unwrap();
        assert_eq!(kind, "pair");
        assert_eq!(class, "M");
        assert_eq!(spec["target"], "main");
        assert!(spec.get("origin").is_none());
        assert_eq!(spec["solution"]["module"], "QedSubmission");
    }
}
