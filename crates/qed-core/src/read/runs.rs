//! The steps of a verification run, their logs, and witness runs by other runners.
//!
//! A run the engine recorded has its steps in `run_steps`, the output of a running step in
//! `run_log_chunks`, and each finished step's log in the blob store under its SHA-256
//! (docs/verification.md, "Logs"). Development fixtures and older records keep their steps in the
//! attestation instead (`steps`, or `run.stages` in `qed.attestation/v2`).

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::{jf64, ji64, jstr};
use crate::blob::BlobStore;

/// The order and names of the steps QED shows for a run.
pub const STEP_ORDER: &[(&str, &str)] = &[
    ("fetch", "Fetch source"),
    ("resolve", "Resolve dependencies"),
    ("build", "Build"),
    ("export", "Export"),
    ("kernel:Lean default", "Kernel: Lean default"),
    ("kernel:Lean paranoid", "Kernel: Lean paranoid"),
    ("kernel:nanoda", "Kernel: nanoda"),
    ("kernel:lean4lean", "Kernel: lean4lean"),
    ("kernel:con-leche", "Kernel: con-leche"),
    ("kernel:con-ron", "Kernel: con-ron"),
    ("axioms", "Axiom check"),
    ("comparator", "Comparator"),
    ("seal", "Seal attestation"),
];

/// A step's outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Passed,
    Failed,
    Fault,
    Running,
    Queued,
    Skipped,
}

impl StepStatus {
    pub fn parse(s: &str) -> StepStatus {
        match s.to_ascii_lowercase().as_str() {
            "pass" | "passed" | "ok" | "success" | "succeeded" | "accepted" | "done" | "true" => {
                StepStatus::Passed
            }
            "fail" | "failed" | "rejected" | "refused" | "false" => StepStatus::Failed,
            "running" | "in_progress" | "started" => StepStatus::Running,
            "queued" | "pending" | "waiting" => StepStatus::Queued,
            "skipped" | "not_run" | "not run" | "unsupported" => StepStatus::Skipped,
            _ => StepStatus::Fault,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            StepStatus::Passed => "passed",
            StepStatus::Failed => "failed",
            StepStatus::Fault => "no verdict",
            StepStatus::Running => "running",
            StepStatus::Queued => "queued",
            StepStatus::Skipped => "skipped",
        }
    }
    pub fn class(self) -> &'static str {
        match self {
            StepStatus::Passed => "acc",
            StepStatus::Failed => "rej",
            StepStatus::Fault => "nov",
            StepStatus::Running => "run",
            StepStatus::Queued | StepStatus::Skipped => "nr",
        }
    }
}

/// One step of a run.
#[derive(Debug, Clone, Serialize)]
pub struct Step {
    /// 1-based position, used in anchors (`#step-4-L120`).
    pub index: usize,
    pub key: String,
    pub name: String,
    pub status: StepStatus,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub seconds: Option<f64>,
    pub exit_code: Option<i64>,
    pub image_digest: Option<String>,
    pub command: Option<String>,
    pub log_bytes: Option<i64>,
    pub log_sha256: Option<String>,
    pub log_truncated: bool,
    pub outputs: Vec<(String, String)>,
    pub cpu_seconds: Option<f64>,
    pub peak_memory_mb: Option<f64>,
    /// The row's own id and position, when the step came from the steps table.
    pub step_id: Option<String>,
    pub ordinal: Option<i64>,
    /// The engine's run this step belongs to, with `ordinal` its `idx`.
    pub run: Option<Uuid>,
    /// Why the step ended as it did, in the engine's words.
    pub reason: Option<String>,
    pub raw: serde_json::Value,
}

impl Step {
    /// For a build step that used a module an earlier run compiled (ADR 0023): that run's
    /// attestation SHA-256, and its verification when the step names it.
    pub fn reused_from(&self) -> Option<(String, Option<Uuid>)> {
        let get = |k: &str| {
            self.outputs
                .iter()
                .find(|(name, _)| name == k)
                .map(|(_, v)| v.as_str())
        };
        let from = get(crate::module::REUSED_FROM).filter(|s| crate::module::is_sha256(s))?;
        let verification = get(crate::module::REUSED_VERIFICATION).and_then(|v| v.parse().ok());
        Some((from.to_string(), verification))
    }
}

fn ordinal_of(r: &serde_json::Value) -> Option<i64> {
    ji64(r, "ordinal")
        .or_else(|| ji64(r, "position"))
        .or_else(|| ji64(r, "idx"))
        .or_else(|| ji64(r, "step_index"))
        .or_else(|| ji64(r, "seq"))
}

/// A step's log text, and whether QED kept all of it.
#[derive(Debug, Clone, Serialize)]
pub struct StepLog {
    pub text: String,
    pub truncated: bool,
    /// Bytes of the full log when it was cut.
    pub full_bytes: Option<i64>,
}

fn log_incomplete(step: &serde_json::Value) -> bool {
    step["outputs"]["log_incomplete"] == true
}

fn full_log_bytes(step: &serde_json::Value, log: Option<&serde_json::Value>) -> Option<i64> {
    if log_incomplete(step) {
        return None;
    }
    ji64(step, "log_bytes").or_else(|| log.and_then(|l| ji64(l, "bytes")))
}

fn step_from(index: usize, v: &serde_json::Value) -> Step {
    let key = jstr(v, "key")
        .or_else(|| jstr(v, "step"))
        .or_else(|| jstr(v, "stage"))
        .or_else(|| jstr(v, "kind"))
        .or_else(|| jstr(v, "name"))
        .unwrap_or_else(|| format!("step-{index}"));
    let name = jstr(v, "name")
        .filter(|n| n != &key)
        .or_else(|| {
            STEP_ORDER
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, n)| n.to_string())
        })
        .unwrap_or_else(|| title_case(&key));
    let status = jstr(v, "status")
        .or_else(|| jstr(v, "verdict"))
        .or_else(|| v.get("ok").and_then(|b| b.as_bool()).map(|b| b.to_string()))
        .map(|s| StepStatus::parse(&s))
        .unwrap_or(StepStatus::Fault);
    let mut outputs: Vec<(String, String)> = Vec::new();
    if let Some(o) = v.get("outputs").and_then(|o| o.as_object()) {
        for (k, val) in o {
            if let Some(s) = val.as_str() {
                outputs.push((k.clone(), s.to_string()));
            }
        }
    }
    let log = v.get("log").filter(|l| l.is_object());
    Step {
        index,
        name,
        status,
        started_at: jstr(v, "started_at"),
        finished_at: jstr(v, "finished_at"),
        seconds: jf64(v, "seconds").or_else(|| jf64(v, "wall_s")),
        exit_code: ji64(v, "exit_code"),
        image_digest: jstr(v, "image_digest").or_else(|| jstr(v, "image")),
        command: jstr(v, "command"),
        log_bytes: full_log_bytes(v, log),
        log_sha256: jstr(v, "log_sha256").or_else(|| log.and_then(|l| jstr(l, "sha256"))),
        log_truncated: log_incomplete(v)
            || v.get("log_truncated")
                .or_else(|| log.and_then(|l| l.get("truncated")))
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
        outputs,
        cpu_seconds: jf64(v, "cpu_seconds").or_else(|| jf64(v, "cpu_s")),
        peak_memory_mb: jf64(v, "peak_memory_mb").or_else(|| jf64(v, "max_rss_mb")),
        step_id: jstr(v, "id"),
        ordinal: ordinal_of(v),
        run: None,
        reason: jstr(v, "reason"),
        key,
        raw: v.clone(),
    }
}

/// A step as the engine records it, in `run_steps` or an attestation's `steps`: `name`
/// (`kernel:lean-default`), `kind`, `state`, `verdict`, `counts`, times in milliseconds, memory in
/// bytes, the command as a list, and the log's digest and sizes.
fn engine_step(index: usize, run: Option<Uuid>, v: &serde_json::Value) -> Step {
    // Parallel steps may start out of order. Their indices and log links must not move when a
    // missing earlier step appears. Older records without idx keep their display position.
    let index = ji64(v, "idx")
        .and_then(|idx| usize::try_from(idx).ok())
        .and_then(|idx| idx.checked_add(1))
        .unwrap_or(index);
    let key = jstr(v, "name").unwrap_or_else(|| format!("step-{index}"));
    let name = match key.split_once(':') {
        Some((kind, rest)) => format!("{}: {rest}", title_case(kind)),
        None => title_case(&key),
    };
    let status = match jstr(v, "state").as_deref() {
        Some("running") => StepStatus::Running,
        Some("pending") => StepStatus::Queued,
        _ => match jstr(v, "verdict").as_deref() {
            Some("ok") => StepStatus::Passed,
            Some("rejected") => StepStatus::Failed,
            Some("skipped") | Some("not_applicable") => StepStatus::Skipped,
            _ => StepStatus::Fault,
        },
    };
    let mut outputs: Vec<(String, String)> = Vec::new();
    if v.get("counts").and_then(|c| c.as_bool()) == Some(false) {
        outputs.push((
            "counts".into(),
            "no: advisory, recorded but not deciding".into(),
        ));
    }
    if let Some(o) = v.get("outputs").and_then(|o| o.as_object()) {
        for (k, val) in o {
            let text = match val {
                serde_json::Value::String(s) => s.clone(),
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(b) => b.to_string(),
                _ => continue,
            };
            outputs.push((k.clone(), text));
        }
    }
    let command = v.get("command").and_then(|c| match c {
        serde_json::Value::Array(a) => Some(
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        ),
        serde_json::Value::String(s) => Some(s.clone()),
        _ => None,
    });
    let log = v.get("log").filter(|l| l.is_object());
    Step {
        index,
        name,
        status,
        started_at: jstr(v, "started_at"),
        finished_at: jstr(v, "finished_at"),
        seconds: ji64(v, "wall_ms").map(|ms| ms as f64 / 1000.0),
        exit_code: ji64(v, "exit_code"),
        image_digest: jstr(v, "image"),
        command: command.filter(|c| !c.is_empty()),
        log_bytes: full_log_bytes(v, log),
        log_sha256: jstr(v, "log_sha256").or_else(|| log.and_then(|l| jstr(l, "sha256"))),
        log_truncated: log_incomplete(v)
            || v.get("log_truncated")
                .or_else(|| log.and_then(|l| l.get("truncated")))
                .and_then(|b| b.as_bool())
                .unwrap_or(false),
        outputs,
        cpu_seconds: ji64(v, "cpu_ms").map(|ms| ms as f64 / 1000.0),
        peak_memory_mb: ji64(v, "peak_memory_bytes").map(|b| b as f64 / 1_048_576.0),
        step_id: None,
        ordinal: ji64(v, "idx"),
        run,
        reason: jstr(v, "reason"),
        key,
        raw: v.clone(),
    }
}

/// Whether a step record is in the engine's shape.
fn is_engine_step(v: &serde_json::Value) -> bool {
    v.get("name").is_some() && v.get("kind").is_some() && v.get("verdict").is_some()
}

fn title_case(key: &str) -> String {
    let mut c = key.replace(['_', '-'], " ");
    if let Some(f) = c.get(0..1) {
        c = f.to_uppercase() + &c[1..];
    }
    c
}

/// The engine's run of a verification or of a run not sealed yet.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Run {
    pub id: Uuid,
    pub kind: String,
    pub state: String,
    pub result: Option<String>,
    pub verification_id: Option<Uuid>,
    pub candidate_id: Option<Uuid>,
    pub environment_id: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// A public run by its id.
pub async fn run(pool: &PgPool, id: Uuid) -> Result<Option<Run>, sqlx::Error> {
    sqlx::query_as(
        "select id, kind, state, result, verification_id, candidate_id, environment_id, started_at, finished_at
         from runs where id = $1 and visibility = 'public'",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// The steps of an engine run, in order.
pub async fn run_steps(pool: &PgPool, run: Uuid) -> Result<Vec<Step>, sqlx::Error> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select to_jsonb(s.*) from run_steps s where s.run_id = $1 order by s.idx",
    )
    .bind(run)
    .fetch_all(pool)
    .await?;
    Ok(rows
        .iter()
        .enumerate()
        .map(|(i, r)| engine_step(i + 1, Some(run), r))
        .collect())
}

/// The steps of a verification: from the engine's run when it has one, else the attestation.
pub async fn steps(
    pool: &PgPool,
    verification_id: Uuid,
    attestation: &serde_json::Value,
) -> Result<Vec<Step>, sqlx::Error> {
    // `verification_id` is a run's own id while the run is not sealed (verifications::unsealed_run).
    // A published item's public verification has the private run it carries (ADR 0045).
    let run: Option<Uuid> = sqlx::query_scalar(
        "select id from runs where verification_id = $1 or id = $1
            or id = (select v.run_id from publication_records p
                     join verifications v on v.id = p.verification_id where p.verification_id = $1)
         limit 1",
    )
    .bind(verification_id)
    .fetch_optional(pool)
    .await?;
    if let Some(run) = run {
        let steps = run_steps(pool, run).await?;
        if !steps.is_empty() {
            return Ok(steps);
        }
    }
    Ok(steps_from_attestation(attestation))
}

/// Steps recorded inside an attestation.
pub fn steps_from_attestation(att: &serde_json::Value) -> Vec<Step> {
    let list = att.get("steps").and_then(|s| s.as_array()).or_else(|| {
        att.get("run")
            .and_then(|r| r.get("stages"))
            .and_then(|s| s.as_array())
    });
    match list {
        Some(items) => items
            .iter()
            .enumerate()
            .map(|(i, v)| {
                if is_engine_step(v) {
                    engine_step(i + 1, None, v)
                } else {
                    step_from(i + 1, v)
                }
            })
            .collect(),
        None => vec![],
    }
}

/// The log of one step: a running step's output so far from `run_log_chunks`, a finished step's
/// log from the blob store, else what the attestation kept. A log the blob store cannot serve
/// reads as missing; the step still shows its digest.
pub async fn step_log(
    pool: &PgPool,
    blobs: Option<&dyn BlobStore>,
    step: &Step,
    attestation: &serde_json::Value,
) -> Result<Option<StepLog>, sqlx::Error> {
    if let (Some(run), Some(idx)) = (step.run, step.ordinal) {
        if step.status == StepStatus::Running || step.log_sha256.is_none() {
            // Older abandoned runs can still hold chunks written before the live write cap.
            // Compute the prefix in PostgreSQL so the reader receives only the capped bytes.
            let chunks: Vec<(Vec<u8>, bool)> = sqlx::query_as(
                "with ordered as (
                     select seq, data, octet_length(data) as bytes from run_log_chunks
                     where run_id = $1 and step_idx = $2 order by seq limit $3
                 ), prefix as (
                     select seq, data, bytes, row_number() over (order by seq) as chunk_idx,
                            sum(bytes) over (order by seq) - bytes as prior_bytes
                     from ordered
                 )
                 select case when chunk_idx < $3 and prior_bytes < $4
                         then substring(data from 1 for least(bytes, $4 - prior_bytes)::int)
                         else ''::bytea end,
                        chunk_idx = $3 or prior_bytes + bytes > $4
                 from prefix order by seq",
            )
            .bind(run)
            .bind(idx as i32)
            .bind(i64::from(crate::db::runs::LIVE_LOG_CHUNK_CAP) + 1)
            .bind(crate::blob::LOG_HEAD_CAP as i64)
            .fetch_all(pool)
            .await?;
            if !chunks.is_empty() {
                let mut bytes = Vec::new();
                let mut truncated = step.log_truncated;
                for (chunk, cut) in chunks {
                    bytes.extend(chunk);
                    truncated |= cut;
                }
                return Ok(Some(StepLog {
                    text: String::from_utf8_lossy(&bytes).into_owned(),
                    truncated,
                    full_bytes: None,
                }));
            }
        }
        if let (Some(sha), Some(store)) = (&step.log_sha256, blobs) {
            match store.get(sha).await {
                Ok(bytes) => {
                    return Ok(Some(StepLog {
                        text: String::from_utf8_lossy(&bytes).into_owned(),
                        truncated: step.log_truncated,
                        full_bytes: step.log_bytes,
                    }));
                }
                Err(e) => {
                    tracing::warn!(error = %e, sha, "a step log is missing from the blob store")
                }
            }
        }
    }
    // Logs kept inside the attestation, per step or as one tail.
    if let Some(text) = step.raw.get("log").and_then(|l| {
        l.as_str()
            .map(|s| s.to_string())
            .or_else(|| jstr(l, "text"))
    }) {
        return Ok(Some(StepLog {
            text,
            truncated: step.log_truncated,
            full_bytes: step.log_bytes,
        }));
    }
    if step.index == 1
        && let Some(tail) = jstr(attestation, "log_tail")
    {
        return Ok(Some(StepLog {
            text: tail,
            truncated: true,
            full_bytes: None,
        }));
    }
    Ok(None)
}

/// A witness run: the same verification repeated by a runner QED does not control, posted
/// through `POST /api/v1/witness-runs`. The server checked its signature on receipt and compared
/// it with QED's run step by step and hash by hash (`qed_core::witness::agreement`).
#[derive(Debug, Clone, Serialize)]
pub struct Witness {
    pub id: String,
    pub witness_name: String,
    pub key_fingerprint: Option<String>,
    pub signature_valid: Option<bool>,
    pub qed_operated: bool,
    pub result: Option<String>,
    pub submitted_at: Option<String>,
    pub runner: Option<String>,
    pub steps: Vec<Step>,
    pub hashes: Vec<(String, String)>,
    /// `agree`, `partial`, `disagree`, `different_subject` or `no_qed_run`.
    pub agreement: Option<String>,
    /// Per step: name, QED's verdict, the witness's verdict, whether they agree.
    pub step_agreement: Vec<(String, String, String, bool)>,
    /// Per hash: what, QED's, the witness's, whether they agree.
    pub hash_agreement: Vec<(String, String, String, bool)>,
    pub raw: serde_json::Value,
}

/// Witness runs compared with a verification, oldest first.
pub async fn witnesses(pool: &PgPool, verification_id: Uuid) -> Result<Vec<Witness>, sqlx::Error> {
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(
        "select to_jsonb(w.*) || jsonb_build_object('display_name', k.display_name,
                                                    'operated_by_qed', k.operated_by_qed)
         from witness_runs w join witnesses k on k.key_id = w.witness_key_id
         where w.verification_id = $1 order by w.received_at",
    )
    .bind(verification_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(witness_from).collect())
}

fn witness_from(r: serde_json::Value) -> Witness {
    let detail = r.get("agreement_detail").cloned().unwrap_or_default();
    let side = |x: Option<&serde_json::Value>| match x {
        Some(serde_json::Value::String(s)) => s.clone(),
        Some(serde_json::Value::Null) | None => "not reported".into(),
        Some(other) => other.to_string(),
    };
    let pairs = |key: &str, name: &str| -> Vec<(String, String, String, bool)> {
        detail
            .get(key)
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .map(|x| {
                        (
                            jstr(x, name).unwrap_or_default(),
                            side(x.get("qed")),
                            side(x.get("witness")),
                            x.get("agree").and_then(|b| b.as_bool()).unwrap_or(false),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let steps = r
        .get("submission")
        .and_then(|s| s.get("attestation"))
        .and_then(|a| a.get("steps"))
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, v)| engine_step(i + 1, None, v))
                .collect()
        })
        .unwrap_or_default();
    Witness {
        id: jstr(&r, "id").unwrap_or_default(),
        witness_name: jstr(&r, "display_name").unwrap_or_else(|| "unnamed witness".into()),
        key_fingerprint: jstr(&r, "witness_key_id"),
        signature_valid: Some(true),
        qed_operated: r
            .get("operated_by_qed")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        result: jstr(&r, "result"),
        submitted_at: jstr(&r, "received_at"),
        runner: None,
        steps,
        hashes: vec![],
        agreement: jstr(&r, "agreement"),
        step_agreement: pairs("steps", "name"),
        hash_agreement: pairs("hashes", "what"),
        raw: r,
    }
}

/// The hashes QED's own run produced, by name, for comparison with witnesses.
pub fn run_hashes(att: &serde_json::Value, steps: &[Step]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(h) = att.get("hashes").and_then(|h| h.as_object()) {
        for (k, v) in h {
            if let Some(s) = v.as_str() {
                out.push((k.clone(), s.to_string()));
            }
        }
    }
    for s in steps {
        for (k, v) in &s.outputs {
            if !out.iter().any(|(ok, _)| ok == k) {
                out.push((k.clone(), v.clone()));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v2_stages_become_steps() {
        let att = serde_json::json!({"run": {"stages": [
            {"stage": "lint", "ok": true},
            {"stage": "compile", "ok": false, "wall_s": 15.2, "max_rss_mb": 5405}
        ]}});
        let s = steps_from_attestation(&att);
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].status, StepStatus::Passed);
        assert_eq!(s[1].status, StepStatus::Failed);
        assert_eq!(s[1].seconds, Some(15.2));
        assert_eq!(s[1].name, "Compile");
    }

    #[test]
    fn engine_indices_are_stable_and_legacy_stages_use_their_position() {
        let att = serde_json::json!({"steps": [
            {"idx": 3, "name": "kernel:module", "kind": "kernel", "verdict": "ok"}
        ]});
        assert_eq!(steps_from_attestation(&att)[0].index, 4);
        let att = serde_json::json!({"steps": [
            {"idx": 2, "name": "export:solution", "kind": "export", "verdict": "ok"},
            {"idx": 3, "name": "kernel:module", "kind": "kernel", "verdict": "ok"}
        ]});
        let steps = steps_from_attestation(&att);
        assert_eq!(steps[0].index, 3);
        assert_eq!(steps[1].index, 4);

        let legacy = serde_json::json!({"run": {"stages": [
            {"stage": "compile", "ok": true, "idx": 3}
        ]}});
        assert_eq!(steps_from_attestation(&legacy)[0].index, 1);
    }

    #[test]
    fn named_steps_take_display_names() {
        let att = serde_json::json!({"steps": [{"key": "kernel:nanoda", "status": "passed", "exit_code": 0}]});
        let s = steps_from_attestation(&att);
        assert_eq!(s[0].name, "Kernel: nanoda");
        assert_eq!(s[0].exit_code, Some(0));
    }
}
