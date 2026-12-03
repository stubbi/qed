//! Renames, derived from recorded runs (ADR 0106, docs/web.md "Renames and earlier statements").
//!
//! A passing public run renames a theorem the project lists when:
//!
//! - the theorem rests on a public passing QED run of another commit, and the run's fetch step found
//!   that the run's commit descends from that commit (`descends_from` in the step's outputs, sealed
//!   in its attestation). Without that evidence there is no rename: the time a candidate was made,
//!   a tag name or a date says nothing about the order of commits;
//! - the run does not declare the theorem's name;
//! - exactly one theorem the run lists has the type hash of the theorem's last declaration. With two
//!   or more there is nothing to choose between them, so no rename. The project's `deprecated`
//!   attribute decides nothing here.
//!
//! The rename is one row in `theorem_renames`, with the run's log position, and the old theorem's
//! status becomes `renamed`, resting on that run: its address answers 301 and it leaves every list.
//! A failed re-check of the run's commit in the same environment takes the run back, and with it
//! the renames: the old theorem goes back to the run of its own last declaration ([`take_back`]),
//! and the row stops counting where the site reads it. The runs, their declarations and their
//! verdicts are never touched. Every input is recorded with the runs, so replaying them in log order
//! derives the same rows.

use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use crate::attestation::Attestation;

/// A rename found in a run, before it is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rename {
    pub from_name: String,
    pub to_name: String,
    theorem_id: Uuid,
    type_sha256: String,
    from_declaration_id: Uuid,
    to_declaration_id: Uuid,
}

/// The commits a run's fetch step found its commit descends from, as its attestation records them.
pub fn descends_from(a: &Attestation) -> Vec<String> {
    a.steps
        .iter()
        .find(|s| s.name == "fetch:source")
        .and_then(|s| s.outputs.get("descends_from"))
        .and_then(|v| v.as_array())
        .map(|v| {
            v.iter()
                .filter_map(|c| c.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

/// The commits a run of the project asks the fetch step about: those its listed public theorems
/// rest on, other than `commit`, the most recently run first, at most 64. Which ones are asked
/// decides nothing; the answer does.
pub async fn commits_to_compare(
    pool: &PgPool,
    project_id: Uuid,
    commit: &str,
) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select b.commit from theorems t
         join verifications v on v.id = t.latest_verification_id
         join builds b on b.id = v.build_id
         where t.project_id = $1 and t.kind = 'declaration' and t.visibility = 'public'
           and t.status in ('verified', 'conditional') and v.visibility = 'public'
           and v.result = 'pass' and b.commit <> $2
         group by b.commit order by max(v.finished_at) desc limit 64",
    )
    .bind(project_id)
    .bind(commit)
    .fetch_all(pool)
    .await
}

/// A theorem the run moves past without declaring it.
#[derive(sqlx::FromRow)]
struct Gone {
    id: Uuid,
    name: String,
    type_sha256: String,
    declaration_id: Uuid,
}

/// A theorem of the run with a gone theorem's type.
#[derive(sqlx::FromRow)]
struct Successor {
    gone: Uuid,
    name: String,
    declaration_id: Uuid,
}

/// The renames a passing public run of the project shows, after its theorems were listed. `descends`
/// is what its fetch step found ([`descends_from`]). Reads public runs only.
pub(crate) async fn find(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    verification_id: Uuid,
    descends: &[String],
) -> anyhow::Result<Vec<Rename>> {
    if descends.is_empty() {
        return Ok(vec![]);
    }
    let gone: Vec<Gone> = sqlx::query_as(
        "select t.id, t.name, d.type_sha256, d.id as declaration_id
         from theorems t
         join declarations d on d.id = t.latest_declaration_id
         join verifications dv on dv.id = d.verification_id and dv.visibility = 'public'
         join verifications cur on cur.id = t.latest_verification_id and cur.visibility = 'public'
              and cur.result = 'pass' and cur.runner = 'qed'
         join builds cb on cb.id = cur.build_id
         where t.project_id = $1 and t.kind = 'declaration' and t.visibility = 'public'
           and t.status in ('verified', 'conditional')
           and t.latest_verification_id <> $2
           and cb.commit = any($3)
           and not exists (select 1 from declarations x where x.verification_id = $2 and x.name = t.name)",
    )
    .bind(project_id)
    .bind(verification_id)
    .bind(descends)
    .fetch_all(&mut **tx)
    .await?;
    if gone.is_empty() {
        return Ok(vec![]);
    }
    let ids: Vec<Uuid> = gone.iter().map(|g| g.id).collect();
    let names: Vec<String> = gone.iter().map(|g| g.name.clone()).collect();
    let types: Vec<String> = gone.iter().map(|g| g.type_sha256.clone()).collect();
    let found: Vec<Successor> = sqlx::query_as(
        "select g.id as gone, x.name, x.id as declaration_id
         from unnest($1::uuid[], $2::text[], $3::text[]) as g(id, name, type_sha256)
         join declarations x on x.verification_id = $4 and x.type_sha256 = g.type_sha256
              and x.kind = 'theorem' and x.name <> g.name
         join theorems tn on tn.project_id = $5 and tn.name = x.name
              and tn.latest_verification_id = $4 and tn.status in ('verified', 'conditional')
         order by g.id, x.name",
    )
    .bind(&ids)
    .bind(&names)
    .bind(&types)
    .bind(verification_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await?;
    let mut out = Vec::new();
    for g in &gone {
        let mine: Vec<&Successor> = found.iter().filter(|s| s.gone == g.id).collect();
        let [to] = mine.as_slice() else {
            continue;
        };
        out.push(Rename {
            from_name: g.name.clone(),
            to_name: to.name.clone(),
            theorem_id: g.id,
            type_sha256: g.type_sha256.clone(),
            from_declaration_id: g.declaration_id,
            to_declaration_id: to.declaration_id,
        });
    }
    Ok(out)
}

/// Mark the renamed theorems: each now rests on the run that showed the rename, as a failed
/// re-check's theorem rests on the failed run, so a re-check of the older commit cannot list the old
/// name again; its last declaration stays the one it had.
pub(crate) async fn mark(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    renames: &[Rename],
) -> anyhow::Result<()> {
    let ids: Vec<Uuid> = renames.iter().map(|r| r.theorem_id).collect();
    sqlx::query(
        "update theorems set status = 'renamed', latest_verification_id = $2 where id = any($1)",
    )
    .bind(&ids)
    .bind(verification_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Write the rows, with the log position the run's entry got in the same transaction.
pub(crate) async fn write(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    verification_id: Uuid,
    log_seq: u64,
    renames: &[Rename],
) -> anyhow::Result<()> {
    for r in renames {
        sqlx::query(
            "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                          to_declaration_id, verification_id, log_seq)
             values ($1, $2, $3, $4, $5, $6, $7, $8)
             on conflict (project_id, from_name, verification_id) do nothing",
        )
        .bind(project_id)
        .bind(&r.from_name)
        .bind(&r.to_name)
        .bind(&r.type_sha256)
        .bind(r.from_declaration_id)
        .bind(r.to_declaration_id)
        .bind(verification_id)
        .bind(log_seq as i64)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// A failed QED run of `subject` in `environment` takes back the passing runs of that subject there,
/// and with them their renames: each renamed theorem that rests on such a run goes back to the run
/// of its own last declaration, with the listing that run's judgement gave it. When a failed run of
/// that run's own subject, in its environment, took that run back too, the theorem shows `failed`
/// and rests on the newest such failed run, as the take-back of a listed theorem does. A declaration
/// with no recorded judgement (from before migration 3060) leaves the theorem `pending`, never
/// listed.
pub(crate) async fn take_back(
    tx: &mut Transaction<'_, Postgres>,
    subject_sha256: &str,
    environment_id: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "update theorems t
         set status = case when back.id is null then coalesce(d.listing, 'pending') else 'failed' end,
             latest_verification_id = coalesce(back.id, d.verification_id)
         from verifications v, declarations d
         join verifications dv on dv.id = d.verification_id
         left join lateral (
             select f.id from verifications f
             where f.subject_sha256 = dv.subject_sha256 and f.environment_id = dv.environment_id
               and f.result = 'fail' and f.runner = 'qed' and f.created_at > dv.created_at
             order by f.created_at desc limit 1) back on true
         where t.status = 'renamed' and t.latest_verification_id = v.id and v.result = 'pass'
           and v.runner = 'qed' and v.subject_sha256 = $1 and v.environment_id = $2
           and d.id = t.latest_declaration_id",
    )
    .bind(subject_sha256)
    .bind(environment_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}
