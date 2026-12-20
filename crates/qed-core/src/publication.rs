//! Publication of a verified batch item from a public source (ADR 0045): what the worker decides
//! for one item once its source is checked, from the item's sealed private evidence and the blob
//! ids QED read from the repository's commit, and the record the log seals when QED publishes it.
//! Nothing here touches the database.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::attestation::{Attestation, Subject};
use crate::listing;

/// The source id of the public candidates that published items become.
pub const SOURCE: &str = "published-batches";
/// The schema of a [`PublicationRecord`].
pub const RECORD_SCHEMA: &str = "qed.publication/v1";

/// What the log seals when QED publishes a private pass: the pass's attestation, by its SHA-256,
/// bound to the repository and commit where QED found the same files. The public verification
/// carries the attestation itself; its log entry seals this record (ADR 0045).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicationRecord {
    pub schema: String,
    pub attestation_sha256: String,
    pub repository: String,
    pub commit: String,
    /// Each challenge and solution file, in the attestation's order.
    pub files: Vec<PublishedFile>,
    pub licence: PublishedLicence,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<PublishedNotice>,
    /// When QED read the repository at that commit, in RFC 3339.
    pub checked_at: String,
}

/// A file of a published item: where the repository holds it, and its bytes by both hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedFile {
    pub path: String,
    /// `challenge` or `solution`.
    pub role: String,
    /// The git blob id of the file at that path and commit.
    pub blob: String,
    pub sha256: String,
}

/// The licence QED recognised at the repository's root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedLicence {
    pub path: String,
    pub blob: String,
    pub spdx: String,
}

/// The repository's notice file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublishedNotice {
    pub path: String,
    pub blob: String,
}

impl PublicationRecord {
    /// The SHA-256 of the record's canonical JSON (RFC 8785): what the log seals.
    pub fn sha256(&self) -> Result<String, crate::canonical::CanonicalError> {
        crate::canonical::sha256_of_serializable(self)
    }

    /// Whether this record publishes `a`: the same attestation, and each of its pair inputs in
    /// order, by path, role and SHA-256. The commit, licence, notice and file blob ids are only
    /// checked to be well-formed git object ids: the record holds no file bytes to hash.
    pub fn names(&self, a: &Attestation) -> bool {
        let Subject::Pair(pair) = &a.subject else {
            return false;
        };
        self.schema == RECORD_SCHEMA
            && self.attestation_sha256 == a.attestation_sha256
            && self.files.len() == pair.inputs.len()
            && self.files.iter().zip(&pair.inputs).all(|(f, i)| {
                f.path == i.path
                    && f.role == i.role
                    && f.sha256 == i.sha256
                    && crate::git::is_object_id(&f.blob)
            })
            && crate::git::is_object_id(&self.commit)
            && crate::git::is_object_id(&self.licence.blob)
            && self
                .notice
                .as_ref()
                .is_none_or(|n| crate::git::is_object_id(&n.blob))
    }
}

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
    /// Publish the private pass: each file as the record names it, in the attestation's order.
    Publish { files: Vec<PublishedFile> },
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
/// the repository gives its path, and the attestation must name no other input; then the run must
/// list under the rules of its environment.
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
    let named: Vec<(&str, &File)> = pair
        .challenge
        .iter()
        .map(|f| ("challenge", f))
        .chain(std::iter::once(("solution", &pair.solution)))
        .collect();
    if named.len() != subject.inputs.len() {
        return refused(
            "inputs_differ",
            "the item's spec and its run name different files".into(),
        );
    }
    for (role, file) in &named {
        let sealed = subject
            .inputs
            .iter()
            .find(|i| i.role == *role && i.path == file.path);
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
    if listing::library_without_basis(attestation) {
        return Decision::Waiting {
            reason: "library_replay_required",
            detail: library_replay_required(&attestation.environment.id),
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
    // The record lists the files in the attestation's order, so that it reads the same for
    // everyone who checks it against the attestation.
    let files = subject
        .inputs
        .iter()
        .map(|i| PublishedFile {
            path: i.path.clone(),
            role: i.role.clone(),
            blob: files.blob(&i.path).unwrap_or_default().to_string(),
            sha256: i.sha256.clone(),
        })
        .collect();
    Decision::Publish { files }
}

/// Why an item whose run took its library's compiled modules as given, with no basis QED
/// accepts for them, waits, and what to do. A run recorded before QED took the image as given
/// (ADR 0058) names no basis and keeps waiting: QED does not run it again, since a batch item is
/// its client's. A new run of the same files records the basis, when QED takes an image of the
/// environment as given. QED no longer replays libraries (ADR 0058), so in any other environment
/// nothing ends the wait.
pub fn library_replay_required(environment: &str) -> String {
    let what = "its run took the compiled modules of {environment}'s library as given, and its record names neither a replay of that library nor QED's decision to take the library as given, so it cannot be listed (ADR 0021, ADR 0058).";
    let what = what.replace("{environment}", environment);
    if crate::library_basis::GIVEN
        .iter()
        .any(|g| g.environment == environment)
    {
        format!(
            "{what} QED now takes that library as given, and a new run records that: submit the item again in a new batch and publish the new item"
        )
    } else {
        format!(
            "{what} QED takes no image of that environment as given and no longer replays libraries, so a new run of it cannot be listed either"
        )
    }
}

/// The public candidate's spec and external id: the item's spec with this source as its origin.
/// The external id names the repository, the commit, the solution's path and the SHA-256 of the
/// canonical pair inputs and environment, so two clients that publish the same file in the same
/// environment share one candidate.
pub fn public_spec(
    spec: &Value,
    environment: &str,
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
        &json!({"schema": "qed.published-pair-input/v1", "inputs": inputs, "environment": environment}),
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
        let a = attestation("fresh").seal().unwrap();
        let Decision::Publish { files } = decide(&spec(), &a, &repository()) else {
            panic!("published")
        };
        assert_eq!(
            files
                .iter()
                .map(|f| (f.path.as_str(), f.role.as_str()))
                .collect::<Vec<_>>(),
            [
                ("statements/x.lean", "challenge"),
                ("proofs/x.lean", "solution")
            ]
        );
        assert_eq!(files[1].blob, crate::git::blob_id(PROOF.as_bytes()));
        assert_eq!(files[1].sha256, crate::sha256_hex(PROOF.as_bytes()));
        // An input of the run that the spec does not name is refused.
        let mut more = a.clone();
        let Subject::Pair(p) = &mut more.subject else {
            panic!("a pair")
        };
        p.inputs.push(p.inputs[0].clone());
        assert!(matches!(
            decide(&spec(), &more, &repository()),
            Decision::Refused {
                reason: "inputs_differ",
                ..
            }
        ));
    }

    fn record(a: &Attestation, files: Vec<PublishedFile>) -> PublicationRecord {
        PublicationRecord {
            schema: RECORD_SCHEMA.into(),
            attestation_sha256: a.attestation_sha256.clone(),
            repository: "https://github.com/o/r".into(),
            commit: "a".repeat(40),
            files,
            licence: PublishedLicence {
                path: "LICENSE".into(),
                blob: "b".repeat(40),
                spdx: "Apache-2.0".into(),
            },
            notice: None,
            checked_at: "2026-12-13T10:00:00Z".into(),
        }
    }

    /// The record names exactly the attestation it publishes, and its digest is that of its
    /// canonical JSON, the same after a round trip through the database's JSON.
    #[test]
    fn a_record_names_its_attestation_and_hashes_canonically() {
        let a = attestation("fresh").seal().unwrap();
        let Decision::Publish { files } = decide(&spec(), &a, &repository()) else {
            panic!("published")
        };
        let r = record(&a, files);
        assert!(r.names(&a));
        let sha = r.sha256().unwrap();
        let stored: serde_json::Value = serde_json::to_value(&r).unwrap();
        assert!(stored.get("notice").is_none());
        let back: PublicationRecord = serde_json::from_value(stored.clone()).unwrap();
        assert_eq!(back.sha256().unwrap(), sha);
        assert_eq!(crate::canonical::sha256_of(&stored).unwrap(), sha);
        let changes: [fn(&mut PublicationRecord); 5] = [
            |r| r.attestation_sha256 = "0".repeat(64),
            |r| r.files[1].sha256 = "0".repeat(64),
            |r| r.files[0].path = "statements/y.lean".into(),
            |r| {
                r.files.pop();
            },
            |r| r.schema = "qed.publication/v0".into(),
        ];
        for change in changes {
            let mut other = r.clone();
            change(&mut other);
            assert!(!other.names(&a), "{other:?}");
            assert_ne!(other.sha256().unwrap(), sha);
        }
        let mut stored = stored;
        stored["extra"] = json!(1);
        assert!(serde_json::from_value::<PublicationRecord>(stored).is_err());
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

    /// What a waiting item's client is told depends on whether QED takes the environment's
    /// library as given: then a new batch lists, and otherwise nothing does.
    #[test]
    fn a_waiting_item_is_told_whether_a_new_batch_helps() {
        let given = library_replay_required("v4.33.1-fc-9097e2f9");
        assert!(
            given.contains("submit the item again in a new batch"),
            "{given}"
        );
        let other = library_replay_required("v4.40.0-mathlib-0000");
        assert!(other.contains("no longer replays libraries"), "{other}");
        assert!(!other.contains("submit the item again"), "{other}");
    }

    /// A pass on a library QED takes as given (ADR 0058) is published like any verified pass. The
    /// same pass recorded before the decision names no basis and still waits.
    #[test]
    fn a_pass_on_a_library_taken_as_given_is_published() {
        let image = crate::library_basis::tests::given_image();
        let mut given = attestation("module");
        given.environment.id = "v4.33.1-fc-9097e2f9".into();
        given
            .environment
            .packages
            .insert("mathlib".into(), "0df444a3".into());
        given
            .environment
            .images
            .insert("environment".into(), image.clone());
        let before = given.clone();
        given.environment.library =
            crate::library_basis::LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image));
        assert!(matches!(
            decide(&spec(), &given, &repository()),
            Decision::Publish { .. }
        ));
        assert!(matches!(
            decide(&spec(), &before, &repository()),
            Decision::Waiting {
                reason: "library_replay_required",
                ..
            }
        ));
    }

    #[test]
    fn the_public_spec_names_its_origin_and_shares_an_id_for_the_same_inputs() {
        let (public, id) = public_spec(
            &spec(),
            "env",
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
            "env",
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_eq!(id, same);
        other["target"] = json!("other");
        let (_, different) = public_spec(
            &other,
            "env",
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_ne!(id, different);
        let (_, elsewhere) = public_spec(
            &spec(),
            "another env",
            "https://github.com/o/r",
            "github.com/o/r",
            &"a".repeat(40),
        )
        .unwrap();
        assert_ne!(id, elsewhere, "another environment is another candidate");
    }
}
