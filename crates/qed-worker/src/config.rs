//! The worker's configuration, read once at start-up from the environment.
//! `docs/operations.md` lists every variable.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use qed_verify::env::{Environment, Reference};

#[derive(Debug, Clone)]
pub enum Blobs {
    Local(PathBuf),
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        prefix: String,
    },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub database_url: String,
    pub worker_id: String,
    pub environments_dir: PathBuf,
    pub default_environment: Option<String>,
    pub blobs: Blobs,
    /// Base64 of the log key's 32-byte seed (`QED_LOG_KEY`). Without it the worker signs nothing.
    pub log_key: Option<String>,
    /// `https://rekor.sigstore.dev`, `memory` (local runs), or unset (no anchoring).
    pub rekor: Option<String>,
    /// `local` or `kube`.
    pub executor: String,
    pub sandbox: String,
    pub work_root: PathBuf,
    /// Concurrent verify jobs per cost class; a class with 0 is parked.
    pub classes: BTreeMap<String, usize>,
    pub lease_secs: i64,
    pub head_interval_secs: u64,
    pub metrics_addr: Option<String>,
    pub keep_exports_up_to: u64,
    pub pisa_url: Option<String>,
    pub namespace: String,
    pub verify_image: String,
    pub runtime_class: String,
}

fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `S=2,M=1,L=1,XL=0`.
pub fn parse_classes(s: &str) -> anyhow::Result<BTreeMap<String, usize>> {
    let mut m = BTreeMap::new();
    for part in s.split(',').filter(|p| !p.trim().is_empty()) {
        let (k, v) = part
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("QED_CLASSES: {part:?} is not CLASS=N"))?;
        let k = k.trim().to_string();
        anyhow::ensure!(
            ["S", "M", "L", "XL"].contains(&k.as_str()),
            "QED_CLASSES: unknown class {k}"
        );
        m.insert(k, v.trim().parse()?);
    }
    Ok(m)
}

impl Config {
    pub fn from_env() -> anyhow::Result<Config> {
        let blobs = match var("QED_BLOB_BUCKET") {
            Some(bucket) => Blobs::S3 {
                bucket,
                region: var("QED_BLOB_REGION").unwrap_or_else(|| "fsn1".into()),
                endpoint: var("QED_BLOB_ENDPOINT"),
                prefix: var("QED_BLOB_PREFIX").unwrap_or_default(),
            },
            None => Blobs::Local(PathBuf::from(
                var("QED_BLOB_DIR").unwrap_or_else(|| "/var/lib/qed/blobs".into()),
            )),
        };
        Ok(Config {
            database_url: var("DATABASE_URL")
                .ok_or_else(|| anyhow::anyhow!("DATABASE_URL is not set"))?,
            worker_id: var("QED_WORKER_ID")
                .unwrap_or_else(|| format!("worker-{}", uuid::Uuid::new_v4().simple())),
            environments_dir: PathBuf::from(
                var("QED_ENVIRONMENTS").unwrap_or_else(|| "/opt/qed/environments".into()),
            ),
            default_environment: var("QED_DEFAULT_ENVIRONMENT"),
            blobs,
            log_key: var("QED_LOG_KEY"),
            rekor: var("QED_REKOR_URL"),
            executor: var("QED_EXECUTOR").unwrap_or_else(|| "local".into()),
            sandbox: var("QED_SANDBOX").unwrap_or_else(|| "bwrap".into()),
            work_root: PathBuf::from(var("QED_WORK_ROOT").unwrap_or_else(|| "/var/tmp".into())),
            classes: parse_classes(
                &var("QED_CLASSES").unwrap_or_else(|| "S=2,M=1,L=1,XL=0".into()),
            )?,
            lease_secs: var("QED_LEASE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(120),
            head_interval_secs: var("QED_HEAD_INTERVAL_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(3600),
            metrics_addr: var("QED_METRICS_ADDR"),
            keep_exports_up_to: var("QED_KEEP_EXPORTS_UP_TO")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(256 << 20),
            pisa_url: var("PISA_URL"),
            namespace: var("QED_NAMESPACE").unwrap_or_else(|| "qed-verify".into()),
            verify_image: var("QED_VERIFY_IMAGE").unwrap_or_default(),
            runtime_class: var("QED_RUNTIME_CLASS").unwrap_or_else(|| "gvisor-lean".into()),
        })
    }
}

/// The environments the worker can verify in, by id, each with its reference table.
pub struct Environments {
    pub by_id: BTreeMap<String, (Environment, Reference, String)>,
}

impl Environments {
    pub fn load(dir: &Path) -> anyhow::Result<Environments> {
        let mut by_id = BTreeMap::new();
        if dir.is_dir() {
            let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("env-") && n.ends_with(".json"))
                })
                .collect();
            files.sort();
            for f in files {
                let env = Environment::load(&f)?;
                let (r, sha) = Reference::load(&env.reference)?;
                by_id.insert(env.id.clone(), (env, r, sha));
            }
        }
        Ok(Environments { by_id })
    }

    /// The environment for a candidate: the one its payload names, else one of the toolchain its
    /// provenance names, else the default.
    pub fn choose(
        &self,
        payload: &serde_json::Value,
        provenance_toolchain: Option<&str>,
        default: Option<&str>,
    ) -> Option<&(Environment, Reference, String)> {
        if let Some(id) = payload["environment"].as_str() {
            return self.by_id.get(id);
        }
        if let Some(t) = provenance_toolchain
            && let Some(e) = self
                .by_id
                .values()
                .find(|(e, _, _)| e.toolchain == t && e.packages.is_empty())
        {
            return Some(e);
        }
        default.and_then(|d| self.by_id.get(d))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        let m = parse_classes("S=2, M=1,XL=0").unwrap();
        assert_eq!(m.get("S"), Some(&2));
        assert_eq!(m.get("XL"), Some(&0));
        assert!(parse_classes("Q=1").is_err());
        assert!(parse_classes("S").is_err());
    }
}
