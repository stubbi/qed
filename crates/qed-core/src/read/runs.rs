//! The steps of a verification run, their logs, and witness runs by other runners.
//!
//! The engine is adding tables for steps, logs and witness runs. Until a table exists, steps come
//! from the attestation (`steps`, or `run.stages` in `qed.attestation/v2`), logs from the
//! attestation's `log_tail`, and witness runs are empty. Rows are read as `jsonb`, so the names of
//! optional columns can settle without breaking the site.

use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

use super::{jf64, ji64, jstr, table_exists};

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
    pub raw: serde_json::Value,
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
        log_bytes: ji64(v, "log_bytes").or_else(|| log.and_then(|l| ji64(l, "bytes"))),
        log_sha256: jstr(v, "log_sha256").or_else(|| log.and_then(|l| jstr(l, "sha256"))),
        log_truncated: v
            .get("log_truncated")
            .or_else(|| log.and_then(|l| l.get("truncated")))
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        outputs,
        cpu_seconds: jf64(v, "cpu_seconds").or_else(|| jf64(v, "cpu_s")),
        peak_memory_mb: jf64(v, "peak_memory_mb").or_else(|| jf64(v, "max_rss_mb")),
        step_id: jstr(v, "id"),
        ordinal: ordinal_of(v),
        key,
        raw: v.clone(),
    }
}

fn title_case(key: &str) -> String {
    let mut c = key.replace(['_', '-'], " ");
    if let Some(f) = c.get(0..1) {
        c = f.to_uppercase() + &c[1..];
    }
    c
}

/// The steps of a run, from the steps table if the engine has added it, else the attestation.
pub async fn steps(
    pool: &PgPool,
    verification_id: Uuid,
    attestation: &serde_json::Value,
) -> Result<Vec<Step>, sqlx::Error> {
    if table_exists(pool, "verification_steps").await? {
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(
            "select to_jsonb(s.*) from verification_steps s where s.verification_id = $1",
        )
        .bind(verification_id)
        .fetch_all(pool)
        .await?;
        if !rows.is_empty() {
            let mut rows = rows;
            rows.sort_by_key(|r| ordinal_of(r).unwrap_or(i64::MAX));
            return Ok(rows
                .iter()
                .enumerate()
                .map(|(i, r)| step_from(i + 1, r))
                .collect());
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
            .map(|(i, v)| step_from(i + 1, v))
            .collect(),
        None => vec![],
    }
}

/// The log of one step (1-based), from the logs table if it exists, else from the attestation.
pub async fn step_log(
    pool: &PgPool,
    verification_id: Uuid,
    step: &Step,
    attestation: &serde_json::Value,
) -> Result<Option<StepLog>, sqlx::Error> {
    for table in ["verification_step_logs", "verification_logs", "step_logs"] {
        if !table_exists(pool, table).await? {
            continue;
        }
        let rows: Vec<serde_json::Value> = sqlx::query_scalar(&format!(
            "select to_jsonb(l.*) from {table} l where l.verification_id = $1"
        ))
        .bind(verification_id)
        .fetch_all(pool)
        .await?;
        let found = rows.into_iter().find(|r| {
            let by_id = step.step_id.is_some() && jstr(r, "step_id") == step.step_id;
            let by_ordinal = step.ordinal.is_some() && ordinal_of(r) == step.ordinal;
            let by_key =
                jstr(r, "step").or_else(|| jstr(r, "key")).as_deref() == Some(step.key.as_str());
            by_id || by_ordinal || by_key
        });
        if let Some(r) = found {
            let text = jstr(&r, "text")
                .or_else(|| jstr(&r, "content"))
                .or_else(|| jstr(&r, "log"))
                .unwrap_or_default();
            return Ok(Some(StepLog {
                text,
                truncated: r
                    .get("truncated")
                    .and_then(|b| b.as_bool())
                    .unwrap_or(false),
                full_bytes: ji64(&r, "full_bytes").or_else(|| ji64(&r, "bytes")),
            }));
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
/// through `POST /api/v1/witness-runs`.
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
    pub raw: serde_json::Value,
}

/// Witness runs of a verification, empty until the engine adds the table.
pub async fn witnesses(pool: &PgPool, verification_id: Uuid) -> Result<Vec<Witness>, sqlx::Error> {
    let table = if table_exists(pool, "witness_runs").await? {
        "witness_runs"
    } else if table_exists(pool, "witnesses").await? {
        "witnesses"
    } else {
        return Ok(vec![]);
    };
    let rows: Vec<serde_json::Value> = sqlx::query_scalar(&format!(
        "select to_jsonb(w.*) from {table} w where w.verification_id = $1"
    ))
    .bind(verification_id)
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().map(witness_from).collect())
}

fn witness_from(r: serde_json::Value) -> Witness {
    let body = r
        .get("result")
        .filter(|v| v.is_object())
        .or_else(|| r.get("payload").filter(|v| v.is_object()))
        .or_else(|| r.get("report").filter(|v| v.is_object()))
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    let steps = body
        .get("steps")
        .and_then(|s| s.as_array())
        .map(|a| {
            a.iter()
                .enumerate()
                .map(|(i, v)| step_from(i + 1, v))
                .collect()
        })
        .unwrap_or_default();
    let mut hashes = Vec::new();
    if let Some(h) = body.get("hashes").and_then(|h| h.as_object()) {
        for (k, v) in h {
            if let Some(s) = v.as_str() {
                hashes.push((k.clone(), s.to_string()));
            }
        }
    }
    Witness {
        id: jstr(&r, "id").unwrap_or_default(),
        witness_name: jstr(&r, "witness_name")
            .or_else(|| jstr(&r, "witness"))
            .or_else(|| jstr(&r, "name"))
            .unwrap_or_else(|| "unnamed witness".into()),
        key_fingerprint: jstr(&r, "key_fingerprint").or_else(|| jstr(&r, "public_key_fingerprint")),
        signature_valid: r.get("signature_valid").and_then(|b| b.as_bool()),
        qed_operated: r
            .get("qed_operated")
            .and_then(|b| b.as_bool())
            .unwrap_or(false),
        result: jstr(&r, "verdict")
            .or_else(|| jstr(&body, "result"))
            .or_else(|| {
                r.get("result")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            }),
        submitted_at: jstr(&r, "created_at").or_else(|| jstr(&r, "submitted_at")),
        runner: jstr(&r, "runner").or_else(|| jstr(&body, "runner")),
        steps,
        hashes,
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
    fn named_steps_take_display_names() {
        let att = serde_json::json!({"steps": [{"key": "kernel:nanoda", "status": "passed", "exit_code": 0}]});
        let s = steps_from_attestation(&att);
        assert_eq!(s[0].name, "Kernel: nanoda");
        assert_eq!(s[0].exit_code, Some(0));
    }
}
