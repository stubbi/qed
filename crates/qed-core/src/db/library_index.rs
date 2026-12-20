//! The library index in Postgres (`migrations/0470_library_indexes.sql` to
//! `0474_library_index_uses.sql`; ADR 0057, decision 2 and Work 2; docs/library-index.md).
//!
//! An index is begun for one image digest with its parts ([`begin`]). Beginning it supersedes the
//! environment's indexes of other digests, so a request for the new digest is never answered from
//! an old one ([`ready`] answers for one digest only). A worker claims a part with a lease
//! ([`claim`]), renews it while the part's step runs ([`heartbeat`]), and ends it by loading its
//! rows ([`load`]) or with a fault ([`fail`]). Both are fenced by the part's run: a worker whose
//! lease ran out writes nothing. A worker that stops renewing loses the part to the next claim, and
//! that run uses no attempt for the first [`MAX_INTERRUPTIONS`], so restarts cost time and nothing
//! else. The rows of a superseded index are deleted in batches ([`prune`]).
//!
//! The index is search data: no verdict, listing or attestation reads it.

use sqlx::{PgPool, Postgres, QueryBuilder, Row};
use uuid::Uuid;

use crate::library_index::{Declaration, Module, Path};

/// Steps of a part that ran and failed before its fault stays.
pub const MAX_ATTEMPTS: i32 = 3;

/// Runs of a part cut off by a lease that ran out before such a run uses an attempt.
pub const MAX_INTERRUPTIONS: i32 = 40;

/// Rows a statement inserts at once. The widest row binds 29 values, under Postgres' 65,535.
const CHUNK: usize = 1000;

/// What a worker needs to begin an index.
#[derive(Debug, Clone)]
pub struct Begin<'a> {
    pub image_sha256: &'a str,
    pub environment_id: &'a str,
    pub image: &'a str,
    /// `given` or `replayed` (ADR 0058, decision 1).
    pub basis: &'a str,
    pub format: &'a str,
    pub lean_githash: &'a str,
    /// Each part's modules and their `.olean` bytes, in order.
    pub parts: &'a [(Vec<String>, u64)],
}

/// Begin the index of an image digest, unless it exists, and supersede the environment's indexes
/// of other digests. True when this call began it.
pub async fn begin(pool: &PgPool, b: &Begin<'_>) -> anyhow::Result<bool> {
    anyhow::ensure!(!b.parts.is_empty(), "an index has at least one part");
    anyhow::ensure!(
        matches!(b.basis, "given" | "replayed"),
        "a library basis is given or replayed, not {}",
        b.basis
    );
    let modules: usize = b.parts.iter().map(|(m, _)| m.len()).sum();
    let mut tx = pool.begin().await?;
    // Two new digests of the same environment must not both become current.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed:library-index:{}", b.environment_id))
        .execute(&mut *tx)
        .await?;
    let made = sqlx::query(
        "insert into library_indexes
             (image_sha256, environment_id, image, basis, format, lean_githash, parts, modules)
         values ($1, $2, $3, $4, $5, $6, $7, $8)
         on conflict (image_sha256) do nothing",
    )
    .bind(b.image_sha256)
    .bind(b.environment_id)
    .bind(b.image)
    .bind(b.basis)
    .bind(b.format)
    .bind(b.lean_githash)
    .bind(b.parts.len() as i32)
    .bind(modules as i32)
    .execute(&mut *tx)
    .await?
    .rows_affected()
        == 1;
    if !made {
        // A superseded index can be partly pruned. Never revive it, nor retire
        // the current one on behalf of a duplicate or conflicting request.
        let same: bool = sqlx::query_scalar(
            "select exists (select 1 from library_indexes
             where image_sha256 = $1 and environment_id = $2 and image = $3
               and basis = $4 and format = $5 and lean_githash = $6
               and parts = $7 and modules = $8 and state <> 'superseded')",
        )
        .bind(b.image_sha256)
        .bind(b.environment_id)
        .bind(b.image)
        .bind(b.basis)
        .bind(b.format)
        .bind(b.lean_githash)
        .bind(b.parts.len() as i32)
        .bind(modules as i32)
        .fetch_one(&mut *tx)
        .await?;
        anyhow::ensure!(
            same,
            "conflicting or superseded library index, prune before rebuilding"
        );
        tx.commit().await?;
        return Ok(false);
    }
    {
        for (c, chunk) in b.parts.chunks(CHUNK).enumerate() {
            let mut q = QueryBuilder::<Postgres>::new(
                "insert into library_index_parts (image_sha256, part, modules, olean_bytes) ",
            );
            q.push_values(chunk.iter().enumerate(), |mut row, (i, (mods, bytes))| {
                row.push_bind(b.image_sha256)
                    .push_bind((c * CHUNK + i) as i32)
                    .push_bind(mods)
                    .push_bind(*bytes as i64);
            });
            q.build().execute(&mut *tx).await?;
        }
    }
    sqlx::query(
        "update library_indexes set state = 'superseded', superseded_at = now()
         where environment_id = $1 and image_sha256 <> $2 and state <> 'superseded'",
    )
    .bind(b.environment_id)
    .bind(b.image_sha256)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(made)
}

/// A claimed part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Claim {
    pub image_sha256: String,
    pub environment_id: String,
    pub basis: String,
    pub format: String,
    pub lean_githash: String,
    pub part: i32,
    pub modules: Vec<String>,
    pub run_id: Uuid,
    pub attempt: i32,
    pub interruptions: i32,
}

/// Claim a part of a building index of `environment_id`: one that waits, or whose worker stopped
/// renewing its lease. A takeover uses no attempt while the part has interruptions left.
pub async fn claim(
    pool: &PgPool,
    environment_id: &str,
    worker: &str,
    run_id: Uuid,
    lease_secs: i64,
) -> anyhow::Result<Option<Claim>> {
    let row = sqlx::query(
        "with exhausted as (
             select p.image_sha256, p.part from library_index_parts p
             join library_indexes i using (image_sha256)
             where i.environment_id = $1 and i.state = 'building'
               and p.state = 'running' and p.lease_expires_at < now()
               and p.interruptions >= $5 and p.attempts >= $6
             order by p.part limit 1 for update of p skip locked
         ), retire as (
             update library_index_parts p set state = 'fault', worker = null,
                 lease_expires_at = null, reason = 'lease retry limit reached', updated_at = now()
             from exhausted e where p.image_sha256 = e.image_sha256 and p.part = e.part
         ), candidate as (
             select p.image_sha256, p.part
             from library_index_parts p
             join library_indexes i using (image_sha256)
             where i.environment_id = $1 and i.state = 'building'
               and p.run_after <= now()
               and (p.state = 'waiting'
                    or (p.state = 'running' and p.lease_expires_at < now()
                        and (p.interruptions < $5 or p.attempts < $6)))
             order by p.part
             limit 1
             for update of p skip locked
         )
         update library_index_parts p set
             state = 'running',
             attempts = p.attempts
                 + case when p.state = 'running' and p.interruptions < $5 then 0 else 1 end,
             interruptions = p.interruptions + case when p.state = 'running' then 1 else 0 end,
             run_id = $2, worker = $3,
             lease_expires_at = now() + make_interval(secs => $4),
             reason = null, updated_at = now()
         from candidate c, library_indexes i
         where p.image_sha256 = c.image_sha256 and p.part = c.part
           and i.image_sha256 = c.image_sha256
         returning p.image_sha256, i.environment_id, i.basis, i.format, i.lean_githash, p.part,
                   p.modules, p.run_id, p.attempts, p.interruptions",
    )
    .bind(environment_id)
    .bind(run_id)
    .bind(worker)
    .bind(lease_secs as f64)
    .bind(MAX_INTERRUPTIONS)
    .bind(MAX_ATTEMPTS)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| Claim {
        image_sha256: r.get(0),
        environment_id: r.get(1),
        basis: r.get(2),
        format: r.get(3),
        lean_githash: r.get(4),
        part: r.get(5),
        modules: r.get(6),
        run_id: r.get(7),
        attempt: r.get(8),
        interruptions: r.get(9),
    }))
}

/// Renew the lease of a running part. False when it is no longer this run's.
pub async fn heartbeat(
    pool: &PgPool,
    claim: &Claim,
    worker: &str,
    lease_secs: i64,
) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update library_index_parts set lease_expires_at = now() + make_interval(secs => $5),
                updated_at = now()
         where image_sha256 = $1 and part = $2 and run_id = $3 and worker = $4
           and state = 'running' and lease_expires_at > clock_timestamp()",
    )
    .bind(&claim.image_sha256)
    .bind(claim.part)
    .bind(claim.run_id)
    .bind(worker)
    .bind(lease_secs as f64)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// End a running part with a fault. It runs again after a backoff (30 s, doubling with each
/// attempt, up to an hour) until it failed [`MAX_ATTEMPTS`] times; then it stays a fault, and the
/// index stays building, which the status shows. False when the lease was lost.
pub async fn fail(
    pool: &PgPool,
    claim: &Claim,
    worker: &str,
    reason: &str,
) -> anyhow::Result<bool> {
    let reason: String = reason.chars().take(4000).collect();
    let r = sqlx::query(
        "update library_index_parts set
             state = case when attempts >= $5 then 'fault' else 'waiting' end,
             reason = $6, worker = null, lease_expires_at = null, updated_at = now(),
             run_after = now() + make_interval(secs => least(3600, 30 * power(2, greatest(attempts, 1) - 1)))
         where image_sha256 = $1 and part = $2 and run_id = $3 and worker = $4
           and state = 'running' and lease_expires_at > clock_timestamp()",
    )
    .bind(&claim.image_sha256)
    .bind(claim.part)
    .bind(claim.run_id)
    .bind(worker)
    .bind(MAX_ATTEMPTS)
    .bind(&reason)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// Put a running part back without using an attempt: its worker was told to stop.
pub async fn put_back(pool: &PgPool, claim: &Claim, worker: &str) -> anyhow::Result<bool> {
    let r = sqlx::query(
        "update library_index_parts set state = 'waiting', worker = null,
                lease_expires_at = null, updated_at = now(),
                attempts = greatest(attempts - 1, 0)
         where image_sha256 = $1 and part = $2 and run_id = $3 and worker = $4
           and state = 'running' and lease_expires_at > clock_timestamp()",
    )
    .bind(&claim.image_sha256)
    .bind(claim.part)
    .bind(claim.run_id)
    .bind(worker)
    .execute(pool)
    .await?;
    Ok(r.rows_affected() == 1)
}

/// What a part's step measured.
#[derive(Debug, Clone, Copy, Default)]
pub struct Measured {
    pub seconds: f64,
    pub output_bytes: u64,
}

/// Load the rows of a part, read by `qed_core::library_index::Reader`, and mark it loaded, in one
/// transaction fenced by its run. The rows of its modules that an earlier run left are replaced.
/// Once every part is loaded the index is ready. False when the lease was lost, and nothing is
/// written.
pub async fn load(
    pool: &PgPool,
    claim: &Claim,
    worker: &str,
    modules: &[Module],
    measured: Measured,
) -> anyhow::Result<bool> {
    let names: Vec<&str> = modules.iter().map(|m| m.name.as_str()).collect();
    anyhow::ensure!(
        names == claim.modules.iter().map(String::as_str).collect::<Vec<_>>(),
        "part {} of {} has other modules than its rows",
        claim.part,
        claim.image_sha256
    );
    let mut tx = pool.begin().await?;
    let held: Option<i32> = sqlx::query_scalar(
        "select part from library_index_parts
         where image_sha256 = $1 and part = $2 and run_id = $3 and worker = $4
           and state = 'running' and lease_expires_at > clock_timestamp()
         for update",
    )
    .bind(&claim.image_sha256)
    .bind(claim.part)
    .bind(claim.run_id)
    .bind(worker)
    .fetch_optional(&mut *tx)
    .await?;
    if held.is_none() {
        return Ok(false);
    }
    let image = claim.image_sha256.as_str();
    let basis = claim.basis.as_str();
    for table in [
        "library_index_modules",
        "library_index_decls",
        "library_index_syntax",
    ] {
        sqlx::query(&format!(
            "delete from {table} where image_sha256 = $1 and module = any($2)"
        ))
        .bind(image)
        .bind(&claim.modules)
        .execute(&mut *tx)
        .await?;
    }
    for chunk in modules.chunks(CHUNK) {
        let mut q = QueryBuilder::<Postgres>::new(
            "insert into library_index_modules (image_sha256, module, basis, part, imports,
                 constants, declarations, syntax, left_internal, left_auxiliary, left_sorry,
                 truncated, errors, tokens) ",
        );
        q.push_values(chunk, |mut row, m| {
            row.push_bind(image)
                .push_bind(&m.name)
                .push_bind(basis)
                .push_bind(claim.part)
                .push_bind(&m.imports)
                .push_bind(m.constants as i32)
                .push_bind(m.declarations.len() as i32)
                .push_bind(m.syntax.len() as i32)
                .push_bind(m.left_out.internal as i32)
                .push_bind((m.left_out.auxiliary + m.dropped.auxiliary) as i32)
                .push_bind((m.left_out.sorry + m.dropped.sorry) as i32)
                .push_bind(m.truncated as i32)
                .push_bind(m.errors as i32)
                .push_bind(&m.tokens);
        });
        q.build().execute(&mut *tx).await?;
    }
    let decls: Vec<(&str, &Declaration)> = modules
        .iter()
        .flat_map(|m| m.declarations.iter().map(move |d| (m.name.as_str(), d)))
        .collect();
    for chunk in decls.chunks(CHUNK) {
        let mut q = QueryBuilder::<Postgres>::new(
            "insert into library_index_decls (image_sha256, name, module, basis, kind, type_text,
                 signature, head, keys, conclusion_constants, relation, lhs_head, lhs_keys,
                 lhs_constants, rhs_head, rhs_keys, rhs_constants, constants, explicit_binders,
                 explicit_hypotheses, axioms, nonstandard_axioms, instance_class,
                 instance_priority, simp, deprecated, deprecated_by, truncated) ",
        );
        q.push_values(chunk, |mut row, (module, d)| {
            let (head, keys, consts) = parts(d.conclusion.as_ref());
            let (lhead, lkeys, lconsts) = parts(d.lhs.as_ref());
            let (rhead, rkeys, rconsts) = parts(d.rhs.as_ref());
            row.push_bind(image)
                .push_bind(&d.name)
                .push_bind(*module)
                .push_bind(basis)
                .push_bind(&d.kind)
                .push_bind(&d.type_text)
                .push_bind(&d.signature)
                .push_bind(head)
                .push_bind(keys)
                .push_bind(consts)
                .push_bind(&d.relation)
                .push_bind(lhead)
                .push_bind(lkeys)
                .push_bind(lconsts)
                .push_bind(rhead)
                .push_bind(rkeys)
                .push_bind(rconsts)
                .push_bind(&d.constants)
                .push_bind(d.explicit_binders.map(|n| n as i32))
                .push_bind(d.explicit_hypotheses.map(|n| n as i32))
                .push_bind(&d.axioms)
                .push_bind(d.nonstandard_axioms)
                .push_bind(&d.instance_class)
                .push_bind(d.instance_priority.map(|p| p as i64))
                .push_bind(d.simp)
                .push_bind(d.deprecated)
                .push_bind(&d.deprecated_by)
                .push_bind(d.truncated);
        });
        q.build().execute(&mut *tx).await?;
    }
    let syntax: Vec<(&str, &crate::library_index::SyntaxLine)> = modules
        .iter()
        .flat_map(|m| m.syntax.iter().map(move |s| (m.name.as_str(), s)))
        .collect();
    for chunk in syntax.chunks(CHUNK) {
        let mut q = QueryBuilder::<Postgres>::new(
            "insert into library_index_syntax (image_sha256, module, name, category, priority,
                 scope, tokens) ",
        );
        q.push_values(chunk, |mut row, (module, s)| {
            row.push_bind(image)
                .push_bind(*module)
                .push_bind(&s.name)
                .push_bind(&s.category)
                .push_bind(s.priority as i64)
                .push_bind(&s.scope)
                .push_bind(&s.tokens);
        });
        q.build().execute(&mut *tx).await?;
    }
    let uses: Vec<(String, u64)> = crate::library_index::use_counts(modules)
        .into_iter()
        .collect();
    for chunk in uses.chunks(CHUNK) {
        let mut q = QueryBuilder::<Postgres>::new(
            "insert into library_index_uses (image_sha256, name, uses) ",
        );
        q.push_values(chunk, |mut row, (name, n)| {
            row.push_bind(image).push_bind(name).push_bind(*n as i32);
        });
        q.push(" on conflict (image_sha256, name) do update set uses = library_index_uses.uses + excluded.uses");
        q.build().execute(&mut *tx).await?;
    }
    sqlx::query(
        "update library_index_parts set state = 'loaded', worker = null, lease_expires_at = null,
                reason = null, seconds = $3, output_bytes = $4, declarations = $5,
                updated_at = now()
         where image_sha256 = $1 and part = $2",
    )
    .bind(image)
    .bind(claim.part)
    .bind(measured.seconds)
    .bind(measured.output_bytes as i64)
    .bind(decls.len() as i32)
    .execute(&mut *tx)
    .await?;
    // Serialize the last parts without blocking the foreign keys' KEY SHARE
    // locks. The following statement gets a fresh READ COMMITTED snapshot.
    sqlx::query("select 1 from library_indexes where image_sha256 = $1 for no key update")
        .bind(image)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "update library_indexes set state = 'ready', ready_at = now()
         where image_sha256 = $1 and state = 'building'
           and not exists (select 1 from library_index_parts
                           where image_sha256 = $1 and state <> 'loaded')",
    )
    .bind(image)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(true)
}

/// A path's head, keys as stored, and constants.
fn parts(p: Option<&Path>) -> (Option<&str>, Option<Vec<String>>, Option<&Vec<String>>) {
    match p {
        Some(p) => (p.head.as_deref(), Some(p.encoded()), Some(&p.constants)),
        None => (None, None, None),
    }
}

/// An index as the status and Work 4 see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Index {
    pub image_sha256: String,
    pub environment_id: String,
    pub basis: String,
    pub state: String,
    pub parts: i32,
    pub loaded: i64,
    pub faults: i64,
}

/// The index of exactly `image_sha256`, if it is ready: the only one that may answer a request
/// for that digest.
pub async fn ready(pool: &PgPool, image_sha256: &str) -> anyhow::Result<Option<Index>> {
    Ok(status(pool, image_sha256)
        .await?
        .filter(|i| i.state == "ready"))
}

/// The index of `image_sha256` in any state, with its parts counted.
pub async fn status(pool: &PgPool, image_sha256: &str) -> anyhow::Result<Option<Index>> {
    let row = sqlx::query(
        "select i.image_sha256, i.environment_id, i.basis, i.state, i.parts,
                count(*) filter (where p.state = 'loaded'),
                count(*) filter (where p.state = 'fault')
         from library_indexes i
         left join library_index_parts p using (image_sha256)
         where i.image_sha256 = $1
         group by i.image_sha256",
    )
    .bind(image_sha256)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|r| Index {
        image_sha256: r.get(0),
        environment_id: r.get(1),
        basis: r.get(2),
        state: r.get(3),
        parts: r.get(4),
        loaded: r.get(5),
        faults: r.get(6),
    }))
}

/// Delete up to `batch` declaration rows of superseded indexes, and a superseded index whose
/// declarations are gone, with what remains of it. Returns the rows deleted; zero when nothing
/// is left to delete.
pub async fn prune(pool: &PgPool, batch: i64) -> anyhow::Result<u64> {
    let decls = sqlx::query(
        "delete from library_index_decls d
         using (select image_sha256, name from library_index_decls
                where image_sha256 in (select image_sha256 from library_indexes
                                       where state = 'superseded')
                limit $1) gone
         where d.image_sha256 = gone.image_sha256 and d.name = gone.name",
    )
    .bind(batch)
    .execute(pool)
    .await?
    .rows_affected();
    if decls > 0 {
        return Ok(decls);
    }
    let indexes = sqlx::query(
        "delete from library_indexes i
         where state = 'superseded'
           and not exists (select 1 from library_index_decls d
                           where d.image_sha256 = i.image_sha256)",
    )
    .execute(pool)
    .await?
    .rows_affected();
    Ok(indexes)
}

#[cfg(test)]
mod tests;
