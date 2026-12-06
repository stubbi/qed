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
        staging_bucket: String,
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
    /// Repositories QED verifies at pinned commits (`QED_PROJECTS`, crate::declared).
    pub projects: Vec<crate::declared::Declared>,
    /// Seconds between re-verification samples (`QED_SWEEP_SAMPLE_SECS`, a day by default).
    pub sweep_sample_secs: u64,
    /// Candidates per sample (`QED_SWEEP_SAMPLE_SIZE`, 20 by default).
    pub sweep_sample_size: i64,
    pub blobs: Blobs,
    /// The log signing key, from `QED_LOG_SIGNING_KEY_FILE` (PKCS#8 PEM, as stubbi/cloud mounts
    /// it) or `QED_LOG_KEY` (base64 of the 32-byte seed). Without either the worker signs nothing.
    pub log_key: Option<LogKey>,
    /// `https://rekor.sigstore.dev`, `memory` (local runs), or unset (no anchoring).
    pub rekor: Option<String>,
    /// `local` or `kube`.
    pub executor: String,
    pub sandbox: String,
    pub work_root: PathBuf,
    /// Concurrent verify jobs per cost class; a class with 0 is parked.
    pub classes: BTreeMap<String, usize>,
    pub lease_secs: i64,
    /// Seconds for running jobs to finish after SIGTERM or SIGINT.
    pub shutdown_grace_secs: u64,
    pub head_interval_secs: u64,
    /// `/healthz`, for the kubelet (`QED_HTTP`).
    pub http_addr: Option<String>,
    /// `/metrics` and `/healthz` (`QED_METRICS`).
    pub metrics_addr: Option<String>,
    pub keep_exports_up_to: u64,
    pub pisa_url: Option<String>,
    pub namespace: String,
    pub verify_image: String,
    pub runtime_class: String,
}

#[derive(Debug, Clone)]
pub enum LogKey {
    PemFile(PathBuf),
    SeedBase64(String),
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
        Self::from_env_values(var)
    }

    fn from_env_values(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Config> {
        // The artifacts bucket; credentials come from AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY.
        let blobs = match var("QED_ARTIFACTS_BUCKET") {
            Some(bucket) => Blobs::S3 {
                staging_bucket: var("QED_STAGING_BUCKET").unwrap_or_else(|| bucket.clone()),
                bucket,
                region: var("QED_ARTIFACTS_REGION").unwrap_or_else(|| "nbg1".into()),
                endpoint: var("QED_ARTIFACTS_ENDPOINT"),
                prefix: var("QED_ARTIFACTS_PREFIX").unwrap_or_default(),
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
            projects: crate::declared::parse(&var("QED_PROJECTS").unwrap_or_default())?,
            sweep_sample_secs: var("QED_SWEEP_SAMPLE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(86_400),
            sweep_sample_size: var("QED_SWEEP_SAMPLE_SIZE")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(20),
            blobs,
            log_key: var("QED_LOG_SIGNING_KEY_FILE")
                .map(|p| LogKey::PemFile(PathBuf::from(p)))
                .or_else(|| var("QED_LOG_KEY").map(LogKey::SeedBase64)),
            rekor: var("QED_REKOR_URL"),
            // Inside a cluster the steps run as pods; a local sandbox there would run submitted
            // code in the worker's own pod.
            executor: var("QED_EXECUTOR").unwrap_or_else(|| {
                if var("KUBERNETES_SERVICE_HOST").is_some() {
                    "kube".into()
                } else {
                    "local".into()
                }
            }),
            sandbox: var("QED_SANDBOX").unwrap_or_else(|| "bwrap".into()),
            work_root: PathBuf::from(var("QED_WORK_ROOT").unwrap_or_else(|| "/var/tmp".into())),
            classes: parse_classes(
                &var("QED_CLASSES").unwrap_or_else(|| "S=2,M=1,L=1,XL=0".into()),
            )?,
            lease_secs: var("QED_LEASE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(120),
            shutdown_grace_secs: var("QED_SHUTDOWN_GRACE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(25),
            head_interval_secs: var("QED_HEAD_INTERVAL_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(3600),
            http_addr: var("QED_HTTP"),
            metrics_addr: var("QED_METRICS"),
            keep_exports_up_to: var("QED_KEEP_EXPORTS_UP_TO")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(256 << 20),
            pisa_url: var("QED_PISA_URL"),
            namespace: var("QED_VERIFY_NAMESPACE").unwrap_or_else(|| "qed-verify".into()),
            verify_image: var("QED_VERIFY_IMAGE").unwrap_or_default(),
            runtime_class: var("QED_VERIFY_RUNTIME_CLASS").unwrap_or_else(|| "gvisor-qed".into()),
        })
    }
}

/// The environments the worker can verify in, by id, each with its reference table.
pub struct Environments {
    pub by_id: BTreeMap<String, (Environment, Reference, String)>,
}

impl Environments {
    pub fn load(dir: &Path, mounted: bool) -> anyhow::Result<Environments> {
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
                let env = if mounted {
                    Environment::load_mounted(&f)?
                } else {
                    Environment::load(&f)?
                };
                let (r, sha) = Reference::load(&env.reference)?;
                by_id.insert(env.id.clone(), (env, r, sha));
            }
        }
        Ok(Environments { by_id })
    }

    /// Record the runtime's immutable image pin in each environment before the worker writes
    /// environment rows or attestations. Kubernetes also uses this pin for its Jobs.
    pub(crate) fn bind_verify_image(&mut self, image: &str) -> anyhow::Result<()> {
        anyhow::ensure!(
            !self.by_id.is_empty(),
            "QED_ENVIRONMENTS contains no verification environments; mount the verifier image's /opt"
        );
        anyhow::ensure!(
            image.split_once("@sha256:").is_some_and(|(name, digest)| {
                !name.is_empty()
                    && !name.contains('@')
                    && !name.chars().any(char::is_whitespace)
                    && digest.len() == 64
                    && digest
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
            }),
            "QED_VERIFY_IMAGE must name the verify image by SHA-256 digest"
        );
        for (env, _, _) in self.by_id.values_mut() {
            if let Some(declared) = env.images.get("verify") {
                anyhow::ensure!(
                    declared == image,
                    "environment {} names a different verifier image than QED_VERIFY_IMAGE",
                    env.id
                );
            }
            env.images.insert("verify".into(), image.into());
        }
        Ok(())
    }

    /// The environment for a candidate: the one its payload names, else one of the toolchain its
    /// provenance or its repository's `lean-toolchain` names (one without packages first), else the
    /// default.
    pub fn choose(
        &self,
        payload: &serde_json::Value,
        toolchain: Option<&str>,
        default: Option<&str>,
    ) -> Option<&(Environment, Reference, String)> {
        if let Some(id) = payload["environment"].as_str() {
            return self.by_id.get(id);
        }
        if let Some(t) = toolchain {
            let of = |e: &Environment| e.toolchain == t.trim();
            return self
                .by_id
                .values()
                .find(|(e, _, _)| of(e) && e.packages.is_empty())
                .or_else(|| self.by_id.values().find(|(e, _, _)| of(e)));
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

    #[test]
    fn s3_staging_can_use_a_separate_bucket() -> anyhow::Result<()> {
        for override_bucket in [None, Some("qed-so-staging")] {
            let config = Config::from_env_values(|variable| {
                match variable {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_ARTIFACTS_BUCKET" => Some("qed-so-artifacts"),
                    "QED_ARTIFACTS_REGION" => Some("nbg1"),
                    "QED_ARTIFACTS_ENDPOINT" => Some("https://nbg1.your-objectstorage.com"),
                    "QED_STAGING_BUCKET" => override_bucket,
                    _ => None,
                }
                .map(str::to_owned)
            })?;
            let Blobs::S3 {
                bucket,
                staging_bucket,
                region,
                endpoint,
                ..
            } = config.blobs
            else {
                panic!("expected S3 storage");
            };
            assert_eq!(bucket, "qed-so-artifacts");
            assert_eq!(staging_bucket, override_bucket.unwrap_or(&bucket));
            assert_eq!(region, "nbg1");
            assert_eq!(
                endpoint.as_deref(),
                Some("https://nbg1.your-objectstorage.com")
            );
        }
        Ok(())
    }

    #[test]
    fn kube_environments_record_the_exact_verifier_pin() {
        let mut environments = Environments {
            by_id: BTreeMap::new(),
        };
        let image = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64));
        assert!(environments.bind_verify_image(&image).is_err());

        let env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.36.0-core.json"
        ))
        .unwrap();
        let id = env.id.clone();
        let reference = Reference {
            toolchain: env.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: BTreeMap::new(),
        };
        environments
            .by_id
            .insert(id.clone(), (env, reference, String::new()));
        assert!(environments.bind_verify_image("qed-verify:latest").is_err());
        environments.bind_verify_image(&image).unwrap();
        assert_eq!(environments.by_id[&id].0.images["verify"], image);
        let other = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "b".repeat(64));
        assert!(environments.bind_verify_image(&other).is_err());
    }
}
