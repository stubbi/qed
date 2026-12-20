//! Intake's records for checks of submitted exports (ADR 0056, Work 7): the exports each account
//! uploaded, the request a check is made from, the account's checks as it reads them, and the
//! checks of verification batches.
//!
//! The check itself is `db::export_checks` (Work 6): [`export_checks::create`] applies the gate,
//! the defect gate, the account's cap on checks in flight and the `queued` state with its 60 s
//! deadline, and queues the check's job. Intake calls it once it has checked decision 1's limits on
//! the export, the source and the registry closure.

pub mod evidence;

use std::time::Duration;

use chrono::{DateTime, Utc};
use qed_source::check::{CheckRequest, CheckSpec, ExportSummary, Style, Target};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

use super::export_checks::{self as runs, CreateError, Created};
use crate::blob::BlobStore;
use crate::export_check::{self as kind, Import, Stored, Subject, Via};

/// Record an export the account uploaded. Returns whether it is new for the account.
pub async fn record_export(
    pool: &PgPool,
    owner: Uuid,
    e: &ExportSummary,
) -> Result<bool, sqlx::Error> {
    let done = sqlx::query(
        "insert into check_exports(owner_id, sha256, bytes, lines, declarations, module, imports, format_version, lean_githash, depth)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) on conflict do nothing",
    )
    .bind(owner)
    .bind(&e.sha256)
    .bind(e.bytes as i64)
    .bind(e.lines as i64)
    .bind(e.declarations as i32)
    .bind(&e.module)
    .bind(&e.imports)
    .bind(&e.format_version)
    .bind(&e.lean_githash)
    .bind(e.depth as i32)
    .execute(pool)
    .await?;
    Ok(done.rows_affected() == 1)
}

/// An export the account uploaded, as the intake scan found it.
pub async fn export(
    pool: &PgPool,
    owner: Uuid,
    sha256: &str,
) -> Result<Option<ExportSummary>, sqlx::Error> {
    let row = sqlx::query(
        "select sha256, bytes, lines, declarations, module, imports, format_version, lean_githash, depth
         from check_exports where owner_id = $1 and sha256 = $2",
    )
    .bind(owner)
    .bind(sha256)
    .fetch_optional(pool)
    .await?;
    row.map(|r| -> Result<ExportSummary, sqlx::Error> {
        Ok(ExportSummary {
            sha256: r.try_get("sha256")?,
            bytes: r.try_get::<i64, _>("bytes")? as u64,
            lines: r.try_get::<i64, _>("lines")? as u64,
            declarations: r.try_get::<i32, _>("declarations")? as u64,
            module: r.try_get("module")?,
            imports: r.try_get("imports")?,
            format_version: r.try_get("format_version")?,
            lean_githash: r.try_get("lean_githash")?,
            depth: r.try_get::<i32, _>("depth")? as u32,
        })
    })
    .transpose()
}

/// The request [`export_checks::create`](super::export_checks::create) takes, from what the client
/// sent, the export it uploaded and the source intake stored.
pub fn request(
    owner: Uuid,
    sent: &CheckRequest,
    export: &ExportSummary,
    source: Stored,
    via: Via,
) -> kind::Request {
    let f = &sent.fields;
    let subject = match &f.target {
        Some(target) => Subject::Pair {
            target: match target {
                Target::Constant(name) => kind::Target::Library { name: name.clone() },
                Target::Entry(hash) => kind::Target::Statement {
                    entry_sha256: hash.clone(),
                },
            },
            expected: f.expected_names.clone(),
            style: f.style.unwrap_or(Style::Statement).as_str().into(),
        },
        None if !f.statements.is_empty() => Subject::Challenge {
            statements: f.statements.clone(),
        },
        None => Subject::Module,
    };
    kind::Request {
        owner,
        candidate: None,
        environment: sent.environment.clone(),
        export: Stored {
            sha256: export.sha256.clone(),
            bytes: export.bytes,
        },
        source: Some(source),
        module: f.module.clone(),
        imports: f
            .imports
            .iter()
            .map(|(module, hash)| Import {
                module: module.clone(),
                hash: hash.clone(),
            })
            .collect(),
        subject,
        namespace: f.namespace.clone(),
        visibility: match f.visibility {
            qed_source::check::Visibility::Private => kind::Visibility::Private,
            qed_source::check::Visibility::Public => kind::Visibility::Public,
        },
        kernel_time: match f.kernel_time {
            qed_source::check::KernelTime::Check => kind::KernelTime::Check,
            qed_source::check::KernelTime::Batch => kind::KernelTime::Batch,
        },
        fresh: f.fresh,
        via,
    }
}

/// A check as the account that sent it reads it.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema, sqlx::FromRow)]
pub struct Check {
    pub id: Uuid,
    pub environment: String,
    /// `queued`: over the account's cap on checks in flight, waiting until `deadline` at most.
    /// `started`: in flight. `ended`: `outcome` says how.
    pub state: String,
    /// `lane` (the interactive lane) or `batch` (the batch path), once known.
    pub path: Option<String>,
    /// `pass` or `fail`: the counted kernels' verdict on the export's declarations. QED did not
    /// compile the source. `fault`, `refused`, `in_flight_cap`: no verdict, `code` says why.
    /// `reused`: an earlier check of the same input answered it.
    pub outcome: Option<String>,
    pub code: Option<String>,
    pub reason: Option<String>,
    pub next_step: Option<String>,
    /// Until when a queued check waits for a place; it then ends with `in_flight_cap`.
    pub deadline: Option<DateTime<Utc>>,
    pub run_id: Option<Uuid>,
    /// For a check with its own seal, GET /api/v1/checks/{id}/verification with the check id.
    pub verification_id: Option<Uuid>,
    pub export_sha256: String,
    pub source_sha256: Option<String>,
    /// The Lean module name the client compiled the submission as.
    pub module: String,
    pub namespace: String,
    pub visibility: String,
    pub kernel_time: String,
    /// `rest`, `batch`, `mcp` or `cli`: which surface sent it.
    pub via: String,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    /// The registry module the check's run made (ADR 0056, decision 6), once it ended with one;
    /// null when it registered nothing.
    #[sqlx(skip)]
    pub registry_module: Option<RegisteredModule>,
    /// The module's entries in the run's order, each with its `entry_sha256` and its names. The
    /// check's own answer lists them all; a list of checks or a batch's status lists at most
    /// [`ENTRIES_LISTED`] a check, and `registry_module.entry_count` says how many there are.
    #[sqlx(skip)]
    pub entries: Vec<RegisteredEntry>,
}

/// A registry module, as `registry_modules` keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RegisteredModule {
    /// Its key: what a later check names in `imports`.
    pub module_sha256: String,
    pub lean_module: String,
    pub namespace: String,
    pub visibility: String,
    /// How many entries the module lists.
    pub entry_count: i64,
}

/// A registry entry of a module (`qed.entry/v1`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub struct RegisteredEntry {
    /// Its key: the SHA-256 of its canonical `qed.entry/v1` record, what a pair's `target` names.
    pub entry_sha256: String,
    /// The names it adds, the main one first.
    pub names: Vec<String>,
    /// `definition`, `theorem`, `opaque` or `inductive`.
    pub kind: String,
    /// A theorem from a challenge's `statements` whose value is sorry: a target, never a proof.
    pub statement: bool,
}

/// The most entries a check lists in a list of checks or a batch's status.
pub const ENTRIES_LISTED: i32 = 256;

/// Fill in what each ended check of `owner` registered: the module its run made, with at most
/// `per_check` of its entries (all of them when `None`). A run's module is the one its `made`
/// registry check names; only the account's own modules and public ones are read.
async fn registered(
    pool: &PgPool,
    owner: Uuid,
    checks: &mut [Check],
    per_check: Option<i32>,
) -> Result<(), sqlx::Error> {
    let runs: Vec<Uuid> = checks
        .iter()
        .filter(|c| c.state == "ended")
        .filter_map(|c| c.verification_id)
        .collect();
    if runs.is_empty() {
        return Ok(());
    }
    let modules = sqlx::query(
        "select rc.verification_id, m.id, m.module_sha256, m.lean_module, n.name as namespace,
                m.visibility,
                (select count(*) from registry_module_entries me where me.module_id = m.id)
                    as entry_count
         from registry_checks rc
         join registry_modules m on m.id = rc.module_id
         join registry_namespaces n on n.id = m.namespace_id
         where rc.kind = 'made' and rc.verification_id = any($1)
           and (m.owner_id = $2 or m.visibility = 'public')",
    )
    .bind(&runs)
    .bind(owner)
    .fetch_all(pool)
    .await?;
    if modules.is_empty() {
        return Ok(());
    }
    let ids: Vec<i64> = modules.iter().map(|r| r.get("id")).collect();
    let entries = sqlx::query(
        "select me.module_id, e.entry_sha256, e.kind, e.statement,
                array(select c.name from registry_constants c where c.entry_id = e.id
                      order by c.position) as names
         from registry_module_entries me
         join registry_entries e on e.id = me.entry_id
         where me.module_id = any($1) and ($2::int is null or me.position < $2)
         order by me.module_id, me.position",
    )
    .bind(&ids)
    .bind(per_check)
    .fetch_all(pool)
    .await?;
    for m in &modules {
        let run: Uuid = m.get("verification_id");
        let id: i64 = m.get("id");
        let module = RegisteredModule {
            module_sha256: m.get("module_sha256"),
            lean_module: m.get("lean_module"),
            namespace: m.get("namespace"),
            visibility: m.get("visibility"),
            entry_count: m.get("entry_count"),
        };
        let listed: Vec<RegisteredEntry> = entries
            .iter()
            .filter(|e| e.get::<i64, _>("module_id") == id)
            .map(|e| RegisteredEntry {
                entry_sha256: e.get("entry_sha256"),
                names: e.get("names"),
                kind: e.get("kind"),
                statement: e.get("statement"),
            })
            .collect();
        for c in checks
            .iter_mut()
            .filter(|c| c.state == "ended" && c.verification_id == Some(run))
        {
            c.registry_module = Some(module.clone());
            c.entries = listed.clone();
        }
    }
    Ok(())
}

const COLUMNS: &str = "id, environment_id as environment, state, path, outcome, code, reason, \
    next_step, deadline, run_id, verification_id, export_sha256, source_sha256, \
    request->>'module' as module, request->>'namespace' as namespace, visibility, kernel_time, via, \
    created_at, started_at, ended_at";

/// The account's check `id`, or `None` when there is none or it is another account's: the same
/// answer either way.
pub async fn get(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<Check>, sqlx::Error> {
    let check: Option<Check> = sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks where owner_id = $1 and id = $2"
    ))
    .bind(owner)
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(mut check) = check else {
        return Ok(None);
    };
    registered(pool, owner, std::slice::from_mut(&mut check), None).await?;
    Ok(Some(check))
}

/// A page of the account's checks, newest first, after the check `after` if given.
pub async fn list(
    pool: &PgPool,
    owner: Uuid,
    state: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
    environments: &[String],
) -> Result<Vec<Check>, sqlx::Error> {
    let mut checks: Vec<Check> = sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks
         where owner_id = $1 and environment_id = any($5) and ($2::text is null or state = $2)
           and ($3::uuid is null or (created_at, id) < (select created_at, id from export_checks where id = $3 and owner_id = $1 and environment_id = any($5)))
         order by created_at desc, id desc limit $4"
    ))
    .bind(owner)
    .bind(state)
    .bind(after)
    .bind(limit)
    .bind(environments)
    .fetch_all(pool)
    .await?;
    registered(pool, owner, &mut checks, Some(ENTRIES_LISTED)).await?;
    Ok(checks)
}

/// A check item of a verification batch, recorded with the batch in its transaction.
pub struct BatchItem<'a> {
    pub ordinal: i32,
    pub key: &'a str,
    pub environment: &'a str,
    pub spec: &'a CheckSpec,
}

/// Record a batch's check items as pending, in `tx`, the batch's own transaction. Each must name
/// an export its account uploaded; the first that does not is returned, and the caller rolls
/// back.
pub async fn record_batch(
    tx: &mut Transaction<'_, Postgres>,
    owner: Uuid,
    batch: Uuid,
    items: &[BatchItem<'_>],
) -> Result<Option<String>, sqlx::Error> {
    for item in items {
        let uploaded: bool = sqlx::query_scalar(
            "select exists(select 1 from check_exports where owner_id = $1 and sha256 = $2)",
        )
        .bind(owner)
        .bind(&item.spec.export_sha256)
        .fetch_one(&mut **tx)
        .await?;
        if !uploaded {
            return Ok(Some(item.key.to_string()));
        }
        sqlx::query(
            "insert into verification_batch_checks(batch_id, ordinal, client_key, environment_id, request)
             values ($1, $2, $3, $4, $5)",
        )
        .bind(batch)
        .bind(item.ordinal)
        .bind(item.key)
        .bind(item.environment)
        .bind(sqlx::types::Json(item.spec))
        .execute(&mut **tx)
        .await?;
    }
    Ok(None)
}

/// A batch check item that has no check yet.
pub struct Pending {
    batch: Uuid,
    claimed_at: DateTime<Utc>,
    pub ordinal: i32,
    pub key: String,
    pub request: CheckRequest,
}

/// How long a site process's claim on a batch check item holds. A claim older than this is a lost
/// process's, and the next send of the batch takes the item over.
pub const CLAIM_SECS: i64 = 120;

/// Claim the account's batch check items that have no check and no refusal yet, and that no other
/// process claimed in the last [`CLAIM_SECS`], in item order. Two sends of one batch request at
/// once claim each item once, so each item gets one check.
pub async fn claim(pool: &PgPool, owner: Uuid, batch: Uuid) -> Result<Vec<Pending>, sqlx::Error> {
    let rows = sqlx::query(
        "update verification_batch_checks c set claimed_at = now()
         from verification_batches b
         where b.id = c.batch_id and c.batch_id = $1 and b.owner_id = $2 and c.settled_at is null
           and (c.claimed_at is null or c.claimed_at < now() - make_interval(secs => $3))
         returning c.claimed_at, c.ordinal, c.client_key, c.environment_id, c.request",
    )
    .bind(batch)
    .bind(owner)
    .bind(CLAIM_SECS as f64)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let spec: sqlx::types::Json<CheckSpec> = r.try_get("request")?;
        let environment: String = r.try_get("environment_id")?;
        out.push(Pending {
            batch,
            claimed_at: r.try_get("claimed_at")?,
            ordinal: r.try_get("ordinal")?,
            key: r.try_get("client_key")?,
            request: spec.0.request(&environment),
        });
    }
    out.sort_by_key(|p| p.ordinal);
    Ok(out)
}

/// Whether a check of `owner` may bind names in `namespace` (ADR 0056, decision 6).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Namespace {
    Owned,
    /// The namespace names another account, or another account holds it.
    NotOwned,
    /// Not a namespace, with why.
    Invalid(String),
}

/// A namespace belongs to the account its first part names, as the registry records it
/// (`db::registry_entries`): the owner's handle must be that account, and no other account may hold
/// the namespace already.
pub async fn namespace(
    pool: &PgPool,
    owner: Uuid,
    namespace: &str,
) -> Result<Namespace, sqlx::Error> {
    let account = match crate::registry_entries::namespace_account(namespace) {
        Ok(a) => a,
        Err(why) => return Ok(Namespace::Invalid(why)),
    };
    let owned: bool = sqlx::query_scalar(
        "select exists (select 1 from identities where id = $1 and handle = 'qed:' || $2)
            and not exists (select 1 from registry_namespaces where name = $3 and owner_id <> $1)",
    )
    .bind(owner)
    .bind(account)
    .bind(namespace)
    .fetch_one(pool)
    .await?;
    Ok(if owned {
        Namespace::Owned
    } else {
        Namespace::NotOwned
    })
}

/// The bytes `owner` used of its daily upload budget: exports uploaded, sources new to the account
/// and uploads charged because QED stopped reading them, all in the last day.
pub async fn uploaded_today<'e>(
    pool: impl sqlx::PgExecutor<'e>,
    owner: Uuid,
) -> Result<u64, sqlx::Error> {
    // PostgreSQL returns numeric for sum(bigint). Decode the combined total as an i64.
    let bytes: i64 = sqlx::query_scalar(
        "select ((select coalesce(sum(bytes), 0) from check_exports
                  where owner_id = $1 and uploaded_at > now() - interval '1 day')
              + (select coalesce(sum(bytes), 0) from check_sources
                  where owner_id = $1 and created_at > now() - interval '1 day')
              + (select coalesce(sum(bytes), 0) from check_upload_charges
                  where owner_id = $1 and created_at > now() - interval '1 day'))::bigint",
    )
    .bind(owner)
    .fetch_one(pool)
    .await?;
    Ok(bytes.max(0) as u64)
}

/// Whether `owner` has sent the source `sha256` before, so it adds nothing to the budget.
pub async fn source_known(pool: &PgPool, owner: Uuid, sha256: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from check_sources where owner_id = $1 and sha256 = $2)",
    )
    .bind(owner)
    .bind(sha256)
    .fetch_one(pool)
    .await
}

/// A new source counts exactly once for this account, under the same lock as its check.
/// The uncommitted receipt is invisible to retries. Only an acknowledged write to its
/// content address lets the check and receipt commit. A retry of a rolled-back transaction
/// can safely write the same bytes again, even if the first write reached storage.
async fn store_source(
    tx: &mut Transaction<'_, Postgres>,
    request: &kind::Request,
    text: &str,
    store: &dyn BlobStore,
) -> Result<(), CreateError> {
    let source = request
        .source
        .as_ref()
        .filter(|s| {
            (1..=qed_source::check::MAX_SOURCE_BYTES).contains(&text.len())
                && text.len() as u64 == s.bytes
                && crate::sha256_hex(text.as_bytes()) == s.sha256
        })
        .ok_or_else(|| {
            CreateError::Invalid("the submitted source differs from the check".into())
        })?;
    let inserted = sqlx::query(
        "insert into check_sources (owner_id, sha256, bytes) values ($1, $2, $3)
         on conflict (owner_id, sha256) do nothing",
    )
    .bind(request.owner)
    .bind(&source.sha256)
    .bind(source.bytes as i64)
    .execute(&mut **tx)
    .await?;
    if inserted.rows_affected() != 0 {
        // The account lock taken by create_in covers this count and the new receipt in it.
        // Read on this transaction's connection so concurrent requests cannot each spend
        // the same remaining bytes or wait for a second connection.
        use super::account_limits::{Limit, load};
        let limit = load(&mut **tx, request.owner)
            .await?
            .get(Limit::UploadBytesPerDay)
            .max(0) as u64;
        let total = uploaded_today(&mut **tx, request.owner).await?;
        if total > limit {
            return Err(CreateError::UploadBudget {
                limit,
                used: total.saturating_sub(source.bytes),
            });
        }
        // Never probe another account's objects. Bound the wait holding the account lock.
        let put = store.put_always(text.as_bytes().to_vec());
        if !matches!(
            tokio::time::timeout(Duration::from_secs(2), put).await,
            Ok(Ok(sha)) if sha == source.sha256
        ) {
            tracing::warn!("the check source store did not confirm the submitted bytes");
            return Err(CreateError::SourceUnavailable);
        }
    }
    Ok(())
}

/// Charge `owner` `bytes` of its daily upload budget for an upload that recorded no export, and
/// why: `upload_too_slow`, `upload_timeout` or `upload_broken` (stopped), or `upload_refused`
/// (read and refused).
pub async fn charge_upload(
    pool: &PgPool,
    owner: Uuid,
    bytes: u64,
    reason: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query("insert into check_upload_charges (owner_id, bytes, reason) values ($1, $2, $3)")
        .bind(owner)
        .bind(bytes.clamp(1, qed_source::check::MAX_EXPORT_BYTES) as i64)
        .bind(reason)
        .execute(pool)
        .await?;
    Ok(())
}

/// How many exports `owner` may upload at once to one site process: its `export_uploads_at_once`
/// in `account_limits`, else its plan's (1 on `default`).
pub async fn uploads_at_once(pool: &PgPool, owner: Uuid) -> Result<usize, sqlx::Error> {
    let n: i32 = sqlx::query_scalar(&format!(
        "select coalesce(a.export_uploads_at_once, p.export_uploads_at_once)
         from (select $1::uuid as id) x
         left join account_limits a on a.account_id = x.id
         join limit_plans p on p.name = coalesce(a.plan, '{}')",
        super::account_limits::DEFAULT_PLAN
    ))
    .bind(owner)
    .fetch_one(pool)
    .await?;
    Ok(n.max(1) as usize)
}

/// How long an upload no check used, and a check request's idempotency key, are kept.
pub const RETENTION_DAYS: i32 = 7;

/// What the retention sweep removed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Swept {
    pub exports: u64,
    pub requests: u64,
    pub expired_items: u64,
    pub sources: u64,
    pub charges: u64,
}

/// Remove uploads older than [`RETENTION_DAYS`] that no check and no pending batch item names, and
/// idempotency keys older than that. The bytes stay in the blob store, which is addressed by
/// content and shared with the rest of QED; the account must upload an export again to check it.
/// With checks disabled, only expire abandoned items. Their quota also limits source batches.
pub async fn sweep(pool: &PgPool, enabled: bool) -> Result<Swept, sqlx::Error> {
    // A client that never retries a dropped batch cannot hold its quota or uploads forever.
    // The pending index keeps this independent of the number of completed checks.
    let expired_items = sqlx::query(
        "update verification_batch_checks
         set code = 'batch_item_expired', message = 'No check was made within seven days.',
             next_step = 'Upload the export again and submit a new batch.', settled_at = now()
         where settled_at is null and created_at < now() - make_interval(days => $1)
           and (claimed_at is null or claimed_at < now() - make_interval(secs => $2))",
    )
    .bind(RETENTION_DAYS)
    .bind(CLAIM_SECS as f64)
    .execute(pool)
    .await?
    .rows_affected();
    if !enabled {
        return Ok(Swept {
            expired_items,
            ..Swept::default()
        });
    }
    let exports = sqlx::query(
        "delete from check_exports e
         where e.uploaded_at < now() - make_interval(days => $1)
           and not exists (select 1 from export_checks c
                           where c.owner_id = e.owner_id and c.export_sha256 = e.sha256)
           and not exists (select 1 from verification_batch_checks p
                           join verification_batches b on b.id = p.batch_id
                           where b.owner_id = e.owner_id and p.settled_at is null
                             and p.request->>'export_sha256' = e.sha256)",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?
    .rows_affected();
    let requests = sqlx::query(
        "delete from check_requests where created_at < now() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?
    .rows_affected();
    // Only the last day counts against the budget, and a source older than the rows counts once
    // more if sent again. The bytes stay in the blob store, which deletes nothing: a sealed check's
    // record names its source and its page shows it.
    let sources = sqlx::query(
        "delete from check_sources where created_at < now() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?
    .rows_affected();
    let charges = sqlx::query(
        "delete from check_upload_charges where created_at < now() - make_interval(days => $1)",
    )
    .bind(RETENTION_DAYS)
    .execute(pool)
    .await?
    .rows_affected();
    Ok(Swept {
        expired_items,
        exports,
        requests,
        sources,
        charges,
    })
}

/// A single attempt to make a check with this key. Postgres assigns the timestamp at
/// insertion or takeover. The caller must present it even when releasing a failed request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyClaim {
    key: String,
    created_at: DateTime<Utc>,
    digest: String,
}

/// What an `Idempotency-Key` on `POST /api/v1/checks` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Keyed {
    /// Make the check with [`create`], or release this claim with [`keyed_failed`].
    Make(KeyClaim),
    /// The key made this check already.
    Made(Uuid),
    /// Another request with the key is making its check now.
    InProgress,
    /// The key was sent with another request.
    Conflict,
}

/// How long a key with no check yet belongs to the request that sent it.
pub const KEY_HELD_SECS: i64 = 60;

/// Take `key` for a request whose body hashes to `request_sha256`.
pub async fn keyed(
    pool: &PgPool,
    owner: Uuid,
    key: &str,
    request_sha256: &str,
) -> Result<Keyed, sqlx::Error> {
    let taken = sqlx::query_scalar(
        "insert into check_requests(owner_id, key, request_sha256) values ($1, $2, $3)
         on conflict (owner_id, key) do update set created_at = now()
           where check_requests.check_id is null
             and check_requests.request_sha256 = excluded.request_sha256
             and check_requests.created_at < now() - make_interval(secs => $4)
         returning created_at",
    )
    .bind(owner)
    .bind(key)
    .bind(request_sha256)
    .bind(KEY_HELD_SECS as f64)
    .fetch_optional(pool)
    .await?;
    if let Some(created_at) = taken {
        return Ok(Keyed::Make(KeyClaim {
            key: key.to_string(),
            created_at,
            digest: request_sha256.to_string(),
        }));
    }
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "select request_sha256, check_id from check_requests where owner_id = $1 and key = $2",
    )
    .bind(owner)
    .bind(key)
    .fetch_optional(pool)
    .await?;
    Ok(match row {
        Some((sha, _)) if sha != request_sha256 => Keyed::Conflict,
        Some((_, Some(id))) => Keyed::Made(id),
        _ => Keyed::InProgress,
    })
}

/// A failed request frees only its own claim, never a later request's or a completed one.
pub async fn keyed_failed(pool: &PgPool, owner: Uuid, claim: &KeyClaim) -> Result<(), sqlx::Error> {
    sqlx::query(
        "delete from check_requests where owner_id = $1 and key = $2 and check_id is null
           and created_at = $3 and request_sha256 = $4
           and created_at >= statement_timestamp() - make_interval(secs => $5)",
    )
    .bind(owner)
    .bind(&claim.key)
    .bind(claim.created_at)
    .bind(&claim.digest)
    .bind(KEY_HELD_SECS as f64)
    .execute(pool)
    .await?;
    Ok(())
}

/// The claim that must still hold when a check is queued.
pub enum Binding<'a> {
    Key(&'a KeyClaim),
    Item(&'a Pending),
}

/// Commit the check, its job, source receipt and request identity together. No source is
/// written until every refusal and claim check has passed. A lost claim rolls back all
/// writes, including job notifications.
pub async fn create(
    pool: &PgPool,
    serving: &kind::Serving,
    request: &kind::Request,
    binding: Option<Binding<'_>>,
    text: &str,
    store: &dyn BlobStore,
) -> Result<Option<Created>, CreateError> {
    let mut tx = pool.begin().await?;
    sqlx::query("select set_config('lock_timeout', '2s', true), set_config('statement_timeout', '5s', true)")
        .execute(&mut *tx)
        .await?;
    let created = runs::create_in(&mut tx, serving, request).await?;
    if let Some(binding) = binding
        && !bind(&mut tx, request, &created, binding).await?
    {
        tx.rollback().await?;
        return Ok(None);
    }
    store_source(&mut tx, request, text, store).await?;
    tx.commit().await?;
    Ok(Some(created))
}

/// The conditional update locks the row and rechecks the exact claim after any competing update.
async fn bind(
    tx: &mut Transaction<'_, Postgres>,
    request: &kind::Request,
    created: &Created,
    binding: Binding<'_>,
) -> Result<bool, sqlx::Error> {
    let bound = match binding {
        Binding::Key(claim) => sqlx::query(
            "update check_requests set check_id = $1
             where owner_id = $2 and key = $3 and created_at = $4 and request_sha256 = $5
               and check_id is null and created_at >= statement_timestamp() - make_interval(secs => $6)",
        )
        .bind(created.id())
        .bind(request.owner)
        .bind(&claim.key)
        .bind(claim.created_at)
        .bind(&claim.digest)
        .bind(KEY_HELD_SECS as f64)
        .execute(&mut **tx)
        .await?,
        Binding::Item(item) => sqlx::query(
            "update verification_batch_checks c set check_id = $1, settled_at = now()
             from verification_batches b
             where b.id = c.batch_id and b.owner_id = $2 and c.batch_id = $3 and c.ordinal = $4
               and c.claimed_at = $5 and c.settled_at is null
               and c.claimed_at >= statement_timestamp() - make_interval(secs => $6)",
        )
        .bind(created.id())
        .bind(request.owner)
        .bind(item.batch)
        .bind(item.ordinal)
        .bind(item.claimed_at)
        .bind(CLAIM_SECS as f64)
        .execute(&mut **tx)
        .await?,
    };
    Ok(bound.rows_affected() == 1)
}

/// Release the unfinished items claimed by the same statement as `item` for an immediate
/// retry. Completed items and items reclaimed by another process keep their state.
pub async fn release_batch(pool: &PgPool, item: &Pending) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update verification_batch_checks set claimed_at = null
         where batch_id = $1 and claimed_at = $2 and settled_at is null",
    )
    .bind(item.batch)
    .bind(item.claimed_at)
    .execute(pool)
    .await?;
    Ok(())
}

/// A refusal has no check. Record it only while this process holds the item.
pub async fn refuse(
    pool: &PgPool,
    item: &Pending,
    code: &str,
    message: &str,
    next: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update verification_batch_checks
         set code = $4, message = $5, next_step = $6, settled_at = now()
         where batch_id = $1 and ordinal = $2 and claimed_at = $3 and settled_at is null
           and claimed_at >= statement_timestamp() - make_interval(secs => $7)",
    )
    .bind(item.batch)
    .bind(item.ordinal)
    .bind(item.claimed_at)
    .bind(code)
    .bind(message)
    .bind(next)
    .bind(CLAIM_SECS as f64)
    .execute(pool)
    .await?;
    Ok(())
}

/// A check item of a batch, as the batch's status shows it.
#[derive(Debug, Clone, Serialize, schemars::JsonSchema)]
pub struct BatchCheck {
    pub key: String,
    pub environment: String,
    /// The check, once made. Read it at /api/v1/checks/{id}.
    pub check: Option<Check>,
    /// Why no check was made, such as `export_checks_off` or `environment_defect`.
    pub code: Option<String>,
    pub message: Option<String>,
    pub next_step: Option<String>,
    /// True while QED has not made the item's check yet: send the same batch request again.
    pub pending: bool,
}

/// The check items of the account's batch, in item order.
pub async fn of_batch(
    pool: &PgPool,
    owner: Uuid,
    batch: Uuid,
    environments: &[String],
) -> Result<Vec<BatchCheck>, sqlx::Error> {
    let rows = sqlx::query(
        "select c.ordinal, c.client_key, c.environment_id, c.check_id, c.code, c.message, c.next_step, c.settled_at
         from verification_batch_checks c join verification_batches b on b.id = c.batch_id
         where c.batch_id = $1 and b.owner_id = $2 and c.environment_id = any($3) order by c.ordinal",
    )
    .bind(batch)
    .bind(owner)
    .bind(environments)
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|r| r.try_get::<Option<Uuid>, _>("check_id").ok().flatten())
        .collect();
    let mut checks: Vec<Check> = sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks where owner_id = $1 and id = any($2) and environment_id = any($3)"
    ))
    .bind(owner)
    .bind(&ids)
    .bind(environments)
    .fetch_all(pool)
    .await?;
    registered(pool, owner, &mut checks, Some(ENTRIES_LISTED)).await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let id: Option<Uuid> = r.try_get("check_id")?;
        let settled: Option<DateTime<Utc>> = r.try_get("settled_at")?;
        out.push(BatchCheck {
            key: r.try_get("client_key")?,
            environment: r.try_get("environment_id")?,
            check: id.and_then(|id| checks.iter().find(|c| c.id == id).cloned()),
            code: r.try_get("code")?,
            message: r.try_get("message")?,
            next_step: r.try_get("next_step")?,
            pending: settled.is_none(),
        });
    }
    Ok(out)
}
