//! Intake's records for checks of submitted exports (ADR 0056, Work 7): the exports each account
//! uploaded, the request a check is made from, the account's checks as it reads them, and the
//! checks of verification batches.
//!
//! The check itself is `db::export_checks` (Work 6): [`export_checks::create`] applies the gate,
//! the defect gate, the account's cap on checks in flight and the `queued` state with its 60 s
//! deadline, and queues the check's job. Intake calls it once it has checked decision 1's limits on
//! the export, the source and the registry closure.

use chrono::{DateTime, Utc};
use qed_source::check::{CheckRequest, CheckSpec, ExportSummary, Style, Target};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Row, Transaction};
use uuid::Uuid;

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
    /// The sealed verification, once the check ended with one: GET /api/v1/verifications/{id}.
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
}

const COLUMNS: &str = "id, environment_id as environment, state, path, outcome, code, reason, \
    next_step, deadline, run_id, verification_id, export_sha256, source_sha256, \
    request->>'module' as module, request->>'namespace' as namespace, visibility, kernel_time, via, \
    created_at, started_at, ended_at";

/// The account's check `id`, or `None` when there is none or it is another account's: the same
/// answer either way.
pub async fn get(pool: &PgPool, owner: Uuid, id: Uuid) -> Result<Option<Check>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks where owner_id = $1 and id = $2"
    ))
    .bind(owner)
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// A page of the account's checks, newest first, after the check `after` if given.
pub async fn list(
    pool: &PgPool,
    owner: Uuid,
    state: Option<&str>,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<Check>, sqlx::Error> {
    sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks
         where owner_id = $1 and ($2::text is null or state = $2)
           and ($3::uuid is null or (created_at, id) < (select created_at, id from export_checks where id = $3 and owner_id = $1))
         order by created_at desc, id desc limit $4"
    ))
    .bind(owner)
    .bind(state)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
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
    pub ordinal: i32,
    pub key: String,
    pub request: CheckRequest,
}

/// The account's batch check items that have no check and no refusal yet, in item order.
pub async fn pending(pool: &PgPool, owner: Uuid, batch: Uuid) -> Result<Vec<Pending>, sqlx::Error> {
    let rows = sqlx::query(
        "select c.ordinal, c.client_key, c.environment_id, c.request
         from verification_batch_checks c join verification_batches b on b.id = c.batch_id
         where c.batch_id = $1 and b.owner_id = $2 and c.settled_at is null
         order by c.ordinal",
    )
    .bind(batch)
    .bind(owner)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in rows {
        let spec: sqlx::types::Json<CheckSpec> = r.try_get("request")?;
        let environment: String = r.try_get("environment_id")?;
        out.push(Pending {
            ordinal: r.try_get("ordinal")?,
            key: r.try_get("client_key")?,
            request: spec.0.request(&environment),
        });
    }
    Ok(out)
}

/// Record the check made for a pending batch item, or why none was made.
pub async fn settle(
    pool: &PgPool,
    batch: Uuid,
    ordinal: i32,
    made: Result<Uuid, (&str, &str, &str)>,
) -> Result<(), sqlx::Error> {
    let (check, code, message, next) = match made {
        Ok(id) => (Some(id), None, None, None),
        Err((code, message, next)) => (None, Some(code), Some(message), Some(next)),
    };
    sqlx::query(
        "update verification_batch_checks
         set check_id = $3, code = $4, message = $5, next_step = $6, settled_at = now()
         where batch_id = $1 and ordinal = $2 and settled_at is null",
    )
    .bind(batch)
    .bind(ordinal)
    .bind(check)
    .bind(code)
    .bind(message)
    .bind(next)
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
) -> Result<Vec<BatchCheck>, sqlx::Error> {
    let rows = sqlx::query(
        "select c.ordinal, c.client_key, c.environment_id, c.check_id, c.code, c.message, c.next_step, c.settled_at
         from verification_batch_checks c join verification_batches b on b.id = c.batch_id
         where c.batch_id = $1 and b.owner_id = $2 order by c.ordinal",
    )
    .bind(batch)
    .bind(owner)
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = rows
        .iter()
        .filter_map(|r| r.try_get::<Option<Uuid>, _>("check_id").ok().flatten())
        .collect();
    let checks: Vec<Check> = sqlx::query_as(&format!(
        "select {COLUMNS} from export_checks where owner_id = $1 and id = any($2)"
    ))
    .bind(owner)
    .bind(&ids)
    .fetch_all(pool)
    .await?;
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
