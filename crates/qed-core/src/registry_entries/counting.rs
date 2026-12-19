//! Whether a registry module, and so each entry it holds, counts in an environment (ADR 0056,
//! decisions 6 and 13).
//!
//! The unit is the registry module: its run's counted kernels accept it whole, a successor
//! re-checks it whole, and a submission imports it whole. An entry counts where its module does.
//! A module counts in a link L of its environment's chain (ADR 0052, decision 7) while:
//!
//! 1. it was made in L or in an earlier link of L's chain;
//! 2. no counted kernel rejected it in a re-check, unless an active `may_reject` record names
//!    every rejecting build, its verifier or its image;
//! 3. some acceptance of it in L's chain, by every counted kernel of that check, rests on no
//!    binary, kernel build, verifier, image or environment that an active `may_accept` record
//!    names. A record's scope predicate is not read yet (ADR 0052, Work 4), so a record takes back
//!    everything its identities touch, which is never less than it should;
//! 4. where L's image is not the one it was made with, and no acceptance in L's chain was made
//!    with L's image: every library constant its entries name has the same `closure_sha256` in
//!    L's image, and L's image declares none of its names (decision 2's rules, which the image's
//!    name table applies);
//! 5. the trusted checks of decisions 2 to 4, run again from stored data under the current
//!    verifier in L, did not refuse it. Where they have not run yet, they are due: the caller runs
//!    and records them before it uses the module;
//! 6. every module of its closure counts in L too. So when a module stops counting, everything
//!    whose closure held it stops with it, and starts again when it does: a `may_accept` record
//!    takes back the cascade at once, and a record that withdraws it gives it back, except what
//!    another active record still holds.
//!
//! The evaluation reads stored facts only, never a kernel, and is bounded by the closure limit:
//! a closure holds at most `Limits::modules` modules.

use std::collections::BTreeSet;

use uuid::Uuid;

use super::{ConstantKind, LibraryRef};

/// The environment a submission is checked in, as a link of its chain.
pub struct Link<'a> {
    pub environment: String,
    /// The earlier links of the chain, oldest first: the environments this one succeeds (ADR 0052,
    /// decision 7). Empty until environment files record `succeeds` (ADR 0052, Work 6).
    pub earlier: Vec<String>,
    /// The link's library image, through its name table.
    pub image: &'a dyn LibraryImage,
}

impl Link<'_> {
    /// Whether `environment` is this link or an earlier one of its chain.
    pub fn holds(&self, environment: &str) -> bool {
        self.environment == environment || self.earlier.iter().any(|e| e == environment)
    }
}

/// A library image as its name table answers (ADR 0055, decision 5; ADR 0056, decision 2), keyed
/// on the image's digest alone (ADR 0058).
pub trait LibraryImage {
    /// The image's digest.
    fn digest(&self) -> &str;
    /// The `closure_sha256` of the constant `name` that the library module `module` declares, or
    /// `None` when the image has no such constant.
    fn closure_sha256(&self, module: &str, name: &str) -> Option<String>;
    /// The library constant that decision 2 says clashes with `constant`, or `None`. A copy entry
    /// that is the same, value included, as each library theorem of its name does not clash.
    fn name_conflict(&self, constant: &ConstantFacts) -> Option<String>;
}

/// One name of an entry, as a name table needs it to judge a clash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConstantFacts {
    pub name: String,
    pub kind: ConstantKind,
    pub levels: Vec<String>,
    pub type_sha256: String,
    pub value_sha256: Option<String>,
    /// The entry is marked as a copy of a library theorem.
    pub copy: bool,
}

/// What an active defect record does (ADR 0052, decision 5). `may_fault` changes no count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    MayAccept,
    MayReject,
}

/// An active defect record, as counting reads it: the exact identities it names (binary
/// SHA-256s, `qed.kernel-build/v1` digests, verifier digests, image digests and environment
/// ids). A record that another supersedes or withdraws is not active, and callers leave it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Defect {
    pub id: String,
    pub effect: Effect,
    pub affects: BTreeSet<String>,
}

/// One counted kernel's result in a check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KernelFacts {
    pub kernel: String,
    pub binary_sha256: String,
    pub kernel_build_sha256: String,
    pub accepted: bool,
}

/// One run's check of a module: the run that made it, or a re-check in a link of its chain.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CheckFacts {
    pub verification_id: Uuid,
    pub environment: String,
    pub image: String,
    pub verifier: String,
    pub kernels: Vec<KernelFacts>,
}

impl CheckFacts {
    fn accepted(&self) -> bool {
        !self.kernels.is_empty() && self.kernels.iter().all(|k| k.accepted)
    }

    fn rejected(&self) -> bool {
        self.kernels.iter().any(|k| !k.accepted)
    }

    fn names(&self, d: &Defect) -> bool {
        d.affects.contains(&self.verifier)
            || d.affects.contains(&self.image)
            || d.affects.contains(&self.environment)
    }

    /// Whether `d` names anything this check's acceptance rests on.
    fn rests_on(&self, d: &Defect) -> bool {
        self.names(d)
            || self.kernels.iter().any(|k| {
                d.affects.contains(&k.binary_sha256) || d.affects.contains(&k.kernel_build_sha256)
            })
    }

    /// Whether active `may_reject` records set this check's rejection aside.
    fn rejection_excused(&self, defects: &[Defect]) -> bool {
        let may_reject = || defects.iter().filter(|d| d.effect == Effect::MayReject);
        may_reject().any(|d| self.names(d))
            || self.kernels.iter().filter(|k| !k.accepted).all(|k| {
                may_reject().any(|d| {
                    d.affects.contains(&k.binary_sha256)
                        || d.affects.contains(&k.kernel_build_sha256)
                })
            })
    }
}

/// What counting reads of one module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ModuleFacts {
    pub module_sha256: String,
    pub lean_module: String,
    pub environment: String,
    pub image: String,
    pub checks: Vec<CheckFacts>,
    /// The trusted checks under the current verifier in the link: `None` when they have not run.
    pub trusted: Option<Result<(), String>>,
    /// Each library constant its entries name, with the entry's main name. Read only where the
    /// module's image is not the link's.
    pub library: Vec<(String, LibraryRef)>,
    /// Every name its entries add. Read only where the module's image is not the link's.
    pub constants: Vec<ConstantFacts>,
}

/// Why a module does not count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// It was made in an environment that is not the link or an earlier link of its chain.
    OtherEnvironment,
    /// A counted kernel rejected it in a re-check.
    Rejected {
        environment: String,
        kernels: Vec<String>,
        verification_id: Uuid,
    },
    /// Every acceptance of it in the chain rests on something these active records name.
    MayAccept { records: Vec<String> },
    /// No acceptance of it in the chain is on record.
    NoAcceptance,
    /// A library constant its entry names has another `closure_sha256` in the link's image.
    LibraryChanged { entry: String, constant: String },
    /// The link's image declares a name the module has.
    NameConflict { constant: String, library: String },
    /// The current verifier's trusted checks refused it.
    TrustedCheckRefused { verifier: String, reason: String },
}

impl Reason {
    fn text(&self, environment: &str) -> String {
        match self {
            Reason::OtherEnvironment => format!(
                "it was made in another environment than {environment} or an earlier link of its chain"
            ),
            Reason::Rejected {
                environment,
                kernels,
                verification_id,
            } => format!(
                "the counted kernels {} of {environment} rejected it in a re-check (verification {verification_id})",
                kernels.join(", ")
            ),
            Reason::MayAccept { records } => format!(
                "the active may_accept defect records {} name a kernel, the verifier or the image that accepted it",
                records.join(", ")
            ),
            Reason::NoAcceptance => {
                format!(
                    "no acceptance of it by the counted kernels of {environment}'s chain is on record"
                )
            }
            Reason::LibraryChanged { entry, constant } => format!(
                "its entry {entry} names the library constant {constant}, whose closure_sha256 differs in the library image of {environment}"
            ),
            Reason::NameConflict { constant, library } => format!(
                "the library image of {environment} declares {library}, which clashes with its constant {constant}"
            ),
            Reason::TrustedCheckRefused { verifier, reason } => {
                format!("the trusted checks of verifier {verifier} refused it: {reason}")
            }
        }
    }

    fn next_step(&self) -> &'static str {
        match self {
            Reason::MayAccept { .. } => {
                "QED checks it again once a fix for the record serves. Until then, send its declarations in this submission instead of importing it."
            }
            Reason::LibraryChanged { .. } | Reason::NameConflict { .. } => {
                "It counts again once this environment's kernels check it again. Until then, send its declarations in this submission, written against this environment's library."
            }
            Reason::OtherEnvironment => {
                "Import a module made in this environment's chain, or send its declarations in this submission."
            }
            Reason::Rejected { .. } | Reason::NoAcceptance | Reason::TrustedCheckRefused { .. } => {
                "Send its declarations in this submission, so that this environment's kernels and checks judge them."
            }
        }
    }
}

/// One module that does not count, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub module_sha256: String,
    pub lean_module: String,
    pub reason: Reason,
}

/// `entry_not_counted`: modules a submission imports, or a module rests on, that do not count
/// in the link.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.message())]
pub struct NotCounted {
    /// The link's environment.
    pub environment: String,
    /// The module asked about, when the question was about one module rather than a closure.
    pub subject: Option<String>,
    /// Every module that does not count on its own account, in import order.
    pub findings: Vec<Finding>,
}

impl NotCounted {
    pub const CODE: &'static str = "entry_not_counted";

    pub fn message(&self) -> String {
        let Some(first) = self.findings.first() else {
            return format!("a registry module does not count in {}", self.environment);
        };
        let lead = match &self.subject {
            Some(s) if *s != first.module_sha256 => format!(
                "the registry module {} rests on {} ({}), which does not count in {}",
                short(s),
                first.lean_module,
                short(&first.module_sha256),
                self.environment
            ),
            _ => format!(
                "the registry module {} ({}) does not count in {}",
                first.lean_module,
                short(&first.module_sha256),
                self.environment
            ),
        };
        let more = match self.findings.len() {
            1 => String::new(),
            n => format!(", and {} more modules do not count", n - 1),
        };
        format!("{lead}: {}{more}", first.reason.text(&self.environment))
    }

    pub fn next_step(&self) -> &'static str {
        self.findings
            .first()
            .map_or("Send the declarations in this submission.", |f| {
                f.reason.next_step()
            })
    }
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// Rules 1 to 5 for one module. `Ok(true)` when it counts and its trusted checks are due.
fn judge(m: &ModuleFacts, link: &Link<'_>, defects: &[Defect]) -> Result<bool, Reason> {
    if !link.holds(&m.environment) {
        return Err(Reason::OtherEnvironment);
    }
    if let Some(c) = m
        .checks
        .iter()
        .find(|c| c.rejected() && !c.rejection_excused(defects))
    {
        return Err(Reason::Rejected {
            environment: c.environment.clone(),
            kernels: c
                .kernels
                .iter()
                .filter(|k| !k.accepted)
                .map(|k| k.kernel.clone())
                .collect(),
            verification_id: c.verification_id,
        });
    }
    let accepted: Vec<&CheckFacts> = m
        .checks
        .iter()
        .filter(|c| c.accepted() && link.holds(&c.environment))
        .collect();
    if accepted.is_empty() {
        return Err(Reason::NoAcceptance);
    }
    let may_accept = || defects.iter().filter(|d| d.effect == Effect::MayAccept);
    let valid: Vec<&CheckFacts> = accepted
        .iter()
        .copied()
        .filter(|c| !may_accept().any(|d| c.rests_on(d)))
        .collect();
    if valid.is_empty() {
        let records: BTreeSet<String> = may_accept()
            .filter(|d| accepted.iter().any(|c| c.rests_on(d)))
            .map(|d| d.id.clone())
            .collect();
        return Err(Reason::MayAccept {
            records: records.into_iter().collect(),
        });
    }
    let image = link.image.digest();
    if m.image != image && !valid.iter().any(|c| c.image == image) {
        for (entry, r) in &m.library {
            if link.image.closure_sha256(&r.module, &r.name).as_deref()
                != Some(r.closure_sha256.as_str())
            {
                return Err(Reason::LibraryChanged {
                    entry: entry.clone(),
                    constant: r.name.clone(),
                });
            }
        }
        for c in &m.constants {
            if let Some(library) = link.image.name_conflict(c) {
                return Err(Reason::NameConflict {
                    constant: c.name.clone(),
                    library,
                });
            }
        }
    }
    match &m.trusted {
        Some(Err(reason)) => Err(Reason::TrustedCheckRefused {
            verifier: String::new(),
            reason: reason.clone(),
        }),
        Some(Ok(())) => Ok(false),
        None => Ok(true),
    }
}

/// Rule 6 over `modules` (a closure, in import order, and the subject at `subject` if any). On
/// success, the positions of the modules whose trusted checks under `verifier` are due.
pub(crate) fn evaluate(
    modules: &[ModuleFacts],
    subject: Option<usize>,
    link: &Link<'_>,
    defects: &[Defect],
    verifier: &str,
) -> Result<Vec<usize>, NotCounted> {
    let mut due = Vec::new();
    let mut findings = Vec::new();
    for (i, m) in modules.iter().enumerate() {
        match judge(m, link, defects) {
            Ok(true) => due.push(i),
            Ok(false) => {}
            Err(mut reason) => {
                if let Reason::TrustedCheckRefused { verifier: v, .. } = &mut reason {
                    *v = verifier.to_string();
                }
                findings.push(Finding {
                    module_sha256: m.module_sha256.clone(),
                    lean_module: m.lean_module.clone(),
                    reason,
                });
            }
        }
    }
    if findings.is_empty() {
        Ok(due)
    } else {
        Err(NotCounted {
            environment: link.environment.clone(),
            subject: subject
                .and_then(|i| modules.get(i))
                .map(|m| m.module_sha256.clone()),
            findings,
        })
    }
}

#[cfg(test)]
mod tests;
