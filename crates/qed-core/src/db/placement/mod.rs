//! Held transactional placement ledger, independent of the dispatcher. The database can fence
//! transitions but cannot establish that an old external create request can no longer execute.
//! There is intentionally no open, submit, drain-complete or release API.
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("the placement writer is no longer current")]
    Fenced,
    #[error("placement remains closed pending external reconciliation")]
    Closed,
    #[error("placement is waiting for capacity or an exact assignment")]
    Wait,
    #[error("invalid or conflicting placement identity")]
    Invalid,
    #[error("placement ledger operation failed")]
    Database(#[from] sqlx::Error),
}

type Result<T> = std::result::Result<T, Error>;
type Tx<'a> = Transaction<'a, Postgres>;
type AssignmentRow = (
    Uuid,
    i64,
    Option<String>,
    bool,
    Option<String>,
    Vec<String>,
    bool,
);
const MAX_RUNS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Writer {
    scope: Uuid,
    process: Uuid,
    epoch: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    pub grant: Uuid,
    pub run: Uuid,
    pub job_name: String,
    pub excluded: Vec<String>,
    pub required: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Assigned,
    Passive,
    Ambiguous,
}

pub struct Ledger {
    pool: PgPool,
    namespace: String,
    pool_name: String,
}

fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.as_bytes()[s.len() - 1].is_ascii_alphanumeric()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn node_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 253 && s.split('.').all(label)
}

fn uid(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && !s.chars().any(|c| c.is_control() || c.is_whitespace())
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Ledger {
    /// Scope and process authority are from a future trusted coordinator, not a request field.
    pub fn new(pool: PgPool, namespace: &str, pool_name: &str) -> Result<Self> {
        if !label(namespace) || !label(pool_name) {
            return Err(Error::Invalid);
        }
        Ok(Self {
            pool,
            namespace: namespace.into(),
            pool_name: pool_name.into(),
        })
    }

    /// Initial acquisition or compare-and-swap handoff. The trigger closes the scope on every
    /// writer change. A generation change alone is never a proof of old create-authority closure.
    pub async fn acquire(&self, process: Uuid, previous: Option<i64>) -> Result<Writer> {
        if process.is_nil() || previous.is_some_and(|n| n <= 0 || n == i64::MAX) {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let row: Option<(Uuid, i64)> = if let Some(previous) = previous {
            sqlx::query_as(
                "update run_placement_scopes
                set epoch=epoch+1, process_id=$1
                where namespace=$2 and pool=$3 and epoch=$4 and process_id<>$1
                returning id,epoch",
            )
            .bind(process)
            .bind(&self.namespace)
            .bind(&self.pool_name)
            .bind(previous)
            .fetch_optional(&mut *tx)
            .await?
        } else {
            sqlx::query_as(
                "insert into run_placement_scopes(id,namespace,pool,epoch,process_id)
                values($1,$2,$3,1,$4) on conflict(namespace,pool) do nothing returning id,epoch",
            )
            .bind(Uuid::new_v4())
            .bind(&self.namespace)
            .bind(&self.pool_name)
            .bind(process)
            .fetch_optional(&mut *tx)
            .await?
        };
        let (scope, epoch) = row.ok_or(Error::Fenced)?;
        sqlx::query("update run_placement_reservations set draining=true where scope_id=$1 and released_at is null")
            .bind(scope).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(Writer {
            scope,
            process,
            epoch,
        })
    }

    async fn lock(&self, tx: &mut Tx<'_>, writer: Writer) -> Result<bool> {
        let row: Option<(i64, Uuid, bool)> = sqlx::query_as(
            "select epoch,process_id,opened from run_placement_scopes
             where id=$1 and namespace=$2 and pool=$3 for update",
        )
        .bind(writer.scope)
        .bind(&self.namespace)
        .bind(&self.pool_name)
        .fetch_optional(&mut **tx)
        .await?;
        match row {
            Some((epoch, process, opened))
                if epoch == writer.epoch && process == writer.process =>
            {
                Ok(opened)
            }
            _ => Err(Error::Fenced),
        }
    }

    async fn open(&self, tx: &mut Tx<'_>, writer: Writer) -> Result<()> {
        if !self.lock(tx, writer).await? {
            return Err(Error::Closed);
        }
        Ok(())
    }

    async fn ambiguous(tx: &mut Tx<'_>, scope: Uuid) -> Result<bool> {
        Ok(sqlx::query_scalar(
            "select exists(select 1 from run_placement_reservations where
            scope_id=$1 and released_at is null and ambiguous)",
        )
        .bind(scope)
        .fetch_one(&mut **tx)
        .await?)
    }

    async fn grant(
        tx: &mut Tx<'_>,
        writer: Writer,
        run: Uuid,
        grant: Uuid,
        required: Option<String>,
        excluded: Vec<String>,
    ) -> Result<Grant> {
        if grant.is_nil() {
            return Err(Error::Invalid);
        }
        let job_name = format!("qed-place-{grant}");
        let n=sqlx::query("insert into run_placement_grants(id,run_id,scope_id,epoch,job_name,required_node,excluded_nodes)
            values($1,$2,$3,$4,$5,$6,$7) on conflict do nothing")
            .bind(grant).bind(run).bind(writer.scope).bind(writer.epoch).bind(&job_name)
            .bind(&required).bind(&excluded).execute(&mut **tx).await?.rows_affected();
        if n != 1 {
            return Err(Error::Invalid);
        }
        Ok(Grant {
            grant,
            run,
            job_name,
            excluded,
            required,
        })
    }

    /// The fair admission queue remains outside this ledger. Under the single scope lock,
    /// retain the run's claim and first Job name before any external create or staging authority.
    pub async fn initial(&self, writer: Writer, run: Uuid, grant: Uuid) -> Result<Grant> {
        if run.is_nil() || grant.is_nil() {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        self.open(&mut tx, writer).await?;
        if Self::ambiguous(&mut tx, writer.scope).await? {
            return Err(Error::Wait);
        }
        let nodes: Vec<Option<String>> = sqlx::query_scalar(
            "select node from run_placement_reservations
            where scope_id=$1 and released_at is null order by node",
        )
        .bind(writer.scope)
        .fetch_all(&mut *tx)
        .await?;
        if nodes.len() >= MAX_RUNS || nodes.iter().any(Option::is_none) {
            return Err(Error::Wait);
        }
        let n = sqlx::query(
            "insert into run_placement_reservations(run_id,scope_id,epoch,claim_name)
            values($1,$2,$3,$4) on conflict do nothing",
        )
        .bind(run)
        .bind(writer.scope)
        .bind(writer.epoch)
        .bind(format!("qed-run-{run}"))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(Error::Invalid);
        }
        let grant = Self::grant(
            &mut tx,
            writer,
            run,
            grant,
            None,
            nodes.into_iter().flatten().collect(),
        )
        .await?;
        tx.commit().await?;
        Ok(grant)
    }

    /// Cancellation stops new grants but establishes no external closure or drain.
    /// The exact run, claim, node (if known) and grants remain retained.
    pub async fn cancel(&self, writer: Writer, run: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        self.lock(&mut tx, writer).await?;
        let n = sqlx::query(
            "update run_placement_reservations set draining=true
            where run_id=$1 and scope_id=$2 and released_at is null",
        )
        .bind(run)
        .bind(writer.scope)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if n != 1 {
            return Err(Error::Invalid);
        }
        tx.commit().await?;
        Ok(())
    }

    /// A known run retains its node across idle gaps. No fresh selected work while any
    /// authoritative contradiction remains unresolved.
    pub async fn followup(&self, writer: Writer, run: Uuid, grant: Uuid) -> Result<Grant> {
        let mut tx = self.pool.begin().await?;
        self.open(&mut tx, writer).await?;
        if Self::ambiguous(&mut tx, writer.scope).await? {
            return Err(Error::Wait);
        }
        let row: Option<Option<String>> = sqlx::query_scalar(
            "select node from run_placement_reservations
            where run_id=$1 and scope_id=$2 and epoch=$3 and not draining and released_at is null",
        )
        .bind(run)
        .bind(writer.scope)
        .bind(writer.epoch)
        .fetch_optional(&mut *tx)
        .await?;
        let node = row.ok_or(Error::Invalid)?.ok_or(Error::Wait)?;
        let grant = Self::grant(&mut tx, writer, run, grant, Some(node), vec![]).await?;
        tx.commit().await?;
        Ok(grant)
    }

    /// Append the exact rendered Job digest once. This is not a submit permission. The
    /// future adapter must independently establish one-use external create authority.
    pub async fn bind_spec(&self, writer: Writer, grant: Uuid, sha: &str) -> Result<()> {
        if !digest(sha) {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        self.open(&mut tx, writer).await?;
        if Self::ambiguous(&mut tx, writer.scope).await? {
            return Err(Error::Wait);
        }
        let valid:bool=sqlx::query_scalar("select exists(select 1 from run_placement_grants g
            join run_placement_reservations r on r.run_id=g.run_id
            where g.id=$1 and g.scope_id=$2 and g.epoch=$3 and not r.draining and r.released_at is null)")
            .bind(grant).bind(writer.scope).bind(writer.epoch).fetch_one(&mut *tx).await?;
        if !valid {
            return Err(Error::Invalid);
        }
        sqlx::query(
            "insert into run_placement_specs(grant_id,spec_sha256)
            values($1,$2) on conflict(grant_id) do nothing",
        )
        .bind(grant)
        .bind(sha)
        .execute(&mut *tx)
        .await?;
        let actual: String =
            sqlx::query_scalar("select spec_sha256 from run_placement_specs where grant_id=$1")
                .bind(grant)
                .fetch_one(&mut *tx)
                .await?;
        if actual != sha {
            return Err(Error::Invalid);
        }
        tx.commit().await?;
        Ok(())
    }

    /// Record the exact allocated Job readback without inferring a node. A late Job can be
    /// observed by the new writer for reconciliation, but never adopted for further dispatch.
    pub async fn observe_job(
        &self,
        writer: Writer,
        grant: Uuid,
        job_uid: &str,
    ) -> Result<Observation> {
        if !uid(job_uid) {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        self.lock(&mut tx, writer).await?;
        let row: Option<(Uuid, bool)> = sqlx::query_as(
            "select g.run_id,exists(select 1 from run_placement_specs s where s.grant_id=g.id)
             from run_placement_grants g join run_placement_reservations r on r.run_id=g.run_id
             where g.id=$1 and g.scope_id=$2 and r.released_at is null",
        )
        .bind(grant)
        .bind(writer.scope)
        .fetch_optional(&mut *tx)
        .await?;
        let (run, bound) = row.ok_or(Error::Invalid)?;
        let objects: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
            "select o.grant_id,g.run_id,o.kind,o.uid from run_placement_objects o
             join run_placement_grants g on g.id=o.grant_id
             where o.scope_id=$1 and ((o.grant_id=$2 and o.kind='job') or o.uid=$3)",
        )
        .bind(writer.scope)
        .bind(grant)
        .bind(job_uid)
        .fetch_all(&mut *tx)
        .await?;
        let mut implicated = std::collections::BTreeSet::new();
        let mut known = false;
        for (owner, owner_run, kind, seen) in objects {
            if owner == grant && kind == "job" && seen == job_uid {
                known = true;
            } else {
                implicated.insert(owner_run);
            }
        }
        if !bound || !implicated.is_empty() {
            implicated.insert(run);
            let ids: Vec<_> = implicated.into_iter().collect();
            sqlx::query(
                "update run_placement_reservations set draining=true,ambiguous=true
                where scope_id=$1 and run_id=any($2) and released_at is null",
            )
            .bind(writer.scope)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Observation::Ambiguous);
        }
        if !known {
            sqlx::query(
                "insert into run_placement_objects(scope_id,grant_id,kind,uid)
                values($1,$2,'job',$3)",
            )
            .bind(writer.scope)
            .bind(grant)
            .bind(job_uid)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(Observation::Passive)
    }

    /// Passive recording of an exact Job and its controller-owned Pod assignment. The trusted
    /// future cluster adapter must verify these identities, the rendered spec and claim; the
    /// ledger cannot establish actual observation from these arguments alone. A conflicting late
    /// observation quarantines all implicated retained runs without replacing recorded identities.
    pub async fn observe(
        &self,
        writer: Writer,
        grant: Uuid,
        job_uid: &str,
        pod_uid: &str,
        node: &str,
    ) -> Result<Observation> {
        if !uid(job_uid) || !uid(pod_uid) || !node_name(node) {
            return Err(Error::Invalid);
        }
        let mut tx = self.pool.begin().await?;
        let opened = self.lock(&mut tx, writer).await?;
        let row: Option<AssignmentRow> = sqlx::query_as(
            "select g.run_id,g.epoch,r.node,r.draining,g.required_node,g.excluded_nodes,
                  exists(select 1 from run_placement_specs s where s.grant_id=g.id)
             from run_placement_grants g join run_placement_reservations r on r.run_id=g.run_id
             where g.id=$1 and g.scope_id=$2 and r.released_at is null",
        )
        .bind(grant)
        .bind(writer.scope)
        .fetch_optional(&mut *tx)
        .await?;
        let (run, epoch, prior, draining, required, excluded, bound) = row.ok_or(Error::Invalid)?;
        let objects: Vec<(Uuid, Uuid, String, String)> = sqlx::query_as(
            "select o.grant_id,g.run_id,o.kind,o.uid
            from run_placement_objects o join run_placement_grants g on g.id=o.grant_id
            where o.scope_id=$1 and (o.grant_id=$2 or o.uid=$3 or o.uid=$4)",
        )
        .bind(writer.scope)
        .bind(grant)
        .bind(job_uid)
        .bind(pod_uid)
        .fetch_all(&mut *tx)
        .await?;
        let mut implicated = std::collections::BTreeSet::new();
        let mut job_known = false;
        let mut pod_known = false;
        for (owner, owner_run, kind, seen) in objects {
            let exact = owner == grant
                && ((kind == "job" && seen == job_uid) || (kind == "pod" && seen == pod_uid));
            if exact {
                job_known |= kind == "job";
                pod_known |= kind == "pod";
            } else {
                implicated.insert(owner_run);
            }
        }
        let passive = !opened || draining || epoch != writer.epoch;
        let collision: Option<Uuid> = sqlx::query_scalar(
            "select run_id from run_placement_reservations
            where scope_id=$1 and node=$2 and run_id<>$3 and released_at is null",
        )
        .bind(writer.scope)
        .bind(node)
        .bind(run)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(other) = collision {
            implicated.insert(other);
        }
        if !implicated.is_empty()
            || job_uid == pod_uid
            || !bound
            || prior.as_deref().is_some_and(|p| p != node)
            || required.as_deref().is_some_and(|p| p != node)
            || excluded.iter().any(|p| p == node)
            || passive && !(job_known && pod_known && prior.as_deref() == Some(node))
        {
            implicated.insert(run);
            let ids: Vec<_> = implicated.into_iter().collect();
            sqlx::query(
                "update run_placement_reservations set draining=true,ambiguous=true
                where scope_id=$1 and run_id=any($2) and released_at is null",
            )
            .bind(writer.scope)
            .bind(&ids)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            return Ok(Observation::Ambiguous);
        }
        if passive {
            tx.commit().await?;
            return Ok(Observation::Passive);
        }
        for (kind, value, known) in [("job", job_uid, job_known), ("pod", pod_uid, pod_known)] {
            if !known {
                sqlx::query("insert into run_placement_objects(scope_id,grant_id,kind,uid) values($1,$2,$3,$4)")
                    .bind(writer.scope).bind(grant).bind(kind).bind(value).execute(&mut *tx).await?;
            }
        }
        sqlx::query("update run_placement_reservations set node=$1 where run_id=$2")
            .bind(node)
            .bind(run)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(Observation::Assigned)
    }
}
