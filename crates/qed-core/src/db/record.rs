//! Writing a sealed verification: the verification, its declarations, the theorems it lists, and
//! its log entry, in one transaction. This is the only code path that writes a verdict.

use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use crate::attestation::{Attestation, Subject};
use crate::listing;
use crate::log::Entry;
use crate::run::RunResult;

/// A declaration to record (what `qed_verify::analysis::Listed` holds).
#[derive(Debug, Clone)]
pub struct DeclarationRow {
    pub name: String,
    pub kind: String,
    pub module: Option<String>,
    pub line: Option<i32>,
    pub type_text: String,
    pub type_sha256: String,
    pub statement_sha256: String,
    pub value_sha256: Option<String>,
    pub axioms: Vec<String>,
    pub docstring: Option<String>,
    pub uses: Vec<String>,
    /// The `deprecated` attribute the export step read: data about the source, never a verdict.
    pub deprecated: Option<crate::deprecation::Deprecation>,
}

pub struct Recorded {
    pub verification_id: Uuid,
    pub log_entry: Entry,
}

/// The advisory lock that serialises appends to the log.
const LOG_LOCK: i64 = 0x0051_4544_5f4c_4f47; // "QED_LOG"

/// Append an attestation digest to the log, in the caller's transaction.
pub async fn append_log(
    tx: &mut Transaction<'_, Postgres>,
    verification_id: Uuid,
    attestation_sha256: &str,
) -> anyhow::Result<Entry> {
    sqlx::query("select pg_advisory_xact_lock($1)")
        .bind(LOG_LOCK)
        .execute(&mut **tx)
        .await?;
    let last = sqlx::query("select seq, prev, attestation_sha256, entry_sha256 from log_entries order by seq desc limit 1")
        .fetch_optional(&mut **tx)
        .await?;
    let prev = match last {
        Some(r) => Some(Entry {
            seq: r.try_get::<i64, _>("seq")? as u64,
            prev: r.try_get("prev")?,
            attestation_sha256: r.try_get("attestation_sha256")?,
            entry_sha256: r.try_get("entry_sha256")?,
        }),
        None => None,
    };
    let e = Entry::next(prev.as_ref(), attestation_sha256);
    sqlx::query("insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256) values ($1, $2, $3, $4, $5)")
        .bind(e.seq as i64)
        .bind(&e.prev)
        .bind(verification_id)
        .bind(&e.attestation_sha256)
        .bind(&e.entry_sha256)
        .execute(&mut **tx)
        .await?;
    Ok(e)
}

/// Rows per insert statement: large exports are written in batches of this many.
const BATCH: usize = 5000;

/// Insert the declarations of a verification in batches (`unnest`), record each distinct statement
/// once in `statements`, and return the new ids in the order of `rows`.
async fn insert_declarations(
    tx: &mut Transaction<'_, Postgres>,
    vid: Uuid,
    rows: &[DeclarationRow],
    judgements: &[Option<listing::Judgement>],
) -> anyhow::Result<Vec<Uuid>> {
    let mut ids = Vec::with_capacity(rows.len());
    for (chunk, js) in rows.chunks(BATCH).zip(judgements.chunks(BATCH)) {
        let col =
            |f: &dyn Fn(&DeclarationRow) -> String| chunk.iter().map(f).collect::<Vec<String>>();
        let names = col(&|d| d.name.clone());
        let kinds = col(&|d| d.kind.clone());
        let modules: Vec<Option<String>> = chunk.iter().map(|d| d.module.clone()).collect();
        let lines: Vec<Option<i32>> = chunk.iter().map(|d| d.line).collect();
        let type_texts = col(&|d| d.type_text.clone());
        let type_shas = col(&|d| d.type_sha256.clone());
        let value_shas: Vec<Option<String>> =
            chunk.iter().map(|d| d.value_sha256.clone()).collect();
        let axioms: Vec<serde_json::Value> =
            chunk.iter().map(|d| serde_json::json!(d.axioms)).collect();
        let docs: Vec<Option<String>> = chunk.iter().map(|d| d.docstring.clone()).collect();
        let uses: Vec<serde_json::Value> =
            chunk.iter().map(|d| serde_json::json!(d.uses)).collect();
        let stmts = col(&|d| d.statement_sha256.clone());
        let deprecated: Vec<bool> = chunk.iter().map(|d| d.deprecated.is_some()).collect();
        let since: Vec<Option<String>> = chunk
            .iter()
            .map(|d| d.deprecated.as_ref().and_then(|x| x.since.clone()))
            .collect();
        let replacement: Vec<Option<String>> = chunk
            .iter()
            .map(|d| d.deprecated.as_ref().and_then(|x| x.replacement.clone()))
            .collect();
        let listings: Vec<Option<String>> = js
            .iter()
            .map(|j| j.as_ref().map(|j| j.status.to_string()))
            .collect();
        let kernels: Vec<serde_json::Value> = js
            .iter()
            .map(|j| {
                j.as_ref()
                    .map(|j| serde_json::json!(j.kernels))
                    .unwrap_or_else(|| serde_json::json!({}))
            })
            .collect();
        // Names are unique in one export, so the returned rows are matched by name.
        let got: Vec<(String, Uuid)> = sqlx::query_as(
            "insert into declarations (verification_id, name, kind, module, line, type_text, type_sha256, value_sha256, axioms,
                                       docstring, uses, statement_sha256, kernels, deprecated, deprecated_since,
                                       deprecated_replacement, listing)
             select $1, u.name, u.kind, u.module, u.line, u.type_text, u.type_sha256, u.value_sha256,
                    array(select jsonb_array_elements_text(u.axioms)), u.doc,
                    array(select jsonb_array_elements_text(u.uses)), u.stmt, u.kernels, u.deprecated, u.since,
                    u.replacement, u.listing
             from unnest($2::text[], $3::text[], $4::text[], $5::int[], $6::text[], $7::text[], $8::text[], $9::jsonb[],
                         $10::text[], $11::jsonb[], $12::text[], $13::jsonb[], $14::bool[], $15::text[], $16::text[],
                         $17::text[])
                  as u(name, kind, module, line, type_text, type_sha256, value_sha256, axioms, doc, uses, stmt, kernels,
                       deprecated, since, replacement, listing)
             returning name, id",
        )
        .bind(vid)
        .bind(&names)
        .bind(&kinds)
        .bind(&modules)
        .bind(&lines)
        .bind(&type_texts)
        .bind(&type_shas)
        .bind(&value_shas)
        .bind(&axioms)
        .bind(&docs)
        .bind(&uses)
        .bind(&stmts)
        .bind(&kernels)
        .bind(&deprecated)
        .bind(&since)
        .bind(&replacement)
        .bind(&listings)
        .fetch_all(&mut **tx)
        .await?;
        let by_name: std::collections::HashMap<String, Uuid> = got.into_iter().collect();
        for n in &names {
            let id = by_name
                .get(n)
                .ok_or_else(|| anyhow::anyhow!("declaration {n} was not written"))?;
            ids.push(*id);
        }
        // One row per distinct statement, wherever it occurs.
        sqlx::query(
            "insert into statements (statement_sha256, type_sha256, type_text)
             select distinct on (u.stmt) u.stmt, u.type_sha256, u.type_text
             from unnest($1::text[], $2::text[], $3::text[]) as u(stmt, type_sha256, type_text)
             where u.stmt <> ''
             on conflict (statement_sha256) do nothing",
        )
        .bind(&stmts)
        .bind(&type_shas)
        .bind(&type_texts)
        .execute(&mut **tx)
        .await?;
    }
    Ok(ids)
}

/// Record a sealed run. `project_id` is the project the candidate belongs to (for a pair, the
/// project of the repository the pair comes from). The caller passes its transaction so that the job
/// can be completed in it: a worker that lost its lease writes nothing.
#[allow(clippy::too_many_arguments)]
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    candidate_id: Option<Uuid>,
    project_id: Option<Uuid>,
    attestation: &Attestation,
    declarations: &[DeclarationRow],
) -> anyhow::Result<Recorded> {
    anyhow::ensure!(
        attestation.check_seal(),
        "the attestation's seal does not hold"
    );
    let a = attestation;
    let visibility: String = match candidate_id {
        Some(c) => {
            sqlx::query_scalar("select visibility from candidates where id = $1")
                .bind(c)
                .fetch_one(&mut **tx)
                .await?
        }
        None => "public".into(),
    };
    let build_id: Option<Uuid> = match (&a.subject, project_id) {
        (Subject::Project(p), Some(pid)) => {
            let r = sqlx::query(
                "insert into builds (project_id, commit, environment_id, toolchain, manifest_sha256, visibility)
                 values ($1, $2, $3, $4, $5, $6)
                 on conflict (project_id, commit, toolchain) do update set manifest_sha256 = excluded.manifest_sha256
                 returning id",
            )
            .bind(pid)
            .bind(&p.commit)
            .bind(&a.environment.id)
            .bind(&a.environment.toolchain)
            .bind(&p.manifest_sha256)
            .bind(&visibility)
            .fetch_one(&mut **tx)
            .await?;
            Some(r.try_get("id")?)
        }
        _ => None,
    };
    let kernels: Vec<serde_json::Value> = a
        .steps
        .iter()
        .filter(|s| matches!(s.kind, crate::run::StepKind::Kernel | crate::run::StepKind::Compare))
        .map(|s| {
            serde_json::json!({"name": s.name, "verdict": s.verdict.as_str(), "counts": s.counts,
                "version": s.outputs.get("version"), "from": s.outputs.get("from"), "seconds": s.wall_ms / 1000})
        })
        .collect();
    let stats = serde_json::json!({
        "wall_ms": a.steps.iter().map(|s| s.wall_ms).sum::<u64>(),
        "cpu_ms": a.steps.iter().map(|s| s.cpu_ms).sum::<u64>(),
        "peak_memory_bytes": a.steps.iter().map(|s| s.peak_memory_bytes).max().unwrap_or(0),
        "declarations": a.evidence.declarations.count,
    });
    let kind = match a.subject {
        Subject::Pair(_) => "pair",
        Subject::Project(_) => "project",
    };
    let vid: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version, started_at, finished_at, result,
                                    reason, kernels, stats, attestation, attestation_sha256, kind, runner, subject_sha256,
                                    run_id, visibility)
         values ($1, $2, $3, $4, $5::timestamptz, $6::timestamptz, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         returning id",
    )
    .bind(candidate_id)
    .bind(build_id)
    .bind(&a.environment.id)
    .bind(&a.environment.verifier)
    .bind(&a.run.started_at)
    .bind(&a.run.finished_at)
    .bind(a.claim.result.as_str())
    .bind(if a.claim.reason.is_empty() { None } else { Some(a.claim.reason.clone()) })
    .bind(serde_json::Value::Array(kernels))
    .bind(&stats)
    .bind(serde_json::to_value(a)?)
    .bind(&a.attestation_sha256)
    .bind(kind)
    .bind(&a.run.runner)
    .bind(a.subject.digest()?)
    .bind(run_id)
    .bind(&visibility)
    .fetch_one(&mut **tx)
    .await?;
    // Each declaration is judged on its own (crate::listing); a run that did not pass judges none.
    let counted = if a.claim.result == RunResult::Pass {
        listing::counted_kernels(a)
    } else {
        Vec::new()
    };
    let judgements: Vec<Option<listing::Judgement>> = declarations
        .iter()
        .map(|d| (a.claim.result == RunResult::Pass).then(|| listing::judge(&d.axioms, &counted)))
        .collect();
    let ids = insert_declarations(tx, vid, declarations, &judgements).await?;
    let mut decl_ids: Vec<(&DeclarationRow, Uuid, &'static str)> = Vec::new();
    for ((d, id), j) in declarations.iter().zip(ids).zip(&judgements) {
        let status = j.as_ref().map(|j| j.status).unwrap_or("pending");
        decl_ids.push((d, id, status));
    }
    // Theorems: a passing run lists what it proved; a run that did not pass changes no listing.
    let mut renamed: Option<(Uuid, Vec<super::renames::Rename>)> = None;
    if a.claim.result == RunResult::Pass
        && let Some(pid) = project_id
    {
        let slug_project: String = sqlx::query_scalar("select slug from projects where id = $1")
            .bind(pid)
            .fetch_one(&mut **tx)
            .await?;
        match &a.subject {
            Subject::Pair(p) => {
                if let Some((d, did, status)) = decl_ids.first() {
                    upsert_theorem(
                        tx,
                        &Listing {
                            project_id: pid,
                            project_slug: &slug_project,
                            name: &p.target,
                            kind: "pair",
                            polarity: a.claim.polarity.as_deref(),
                            status,
                            declaration: d,
                            declaration_id: *did,
                            verification_id: vid,
                            visibility: &visibility,
                        },
                    )
                    .await?;
                }
            }
            Subject::Project(_) => {
                for (d, did, status) in &decl_ids {
                    if d.kind == "theorem" {
                        upsert_theorem(
                            tx,
                            &Listing {
                                project_id: pid,
                                project_slug: &slug_project,
                                name: &d.name,
                                kind: "declaration",
                                polarity: None,
                                status,
                                declaration: d,
                                declaration_id: *did,
                                verification_id: vid,
                                visibility: &visibility,
                            },
                        )
                        .await?;
                    }
                }
                // A public run of a commit that descends from the one a listed theorem rests on,
                // that no longer declares its name, where exactly one theorem of the run has its
                // type, renames it (db::renames). The rows are written with the run's log position
                // below.
                if visibility == "public" {
                    let found =
                        super::renames::find(tx, pid, vid, &super::renames::descends_from(a))
                            .await?;
                    super::renames::mark(tx, vid, &found).await?;
                    renamed = Some((pid, found));
                }
            }
        }
    }
    // A run that a counted kernel or check rejected, of the same subject in the same environment as
    // the passing run a theorem is listed by, takes the listing back: the theorem is `failed`,
    // never listed or indexed, and its latest verification is the failed one. A fault is no verdict
    // and changes nothing (docs/architecture.md, "Re-verification"). A renamed theorem rests on the
    // run that no longer declared it, so that run's failure says nothing about it.
    if a.claim.result == RunResult::Fail {
        sqlx::query(
            "update theorems t set status = 'failed', latest_verification_id = $1
             from verifications v
             where t.latest_verification_id = v.id and v.result = 'pass' and v.runner = 'qed'
               and v.subject_sha256 = $2 and v.environment_id = $3 and $4 = 'qed'
               and t.status <> 'renamed'",
        )
        .bind(vid)
        .bind(a.subject.digest()?)
        .bind(&a.environment.id)
        .bind(&a.run.runner)
        .execute(&mut **tx)
        .await?;
    }
    // The failed run takes back the renames of the runs it takes back.
    if a.claim.result == RunResult::Fail && a.run.runner == "qed" {
        super::renames::take_back(tx, &a.subject.digest()?, &a.environment.id).await?;
    }
    let entry = append_log(tx, vid, &a.attestation_sha256).await?;
    if let Some((pid, found)) = &renamed {
        super::renames::write(tx, *pid, vid, entry.seq, found).await?;
    }
    sqlx::query("update runs set state = 'finished', result = $2, verification_id = $3, subject_sha256 = $4, finished_at = now(), updated_at = now() where id = $1")
        .bind(run_id)
        .bind(a.claim.result.as_str())
        .bind(vid)
        .bind(a.subject.digest()?)
        .execute(&mut **tx)
        .await?;
    // A run in another environment than the one the candidate last passed in is another check:
    // it is recorded and logged, and changes neither the listing nor the candidate (COR2-06).
    let elsewhere = match candidate_id {
        Some(c) => sqlx::query_scalar::<_, String>(
            "select environment_id from verifications
             where candidate_id = $1 and result = 'pass' and runner = 'qed' and id <> $2
               and environment_id is not null
             order by finished_at desc limit 1",
        )
        .bind(c)
        .bind(vid)
        .fetch_optional(&mut **tx)
        .await?
        .is_some_and(|env| env != a.environment.id),
        None => false,
    };
    if let Some(c) = candidate_id.filter(|_| !elsewhere) {
        let state = match a.claim.result {
            RunResult::Pass => "verified",
            RunResult::Fail => "failed",
            RunResult::Fault => "fault",
        };
        super::registry::set_candidate_state(
            &mut **tx,
            c,
            state,
            if a.claim.reason.is_empty() {
                None
            } else {
                Some(&a.claim.reason)
            },
        )
        .await?;
    }
    Ok(Recorded {
        verification_id: vid,
        log_entry: entry,
    })
}

/// What a passing run lists for one theorem.
struct Listing<'a> {
    project_id: Uuid,
    project_slug: &'a str,
    name: &'a str,
    kind: &'a str,
    polarity: Option<&'a str>,
    status: &'a str,
    declaration: &'a DeclarationRow,
    declaration_id: Uuid,
    verification_id: Uuid,
    visibility: &'a str,
}

async fn upsert_theorem(tx: &mut Transaction<'_, Postgres>, l: &Listing<'_>) -> anyhow::Result<()> {
    // first_verified_at is the first run that listed the theorem: verified or conditional. An
    // incomplete or unchecked run never sets it, and no later run moves it.
    // A theorem moves only to a run of the subject it rests on now or of a newer one, by when
    // the candidate was created: a re-check of an older commit (a sample sweep's) adds a run to
    // the history and never takes the theorem back to that commit's statement (COR2-02).
    let moved: Option<Uuid> = sqlx::query_scalar(
        "insert into theorems (project_id, name, slug, status, kind, polarity, latest_declaration_id, latest_verification_id,
                               statement_sha256, first_verified_at, last_verified_at, visibility)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                 case when $4 in ('verified', 'conditional') then now() end, now(), $10)
         on conflict (project_id, name) do update set status = excluded.status, kind = excluded.kind, polarity = excluded.polarity,
             latest_declaration_id = excluded.latest_declaration_id, latest_verification_id = excluded.latest_verification_id,
             statement_sha256 = excluded.statement_sha256, last_verified_at = now(),
             first_verified_at = coalesce(theorems.first_verified_at, excluded.first_verified_at)
         where not exists (
             select 1 from verifications cur
             join candidates cc on cc.id = cur.candidate_id
             join verifications nv on nv.id = excluded.latest_verification_id
             join candidates nc on nc.id = nv.candidate_id
             where cur.id = theorems.latest_verification_id and cc.id <> nc.id
               and cc.created_at > nc.created_at)
         returning id",
    )
    .bind(l.project_id)
    .bind(l.name)
    .bind(format!("{}/{}", l.project_slug, l.name))
    .bind(l.status)
    .bind(l.kind)
    .bind(l.polarity)
    .bind(l.declaration_id)
    .bind(l.verification_id)
    .bind(&l.declaration.statement_sha256)
    .bind(l.visibility)
    .fetch_optional(&mut **tx)
    .await?;
    if moved.is_none() {
        return Ok(());
    }
    // The title is the docstring's first paragraph, shown as the author's words. Search covers the
    // name, the title, the docstring and the statement, as the site's queries read them.
    let doc = l.declaration.docstring.as_deref().map(str::trim);
    let title = doc
        .and_then(|d| d.split("\n\n").next())
        .map(str::trim)
        .filter(|t| !t.is_empty());
    sqlx::query(&format!(
        "update theorems set title = $3, search = {} where project_id = $1 and name = $2",
        crate::read::search::search_vector_sql(4)
    ))
    .bind(l.project_id)
    .bind(l.name)
    .bind(title)
    .bind(crate::read::search::name_text(l.name))
    .bind(title)
    .bind(doc)
    .bind(&l.declaration.type_text)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Every log entry from 1, for re-checking the chain.
pub async fn all_entries(pool: &sqlx::PgPool) -> anyhow::Result<Vec<Entry>> {
    let rows = sqlx::query(
        "select seq, prev, attestation_sha256, entry_sha256 from log_entries order by seq",
    )
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(Entry {
                seq: r.try_get::<i64, _>("seq")? as u64,
                prev: r.try_get("prev")?,
                attestation_sha256: r.try_get("attestation_sha256")?,
                entry_sha256: r.try_get("entry_sha256")?,
            })
        })
        .collect()
}

/// What re-checking the whole log found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogCheck {
    pub entries: u64,
    pub head: Option<String>,
}

/// Re-check every link of the log, and that every entry's attestation, as stored with its
/// verification, still has the digest the log sealed. An attestation edited in the database after
/// the fact is found here.
pub async fn check_log(pool: &sqlx::PgPool) -> anyhow::Result<LogCheck> {
    let entries = all_entries(pool).await?;
    let head = crate::log::verify_chain(&entries)
        .map_err(|e| anyhow::anyhow!("the chain is broken: {e}"))?;
    let rows = sqlx::query(
        "select e.seq, e.attestation_sha256, v.attestation from log_entries e join verifications v on v.id = e.verification_id order by e.seq",
    )
    .fetch_all(pool)
    .await?;
    anyhow::ensure!(
        rows.len() == entries.len(),
        "{} log entries but {} verifications behind them",
        entries.len(),
        rows.len()
    );
    for r in rows {
        let seq: i64 = r.try_get("seq")?;
        let sealed: String = r.try_get("attestation_sha256")?;
        let att: Attestation = serde_json::from_value(r.try_get("attestation")?).map_err(|e| {
            anyhow::anyhow!("entry {seq}: the stored attestation does not parse: {e}")
        })?;
        anyhow::ensure!(
            att.check_seal(),
            "entry {seq}: the stored attestation's content does not match its own digest"
        );
        anyhow::ensure!(
            att.attestation_sha256 == sealed,
            "entry {seq}: the stored attestation is not the one the log sealed"
        );
    }
    Ok(LogCheck {
        entries: entries.len() as u64,
        head: head.map(|h| h.entry_sha256),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn large_exports_are_written_in_batches_and_statements_once() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let vid: Uuid = sqlx::query_scalar("insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
             values ('test', now(), now(), 'fail', '{}', 'x') returning id")
            .fetch_one(&pool)
            .await
            .unwrap();
        let rows: Vec<DeclarationRow> = (0..BATCH + 7)
            .map(|i| DeclarationRow {
                name: format!("X.d{i}"),
                kind: "theorem".into(),
                module: Some("X".into()),
                line: Some(i as i32),
                type_text: "True".into(),
                type_sha256: "ab".repeat(32),
                // two distinct statements across all the rows
                statement_sha256: if i % 2 == 0 {
                    "cd".repeat(32)
                } else {
                    "ef".repeat(32)
                },
                value_sha256: None,
                axioms: vec!["propext".into()],
                docstring: None,
                uses: vec!["True".into()],
                deprecated: None,
            })
            .collect();
        let judgements = vec![None; rows.len()];
        let mut tx = pool.begin().await.unwrap();
        let ids = insert_declarations(&mut tx, vid, &rows, &judgements)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(ids.len(), rows.len());
        let (name, axioms): (String, Vec<String>) =
            sqlx::query_as("select name, axioms from declarations where id = $1")
                .bind(ids[BATCH + 3])
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            (name.as_str(), axioms),
            (
                format!("X.d{}", BATCH + 3).as_str(),
                vec!["propext".to_string()]
            )
        );
        let n: i64 = sqlx::query_scalar("select count(*) from statements")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 2);
    }

    /// A theorem is first verified when a run first lists it verified or conditional. Runs that
    /// list it incomplete or unchecked do not set the date, and later runs never move it.
    #[tokio::test]
    async fn first_verified_at_is_the_first_verified_or_conditional_run() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        let pid: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ('p', 's', 'p') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let vid: Uuid = sqlx::query_scalar("insert into verifications (verifier_version, started_at, finished_at, result, attestation, attestation_sha256)
             values ('test', now(), now(), 'pass', '{}', 'x') returning id")
            .fetch_one(&pool)
            .await
            .unwrap();
        let row = DeclarationRow {
            name: "X.t".into(),
            kind: "theorem".into(),
            module: Some("X".into()),
            line: Some(1),
            type_text: "True".into(),
            type_sha256: "ab".repeat(32),
            statement_sha256: "cd".repeat(32),
            value_sha256: None,
            axioms: vec![],
            docstring: None,
            uses: vec![],
            deprecated: None,
        };
        let mut tx = pool.begin().await.unwrap();
        let did = insert_declarations(&mut tx, vid, std::slice::from_ref(&row), &[None])
            .await
            .unwrap()[0];
        tx.commit().await.unwrap();
        let first = |name: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
                    "select first_verified_at from theorems where project_id = $1 and name = $2",
                )
                .bind(pid)
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let list = |name: &'static str, status: &'static str| {
            let pool = pool.clone();
            let row = row.clone();
            async move {
                let mut tx = pool.begin().await.unwrap();
                let row = DeclarationRow {
                    name: name.into(),
                    ..row.clone()
                };
                upsert_theorem(
                    &mut tx,
                    &Listing {
                        project_id: pid,
                        project_slug: "p",
                        name,
                        kind: "declaration",
                        polarity: None,
                        status,
                        declaration: &row,
                        declaration_id: did,
                        verification_id: vid,
                        visibility: "public",
                    },
                )
                .await
                .unwrap();
                tx.commit().await.unwrap();
            }
        };
        list("X.t", "incomplete").await;
        assert_eq!(first("X.t").await, None, "incomplete is not verified");
        list("X.t", "unchecked").await;
        assert_eq!(first("X.t").await, None, "unchecked is not verified");
        list("X.t", "verified").await;
        let at = first("X.t").await.expect("verified now");
        list("X.t", "incomplete").await;
        list("X.t", "conditional").await;
        assert_eq!(first("X.t").await, Some(at), "the first date stays");
        list("X.c", "conditional").await;
        assert!(
            first("X.c").await.is_some(),
            "conditional is listed, so it counts"
        );
    }

    #[tokio::test]
    async fn a_recorded_run_is_in_the_log_and_an_edit_is_found() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let empty = serde_json::json!({});
        let none = serde_json::json!([]);
        let env = crate::db::registry::EnvironmentRow {
            id: "v4.36.0-00000000",
            toolchain: "leanprover/lean4:v4.36.0",
            packages: &empty,
            image_digest: None,
            kernels: &none,
            kernel_profile: "p",
            reference_sha256: "r",
        };
        crate::db::registry::upsert_environment(&pool, &env)
            .await
            .unwrap();
        let a = crate::attestation::tests::sample().seal().unwrap();
        let run = Uuid::new_v4();
        crate::db::runs::create_run(&pool, run, None, None, "pair", "qed", "v4.36.0-00000000")
            .await
            .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let rows = vec![DeclarationRow {
            name: "Cat.solution".into(),
            kind: "theorem".into(),
            module: None,
            line: None,
            type_text: String::new(),
            type_sha256: "ab".repeat(32),
            statement_sha256: "cd".repeat(32),
            value_sha256: None,
            axioms: vec![],
            docstring: None,
            uses: vec![],
            deprecated: None,
        }];
        let r = record(&mut tx, run, None, None, &a, &rows).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(r.log_entry.seq, 1);
        let c = check_log(&pool).await.unwrap();
        assert_eq!(c.entries, 1);
        let n: i64 = sqlx::query_scalar("select count(*) from statements")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 1, "the statement is recorded once");
        let found = crate::db::lookup::proved(
            &pool,
            crate::db::lookup::By::Statement,
            &"cd".repeat(32),
            10,
        )
        .await
        .unwrap();
        assert_eq!(found.len(), 1, "the statement is found by its hash");
        // Edit the stored attestation after the fact, as a compromised admin might.
        sqlx::query("update verifications set attestation = jsonb_set(attestation, '{claim,reason}', '\"edited\"')")
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            check_log(&pool).await.is_err(),
            "an edited attestation is found"
        );
    }

    use crate::attestation::{Attestation, ProjectSubject};
    use crate::run::{RunResult, StepKind, StepRecord, StepVerdict};

    fn kernel_step(
        name: &str,
        family: &str,
        own: bool,
        counts: bool,
        v: StepVerdict,
    ) -> StepRecord {
        let mut s = crate::attestation::tests::sample().steps[0].clone();
        s.name = format!("kernel:{name}");
        s.kind = StepKind::Kernel;
        s.verdict = v;
        s.counts = counts;
        s.exit_code = Some(if v == StepVerdict::Ok { 0 } else { 1 });
        s.outputs.insert("family".into(), serde_json::json!(family));
        s.outputs.insert("own".into(), serde_json::json!(own));
        s
    }

    /// A project run at `commit` in `env`, as v4.33.1 records one: two counted module kernels and
    /// advisory export kernels.
    fn project_run(commit: &str, env: &str, steps: Vec<StepRecord>) -> Attestation {
        let mut a = crate::attestation::tests::sample();
        a.subject = Subject::Project(ProjectSubject {
            source: "s".into(),
            external_id: "p".into(),
            repo: "https://github.com/o/p".into(),
            commit: commit.into(),
            toolchain_file: "leanprover/lean4:v4.33.1".into(),
            manifest_sha256: String::new(),
        });
        a.environment.id = env.into();
        a.claim.result = RunResult::of_steps(&steps);
        a.claim.polarity = None;
        a.steps = steps;
        a.run.run_id = Uuid::new_v4().to_string();
        a.seal().unwrap()
    }

    fn v433(lean4lean: StepVerdict) -> Vec<StepRecord> {
        vec![
            kernel_step("lean-4.33.1", "lean", true, true, StepVerdict::Ok),
            kernel_step("lean4lean-4.33.1", "lean4lean", false, true, lean4lean),
            kernel_step("nanoda-4.36", "nanoda", false, false, StepVerdict::Ok),
            kernel_step("con-leche-4.36", "con", false, false, StepVerdict::Rejected),
        ]
    }

    fn theorem_row(name: &str, doc: Option<&str>, type_text: &str) -> DeclarationRow {
        DeclarationRow {
            name: name.into(),
            kind: "theorem".into(),
            module: Some("Demo".into()),
            line: Some(1),
            type_text: type_text.into(),
            type_sha256: "ab".repeat(32),
            statement_sha256: format!("{:0>64}", name.len()),
            value_sha256: None,
            axioms: vec![],
            docstring: doc.map(String::from),
            uses: vec![],
            deprecated: None,
        }
    }

    async fn setup(pool: &sqlx::PgPool) -> Uuid {
        for env in ["v4.33.1-core", "v4.36.0-core"] {
            let empty = serde_json::json!({});
            let none = serde_json::json!([]);
            crate::db::registry::upsert_environment(
                pool,
                &crate::db::registry::EnvironmentRow {
                    id: env,
                    toolchain: "leanprover/lean4:v4.33.1",
                    packages: &empty,
                    image_digest: None,
                    kernels: &none,
                    kernel_profile: "p",
                    reference_sha256: "r",
                },
            )
            .await
            .unwrap();
        }
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ('demo', 's', 'demo') returning id",
        )
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn record_run(
        pool: &sqlx::PgPool,
        pid: Uuid,
        a: &Attestation,
        rows: &[DeclarationRow],
    ) -> Uuid {
        let mut tx = pool.begin().await.unwrap();
        let r = record(&mut tx, Uuid::new_v4(), None, Some(pid), a, rows)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        r.verification_id
    }

    async fn theorem(pool: &sqlx::PgPool, name: &str) -> Option<(String, Uuid)> {
        sqlx::query_as("select status, latest_verification_id from theorems where name = $1")
            .bind(name)
            .fetch_optional(pool)
            .await
            .unwrap()
    }

    /// Only counted kernels that accepted decide a listing: advisory kernels never count.
    #[test]
    fn counted_kernels_are_the_counted_steps_that_accepted() {
        let a = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let k = crate::listing::counted_kernels(&a);
        let names: Vec<&str> = k.iter().map(|k| k.name.as_str()).collect();
        assert_eq!(names, ["kernel:lean-4.33.1", "kernel:lean4lean-4.33.1"]);
        assert!(k[0].own && k[0].family == "lean" && !k[1].own);
        let j = crate::listing::judge(&[], &k);
        assert_eq!(j.status, "verified");
        assert_eq!(
            j.kernels.len(),
            2,
            "advisory kernels are never in a verdict"
        );
    }

    /// A pass lists its theorems; a later run of the same subject in the same environment that a
    /// counted kernel rejects takes the listing back; a rejected run lists nothing; a run in
    /// another environment, or a fault, changes no listing.
    #[tokio::test]
    async fn a_rejected_recheck_takes_the_listing_back_and_lists_nothing() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let pass = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let rows = [theorem_row("Demo.t", None, "True")];
        let v1 = record_run(&pool, pid, &pass, &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v1))
        );

        // The same subject in another environment is another check: no change.
        let other = project_run("c1", "v4.36.0-core", v433(StepVerdict::Rejected));
        record_run(&pool, pid, &other, &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v1))
        );

        // A fault is no verdict.
        let mut fault_steps = v433(StepVerdict::Ok);
        fault_steps[1].verdict = StepVerdict::Fault;
        let fault = project_run("c1", "v4.33.1-core", fault_steps);
        record_run(&pool, pid, &fault, &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v1))
        );

        // The same subject and environment, now rejected by a counted kernel.
        let fail = project_run("c1", "v4.33.1-core", v433(StepVerdict::Rejected));
        let rows2 = [
            theorem_row("Demo.t", None, "True"),
            theorem_row("Demo.only_in_the_failed_run", None, "True"),
        ];
        let v2 = record_run(&pool, pid, &fail, &rows2).await;
        assert_eq!(theorem(&pool, "Demo.t").await, Some(("failed".into(), v2)));
        assert_eq!(
            theorem(&pool, "Demo.only_in_the_failed_run").await,
            None,
            "a run that did not pass lists nothing"
        );
        let listed: i64 = sqlx::query_scalar(&format!(
            "select count(*) from theorems where status in {}",
            crate::read::LISTED_SQL
        ))
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(listed, 0, "a failed theorem is not listed");

        // A later pass lists it again.
        let again = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let v3 = record_run(&pool, pid, &again, &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v3))
        );
    }

    /// A `fetch:source` step as the engine records it, with the package name its sandboxed reader
    /// reported, if any.
    fn fetch_step(package: Option<&str>) -> StepRecord {
        let mut s = crate::attestation::tests::sample().steps[0].clone();
        s.name = "fetch:source".into();
        s.kind = StepKind::Fetch;
        s.verdict = StepVerdict::Ok;
        s.exit_code = Some(0);
        s.outputs.clear();
        s.outputs.insert("commit".into(), serde_json::json!("c1"));
        if let Some(p) = package {
            s.outputs
                .insert("lake_package".into(), serde_json::json!(p));
        }
        s
    }

    async fn lake_package(pool: &sqlx::PgPool) -> Option<String> {
        crate::read::theorems::detail(pool, "demo/Demo.t")
            .await
            .unwrap()
            .expect("the theorem")
            .lake_package
    }

    /// A theorem's record reads the package name from its run's `fetch:source` step, in an
    /// attestation as the engine seals it, and never from another step.
    #[tokio::test]
    async fn a_theorem_reads_the_package_name_its_run_s_fetch_step_recorded() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let rows = [theorem_row("Demo.t", None, "True")];
        let mut steps = vec![fetch_step(Some("demo-pkg"))];
        steps.extend(v433(StepVerdict::Ok));
        let v1 = record_run(&pool, pid, &project_run("c1", "v4.33.1-core", steps), &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v1))
        );
        assert_eq!(lake_package(&pool).await.as_deref(), Some("demo-pkg"));

        // A later run of the same commit without a name, with the key on a kernel step: no name.
        let mut kernels = v433(StepVerdict::Ok);
        kernels[0]
            .outputs
            .insert("lake_package".into(), serde_json::json!("decoy"));
        let mut steps = vec![fetch_step(None)];
        steps.extend(kernels);
        let v2 = record_run(&pool, pid, &project_run("c1", "v4.33.1-core", steps), &rows).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v2))
        );
        assert_eq!(lake_package(&pool).await, None);
    }

    async fn candidate(pool: &sqlx::PgPool, pid: Uuid, commit: &str, age_days: i32) -> Uuid {
        sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, project_id, state, created_at)
             values ('s', $1, 'build', $2, 'queued', now() - make_interval(days => $3)) returning id",
        )
        .bind(commit)
        .bind(pid)
        .bind(age_days)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn candidate_state(pool: &sqlx::PgPool, c: Uuid) -> String {
        sqlx::query_scalar("select state from candidates where id = $1")
            .bind(c)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    async fn record_candidate_run(
        pool: &sqlx::PgPool,
        pid: Uuid,
        c: Uuid,
        a: &Attestation,
        rows: &[DeclarationRow],
    ) -> Uuid {
        let mut tx = pool.begin().await.unwrap();
        let r = record(&mut tx, Uuid::new_v4(), Some(c), Some(pid), a, rows)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        r.verification_id
    }

    /// COR2-02: commits c1 and c2 pass; a re-check of c1 passes again. The theorem stays on c2's
    /// run and statement; c1's run is in its history.
    #[tokio::test]
    async fn a_recheck_of_an_older_commit_never_moves_the_theorem_back() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let c1 = candidate(&pool, pid, "c1", 2).await;
        let c2 = candidate(&pool, pid, "c2", 1).await;
        let mut old = theorem_row("Demo.t", Some("Old."), "a + b = b + a");
        old.statement_sha256 = "11".repeat(32);
        let mut new = theorem_row("Demo.t", Some("New."), "b + a = a + b");
        new.statement_sha256 = "22".repeat(32);
        let pass = |commit: &str| project_run(commit, "v4.33.1-core", v433(StepVerdict::Ok));
        record_candidate_run(&pool, pid, c1, &pass("c1"), std::slice::from_ref(&old)).await;
        let v2 =
            record_candidate_run(&pool, pid, c2, &pass("c2"), std::slice::from_ref(&new)).await;
        let v3 =
            record_candidate_run(&pool, pid, c1, &pass("c1"), std::slice::from_ref(&old)).await;
        let (latest, statement, title): (Uuid, String, Option<String>) = sqlx::query_as(
            "select latest_verification_id, statement_sha256, title from theorems where name = 'Demo.t'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, v2, "still c2's run, not c1's re-check {v3}");
        assert_eq!(statement, "22".repeat(32));
        assert_eq!(title.as_deref(), Some("New."));
        // A newer commit's run still moves it.
        let c3 = candidate(&pool, pid, "c3", 0).await;
        let v4 =
            record_candidate_run(&pool, pid, c3, &pass("c3"), std::slice::from_ref(&old)).await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v4))
        );
    }

    /// COR2-06: a run in another environment than the one the candidate passed in changes neither
    /// the listing nor the candidate's state; a failure in its own environment does.
    #[tokio::test]
    async fn a_run_in_another_environment_leaves_the_candidate_alone() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let c = candidate(&pool, pid, "c1", 0).await;
        let rows = [theorem_row("Demo.t", None, "True")];
        let pass = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let v1 = record_candidate_run(&pool, pid, c, &pass, &rows).await;
        assert_eq!(candidate_state(&pool, c).await, "verified");
        let other = project_run("c1", "v4.36.0-core", v433(StepVerdict::Rejected));
        record_candidate_run(&pool, pid, c, &other, &rows).await;
        assert_eq!(
            candidate_state(&pool, c).await,
            "verified",
            "another environment's failure"
        );
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v1))
        );
        let fail = project_run("c1", "v4.33.1-core", v433(StepVerdict::Rejected));
        let v3 = record_candidate_run(&pool, pid, c, &fail, &rows).await;
        assert_eq!(candidate_state(&pool, c).await, "failed");
        assert_eq!(theorem(&pool, "Demo.t").await, Some(("failed".into(), v3)));
    }

    fn typed(name: &str, type_sha256: &str, deprecated_for: Option<&str>) -> DeclarationRow {
        let mut r = theorem_row(name, None, "True");
        r.type_sha256 = type_sha256.repeat(32);
        r.statement_sha256 = type_sha256.repeat(32);
        r.deprecated = deprecated_for.map(|to| crate::deprecation::Deprecation {
            replacement: Some(to.into()),
            since: Some("2025-01-15".into()),
        });
        r
    }

    /// A project run at `commit` whose fetch step found that it descends from `descends`.
    fn run_after(commit: &str, descends: &[&str], steps: Vec<StepRecord>) -> Attestation {
        let mut fetch = crate::attestation::tests::sample().steps[0].clone();
        fetch.name = "fetch:source".into();
        fetch.kind = StepKind::Fetch;
        fetch.verdict = StepVerdict::Ok;
        fetch.counts = true;
        fetch.exit_code = Some(0);
        fetch
            .outputs
            .insert("descends_from".into(), serde_json::json!(descends));
        let mut all = vec![fetch];
        all.extend(steps);
        project_run(commit, "v4.33.1-core", all)
    }

    async fn renames(pool: &sqlx::PgPool) -> Vec<(String, String)> {
        sqlx::query_as("select from_name, to_name from theorem_renames order by from_name, log_seq")
            .fetch_all(pool)
            .await
            .unwrap()
    }

    /// Issue 6 and its first review. A rename needs the fetch step's evidence that the run's commit
    /// descends from the commit the theorem rests on; candidate times say nothing. Exactly one
    /// theorem of the run must have the type: the deprecation decides nothing. A theorem resting on
    /// a private run is never read. A failed re-check takes the rename back. Version records follow
    /// the listing rule.
    #[tokio::test]
    async fn a_descendant_commit_renames_a_theorem_whose_type_continues() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        use crate::read::versions;
        let pid = setup(&pool).await;
        let ok = || v433(StepVerdict::Ok);
        let c1 = candidate(&pool, pid, "c1", 6).await;
        let c2 = candidate(&pool, pid, "c2", 4).await;
        let c3 = candidate(&pool, pid, "c3", 3).await;
        let c4 = candidate(&pool, pid, "c4", 1).await;
        let first = [
            typed("Demo.new", "a1", None),
            typed("Demo.old", "a1", Some("Demo.new")),
            typed("Demo.keep", "a2", None),
            typed("Demo.from", "a4", None),
            typed("Demo.deleted", "a5", None),
            typed("Demo.twice", "a6", None),
            typed("Demo.pick", "a8", Some("Demo.pick_a")),
        ];
        let v1 = record_candidate_run(&pool, pid, c1, &run_after("c1", &[], ok()), &first).await;
        let (dep, since, replacement, listing): (
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
        ) = sqlx::query_as(
            "select deprecated, deprecated_since, deprecated_replacement, listing from declarations
                 where verification_id = $1 and name = 'Demo.old'",
        )
        .bind(v1)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            (
                dep,
                since.as_deref(),
                replacement.as_deref(),
                listing.as_deref()
            ),
            (true, Some("2025-01-15"), Some("Demo.new"), Some("verified"))
        );

        // R1-1: an older commit, whose candidate is made last, with no evidence that it descends
        // from c1, renames nothing, whatever it declares.
        let c0 = candidate(&pool, pid, "c0", 0).await;
        let older = [typed("Demo.new_before", "a1", None)];
        record_candidate_run(&pool, pid, c0, &run_after("c0", &[], ok()), &older).await;
        assert!(renames(&pool).await.is_empty(), "no evidence, no rename");

        let second = [
            typed("Demo.new", "a1", None),
            typed("Demo.keep", "a2", None),
            typed("Demo.to", "a4", None),
            typed("Demo.twice_a", "a6", None),
            typed("Demo.twice_b", "a6", None),
            typed("Demo.pick_a", "a8", None),
            typed("Demo.pick_b", "a8", Some("Demo.pick_a")),
        ];
        let v2 =
            record_candidate_run(&pool, pid, c2, &run_after("c2", &["c1"], ok()), &second).await;
        assert_eq!(
            renames(&pool).await,
            [
                ("Demo.from".to_string(), "Demo.to".to_string()),
                ("Demo.old".to_string(), "Demo.new".to_string()),
            ]
        );
        let seq: i64 = sqlx::query_scalar(
            "select r.log_seq from theorem_renames r join log_entries e on e.seq = r.log_seq
             where e.verification_id = r.verification_id limit 1",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(seq > 0, "a rename carries its run's log position");
        assert_eq!(
            theorem(&pool, "Demo.old").await,
            Some(("renamed".into(), v2))
        );
        assert_eq!(
            theorem(&pool, "Demo.from").await,
            Some(("renamed".into(), v2))
        );
        for (name, why) in [
            (
                "Demo.deleted",
                "no successor: it stays at the commit that had it",
            ),
            ("Demo.twice", "two successors"),
            (
                "Demo.pick",
                "two successors; the deprecation does not choose",
            ),
        ] {
            assert_eq!(
                theorem(&pool, name).await,
                Some(("verified".into(), v1)),
                "{why}"
            );
        }
        assert_eq!(
            versions::current_name(&pool, pid, "Demo.old")
                .await
                .unwrap()
                .as_deref(),
            Some("Demo.new")
        );
        let former = versions::former_names(&pool, pid, "Demo.new", 10)
            .await
            .unwrap();
        assert_eq!(
            former
                .iter()
                .map(|r| (
                    r.from_name.as_str(),
                    r.from_commit.as_deref(),
                    r.commit.as_deref()
                ))
                .collect::<Vec<_>>(),
            [("Demo.old", Some("c1"), Some("c2"))]
        );

        // A re-check of the older commit lists nothing under the old names again.
        let v1b = record_candidate_run(&pool, pid, c1, &run_after("c1", &[], ok()), &first).await;
        assert_eq!(
            theorem(&pool, "Demo.old").await,
            Some(("renamed".into(), v2))
        );

        // R1-2 (B): a theorem that rests on a private run is never read. The private run moves
        // Demo.keep onto itself (the existing defect P-1); a later public run that drops it and
        // declares its private type under another name renames nothing.
        let c_private = candidate(&pool, pid, "c-private", 2).await;
        sqlx::query("update candidates set visibility = 'private' where id = $1")
            .bind(c_private)
            .execute(&pool)
            .await
            .unwrap();
        let private = [typed("Demo.keep", "b2", None)];
        record_candidate_run(
            &pool,
            pid,
            c_private,
            &run_after("c-private", &["c2"], ok()),
            &private,
        )
        .await;
        let third = [
            typed("Demo.new", "a1", None),
            typed("Demo.to", "a4", None),
            typed("Demo.keep_renamed", "b2", None),
        ];
        record_candidate_run(
            &pool,
            pid,
            c3,
            &run_after("c3", &["c2", "c-private"], ok()),
            &third,
        )
        .await;
        assert_eq!(
            renames(&pool).await.len(),
            2,
            "nothing read from a private run"
        );

        // R1-3 (A): a failed re-check of c2 in the same environment takes back c2's run and its
        // renames: the old names go back to the run of their own last declaration.
        let fail = run_after("c2", &["c1"], v433(StepVerdict::Rejected));
        record_candidate_run(&pool, pid, c2, &fail, &second).await;
        assert_eq!(
            theorem(&pool, "Demo.old").await,
            Some(("verified".into(), v1))
        );
        assert_eq!(
            theorem(&pool, "Demo.from").await,
            Some(("verified".into(), v1))
        );
        assert_eq!(
            versions::current_name(&pool, pid, "Demo.old")
                .await
                .unwrap(),
            None,
            "a rename of a taken-back run leads nowhere"
        );
        assert!(
            versions::former_names(&pool, pid, "Demo.new", 10)
                .await
                .unwrap()
                .is_empty(),
            "and is no former name"
        );
        let all = versions::page(&pool, None, None, 10).await.unwrap();
        assert!(
            all.iter().all(|r| r.taken_back),
            "the list says it was taken back"
        );

        // A descendant commit that declares the old name again, with another statement.
        let fourth = [typed("Demo.new", "a1", None), typed("Demo.old", "b1", None)];
        let v4 = record_candidate_run(
            &pool,
            pid,
            c4,
            &run_after("c4", &["c3", "c1"], ok()),
            &fourth,
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.old").await,
            Some(("verified".into(), v4))
        );
        let a1 = "a1".repeat(32);
        let earlier = versions::earlier(&pool, pid, "Demo.old", Some(&"b1".repeat(32)), false, 10)
            .await
            .unwrap();
        assert_eq!(
            earlier
                .iter()
                .map(|e| (
                    e.statement_sha256.as_str(),
                    e.verification_id,
                    e.status.as_str()
                ))
                .collect::<Vec<_>>(),
            [(a1.as_str(), v1b, "verified")]
        );
        let old = versions::version_detail(&pool, "demo/Demo.old", &a1)
            .await
            .unwrap()
            .expect("the earlier statement has a page");
        assert_eq!(
            (
                old.status.as_str(),
                old.statement_sha256.as_deref(),
                old.verification_id,
                old.build_commit.as_deref()
            ),
            ("verified", Some(a1.as_str()), Some(v1b), Some("c1"))
        );

        // R1-2 (A): a declaration the listing rule judged unchecked (one kernel family) has no
        // version record.
        let c5 = candidate(&pool, pid, "c5", 0).await;
        let one_family = vec![kernel_step(
            "lean-4.33.1",
            "lean",
            true,
            true,
            StepVerdict::Ok,
        )];
        let fifth = [typed("Demo.old", "b9", None)];
        record_candidate_run(
            &pool,
            pid,
            c5,
            &run_after("c5", &["c4"], one_family),
            &fifth,
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.old").await.map(|t| t.0),
            Some("unchecked".into())
        );
        let b9 = "b9".repeat(32);
        assert!(
            versions::version_detail(&pool, "demo/Demo.old", &b9)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            versions::earlier(&pool, pid, "Demo.old", None, false, 10)
                .await
                .unwrap()
                .iter()
                .all(|e| e.statement_sha256 != b9)
        );
    }

    /// Review 1, R1-3 (A): when the old name's own run was taken back too, taking back the rename
    /// leaves it failed, never listed on a run a re-check rejected.
    #[tokio::test]
    async fn a_taken_back_rename_never_lists_a_rejected_run() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let ok = || v433(StepVerdict::Ok);
        let c1 = candidate(&pool, pid, "c1", 2).await;
        let c2 = candidate(&pool, pid, "c2", 1).await;
        let a = [typed("Demo.a", "d1", None)];
        let b = [typed("Demo.b", "d1", None)];
        record_candidate_run(&pool, pid, c1, &run_after("c1", &[], ok()), &a).await;
        record_candidate_run(&pool, pid, c2, &run_after("c2", &["c1"], ok()), &b).await;
        let rejected = || v433(StepVerdict::Rejected);
        let f1 = record_candidate_run(&pool, pid, c1, &run_after("c1", &[], rejected()), &a).await;
        assert_eq!(
            theorem(&pool, "Demo.a").await.map(|t| t.0),
            Some("renamed".into())
        );
        record_candidate_run(&pool, pid, c2, &run_after("c2", &["c1"], rejected()), &b).await;
        assert_eq!(theorem(&pool, "Demo.a").await, Some(("failed".into(), f1)));
    }

    /// Review 1, R1-4 (A): the renames list is in log order, which is commit order, whatever time
    /// each recording transaction started; and an address follows a chain of renames to its end.
    #[tokio::test]
    async fn renames_are_listed_in_log_order_and_followed_to_the_end() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        use crate::read::versions;
        let pid = setup(&pool).await;
        let ok = || v433(StepVerdict::Ok);
        let c1 = candidate(&pool, pid, "c1", 3).await;
        let c2 = candidate(&pool, pid, "c2", 2).await;
        let c3 = candidate(&pool, pid, "c3", 1).await;
        let a = [typed("Demo.a", "c1", None)];
        let b = [typed("Demo.b", "c1", None)];
        let c = [typed("Demo.c", "c1", None)];
        record_candidate_run(&pool, pid, c1, &run_after("c1", &[], ok()), &a).await;
        record_candidate_run(&pool, pid, c2, &run_after("c2", &["c1"], ok()), &b).await;
        record_candidate_run(&pool, pid, c3, &run_after("c3", &["c2", "c1"], ok()), &c).await;
        // The later run's transaction started first.
        sqlx::query(
            "update theorem_renames set recorded_at = now() - interval '1 hour' where from_name = 'Demo.b'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let all = versions::page(&pool, Some(pid), None, 10).await.unwrap();
        let order: Vec<(&str, &str)> = all
            .iter()
            .map(|r| (r.from_name.as_str(), r.to_name.as_str()))
            .collect();
        assert_eq!(order, [("Demo.a", "Demo.b"), ("Demo.b", "Demo.c")]);
        assert!(all[0].log_seq < all[1].log_seq);
        let rest = versions::page(&pool, Some(pid), Some(versions::RenameKey::of(&all[0])), 10)
            .await
            .unwrap();
        assert_eq!(rest.len(), 1);
        assert_eq!(rest[0].from_name, "Demo.b");
        assert_eq!(
            versions::current_name(&pool, pid, "Demo.a")
                .await
                .unwrap()
                .as_deref(),
            Some("Demo.c")
        );
    }

    /// A pair is listed under its target, with its polarity, the solution's statement hash and the
    /// module the exporter named.
    #[tokio::test]
    async fn a_pair_lists_its_target_with_its_polarity() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        for (polarity, theorem_name) in [("proof", "Cat.solution"), ("disproof", "Cat.disproof")] {
            let mut a = crate::attestation::tests::sample();
            a.environment.id = "v4.36.0-core".into();
            a.claim.polarity = Some(polarity.into());
            a.claim.theorem = Some(theorem_name.into());
            if let Subject::Pair(p) = &mut a.subject {
                p.target = format!("Cat.S_{polarity}.main");
            }
            let a = a.seal().unwrap();
            let mut row = theorem_row(theorem_name, None, "¬∀ (n : Nat), n = 0");
            row.module = Some("CatStatements.S_x".into());
            record_run(&pool, pid, &a, std::slice::from_ref(&row)).await;
            let got: (Option<String>, String, String, Option<String>) = sqlx::query_as(
                "select t.polarity, t.kind, t.statement_sha256, d.module from theorems t
                 join declarations d on d.id = t.latest_declaration_id where t.name = $1",
            )
            .bind(format!("Cat.S_{polarity}.main"))
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(got.0.as_deref(), Some(polarity));
            assert_eq!(got.1, "pair");
            assert_eq!(got.2, row.statement_sha256);
            assert_eq!(got.3.as_deref(), Some("CatStatements.S_x"));
        }
    }

    /// Words of a recorded theorem's docstring and statement find it, as the site searches.
    #[tokio::test]
    async fn docstring_and_statement_words_find_a_recorded_theorem() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let pass = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let rows = [
            theorem_row(
                "Demo.add_comm'",
                Some("Addition of natural numbers is commutative.\n\nMore words: reversed."),
                "∀ (a b : Nat), a + b = b + a",
            ),
            theorem_row(
                "Demo.double_add",
                Some("Doubling adds."),
                "∀ (n : Nat), 2 * n = n + n",
            ),
        ];
        record_run(&pool, pid, &pass, &rows).await;
        let find = |q: &'static str| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "select name from theorems where search @@ to_tsquery('simple', $1) order by name",
                )
                .bind(q)
                .fetch_all(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(find("commutative").await, ["Demo.add_comm'"]);
        assert_eq!(find("addition").await, ["Demo.add_comm'"]);
        assert_eq!(find("reversed").await, ["Demo.add_comm'"]);
        assert_eq!(find("doubling").await, ["Demo.double_add"]);
        assert_eq!(find("adds").await, ["Demo.double_add"]);
        assert_eq!(find("nat").await, ["Demo.add_comm'", "Demo.double_add"]);
        assert_eq!(find("double").await, ["Demo.double_add"], "name words");
        let title: Option<String> =
            sqlx::query_scalar("select title from theorems where name = $1")
                .bind("Demo.add_comm'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(
            title.as_deref(),
            Some("Addition of natural numbers is commutative.")
        );
    }
}
