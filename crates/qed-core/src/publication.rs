//! Publication of a verified batch item from a public source (ADR 0045): what the worker decides
//! for one item once its source is checked, from the item's sealed private evidence and the blob
//! ids QED read from the repository's commit. Nothing here touches the database.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::attestation::{Attestation, Subject};
use crate::listing;

/// The source id of the public candidates that published items become.
pub const SOURCE: &str = "published-batches";

/// What the trusted side read from a repository at a commit.
pub trait SourceFiles {
    /// The blob id of the regular file at `path`, if the commit has one there.
    fn blob(&self, path: &str) -> Option<&str>;
}

impl SourceFiles for BTreeMap<String, String> {
    fn blob(&self, path: &str) -> Option<&str> {
        self.get(path).map(String::as_str)
    }
}

/// What happens to an item once its source is checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// The repository at that commit does not hold the item's files.
    Refused {
        reason: &'static str,
        detail: String,
    },
    /// The item's pass cannot list in its environment yet.
    Waiting {
        reason: &'static str,
        detail: String,
    },
    /// The item's pass lists nothing under the listing rules.
    NotListable { reason: String, detail: String },
    /// Queue a public run of the same bytes.
    Publish,
}

#[derive(Deserialize)]
struct File {
    path: String,
    text: String,
}

/// The fields of a pair's spec (`qed_verify::spec::PairSpec`) that name its files.
#[derive(Deserialize)]
struct PairFiles {
    challenge: Vec<File>,
    solution: File,
}

/// Decide for an item whose private run passed: `spec` is its candidate's spec as the batch sealed
/// it, `attestation` its latest passing verification, checked by its seal, and `files` what QED
/// read from the repository. Every file must have the bytes the attestation names and the blob id
/// the repository gives its path; then the run must list under the rules of its environment.
pub fn decide(spec: &Value, attestation: &Attestation, files: &dyn SourceFiles) -> Decision {
    let refused = |reason, detail: String| Decision::Refused { reason, detail };
    let Subject::Pair(subject) = &attestation.subject else {
        return refused("not_a_pair", "the item's evidence is not a pair".into());
    };
    let Ok(pair) = PairFiles::deserialize(spec) else {
        return refused(
            "inputs_differ",
            "the item's spec names no pair files".into(),
        );
    };
    let named = pair
        .challenge
        .iter()
        .map(|f| ("challenge", f))
        .chain(std::iter::once(("solution", &pair.solution)));
    for (role, file) in named {
        let sealed = subject
            .inputs
            .iter()
            .find(|i| i.role == role && i.path == file.path);
        let same = sealed.is_some_and(|i| {
            i.sha256 == crate::sha256_hex(file.text.as_bytes()) && i.bytes == file.text.len() as u64
        });
        if !same {
            return refused(
                "inputs_differ",
                format!("{} is not the file the run verified", file.path),
            );
        }
        match files.blob(&file.path) {
            None => {
                return refused(
                    "file_missing",
                    format!(
                        "{} is not a file of the repository at that commit",
                        file.path
                    ),
                );
            }
            Some(blob) if blob != crate::git::blob_id(file.text.as_bytes()) => {
                return refused(
                    "file_differs",
                    format!(
                        "{} has other bytes in the repository at that commit",
                        file.path
                    ),
                );
            }
            Some(_) => {}
        }
    }
    if listing::took_library_as_given(attestation) {
        return Decision::Waiting {
            reason: "library_replay_required",
            detail: format!(
                "runs in {} take the library's compiled modules as given; QED lists them once it records a passing replay of the library (ADR 0021)",
                attestation.environment.id
            ),
        };
    }
    let judgement = listing::judge(
        &attestation.claim.axioms,
        &listing::counted_kernels(attestation),
    );
    if judgement.status != "verified" {
        return Decision::NotListable {
            reason: judgement.status.into(),
            detail: format!(
                "the run's theorem is {} under the listing rules, and a pair lists only as verified",
                judgement.status
            ),
        };
    }
    Decision::Publish
}

/// The public candidate's spec and external id: the item's spec with this source as its origin.
/// The external id names the repository, the commit, the solution's path and the SHA-256 of the
/// canonical pair inputs, so two clients that publish the same file share one candidate.
pub fn public_spec(
    spec: &Value,
    repository: &str,
    repo_key: &str,
    commit: &str,
) -> Result<(Value, String), crate::canonical::CanonicalError> {
    let mut inputs = spec.clone();
    if let Some(map) = inputs.as_object_mut() {
        for k in ["source", "external_id", "origin"] {
            map.remove(k);
        }
    }
    let digest = crate::canonical::sha256_of(
        &json!({"schema": "qed.published-pair-input/v1", "inputs": inputs}),
    )?;
    let path = spec["solution"]["path"].as_str().unwrap_or_default();
    let external_id = format!("{repo_key}@{commit}:{path}#{digest}");
    let mut public = inputs;
    if let Some(map) = public.as_object_mut() {
        map.insert("source".into(), json!(SOURCE));
        map.insert("external_id".into(), json!(external_id));
        map.insert(
            "origin".into(),
            json!({"repo": repository, "commit": commit}),
        );
    }
    Ok((public, external_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::attestation::InputFile;
    use crate::run::{StepKind, StepRecord, StepVerdict};

    const STATEMENT: &str = "theorem main : True := sorry\n";
    const PROOF: &str = "import Stmt\ntheorem solution : True := trivial\n";

    fn spec() -> Value {
        json!({"kind": "pair", "source": "verification-requests", "external_id": "x",
               "challenge": [{"module": "Stmt", "path": "statements/x.lean", "text": STATEMENT}],
               "solution": {"module": "QedSubmission", "path": "proofs/x.lean", "text": PROOF},
               "target": "main", "target_module": "Stmt", "candidates": ["solution"]})
    }

    fn kernel(name: &str, family: &str, own: bool, input: &str) -> StepRecord {
        let mut step = crate::attestation::tests::sample().steps[0].clone();
        step.name = name.into();
        step.kind = StepKind::Kernel;
        step.counts = true;
        step.verdict = StepVerdict::Ok;
        step.outputs.insert("family".into(), json!(family));
        step.outputs.insert("own".into(), json!(own));
        step.outputs.insert("input".into(), json!(input));
        step
    }

    fn attestation(input: &str) -> Attestation {
        let mut a = crate::attestation::tests::sample();
        let Subject::Pair(p) = &mut a.subject else {
            panic!("sample is a pair")
        };
        for (role, path, text) in [
            ("challenge", "statements/x.lean", STATEMENT),
            ("solution", "proofs/x.lean", PROOF),
        ] {
            p.inputs.push(InputFile {
                role: role.into(),
                module: String::new(),
                path: path.into(),
                sha256: crate::sha256_hex(text.as_bytes()),
                bytes: text.len() as u64,
            });
        }
        a.steps = vec![
            kernel("kernel:lean-4.33.1", "lean", true, input),
            kernel("kernel:lean4lean-4.33.1", "lean4lean", false, input),
        ];
        a.claim.axioms = vec!["propext".into()];
        a
    }

    fn repository() -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "statements/x.lean".to_string(),
                crate::git::blob_id(STATEMENT.as_bytes()),
            ),
            (
                "proofs/x.lean".to_string(),
                crate::git::blob_id(PROOF.as_bytes()),
            ),
        ])
    }

    #[test]
    fn the_same_bytes_at_the_source_and_a_listable_pass_publish() {
        assert_eq!(
            decide(&spec(), &attestation("fresh"), &repository()),
            Decision::Publish
        );
    }

    #[test]
    fn a_file_with_other_bytes_or_none_at_the_source_is_refused() {
        let mut files = repository();
        files.insert(
            "proofs/x.lean".into(),
            crate::git::blob_id(b"theorem solution : True := by trivial\n"),
        );
        assert!(matches!(
            decide(&spec(), &attestation("fresh"), &files),
            Decision::Refused {
                reason: "file_differs",
                ..
            }
        ));
        files.remove("statements/x.lean");
        assert!(matches!(
            decide(&spec(), &attestation("fresh"), &files),
            Decision::Refused {
                reason: "file_missing",
                ..
            }
        ));
    }

    #[test]
    fn a_spec_that_is_not_what_the_run_verified_is_refused() {
        let mut s = spec();
        s["solution"]["text"] = json!("theorem solution : False := sorry\n");
        let mut files = repository();
        files.insert(
            "proofs/x.lean".into(),
            crate::git::blob_id(b"theorem solution : False := sorry\n"),
        );
        assert!(matches!(
            decide(&s, &attestation("fresh"), &files),
            Decision::Refused {
                reason: "inputs_differ",
                ..
            }
        ));
    }

    #[test]
    fn a_pass_that_took_the_library_as_given_waits_and_one_that_lists_nothing_is_not_listable() {
        let mut library = attestation("module");
        library
            .environment
            .packages
            .insert("mathlib".into(), "0df444a3".into());
        assert!(matches!(
            decide(&spec(), &library, &repository()),
            Decision::Waiting {
                reason: "library_replay_required",
                ..
            }
        ));
        let mut one = attestation("fresh");
        one.steps.truncate(1);
        assert!(matches!(
            decide(&spec(), &one, &repository()),
            Decision::NotListable { reason, .. } if reason == "unchecked"
        ));
    }

    #[test]
    fn the_public_spec_names_its_origin_and_shares_an_id_for_the_same_inputs() {
        let (public, id) = public_spec(
            &spec(),
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_eq!(public["source"], SOURCE);
        assert_eq!(public["origin"]["repo"], "https://github.com/o/r");
        assert_eq!(public["solution"]["text"], PROOF);
        assert!(id.starts_with(&format!("github.com/o/r@{}:proofs/x.lean#", "a".repeat(40))));
        let mut other = spec();
        other["external_id"] = json!("another request");
        let (_, same) = public_spec(
            &other,
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_eq!(id, same);
        other["target"] = json!("other");
        let (_, different) = public_spec(
            &other,
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_ne!(id, different);
    }
}
