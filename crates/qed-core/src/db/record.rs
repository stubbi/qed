//! Writing a sealed verification: the verification, its declarations, the theorems it lists, and
//! its log entry, in one transaction. This is the only code path that writes a verdict.

use sqlx::{Postgres, Row, Transaction};
use uuid::Uuid;

use super::registry::{self, CandidateInput};
use crate::attestation::{Attestation, ResearchDependencyEvidence, SCHEMA, Subject};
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
    /// Its statement rests on `sorryAx` (the export's structure, never the printed text).
    pub sorry_in_statement: bool,
    /// Its own proof mentions `sorryAx`.
    pub sorry_in_proof: bool,
    /// For a course draft: the closure hash of the constant (`qed-verify`,
    /// `Listed::closure_sha256`). None for other runs.
    pub closure_sha256: Option<String>,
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
        let closure: Vec<Option<String>> = chunk.iter().map(|d| d.closure_sha256.clone()).collect();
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
                                       docstring, uses, statement_sha256, kernels, closure_sha256)
             select $1, u.name, u.kind, u.module, u.line, u.type_text, u.type_sha256, u.value_sha256,
                    array(select jsonb_array_elements_text(u.axioms)), u.doc,
                    array(select jsonb_array_elements_text(u.uses)), u.stmt, u.kernels, u.closure
             from unnest($2::text[], $3::text[], $4::text[], $5::int[], $6::text[], $7::text[], $8::text[], $9::jsonb[],
                         $10::text[], $11::jsonb[], $12::text[], $13::jsonb[], $14::text[])
                  as u(name, kind, module, line, type_text, type_sha256, value_sha256, axioms, doc, uses, stmt, kernels,
                       closure)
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
        .bind(&closure)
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

/// Selected by the trusted worker, independently of any fields in an attestation. Selection
/// remains a trial even when its separately qualified report is missing.
#[derive(Debug, Clone, Copy)]
pub enum RecordIntent<'a> {
    Ordinary,
    PrivateBaseCapture {
        owner_id: Uuid,
        job_id: Uuid,
    },
    PrivateDependencyTrial {
        owner_id: Uuid,
        job_id: Uuid,
        expected: Option<&'a ResearchDependencyEvidence>,
    },
    /// A private batch pass published from a checked public source (ADR 0045): a public row that
    /// carries the private verification's sealed attestation, whose log entry seals the
    /// publication record. The private rows and the private run are left as they are.
    Publication(Publication<'a>),
}

/// What a publication records besides its public verification.
#[derive(Debug, Clone, Copy)]
pub struct Publication<'a> {
    pub record: &'a crate::publication::PublicationRecord,
    pub private_verification_id: Uuid,
    pub source_id: Uuid,
}

impl RecordIntent<'_> {
    /// A missing or unexpected marker is an infrastructure fault, never a mathematical verdict.
    /// The worker checks this before storing the attestation; the DB writer checks it again.
    pub fn check_attestation(self, a: &Attestation) -> anyhow::Result<()> {
        let mut captures = a
            .steps
            .iter()
            .filter(|s| s.name == crate::attestation::DEPENDENCY_BASE_CAPTURE_STEP);
        let capture = captures.next();
        anyhow::ensure!(
            captures.next().is_none(),
            "dependency base capture step is repeated"
        );
        match self {
            Self::Ordinary => anyhow::ensure!(
                a.research_dependency.is_none() && capture.is_none(),
                "ordinary recording cannot contain selected dependency evidence"
            ),
            Self::PrivateBaseCapture { .. } => {
                let step = capture
                    .ok_or_else(|| anyhow::anyhow!("the selected base run has no capture step"))?;
                anyhow::ensure!(
                    a.research_dependency.is_none()
                        && a.schema == SCHEMA
                        && matches!(a.subject, Subject::Pair(_))
                        && a.run.runner == "qed"
                        && a.run.operated_by == "qed"
                        && RunResult::of_steps(&a.steps) == a.claim.result
                        && step.kind == crate::run::StepKind::Analyze
                        && step.counts
                        && step.sandbox == "trusted"
                        && step.command == ["qed-verify", "capture-dependency-base"],
                    "the selected private base run does not have its exact capture identity"
                );
                if a.claim.result == RunResult::Pass {
                    anyhow::ensure!(
                        step.verdict == crate::run::StepVerdict::Ok
                            && step.exit_code == Some(0)
                            && ["bundle_sha256", "check_report_sha256"]
                                .iter()
                                .all(|key| step
                                    .outputs
                                    .get(*key)
                                    .and_then(serde_json::Value::as_str)
                                    .is_some_and(crate::module::is_sha256)),
                        "the selected private base pass has no completed report"
                    );
                }
            }
            Self::Publication(p) => anyhow::ensure!(
                a.research_dependency.is_none()
                    && capture.is_none()
                    && matches!(&a.subject, Subject::Pair(pair) if pair.source == "verification-requests")
                    && a.run.runner == "qed"
                    && a.run.operated_by == "qed"
                    && a.claim.result == RunResult::Pass
                    && RunResult::of_steps(&a.steps) == a.claim.result
                    && p.record.names(a),
                "a publication carries a private QED pass of a pair that its record names"
            ),
            Self::PrivateDependencyTrial { expected, .. } => {
                let expected = expected.ok_or_else(|| {
                    anyhow::anyhow!("the selected dependency trial has no qualified report")
                })?;
                anyhow::ensure!(
                    expected.valid()
                        && a.research_dependency.as_ref() == Some(expected)
                        && capture.is_none(),
                    "the selected dependency trial does not have its exact evidence marker"
                );
                anyhow::ensure!(
                    a.schema == SCHEMA
                        && matches!(a.subject, Subject::Pair(_))
                        && a.run.runner == "qed"
                        && a.run.operated_by == "qed"
                        && RunResult::of_steps(&a.steps) == a.claim.result,
                    "the selected dependency trial is not a sealed QED pair result"
                );
            }
        }
        Ok(())
    }
}

/// Match the existing private batch association before writing any evidence. The candidate row
/// is already locked by `lock_candidate_input` and the worker already holds its job lease fence.
async fn private_dependency_owner(
    tx: &mut Transaction<'_, Postgres>,
    intent: RecordIntent<'_>,
    a: &Attestation,
    run_id: Uuid,
    candidate_id: Option<Uuid>,
    project_id: Option<Uuid>,
    current: bool,
) -> anyhow::Result<Option<Uuid>> {
    let (owner_id, job_id) = match intent {
        RecordIntent::Ordinary | RecordIntent::Publication(_) => return Ok(None),
        RecordIntent::PrivateBaseCapture { owner_id, job_id }
        | RecordIntent::PrivateDependencyTrial {
            owner_id, job_id, ..
        } => (owner_id, job_id),
    };
    let (Some(candidate_id), Subject::Pair(pair)) = (candidate_id, &a.subject) else {
        anyhow::bail!("the selected dependency trial needs a private batch pair")
    };
    anyhow::ensure!(
        current
            && project_id.is_none()
            && pair.source == "verification-requests"
            && pair.external_id == candidate_id.to_string()
            && a.run.run_id == run_id.to_string(),
        "the selected dependency trial's candidate or run identity differs"
    );
    let found: Option<Uuid> = sqlx::query_scalar(
        "select c.id from candidates c
         join verification_batch_items i on i.candidate_id = c.id and i.job_id = $3
         join verification_batches b on b.id = i.batch_id and b.owner_id = $2
         join jobs j on j.id = i.job_id and j.state = 'running' and j.kind = 'verify'
              and j.payload->>'candidate' = c.id::text and j.payload->>'via' = 'verification-batch'
         join runs r on r.id = $4 and r.candidate_id = c.id and r.job_id = j.id
              and r.state = 'running' and r.verification_id is null and r.kind = 'pair'
              and r.runner = 'qed' and r.visibility = 'private' and r.environment_id = $5
              and (r.owner_id is null or r.owner_id = $2)
         where c.id = $1 and c.owner_id = $2 and c.visibility = 'private'
           and c.source_id = 'verification-requests' and c.kind = 'pair' and c.state = 'running'
           and c.project_id is null and c.external_id = $6 and c.payload->>'environment' = $5
         for share of i, b, j, r",
    )
    .bind(candidate_id)
    .bind(owner_id)
    .bind(job_id)
    .bind(run_id)
    .bind(&a.environment.id)
    .bind(&pair.external_id)
    .fetch_optional(&mut **tx)
    .await?;
    anyhow::ensure!(
        found == Some(candidate_id),
        "the selected dependency trial has no matching private owner, batch, job and run"
    );
    Ok(Some(owner_id))
}

/// Record what the constants of a course draft's own module refer to, beside its verification
/// and in the same transaction (`qed-verify`, `analysis::module_graph`; ADR 0014).
pub async fn insert_module_graph(
    tx: &mut Transaction<'_, Postgres>,
    verification: Uuid,
    graph: &crate::learn_rules::ModuleGraph,
) -> anyhow::Result<()> {
    sqlx::query("insert into module_graphs (verification_id, graph) values ($1, $2)")
        .bind(verification)
        .bind(serde_json::to_value(graph)?)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// Record a sealed run. `project_id` is the project the candidate belongs to (for a pair, the
/// project of the repository the pair comes from). The caller passes its transaction so that the job
/// can be completed in it: a worker that lost its lease writes nothing.
#[allow(clippy::too_many_arguments)]
pub async fn record(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    candidate_input: Option<CandidateInput>,
    project_id: Option<Uuid>,
    attestation: &Attestation,
    declarations: &[DeclarationRow],
    ancestry: &[String],
) -> anyhow::Result<Recorded> {
    record_with_intent(
        tx,
        run_id,
        candidate_input,
        project_id,
        attestation,
        declarations,
        ancestry,
        RecordIntent::Ordinary,
    )
    .await
}

/// The job-fenced writer with explicit independently selected recording intent.
#[allow(clippy::too_many_arguments)]
pub async fn record_with_intent(
    tx: &mut Transaction<'_, Postgres>,
    run_id: Uuid,
    candidate_input: Option<CandidateInput>,
    project_id: Option<Uuid>,
    attestation: &Attestation,
    declarations: &[DeclarationRow],
    ancestry: &[String],
    intent: RecordIntent<'_>,
) -> anyhow::Result<Recorded> {
    intent.check_attestation(attestation)?;
    anyhow::ensure!(
        attestation.check_seal(),
        "the attestation's seal does not hold"
    );
    let a = attestation;
    let (visibility, current) = match candidate_input {
        Some(input) => registry::lock_candidate_input(tx, input).await?,
        None => ("public".into(), true),
    };
    // Read the pass environment before inserting this verification. A stale run still gets
    // its own sealed historical record, but only current inputs can change the projection.
    let elsewhere = match candidate_input.filter(|_| current) {
        Some(input) => registry::pass_environment(&mut **tx, input)
            .await?
            .is_some_and(|env| env != a.environment.id),
        None => false,
    };
    let update_projection = current && !elsewhere;
    let candidate_id = candidate_input.map(|input| input.id);
    let trial_owner = private_dependency_owner(
        tx,
        intent,
        a,
        run_id,
        candidate_id,
        project_id,
        update_projection,
    )
    .await?;
    anyhow::ensure!(
        !matches!(&a.subject, Subject::Source(_)) || visibility == "private",
        "native source evidence belongs to a private candidate"
    );
    let build_id: Option<Uuid> = match (&a.subject, project_id) {
        (Subject::Project(p), Some(pid)) => {
            let r = sqlx::query(
                "insert into builds (project_id, commit, environment_id, toolchain, manifest_sha256, visibility)
                 values ($1, $2, $3, $4, $5, $6)
                 on conflict (project_id, commit, toolchain) do update set manifest_sha256 =
                     case when $7 then excluded.manifest_sha256 else builds.manifest_sha256 end
                 returning id",
            )
            .bind(pid)
            .bind(&p.commit)
            .bind(&a.environment.id)
            .bind(&a.environment.toolchain)
            .bind(&p.manifest_sha256)
            .bind(&visibility)
            .bind(current)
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
        Subject::Project(_) | Subject::Source(_) => "project",
        Subject::Export(_) => {
            anyhow::bail!("record a submitted export through export_checks::record")
        }
    };
    // Each declaration is judged on its own (crate::listing); a run that did not pass judges none.
    // A run that took its library's compiled modules as given counts its kernels only when QED
    // takes that library image as given (ADR 0058), or when the run names a replay of the image
    // that QED holds (ADR 0048).
    let without_basis = listing::takes_library_modules(a)
        && !listing::library_given(a)
        && match &a.library_replay {
            Some(r) if listing::names_library_replay(a) => {
                !super::library_replay::set_holds(&mut **tx, r).await?
            }
            _ => true,
        };
    let counted = if a.claim.result == RunResult::Pass && !without_basis {
        listing::counted_kernels(a)
    } else {
        Vec::new()
    };
    // Whether a declaration with only the standard axioms would list as verified from this run:
    // what a project-version DOI rests on (docs/dois.md). Fixed when the run is recorded, from the
    // same counted kernels that judge its declarations. It is not a verdict.
    let kernels_meet_listing_rule =
        a.claim.result == RunResult::Pass && listing::judge(&[], &counted).status == "verified";
    let vid: Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version, started_at, finished_at, result,
                                    reason, kernels, stats, attestation, attestation_sha256, kind, runner, subject_sha256,
                                    run_id, visibility, candidate_input_generation, owner_id,
                                    kernels_meet_listing_rule)
         values ($1, $2, $3, $4, $5::timestamptz, $6::timestamptz, $7, $8, $9, $10, $11,
                 $12, $13, $14, $15, $16, $17, $18, $19, $20)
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
    .bind(candidate_input.map_or(0, |input| input.generation))
    .bind(trial_owner)
    .bind(kernels_meet_listing_rule)
    .fetch_one(&mut **tx)
    .await?;
    let judgements: Vec<Option<listing::Judgement>> = declarations
        .iter()
        .map(|d| {
            (a.claim.result == RunResult::Pass).then(|| {
                listing::judge_declaration(
                    &d.axioms,
                    d.sorry_in_statement,
                    d.sorry_in_proof,
                    &counted,
                )
            })
        })
        .collect();
    let ids = insert_declarations(tx, vid, declarations, &judgements).await?;
    let mut decl_ids: Vec<(&DeclarationRow, Uuid, &'static str)> = Vec::new();
    for ((d, id), j) in declarations.iter().zip(ids).zip(&judgements) {
        let status = j.as_ref().map(|j| j.status).unwrap_or("pending");
        decl_ids.push((d, id, status));
    }
    // Theorems: a passing run lists what it proved; a run that did not pass, or ran elsewhere,
    // changes no listing.
    if a.claim.result == RunResult::Pass
        && trial_owner.is_none()
        && update_projection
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
                            ancestry,
                            without_basis,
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
                                ancestry,
                                without_basis,
                            },
                        )
                        .await?;
                    }
                }
            }
            // Native revisions are drafts until an owner publishes the passing run. A check of a
            // submitted export lists through its registry entries (ADR 0056, decision 6).
            Subject::Source(_) | Subject::Export(_) => {}
        }
    }
    // A run that a counted kernel or check rejected, of the same subject in the same environment as
    // the passing run a theorem is listed by, takes the listing back: the theorem is `failed`,
    // never listed or indexed, and its latest verification is the failed one. A fault is no verdict
    // and changes nothing (docs/architecture.md, "Re-verification").
    let batch_only = if let Some(id) = candidate_id {
        sqlx::query_scalar::<_, bool>(
            "select source_id = 'verification-requests' from candidates where id=$1",
        )
        .bind(id)
        .fetch_one(&mut **tx)
        .await?
    } else {
        false
    };
    if a.claim.result == RunResult::Fail
        && trial_owner.is_none()
        && update_projection
        && !batch_only
    {
        // A published item is listed by the public copy of its private run, whose subject names
        // the batch; a re-check of its public candidate runs the same files under the
        // candidate's own spec, so it is matched by the candidate (ADR 0045).
        sqlx::query(
            "update theorems t set status = 'failed', latest_verification_id = $1
             from verifications v
             where t.latest_verification_id = v.id and v.result = 'pass' and v.runner = 'qed'
               and v.environment_id = $3 and $4 = 'qed'
               and (v.subject_sha256 = $2
                    or (v.candidate_id = $5
                        and exists (select 1 from publication_records p where p.verification_id = v.id)))",
        )
        .bind(vid)
        .bind(a.subject.digest()?)
        .bind(&a.environment.id)
        .bind(&a.run.runner)
        .bind(candidate_id)
        .execute(&mut **tx)
        .await?;
    }
    let sealed = match intent {
        RecordIntent::Publication(p) => record_publication(tx, vid, p).await?,
        _ => a.attestation_sha256.clone(),
    };
    let entry = append_log(tx, vid, &sealed).await?;
    // A publication has no run of its own: `run_id` names the private run, which stays as it is.
    if !matches!(intent, RecordIntent::Publication(_)) {
        let finished = sqlx::query("update runs set state = 'finished', result = $2, verification_id = $3, subject_sha256 = $4, owner_id = coalesce($5, owner_id), finished_at = now(), updated_at = now() where id = $1")
            .bind(run_id)
            .bind(a.claim.result.as_str())
            .bind(vid)
            .bind(a.subject.digest()?)
            .bind(trial_owner)
            .execute(&mut **tx)
            .await?
            .rows_affected();
        // The live record of the run this records, when it has one (ADR 0053, decision 10).
        if finished == 1 {
            super::runs::settle_steps(tx, run_id, &a.steps).await?;
        }
    }
    if let Some(c) = candidate_id.filter(|_| update_projection) {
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

/// Store the record of publication `p`, whose public verification is `vid`, and return its
/// SHA-256 for the log.
async fn record_publication(
    tx: &mut Transaction<'_, Postgres>,
    vid: Uuid,
    p: Publication<'_>,
) -> anyhow::Result<String> {
    let sha = p.record.sha256()?;
    sqlx::query(
        "insert into publication_records (verification_id, private_verification_id, source_id, record, record_sha256)
         values ($1, $2, $3, $4, $5)",
    )
    .bind(vid)
    .bind(p.private_verification_id)
    .bind(p.source_id)
    .bind(serde_json::to_value(p.record)?)
    .bind(&sha)
    .execute(&mut **tx)
    .await?;
    Ok(sha)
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
    /// The run's commit's ancestors (`RunOutput::ancestry`).
    ancestry: &'a [String],
    /// The run took its library's compiled modules as given with no basis QED accepts: QED does
    /// not take the image as given (ADR 0058) and the run names no replay of it that QED holds
    /// (ADR 0048), so it counts no kernel. Its kernels did accept it: like a fault, it takes the
    /// place of no theorem whose status rests on counted kernels.
    without_basis: bool,
}

async fn upsert_theorem(tx: &mut Transaction<'_, Postgres>, l: &Listing<'_>) -> anyhow::Result<()> {
    // first_verified_at is the first run that listed the theorem: verified or conditional. An
    // incomplete or unchecked run never sets it, and no later run moves it.
    // A theorem moves only to a run of the commit it rests on now or of a descendant of that
    // commit, as git listed the run's ancestry (COR3-03): a run of an older or unrelated commit,
    // whoever submitted it and whenever, adds a run to the history and never takes the theorem
    // back to that commit's statement (COR2-02). Commit dates are not used: a repository can
    // write any date. A pair, which has no commit, moves to a run of the same candidate or of one
    // created later. A run whose library has no basis (`without_basis`) adds a run to the
    // history and leaves a theorem whose status rests on counted kernels (verified, conditional,
    // open) on the run that gave it: a re-run in an image QED does not take as given counts no
    // kernel, and QED no longer replays a library to give it one (ADR 0058).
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
             join builds cb on cb.id = cur.build_id
             join verifications nv on nv.id = excluded.latest_verification_id
             join builds nb on nb.id = nv.build_id
             where cur.id = theorems.latest_verification_id and cb.commit <> nb.commit
               and not (cb.commit = any($11::text[])))
           and not exists (
             select 1 from verifications cur
             join candidates cc on cc.id = cur.candidate_id
             join verifications nv on nv.id = excluded.latest_verification_id
             join candidates nc on nc.id = nv.candidate_id
             where cur.id = theorems.latest_verification_id and cc.id <> nc.id
               and (cur.build_id is null or nv.build_id is null)
               and cc.created_at > nc.created_at)
           and not ($12 and theorems.status in ('verified', 'conditional', 'open'))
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
    .bind(l.ancestry)
    .bind(l.without_basis)
    .fetch_optional(&mut **tx)
    .await?;
    if moved.is_none() {
        return Ok(());
    }
    // The title is the docstring's first paragraph, shown as the author's words. Search covers the
    // name, the title, the docstring and the statement, as the site's queries read them.
    let doc = l.declaration.docstring.as_deref().map(str::trim);
    let title = crate::read::search::title_of(doc);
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
/// the fact is found here. An entry of a publication seals its record (ADR 0045): the record must
/// hash to the entry and name the attestation its verification carries.
pub async fn check_log(pool: &sqlx::PgPool) -> anyhow::Result<LogCheck> {
    let entries = all_entries(pool).await?;
    let head = crate::log::verify_chain(&entries)
        .map_err(|e| anyhow::anyhow!("the chain is broken: {e}"))?;
    let rows = sqlx::query(
        "select e.seq, e.attestation_sha256, v.attestation, p.record, p.record_sha256
         from log_entries e join verifications v on v.id = e.verification_id
         left join publication_records p on p.verification_id = v.id
         order by e.seq",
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
        let record: Option<serde_json::Value> = r.try_get("record")?;
        let sealed = match record {
            None => sealed,
            Some(record) => {
                let stored: Option<String> = r.try_get("record_sha256")?;
                let record: crate::publication::PublicationRecord = serde_json::from_value(record)
                    .map_err(|e| {
                        anyhow::anyhow!(
                            "entry {seq}: the stored publication record does not parse: {e}"
                        )
                    })?;
                anyhow::ensure!(
                    stored.as_deref() == Some(sealed.as_str()) && record.sha256()? == sealed,
                    "entry {seq}: the stored publication record is not the one the log sealed"
                );
                anyhow::ensure!(
                    record.names(&att),
                    "entry {seq}: the publication record names another attestation"
                );
                att.attestation_sha256.clone()
            }
        };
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
mod research_dependency_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// A transaction that acts as the worker's access role, which may append evidence and never
    /// change it (migrations/0401_access_roles.sql), so that every recording here runs with the
    /// privileges the worker has in production.
    async fn worker_tx(pool: &sqlx::PgPool) -> Transaction<'static, Postgres> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("set local role qed_worker_access")
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    /// Recording a run makes its live record agree with what it records: a step whose end was
    /// never written (its worker's fence lapsed while its claim still held, ADR 0053, decision 10)
    /// is written as recorded, and a step still `running` that the record does not have goes,
    /// with its live log. The site shows `run_steps` before the attestation.
    #[tokio::test]
    async fn recording_a_run_settles_its_live_record() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let mut att = crate::attestation::tests::sample();
        sqlx::query("insert into environments (id, toolchain) values ($1, $2)")
            .bind(&att.environment.id)
            .bind(&att.environment.toolchain)
            .execute(&pool)
            .await
            .unwrap();
        let run = Uuid::new_v4();
        att.run.run_id = run.to_string();
        let att = att.seal().unwrap();
        crate::db::runs::create_run(&pool, run, None, None, "pair", "qed", &att.environment.id)
            .await
            .unwrap();
        let step = &att.steps[0];
        crate::db::runs::step_started(&pool, run, step.idx, &step.name, step.kind, &[])
            .await
            .unwrap();
        crate::db::runs::step_started(&pool, run, 7, "build:stray", step.kind, &[])
            .await
            .unwrap();
        assert!(
            crate::db::runs::append_log(&pool, run, 7, 1, b"stray")
                .await
                .unwrap()
        );
        let mut tx = worker_tx(&pool).await;
        record(&mut tx, run, None, None, &att, &[], &[])
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let steps: Vec<(i32, String, Option<String>, Option<String>)> = sqlx::query_as(
            "select idx, state, verdict, reason from run_steps where run_id = $1 order by idx",
        )
        .bind(run)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            steps,
            vec![(
                step.idx as i32,
                "done".to_string(),
                Some(step.verdict.as_str().to_string()),
                Some(step.reason.clone())
            )]
        );
        let chunks: i64 =
            sqlx::query_scalar("select count(*) from run_log_chunks where run_id = $1")
                .bind(run)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(chunks, 0, "the stray step's live log goes with it");
    }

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
                sorry_in_statement: false,
                sorry_in_proof: false,
                closure_sha256: None,
            })
            .collect();
        let judgements = vec![None; rows.len()];
        let mut tx = worker_tx(&pool).await;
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
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
        };
        let mut tx = worker_tx(&pool).await;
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
                let mut tx = worker_tx(&pool).await;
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
                        ancestry: &[],
                        without_basis: false,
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
        let mut tx = worker_tx(&pool).await;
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
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
        }];
        let r = record(&mut tx, run, None, None, &a, &rows, &[])
            .await
            .unwrap();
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
            path: None,
            comparators: Default::default(),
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
            sorry_in_statement: false,
            sorry_in_proof: false,
            closure_sha256: None,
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

    #[tokio::test]
    async fn a_private_verification_request_does_not_retract_a_public_result() {
        let Some(pool) = crate::db::testdb::pool().await else {
            return;
        };
        let pid = setup(&pool).await;
        let prior = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let rows = [theorem_row("Demo.t", None, "True")];
        let prior_id = record_run(&pool, pid, &prior, &rows).await;
        sqlx::query("insert into sources(id,name,kind) values('verification-requests','Private requests','submissions')").execute(&pool).await.unwrap();
        let candidate:Uuid=sqlx::query_scalar("insert into candidates(source_id,external_id,kind,visibility,state) values('verification-requests','batch-test','build','private','running') returning id").fetch_one(&pool).await.unwrap();
        let failed = project_run("c1", "v4.33.1-core", v433(StepVerdict::Rejected));
        let mut tx = pool.begin().await.unwrap();
        record(
            &mut tx,
            Uuid::new_v4(),
            Some(CandidateInput::initial(candidate)),
            None,
            &failed,
            &[],
            &[],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), prior_id))
        );
        let state: String = sqlx::query_scalar("select state from candidates where id=$1")
            .bind(candidate)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(state, "failed");
    }

    async fn record_run(
        pool: &sqlx::PgPool,
        pid: Uuid,
        a: &Attestation,
        rows: &[DeclarationRow],
    ) -> Uuid {
        let mut tx = worker_tx(pool).await;
        let r = record(&mut tx, Uuid::new_v4(), None, Some(pid), a, rows, &[])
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

    /// v4.33.1's counted kernels both load compiled modules through Lean's own import and record
    /// no reader, as no run before readers did: each reads as its family's own, so a recorded
    /// v4.33.1 run lists as before, conditional declarations included (owner decision of
    /// 19 Dec 2026; docs/verification.md, "Readers").
    #[test]
    fn a_v4_33_1_run_without_readers_lists_as_before() {
        let a = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        assert!(a.steps.iter().all(|s| !s.outputs.contains_key("reader")));
        let k = crate::listing::counted_kernels(&a);
        assert_eq!(
            crate::listing::judge(&["propext".into()], &k).status,
            "verified"
        );
        assert_eq!(
            crate::listing::judge(&["Demo.big".into()], &k).status,
            "conditional"
        );
    }

    /// A run that replayed only its own modules on top of a library's compiled modules lists
    /// nothing: no kernel of the run checked the library (ADR 0021). Fresh replay in the same
    /// environment, and module replay without a library, are judged as before.
    #[test]
    fn a_run_that_took_a_library_as_given_lists_nothing() {
        let with_input = |input: &str| {
            let mut steps = v433(StepVerdict::Ok);
            for s in steps.iter_mut().filter(|s| s.counts) {
                s.outputs.insert("input".into(), serde_json::json!(input));
            }
            steps
        };
        let mut library = project_run("c1", "v4.33.1-fc", with_input("module"));
        library
            .environment
            .packages
            .insert("mathlib".into(), "a".repeat(40));
        assert!(crate::listing::library_without_basis(&library));
        let counted = crate::listing::counted_kernels(&library);
        assert!(counted.is_empty());
        assert_eq!(crate::listing::judge(&[], &counted).status, "unchecked");

        let mut fresh = project_run("c1", "v4.33.1-fc", with_input("fresh"));
        fresh.environment.packages = library.environment.packages.clone();
        assert!(!crate::listing::library_without_basis(&fresh));
        assert_eq!(crate::listing::counted_kernels(&fresh).len(), 2);

        // An advisory module kernel would not decide the listing either.
        let mut advisory = project_run("c1", "v4.33.1-fc", {
            let mut steps = with_input("fresh");
            for s in steps.iter_mut().filter(|s| !s.counts) {
                s.outputs
                    .insert("input".into(), serde_json::json!("module"));
            }
            steps
        });
        advisory.environment.packages = library.environment.packages.clone();
        assert!(!crate::listing::library_without_basis(&advisory));

        // A counted kernel that does not say what it read is taken to have read modules.
        let mut unsaid = project_run("c1", "v4.33.1-fc", v433(StepVerdict::Ok));
        unsaid.environment.packages = library.environment.packages.clone();
        assert!(crate::listing::library_without_basis(&unsaid));
        let mut export = project_run("c1", "v4.33.1-fc", with_input("export"));
        export.environment.packages = library.environment.packages.clone();
        assert!(!crate::listing::library_without_basis(&export));

        let core = project_run("c1", "v4.33.1-core", with_input("module"));
        assert!(core.environment.packages.is_empty());
        assert!(!crate::listing::library_without_basis(&core));
        assert_eq!(crate::listing::counted_kernels(&core).len(), 2);
    }

    /// A library run whose counted module kernels are the kernels of the replay set it names.
    fn library_run(set: &crate::library_replay::LibraryReplaySet, named: bool) -> Attestation {
        let mut steps = v433(StepVerdict::Ok);
        for s in steps.iter_mut().filter(|s| s.counts) {
            s.outputs
                .insert("input".into(), serde_json::json!("module"));
            let name = s.name.strip_prefix("kernel:").unwrap();
            s.outputs
                .insert("binary_sha256".into(), serde_json::json!(set.kernels[name]));
        }
        let mut a = project_run("c1", &set.environment, steps);
        a.environment
            .packages
            .insert("mathlib".into(), "a".repeat(40));
        a.environment
            .images
            .insert("environment".into(), set.image.clone());
        a.environment.kernel_profile = set.kernel_profile.clone();
        a.library_replay = named.then(|| set.reference().unwrap());
        a.seal().unwrap()
    }

    /// A library run that names a replay of its own image by its own kernel binaries counts its
    /// kernels (ADR 0048). Any difference in what the replay was of, or by, takes that back.
    #[test]
    fn a_library_run_that_names_its_replay_counts_its_kernels() {
        let set = crate::library_replay::tests::set();
        let named = library_run(&set, true);
        assert!(crate::listing::takes_library_modules(&named));
        assert!(crate::listing::names_library_replay(&named));
        assert!(!crate::listing::library_without_basis(&named));
        let counted = crate::listing::counted_kernels(&named);
        assert_eq!(counted.len(), 2);
        assert_eq!(crate::listing::judge(&[], &counted).status, "verified");

        assert!(crate::listing::library_without_basis(&library_run(
            &set, false
        )));
        let changes: [fn(&mut Attestation); 5] = [
            |a| {
                a.environment.images.insert(
                    "environment".into(),
                    format!("ghcr.io/stubbi/qed-env@sha256:{}", "9".repeat(64)),
                );
            },
            |a| a.environment.kernel_profile = "v4.33-fresh+v4.36-advisory".into(),
            |a| {
                a.steps[1]
                    .outputs
                    .insert("binary_sha256".into(), serde_json::json!("9".repeat(64)));
            },
            |a| {
                a.steps[1].outputs.remove("binary_sha256");
            },
            |a| a.steps[1].name = "kernel:lean4lean-4.36".into(),
        ];
        for change in changes {
            let mut a = named.clone();
            change(&mut a);
            let a = a.seal().unwrap();
            assert!(
                crate::listing::library_without_basis(&a),
                "{:?}",
                a.steps[1]
            );
            assert!(crate::listing::counted_kernels(&a).is_empty());
        }
    }

    /// The record path lists a library run only on a replay set the database holds.
    #[tokio::test]
    async fn a_library_run_lists_only_on_a_replay_the_database_holds() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let local = crate::library_replay::tests::set();
        crate::db::library_replay::tests::environment(&pool, &local.environment).await;
        let rows = [theorem_row("Demo.t", None, "True")];
        // A set nobody recorded: the run's kernels count for nothing.
        record_run(&pool, pid, &library_run(&local, true), &rows).await;
        assert_eq!(theorem(&pool, "Demo.t").await.unwrap().0, "unchecked");
        let library = |pool: sqlx::PgPool, v: Uuid| async move {
            crate::read::verifications::run_library(&pool, v)
                .await
                .unwrap()
        };
        let v = theorem(&pool, "Demo.t").await.unwrap().1;
        assert_eq!(
            library(pool.clone(), v).await,
            crate::read::verifications::RunLibrary::WithoutBasis
        );

        let sealed = sealed_replay(&pool, &local).await;
        record_run(&pool, pid, &library_run(&sealed, true), &rows).await;
        let (status, v) = theorem(&pool, "Demo.t").await.unwrap();
        assert_eq!(status, "verified");
        assert!(matches!(
            library(pool.clone(), v).await,
            crate::read::verifications::RunLibrary::Replayed { .. }
        ));
    }

    /// A run in the library environment QED takes as given (ADR 0058), with its counted module
    /// kernels' verdicts `steps`, and no replay set.
    fn given_library_run(steps: Vec<StepRecord>) -> Attestation {
        let image = crate::library_basis::tests::given_image();
        let mut steps = steps;
        for s in steps.iter_mut().filter(|s| s.counts) {
            s.outputs
                .insert("input".into(), serde_json::json!("module"));
        }
        let mut a = project_run("c1", "v4.33.1-fc-9097e2f9", steps);
        a.environment.packages.insert(
            "mathlib".into(),
            "0df444a360eaa60ab8c11dca51a86af692955474".into(),
        );
        a.environment
            .images
            .insert("environment".into(), image.clone());
        a.environment.kernel_profile = "v4.33-module-replay+v4.36-advisory".into();
        a.environment.library =
            crate::library_basis::LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
        a.claim.result = RunResult::of_steps(&a.steps);
        a.seal().unwrap()
    }

    /// The record path lists a run on a library QED takes as given without a replay set, when its
    /// counted kernels accept it; a run that a counted kernel rejected or faulted lists nothing
    /// (ADR 0058).
    #[tokio::test]
    async fn a_run_on_a_library_taken_as_given_lists_without_a_replay_set() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        crate::db::library_replay::tests::environment(&pool, "v4.33.1-fc-9097e2f9").await;
        let given = given_library_run(v433(StepVerdict::Ok));
        assert!(given.library_replay.is_none());
        record_run(&pool, pid, &given, &[theorem_row("Demo.t", None, "True")]).await;
        let (status, v) = theorem(&pool, "Demo.t").await.unwrap();
        assert_eq!(status, "verified");
        let crate::read::verifications::RunLibrary::Given {
            record,
            given_now,
            replay_set_sha256,
        } = crate::read::verifications::run_library(&pool, v)
            .await
            .unwrap()
        else {
            panic!("the run's library is taken as given");
        };
        assert_eq!(record.image, crate::library_basis::tests::given_image());
        assert!(given_now);
        assert!(replay_set_sha256.is_none());
        // Review of #343, round 3, L3: once its image leaves the table, the run reads back as it
        // was recorded, verified. Here the run's sealed and mounted image become one the table
        // never named.
        let gone = format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64));
        sqlx::query(
            "update verifications set attestation = jsonb_set(jsonb_set(attestation,
                 '{environment,images,environment}', to_jsonb($2::text)),
                 '{environment,library,image}', to_jsonb($2::text))
             where id = $1",
        )
        .bind(v)
        .bind(&gone)
        .execute(&pool)
        .await
        .unwrap();
        let r = crate::read::theorems::run_record(&pool, v, "Demo.t")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r.status.as_deref(), Some("verified"));

        for (name, verdict) in [
            ("Demo.r", StepVerdict::Rejected),
            ("Demo.f", StepVerdict::Fault),
        ] {
            let a = given_library_run(v433(verdict));
            assert_ne!(a.claim.result, RunResult::Pass);
            record_run(&pool, pid, &a, &[theorem_row(name, None, "True")]).await;
            assert!(theorem(&pool, name).await.is_none(), "{name}");
        }
    }

    /// Review of #343, round 2, L2: a run is described by the record its attestation sealed, so
    /// that a run listed on an image a later change takes out of the table of given images still
    /// says it took that image as given, and that QED no longer does. A record that names another
    /// image than the run mounted is no basis, and neither is no record.
    #[test]
    fn a_run_is_described_by_the_library_record_it_sealed() {
        use crate::read::verifications::{RunLibrary, of_attestation};
        let given = given_library_run(v433(StepVerdict::Ok));
        assert!(matches!(
            of_attestation(&given, false),
            RunLibrary::Given {
                given_now: true,
                replay_set_sha256: None,
                ..
            }
        ));
        // The same run on an image the table no longer names.
        let gone = format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64));
        let mut swapped = given.clone();
        swapped
            .environment
            .images
            .insert("environment".into(), gone.clone());
        if let Some(l) = swapped.environment.library.as_mut() {
            l.image = gone.clone();
        }
        let RunLibrary::Given {
            record, given_now, ..
        } = of_attestation(&swapped, false)
        else {
            panic!("the sealed record says the library was taken as given");
        };
        assert_eq!(record.image, gone);
        assert!(!given_now);
        assert!(
            crate::listing::library_without_basis(&swapped),
            "a new run counts nothing"
        );
        // A record of another image than the run mounted, or none, is no basis.
        let mut other = given.clone();
        other
            .environment
            .images
            .insert("environment".into(), gone.clone());
        assert_eq!(of_attestation(&other, false), RunLibrary::WithoutBasis);
        let mut none = given.clone();
        none.environment.library = None;
        assert_eq!(of_attestation(&none, false), RunLibrary::WithoutBasis);
    }

    /// `run` at another commit, sealed again.
    fn at_commit(run: &Attestation, commit: &str) -> Attestation {
        let mut a = run.clone();
        if let Subject::Project(p) = &mut a.subject {
            p.commit = commit.into();
        }
        a.run.run_id = Uuid::new_v4().to_string();
        a.seal().unwrap()
    }

    /// A project version is due a DOI only from a run whose counted kernels met the listing rule
    /// when it was recorded: the column the worker stores says what the listing of the run's
    /// declarations says, in every case the listing tells apart (ADR 0021, ADR 0048, ADR 0058,
    /// docs/dois.md).
    #[tokio::test]
    async fn a_project_version_is_due_a_doi_only_from_a_run_that_lists() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let local = crate::library_replay::tests::set();
        crate::db::library_replay::tests::environment(&pool, &local.environment).await;
        crate::db::library_replay::tests::environment(&pool, "v4.33.1-fc-9097e2f9").await;
        let sealed_set = crate::library_replay::LibraryReplaySet {
            modules_sha256: "e".repeat(64),
            ..local.clone()
        };
        let sealed = sealed_replay(&pool, &sealed_set).await;
        let mut one_family = v433(StepVerdict::Ok);
        one_family.remove(1);
        let runs = [
            // No library: the listing rule holds.
            (
                "c1",
                project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok)),
                true,
            ),
            // Counted kernels of one family: unchecked.
            ("c2", project_run("c2", "v4.33.1-core", one_family), false),
            // A counted kernel rejected: the run did not pass.
            (
                "c3",
                project_run("c3", "v4.33.1-core", v433(StepVerdict::Rejected)),
                false,
            ),
            // A library taken as given with no basis: no named set, or one QED does not hold.
            ("c4", at_commit(&library_run(&local, false), "c4"), false),
            ("c5", at_commit(&library_run(&local, true), "c5"), false),
            // A library with a basis: a sealed set QED holds (ADR 0048), or an image QED takes
            // as given (ADR 0058).
            ("c6", at_commit(&library_run(&sealed, true), "c6"), true),
            (
                "c7",
                at_commit(&given_library_run(v433(StepVerdict::Ok)), "c7"),
                true,
            ),
        ];
        for (commit, a, meets) in &runs {
            let name = format!("Demo.{commit}");
            let v = record_run(&pool, pid, a, &[theorem_row(&name, None, "True")]).await;
            let stored: Option<bool> = sqlx::query_scalar(
                "select kernels_meet_listing_rule from verifications where id = $1",
            )
            .bind(v)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(stored, Some(*meets), "{commit}");
            let listed = theorem(&pool, &name)
                .await
                .is_some_and(|(status, _)| status == "verified");
            assert_eq!(
                listed, *meets,
                "{commit}: the column says what the listing says"
            );
        }
        let due = |pool: sqlx::PgPool| async move {
            let mut due = crate::read::trust::versions_due_doi(&pool, 1000)
                .await
                .unwrap();
            due.sort();
            due
        };
        let want = |commits: &[&str]| -> Vec<(Uuid, String)> {
            commits.iter().map(|c| (pid, c.to_string())).collect()
        };
        assert_eq!(due(pool.clone()).await, want(&["c1", "c6", "c7"]));

        // A run recorded before the column existed is due nothing until it runs again.
        sqlx::query(
            "update verifications v set kernels_meet_listing_rule = null from builds b
             where b.id = v.build_id and b.commit = 'c1'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert_eq!(due(pool.clone()).await, want(&["c6", "c7"]));
    }

    /// The set of `local`'s image, as the replay of ADR 0048 sealed it before ADR 0058.
    async fn sealed_replay(
        pool: &sqlx::PgPool,
        local: &crate::library_replay::LibraryReplaySet,
    ) -> crate::library_replay::LibraryReplaySet {
        crate::db::library_replay::tests::store_set(pool, local).await;
        local.clone()
    }

    /// A passing library run that counts no kernel only because it names no replay QED holds for
    /// its kernels, as the daily sample's re-run after a new kernel binary does, takes the place of
    /// no theorem whose status rests on counted kernels (ADR 0048). It still replaces an unlisted
    /// one.
    #[tokio::test]
    async fn a_run_without_a_replay_of_its_kernels_changes_no_listing() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let local = crate::library_replay::tests::set();
        crate::db::library_replay::tests::environment(&pool, &local.environment).await;
        let sealed = sealed_replay(&pool, &local).await;
        let mut open = theorem_row("Demo.u", None, "True");
        open.axioms = vec!["sorryAx".into()];
        open.sorry_in_proof = true;
        let rows = [
            theorem_row("Demo.t", None, "True"),
            open,
            theorem_row("Demo.w", None, "True"),
        ];
        let listed = record_run(&pool, pid, &library_run(&sealed, true), &rows[..2]).await;
        let kept = [("Demo.t", "verified"), ("Demo.u", "open")];
        for (name, status) in kept {
            assert_eq!(theorem(&pool, name).await.unwrap(), (status.into(), listed));
        }

        // A new binary of a counted kernel: no sealed set names it yet.
        let mut rebuilt = library_run(&sealed, true);
        rebuilt.steps[1]
            .outputs
            .insert("binary_sha256".into(), serde_json::json!("9".repeat(64)));
        let rebuilt = rebuilt.seal().unwrap();
        // A run that names no set, and one that names a set QED does not hold.
        let unnamed = library_run(&sealed, false);
        let mut unheld_set = sealed.clone();
        unheld_set.kernels_sha256 = "8".repeat(64);
        let unheld = library_run(&unheld_set, true);
        for a in [rebuilt, unnamed, unheld] {
            let v = record_run(&pool, pid, &a, &rows).await;
            for (name, status) in kept {
                assert_eq!(
                    theorem(&pool, name).await.unwrap(),
                    (status.into(), listed),
                    "{name} stays on the run that gave its status"
                );
            }
            assert_eq!(
                theorem(&pool, "Demo.w").await.unwrap(),
                ("unchecked".into(), v),
                "an unlisted theorem moves to the newer run"
            );
        }

        // A run that names the held set moves them all, as before.
        let v = record_run(&pool, pid, &library_run(&sealed, true), &rows).await;
        for (name, status) in [
            ("Demo.t", "verified"),
            ("Demo.u", "open"),
            ("Demo.w", "verified"),
        ] {
            assert_eq!(theorem(&pool, name).await.unwrap(), (status.into(), v));
        }
    }

    #[tokio::test]
    async fn a_passing_native_run_records_evidence_without_listing_a_theorem() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let prior = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let public_rows = [theorem_row("Demo.t", None, "True")];
        let prior_id = record_run(&pool, pid, &prior, &public_rows).await;
        let mut draft = project_run("c2", "v4.33.1-core", v433(StepVerdict::Ok));
        draft.subject = Subject::Source(crate::attestation::SourceSubject {
            revision_sha256: "ab".repeat(32),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            input: crate::attestation::InputFile {
                role: "source".into(),
                module: "Proof".into(),
                path: "Proof.lean".into(),
                sha256: "ef".repeat(32),
                bytes: 42,
            },
            lakefile_sha256: "bc".repeat(32),
            manifest_sha256: "cd".repeat(32),
        });
        let draft = draft.seal().unwrap();
        let draft_rows = [
            theorem_row("Demo.t", None, "False"),
            theorem_row("Draft.new", None, "True"),
        ];
        let candidate: Uuid = sqlx::query_scalar(
            "insert into candidates (source_id, external_id, kind, project_id, visibility)
             values ('s', 'native-test-revision', 'build', $1, 'private') returning id",
        )
        .bind(pid)
        .fetch_one(&pool)
        .await
        .unwrap();
        let mut tx = worker_tx(&pool).await;
        let draft_id = record(
            &mut tx,
            Uuid::new_v4(),
            Some(CandidateInput::initial(candidate)),
            Some(pid),
            &draft,
            &draft_rows,
            &[],
        )
        .await
        .unwrap()
        .verification_id;
        tx.commit().await.unwrap();

        let visibility: String =
            sqlx::query_scalar("select visibility from verifications where id = $1")
                .bind(draft_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(visibility, "private");
        assert_ne!(prior_id, draft_id);
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), prior_id))
        );
        assert_eq!(theorem(&pool, "Draft.new").await, None);
        let count: i64 =
            sqlx::query_scalar("select count(*) from declarations where verification_id = $1")
                .bind(draft_id)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 2);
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
        ancestry: &[String],
    ) -> Uuid {
        record_input_run(pool, pid, CandidateInput::initial(c), a, rows, ancestry).await
    }

    async fn record_input_run(
        pool: &sqlx::PgPool,
        pid: Uuid,
        input: CandidateInput,
        a: &Attestation,
        rows: &[DeclarationRow],
        ancestry: &[String],
    ) -> Uuid {
        let mut tx = worker_tx(pool).await;
        let r = record(
            &mut tx,
            Uuid::new_v4(),
            Some(input),
            Some(pid),
            a,
            rows,
            ancestry,
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        r.verification_id
    }

    #[tokio::test]
    async fn only_current_inputs_move_listings_and_failures_match_the_comparator_scope()
    -> anyhow::Result<()> {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return Ok(());
        };
        let pid = setup(&pool).await;
        let env = "v4.33.1-core";
        let mut candidate = registry::NewCandidate {
            source_id: "s".into(),
            external_id: "p".into(),
            kind: "build".into(),
            project_id: Some(pid),
            payload: serde_json::json!({"spec": {"kind": "project", "comparators": ["a.json"]}}),
            provenance: serde_json::json!({}),
        };
        let (id, true) = registry::upsert_candidate(&pool, &candidate).await? else {
            panic!("the first scope should need a run");
        };
        let a_input = CandidateInput::initial(id);
        let attempt = |path: &str, verdict| -> anyhow::Result<Attestation> {
            let mut a = project_run("c1", env, v433(verdict));
            let Subject::Project(subject) = &mut a.subject else {
                unreachable!();
            };
            subject.comparators.insert(path.to_owned());
            Ok(a.seal()?)
        };
        let row = theorem_row("Demo.t", None, "True");
        let rows = std::slice::from_ref(&row);
        let first = record_input_run(
            &pool,
            pid,
            a_input,
            &attempt("a.json", StepVerdict::Ok)?,
            rows,
            &[],
        )
        .await;

        candidate.payload["spec"]["comparators"] = serde_json::json!(["b.json"]);
        assert_eq!(
            registry::upsert_candidate(&pool, &candidate).await?,
            (id, true)
        );
        let b_input = CandidateInput { id, generation: 1 };
        assert_eq!(registry::begin_run(&pool, a_input, env).await?, None);
        assert_eq!(registry::pass_environment(&pool, b_input).await?, None);
        let stale_row = theorem_row("Demo.stale", None, "True");
        let stale_pass = record_input_run(
            &pool,
            pid,
            a_input,
            &attempt("a.json", StepVerdict::Ok)?,
            &[stale_row],
            &[],
        )
        .await;
        assert_eq!(theorem(&pool, "Demo.stale").await, None);
        assert_eq!(candidate_state(&pool, id).await, "new");
        let archived: (i64, bool) = sqlx::query_as(
            "select candidate_input_generation, exists (select 1 from log_entries where verification_id = $1)
             from verifications where id = $1",
        )
        .bind(stale_pass)
        .fetch_one(&pool)
        .await?;
        assert_eq!(archived, (0, true));

        record_input_run(
            &pool,
            pid,
            b_input,
            &attempt("b.json", StepVerdict::Rejected)?,
            &[],
            &[],
        )
        .await;
        assert_eq!(candidate_state(&pool, id).await, "failed");
        record_input_run(
            &pool,
            pid,
            a_input,
            &attempt("a.json", StepVerdict::Rejected)?,
            &[],
            &[],
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), first))
        );

        let second = record_input_run(
            &pool,
            pid,
            b_input,
            &attempt("b.json", StepVerdict::Ok)?,
            rows,
            &[],
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), second))
        );
        candidate.payload =
            serde_json::json!({"spec": {"kind": "project"}, "skip": "source withdrawal"});
        assert_eq!(
            registry::upsert_candidate(&pool, &candidate).await?,
            (id, false)
        );
        let withdrawn = registry::candidate(&pool, id).await?;
        assert_eq!(
            (withdrawn.input_generation, withdrawn.state.as_str()),
            (2, "skipped")
        );
        record_input_run(
            &pool,
            pid,
            b_input,
            &attempt("b.json", StepVerdict::Rejected)?,
            &[],
            &[],
        )
        .await;
        assert_eq!(candidate_state(&pool, id).await, "skipped");
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), second))
        );

        candidate.payload =
            serde_json::json!({"spec": {"kind": "project", "comparators": ["a.json"]}});
        assert_eq!(
            registry::upsert_candidate(&pool, &candidate).await?,
            (id, true)
        );
        assert_eq!(registry::candidate(&pool, id).await?.input_generation, 3);
        assert_eq!(registry::begin_run(&pool, a_input, env).await?, None);
        Ok(())
    }

    /// COR2-02, COR3-03: commits c1 < c2 pass. A re-check of c1, and a submission of c1 made after
    /// c2's (a candidate created later), both pass again. The theorem stays on c2's run and
    /// statement, because c2 is not among c1's ancestors; c1's runs are in its history. A run of
    /// c3, which descends from c2, moves it.
    #[tokio::test]
    async fn a_run_of_an_older_commit_never_moves_the_theorem_back() {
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
        let ancestry =
            |commits: &[&str]| -> Vec<String> { commits.iter().map(|c| c.to_string()).collect() };
        let one = std::slice::from_ref(&old);
        record_candidate_run(&pool, pid, c1, &pass("c1"), one, &ancestry(&["c1"])).await;
        let v2 = record_candidate_run(
            &pool,
            pid,
            c2,
            &pass("c2"),
            std::slice::from_ref(&new),
            &ancestry(&["c2", "c1"]),
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v2))
        );
        record_candidate_run(&pool, pid, c1, &pass("c1"), one, &ancestry(&["c1"])).await;
        let later = candidate(&pool, pid, "c1-again", 0).await;
        record_candidate_run(&pool, pid, later, &pass("c1"), one, &ancestry(&["c1"])).await;
        let (latest, statement, title): (Uuid, String, Option<String>) = sqlx::query_as(
            "select latest_verification_id, statement_sha256, title from theorems where name = 'Demo.t'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(latest, v2, "still c2's run");
        assert_eq!(statement, "22".repeat(32));
        assert_eq!(title.as_deref(), Some("New."));
        let c3 = candidate(&pool, pid, "c3", 3).await;
        let v4 = record_candidate_run(
            &pool,
            pid,
            c3,
            &pass("c3"),
            one,
            &ancestry(&["c3", "c2", "c1"]),
        )
        .await;
        assert_eq!(
            theorem(&pool, "Demo.t").await,
            Some(("verified".into(), v4)),
            "a descendant moves it, whenever its candidate was made"
        );
    }

    /// COR2-06, COR3-01: the worker's path for a candidate that passed in one environment and is
    /// run in another, as an environment sweep does. The run elsewhere leaves the candidate's
    /// state as it was (never `running`), moves no listing, pass or fail, and the daily sample
    /// still picks the candidate, in the environment of its listing. A failure in its own
    /// environment takes the listing back.
    #[tokio::test]
    async fn a_run_in_another_environment_leaves_the_candidate_alone() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let pid = setup(&pool).await;
        let c = candidate(&pool, pid, "c1", 0).await;
        let rows = [theorem_row("Demo.t", None, "True")];
        use crate::db::registry::{begin_run, sample_candidates};
        assert!(
            !begin_run(&pool, CandidateInput::initial(c), "v4.33.1-core")
                .await
                .unwrap()
                .unwrap()
        );
        assert_eq!(candidate_state(&pool, c).await, "running");
        let pass = project_run("c1", "v4.33.1-core", v433(StepVerdict::Ok));
        let v1 = record_candidate_run(&pool, pid, c, &pass, &rows, &[]).await;
        assert_eq!(candidate_state(&pool, c).await, "verified");
        for steps in [v433(StepVerdict::Ok), v433(StepVerdict::Rejected)] {
            assert!(
                begin_run(&pool, CandidateInput::initial(c), "v4.36.0-core")
                    .await
                    .unwrap()
                    .unwrap(),
                "elsewhere"
            );
            assert_eq!(candidate_state(&pool, c).await, "verified", "never running");
            let other = project_run("c1", "v4.36.0-core", steps);
            record_candidate_run(&pool, pid, c, &other, &rows, &[]).await;
            assert_eq!(candidate_state(&pool, c).await, "verified");
            assert_eq!(
                theorem(&pool, "Demo.t").await,
                Some(("verified".into(), v1))
            );
        }
        assert_eq!(
            sample_candidates(&pool, 10).await.unwrap(),
            [(c, "v4.33.1-core".to_string())]
        );
        assert!(
            !begin_run(&pool, CandidateInput::initial(c), "v4.33.1-core")
                .await
                .unwrap()
                .unwrap()
        );
        let fail = project_run("c1", "v4.33.1-core", v433(StepVerdict::Rejected));
        let v3 = record_candidate_run(&pool, pid, c, &fail, &rows, &[]).await;
        assert_eq!(candidate_state(&pool, c).await, "failed");
        assert_eq!(theorem(&pool, "Demo.t").await, Some(("failed".into(), v3)));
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
