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
                                       docstring, uses, statement_sha256, kernels)
             select $1, u.name, u.kind, u.module, u.line, u.type_text, u.type_sha256, u.value_sha256,
                    array(select jsonb_array_elements_text(u.axioms)), u.doc,
                    array(select jsonb_array_elements_text(u.uses)), u.stmt, u.kernels
             from unnest($2::text[], $3::text[], $4::text[], $5::int[], $6::text[], $7::text[], $8::text[], $9::jsonb[],
                         $10::text[], $11::jsonb[], $12::text[], $13::jsonb[])
                  as u(name, kind, module, line, type_text, type_sha256, value_sha256, axioms, doc, uses, stmt, kernels)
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
    let mut decl_ids: Vec<(String, Uuid, String, &'static str, String)> = Vec::new();
    for ((d, id), j) in declarations.iter().zip(ids).zip(&judgements) {
        let status = j.as_ref().map(|j| j.status).unwrap_or("pending");
        decl_ids.push((
            d.name.clone(),
            id,
            d.kind.clone(),
            status,
            d.statement_sha256.clone(),
        ));
    }
    // Theorems: a passing run lists what it proved; a run that did not pass changes no listing.
    if a.claim.result == RunResult::Pass
        && let Some(pid) = project_id
    {
        let slug_project: String = sqlx::query_scalar("select slug from projects where id = $1")
            .bind(pid)
            .fetch_one(&mut **tx)
            .await?;
        match &a.subject {
            Subject::Pair(p) => {
                if let Some((_, did, _, status, stmt)) = decl_ids.first() {
                    upsert_theorem(
                        tx,
                        pid,
                        &slug_project,
                        &p.target,
                        "pair",
                        a.claim.polarity.as_deref(),
                        status,
                        *did,
                        vid,
                        stmt,
                        &visibility,
                    )
                    .await?;
                }
            }
            Subject::Project(_) => {
                for (name, did, kind, status, stmt) in &decl_ids {
                    if kind == "theorem" {
                        upsert_theorem(
                            tx,
                            pid,
                            &slug_project,
                            name,
                            "declaration",
                            None,
                            status,
                            *did,
                            vid,
                            stmt,
                            &visibility,
                        )
                        .await?;
                    }
                }
            }
        }
    }
    let entry = append_log(tx, vid, &a.attestation_sha256).await?;
    sqlx::query("update runs set state = 'finished', result = $2, verification_id = $3, subject_sha256 = $4, finished_at = now(), updated_at = now() where id = $1")
        .bind(run_id)
        .bind(a.claim.result.as_str())
        .bind(vid)
        .bind(a.subject.digest()?)
        .execute(&mut **tx)
        .await?;
    if let Some(c) = candidate_id {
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

#[allow(clippy::too_many_arguments)]
async fn upsert_theorem(
    tx: &mut Transaction<'_, Postgres>,
    project_id: Uuid,
    project_slug: &str,
    name: &str,
    kind: &str,
    polarity: Option<&str>,
    status: &str,
    declaration_id: Uuid,
    verification_id: Uuid,
    statement_sha256: &str,
    visibility: &str,
) -> anyhow::Result<()> {
    // first_verified_at is the first run that listed the theorem: verified or conditional. An
    // incomplete or unchecked run never sets it, and no later run moves it.
    sqlx::query(
        "insert into theorems (project_id, name, slug, status, kind, polarity, latest_declaration_id, latest_verification_id,
                               statement_sha256, first_verified_at, last_verified_at, visibility)
         values ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                 case when $4 in ('verified', 'conditional') then now() end, now(), $10)
         on conflict (project_id, name) do update set status = excluded.status, kind = excluded.kind, polarity = excluded.polarity,
             latest_declaration_id = excluded.latest_declaration_id, latest_verification_id = excluded.latest_verification_id,
             statement_sha256 = excluded.statement_sha256, last_verified_at = now(),
             first_verified_at = coalesce(theorems.first_verified_at, excluded.first_verified_at)",
    )
    .bind(project_id)
    .bind(name)
    .bind(format!("{project_slug}/{name}"))
    .bind(status)
    .bind(kind)
    .bind(polarity)
    .bind(declaration_id)
    .bind(verification_id)
    .bind(statement_sha256)
    .bind(visibility)
    .execute(&mut **tx)
    .await?;
    // The title is the docstring's first paragraph, shown as the author's words. Search covers the
    // name's parts and the title.
    sqlx::query(
        "update theorems t
         set title = nullif(split_part(trim(coalesce(d.docstring, '')), E'\n\n', 1), ''),
             search = setweight(to_tsvector('simple', replace(t.name, '.', ' ')), 'A')
                   || setweight(to_tsvector('english', split_part(trim(coalesce(d.docstring, '')), E'\n\n', 1)), 'B')
         from declarations d
         where t.project_id = $1 and t.name = $2 and d.id = t.latest_declaration_id",
    )
    .bind(project_id)
    .bind(name)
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
            async move {
                let mut tx = pool.begin().await.unwrap();
                upsert_theorem(
                    &mut tx,
                    pid,
                    "p",
                    name,
                    "declaration",
                    None,
                    status,
                    did,
                    vid,
                    &"cd".repeat(32),
                    "public",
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
}
