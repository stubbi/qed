//! Checks of submitted declarations: the run kind `export` (ADR 0056, decisions 1, 4, 5, 6, 10 and
//! 12; docs/verification.md, "Checks of submitted exports").
//!
//! A client compiles its proof itself and sends Lean's export of what it compiled. QED builds
//! nothing. Its reader resolves every name against the pinned library image and the registry, and
//! its counted kernels check the new declarations, each in a sandbox of its own, used once. This
//! module holds what the site and the worker share about such a check: the request the intake
//! hands over ([`Request`]), the setting that turns the kind on per environment ([`Serving`],
//! `QED_EXPORT_CHECKS`), the defect gate ([`defects`]), the kernel-time rules of decision 4
//! ([`rules`]) and the account's budget arithmetic ([`budget`]). The database side is
//! `db::export_checks`; the worker runs a check in `qed_worker::check_run`.
//!
//! Nothing here is on unless `QED_EXPORT_CHECKS` names an environment, and it names none until
//! ADR 0056's Qualification gate passes (Work 10).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub mod budget;
pub mod defects;
pub mod reuse;
pub mod rules;

/// The kind of a run, a verification and a step plan of this path (`runs.kind`, `verifications.kind`).
pub const RUN_KIND: &str = "export";

/// The kind of the job that runs a check (`jobs.kind`). Only workers that serve this path claim
/// it, so today's job loops never see one.
pub const JOB_KIND: &str = "export_check";

/// The CPU every kernel of a check gets, counted and advisory, in the lane and on the batch path,
/// unless the request opted in under its account's budget (decision 4).
pub const KERNEL_CPU_SECS: u64 = 30;

/// The step limit: what a counted kernel may take on the batch path with the opt-in (decision 4).
pub const STEP_LIMIT_SECS: u64 = 1800;

/// How long a check over its account's cap waits as `queued` before it ends with
/// [`Code::InFlightCap`] (decision 1, chosen there).
pub const QUEUED_SECS: i64 = 60;

/// The cap on an account's checks in flight when its row sets none (decision 10, owner question 7).
pub const DEFAULT_IN_FLIGHT_CAP: i32 = 4;

/// The setting that names the environments this path serves: `QED_EXPORT_CHECKS`, a list of
/// environment ids separated by commas or white space. Unset or empty names none, which is the
/// default until the Qualification gate passes (ADR 0056, Work 10). The site refuses every
/// request of this kind in an environment it does not name, and the worker claims no check job
/// while it names none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Serving {
    environments: BTreeSet<String>,
    fc_trial: Option<BTreeSet<Uuid>>,
    fc_accounts: Option<Accounts>,
}

/// What every account may send for a direct check, as `QED_FC_ACCESS` says: which imports, and how
/// large. The site, the worker and the texts all read it here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Accounts {
    /// `accounts-init-v1`: small modules that import only `Init`.
    Init,
    /// `accounts-library-v1`: also modules whose one import is `Mathlib`.
    Library,
}

impl Accounts {
    fn parse(mode: &str) -> Option<Accounts> {
        match mode {
            "accounts-init-v1" => Some(Accounts::Init),
            "accounts-library-v1" => Some(Accounts::Library),
            _ => None,
        }
    }

    /// The library imports it takes, in the order Lean writes them. Each has a warm pair of
    /// kernels of its own that imported exactly these before the check came.
    pub fn import_sets(self) -> &'static [&'static [&'static str]] {
        match self {
            Accounts::Init => &[&["Init"]],
            Accounts::Library => &[&["Init"], &["Init", "Mathlib"]],
        }
    }

    /// Whether a module with these imports is taken. Lean can write a module twice (`Init` for a
    /// file that names it), which adds nothing.
    pub fn takes_imports<S: AsRef<str>>(self, imports: &[S]) -> bool {
        let mut once: Vec<&str> = Vec::new();
        for m in imports.iter().map(AsRef::as_ref) {
            if !once.contains(&m) {
                once.push(m);
            }
        }
        imports.len() <= 2 * once.len() && self.import_sets().contains(&once.as_slice())
    }

    /// The most bytes of an export.
    pub fn export_bytes(self) -> u64 {
        match self {
            Accounts::Init => 128 << 10,
            Accounts::Library => 8 << 20,
        }
    }

    /// The most bytes of the canonical form that QED's reader makes of it.
    pub fn canonical_bytes(self) -> u64 {
        match self {
            Accounts::Init => 1 << 20,
            Accounts::Library => 12 << 20,
        }
    }

    /// The most new declarations.
    pub fn declarations(self) -> u64 {
        match self {
            Accounts::Init => 16,
            Accounts::Library => 2048,
        }
    }

    /// The most bytes of source.
    pub fn source_bytes(self) -> usize {
        match self {
            Accounts::Init => 64 << 10,
            Accounts::Library => 256 << 10,
        }
    }

    /// Whether an export of this size with these imports is taken.
    pub fn takes_export<S: AsRef<str>>(self, bytes: u64, declarations: u64, imports: &[S]) -> bool {
        bytes <= self.export_bytes()
            && (1..=self.declarations()).contains(&declarations)
            && self.takes_imports(imports)
    }

    /// The modules it takes, in words, after "standalone Lean 4.33.1 modules that".
    pub fn imports_text(self) -> &'static str {
        match self {
            Accounts::Init => "import only Init",
            Accounts::Library => "import nothing or only Mathlib, by the one line import Mathlib",
        }
    }

    /// The sizes it takes, in words.
    pub fn sizes_text(self) -> &'static str {
        match self {
            Accounts::Init => "1 to 16 declarations, up to 128 KiB of export and 64 KiB of source",
            Accounts::Library => {
                "1 to 2,048 declarations, up to 8 MiB of export and 256 KiB of source"
            }
        }
    }
}

impl Serving {
    pub const VAR: &'static str = "QED_EXPORT_CHECKS";

    /// The setting's value, as the process's environment gives it. This is the one reader of
    /// `QED_EXPORT_CHECKS`: a value that is not UTF-8 stops the process at start instead of
    /// turning the path off.
    pub fn from_env() -> anyhow::Result<Serving> {
        Serving::from_var(std::env::var(Serving::VAR))?.fc_access(
            std::env::var("QED_FC_QUALIFICATION_OWNERS").ok().as_deref(),
            std::env::var("QED_FC_ACCESS").ok().as_deref(),
        )
    }

    /// [`Serving::from_env`] of what `std::env::var` returned.
    pub fn from_var(value: Result<String, std::env::VarError>) -> anyhow::Result<Serving> {
        match value {
            Ok(v) => Serving::parse(Some(&v)),
            Err(std::env::VarError::NotPresent) => Serving::parse(None),
            Err(std::env::VarError::NotUnicode(_)) => anyhow::bail!(
                "{} is not UTF-8: give environment ids such as v4.33.1-fc-9097e2f9, separated by \
                 commas, or leave it empty to serve none",
                Serving::VAR
            ),
        }
    }

    /// Parse the setting. An id must look like an environment id (`v4.33.1-fc-9097e2f9`), so that
    /// a typo such as `true` or `all` is an error at start, not a path that serves nothing.
    pub fn parse(value: Option<&str>) -> anyhow::Result<Serving> {
        let mut environments = BTreeSet::new();
        for id in value
            .unwrap_or("")
            .split(|c: char| c == ',' || c.is_whitespace())
            .filter(|s| !s.is_empty())
        {
            anyhow::ensure!(
                is_environment_id(id),
                "{} names {id:?}, which is no environment id: give ids such as v4.33.1-fc-9097e2f9, \
                 separated by commas, or leave it empty to serve none",
                Serving::VAR
            );
            environments.insert(id.to_string());
        }
        Ok(Serving {
            environments,
            fc_trial: None,
            fc_accounts: None,
        })
    }

    /// The setting for exactly these environments.
    pub fn only<I: IntoIterator<Item = S>, S: Into<String>>(environments: I) -> Serving {
        Serving {
            environments: environments.into_iter().map(Into::into).collect(),
            fc_trial: None,
            fc_accounts: None,
        }
    }

    /// A separate, explicit opt-in. Removing an allowlist alone never opens access.
    pub fn fc_access(mut self, owners: Option<&str>, mode: Option<&str>) -> anyhow::Result<Self> {
        if let Some(mode) = mode {
            let accounts = Accounts::parse(mode);
            anyhow::ensure!(
                accounts.is_some()
                    && owners.is_none()
                    && self.environments.len() == 1
                    && self.serves(qed_source::check::FC_ENVIRONMENT)
                    && self.fc_trial.is_none(),
                "QED_FC_ACCESS requires accounts-init-v1 or accounts-library-v1, only the FC environment, and no qualification owners"
            );
            self.fc_accounts = accounts;
            return Ok(self);
        }
        self.restrict_fc(owners)
    }

    pub fn account_checks(&self) -> bool {
        self.fc_accounts.is_some()
    }

    /// What accounts may send, when every account may send direct checks.
    pub fn accounts(&self) -> Option<Accounts> {
        self.fc_accounts
    }

    /// Production FC intake is private until the public rollout. A missing
    /// or malformed owner list must never enable unrestricted FC checking.
    pub fn restrict_fc(mut self, owners: Option<&str>) -> anyhow::Result<Self> {
        if self.serves(qed_source::check::FC_ENVIRONMENT) {
            let ids = owners
                .unwrap_or_default()
                .split(',')
                .map(Uuid::parse_str)
                .collect::<Result<Vec<_>, _>>()?;
            anyhow::ensure!(
                (1..=2).contains(&ids.len()) && !ids.iter().any(Uuid::is_nil),
                "FC trial needs one or two approved account IDs"
            );
            self.fc_trial = Some(ids.into_iter().collect());
        }
        Ok(self)
    }

    pub fn private_trial(&self, environment: &str) -> bool {
        environment == qed_source::check::FC_ENVIRONMENT && self.fc_trial.is_some()
    }

    pub fn admits_owner(&self, environment: &str, owner: Uuid) -> bool {
        self.serves(environment)
            && (!self.account_checks() || !owner.is_nil())
            && (!self.private_trial(environment)
                || self
                    .fc_trial
                    .as_ref()
                    .is_some_and(|ids| ids.contains(&owner)))
    }

    pub fn admits(&self, request: &Request) -> bool {
        self.fc_accounts.is_none_or(|accounts| {
            matches!(request.via, Via::Rest | Via::Mcp | Via::Cli)
                && matches!(request.subject, Subject::Module)
                && request.imports.is_empty()
                && request.candidate.is_none()
                && request.kernel_time == KernelTime::Check
                && request.export.bytes <= accounts.export_bytes()
                && request
                    .source
                    .as_ref()
                    .is_some_and(|s| s.bytes <= accounts.source_bytes() as u64)
        }) && self.admits_owner(&request.environment, request.owner)
            && (!(self.account_checks() || self.private_trial(&request.environment))
                || (request.visibility == Visibility::Private && request.fresh))
    }

    /// Whether this path serves `environment`.
    pub fn serves(&self, environment: &str) -> bool {
        self.environments.contains(environment)
    }

    /// True when it names no environment: the path is off.
    pub fn is_off(&self) -> bool {
        self.environments.is_empty()
    }

    pub fn environments(&self) -> impl Iterator<Item = &str> {
        self.environments.iter().map(String::as_str)
    }
}

/// `v<digits and dots>-<name parts>`: the shape of `environments.id`.
fn is_environment_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('v') else {
        return false;
    };
    let Some((version, tail)) = rest.split_once('-') else {
        return false;
    };
    !version.is_empty()
        && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        && !tail.is_empty()
        && tail
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '+')
}

/// What a request asks for past the first 30 s of each counted kernel (decision 4).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KernelTime {
    /// 30 s of CPU per kernel, wherever the check runs. The default.
    #[default]
    Check,
    /// The step limit on the batch path, charged past 30 s to the account's monthly kernel-CPU
    /// budget (owner question 6).
    Batch,
}

impl KernelTime {
    pub fn as_str(self) -> &'static str {
        match self {
            KernelTime::Check => "check",
            KernelTime::Batch => "batch",
        }
    }
}

/// Which surface sent the request. Batch items run on the batch path from the start (decision 12);
/// the others try the interactive lane first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Rest,
    Batch,
    Mcp,
    Cli,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Rest => "rest",
            Via::Batch => "batch",
            Via::Mcp => "mcp",
            Via::Cli => "cli",
        }
    }
}

/// Where a check's kernels run (decisions 1 and 12). Every attestation of this kind names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Path {
    /// ADR 0055's interactive lane: prestarted kernel slots, each used once.
    Lane,
    /// One-shot step pods at batch priority: batch items, checks that do not fit the lane, the
    /// retry after a fault in the lane, and kernel time a request asked for.
    Batch,
}

impl Path {
    pub fn as_str(self) -> &'static str {
        match self {
            Path::Lane => "lane",
            Path::Batch => "batch",
        }
    }

    pub fn parse(s: &str) -> Option<Path> {
        match s {
            "lane" => Some(Path::Lane),
            "batch" => Some(Path::Batch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    #[default]
    Private,
    Public,
}

impl Visibility {
    pub fn as_str(self) -> &'static str {
        match self {
            Visibility::Private => "private",
            Visibility::Public => "public",
        }
    }
}

/// A file the intake stored before it made the check: its SHA-256 and length. The blob store holds
/// it at `sha256/<hex>` (`blob::BlobStore`), where the worker reads it and checks both again.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Stored {
    pub sha256: String,
    pub bytes: u64,
}

/// An import that is no module of the library image: the registry module it means, by hash, under
/// the Lean module name the header imports (decision 1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Import {
    pub module: String,
    pub hash: String,
}

/// What a pair is checked against (decision 3).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    /// A constant of the pinned library image, such as a Formal Conjectures statement.
    Library { name: String },
    /// A statement entry the submitter may see, by its `entry_sha256`.
    Statement { entry_sha256: String },
}

/// What a submission is (decision 1).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    /// A solution checked against a target, as a pair spec has it today.
    Pair {
        target: Target,
        /// The expected names in order, such as `OMA.solution` then `OMA.disproof`.
        expected: Vec<String>,
        style: String,
    },
    /// A challenge: the theorems whose value is `sorry` that become statement entries.
    Challenge { statements: Vec<String> },
    /// A free-standing theorem or module, stating only its own claims.
    Module,
}

/// A request of this kind, as the intake hands it to `db::export_checks::create` after checking
/// decision 1's limits on what it received: the export, the source and the closure's sizes. The
/// export and the source are already in the blob store. The request is stored with the check, and
/// the worker reads it back from there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    /// The account that sent it (`identities.id`): its cap, its budget and its scope.
    pub owner: Uuid,
    /// The draft or batch item's candidate, when the surface makes one.
    pub candidate: Option<Uuid>,
    pub environment: String,
    /// Lean's text export of the new declarations, as `qed-export --delta` wrote it.
    pub export: Stored,
    /// The Lean source, for display only. No step compiles or reads it.
    pub source: Option<Stored>,
    /// The Lean module name the client compiled the submission as.
    pub module: String,
    pub imports: Vec<Import>,
    pub subject: Subject,
    /// Where its names bind (decision 6).
    pub namespace: String,
    pub visibility: Visibility,
    pub kernel_time: KernelTime,
    /// As in #325: take no reuse of either kind.
    pub fresh: bool,
    pub via: Via,
}

/// Qualification only. Both intake and worker must independently enable
/// the same private test identities. This never changes the public target rule.
pub fn qualification_owner(owner: Uuid, environment: &str) -> bool {
    environment == qed_source::check::FC_ENVIRONMENT
        && std::env::var("QED_FC_QUALIFICATION_OWNERS").is_ok_and(|list| permitted(&list, owner))
}

#[test]
fn fc_runtime_is_private_and_needs_named_owners() {
    let fc = qed_source::check::FC_ENVIRONMENT;
    let a = Uuid::from_u128(1);
    let b = Uuid::from_u128(2);
    let serving = Serving::only([fc, "v4.36.0-core"]);
    for bad in [
        None,
        Some(""),
        Some("*"),
        Some("00000000-0000-0000-0000-000000000000"),
    ] {
        assert!(serving.clone().restrict_fc(bad).is_err());
    }
    let trial = serving.restrict_fc(Some(&a.to_string())).unwrap();
    assert!(trial.admits_owner(fc, a));
    assert!(!trial.admits_owner(fc, b));
    assert!(!trial.admits_owner("v4.33.1-core", a));
    assert!(trial.admits_owner("v4.36.0-core", b));
    let mut r = tests::sample_request();
    r.owner = a;
    r.fresh = true;
    r.visibility = Visibility::Private;
    assert!(trial.admits(&r));
    r.fresh = false;
    assert!(!trial.admits(&r));
    r.fresh = true;
    r.visibility = Visibility::Public;
    assert!(!trial.admits(&r));
    r.visibility = Visibility::Private;
    r.owner = b;
    assert!(!trial.admits(&r));
}

#[test]
fn account_checks_requires_explicit_mode_and_only_fresh_private_rest_modules() {
    let fc = qed_source::check::FC_ENVIRONMENT;
    let mode = Some("accounts-init-v1");
    assert!(Serving::only([fc]).fc_access(None, None).is_err());
    assert!(Serving::only([fc]).fc_access(None, Some("on")).is_err());
    assert!(Serving::only([fc]).fc_access(Some("*"), mode).is_err());
    assert!(
        Serving::only([fc, "v4.36.0-core"])
            .fc_access(None, mode)
            .is_err()
    );
    let serving = Serving::only([fc]).fc_access(None, mode).unwrap();
    let mut r = tests::sample_request();
    r.owner = Uuid::from_u128(42);
    r.visibility = Visibility::Private;
    r.via = Via::Rest;
    r.kernel_time = KernelTime::Check;
    r.fresh = true;
    r.imports.clear();
    assert!(!serving.admits(&r));
    r.subject = Subject::Module;
    assert!(serving.admits(&r));
    r.owner = Uuid::from_u128(43);
    assert!(serving.admits(&r));
    for via in [Via::Mcp, Via::Cli] {
        assert!(serving.admits(&Request { via, ..r.clone() }));
    }
    for denied in [
        Request {
            owner: Uuid::nil(),
            ..r.clone()
        },
        Request {
            fresh: false,
            ..r.clone()
        },
        Request {
            visibility: Visibility::Public,
            ..r.clone()
        },
        Request {
            via: Via::Batch,
            ..r.clone()
        },
        Request {
            kernel_time: KernelTime::Batch,
            ..r.clone()
        },
        Request {
            imports: tests::sample_request().imports,
            ..r.clone()
        },
        Request {
            source: None,
            ..r.clone()
        },
    ] {
        assert!(!serving.admits(&denied));
    }
    r.export.bytes = Accounts::Init.export_bytes() + 1;
    assert!(!serving.admits(&r));
}

#[test]
fn library_mode_adds_only_the_whole_of_mathlib_and_larger_modules() {
    let fc = qed_source::check::FC_ENVIRONMENT;
    let on = |mode| Serving::only([fc]).fc_access(None, Some(mode)).unwrap();
    let (init, library) = (on("accounts-init-v1"), on("accounts-library-v1"));
    assert_eq!(init.accounts(), Some(Accounts::Init));
    assert_eq!(library.accounts(), Some(Accounts::Library));
    let taken = |a: Accounts, imports: &[&str]| a.takes_imports(imports);
    for imports in [&["Init"][..], &["Init", "Init"]] {
        assert!(taken(Accounts::Init, imports) && taken(Accounts::Library, imports));
    }
    assert!(taken(Accounts::Library, &["Init", "Mathlib"]));
    assert!(!taken(Accounts::Init, &["Init", "Mathlib"]));
    // The order and the exact list are the closure's: no other list stands in for one.
    for imports in [
        &[][..],
        &["Mathlib"],
        &["Mathlib", "Init"],
        &["Init", "Mathlib.Tactic"],
        &["Init", "Mathlib", "Mathlib.Tactic"],
        &["Init", "Init", "Init"],
    ] {
        assert!(!taken(Accounts::Library, imports), "{imports:?}");
    }
    for a in [Accounts::Init, Accounts::Library] {
        assert!(a.takes_export(a.export_bytes(), a.declarations(), &["Init"]));
        assert!(!a.takes_export(a.export_bytes() + 1, 1, &["Init"]));
        assert!(!a.takes_export(1, a.declarations() + 1, &["Init"]));
        assert!(!a.takes_export(1, 0, &["Init"]));
    }
    // Everything else about a request is the same rule in both modes.
    let mut r = tests::sample_request();
    r.owner = Uuid::from_u128(42);
    r.visibility = Visibility::Private;
    r.via = Via::Rest;
    r.kernel_time = KernelTime::Check;
    r.fresh = true;
    r.imports.clear();
    r.subject = Subject::Module;
    r.export.bytes = Accounts::Library.export_bytes();
    assert!(library.admits(&r) && !init.admits(&r));
    r.export.bytes += 1;
    assert!(!library.admits(&r));
    r.export.bytes = 1;
    r.visibility = Visibility::Public;
    assert!(!library.admits(&r));
}

fn permitted(list: &str, owner: Uuid) -> bool {
    let Some(owners) = list
        .split(',')
        .map(|s| Uuid::parse_str(s).ok())
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    owners.len() <= 2 && !owners.iter().any(Uuid::is_nil) && owners.contains(&owner)
}

/// Recognize a catalogue name only. The bounded reader must still verify
/// canonical syntax, safety, Sort 0, the entry key and the sealed closure.
pub fn reduction_name(module: &str, name: &str) -> bool {
    let Some(id) = module.strip_prefix("OMAReductions.R_") else {
        return false;
    };
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
        return false;
    }
    let Some(index) = name.strip_prefix(&format!("OMA.R_{id}.H")) else {
        return false;
    };
    !index.is_empty() && !index.starts_with('0') && index.bytes().all(|c| c.is_ascii_digit())
}

#[test]
fn qualification_identities_and_proposition_names_are_exact() {
    let a = Uuid::new_v4();
    let b = Uuid::new_v4();
    assert!(permitted(&format!("{a},{b}"), a));
    for list in [
        String::new(),
        b.to_string(),
        format!("{a},*"),
        format!("{a},{b},{b}"),
        format!("{a},{}", Uuid::nil()),
    ] {
        assert!(!permitted(&list, a));
    }
    let m = "OMAReductions.R_abc_R1";
    assert!(reduction_name(m, "OMA.R_abc_R1.H23"));
    for n in [
        "OMA.R_abc_R1.H",
        "OMA.R_abc_R1.H0",
        "OMA.R_abc_R1.H01",
        "OMA.R_abc_R1.H1.extra",
        "OMA.R_other.H1",
    ] {
        assert!(!reduction_name(m, n));
    }
}

impl Request {
    pub fn source_limit(&self) -> usize {
        qed_source::check::source_limit(
            &self.environment,
            self.visibility == Visibility::Private,
            self.fresh,
            qualification_owner(self.owner, &self.environment),
        )
    }

    /// Only an owner-scoped, fresh check can register a challenge. No statement
    /// is evidence for a theorem, including another statement in the same file.
    pub fn private_challenge(&self) -> Option<std::collections::BTreeSet<&str>> {
        let Subject::Challenge { statements } = &self.subject else {
            return None;
        };
        let names: std::collections::BTreeSet<_> = statements.iter().map(String::as_str).collect();
        (self.environment == "v4.33.1-fc-9097e2f9"
            && self.fresh
            && self.candidate.is_none()
            && self.visibility == Visibility::Private
            && !self.namespace.is_empty()
            && !names.is_empty()
            && !names.contains("")
            && names.len() == statements.len())
        .then_some(names)
    }

    /// The path a check of this request tries first: the batch path for a batch item, the lane
    /// otherwise (decision 1). The worker moves a check that a slot cannot take at once to the
    /// batch path ([`rules::first`]).
    pub fn first_path(&self) -> Path {
        match self.via {
            Via::Batch => Path::Batch,
            Via::Rest | Via::Mcp | Via::Cli => Path::Lane,
        }
    }
}

/// The codes a request of this kind can end with besides a verdict, each with a message and a next
/// step (AGENTS.md, "Errors carry context").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// `QED_EXPORT_CHECKS` does not name the environment. No run or entry is made.
    ExportChecksOff,
    /// An active `may_accept` defect record affects the environment's counted kernels, its
    /// verifier's trusted side or its image (decision 5).
    EnvironmentDefect,
    /// The request opted in to more kernel time and its account's monthly budget cannot hold the
    /// reservation (decision 4).
    KernelBudget,
    /// The check waited 60 s over its account's cap on checks in flight (decision 1).
    InFlightCap,
    /// A kernel reached its CPU limit: a fault, never a verdict (decision 4).
    KernelTimeLimit,
    /// The reader refused the submission at intake: no run is recorded (decision 2). The reader's
    /// own code says why.
    Refused,
    /// The check could not reach a verdict for a reason of QED's own: a slot and its retry both
    /// faulted, or the worker lost the check. A fault, never a verdict.
    Fault,
    /// QED does not take the environment's library image as given (ADR 0058): no check of this
    /// kind runs on it. No run is recorded.
    LibraryNotGiven,
    /// The analysis says the submission rests on an axiom other than `propext`,
    /// `Classical.choice` and `Quot.sound` (decision 4): this path gives verified results only.
    AxiomNotAllowed,
    /// QED's cluster had no room for the check's kernels within its limit of waiting for room.
    /// A fault, never a verdict; it is never the account's cap.
    NoRoom,
}

impl Code {
    pub fn as_str(self) -> &'static str {
        match self {
            Code::ExportChecksOff => "export_checks_off",
            Code::EnvironmentDefect => "environment_defect",
            Code::KernelBudget => "kernel_budget",
            Code::InFlightCap => "in_flight_cap",
            Code::KernelTimeLimit => "kernel_time_limit",
            Code::Refused => "refused",
            Code::Fault => "fault",
            Code::LibraryNotGiven => "library_not_given",
            Code::AxiomNotAllowed => "axiom_not_allowed",
            Code::NoRoom => "no_room",
        }
    }

    pub fn parse(s: &str) -> Option<Code> {
        Some(match s {
            "export_checks_off" => Code::ExportChecksOff,
            "environment_defect" => Code::EnvironmentDefect,
            "kernel_budget" => Code::KernelBudget,
            "in_flight_cap" => Code::InFlightCap,
            "kernel_time_limit" => Code::KernelTimeLimit,
            "refused" => Code::Refused,
            "fault" => Code::Fault,
            "library_not_given" => Code::LibraryNotGiven,
            "axiom_not_allowed" => Code::AxiomNotAllowed,
            "no_room" => Code::NoRoom,
            _ => return None,
        })
    }
}

/// A request that ends without a run: the code, a message for the reader and the next step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Refusal {
    pub code: Code,
    pub message: String,
    pub next_step: String,
    /// For [`Code::KernelBudget`]: when the account's budget renews (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renews_at: Option<String>,
    /// For [`Code::EnvironmentDefect`]: the defect record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defect: Option<String>,
}

impl Refusal {
    pub fn off(environment: &str) -> Refusal {
        Refusal {
            code: Code::ExportChecksOff,
            message: format!(
                "QED does not check submitted exports in {environment} yet. It turns this on per \
                 environment once its qualification passes."
            ),
            next_step: "Send the Lean source instead: QED compiles it and checks the result \
                        (POST /api/v1/native/projects/{project}/drafts with the source)."
                .into(),
            renews_at: None,
            defect: None,
        }
    }

    pub fn in_flight_cap(cap: i32) -> Refusal {
        Refusal {
            code: Code::InFlightCap,
            message: format!(
                "This account had {cap} checks in flight, its cap, all of them running, and none \
                 ended within the {QUEUED_SECS} s this one waited. A busy cluster never ends a \
                 check this way: while one of the account's checks waits for room, this one keeps \
                 its place."
            ),
            next_step: format!(
                "Send the check again when one of yours ends, or ask QED to raise the account's cap \
                 of {cap}."
            ),
            renews_at: None,
            defect: None,
        }
    }

    pub fn library_not_given(environment: &str, image: &str) -> Refusal {
        Refusal {
            code: Code::LibraryNotGiven,
            message: format!(
                "QED does not take the library image of {environment} ({image}) as given (ADR \
                 0058), so it checks no submitted export against it."
            ),
            next_step: "Send the Lean source instead: QED compiles it and checks the result \
                        (POST /api/v1/native/projects/{project}/drafts with the source)."
                .into(),
            renews_at: None,
            defect: None,
        }
    }

    pub fn axiom_not_allowed(axioms: &[String]) -> Refusal {
        Refusal {
            code: Code::AxiomNotAllowed,
            message: format!(
                "The submission rests on {}, beyond propext, Classical.choice and Quot.sound. \
                 Checks of submitted exports give verified results only (ADR 0056, decision 4).",
                if axioms.is_empty() {
                    "an axiom".to_string()
                } else {
                    axioms.join(", ")
                }
            ),
            next_step: "Send the Lean source instead: QED compiles it and lists a result that \
                        rests on other axioms as conditional."
                .into(),
            renews_at: None,
            defect: None,
        }
    }

    pub fn kernel_budget(left_secs: i64, renews_at: chrono::DateTime<chrono::Utc>) -> Refusal {
        let renews = renews_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        Refusal {
            code: Code::KernelBudget,
            message: format!(
                "The request asked for more kernel time (kernel_time: \"batch\"). It starts only \
                 when the account's monthly kernel-CPU budget can hold {} s for its two counted \
                 kernels, and {} s are left.",
                budget::RESERVATION_SECS,
                left_secs.max(0)
            ),
            next_step: format!(
                "Send it again without kernel_time: \"batch\", where each kernel gets {KERNEL_CPU_SECS} s \
                 of CPU, or after the budget renews at {renews}."
            ),
            renews_at: Some(renews),
            defect: None,
        }
    }
}

/// Requests the intake refused since the process started, by code: `db::export_checks::create`
/// counts them, and the site's `/metrics` shows them as
/// `qed_export_check_refusals_total{at="intake"}`. A refusal makes no row, so this is where they
/// are counted.
static INTAKE_REFUSALS: std::sync::Mutex<std::collections::BTreeMap<&'static str, u64>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Count one refusal at intake with `code`.
pub fn note_intake_refusal(code: Code) {
    if let Ok(mut m) = INTAKE_REFUSALS.lock() {
        *m.entry(code.as_str()).or_default() += 1;
    }
}

/// The intake's refusals so far, by code.
pub fn intake_refusals() -> Vec<(&'static str, u64)> {
    INTAKE_REFUSALS
        .lock()
        .map(|m| m.iter().map(|(k, v)| (*k, *v)).collect())
        .unwrap_or_default()
}

/// What a check that is not running waits for. The two waits are distinct in a check's status,
/// in the metrics and in what they end with (docs/verification.md, "Checks of submitted exports").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Wait {
    /// Its account's own cap: the account has its cap of checks in flight and all of them run.
    /// It starts when one ends, and ends with [`Code::InFlightCap`] after [`QUEUED_SECS`].
    Cap,
    /// Room in QED's cluster: its kernels, or those of a check of its account ahead of it, wait
    /// for a place. It keeps its place and never ends with [`Code::InFlightCap`] for this wait.
    Room,
}

impl Wait {
    pub fn as_str(self) -> &'static str {
        match self {
            Wait::Cap => "cap",
            Wait::Room => "room",
        }
    }

    pub fn parse(s: &str) -> Option<Wait> {
        match s {
            "cap" => Some(Wait::Cap),
            "room" => Some(Wait::Room),
            _ => None,
        }
    }

    /// What the requester may do meanwhile.
    pub fn next_step(self) -> String {
        match self {
            Wait::Cap => format!(
                "Nothing yet: this check starts when one of your checks in flight ends. If none \
                 ends within {QUEUED_SECS} s it ends with in_flight_cap, and you can send it again."
            ),
            Wait::Room => "Nothing: QED's cluster is full, and this check keeps its place and \
                           starts when there is room. Places go to accounts in turn."
                .into(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[cfg(feature = "db")]
    #[test]
    fn the_default_cap_is_the_default_plans() {
        use crate::db::account_limits::Limit;
        assert_eq!(
            i64::from(DEFAULT_IN_FLIGHT_CAP),
            Limit::ExportChecksInFlight.default_value()
        );
    }

    #[test]
    fn the_setting_names_environments_and_nothing_by_default() {
        assert!(Serving::parse(None).unwrap().is_off());
        assert!(Serving::parse(Some("")).unwrap().is_off());
        assert!(Serving::parse(Some(" , ")).unwrap().is_off());
        let s = Serving::parse(Some("v4.33.1-fc-9097e2f9, v4.36.0-core")).unwrap();
        assert!(s.serves("v4.33.1-fc-9097e2f9"));
        assert!(s.serves("v4.36.0-core"));
        assert!(!s.serves("v4.33.1-core"));
        assert!(!s.is_off());
        for wrong in ["true", "all", "*", "4.33.1-core", "v-core", "v4.33.1-"] {
            assert!(Serving::parse(Some(wrong)).is_err(), "{wrong}");
        }
    }

    #[test]
    fn a_batch_item_starts_on_the_batch_path_and_others_in_the_lane() {
        let mut r = sample_request();
        assert_eq!(r.first_path(), Path::Lane);
        r.via = Via::Batch;
        assert_eq!(r.first_path(), Path::Batch);
    }

    #[test]
    fn codes_read_back() {
        for c in [
            Code::ExportChecksOff,
            Code::EnvironmentDefect,
            Code::KernelBudget,
            Code::InFlightCap,
            Code::KernelTimeLimit,
            Code::Refused,
            Code::Fault,
            Code::LibraryNotGiven,
            Code::AxiomNotAllowed,
            Code::NoRoom,
        ] {
            assert_eq!(Code::parse(c.as_str()), Some(c));
            assert_eq!(serde_json::to_value(c).unwrap(), c.as_str());
        }
        for w in [Wait::Cap, Wait::Room] {
            assert_eq!(Wait::parse(w.as_str()), Some(w));
            assert_eq!(serde_json::to_value(w).unwrap(), w.as_str());
        }
    }

    #[test]
    fn the_two_waits_say_different_things() {
        assert!(Wait::Cap.next_step().contains("in_flight_cap"));
        assert!(!Wait::Room.next_step().contains("in_flight_cap"));
        assert!(Wait::Room.next_step().contains("keeps its place"));
        let r = Refusal::in_flight_cap(4);
        assert!(r.message.contains("all of them running"), "{}", r.message);
        assert!(!r.next_step.contains("batch"), "{}", r.next_step);
    }

    #[test]
    fn a_setting_that_is_not_utf8_stops_the_start() {
        use std::os::unix::ffi::OsStringExt;
        let bad = std::ffi::OsString::from_vec(vec![b'v', 0xff]);
        assert!(Serving::from_var(Err(std::env::VarError::NotUnicode(bad))).is_err());
        assert!(
            Serving::from_var(Err(std::env::VarError::NotPresent))
                .unwrap()
                .is_off()
        );
        assert!(
            Serving::from_var(Ok("v4.33.1-fc-9097e2f9".into()))
                .unwrap()
                .serves("v4.33.1-fc-9097e2f9")
        );
    }

    #[test]
    fn a_request_reads_back_from_its_stored_form() {
        let r = sample_request();
        let back: Request = serde_json::from_value(serde_json::to_value(&r).unwrap()).unwrap();
        assert_eq!(back, r);
    }

    pub(crate) fn sample_request() -> Request {
        Request {
            owner: Uuid::nil(),
            candidate: None,
            environment: "v4.33.1-fc-9097e2f9".into(),
            export: Stored {
                sha256: "a".repeat(64),
                bytes: 1200,
            },
            source: Some(Stored {
                sha256: "b".repeat(64),
                bytes: 300,
            }),
            module: "OMA.Solution".into(),
            imports: vec![Import {
                module: "OMA.Challenge".into(),
                hash: "c".repeat(64),
            }],
            subject: Subject::Pair {
                target: Target::Library {
                    name: "Erdos.erdos_1".into(),
                },
                expected: vec!["OMA.solution".into(), "OMA.disproof".into()],
                style: "proof_or_disproof".into(),
            },
            namespace: "lefttosolve/pr-1".into(),
            visibility: Visibility::Private,
            kernel_time: KernelTime::Check,
            fresh: false,
            via: Via::Rest,
        }
    }
}
