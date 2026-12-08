//! The worker's side of the module registry (ADR 0023): the lookup a run makes as its
//! requester, through the same function the API answers with, and the records of what a run built.

use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::db::modules::{self, Lookup, NewModule};
use qed_core::module::{self, MODULE_KEY, REUSE_REFUSED, REUSED_FROM};
use qed_verify::reuse::{ModuleRegistry, ReusableModule, Stored};
use sqlx::PgPool;
use uuid::Uuid;

/// How long one lookup may take before the run builds the module instead.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// The registry in the database, as one requester sees it.
pub struct DbModules {
    pool: PgPool,
    viewer: Option<Uuid>,
    /// Keys whose lookup failed, so that their builds count as `error` and not as `built`.
    failed: Mutex<HashSet<String>>,
    timeout: Duration,
}

impl DbModules {
    /// The registry as the requester of `candidate` sees it: the owner of a private candidate, or
    /// the public for any other. A public run never uses a private record, so its attestation never
    /// names one.
    pub async fn for_candidate(pool: &PgPool, candidate: Uuid) -> anyhow::Result<DbModules> {
        let (visibility, owner): (String, Option<Uuid>) =
            sqlx::query_as("select visibility, owner_id from candidates where id = $1")
                .bind(candidate)
                .fetch_one(pool)
                .await?;
        Ok(DbModules {
            pool: pool.clone(),
            viewer: if visibility == "private" { owner } else { None },
            failed: Mutex::default(),
            timeout: LOOKUP_TIMEOUT,
        })
    }

    /// The same registry, whose lookups give up after `timeout`.
    pub fn with_lookup_timeout(self, timeout: Duration) -> DbModules {
        DbModules { timeout, ..self }
    }

    /// The identity it looks up as, for a private run.
    pub fn viewer(&self) -> Option<Uuid> {
        self.viewer
    }

    async fn lookup(&self, key: &str) -> anyhow::Result<Option<ReusableModule>> {
        let Some(m) = modules::find(&self.pool, &Lookup::Key(key), self.viewer).await? else {
            return Ok(None);
        };
        let Some(attestation) = modules::attestation(&self.pool, m.verification_id).await? else {
            return Ok(None);
        };
        Ok(Some(ReusableModule {
            compiled_sha256: m.compiled_sha256,
            compiled_bytes: u64::try_from(m.compiled_bytes)?,
            verification_id: m.verification_id.to_string(),
            attestation: serde_json::from_value::<Attestation>(attestation)?,
        }))
    }
}

#[async_trait]
impl ModuleRegistry for DbModules {
    async fn find(&self, key: &str) -> Option<ReusableModule> {
        let error = match tokio::time::timeout(self.timeout, self.lookup(key)).await {
            Ok(Ok(found)) => return found,
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!("no answer within {} s", self.timeout.as_secs_f64()),
        };
        tracing::warn!(key, %error, "the module registry could not be read; building the module");
        self.failed
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(key.to_string());
        None
    }
}

/// Count what became of each challenge module a run looked up through `registry`, once each:
/// `reused`, `refused`, `error` (the lookup failed and the module was built) or `built`; or
/// `rebuilt` for every module of a run that re-checks a verdict and looks nothing up.
pub fn count_outcomes(a: &Attestation, registry: Option<&DbModules>, rechecks: bool) {
    let failed = registry
        .map(|r| r.failed.lock().unwrap_or_else(|e| e.into_inner()).clone())
        .unwrap_or_default();
    for s in a.steps.iter().filter(|s| {
        s.name.starts_with(module::BUILD_STEP_PREFIX) && s.outputs.contains_key(MODULE_KEY)
    }) {
        let key = s
            .outputs
            .get(MODULE_KEY)
            .and_then(|k| k.as_str())
            .unwrap_or("");
        crate::metrics::module_lookup(if rechecks {
            "rebuilt"
        } else {
            outcome(s, failed.contains(key))
        });
    }
}

/// What became of one challenge module's lookup, from its build step.
fn outcome(s: &qed_core::run::StepRecord, lookup_failed: bool) -> &'static str {
    if s.outputs.contains_key(REUSED_FROM) {
        "reused"
    } else if s.outputs.contains_key(REUSE_REFUSED) {
        "refused"
    } else if lookup_failed {
        "error"
    } else {
        "built"
    }
}

/// The records of what a run built and stored.
pub fn new_modules(stored: &[Stored]) -> Vec<NewModule> {
    stored
        .iter()
        .map(|s| NewModule {
            inputs: s.module.inputs.clone(),
            compiled_sha256: s.module.compiled_sha256.clone(),
            compiled_bytes: s.bytes,
            step: s.module.step.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_step(outputs: serde_json::Value) -> qed_core::run::StepRecord {
        serde_json::from_value(serde_json::json!({
            "idx": 1, "name": "build:challenge:M", "kind": "build", "command": [], "image": "i",
            "sandbox": "none", "started_at": "", "finished_at": "", "wall_ms": 0, "cpu_ms": 0,
            "peak_memory_bytes": 0, "exit_code": 0, "signal": null, "verdict": "ok",
            "reason": "", "log": null, "outputs": outputs
        }))
        .unwrap()
    }

    /// Each module counts once: a build after a failed lookup is an `error`, never also `built`.
    #[test]
    fn each_lookup_counts_once() {
        let key = json_key();
        let built = build_step(serde_json::json!({MODULE_KEY: key}));
        assert_eq!(outcome(&built, false), "built");
        assert_eq!(outcome(&built, true), "error");
        let reused = build_step(serde_json::json!({MODULE_KEY: key, REUSED_FROM: key}));
        assert_eq!(outcome(&reused, false), "reused");
        let refused = build_step(serde_json::json!({MODULE_KEY: key, REUSE_REFUSED: "why"}));
        assert_eq!(outcome(&refused, true), "refused");
    }

    fn json_key() -> String {
        "a".repeat(64)
    }
}
