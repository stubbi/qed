//! The signer's bounded read/write adapter. A repeatable-read transaction binds
//! the entire chain, latest head, and old unanchored heads to one MVCC snapshot.
//! Ordinary writers may append concurrently. Only this role appends heads.

use anyhow::{Context as _, ensure};
use qed_core::log::{Entry, LogSigner, PublishedKey, SignedHead, publish_key};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction, pool::PoolConnection};

use super::plan::{ANCHORS_PER_PASS, StoredHead, ValidatedPlan, Validation};

const PAGE_ENTRIES: i64 = 1024;
const SIGNING_LOCK: &str = "qed:sign-log";

#[derive(sqlx::FromRow)]
struct EntryRow {
    seq: i64,
    prev: Option<String>,
    attestation_sha256: Option<String>,
    entry_sha256: Option<String>,
}
impl EntryRow {
    fn into_entry(self) -> anyhow::Result<Entry> {
        let seq = u64::try_from(self.seq).context("negative log entry sequence")?;
        Ok(Entry {
            seq,
            prev: self.prev.context("log entry prev length differs")?,
            attestation_sha256: self
                .attestation_sha256
                .context("log attestation length differs")?,
            entry_sha256: self
                .entry_sha256
                .context("log entry digest length differs")?,
        })
    }
}

#[derive(sqlx::FromRow)]
struct HeadRow {
    seq: i64,
    head: Option<String>,
    key_id: Option<String>,
    signature: Option<String>,
    unanchored: bool,
}
impl HeadRow {
    fn into_stored(self) -> anyhow::Result<StoredHead> {
        // A null bounded value will fail exact head/signature validation.
        Ok(StoredHead {
            head: SignedHead {
                seq: u64::try_from(self.seq).context("negative signed head sequence")?,
                head: self.head.unwrap_or_default(),
                key_id: self.key_id.unwrap_or_default(),
                signature: self.signature.unwrap_or_default(),
            },
            unanchored: self.unanchored,
        })
    }
}

async fn validate(
    tx: &mut Transaction<'_, Postgres>,
    signer: &LogSigner,
    anchor_enabled: bool,
) -> anyhow::Result<ValidatedPlan> {
    let latest: Option<i64> =
        sqlx::query_scalar("select seq from log_heads order by seq desc limit 1")
            .fetch_optional(&mut **tx)
            .await?;
    ensure!(
        latest.is_none_or(|seq| seq > 0),
        "invalid latest signed head sequence"
    );
    let key = signer.verifying_key();
    let mut validation = Validation::new(&key, latest.map(|seq| seq as u64), anchor_enabled);
    // Include even malformed nonpositive keys in the first page; genesis
    // checking must not silently omit them. SQL limits field sizes before transfer.
    let mut start = i64::MIN;
    loop {
        let rows: Vec<EntryRow> = sqlx::query_as(
            "select seq,
                    case when octet_length(prev)=64 then prev end as prev,
                    case when octet_length(attestation_sha256)=64 then attestation_sha256 end as attestation_sha256,
                    case when octet_length(entry_sha256)=64 then entry_sha256 end as entry_sha256
             from log_entries where seq >= $1 order by seq limit $2",
        )
        .bind(start)
        .bind(PAGE_ENTRIES)
        .fetch_all(&mut **tx)
        .await?;
        let Some(last) = rows.last().map(|row| row.seq) else {
            break;
        };

        // PK range lookup within this entry page. No all-unanchored-head vector:
        // at most one head per entry, plus a sentinel to detect a corrupt roster.
        let heads: Vec<HeadRow> = sqlx::query_as(
            "select h.seq,
                    case when octet_length(h.head)=64 then h.head end as head,
                    case when octet_length(h.key_id)=24 then h.key_id end as key_id,
                    case when octet_length(h.signature)=88 then h.signature end as signature,
                    not exists(select 1 from log_head_anchors a where a.seq=h.seq and a.service='rekor') as unanchored
             from log_heads h
             where h.seq between $1 and $2 and
                 (h.seq=$3 or ($4 and not exists(select 1 from log_head_anchors a where a.seq=h.seq and a.service='rekor')))
             order by h.seq limit $5",
        )
        .bind(start)
        .bind(last)
        .bind(latest)
        .bind(anchor_enabled)
        .bind(PAGE_ENTRIES + 1)
        .fetch_all(&mut **tx)
        .await?;
        ensure!(
            heads.len() <= rows.len(),
            "signed heads differ from the entry page"
        );
        let mut heads = heads.into_iter().peekable();
        let page_len = rows.len();
        for row in rows {
            ensure!(
                heads.peek().is_none_or(|head| head.seq >= row.seq),
                "signed head names no entry"
            );
            let signed = if heads.peek().is_some_and(|head| head.seq == row.seq) {
                Some(heads.next().context("signed head missing")?.into_stored()?)
            } else {
                None
            };
            validation.observe(row.into_entry()?, signed)?;
        }
        ensure!(heads.next().is_none(), "signed head names no entry");
        if page_len < PAGE_ENTRIES as usize || last == i64::MAX {
            break;
        }
        start = last + 1;
    }
    validation.finish()
}

async fn publish_exact_key(
    tx: &mut Transaction<'_, Postgres>,
    key: &PublishedKey,
) -> anyhow::Result<()> {
    sqlx::query("insert into signing_keys(key_id,algorithm,public_key,public_key_pem) values($1,$2,$3,$4) on conflict(key_id) do nothing")
        .bind(&key.key_id).bind(&key.algorithm).bind(&key.public_key).bind(&key.public_key_pem)
        .execute(&mut **tx).await?;
    let exact: bool = sqlx::query_scalar(
        "select exists(select 1 from signing_keys where key_id=$1 and algorithm=$2 and public_key=$3 and public_key_pem=$4)",
    )
    .bind(&key.key_id).bind(&key.algorithm).bind(&key.public_key).bind(&key.public_key_pem)
    .fetch_one(&mut **tx).await?;
    ensure!(exact, "published log key differs from the signer's key");
    Ok(())
}

pub(super) struct SigningPass {
    pub signed: Option<u64>,
    pub anchors: Vec<SignedHead>,
    pub validated_seq: u64,
    pub remaining_unsigned: u64,
    pub remaining_unanchored: u64,
}

/// Acquire the per-schema session lock before the first snapshot query; a
/// transaction-level lock query could itself establish a stale snapshot while
/// another signer commits. Never return this session to the pool: dropping or
/// cancelling it closes the connection and releases the lock at the server.
pub(super) async fn lock(pool: &PgPool) -> anyhow::Result<PoolConnection<Postgres>> {
    let mut connection = pool.acquire().await?;
    connection.close_on_drop();
    let locked: bool = sqlx::query_scalar(
        "select pg_try_advisory_lock(hashtextextended($1 || ':' || current_schema(),0))",
    )
    .bind(SIGNING_LOCK)
    .fetch_one(&mut *connection)
    .await?;
    ensure!(locked, "another signer is validating or anchoring the log");
    Ok(connection)
}

pub(super) async fn unlock(connection: &mut PgConnection) -> anyhow::Result<()> {
    let released: bool = sqlx::query_scalar(
        "select pg_advisory_unlock(hashtextextended($1 || ':' || current_schema(),0))",
    )
    .bind(SIGNING_LOCK)
    .fetch_one(connection)
    .await?;
    ensure!(released, "signer lock was not held");
    Ok(())
}

/// Commit all planned heads together after validating the full snapshot.
/// The caller holds the dedicated session lock throughout this bounded pass.
pub(super) async fn sign_snapshot(
    connection: &mut PgConnection,
    signer: &LogSigner,
    anchor_enabled: bool,
) -> anyhow::Result<SigningPass> {
    let mut tx = connection.begin().await?;
    sqlx::query("set transaction isolation level repeatable read")
        .execute(&mut *tx)
        .await?;
    let mut plan = validate(&mut tx, signer, anchor_enabled).await?;
    publish_exact_key(&mut tx, &publish_key(&signer.verifying_key())?).await?;

    let mut signed = None;
    for checkpoint in plan.checkpoints {
        let head = signer.sign_head(checkpoint.seq, &checkpoint.digest);
        let rows = sqlx::query("insert into log_heads(seq,head,key_id,signature) values($1,$2,$3,$4) on conflict(seq) do nothing")
            .bind(head.seq as i64).bind(&head.head).bind(&head.key_id).bind(&head.signature)
            .execute(&mut *tx).await?.rows_affected();
        ensure!(rows == 1, "signed checkpoint changed during insertion");
        signed = Some(head.seq);
        if anchor_enabled {
            plan.unanchored_count += 1;
            if plan.anchors.len() < ANCHORS_PER_PASS {
                plan.anchors.push(head);
            }
        }
    }
    tx.commit().await?;
    Ok(SigningPass {
        signed,
        validated_seq: plan.validated_seq,
        remaining_unsigned: plan.validated_seq - plan.last_checkpoint,
        remaining_unanchored: plan.unanchored_count - plan.anchors.len() as u64,
        anchors: plan.anchors,
    })
}

/// Confirm the retained exact signed row, chain entry and published key before
/// spending an external call. A competing signer may have already anchored it.
/// The worker role cannot rewrite any of these rows.
pub(super) async fn needs_anchor(
    connection: &mut PgConnection,
    head: &SignedHead,
    key: &PublishedKey,
) -> anyhow::Result<bool> {
    let eligible: Option<bool> = sqlx::query_scalar(
        "select not exists(select 1 from log_head_anchors a where a.seq=h.seq and a.service='rekor')
         from log_heads h join log_entries e on e.seq=h.seq
         join signing_keys k on k.key_id=h.key_id
         where h.seq=$1 and h.head=$2 and e.entry_sha256=$2 and h.key_id=$3 and h.signature=$4
           and k.algorithm=$5 and k.public_key=$6 and k.public_key_pem=$7",
    )
    .bind(head.seq as i64).bind(&head.head).bind(&head.key_id).bind(&head.signature)
    .bind(&key.algorithm).bind(&key.public_key).bind(&key.public_key_pem)
    .fetch_optional(connection).await?;
    eligible.context("validated signed head or published key changed before anchoring")
}

/// Commit one conservative attempt reservation before any external submit. The
/// dedicated session closes on cancellation; an unclear commit never leads to
/// a call. The database caps reservations across all sessions and restarts.
pub(super) async fn reserve_attempt(
    connection: &mut PgConnection,
    seq: u64,
) -> anyhow::Result<(bool, i64)> {
    let mut tx = connection.begin().await?;
    sqlx::query("set transaction isolation level read committed")
        .execute(&mut *tx)
        .await?;
    let decision = sqlx::query_as::<_, (bool, i64)>(
        "select allowed,recent_attempts from log_rekor_reserve_attempt($1)",
    )
    .bind(i64::try_from(seq)?)
    .fetch_one(&mut *tx)
    .await?;
    ensure!(
        (0..=12).contains(&decision.1)
            && if decision.0 {
                decision.1 > 0
            } else {
                decision.1 == 12
            },
        "invalid Rekor reservation decision"
    );
    tx.commit().await?;
    Ok(decision)
}
