//! The worker's configuration, read once at start-up from the environment.
//! `docs/operations.md` lists every variable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use qed_core::db::dependency_base_capture::{BaseCaptureConfig, DependencyTrialAllowlist};
use qed_verify::env::{Environment, Reference};
use qed_verify::spec::Spec;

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
    pub registry_policy: Option<qed_core::package::RegistryPolicy>,
    /// Qualified library images, named by environment ID and immutable OCI digest.
    pub environment_images: BTreeMap<String, String>,
    /// Operator-only rollout policy. Capable module kernels are independent of this opt-in.
    pub shared_module_replay: SharedModuleReplay,
    /// Pair groups (ADR 0046); off by default.
    pub pair_groups: crate::pair_group::Settings,
    /// The library image whose own modules the worker replays, root by root (ADR 0048). Off by
    /// default; stubbi/cloud turns it on for one admitted image.
    pub library_replay: LibraryReplaySetting,
    /// Operator-only experiment at 5Gi in the scope of the shared replay selector.
    pub replay_memory_canary: bool,
    /// Operator-only gzip1 trial in the scope of the shared replay selector.
    pub stage_codec_canary: bool,
    /// Exact verifier image qualified for local advisory comparator derivation.
    pub comparator_derive_canary: Option<String>,
    /// Operator-selected first-placement observation and soft hint, in the replay selector's scope.
    pub warm_placement_canary: bool,
    /// Independent exact first-placement spread experiment.
    pub first_placement_spread: SpreadAllowlist,
    /// Operator-only batching of prepared advisory export-reader inputs.
    pub pair_readers_prestage_canary: bool,
    /// Operator-only bounded terminal observation in the replay selector's scope.
    pub fast_terminal_poll_canary: bool,
    /// Optional predictions in the initial pair archive.
    pub early_reader_seed_canary: bool,
    /// Exact private base capture. Unset means the ordinary path.
    pub dependency_base_capture: Option<BaseCaptureConfig>,
    /// Exact private dependency trial pins, default off.
    pub dependency_trial: Option<DependencyTrialAllowlist>,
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
    /// Reserved class counts plus an opt-in small verify borrower of idle slots.
    /// The exact same reservations must be configured on every claiming worker.
    pub elastic_classes: Option<qed_core::db::jobs::ElasticClasses>,
    /// The interactive lane and the step memory of small source runs (ADR 0055, `crate::lane`).
    pub interactive: crate::lane::Settings,
    /// Slots, the ready sandboxes of ADR 0055 (`crate::slots`); off by default.
    pub slots: crate::slots::Settings,
    /// The most verify runs at once across workers, batch and interactive together, whatever room
    /// the quotas leave (`QED_MAX_RUNS`, `crate::room::lease_of`). Slots are not runs and do not
    /// count against it. `None`, the default, leaves the runs to the quotas as before.
    pub max_runs: Option<u32>,
    pub lease_secs: i64,
    /// Seconds for running jobs to finish after SIGTERM or SIGINT. The worker then puts back the
    /// jobs it still holds.
    pub shutdown_grace_secs: u64,
    /// How long after its worker stopped a run may be taken up by the next worker, which adopts the
    /// step Jobs it left in the cluster (`QED_ADOPT_SECS`, 1,800 by default; ADR 0053). 0 abandons
    /// the runs of a stopped worker, as before. Only the Kubernetes executor adopts.
    pub adopt_secs: i64,
    /// A job's budget for waiting for room in the cluster; it ends if the next backoff would
    /// exhaust it (`QED_ROOM_WAIT_SECS`, six hours by default).
    pub room_wait_secs: i64,
    pub head_interval_secs: u64,
    /// Explicit 300-second signing cadence, at most one anchor attempt per pass.
    pub fast_signing_cadence: bool,
    /// `/healthz`, for the kubelet (`QED_HTTP`).
    pub http_addr: Option<String>,
    /// `/metrics` and `/healthz` (`QED_METRICS`).
    pub metrics_addr: Option<String>,
    pub keep_exports_up_to: u64,
    /// Whether a pair's exports are parsed in a child process of this binary (`QED_ANALYSIS`:
    /// `child`, the default, or `in-process`).
    pub analysis_in_child: bool,
    /// The address space of each analysis child (`QED_ANALYSIS_MEMORY_MIB`).
    pub analysis_memory_bytes: u64,
    /// Analysis children at once (`QED_ANALYSES_AT_ONCE`).
    pub analyses_at_once: usize,
    /// Seconds a run may spend storing and recording its compiled modules once its verdict is
    /// recorded (ADR 0023).
    pub module_cache_secs: u64,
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

/// Shared import replay is off until its bounded-memory and production qualification passes.
/// The two scoped forms also scope every fast path setting that depends on this one (ADR 0047).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SharedModuleReplay {
    #[default]
    Off,
    /// Exact deterministic pairs in one pinned library environment, not an API flag: one pair,
    /// or a qualification cohort of at most [`SharedModuleReplay::MAX_CANARY_PAIRS`] that bounds
    /// the fast path to exactly those pairs for as long as its results are read (ADR 0047).
    Canary {
        environment: String,
        library_image: String,
        pair_inputs_sha256: BTreeSet<String>,
    },
    /// Every pair run in one pinned library environment image, and nothing else (ADR 0047).
    Environment {
        environment: String,
        library_image: String,
    },
    /// Operator enablement after qualification. The kernel must still declare capability.
    All,
}

impl SharedModuleReplay {
    /// The most pairs one `canary:` value names: a cohort, never a backlog.
    pub const MAX_CANARY_PAIRS: usize = 128;

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        match value {
            "" | "off" => return Ok(Self::Off),
            "all" => return Ok(Self::All),
            _ => {}
        }
        let invalid = || {
            anyhow::anyhow!(
                "QED_SHARED_MODULE_REPLAY must be off, all, canary:<environment-id>:<library-image-sha256>:<pair-input-sha256>[,<pair-input-sha256>...] or env:<environment-id>:<library-image-sha256>"
            )
        };
        if let Some(value) = value.strip_prefix("env:") {
            let (environment, library_digest) = value.split_once(':').ok_or_else(invalid)?;
            return Ok(Self::Environment {
                environment: environment.into(),
                library_image: Self::library_image(environment, library_digest)?,
            });
        }
        let value = value.strip_prefix("canary:").ok_or_else(invalid)?;
        let (environment, value) = value.split_once(':').ok_or_else(invalid)?;
        let (library_digest, pairs) = value.split_once(':').ok_or_else(invalid)?;
        let mut pair_inputs_sha256 = BTreeSet::new();
        // Spaces around a comma let a long cohort list fold over lines in YAML.
        for pair in pairs
            .split(',')
            .map(|p| p.trim_matches(|c: char| c.is_ascii_whitespace()))
        {
            anyhow::ensure!(
                qed_core::module::is_sha256(pair),
                "QED_SHARED_MODULE_REPLAY: each pair fingerprint must be lowercase SHA-256"
            );
            anyhow::ensure!(
                pair_inputs_sha256.insert(pair.to_owned()),
                "QED_SHARED_MODULE_REPLAY: pair fingerprint {pair} is listed twice"
            );
        }
        anyhow::ensure!(
            pair_inputs_sha256.len() <= Self::MAX_CANARY_PAIRS,
            "QED_SHARED_MODULE_REPLAY: canary: names at most {} pairs",
            Self::MAX_CANARY_PAIRS
        );
        Ok(Self::Canary {
            environment: environment.into(),
            library_image: Self::library_image(environment, library_digest)?,
            pair_inputs_sha256,
        })
    }

    /// Reuse the admission config's exact environment ID and image-digest validation.
    fn library_image(environment: &str, digest: &str) -> anyhow::Result<String> {
        let library_image = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        let images = parse_environment_images(&format!("{environment}={library_image}"))
            .map_err(|e| anyhow::anyhow!("QED_SHARED_MODULE_REPLAY: {e}"))?;
        anyhow::ensure!(
            images.len() == 1 && images.get(environment) == Some(&library_image),
            "QED_SHARED_MODULE_REPLAY: specify exactly one environment and image digest"
        );
        Ok(library_image)
    }

    /// One exact pair or every pair of one library image. The settings that depend on this
    /// one accept only these two forms, never `off` or `all`.
    pub fn is_scoped(&self) -> bool {
        self.library().is_some()
    }

    /// The environment ID and admitted library image a scoped selector names.
    pub fn library(&self) -> Option<(&str, &str)> {
        match self {
            Self::Canary {
                environment,
                library_image,
                ..
            }
            | Self::Environment {
                environment,
                library_image,
            } => Some((environment, library_image)),
            Self::Off | Self::All => None,
        }
    }

    pub fn allows(&self, env: &Environment, spec: &Spec) -> bool {
        match self {
            Self::Off => false,
            Self::All => true,
            Self::Canary {
                environment,
                library_image,
                pair_inputs_sha256,
            } => {
                env.id == *environment
                    && env.images.get("environment") == Some(library_image)
                    && matches!(spec, Spec::Pair(pair)
                        if pair.replay_input_sha256().is_ok_and(|sha| pair_inputs_sha256.contains(&sha)))
            }
            Self::Environment {
                environment,
                library_image,
            } => {
                env.id == *environment
                    && env.images.get("environment") == Some(library_image)
                    && matches!(spec, Spec::Pair(_))
            }
        }
    }
}

/// `QED_LIBRARY_REPLAY`: `off`, or
/// `<environment-id>:<library-image-sha256>:<per-module|shared>:<modules-per-root>` for one
/// admitted library image (ADR 0048). Naming the image's digest keeps a newly admitted image from
/// being replayed before stubbi/cloud asks for it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LibraryReplaySetting {
    #[default]
    Off,
    On {
        environment: String,
        library_image: String,
        mode: qed_verify::library_replay::Mode,
        modules_per_root: usize,
        tuning: ReplayTuning,
    },
}

/// How the worker runs a library replay's roots (ADR 0048, decisions 2 and 9).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayTuning {
    /// `QED_LIBRARY_REPLAY_MEMORY`: the memory each step of a root asks for on its first, second
    /// and third attempt, in bytes. A step asks for its attempt's amount from the start and runs
    /// once within the attempt; the next attempt asks for the next amount. A list shorter than
    /// three repeats its last amount.
    pub memory: Vec<u64>,
    /// `QED_LIBRARY_REPLAY_RUNS`: roots that run at once, each as a run of its own that holds one
    /// run's room.
    pub runs: u32,
}

impl Default for ReplayTuning {
    /// 10, 16 and 20 GiB, one root at a time. Natively the largest module of v4.33.1-fc-9097e2f9
    /// measured, `FormalConjectures.ErdosProblems.«231»`, needs 13.2 GiB; under gVisor it ran out
    /// of 16 GiB (19 Dec 2026). 20 GiB is one run's memory in production and fits a cpx52.
    fn default() -> Self {
        ReplayTuning {
            memory: vec![10 << 30, 16 << 30, 20 << 30],
            runs: 1,
        }
    }
}

impl ReplayTuning {
    /// The most roots at once.
    pub const MAX_RUNS: u32 = 32;

    /// The settings from `QED_LIBRARY_REPLAY_MEMORY` (`10Gi,16Gi,20Gi`: one to three amounts, none
    /// below the one before) and `QED_LIBRARY_REPLAY_RUNS` (1 to [`Self::MAX_RUNS`]), each
    /// defaulted when unset.
    pub fn parse(memory: Option<&str>, runs: Option<&str>) -> anyhow::Result<Self> {
        let mut tuning = ReplayTuning::default();
        if let Some(memory) = memory.filter(|m| !m.trim().is_empty()) {
            let amounts = memory
                .split(',')
                .map(|q| {
                    crate::kube::spec::bytes(q.trim()).map_err(|e| {
                        anyhow::anyhow!(
                            "QED_LIBRARY_REPLAY_MEMORY: {:?} is no amount: {e}",
                            q.trim()
                        )
                    })
                })
                .collect::<anyhow::Result<Vec<u64>>>()?;
            anyhow::ensure!(
                (1..=3).contains(&amounts.len()) && amounts.windows(2).all(|w| w[0] <= w[1]),
                "QED_LIBRARY_REPLAY_MEMORY is one to three amounts of memory, one for each attempt \
                 of a root, none below the one before, such as 10Gi,16Gi,20Gi"
            );
            anyhow::ensure!(
                amounts[0] >= 1 << 30,
                "QED_LIBRARY_REPLAY_MEMORY: give each attempt at least 1Gi"
            );
            tuning.memory = amounts;
        }
        if let Some(runs) = runs.filter(|r| !r.trim().is_empty()) {
            tuning.runs = runs
                .trim()
                .parse()
                .ok()
                .filter(|n| (1..=Self::MAX_RUNS).contains(n))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "QED_LIBRARY_REPLAY_RUNS is the number of roots that run at once, 1 to {}",
                        Self::MAX_RUNS
                    )
                })?;
        }
        Ok(tuning)
    }

    /// The most a step of a root may use on attempt `attempt` (from 1).
    pub fn memory_for(&self, attempt: i32) -> u64 {
        let i = usize::try_from(attempt.max(1) - 1).unwrap_or(0);
        self.memory[i.min(self.memory.len() - 1)]
    }

    /// The most a step of any attempt may use.
    pub fn most(&self) -> u64 {
        self.memory.last().copied().unwrap_or(0)
    }
}

impl LibraryReplaySetting {
    /// The most modules a root may hold: a step replays at most this many.
    pub const MAX_MODULES_PER_ROOT: usize = 2000;

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        if value.is_empty() || value == "off" {
            return Ok(Self::Off);
        }
        let invalid = || {
            anyhow::anyhow!(
                "QED_LIBRARY_REPLAY must be off or <environment-id>:<library-image-sha256>:<per-module|shared>:<modules-per-root>"
            )
        };
        let mut parts = value.split(':');
        let (Some(environment), Some(digest), Some(mode), Some(n), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(invalid());
        };
        let library_image = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        let images = parse_environment_images(&format!("{environment}={library_image}"))
            .map_err(|e| anyhow::anyhow!("QED_LIBRARY_REPLAY: {e}"))?;
        anyhow::ensure!(
            images.get(environment) == Some(&library_image),
            "QED_LIBRARY_REPLAY: specify exactly one environment and image digest"
        );
        let mode = qed_verify::library_replay::Mode::parse(mode).ok_or_else(invalid)?;
        let modules_per_root: usize = n.parse().map_err(|_| invalid())?;
        anyhow::ensure!(
            (1..=Self::MAX_MODULES_PER_ROOT).contains(&modules_per_root),
            "QED_LIBRARY_REPLAY: modules per root must be 1 to {}",
            Self::MAX_MODULES_PER_ROOT
        );
        Ok(Self::On {
            environment: environment.into(),
            library_image,
            mode,
            modules_per_root,
            tuning: ReplayTuning::default(),
        })
    }
}

/// A configured fast path setting that no run can use, named by its variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InactiveSetting {
    pub setting: &'static str,
    /// `library_not_admitted`, `replay_selector_inactive`, `verifier_mismatch` or
    /// `comparator_derive_inactive`.
    pub reason: &'static str,
}

impl InactiveSetting {
    fn new(setting: &'static str, reason: &'static str) -> Self {
        Self { setting, reason }
    }
}

/// Independent placement-only selector. No other canary uses this allowlist.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SpreadAllowlist {
    #[default]
    Off,
    Pairs(BTreeSet<(String, String, String)>),
    CoreSources {
        verify_image_sha256: String,
        revisions: BTreeSet<String>,
    },
}

impl SpreadAllowlist {
    const CORE_SOURCE_PREFIX: &str = "source-core:v4.36.0-core:";

    pub fn parse(value: &str) -> anyhow::Result<Self> {
        if value.is_empty() || value == "off" {
            return Ok(Self::default());
        }
        if value.starts_with(Self::CORE_SOURCE_PREFIX) {
            return Self::parse_core_sources(value);
        }
        let mut entries = BTreeSet::new();
        for entry in value.split(',') {
            anyhow::ensure!(
                entries.len() < 3,
                "QED_FIRST_PLACEMENT_SPREAD_CANARY accepts at most three distinct exact tuples"
            );
            let invalid = || {
                anyhow::anyhow!(
                    "QED_FIRST_PLACEMENT_SPREAD_CANARY expects pair tuples or exact v4.36.0-core source tuples, never both"
                )
            };
            let (environment, rest) = entry.split_once(':').ok_or_else(invalid)?;
            let (digest, pair) = rest.split_once(':').ok_or_else(invalid)?;
            anyhow::ensure!(
                pair.len() == 64
                    && pair
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: pair fingerprint must be lowercase SHA-256"
            );
            let image = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
            let images = parse_environment_images(&format!("{environment}={image}"))
                .map_err(|e| anyhow::anyhow!("QED_FIRST_PLACEMENT_SPREAD_CANARY: {e}"))?;
            anyhow::ensure!(
                images.len() == 1 && images.get(environment) == Some(&image),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: specify exactly one environment and image digest"
            );
            anyhow::ensure!(
                entries.insert((environment.into(), image, pair.into())),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: duplicate exact tuple"
            );
        }
        Ok(Self::Pairs(entries))
    }

    fn parse_core_sources(value: &str) -> anyhow::Result<Self> {
        let invalid = || {
            anyhow::anyhow!(
                "QED_FIRST_PLACEMENT_SPREAD_CANARY expects source-core:v4.36.0-core:verifier-image-sha256:source-revision-sha256[,tuple]"
            )
        };
        let mut pin = None;
        let mut revisions = BTreeSet::new();
        for entry in value.split(',') {
            anyhow::ensure!(
                revisions.len() < 3,
                "QED_FIRST_PLACEMENT_SPREAD_CANARY accepts at most three distinct exact tuples"
            );
            let (digest, revision) = entry
                .strip_prefix(Self::CORE_SOURCE_PREFIX)
                .and_then(|rest| rest.split_once(':'))
                .ok_or_else(invalid)?;
            anyhow::ensure!(
                qed_core::module::is_sha256(digest) && qed_core::module::is_sha256(revision),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: source image and revision must be lowercase SHA-256"
            );
            anyhow::ensure!(
                pin.get_or_insert(digest) == &digest,
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: source tuples must use one verifier image"
            );
            anyhow::ensure!(
                revisions.insert(revision.to_string()),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY: duplicate exact tuple"
            );
        }
        let digest = pin.ok_or_else(invalid)?;
        Ok(Self::CoreSources {
            verify_image_sha256: digest.to_owned(),
            revisions,
        })
    }

    /// Bind the immutable digest in the exact approved repository. The loaded environment
    /// records either the bare pin or the full canonical signed main-release reference.
    fn core_verify_digest(image: &str) -> Option<&str> {
        let digest = qed_verify::telemetry::StrictDependencyReadback::pinned_digest(image)?;
        if let Some((_, release)) = image.split_once(":main-") {
            let (stamp, _) = release.split_once('-')?;
            // The shared digest parser checks the tag shape. Require a real UTC release
            // timestamp as well, just as the operator's dependency-capture parser does.
            chrono::NaiveDateTime::parse_from_str(stamp, "%Y%m%d%H%M%S").ok()?;
        }
        Some(digest)
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Self::Off => true,
            Self::Pairs(entries) => entries.is_empty(),
            Self::CoreSources { revisions, .. } => revisions.is_empty(),
        }
    }

    /// Select only after matching the resolved identities. Pair and source modes cannot share
    /// the trial label in a worker epoch. Native revisions are validated when decoded.
    pub fn allows(&self, env: &Environment, spec: &Spec) -> bool {
        match (self, spec) {
            (Self::Pairs(entries), Spec::Pair(pair)) => {
                let Some(image) = env.images.get("environment") else {
                    return false;
                };
                if !entries
                    .iter()
                    .any(|(id, pin, _)| id == &env.id && pin == image)
                {
                    return false;
                }
                pair.replay_input_sha256().is_ok_and(|sha| {
                    entries
                        .iter()
                        .any(|(id, pin, input)| id == &env.id && pin == image && input == &sha)
                })
            }
            (
                Self::CoreSources {
                    verify_image_sha256,
                    revisions,
                },
                Spec::Source(source),
            ) => {
                use qed_verify::env::KernelInput;
                // The measured profile is specific to standalone class S sources. Do not
                // allow an environment with the same toolchain but different libraries or
                // kernel coverage to enter the trial. Neither source request fields nor the
                // environment ID alone establish the trusted image pin.
                env.id == "v4.36.0-core"
                    && env.toolchain == "leanprover/lean4:v4.36.0"
                    && source.revision.toolchain() == env.toolchain
                    && env.kernel_profile == "v4.36-six"
                    && env
                        .images
                        .get("verify")
                        .and_then(|image| Self::core_verify_digest(image))
                        == Some(verify_image_sha256.as_str())
                    && !env.images.contains_key("environment")
                    && env.lean_path.is_empty()
                    && env.packages.is_empty()
                    && env.packages_dir.is_none()
                    && env.kernels.len() == 6
                    && env
                        .kernels
                        .iter()
                        .all(|k| k.counts && k.input == KernelInput::Export)
                    && revisions.contains(source.revision.id())
            }
            _ => false,
        }
    }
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
        anyhow::ensure!(
            m.insert(k.clone(), v.trim().parse()?).is_none(),
            "QED_CLASSES: repeated class {k}"
        );
    }
    Ok(m)
}

/// Only operator-configured, already admitted library images. These are not
/// candidate supplied paths or image references.
pub(crate) fn parse_environment_images(value: &str) -> anyhow::Result<BTreeMap<String, String>> {
    let mut images = BTreeMap::new();
    if value.is_empty() {
        return Ok(images);
    }
    for entry in value.split(',') {
        let (id, image) = entry
            .split_once('=')
            .ok_or_else(|| anyhow::anyhow!("QED_ENVIRONMENT_IMAGES expects id=image[,id=image]"))?;
        anyhow::ensure!(
            !id.is_empty()
                && id.len() <= 80
                && id.as_bytes()[0].is_ascii_alphanumeric()
                && id.as_bytes()[id.len() - 1].is_ascii_alphanumeric()
                && id.bytes().all(|b| b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || b == b'.'
                    || b == b'-')
                && !id.contains(".."),
            "invalid environment ID {id:?}"
        );
        anyhow::ensure!(
            image
                .strip_prefix("ghcr.io/stubbi/qed-env@sha256:")
                .is_some_and(|digest| {
                    digest.len() == 64
                        && digest
                            .bytes()
                            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                }),
            "environment {id} must name ghcr.io/stubbi/qed-env by SHA-256 digest"
        );
        anyhow::ensure!(
            images.insert(id.to_string(), image.to_string()).is_none(),
            "duplicate environment ID {id}"
        );
    }
    Ok(images)
}

pub(crate) fn environment_root(id: &str) -> PathBuf {
    Path::new("/opt/env").join(id)
}

impl Config {
    pub fn allows_replay_memory_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.replay_memory_canary
            && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
    }

    pub fn allows_stage_codec_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.stage_codec_canary
            && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
    }

    pub fn allows_comparator_derive_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.comparator_derive_canary.as_ref().is_some_and(|image| {
            image == &self.verify_image && env.images.get("verify") == Some(image)
        }) && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
            && matches!(spec, Spec::Pair(p) if p.style == qed_verify::spec::PairStyle::Statement)
            && env.comparator.as_ref().is_some_and(|cmp| !cmp.counts)
    }

    pub fn allows_warm_placement_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.warm_placement_canary
            && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
    }

    pub fn allows_pair_readers_prestage_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.pair_readers_prestage_canary
            && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
            && matches!(spec, Spec::Pair(p) if p.style == qed_verify::spec::PairStyle::Statement)
            && env.comparator.as_ref().is_some_and(|cmp| !cmp.counts)
            && env
                .kernels
                .iter()
                .any(|k| k.input == qed_verify::env::KernelInput::Export)
            && env
                .kernels
                .iter()
                .all(|k| k.input != qed_verify::env::KernelInput::Export || !k.counts)
    }

    pub fn allows_fast_terminal_poll_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.fast_terminal_poll_canary
            && self.executor == "kube"
            && self.shared_module_replay.is_scoped()
            && self.shared_module_replay.allows(env, spec)
    }

    pub fn allows_early_reader_seed_canary(&self, env: &Environment, spec: &Spec) -> bool {
        self.early_reader_seed_canary
            && self.allows_pair_readers_prestage_canary(env, spec)
            && self.allows_comparator_derive_canary(env, spec)
    }

    /// The library whose warm nodes the placement hint prefers: the replay selector's own.
    pub fn warm_library(&self) -> Option<(String, String)> {
        self.shared_module_replay
            .library()
            .filter(|_| self.warm_placement_canary)
            .map(|(id, image)| (id.to_owned(), image.to_owned()))
    }

    /// Configured fast path settings that this worker's own pins keep from every run, and why.
    /// A pin that moves without its setting would otherwise turn the setting off silently, as the
    /// comparator derivation did when the verifier pin moved on 8 Dec (ADR 0047). The worker
    /// logs each one and exports it as `qed_fast_path_inactive`. It never refuses to start for
    /// one: a new verifier pin must not stop the worker.
    pub fn inactive_fast_path_settings(&self) -> Vec<InactiveSetting> {
        let mut inactive = Vec::new();
        let scope_admitted = self
            .shared_module_replay
            .library()
            .is_none_or(|(id, image)| {
                self.environment_images.get(id).map(String::as_str) == Some(image)
            });
        if !scope_admitted {
            inactive.push(InactiveSetting::new(
                "QED_SHARED_MODULE_REPLAY",
                "library_not_admitted",
            ));
        }
        let dependents = [
            ("QED_REPLAY_MEMORY_CANARY", self.replay_memory_canary),
            ("QED_STAGE_CODEC_CANARY", self.stage_codec_canary),
            (
                "QED_COMPARATOR_DERIVE_CANARY",
                self.comparator_derive_canary.is_some(),
            ),
            ("QED_WARM_PLACEMENT_CANARY", self.warm_placement_canary),
            (
                "QED_PAIR_READERS_PRESTAGE_CANARY",
                self.pair_readers_prestage_canary,
            ),
            (
                "QED_FAST_TERMINAL_POLL_CANARY",
                self.fast_terminal_poll_canary,
            ),
            (
                "QED_EARLY_READER_SEED_CANARY",
                self.early_reader_seed_canary,
            ),
        ];
        for (setting, configured) in dependents {
            if configured && !scope_admitted {
                inactive.push(InactiveSetting::new(setting, "replay_selector_inactive"));
            }
        }
        // `bind_verify_image` gives every environment this pin, so a mismatch here is a
        // mismatch for every run.
        if self
            .comparator_derive_canary
            .as_ref()
            .is_some_and(|image| image != &self.verify_image)
        {
            inactive.push(InactiveSetting::new(
                "QED_COMPARATOR_DERIVE_CANARY",
                "verifier_mismatch",
            ));
            if self.early_reader_seed_canary {
                inactive.push(InactiveSetting::new(
                    "QED_EARLY_READER_SEED_CANARY",
                    "comparator_derive_inactive",
                ));
            }
        }
        inactive
    }

    pub fn from_env() -> anyhow::Result<Config> {
        Self::from_env_values(var)
    }

    pub(crate) fn from_env_values(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Config> {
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
        let executor = var("QED_EXECUTOR").unwrap_or_else(|| {
            if var("KUBERNETES_SERVICE_HOST").is_some() {
                "kube".into()
            } else {
                "local".into()
            }
        });
        let first_placement_spread =
            SpreadAllowlist::parse(&var("QED_FIRST_PLACEMENT_SPREAD_CANARY").unwrap_or_default())?;
        anyhow::ensure!(
            first_placement_spread.is_empty() || executor == "kube",
            "QED_FIRST_PLACEMENT_SPREAD_CANARY requires the kube executor"
        );
        let shared_module_replay =
            SharedModuleReplay::parse(&var("QED_SHARED_MODULE_REPLAY").unwrap_or_default())?;
        let mut library_replay =
            LibraryReplaySetting::parse(&var("QED_LIBRARY_REPLAY").unwrap_or_default())?;
        anyhow::ensure!(
            library_replay == LibraryReplaySetting::Off || executor == "kube",
            "QED_LIBRARY_REPLAY requires the kube executor"
        );
        if let LibraryReplaySetting::On { tuning, .. } = &mut library_replay {
            let memory = var("QED_LIBRARY_REPLAY_MEMORY").filter(|m| !m.trim().is_empty());
            *tuning =
                ReplayTuning::parse(memory.as_deref(), var("QED_LIBRARY_REPLAY_RUNS").as_deref())?;
            // A root's steps share the run's memory on one node, and the kube executor gives a
            // step no more (`kube::spec::JobSettings::most_memory_of`), as it reads the settings.
            let run_memory = var("QED_RUN_MEMORY")
                .or_else(|| var("QED_STEP_MEMORY"))
                .unwrap_or_else(|| "14Gi".into());
            let run = crate::kube::spec::bytes(&run_memory)
                .map_err(|e| anyhow::anyhow!("QED_RUN_MEMORY is {run_memory:?}: {e}"))?;
            if memory.is_some() {
                anyhow::ensure!(
                    tuning.most() <= run,
                    "QED_LIBRARY_REPLAY_MEMORY asks for up to {} MiB, more than a run's memory \
                     (QED_RUN_MEMORY, {run_memory}), which a root's steps share on one node; \
                     lower it, or raise QED_RUN_MEMORY and the LimitRange of qed-verify",
                    tuning.most() >> 20
                );
            } else {
                // The defaults, within the run's memory.
                for m in &mut tuning.memory {
                    *m = (*m).min(run);
                }
            }
        }
        let replay_memory_canary = match var("QED_REPLAY_MEMORY_CANARY").as_deref() {
            None => false,
            Some("5Gi") => {
                anyhow::ensure!(
                    executor == "kube" && shared_module_replay.is_scoped(),
                    "QED_REPLAY_MEMORY_CANARY requires the kube executor and a canary: or env: QED_SHARED_MODULE_REPLAY selector"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_REPLAY_MEMORY_CANARY must be unset or 5Gi"),
        };
        let stage_codec_canary = match var("QED_STAGE_CODEC_CANARY").as_deref() {
            None => false,
            Some("gzip1") => {
                anyhow::ensure!(
                    executor == "kube"
                        && shared_module_replay.is_scoped()
                        && var("QED_STAGE_CODEC").as_deref().unwrap_or("raw") == "raw",
                    "QED_STAGE_CODEC_CANARY requires the kube executor, a canary: or env: QED_SHARED_MODULE_REPLAY selector and raw global codec"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_STAGE_CODEC_CANARY must be unset or gzip1"),
        };
        let verify_image = var("QED_VERIFY_IMAGE").unwrap_or_default();
        let dependency_base_capture = var("QED_DEPENDENCY_BASE_CAPTURE")
            .as_deref()
            .map(BaseCaptureConfig::parse)
            .transpose()?;
        let dependency_trial = var("QED_DEPENDENCY_TRIAL")
            .as_deref()
            .map(DependencyTrialAllowlist::parse)
            .transpose()?;
        let comparator_derive_canary = var("QED_COMPARATOR_DERIVE_CANARY");
        if let Some(image) = &comparator_derive_canary {
            anyhow::ensure!(
                executor == "kube"
                    && shared_module_replay.is_scoped()
                    && image.split_once("@sha256:").is_some_and(|(name, digest)| {
                        !name.is_empty()
                            && !name.contains('@')
                            && !name.chars().any(char::is_whitespace)
                            && digest.len() == 64
                            && digest
                                .bytes()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                    }),
                "QED_COMPARATOR_DERIVE_CANARY requires the kube executor, a canary: or env: QED_SHARED_MODULE_REPLAY selector and an immutable verifier reference"
            );
        }
        let warm_placement_canary = match var("QED_WARM_PLACEMENT_CANARY").as_deref() {
            None => false,
            Some("on") => {
                anyhow::ensure!(
                    executor == "kube" && shared_module_replay.is_scoped(),
                    "QED_WARM_PLACEMENT_CANARY requires the kube executor and a canary: or env: QED_SHARED_MODULE_REPLAY selector"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_WARM_PLACEMENT_CANARY must be unset or on"),
        };
        let pair_readers_prestage_canary = match var("QED_PAIR_READERS_PRESTAGE_CANARY").as_deref()
        {
            None => false,
            Some("on") => {
                anyhow::ensure!(
                    executor == "kube" && shared_module_replay.is_scoped(),
                    "QED_PAIR_READERS_PRESTAGE_CANARY requires the kube executor and a canary: or env: QED_SHARED_MODULE_REPLAY selector"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_PAIR_READERS_PRESTAGE_CANARY must be unset or on"),
        };
        let fast_terminal_poll_canary = match var("QED_FAST_TERMINAL_POLL_CANARY").as_deref() {
            None => false,
            Some("on") => {
                anyhow::ensure!(
                    executor == "kube" && shared_module_replay.is_scoped(),
                    "QED_FAST_TERMINAL_POLL_CANARY requires the kube executor and a canary: or env: QED_SHARED_MODULE_REPLAY selector"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_FAST_TERMINAL_POLL_CANARY must be unset or on"),
        };
        let early_reader_seed_canary = match var("QED_EARLY_READER_SEED_CANARY").as_deref() {
            None => false,
            Some("on") => {
                anyhow::ensure!(
                    executor == "kube"
                        && shared_module_replay.is_scoped()
                        && pair_readers_prestage_canary
                        && comparator_derive_canary.is_some(),
                    "QED_EARLY_READER_SEED_CANARY requires the kube executor, a canary: or env: QED_SHARED_MODULE_REPLAY selector, reader preparation and a qualified comparator pin"
                );
                true
            }
            Some(_) => anyhow::bail!("QED_EARLY_READER_SEED_CANARY must be unset or on"),
        };
        let classes =
            parse_classes(&var("QED_CLASSES").unwrap_or_else(|| "S=2,M=1,L=1,XL=0".into()))?;
        let elastic_classes = match var("QED_ELASTIC_SMALL_CLASSES").as_deref() {
            None | Some("off") => None,
            Some("on") => Some(qed_core::db::jobs::ElasticClasses::new(&classes)?),
            Some(_) => anyhow::bail!("QED_ELASTIC_SMALL_CLASSES must be unset, off, or on"),
        };
        let head_interval_secs: u64 = var("QED_HEAD_INTERVAL_SECS")
            .map(|s| s.parse())
            .transpose()?
            .unwrap_or(3600);
        let rekor = var("QED_REKOR_URL");
        let fast_signing_cadence = match var("QED_FAST_SIGNING_CADENCE").as_deref() {
            None | Some("off") => false,
            Some("on") => true,
            _ => anyhow::bail!("QED_FAST_SIGNING_CADENCE must be unset, off or on"),
        };
        anyhow::ensure!(
            !fast_signing_cadence || (head_interval_secs == 300 && rekor.is_some()),
            "QED_FAST_SIGNING_CADENCE=on requires QED_HEAD_INTERVAL_SECS=300 and a Rekor log"
        );
        anyhow::ensure!(
            rekor.as_deref().is_none_or(|url| url == "memory")
                || head_interval_secs >= 3600
                || fast_signing_cadence,
            "a real Rekor log requires an interval of at least 3600 seconds or explicit QED_FAST_SIGNING_CADENCE=on"
        );
        Ok(Config {
            database_url: var("DATABASE_URL")
                .ok_or_else(|| anyhow::anyhow!("DATABASE_URL is not set"))?,
            worker_id: var("QED_WORKER_ID")
                .unwrap_or_else(|| format!("worker-{}", uuid::Uuid::new_v4().simple())),
            environments_dir: PathBuf::from(
                var("QED_ENVIRONMENTS").unwrap_or_else(|| "/opt/qed/environments".into()),
            ),
            registry_policy: qed_core::package::RegistryPolicy::from_values(&var)?,
            environment_images: parse_environment_images(
                &var("QED_ENVIRONMENT_IMAGES").unwrap_or_default(),
            )?,
            shared_module_replay,
            pair_groups: crate::pair_group::Settings::from_vars(&var)?,
            library_replay,
            replay_memory_canary,
            stage_codec_canary,
            comparator_derive_canary,
            warm_placement_canary,
            first_placement_spread,
            pair_readers_prestage_canary,
            fast_terminal_poll_canary,
            early_reader_seed_canary,
            dependency_base_capture,
            dependency_trial,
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
            rekor,
            // Inside a cluster the steps run as pods; a local sandbox there would run submitted
            // code in the worker's own pod.
            executor,
            sandbox: var("QED_SANDBOX").unwrap_or_else(|| "bwrap".into()),
            work_root: PathBuf::from(var("QED_WORK_ROOT").unwrap_or_else(|| "/var/tmp".into())),
            classes,
            elastic_classes,
            interactive: crate::lane::Settings::from_vars(&var)?,
            // Slots need `QED_MAX_RUNS`: the worker refuses to start with one and not the other.
            slots: {
                let slots = crate::slots::Settings::from_vars(&var)?;
                crate::slots::kept_runs(
                    &slots,
                    crate::room::max_runs(var("QED_MAX_RUNS").as_deref())?,
                )?;
                slots
            },
            max_runs: crate::room::max_runs(var("QED_MAX_RUNS").as_deref())?,
            lease_secs: var("QED_LEASE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(120),
            shutdown_grace_secs: var("QED_SHUTDOWN_GRACE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(25),
            adopt_secs: match var("QED_ADOPT_SECS")
                .map(|s| s.parse::<i64>())
                .transpose()?
            {
                Some(secs) if !(0..=24 * 3600).contains(&secs) => {
                    anyhow::bail!("QED_ADOPT_SECS is {secs}; use 0 to 86400 seconds")
                }
                Some(secs) => secs,
                None => 1800,
            },
            room_wait_secs: var("QED_ROOM_WAIT_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(6 * 3600),
            head_interval_secs,
            fast_signing_cadence,
            http_addr: var("QED_HTTP"),
            metrics_addr: var("QED_METRICS"),
            keep_exports_up_to: var("QED_KEEP_EXPORTS_UP_TO")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(256 << 20),
            analysis_in_child: match var("QED_ANALYSIS").as_deref() {
                None | Some("child") => true,
                Some("in-process") => false,
                Some(other) => {
                    anyhow::bail!("QED_ANALYSIS must be child or in-process, not {other:?}")
                }
            },
            analysis_memory_bytes: match var("QED_ANALYSIS_MEMORY_MIB") {
                None => qed_verify::pipeline::analyze::DEFAULT_MEMORY_BYTES,
                Some(s) => {
                    let mib: u64 = s.parse()?;
                    // The binary's own mappings take about 100 MiB of address space.
                    anyhow::ensure!(
                        (256..=1 << 20).contains(&mib),
                        "QED_ANALYSIS_MEMORY_MIB must be from 256 to 1048576, not {mib}"
                    );
                    mib << 20
                }
            },
            analyses_at_once: match var("QED_ANALYSES_AT_ONCE") {
                None => qed_verify::pipeline::analyze::DEFAULT_AT_ONCE,
                Some(s) => {
                    let n: usize = s.parse()?;
                    anyhow::ensure!(n >= 1, "QED_ANALYSES_AT_ONCE must be at least 1");
                    n
                }
            },
            module_cache_secs: var("QED_MODULE_CACHE_SECS")
                .map(|s| s.parse())
                .transpose()?
                .unwrap_or(120),
            pisa_url: var("QED_PISA_URL"),
            namespace: var("QED_VERIFY_NAMESPACE").unwrap_or_else(|| "qed-verify".into()),
            verify_image,
            runtime_class: var("QED_VERIFY_RUNTIME_CLASS").unwrap_or_else(|| "gvisor-qed".into()),
        })
    }
}

/// Library-only metadata. Kernel profiles, reference tables and executable
/// paths always come from the currently admitted verifier, not the library
/// image, so updating the verifier cannot leave an older verdict policy active.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LibraryImage {
    schema: String,
    id: String,
    toolchain: String,
    lean_githash: String,
    packages: BTreeMap<String, String>,
    lean_path: Vec<PathBuf>,
    packages_dir: Option<PathBuf>,
}

fn library_dir(root: &Path, relative: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "library path {} must be relative to its image",
        relative.display()
    );
    let path = root.join(relative);
    anyhow::ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "library path {} leaves its image",
        path.display()
    );
    drop(std::fs::read_dir(&path)?);
    Ok(path)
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
                anyhow::ensure!(
                    !by_id.contains_key(&env.id),
                    "duplicate environment {}",
                    env.id
                );
                by_id.insert(env.id.clone(), (env, r, sha));
            }
        }
        Ok(Environments { by_id })
    }

    /// Load libraries from the same immutable volumes the step pods will
    /// mount. Bind each to the current core profile for the same Lean build,
    /// its fresh kernels in module replay (ADR 0021).
    pub(crate) fn load_images(&mut self, images: &BTreeMap<String, String>) -> anyhow::Result<()> {
        self.load_images_at(Path::new("/opt/env"), images)
    }

    fn load_images_at(
        &mut self,
        base: &Path,
        images: &BTreeMap<String, String>,
    ) -> anyhow::Result<()> {
        for (id, image) in images {
            anyhow::ensure!(!self.by_id.contains_key(id), "duplicate environment {id}");
            let root = base.join(id);
            let library: LibraryImage =
                serde_json::from_slice(&std::fs::read(root.join("library.json"))?)?;
            anyhow::ensure!(
                library.schema == "qed.library/v1" && &library.id == id,
                "environment volume {id} has the wrong descriptor"
            );
            anyhow::ensure!(
                !library.lean_path.is_empty() && !library.packages.is_empty(),
                "environment {id} must contain a pinned compiled library"
            );
            anyhow::ensure!(
                library.packages.values().all(|rev| rev.len() == 40
                    && rev
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
                "environment {id} contains an unpinned package"
            );
            let (core, reference, hash) = self
                .by_id
                .values()
                .find(|(env, _, _)| env.toolchain == library.toolchain && env.packages.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!("no core verifier for library {id} ({})", library.toolchain)
                })?;
            anyhow::ensure!(
                !reference.lean_githash.is_empty()
                    && reference.lean_githash == library.lean_githash,
                "environment {id} was built with a different Lean build"
            );
            let mut env = core.clone();
            (env.kernel_profile, env.kernels) = core.library_profile()?;
            env.id = id.clone();
            env.lean_path = library
                .lean_path
                .iter()
                .map(|p| library_dir(&root, p))
                .collect::<anyhow::Result<_>>()?;
            env.packages_dir = library
                .packages_dir
                .as_ref()
                .map(|p| library_dir(&root, p))
                .transpose()?;
            env.check_one_dir_per_root()?;
            env.read_only.push(root);
            env.packages = library.packages;
            env.roots = env.module_roots(&[])?.into_iter().collect();
            env.images.insert("environment".into(), image.clone());
            let reference = reference.clone();
            let hash = hash.clone();
            self.by_id.insert(id.clone(), (env, reference, hash));
        }
        Ok(())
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
    use qed_verify::env::KernelInput;

    #[test]
    fn the_library_replay_is_off_until_it_names_one_image() {
        assert_eq!(
            LibraryReplaySetting::parse("").unwrap(),
            LibraryReplaySetting::Off
        );
        assert_eq!(
            LibraryReplaySetting::parse("off").unwrap(),
            LibraryReplaySetting::Off
        );
        let digest = "ab".repeat(32);
        let on =
            LibraryReplaySetting::parse(&format!("v4.33.1-fc-9097e2f9:{digest}:per-module:40"))
                .unwrap();
        assert_eq!(
            on,
            LibraryReplaySetting::On {
                environment: "v4.33.1-fc-9097e2f9".into(),
                library_image: format!("ghcr.io/stubbi/qed-env@sha256:{digest}"),
                mode: qed_verify::library_replay::Mode::PerModule,
                modules_per_root: 40,
                tuning: ReplayTuning::default(),
            }
        );
        for bad in [
            "on".to_string(),
            "all".to_string(),
            format!("v4.33.1-fc-9097e2f9:{digest}:per-module"),
            format!("v4.33.1-fc-9097e2f9:{digest}:fresh:40"),
            format!("v4.33.1-fc-9097e2f9:{digest}:shared:0"),
            format!("v4.33.1-fc-9097e2f9:{digest}:shared:2001"),
            format!("v4.33.1-fc-9097e2f9:{digest}:shared:40:extra"),
            format!("v4.33.1-fc-9097e2f9:{}:shared:40", "AB".repeat(32)),
            format!("V4:{digest}:shared:40"),
        ] {
            assert!(LibraryReplaySetting::parse(&bad).is_err(), "{bad}");
        }
        let config = |executor: &str| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/unused".into()),
                "QED_EXECUTOR" => Some(executor.into()),
                "QED_LIBRARY_REPLAY" => Some(format!("v4.33.1-fc-9097e2f9:{digest}:shared:200")),
                _ => None,
            })
        };
        assert!(config("kube").is_ok());
        assert!(
            config("local").is_err(),
            "the replay runs only in the cluster"
        );
    }

    #[test]
    fn the_replay_memory_is_one_amount_per_attempt_within_a_runs_memory() {
        let t = |m: Option<&str>, r: Option<&str>| ReplayTuning::parse(m, r);
        assert_eq!(t(None, None).unwrap(), ReplayTuning::default());
        assert_eq!(t(Some(""), Some(" ")).unwrap(), ReplayTuning::default());
        let got = t(Some("8Gi, 12Gi"), Some("6")).unwrap();
        assert_eq!(got.memory, [8 << 30, 12 << 30]);
        assert_eq!(got.runs, 6);
        // By attempt; a shorter list repeats its last amount.
        assert_eq!(
            (1..=4).map(|a| got.memory_for(a) >> 30).collect::<Vec<_>>(),
            [8, 12, 12, 12]
        );
        let d = ReplayTuning::default();
        assert_eq!(
            (0..=3).map(|a| d.memory_for(a) >> 30).collect::<Vec<_>>(),
            [10, 10, 16, 20]
        );
        assert_eq!(d.most(), 20 << 30);
        for bad in [
            "10Gi,8Gi",
            "1Gi,2Gi,3Gi,4Gi",
            "10Gi,,16Gi",
            "512Mi",
            "ten",
            "10Xi",
        ] {
            assert!(t(Some(bad), None).is_err(), "{bad}");
        }
        for bad in ["0", "33", "-1", "two"] {
            assert!(t(None, Some(bad)).is_err(), "{bad}");
        }

        let digest = "ab".repeat(32);
        let config = |memory: Option<&str>, run: Option<&str>| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/unused".into()),
                "QED_EXECUTOR" => Some("kube".into()),
                "QED_LIBRARY_REPLAY" => Some(format!("v4.33.1-fc-9097e2f9:{digest}:shared:64")),
                "QED_LIBRARY_REPLAY_MEMORY" => memory.map(str::to_owned),
                "QED_LIBRARY_REPLAY_RUNS" => Some("8".into()),
                "QED_STEP_MEMORY" => Some("10Gi".into()),
                "QED_RUN_MEMORY" => run.map(str::to_owned),
                _ => None,
            })
        };
        // Production: a step memory of 10 GiB and a run memory of 20 GiB.
        let c = config(None, Some("20Gi")).unwrap();
        let LibraryReplaySetting::On { tuning, .. } = &c.library_replay else {
            panic!("on")
        };
        assert_eq!(
            tuning,
            &ReplayTuning {
                runs: 8,
                ..ReplayTuning::default()
            }
        );
        // An attempt may not ask for more than a run's memory, which its steps share on a node:
        // the defaults are bounded by it, a setting that asks for more is refused.
        let c = config(None, None).unwrap();
        let LibraryReplaySetting::On { tuning, .. } = &c.library_replay else {
            panic!("on")
        };
        assert_eq!(tuning.memory, [10 << 30; 3]);
        let e = config(Some("10Gi,16Gi"), None).unwrap_err().to_string();
        assert!(e.contains("more than a run's memory"), "{e}");
        assert!(config(Some("10Gi"), None).is_ok());
        assert!(config(Some("10Gi,24Gi"), Some("20Gi")).is_err());
        assert!(config(Some("10Gi,16Gi,20Gi"), Some("20Gi")).is_ok());
    }

    #[test]
    fn classes() {
        let m = parse_classes("S=2, M=1,XL=0").unwrap();
        assert_eq!(m.get("S"), Some(&2));
        assert_eq!(m.get("XL"), Some(&0));
        assert!(parse_classes("Q=1").is_err());
        assert!(parse_classes("S").is_err());
        assert!(parse_classes("S=1,S=2").is_err());
    }

    #[test]
    fn elastic_classes_are_explicit_and_same_total() {
        let config = |setting: Option<&str>| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/unused".into()),
                "QED_CLASSES" => Some("S=1,M=6,L=1,XL=0".into()),
                "QED_ELASTIC_SMALL_CLASSES" => setting.map(str::to_owned),
                _ => None,
            })
        };
        assert!(config(None).unwrap().elastic_classes.is_none());
        assert!(config(Some("off")).unwrap().elastic_classes.is_none());
        let enabled = config(Some("on")).unwrap();
        assert_eq!(enabled.elastic_classes.unwrap().total_slots(), 8);
        assert!(config(Some("true")).is_err());
    }

    #[test]
    fn slots_need_the_run_cap() {
        let config = |max_runs: Option<&str>| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/unused".into()),
                "QED_SLOT_ENVIRONMENTS" => Some("lean-4.29".into()),
                "QED_SLOT_SHARE" => Some("1".into()),
                "QED_MAX_RUNS" => max_runs.map(str::to_owned),
                _ => None,
            })
        };
        let refused = config(None).expect_err("slots without QED_MAX_RUNS start");
        assert!(
            format!("{refused:#}").contains("QED_MAX_RUNS"),
            "{refused:#}"
        );
        assert!(config(Some("")).is_err(), "an empty cap is an unset one");
        let on = config(Some("4")).unwrap();
        assert!(on.slots.on());
        assert_eq!(on.max_runs, Some(4));
    }

    #[test]
    fn environment_image_configuration_requires_safe_ids_and_pins() {
        let image = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
        let valid = format!("v4.33.1-fc-9097e2f9={image}");
        assert_eq!(
            parse_environment_images(&valid).unwrap()["v4.33.1-fc-9097e2f9"],
            image
        );
        assert!(parse_environment_images("").unwrap().is_empty());
        for invalid in [
            format!("../env={image}"),
            format!("a/b={image}"),
            format!("a..b={image}"),
            format!("a={image},a={image}"),
            "a=ghcr.io/stubbi/qed-env:latest".into(),
            format!("a=ghcr.io/other/qed-env@sha256:{}", "a".repeat(64)),
        ] {
            assert!(parse_environment_images(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn mounted_library_inherits_current_kernel_policy_and_exact_lean_build() -> anyhow::Result<()> {
        for (core_json, library_profile) in [
            (
                include_str!("../../../deploy/verify/environments/env-v4.36.0-core.json"),
                "v4.36-six",
            ),
            (
                include_str!("../../../deploy/verify/environments/env-v4.33.1-core.json"),
                "v4.33-module-replay+v4.36-advisory",
            ),
        ] {
            mounted_library(core_json, library_profile)?;
        }
        Ok(())
    }

    fn mounted_library(core_json: &str, library_profile: &str) -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let id = "v4.36.0-library";
        let root = temp.path().join(id);
        std::fs::create_dir_all(root.join("lib"))?;
        std::fs::create_dir_all(root.join("packages"))?;
        // The module-root scan uses the primary toolchain library as well.
        let tc = temp.path().join("lean");
        let tc_lib = tc.join("lib/lean");
        std::fs::create_dir_all(&tc_lib)?;
        std::fs::write(root.join("lib/Example.olean"), b"fixture")?;
        let mut core: Environment = serde_json::from_str(core_json)?;
        core.toolchain_dir = tc;
        let reference = Reference {
            toolchain: core.toolchain.clone(),
            lean_githash: "a".repeat(40),
            export_sha256: "test".into(),
            constants: BTreeMap::new(),
        };
        let (_, profile) = core.library_profile()?;
        let mut envs = Environments {
            by_id: BTreeMap::from([(core.id.clone(), (core.clone(), reference, "ref".into()))]),
        };
        let mut descriptor = serde_json::json!({
            "schema": "qed.library/v1", "id": id, "toolchain": core.toolchain,
            "lean_githash": "a".repeat(40), "lean_path": ["lib"], "packages_dir": "packages",
            "packages": {"example": "b".repeat(40)}
        });
        let p = root.join("library.json");
        let pins = BTreeMap::from([(
            id.to_string(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "c".repeat(64)),
        )]);
        std::fs::write(&p, serde_json::to_vec(&descriptor)?)?;
        envs.load_images_at(temp.path(), &pins)?;
        let (loaded, _, _) = &envs.by_id[id];
        assert_eq!(loaded.kernels, profile);
        assert_eq!(loaded.kernel_profile, library_profile);
        assert!(loaded.kernels.iter().all(|k| k.input != KernelInput::Fresh));
        assert_eq!(loaded.images["environment"], pins[id]);
        assert!(loaded.provides("Example"));
        envs.by_id.remove(id);
        // Older descriptors list several disjoint library directories in Lake's order.
        std::fs::create_dir_all(root.join("other-lib/Other"))?;
        descriptor["lean_path"] = serde_json::json!(["lib", "other-lib"]);
        std::fs::write(&p, serde_json::to_vec(&descriptor)?)?;
        envs.load_images_at(temp.path(), &pins)?;
        let (loaded, _, _) = &envs.by_id[id];
        assert!(loaded.provides("Example") && loaded.provides("Other"));
        assert_eq!(
            loaded.lean_path(&[], &[]),
            format!(
                "{}:{}:{}",
                tc_lib.display(),
                root.join("lib").display(),
                root.join("other-lib").display()
            )
        );
        envs.by_id.remove(id);
        descriptor["lean_githash"] = "d".repeat(40).into();
        std::fs::write(&p, serde_json::to_vec(&descriptor)?)?;
        assert!(envs.load_images_at(temp.path(), &pins).is_err());
        descriptor["lean_githash"] = "a".repeat(40).into();
        descriptor["lean_path"] = serde_json::json!(["../lean/lib/lean"]);
        std::fs::write(&p, serde_json::to_vec(&descriptor)?)?;
        assert!(envs.load_images_at(temp.path(), &pins).is_err());
        // ADR 0032: a module root in two library directories, or the toolchain's, is refused.
        for (dir, entry) in [("lib2", "Example"), ("lib3", "Init.olean")] {
            std::fs::create_dir_all(root.join(dir))?;
            if entry.ends_with(".olean") {
                std::fs::create_dir_all(tc_lib.join("Init"))?;
                std::fs::write(root.join(dir).join(entry), b"fixture")?;
            } else {
                std::fs::create_dir_all(root.join(dir).join(entry))?;
            }
            descriptor["lean_path"] = serde_json::json!(["lib", dir]);
            std::fs::write(&p, serde_json::to_vec(&descriptor)?)?;
            let err = envs.load_images_at(temp.path(), &pins).unwrap_err();
            assert!(err.to_string().contains("is in"), "{err}");
        }
        Ok(())
    }

    #[test]
    fn shared_replay_is_off_by_default_and_canaries_match_exact_inputs_and_library()
    -> anyhow::Result<()> {
        use qed_verify::spec::{PairSpec, ProjectSpec, Spec};
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        env.id = "qualification-env".into();
        let digest = "a".repeat(64);
        env.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{digest}"),
        );
        let p: PairSpec = serde_json::from_value(serde_json::json!({
            "source": "requests", "external_id": "request-one",
            "challenge": [{"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"}],
            "solution": {"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target": "T", "target_module": "Statement", "candidates": ["S"]
        }))?;
        let spec = Spec::Pair(p.clone());
        let fingerprint = p.replay_input_sha256()?;
        let config = |setting: Option<&str>| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => setting,
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(!config(None)?.shared_module_replay.allows(&env, &spec));
        assert!(
            !config(Some("off"))?
                .shared_module_replay
                .allows(&env, &spec)
        );
        assert!(
            config(Some("all"))?
                .shared_module_replay
                .allows(&env, &spec)
        );
        let canary = format!("canary:{}:{digest}:{fingerprint}", env.id);
        let policy = config(Some(&canary))?.shared_module_replay;
        assert!(policy.allows(&env, &spec));
        let memory = |setting: &str, tier: Option<&str>, executor: &str| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(setting),
                    "QED_REPLAY_MEMORY_CANARY" => tier,
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(!memory(&canary, None, "kube")?.allows_replay_memory_canary(&env, &spec));
        let codec = |policy: &str, trial: Option<&str>, executor: &str, global: Option<&str>| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(policy),
                    "QED_STAGE_CODEC_CANARY" => trial,
                    "QED_STAGE_CODEC" => global,
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(!codec(&canary, None, "kube", None)?.allows_stage_codec_canary(&env, &spec));
        for global in [None, Some("raw")] {
            assert!(
                codec(&canary, Some("gzip1"), "kube", global)?
                    .allows_stage_codec_canary(&env, &spec)
            );
        }
        for policy in ["off", "all"] {
            assert!(codec(policy, Some("gzip1"), "kube", None).is_err());
        }
        assert!(codec(&canary, Some("gzip1"), "local", None).is_err());
        assert!(codec(&canary, Some("gzip1"), "kube", Some("gzip1")).is_err());
        assert!(codec(&canary, Some("gzip1"), "kube", Some("other")).is_err());
        assert!(codec(&canary, Some("raw"), "kube", None).is_err());
        let codec_policy = codec(&canary, Some("gzip1"), "kube", None)?;
        let mut repeat = p.clone();
        repeat.external_id = "same pair, different request".into();
        assert!(codec_policy.allows_stage_codec_canary(&env, &Spec::Pair(repeat)));
        let mut changed = p.clone();
        changed.solution.text.push(' ');
        assert!(!codec_policy.allows_stage_codec_canary(&env, &Spec::Pair(changed)));
        let mut changed_env = env.clone();
        changed_env.id.push_str("-other");
        assert!(!codec_policy.allows_stage_codec_canary(&changed_env, &spec));
        changed_env.id = env.id.clone();
        changed_env.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        assert!(!codec_policy.allows_stage_codec_canary(&changed_env, &spec));
        let unrelated_project = Spec::Project(ProjectSpec {
            source: "requests".into(),
            external_id: "project".into(),
            repo: "https://github.com/example/project".into(),
            commit: "a".repeat(40),
            path: None,
            comparators: vec![],
        });
        assert!(!codec_policy.allows_stage_codec_canary(&env, &unrelated_project));
        let verify = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "c".repeat(64));
        let derive = |policy: &str, trial: Option<&str>, executor: &str, image: &str| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(policy),
                    "QED_COMPARATOR_DERIVE_CANARY" => trial,
                    "QED_VERIFY_IMAGE" => Some(image),
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        env.images.insert("verify".into(), verify.clone());
        // Qualify only an advisory comparator.
        let mut advisory = env.clone();
        advisory
            .comparator
            .as_mut()
            .expect("fixture has a comparator")
            .counts = false;
        let disabled = derive(&canary, None, "kube", &verify)?;
        assert!(!disabled.allows_comparator_derive_canary(&advisory, &spec));
        let selected = derive(&canary, Some(&verify), "kube", &verify)?;
        assert!(selected.allows_comparator_derive_canary(&advisory, &spec));
        let mut required = advisory.clone();
        required.comparator.as_mut().unwrap().counts = true;
        assert!(!selected.allows_comparator_derive_canary(&required, &spec));
        assert!(!selected.allows_comparator_derive_canary(&changed_env, &spec));
        assert!(!selected.allows_comparator_derive_canary(&advisory, &unrelated_project));
        let mut different = p.clone();
        different.solution.text.push(' ');
        assert!(!selected.allows_comparator_derive_canary(&advisory, &Spec::Pair(different)));
        let mut wrong_verify = advisory.clone();
        wrong_verify.images.insert("verify".into(), "other".into());
        assert!(!selected.allows_comparator_derive_canary(&wrong_verify, &spec));
        for policy in ["off", "all"] {
            assert!(derive(policy, Some(&verify), "kube", &verify).is_err());
        }
        assert!(derive(&canary, Some(&verify), "local", &verify).is_err());
        let newer = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "d".repeat(64));
        let moved = derive(&canary, Some(&verify), "kube", &newer)?;
        let mut newer_env = advisory.clone();
        newer_env.images.insert("verify".into(), newer);
        assert!(!moved.allows_comparator_derive_canary(&newer_env, &spec));
        assert!(derive(&canary, Some("latest"), "kube", "latest").is_err());
        let warm = |policy: &str, trial: Option<&str>, executor: &str| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(policy),
                    "QED_WARM_PLACEMENT_CANARY" => trial,
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(!warm(&canary, None, "kube")?.allows_warm_placement_canary(&env, &spec));
        let warm_policy = warm(&canary, Some("on"), "kube")?;
        assert!(warm_policy.allows_warm_placement_canary(&env, &spec));
        for policy in ["off", "all"] {
            assert!(warm(policy, Some("on"), "kube").is_err());
        }
        assert!(warm(&canary, Some("on"), "local").is_err());
        assert!(warm(&canary, Some("all"), "kube").is_err());
        let mut changed = p.clone();
        changed.solution.text.push(' ');
        assert!(!warm_policy.allows_warm_placement_canary(&env, &Spec::Pair(changed)));
        assert!(!warm_policy.allows_warm_placement_canary(&changed_env, &spec));
        assert!(!warm_policy.allows_warm_placement_canary(&env, &unrelated_project));
        // The two trials compose without sharing their qualification or fallback policy.
        let both = Config::from_env_values(|name| {
            match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed"),
                "QED_EXECUTOR" => Some("kube"),
                "QED_SHARED_MODULE_REPLAY" => Some(canary.as_str()),
                "QED_WARM_PLACEMENT_CANARY" => Some("on"),
                "QED_COMPARATOR_DERIVE_CANARY" => Some(verify.as_str()),
                "QED_VERIFY_IMAGE" => Some(verify.as_str()),
                _ => None,
            }
            .map(str::to_owned)
        })?;
        assert!(both.allows_comparator_derive_canary(&advisory, &spec));
        assert!(both.allows_warm_placement_canary(&advisory, &spec));
        assert!(!both.allows_comparator_derive_canary(&newer_env, &spec));
        assert!(both.allows_warm_placement_canary(&newer_env, &spec));
        assert!(!both.allows_comparator_derive_canary(&changed_env, &spec));
        assert!(!both.allows_warm_placement_canary(&changed_env, &spec));
        let reader = |policy: &str, trial: Option<&str>, executor: &str| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(policy),
                    "QED_PAIR_READERS_PRESTAGE_CANARY" => trial,
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(
            !reader(&canary, None, "kube")?.allows_pair_readers_prestage_canary(&advisory, &spec)
        );
        let selected = reader(&canary, Some("on"), "kube")?;
        assert!(selected.allows_pair_readers_prestage_canary(&advisory, &spec));
        assert!(!selected.allows_pair_readers_prestage_canary(&required, &spec));
        let mut counted_export = advisory.clone();
        counted_export
            .kernels
            .iter_mut()
            .find(|k| k.input == qed_verify::env::KernelInput::Export)
            .unwrap()
            .counts = true;
        assert!(!selected.allows_pair_readers_prestage_canary(&counted_export, &spec));
        assert!(!selected.allows_pair_readers_prestage_canary(&changed_env, &spec));
        assert!(!selected.allows_pair_readers_prestage_canary(&advisory, &unrelated_project));
        let mut changed = p.clone();
        changed.solution.text.push(' ');
        assert!(!selected.allows_pair_readers_prestage_canary(&advisory, &Spec::Pair(changed)));
        for policy in ["off", "all"] {
            assert!(reader(policy, Some("on"), "kube").is_err());
        }
        assert!(reader(&canary, Some("on"), "local").is_err());
        assert!(reader(&canary, Some("all"), "kube").is_err());
        let fast_poll = |policy: &str, trial: Option<&str>, executor: &str| {
            Config::from_env_values(|name| {
                match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed"),
                    "QED_SHARED_MODULE_REPLAY" => Some(policy),
                    "QED_FAST_TERMINAL_POLL_CANARY" => trial,
                    "QED_EXECUTOR" => Some(executor),
                    _ => None,
                }
                .map(str::to_owned)
            })
        };
        assert!(!fast_poll(&canary, None, "kube")?.allows_fast_terminal_poll_canary(&env, &spec));
        let poll = fast_poll(&canary, Some("on"), "kube")?;
        assert!(poll.allows_fast_terminal_poll_canary(&env, &spec));
        assert!(!poll.allows_fast_terminal_poll_canary(&changed_env, &spec));
        assert!(!poll.allows_fast_terminal_poll_canary(&env, &unrelated_project));
        let mut changed = p.clone();
        changed.solution.text.push(' ');
        assert!(!poll.allows_fast_terminal_poll_canary(&env, &Spec::Pair(changed)));
        for policy in ["off", "all"] {
            assert!(fast_poll(policy, Some("on"), "kube").is_err());
        }
        assert!(fast_poll(&canary, Some("on"), "local").is_err());
        assert!(fast_poll(&canary, Some("all"), "kube").is_err());
        let seed =
            |trial: Option<&str>, reader: Option<&str>, qualifier: Option<&str>, image: &str| {
                Config::from_env_values(|name| {
                    match name {
                        "DATABASE_URL" => Some("postgresql://localhost/qed"),
                        "QED_SHARED_MODULE_REPLAY" => Some(canary.as_str()),
                        "QED_EXECUTOR" => Some("kube"),
                        "QED_EARLY_READER_SEED_CANARY" => trial,
                        "QED_PAIR_READERS_PRESTAGE_CANARY" => reader,
                        "QED_COMPARATOR_DERIVE_CANARY" => qualifier,
                        "QED_VERIFY_IMAGE" => Some(image),
                        _ => None,
                    }
                    .map(str::to_owned)
                })
            };
        assert!(
            !seed(None, Some("on"), Some(&verify), &verify)?
                .allows_early_reader_seed_canary(&advisory, &spec)
        );
        let seeded = seed(Some("on"), Some("on"), Some(&verify), &verify)?;
        assert!(seeded.allows_early_reader_seed_canary(&advisory, &spec));
        assert!(!seeded.allows_early_reader_seed_canary(&required, &spec));
        assert!(!seeded.allows_early_reader_seed_canary(&changed_env, &spec));
        assert!(!seeded.allows_early_reader_seed_canary(&newer_env, &spec));
        assert!(!seeded.allows_early_reader_seed_canary(&advisory, &unrelated_project));
        assert!(seed(Some("on"), None, Some(&verify), &verify).is_err());
        assert!(seed(Some("on"), Some("on"), None, &verify).is_err());
        let tier = memory(&canary, Some("5Gi"), "kube")?;
        assert!(tier.allows_replay_memory_canary(&env, &spec));
        for policy in ["off", "all"] {
            assert!(memory(policy, Some("5Gi"), "kube").is_err());
        }
        assert!(memory(&canary, Some("5Gi"), "local").is_err());
        for limit in ["4Gi", "10Gi", "all"] {
            assert!(memory(&canary, Some(limit), "kube").is_err());
        }
        let mut changed = p.clone();
        changed.solution.text.push(' ');
        assert!(!tier.allows_replay_memory_canary(&env, &Spec::Pair(changed)));
        let mut changed_env = env.clone();
        changed_env.images.remove("environment");
        assert!(!tier.allows_replay_memory_canary(&changed_env, &spec));
        let mut repeat = p.clone();
        repeat.external_id = "request-two".into();
        assert!(policy.allows(&env, &Spec::Pair(repeat)));
        let mut other = p.clone();
        other.solution.text.push(' ');
        assert!(!policy.allows(&env, &Spec::Pair(other)));
        let mut other = p.clone();
        other.target = "S".into();
        assert!(!policy.allows(&env, &Spec::Pair(other)));
        let mut other_env = env.clone();
        other_env.id = "other-env".into();
        assert!(!policy.allows(&other_env, &spec));
        let mut other_env = env.clone();
        other_env.images.remove("environment");
        assert!(!policy.allows(&other_env, &spec));
        other_env.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        assert!(!policy.allows(&other_env, &spec));
        assert!(!policy.allows(
            &env,
            &Spec::Project(ProjectSpec {
                source: "requests".into(),
                external_id: "other".into(),
                repo: "https://github.com/example/project".into(),
                commit: "a".repeat(40),
                path: None,
                comparators: vec![]
            })
        ));
        for malformed in [
            "true",
            "shared",
            "canary:*",
            "canary:qualification-env:a:b",
            "canary:qed/other:",
        ] {
            assert!(config(Some(malformed)).is_err(), "{malformed}");
        }
        Ok(())
    }

    /// The fast path settings of production, in the order `selected` reports them.
    fn selected(config: &Config, env: &Environment, spec: &Spec) -> [bool; 8] {
        [
            config.shared_module_replay.allows(env, spec),
            config.allows_replay_memory_canary(env, spec),
            config.allows_stage_codec_canary(env, spec),
            config.allows_comparator_derive_canary(env, spec),
            config.allows_warm_placement_canary(env, spec),
            config.allows_pair_readers_prestage_canary(env, spec),
            config.allows_fast_terminal_poll_canary(env, spec),
            config.allows_early_reader_seed_canary(env, spec),
        ]
    }

    #[test]
    fn environment_scope_selects_every_pair_of_the_exact_library_image_and_nothing_else()
    -> anyhow::Result<()> {
        use qed_verify::spec::{PairSpec, PairStyle, ProjectSpec};
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        env.id = "v4.33.1-fc-9097e2f9".into();
        let digest = "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef";
        let library = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        env.images.insert("environment".into(), library.clone());
        let verify = format!(
            "ghcr.io/stubbi/qed-verify:main-20261209223111-cdfdd99@sha256:{}",
            "e".repeat(64)
        );
        env.images.insert("verify".into(), verify.clone());
        env.comparator
            .as_mut()
            .expect("fixture has a comparator")
            .counts = false;
        let base: PairSpec = serde_json::from_value(serde_json::json!({
            "source": "requests", "external_id": "item-0",
            "challenge": [{"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"}],
            "solution": {"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target": "T", "target_module": "Statement", "candidates": ["S"]
        }))?;
        let mut pairs = vec![base.clone()];
        let mut other = base.clone();
        other.solution.text.push_str("\ntheorem S2 : True := T");
        pairs.push(other);
        let mut other = base.clone();
        other.challenge[0].text = "theorem T : 1 = 1 := rfl".into();
        other.external_id = "item-2".into();
        pairs.push(other);
        let pairs: Vec<Spec> = pairs.into_iter().map(Spec::Pair).collect();
        let selector = format!("env:{}:{digest}", env.id);
        let admitted = format!("{}={library}", env.id);
        let config = |shared: &str, derive: Option<&str>, images: &str| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                "QED_EXECUTOR" => Some("kube".into()),
                "QED_ENVIRONMENT_IMAGES" => Some(images.into()),
                "QED_VERIFY_IMAGE" => Some(verify.clone()),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                "QED_REPLAY_MEMORY_CANARY" => Some("5Gi".into()),
                "QED_STAGE_CODEC_CANARY" => Some("gzip1".into()),
                "QED_COMPARATOR_DERIVE_CANARY" => derive.map(str::to_owned),
                "QED_WARM_PLACEMENT_CANARY" => Some("on".into()),
                "QED_PAIR_READERS_PRESTAGE_CANARY" => Some("on".into()),
                "QED_FAST_TERMINAL_POLL_CANARY" => Some("on".into()),
                "QED_EARLY_READER_SEED_CANARY" => derive.map(|_| "on".into()),
                _ => None,
            })
        };
        let scoped = config(&selector, Some(&verify), &admitted)?;
        assert_eq!(
            scoped.shared_module_replay,
            SharedModuleReplay::Environment {
                environment: env.id.clone(),
                library_image: library.clone(),
            }
        );
        for spec in &pairs {
            assert_eq!(selected(&scoped, &env, spec), [true; 8]);
        }
        // The pair-shape conditions of each setting still apply inside the scope.
        let Spec::Pair(mut same_name) = pairs[0].clone() else {
            unreachable!()
        };
        same_name.style = PairStyle::SameName;
        assert_eq!(
            selected(&scoped, &env, &Spec::Pair(same_name)),
            [true, true, true, false, true, false, true, false]
        );

        // Anything outside the exact environment image keeps the ordinary path.
        let mut outside = Vec::new();
        let mut other = env.clone();
        other.id = "v4.33.1-fc-other".into();
        outside.push(other);
        let mut other = env.clone();
        other.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        outside.push(other);
        let mut other = env.clone();
        other.images.remove("environment");
        outside.push(other);
        let mut core = env.clone();
        core.id = "v4.33.1-core".into();
        core.images.remove("environment");
        outside.push(core);
        for other in &outside {
            for spec in &pairs {
                assert_eq!(selected(&scoped, other, spec), [false; 8], "{}", other.id);
            }
        }
        let project = Spec::Project(ProjectSpec {
            source: "requests".into(),
            external_id: "project".into(),
            repo: "https://github.com/example/project".into(),
            commit: "a".repeat(40),
            path: None,
            comparators: vec![],
        });
        assert_eq!(selected(&scoped, &env, &project), [false; 8]);

        // Unset, every pair keeps the ordinary path; the exact pair form still selects one pair.
        let unset = Config::from_env_values(|name| {
            (name == "DATABASE_URL").then(|| "postgresql://localhost/qed".into())
        })?;
        assert_eq!(unset.shared_module_replay, SharedModuleReplay::Off);
        for spec in &pairs {
            assert_eq!(selected(&unset, &env, spec), [false; 8]);
        }
        let Spec::Pair(first) = &pairs[0] else {
            unreachable!()
        };
        let exact = format!(
            "canary:{}:{digest}:{}",
            env.id,
            first.replay_input_sha256()?
        );
        let exact = config(&exact, Some(&verify), &admitted)?;
        assert_eq!(selected(&exact, &env, &pairs[0]), [true; 8]);
        for spec in &pairs[1..] {
            assert_eq!(selected(&exact, &env, spec), [false; 8]);
        }

        // A bare `all` stays refused for every setting that depends on the selector.
        assert!(config("all", Some(&verify), &admitted).is_err());
        for (setting, value) in [
            ("QED_REPLAY_MEMORY_CANARY", "all"),
            ("QED_STAGE_CODEC_CANARY", "all"),
            ("QED_COMPARATOR_DERIVE_CANARY", "all"),
            ("QED_WARM_PLACEMENT_CANARY", "all"),
            ("QED_PAIR_READERS_PRESTAGE_CANARY", "all"),
            ("QED_FAST_TERMINAL_POLL_CANARY", "all"),
            ("QED_EARLY_READER_SEED_CANARY", "all"),
        ] {
            for shared in [selector.as_str(), "all"] {
                let refused = Config::from_env_values(|name| match name {
                    "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                    "QED_EXECUTOR" => Some("kube".into()),
                    "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                    n if n == setting => Some(value.into()),
                    _ => None,
                });
                assert!(refused.is_err(), "{setting}={value} with {shared}");
            }
        }
        // The dependent settings stay Kubernetes-only.
        let local = Config::from_env_values(|name| match name {
            "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
            "QED_EXECUTOR" => Some("local".into()),
            "QED_SHARED_MODULE_REPLAY" => Some(selector.clone()),
            "QED_FAST_TERMINAL_POLL_CANARY" => Some("on".into()),
            _ => None,
        });
        assert!(local.is_err());

        for malformed in [
            "env:".to_string(),
            format!("env:{}", env.id),
            format!("env:{}:", env.id),
            format!("env:{}:abc", env.id),
            format!("env:{}:{}", env.id, digest.to_ascii_uppercase()),
            format!("env:{}:sha256:{digest}", env.id),
            format!("env:{}:{digest}:{}", env.id, "c".repeat(64)),
            format!("env:{digest}"),
            format!("env:../x:{digest}"),
            format!("env:*:{digest}"),
            format!("environment:{}:{digest}", env.id),
        ] {
            assert!(
                SharedModuleReplay::parse(&malformed).is_err(),
                "{malformed}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_canary_list_bounds_every_fast_path_setting_to_exactly_its_pairs() -> anyhow::Result<()> {
        use qed_verify::spec::PairSpec;
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        env.id = "v4.33.1-fc-9097e2f9".into();
        let digest = "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef";
        let library = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        env.images.insert("environment".into(), library.clone());
        let verify = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "e".repeat(64));
        env.images.insert("verify".into(), verify.clone());
        env.comparator
            .as_mut()
            .expect("fixture has a comparator")
            .counts = false;
        let base: PairSpec = serde_json::from_value(serde_json::json!({
            "source": "requests", "external_id": "item-0",
            "challenge": [{"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"}],
            "solution": {"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target": "T", "target_module": "Statement", "candidates": ["S"]
        }))?;
        let pairs: Vec<PairSpec> = (0..3)
            .map(|n| {
                let mut p = base.clone();
                p.solution
                    .text
                    .push_str(&format!("\ntheorem S{n} : True := T"));
                p
            })
            .collect();
        let fingerprints = pairs
            .iter()
            .map(PairSpec::replay_input_sha256)
            .collect::<Result<Vec<_>, _>>()?;
        let config = |shared: &str| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                "QED_EXECUTOR" => Some("kube".into()),
                "QED_ENVIRONMENT_IMAGES" => Some(format!("{}={library}", env.id)),
                "QED_VERIFY_IMAGE" => Some(verify.clone()),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                "QED_REPLAY_MEMORY_CANARY" => Some("5Gi".into()),
                "QED_STAGE_CODEC_CANARY" => Some("gzip1".into()),
                "QED_COMPARATOR_DERIVE_CANARY" => Some(verify.clone()),
                "QED_WARM_PLACEMENT_CANARY" => Some("on".into()),
                "QED_PAIR_READERS_PRESTAGE_CANARY" => Some("on".into()),
                "QED_FAST_TERMINAL_POLL_CANARY" => Some("on".into()),
                "QED_EARLY_READER_SEED_CANARY" => Some("on".into()),
                _ => None,
            })
        };
        let prefix = format!("canary:{}:{digest}:", env.id);
        // A cohort of the first and the last pair: they get every setting, the middle one none.
        let cohort = config(&format!("{prefix}{},{}", fingerprints[0], fingerprints[2]))?;
        assert_eq!(
            selected(&cohort, &env, &Spec::Pair(pairs[0].clone())),
            [true; 8]
        );
        assert_eq!(
            selected(&cohort, &env, &Spec::Pair(pairs[1].clone())),
            [false; 8]
        );
        assert_eq!(
            selected(&cohort, &env, &Spec::Pair(pairs[2].clone())),
            [true; 8]
        );
        // Another request for a listed pair is the same pair.
        let mut repeat = pairs[2].clone();
        repeat.external_id = "item-2-again".into();
        assert_eq!(selected(&cohort, &env, &Spec::Pair(repeat)), [true; 8]);
        let mut other = env.clone();
        other.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        assert_eq!(
            selected(&cohort, &other, &Spec::Pair(pairs[0].clone())),
            [false; 8]
        );
        assert!(cohort.inactive_fast_path_settings().is_empty());
        assert_eq!(
            cohort.warm_library(),
            Some((env.id.clone(), library.clone()))
        );
        // Spaces and line breaks around the commas, as a folded YAML value leaves them, read the same.
        let folded = config(&format!(
            "{prefix}{},\n  {} ",
            fingerprints[0], fingerprints[2]
        ))?;
        assert_eq!(folded.shared_module_replay, cohort.shared_module_replay);
        // One fingerprint is the exact pair of ADR 0026, as before.
        let one = config(&format!("{prefix}{}", fingerprints[1]))?;
        for (n, pair) in pairs.iter().enumerate() {
            assert_eq!(selected(&one, &env, &Spec::Pair(pair.clone())), [n == 1; 8]);
        }
        // The list is bounded, exact and free of repeats.
        let hex = |n: usize| format!("{n:064x}");
        let most = (0..SharedModuleReplay::MAX_CANARY_PAIRS)
            .map(hex)
            .collect::<Vec<_>>();
        let SharedModuleReplay::Canary {
            pair_inputs_sha256, ..
        } = SharedModuleReplay::parse(&format!("{prefix}{}", most.join(",")))?
        else {
            panic!("a canary list parses as a canary");
        };
        assert_eq!(
            pair_inputs_sha256.len(),
            SharedModuleReplay::MAX_CANARY_PAIRS
        );
        let too_many = format!(
            "{prefix}{},{}",
            most.join(","),
            hex(SharedModuleReplay::MAX_CANARY_PAIRS)
        );
        for malformed in [
            too_many,
            format!("{prefix}{0},{0}", fingerprints[0]),
            format!("{prefix}{},", fingerprints[0]),
            format!("{prefix},{}", fingerprints[0]),
            format!("{prefix}{},,{}", fingerprints[0], fingerprints[1]),
            format!("{prefix}{};{}", fingerprints[0], fingerprints[1]),
            format!(
                "{prefix}{},{}",
                fingerprints[0],
                fingerprints[1].to_ascii_uppercase()
            ),
            format!("{prefix}{},{}", fingerprints[0], &fingerprints[1][1..]),
            format!("{prefix}{},*", fingerprints[0]),
            prefix.clone(),
        ] {
            assert!(
                SharedModuleReplay::parse(&malformed).is_err(),
                "{malformed}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_configured_fast_path_setting_that_applies_to_no_run_is_reported() -> anyhow::Result<()> {
        let id = "v4.33.1-fc-9097e2f9";
        let digest = "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef";
        let library = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        let current = format!(
            "ghcr.io/stubbi/qed-verify:main-20261209223111-cdfdd99@sha256:{}",
            "e".repeat(64)
        );
        let stale = format!(
            "ghcr.io/stubbi/qed-verify:main-20261208140100-84663aa@sha256:{}",
            "b".repeat(64)
        );
        let config = |shared: &str, derive: Option<&str>, images: &str, seed: bool| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                "QED_EXECUTOR" => Some("kube".into()),
                "QED_ENVIRONMENT_IMAGES" => Some(images.into()),
                "QED_VERIFY_IMAGE" => Some(current.clone()),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                "QED_REPLAY_MEMORY_CANARY" => Some("5Gi".into()),
                "QED_COMPARATOR_DERIVE_CANARY" => derive.map(str::to_owned),
                "QED_PAIR_READERS_PRESTAGE_CANARY" => Some("on".into()),
                "QED_EARLY_READER_SEED_CANARY" => seed.then(|| "on".into()),
                _ => None,
            })
        };
        let admitted = format!("{id}={library}");
        let selectors = [
            format!("env:{id}:{digest}"),
            format!("canary:{id}:{digest}:{}", "c".repeat(64)),
        ];
        for selector in &selectors {
            assert!(
                config(selector, Some(&current), &admitted, true)?
                    .inactive_fast_path_settings()
                    .is_empty()
            );
            assert!(
                config(selector, None, &admitted, false)?
                    .inactive_fast_path_settings()
                    .is_empty()
            );
            // The production state from 8 to 13 Dec: the verifier pin moved and the setting did not.
            assert_eq!(
                config(selector, Some(&stale), &admitted, true)?.inactive_fast_path_settings(),
                [
                    InactiveSetting::new("QED_COMPARATOR_DERIVE_CANARY", "verifier_mismatch"),
                    InactiveSetting::new(
                        "QED_EARLY_READER_SEED_CANARY",
                        "comparator_derive_inactive"
                    ),
                ]
            );
            assert_eq!(
                config(selector, Some(&stale), &admitted, false)?.inactive_fast_path_settings(),
                [InactiveSetting::new(
                    "QED_COMPARATOR_DERIVE_CANARY",
                    "verifier_mismatch"
                )]
            );
            // The library pin moved and the selector did not, or was never admitted.
            for images in [
                format!("{id}=ghcr.io/stubbi/qed-env@sha256:{}", "d".repeat(64)),
                format!("v4.33.1-fc-other={library}"),
                String::new(),
            ] {
                assert_eq!(
                    config(selector, Some(&current), &images, true)?.inactive_fast_path_settings(),
                    [
                        InactiveSetting::new("QED_SHARED_MODULE_REPLAY", "library_not_admitted"),
                        InactiveSetting::new(
                            "QED_REPLAY_MEMORY_CANARY",
                            "replay_selector_inactive"
                        ),
                        InactiveSetting::new(
                            "QED_COMPARATOR_DERIVE_CANARY",
                            "replay_selector_inactive"
                        ),
                        InactiveSetting::new(
                            "QED_PAIR_READERS_PRESTAGE_CANARY",
                            "replay_selector_inactive"
                        ),
                        InactiveSetting::new(
                            "QED_EARLY_READER_SEED_CANARY",
                            "replay_selector_inactive"
                        ),
                    ],
                    "{images}"
                );
            }
        }
        // Off and `all` name no library, so nothing they name can be stale.
        for shared in ["off", "all"] {
            let plain = Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                _ => None,
            })?;
            assert!(plain.inactive_fast_path_settings().is_empty());
        }
        Ok(())
    }

    #[test]
    fn warm_placement_prefers_the_library_of_the_replay_selector() -> anyhow::Result<()> {
        let id = "v4.33.1-fc-9097e2f9";
        let digest = "a".repeat(64);
        let library = format!("ghcr.io/stubbi/qed-env@sha256:{digest}");
        let config = |shared: &str, warm: bool| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".into()),
                "QED_EXECUTOR" => Some("kube".into()),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                "QED_WARM_PLACEMENT_CANARY" => warm.then(|| "on".into()),
                _ => None,
            })
        };
        let expected = Some((id.to_string(), library));
        for shared in [
            format!("env:{id}:{digest}"),
            format!("canary:{id}:{digest}:{}", "b".repeat(64)),
        ] {
            assert_eq!(config(&shared, true)?.warm_library(), expected);
            assert_eq!(config(&shared, false)?.warm_library(), None);
        }
        assert_eq!(config("off", false)?.warm_library(), None);
        assert_eq!(config("all", false)?.warm_library(), None);
        Ok(())
    }

    #[test]
    fn first_spread_allowlist_is_exact_bounded_and_independent() -> anyhow::Result<()> {
        use qed_verify::spec::PairSpec;
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        let digest = "a".repeat(64);
        env.id = "qualification-env".into();
        env.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{digest}"),
        );
        let pair: PairSpec = serde_json::from_value(serde_json::json!({
            "source":"requests","external_id":"one",
            "challenge":[{"module":"Statement","path":"Statement.lean","text":"theorem T : True := by trivial"}],
            "solution":{"module":"QedSubmission","path":"Proof.lean","text":"import Statement\ntheorem S : True := T"},
            "target":"T","target_module":"Statement","candidates":["S"]
        }))?;
        let pairs: Vec<_> = (0..4)
            .map(|n| {
                let mut p = pair.clone();
                p.solution.text.push_str(&" ".repeat(n));
                p
            })
            .collect();
        let keys: Vec<_> = pairs
            .iter()
            .map(|p| {
                p.replay_input_sha256()
                    .map(|sha| format!("{}:{digest}:{sha}", env.id))
            })
            .collect::<Result<_, _>>()?;
        let list = SpreadAllowlist::parse(&keys[..3].join(","))?;
        assert!(SpreadAllowlist::parse("")?.is_empty());
        assert!(SpreadAllowlist::parse("off")?.is_empty());
        for p in &pairs[..3] {
            assert!(list.allows(&env, &Spec::Pair(p.clone())));
        }
        assert!(!list.allows(&env, &Spec::Pair(pairs[3].clone())));
        let mut other = env.clone();
        other.id.push_str("-other");
        assert!(!list.allows(&other, &Spec::Pair(pair.clone())));
        other.id = env.id.clone();
        other.images.remove("environment");
        assert!(!list.allows(&other, &Spec::Pair(pair.clone())));
        other.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        assert!(!list.allows(&other, &Spec::Pair(pair.clone())));
        for bad in [
            "all".into(),
            keys.join(","),
            format!("{},{}", keys[0], keys[0]),
            format!("{},", keys[0]),
            keys[0].to_ascii_uppercase(),
            "bad/id:a:b".into(),
        ] {
            assert!(SpreadAllowlist::parse(&bad).is_err(), "{bad}");
        }
        let config = |placement: Option<&str>, shared: &str, executor: &str| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".to_string()),
                "QED_EXECUTOR" => Some(executor.into()),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY" => placement.map(str::to_owned),
                "QED_SHARED_MODULE_REPLAY" => Some(shared.into()),
                _ => None,
            })
        };
        assert!(
            config(None, "off", "kube")?
                .first_placement_spread
                .is_empty()
        );
        assert!(
            config(Some("off"), "all", "kube")?
                .first_placement_spread
                .is_empty()
        );
        let selected = config(Some(&keys[..3].join(",")), "off", "kube")?;
        assert_eq!(selected.shared_module_replay, SharedModuleReplay::Off);
        for pair in &pairs[..3] {
            assert!(
                selected
                    .first_placement_spread
                    .allows(&env, &Spec::Pair(pair.clone()))
            );
            assert!(
                !selected
                    .shared_module_replay
                    .allows(&env, &Spec::Pair(pair.clone()))
            );
        }
        assert!(
            config(Some(&keys[0]), "all", "kube")?
                .first_placement_spread
                .allows(&env, &Spec::Pair(pair))
        );
        assert!(config(Some(&keys[0]), "off", "local").is_err());
        Ok(())
    }

    #[test]
    fn first_spread_selects_only_the_exact_qualified_core_source() -> anyhow::Result<()> {
        use qed_verify::env::KernelInput;
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.36.0-core.json"
        ))?;
        let digest = "c6d1ebe95d9621fb40f359f02f52d70541361959ec3a2c814bc184073de4b995".to_string();
        let image = format!("ghcr.io/stubbi/qed-verify@sha256:{digest}");
        let release =
            format!("ghcr.io/stubbi/qed-verify:main-20261209034830-799bc92@sha256:{digest}");
        let source = |text: &str| -> anyhow::Result<Spec> {
            // Native revisions include the exact source and citation, in schema order.
            let source = format!(
                r#"{{"schema":"qed.source/v1","toolchain":"leanprover/lean4:v4.36.0","lean":{},"citation":null}}"#,
                serde_json::to_string(text)?
            );
            let revision = qed_core::sha256_hex(source.as_bytes());
            Ok(serde_json::from_value(serde_json::json!({
                "kind":"source", "revision":{"revision":revision,
                "source":serde_json::from_str::<serde_json::Value>(&source)?}
            }))?)
        };
        let specs = (0..4)
            .map(|n| source(&format!("theorem T{n} : True := by trivial")))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let keys = specs
            .iter()
            .map(|spec| {
                let Spec::Source(s) = spec else {
                    unreachable!()
                };
                format!("source-core:v4.36.0-core:{digest}:{}", s.revision.id())
            })
            .collect::<Vec<_>>();
        let list = SpreadAllowlist::parse(&keys[..3].join(","))?;
        assert!(!list.allows(&env, &specs[0])); // no immutable verifier pin
        env.images.insert("verify".into(), image);
        for spec in &specs[..3] {
            assert!(list.allows(&env, spec));
        }
        assert!(!list.allows(&env, &specs[3]));
        // Production's admitted environment records the full signed release tag and digest.
        env.images.insert("verify".into(), release.clone());
        for spec in &specs[..3] {
            assert!(list.allows(&env, spec));
        }
        for rejected in [
            format!("ghcr.io/other/qed-verify@sha256:{digest}"),
            "ghcr.io/stubbi/qed-verify:main-20261209034830-799bc92".into(),
            format!("ghcr.io/stubbi/qed-verify:latest@sha256:{digest}"),
            release.replace("20261209034830", "20269999034830"),
            release.replace("799bc92", "799BC92"),
            release.replace("799bc92", "799bc92-extra"),
            release.replace(&digest, &digest.to_ascii_uppercase()),
            release.replace(&digest, &"a".repeat(64)),
            format!("docker-pullable://{release}"),
            format!("{release}@sha256:{digest}"),
        ] {
            let mut invalid = env.clone();
            invalid.images.insert("verify".into(), rejected);
            assert!(!list.allows(&invalid, &specs[0]));
        }
        for off in ["", "off"] {
            assert!(!SpreadAllowlist::parse(off)?.allows(&env, &specs[0]));
        }
        let mut other = env.clone();
        other.id = "v4.36.0-other".into();
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.kernel_profile = "other".into();
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.toolchain = "leanprover/lean4:v4.33.1".into();
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.images.insert(
            "verify".into(),
            format!("ghcr.io/stubbi/qed-verify@sha256:{}", "d".repeat(64)),
        );
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.images.insert(
            "environment".into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", "b".repeat(64)),
        );
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.packages.insert("other".into(), "a".repeat(40));
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.lean_path.push(PathBuf::from("/library"));
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.packages_dir = Some(PathBuf::from("/library"));
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.kernels[0].input = KernelInput::Module;
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.kernels[0].counts = false;
        assert!(!list.allows(&other, &specs[0]));
        other = env.clone();
        other.kernels.pop();
        assert!(!list.allows(&other, &specs[0]));

        let pair_key = format!("qualification-env:{}:{}", "a".repeat(64), "b".repeat(64));
        // Never place the core source and pair trials in the same labelled cohort.
        assert!(SpreadAllowlist::parse(&format!("{pair_key},{}", keys[0])).is_err());
        assert!(SpreadAllowlist::parse(&format!("{},{pair_key}", keys[0])).is_err());
        assert!(!SpreadAllowlist::parse(&pair_key)?.allows(&env, &specs[0]));
        let project: Spec = serde_json::from_value(serde_json::json!({
            "kind":"project", "source":"requests", "external_id":"other",
            "repo":"https://github.com/example/project", "commit":"a".repeat(40),
            "path":null, "comparators":[]
        }))?;
        assert!(!list.allows(&env, &project));
        for malformed in [
            keys.join(","),
            format!("{pair_key},{}", keys[..3].join(",")),
            format!("{},{}", keys[0], keys[0]),
            format!("{},{}", keys[0], keys[1].replace(&digest, &"d".repeat(64))),
            keys[0].replace("v4.36.0-core", "v4.33.1-core"),
            keys[0].replace(&digest, &digest.to_ascii_uppercase()),
            keys[0].replace("source-core:", "other:"),
            format!("{}:extra", keys[0]),
        ] {
            assert!(SpreadAllowlist::parse(&malformed).is_err());
        }
        let config = |placement: &str, executor: &str| {
            Config::from_env_values(|name| match name {
                "DATABASE_URL" => Some("postgresql://localhost/qed".to_string()),
                "QED_EXECUTOR" => Some(executor.into()),
                "QED_FIRST_PLACEMENT_SPREAD_CANARY" => Some(placement.into()),
                _ => None,
            })
        };
        let selected = config(&keys[0], "kube")?;
        assert!(selected.first_placement_spread.allows(&env, &specs[0]));
        assert_eq!(selected.shared_module_replay, SharedModuleReplay::Off);
        assert!(!selected.fast_terminal_poll_canary);
        assert!(!selected.warm_placement_canary);
        assert!(config(&keys[0], "local").is_err());
        Ok(())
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
