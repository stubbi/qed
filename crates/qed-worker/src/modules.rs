//! The worker's side of the verified-module registry (ADR 0023): the lookup a run makes as its
//! requester, through the same function the API answers with, and the records of what a run built.

use std::time::Duration;

use async_trait::async_trait;
use qed_core::attestation::Attestation;
use qed_core::db::modules::{self, Lookup, NewModule};
use qed_core::module::{self, MODULE_KEY, REUSE_REFUSED, REUSED_FROM};
use qed_verify::reuse::{ModuleRegistry, ReusableModule, Stored};
use sqlx::PgPool;
use uuid::Uuid;

/// How long one lookup may take before the run builds the module instead.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// The registry in the database, as one requester sees it.
pub struct DbModules {
    pool: PgPool,
    viewer: Option<Uuid>,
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
        })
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
        match tokio::time::timeout(LOOKUP_TIMEOUT, self.lookup(key)).await {
            Ok(Ok(found)) => found,
            Ok(Err(error)) => {
                tracing::warn!(key, %error, "the module registry could not be read; building the module");
                crate::metrics::module_lookup("error");
                None
            }
            Err(_) => {
                tracing::warn!(
                    key,
                    "the module registry did not answer in time; building the module"
                );
                crate::metrics::module_lookup("error");
                None
            }
        }
    }
}

/// Count what became of each challenge module a run looked up.
pub fn count_outcomes(a: &Attestation) {
    for s in a.steps.iter().filter(|s| {
        s.name.starts_with(module::BUILD_STEP_PREFIX) && s.outputs.contains_key(MODULE_KEY)
    }) {
        let outcome = if s.outputs.contains_key(REUSED_FROM) {
            "reused"
        } else if s.outputs.contains_key(REUSE_REFUSED) {
            "refused"
        } else {
            "built"
        };
        crate::metrics::module_lookup(outcome);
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
