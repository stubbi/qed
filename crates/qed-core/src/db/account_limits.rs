//! Limits per account (`migrations/0457_account_limits.sql`). Every account is on a plan, `default`
//! unless the owner moved it, and an override on the account wins over its plan. The owner raises a
//! limit by hand with `qed-worker limits` (docs/operations.md, "Limits per account"); every change
//! is kept in `account_limit_changes` with who made it and why.
//!
//! [`effective`] is the one read path. It keeps what it read for [`CACHE_TTL`], so a check on a hot
//! path costs no query, and a raised limit holds everywhere within that time.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use sqlx::{PgPool, Postgres, Row};
use uuid::Uuid;

/// The plan every account is on unless the owner moved it.
pub const DEFAULT_PLAN: &str = "default";

/// How long [`effective`] keeps what it read.
pub const CACHE_TTL: Duration = Duration::from_secs(30);

/// One limit. The names are the columns of `limit_plans` and `account_limits`, with their units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Limit {
    ApiRequestsPerMinute,
    McpRequestsPerMinute,
    DraftsPerHour,
    BatchItemsPerHour,
    BatchBytesPerHour,
    BatchItemsInFlight,
    CheckRequestsPerMinute,
    ExportChecksInFlight,
    KernelSecondsPast30sPerMonth,
    UploadBytesPerDay,
}

impl Limit {
    pub const ALL: [Limit; 10] = [
        Limit::ApiRequestsPerMinute,
        Limit::McpRequestsPerMinute,
        Limit::DraftsPerHour,
        Limit::BatchItemsPerHour,
        Limit::BatchBytesPerHour,
        Limit::BatchItemsInFlight,
        Limit::CheckRequestsPerMinute,
        Limit::ExportChecksInFlight,
        Limit::KernelSecondsPast30sPerMonth,
        Limit::UploadBytesPerDay,
    ];

    /// The column, and the name the API and the commands use.
    pub fn name(self) -> &'static str {
        match self {
            Limit::ApiRequestsPerMinute => "api_requests_per_minute",
            Limit::McpRequestsPerMinute => "mcp_requests_per_minute",
            Limit::DraftsPerHour => "drafts_per_hour",
            Limit::BatchItemsPerHour => "batch_items_per_hour",
            Limit::BatchBytesPerHour => "batch_bytes_per_hour",
            Limit::BatchItemsInFlight => "batch_items_in_flight",
            Limit::CheckRequestsPerMinute => "check_requests_per_minute",
            Limit::ExportChecksInFlight => "export_checks_in_flight",
            Limit::KernelSecondsPast30sPerMonth => "kernel_seconds_past_30s_per_month",
            Limit::UploadBytesPerDay => "upload_bytes_per_day",
        }
    }

    /// The limit named `name`, with `_` or `-` between its words.
    pub fn from_name(name: &str) -> Option<Limit> {
        let name = name.replace('-', "_");
        Limit::ALL.into_iter().find(|l| l.name() == name)
    }

    /// The largest value the database takes, as the checks of migration 0457 have it. The
    /// smallest is 0, which refuses the action.
    pub fn max(self) -> i64 {
        match self {
            Limit::ApiRequestsPerMinute
            | Limit::McpRequestsPerMinute
            | Limit::CheckRequestsPerMinute
            | Limit::BatchItemsInFlight => 1_000_000,
            Limit::DraftsPerHour => 100_000,
            Limit::BatchItemsPerHour => 100_000_000,
            Limit::BatchBytesPerHour | Limit::UploadBytesPerDay => 1 << 40,
            Limit::ExportChecksInFlight => 10_000,
            Limit::KernelSecondsPast30sPerMonth => 1_000_000_000,
        }
    }

    /// The `default` plan's value as migration 0457 made it: what QED falls back to when the
    /// database cannot say.
    pub fn default_value(self) -> i64 {
        match self {
            Limit::ApiRequestsPerMinute => 600,
            Limit::McpRequestsPerMinute => 300,
            Limit::DraftsPerHour => 20,
            Limit::BatchItemsPerHour => 100,
            Limit::BatchBytesPerHour => 100 << 20,
            Limit::BatchItemsInFlight => 10,
            Limit::CheckRequestsPerMinute => 600,
            Limit::ExportChecksInFlight => 4,
            Limit::KernelSecondsPast30sPerMonth => 0,
            Limit::UploadBytesPerDay => 1 << 30,
        }
    }

    /// What the limit counts, for messages: "{n} {what}".
    pub fn what(self) -> &'static str {
        match self {
            Limit::ApiRequestsPerMinute => "API requests a minute",
            Limit::McpRequestsPerMinute => "MCP requests a minute",
            Limit::DraftsPerHour => "new drafts an hour",
            Limit::BatchItemsPerHour => "batch items an hour",
            Limit::BatchBytesPerHour => "bytes of batch requests an hour",
            Limit::BatchItemsInFlight => "batch items in flight",
            Limit::CheckRequestsPerMinute => "check requests a minute",
            Limit::ExportChecksInFlight => "export checks in flight",
            Limit::KernelSecondsPast30sPerMonth => "kernel seconds past 30 s a month",
            Limit::UploadBytesPerDay => "upload bytes a day",
        }
    }

    fn index(self) -> usize {
        Limit::ALL
            .iter()
            .position(|l| *l == self)
            .unwrap_or_default()
    }
}

impl std::fmt::Display for Limit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// The limits in force for one account: its overrides, else its plan's values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// The plan the account is on.
    pub plan: String,
    values: [i64; 10],
    overridden: [bool; 10],
    plan_values: [i64; 10],
}

impl Limits {
    /// The `default` plan as migration 0457 made it, with no override.
    pub fn defaults() -> Limits {
        Limits {
            plan: DEFAULT_PLAN.into(),
            values: Limit::ALL.map(Limit::default_value),
            overridden: [false; 10],
            plan_values: Limit::ALL.map(Limit::default_value),
        }
    }

    pub fn get(&self, limit: Limit) -> i64 {
        self.values[limit.index()]
    }

    /// Whether the account has its own value for `limit`, rather than its plan's.
    pub fn overridden(&self, limit: Limit) -> bool {
        self.overridden[limit.index()]
    }

    /// The plan's value of `limit`, whatever the account's own.
    pub fn plan_value(&self, limit: Limit) -> i64 {
        self.plan_values[limit.index()]
    }

    /// Whether the operator raised `limit` for this account above its plan's value.
    pub fn raised(&self, limit: Limit) -> bool {
        self.get(limit) > self.plan_value(limit)
    }

    /// `get` as a request count for an in-memory window, which counts in `u32`.
    pub fn per_window(&self, limit: Limit) -> u32 {
        u32::try_from(self.get(limit).max(0)).unwrap_or(u32::MAX)
    }
}

/// `coalesce(a.x, p.x), a.x is not null, p.x` for each limit, in [`Limit::ALL`]'s order.
fn effective_columns() -> String {
    Limit::ALL
        .iter()
        .map(|l| {
            let c = l.name();
            format!("coalesce(a.{c}, p.{c}), a.{c} is not null, p.{c}")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// One query for an account's limits: the account's row if it has one, and its plan (`default`
/// without a row).
static EFFECTIVE: LazyLock<String> = LazyLock::new(|| {
    format!(
        "select p.name, {} from (select $1::uuid as id) x
         left join account_limits a on a.account_id = x.id
         join limit_plans p on p.name = coalesce(a.plan, '{DEFAULT_PLAN}')",
        effective_columns()
    )
});

fn limits_from(row: &sqlx::postgres::PgRow) -> Result<Limits, sqlx::Error> {
    let mut limits = Limits {
        plan: row.try_get(0)?,
        values: [0; 10],
        overridden: [false; 10],
        plan_values: [0; 10],
    };
    for i in 0..Limit::ALL.len() {
        limits.values[i] = row.try_get(1 + 3 * i)?;
        limits.overridden[i] = row.try_get(2 + 3 * i)?;
        limits.plan_values[i] = row.try_get(3 + 3 * i)?;
    }
    Ok(limits)
}

/// The limits in force for `account`, read now.
pub async fn load<'e, E>(db: E, account: Uuid) -> Result<Limits, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let row = sqlx::query(EFFECTIVE.as_str())
        .bind(account)
        .fetch_one(db)
        .await?;
    limits_from(&row)
}

/// What [`effective`] read, for [`CACHE_TTL`].
pub struct Cache {
    ttl: Duration,
    read: Mutex<HashMap<Uuid, (Instant, Limits)>>,
}

impl Cache {
    pub fn new(ttl: Duration) -> Cache {
        Cache {
            ttl,
            read: Mutex::new(HashMap::new()),
        }
    }

    /// The limits of `account`: what this cache read less than its time ago, else read now with
    /// `db`, a pool or the connection of a transaction.
    pub async fn get<'e, E>(&self, db: E, account: Uuid) -> Result<Limits, sqlx::Error>
    where
        E: sqlx::Executor<'e, Database = Postgres>,
    {
        let now = Instant::now();
        if let Ok(read) = self.read.lock()
            && let Some((at, limits)) = read.get(&account)
            && now.duration_since(*at) < self.ttl
        {
            return Ok(limits.clone());
        }
        let limits = load(db, account).await?;
        if let Ok(mut read) = self.read.lock() {
            if read.len() >= 100_000 {
                let ttl = self.ttl;
                read.retain(|_, (at, _)| now.duration_since(*at) < ttl);
            }
            read.insert(account, (now, limits.clone()));
        }
        Ok(limits)
    }

    /// [`Cache::get`], or when the database does not answer, the limits this cache read last for
    /// `account`, however old: a lowered limit stays lowered. An account this process never read
    /// gets the `default` plan as migration 0457 made it. A limit check never fails a request on
    /// its own.
    pub async fn get_or_last<'e, E>(&self, db: E, account: Uuid) -> Limits
    where
        E: sqlx::Executor<'e, Database = Postgres>,
    {
        match self.get(db, account).await {
            Ok(limits) => limits,
            Err(e) => {
                let last = self
                    .read
                    .lock()
                    .ok()
                    .and_then(|read| read.get(&account).map(|(_, limits)| limits.clone()));
                tracing::warn!(error = %e, %account, last_known = last.is_some(),
                    "reading an account's limits failed; using the last known");
                last.unwrap_or_else(Limits::defaults)
            }
        }
    }
}

static CACHE: LazyLock<Cache> = LazyLock::new(|| Cache::new(CACHE_TTL));

/// The limits in force for `account`, as at most [`CACHE_TTL`] ago. Every per-account check reads
/// its limit here.
pub async fn effective(pool: &PgPool, account: Uuid) -> Result<Limits, sqlx::Error> {
    CACHE.get(pool, account).await
}

/// [`effective`], reading on a miss with `db`: in a transaction, its own connection, so that a
/// caller holding one never waits for a second.
pub async fn effective_with<'e, E>(db: E, account: Uuid) -> Result<Limits, sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    CACHE.get(db, account).await
}

/// [`effective`], or the last known limits when the database does not answer
/// ([`Cache::get_or_last`]).
pub async fn effective_or_default(pool: &PgPool, account: Uuid) -> Limits {
    CACHE.get_or_last(pool, account).await
}

/// How much of its limits an account used, where QED counts it from rows: the same queries the
/// checks run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub drafts_last_hour: i64,
    pub batch_items_last_hour: i64,
    pub batch_bytes_last_hour: i64,
    pub batch_items_in_flight: i64,
}

/// How many new drafts `account` made in the last hour, across every web replica (index
/// `account_limits_native_drafts`), and the seconds until the oldest of them leaves the hour (0 for
/// none).
pub async fn drafts_window<'e, E>(db: E, account: Uuid) -> Result<(i64, u64), sqlx::Error>
where
    E: sqlx::Executor<'e, Database = Postgres>,
{
    let (made, reset): (i64, f64) = sqlx::query_as(
        "select count(*),
                coalesce(extract(epoch from min(created_at) + interval '1 hour' - now()), 0)::float8
         from candidates
         where source_id = 'native' and owner_id = $1 and created_at > now() - interval '1 hour'",
    )
    .bind(account)
    .fetch_one(db)
    .await?;
    Ok((made, reset.ceil().max(0.0) as u64))
}

/// What `account` used of the limits counted from rows; the batch counts only with `batch`, for an
/// account with a grant, and 0 without.
pub async fn usage(pool: &PgPool, account: Uuid, batch: bool) -> Result<Usage, sqlx::Error> {
    let (drafts_last_hour, _) = drafts_window(pool, account).await?;
    if !batch {
        return Ok(Usage {
            drafts_last_hour,
            batch_items_last_hour: 0,
            batch_bytes_last_hour: 0,
            batch_items_in_flight: 0,
        });
    }
    let (batch_items_last_hour, batch_bytes_last_hour): (i64, i64) =
        sqlx::query_as(super::verification_batches::RECENT)
            .bind(account)
            .fetch_one(pool)
            .await?;
    let batch_items_in_flight: i64 = sqlx::query_scalar(super::verification_batches::ACTIVE)
        .bind(account)
        .fetch_one(pool)
        .await?;
    Ok(Usage {
        drafts_last_hour,
        batch_items_last_hour,
        batch_bytes_last_hour,
        batch_items_in_flight,
    })
}

/// Whether `account` holds an enabled verification client grant. Batch limits apply only to such
/// an account: granting access is a step of its own (`qed-worker issue-verification-token`).
pub async fn has_batch_grant(pool: &PgPool, account: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "select exists (select 1 from verification_clients where owner_id = $1 and enabled)",
    )
    .bind(account)
    .fetch_one(pool)
    .await
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0} must be between 0 and {max}, not {1}", max = .0.max())]
    OutOfBounds(Limit, i64),
    #[error("QED has no account {0}: give its id or its handle, such as alice or github:alice")]
    NoAccount(String),
    #[error(
        "{0} matches accounts whose handles differ only in case; give the exact handle or the id"
    )]
    Ambiguous(String),
    #[error("QED has no plan {0}; plans are added by a migration")]
    NoPlan(String),
    #[error("name who makes the change (--by, or QED_OPERATOR)")]
    NoOperator,
    #[error("a plan has no plan of its own and no note; change its limits only")]
    PlanField,
    #[error("the note is longer than 2,000 characters")]
    NoteTooLong,
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// What a change is made to: one account, or a plan and so every account on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Account { id: Uuid, handle: Option<String> },
    Plan(String),
}

impl std::fmt::Display for Target {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Target::Account {
                id,
                handle: Some(h),
            } => write!(f, "account {h} ({id})"),
            Target::Account { id, handle: None } => write!(f, "account {id}"),
            Target::Plan(p) => write!(f, "plan {p}"),
        }
    }
}

/// The account or plan `text` names: `plan:NAME`, an identity's id, its handle (`qed:alice`,
/// `github:alice`), or a QED account's handle without its prefix (`alice`, `@alice`).
pub async fn resolve(pool: &PgPool, text: &str) -> Result<Target, Error> {
    let text = text.trim();
    if let Some(plan) = text.strip_prefix("plan:") {
        let exists: bool =
            sqlx::query_scalar("select exists (select 1 from limit_plans where name = $1)")
                .bind(plan)
                .fetch_one(pool)
                .await?;
        return if exists {
            Ok(Target::Plan(plan.into()))
        } else {
            Err(Error::NoPlan(plan.into()))
        };
    }
    let found: Option<(Uuid, Option<String>)> = if let Ok(id) = Uuid::parse_str(text) {
        sqlx::query_as("select id, handle from identities where id = $1")
            .bind(id)
            .fetch_optional(pool)
            .await?
    } else {
        let bare = text.trim_start_matches('@');
        let handle = if bare.contains(':') {
            bare.to_string()
        } else {
            format!("qed:{bare}")
        };
        // The handle as given; else the one handle that differs from it only in case. Handles are
        // unique only as written, so two may differ only in case: then the id decides.
        let exact = sqlx::query_as("select id, handle from identities where handle = $1")
            .bind(&handle)
            .fetch_optional(pool)
            .await?;
        match exact {
            Some(found) => Some(found),
            None => {
                let mut found: Vec<(Uuid, Option<String>)> = sqlx::query_as(
                    "select id, handle from identities where lower(handle) = lower($1) limit 2",
                )
                .bind(&handle)
                .fetch_all(pool)
                .await?;
                if found.len() > 1 {
                    return Err(Error::Ambiguous(text.into()));
                }
                found.pop()
            }
        }
    };
    found
        .map(|(id, handle)| Target::Account { id, handle })
        .ok_or_else(|| Error::NoAccount(text.into()))
}

/// What to change: new values for some limits, and for an account its plan and the note.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    pub values: Vec<(Limit, i64)>,
    pub plan: Option<String>,
    pub note: Option<String>,
}

impl Change {
    fn check(&self) -> Result<(), Error> {
        for (limit, value) in &self.values {
            if !(0..=limit.max()).contains(value) {
                return Err(Error::OutOfBounds(*limit, *value));
            }
        }
        if self.note.as_ref().is_some_and(|n| n.chars().count() > 2000) {
            return Err(Error::NoteTooLong);
        }
        Ok(())
    }
}

/// A change made: the row before (`None` for a new row) and after, as `account_limit_changes`
/// keeps them.
#[derive(Debug, Clone, PartialEq)]
pub struct Changed {
    pub old: Option<Value>,
    pub new: Value,
}

impl Changed {
    /// One line per field that changed: `name: old -> new`.
    pub fn lines(&self) -> Vec<String> {
        let empty = serde_json::Map::new();
        let old = self
            .old
            .as_ref()
            .and_then(Value::as_object)
            .unwrap_or(&empty);
        let new = self.new.as_object().unwrap_or(&empty);
        let mut keys: Vec<&String> = new.keys().chain(old.keys()).collect();
        keys.sort();
        keys.dedup();
        keys.into_iter()
            .filter(|k| !matches!(k.as_str(), "updated_at" | "account_id" | "name"))
            .filter_map(|k| {
                let (o, n) = (
                    old.get(k).unwrap_or(&Value::Null),
                    new.get(k).unwrap_or(&Value::Null),
                );
                (o != n).then(|| format!("{k}: {} -> {}", show(o), show(n)))
            })
            .collect()
    }
}

fn show(v: &Value) -> String {
    match v {
        Value::Null => "none".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Set `change` on `target`, and keep the change with `by` and its note. Values outside a
/// limit's bounds are refused before anything is written.
pub async fn set(
    pool: &PgPool,
    target: &Target,
    change: &Change,
    by: &str,
) -> Result<Changed, Error> {
    let mut tx = pool.begin().await?;
    let changed = set_in(&mut tx, target, change, by).await?;
    tx.commit().await?;
    Ok(changed)
}

/// [`set`] in the caller's transaction.
pub async fn set_in(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    target: &Target,
    change: &Change,
    by: &str,
) -> Result<Changed, Error> {
    change.check()?;
    let by = by.trim();
    if by.is_empty() {
        return Err(Error::NoOperator);
    }
    match target {
        Target::Plan(plan) => {
            if change.plan.is_some() || change.note.is_some() {
                return Err(Error::PlanField);
            }
            let old: Option<Value> = sqlx::query_scalar(
                "select to_jsonb(p) from limit_plans p where name = $1 for update",
            )
            .bind(plan)
            .fetch_optional(&mut **tx)
            .await?;
            let Some(old) = old else {
                return Err(Error::NoPlan(plan.clone()));
            };
            for (limit, value) in &change.values {
                sqlx::query(&format!(
                    "update limit_plans set {} = $2, updated_at = now() where name = $1",
                    limit.name()
                ))
                .bind(plan)
                .bind(value)
                .execute(&mut **tx)
                .await?;
            }
            let new: Value =
                sqlx::query_scalar("select to_jsonb(p) from limit_plans p where name = $1")
                    .bind(plan)
                    .fetch_one(&mut **tx)
                    .await?;
            record(tx, None, Some(plan), by, Some(&old), &new, None).await?;
            mirror_clients(tx, None).await?;
            Ok(Changed {
                old: Some(old),
                new,
            })
        }
        Target::Account { id, .. } => {
            if let Some(plan) = &change.plan {
                let exists: bool =
                    sqlx::query_scalar("select exists (select 1 from limit_plans where name = $1)")
                        .bind(plan)
                        .fetch_one(&mut **tx)
                        .await?;
                if !exists {
                    return Err(Error::NoPlan(plan.clone()));
                }
            }
            let old = account_row(tx, *id, true).await?;
            if old.is_none() {
                sqlx::query(
                    "insert into account_limits (account_id) values ($1)
                     on conflict (account_id) do nothing",
                )
                .bind(id)
                .execute(&mut **tx)
                .await?;
            }
            for (limit, value) in &change.values {
                sqlx::query(&format!(
                    "update account_limits set {} = $2 where account_id = $1",
                    limit.name()
                ))
                .bind(id)
                .bind(value)
                .execute(&mut **tx)
                .await?;
            }
            sqlx::query(
                "update account_limits set plan = coalesce($2, plan), note = coalesce($3, note),
                        updated_at = now()
                 where account_id = $1",
            )
            .bind(id)
            .bind(&change.plan)
            .bind(&change.note)
            .execute(&mut **tx)
            .await?;
            let new = account_row(tx, *id, false)
                .await?
                .ok_or(Error::Database(sqlx::Error::RowNotFound))?;
            record(
                tx,
                Some(*id),
                None,
                by,
                old.as_ref(),
                &new,
                change.note.as_deref(),
            )
            .await?;
            mirror_clients(tx, Some(*id)).await?;
            Ok(Changed { old, new })
        }
    }
}

/// Copy the batch limits in force into the grant's own columns of `verification_clients`, for
/// `account`'s grant, or for every grant when a plan changed. No current code reads those columns
/// (migration 0457); a replica on older code does during a rollout, and then enforces the same
/// limits. An account without a grant has no row, and nothing changes for it.
pub(crate) async fn mirror_clients(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    account: Option<Uuid>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "update verification_clients v
         set (items_per_hour, in_flight, bytes_per_hour) = (
             select coalesce(a.batch_items_per_hour, p.batch_items_per_hour),
                    coalesce(a.batch_items_in_flight, p.batch_items_in_flight),
                    coalesce(a.batch_bytes_per_hour, p.batch_bytes_per_hour)
             from (select v.owner_id as id) x
             left join account_limits a on a.account_id = x.id
             join limit_plans p on p.name = coalesce(a.plan, 'default'))
         where $1::uuid is null or v.owner_id = $1",
    )
    .bind(account)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The account's row as JSON, without `updated_at`; with `lock`, taken for update.
async fn account_row(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    id: Uuid,
    lock: bool,
) -> Result<Option<Value>, Error> {
    let sql = if lock {
        "select to_jsonb(a) - 'updated_at' from account_limits a where account_id = $1 for update"
    } else {
        "select to_jsonb(a) - 'updated_at' from account_limits a where account_id = $1"
    };
    Ok(sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await?)
}

/// Clear every override of `account`: it gets its plan's values again. Its plan stays.
pub async fn reset(
    pool: &PgPool,
    account: Uuid,
    note: Option<&str>,
    by: &str,
) -> Result<Changed, Error> {
    let by = by.trim();
    if by.is_empty() {
        return Err(Error::NoOperator);
    }
    if note.is_some_and(|n| n.chars().count() > 2000) {
        return Err(Error::NoteTooLong);
    }
    let mut tx = pool.begin().await?;
    let old: Option<Value> = sqlx::query_scalar(
        "select to_jsonb(a) - 'updated_at' from account_limits a where account_id = $1 for update",
    )
    .bind(account)
    .fetch_optional(&mut *tx)
    .await?;
    let nulls = Limit::ALL
        .iter()
        .map(|l| format!("{} = null", l.name()))
        .collect::<Vec<_>>()
        .join(", ");
    sqlx::query(&format!(
        "insert into account_limits (account_id, note) values ($1, $2)
         on conflict (account_id) do update set {nulls}, note = excluded.note, updated_at = now()"
    ))
    .bind(account)
    .bind(note)
    .execute(&mut *tx)
    .await?;
    let new: Value = sqlx::query_scalar(
        "select to_jsonb(a) - 'updated_at' from account_limits a where account_id = $1",
    )
    .bind(account)
    .fetch_one(&mut *tx)
    .await?;
    record(&mut tx, Some(account), None, by, old.as_ref(), &new, note).await?;
    mirror_clients(&mut tx, Some(account)).await?;
    tx.commit().await?;
    Ok(Changed { old, new })
}

async fn record(
    tx: &mut sqlx::Transaction<'_, Postgres>,
    account: Option<Uuid>,
    plan: Option<&str>,
    by: &str,
    old: Option<&Value>,
    new: &Value,
    note: Option<&str>,
) -> Result<(), Error> {
    sqlx::query(
        "insert into account_limit_changes (account_id, plan, changed_by, old_values, new_values, note)
         values ($1, $2, $3, $4, $5, $6)",
    )
    .bind(account)
    .bind(plan)
    .bind(by)
    .bind(old)
    .bind(new)
    .bind(note)
    .execute(&mut **tx)
    .await?;
    tracing::info!(
        account = ?account,
        plan = ?plan,
        by,
        old = %old.map(|v| v.to_string()).unwrap_or_default(),
        new = %new,
        note = note.unwrap_or_default(),
        "account limits changed"
    );
    Ok(())
}

/// A plan's values, read now.
pub async fn plan(pool: &PgPool, name: &str) -> Result<Limits, Error> {
    let columns = Limit::ALL
        .iter()
        .map(|l| format!("{0}, false, {0}", l.name()))
        .collect::<Vec<_>>()
        .join(", ");
    let row = sqlx::query(&format!(
        "select name, {columns} from limit_plans where name = $1"
    ))
    .bind(name)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| Error::NoPlan(name.into()))?;
    Ok(limits_from(&row)?)
}

/// The note the owner left on `account`'s limits, if any.
pub async fn note(pool: &PgPool, account: Uuid) -> Result<Option<String>, sqlx::Error> {
    Ok(sqlx::query_scalar::<_, Option<String>>(
        "select note from account_limits where account_id = $1",
    )
    .bind(account)
    .fetch_optional(pool)
    .await?
    .flatten())
}

/// `limits`, one line per limit: name, value, and where the value comes from.
pub fn table(limits: &Limits) -> String {
    let width = Limit::ALL
        .iter()
        .map(|l| l.name().len())
        .max()
        .unwrap_or_default();
    let mut out = format!("plan {}\n", limits.plan);
    for limit in Limit::ALL {
        let from = if limits.overridden(limit) {
            "account".to_string()
        } else {
            format!("plan {}", limits.plan)
        };
        out.push_str(&format!(
            "{:width$}  {:>14}  {from}\n",
            limit.name(),
            limits.get(limit)
        ));
    }
    out
}

#[cfg(test)]
#[path = "account_limits_tests.rs"]
mod tests;
