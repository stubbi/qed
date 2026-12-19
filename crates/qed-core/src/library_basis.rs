//! What the compiled library of a library environment rests on (ADR 0058).
//!
//! A run in a library environment replays only its own modules and takes the library image's
//! compiled modules as given (ADR 0021). Its counted kernels count only when the library has a
//! basis QED accepts:
//!
//! - `given`: the image is one [`GIVEN`] names, by environment and image digest. QED built it from
//!   sources pinned by commit, and QED's counted kernels do not check its modules again
//!   ([`GUARANTEE`]; the owner's decision of 19 Dec 2026, ADR 0058). Lean's kernel checked each
//!   declaration while QED compiled it unless a source or a package option turned that check off
//!   (`debug.skipKernelTC`, or a metaprogram that adds a declaration with
//!   `addDeclWithoutChecking`). A recorded one-time scan of the pinned sources and package options
//!   for those is what supports the build-time check (ADR 0058, decided, built in a later change);
//!   it is a signal, not a proof;
//! - `replayed`: every other image. The run's kernels count only when its attestation names a
//!   sealed replay of the image by the same kernels that QED holds (ADR 0048). QED no longer
//!   replays images, so no new run on such an image lists.
//!
//! The table is code, so that a change of what QED trusts is a reviewed change with a second
//! reviewer (AGENTS.md, "One trust boundary"), and the listing rule can check it without the
//! database or the worker's configuration. A rebuilt image has another digest and is `replayed`
//! until a change names it here.

use serde::{Deserialize, Serialize};

use crate::library_replay::image_sha256;

/// The decision that takes an image as given, as an attestation names it.
pub const DECISION: &str = "docs/decisions/0058-library-images-taken-as-given.md";

/// What a run on a library QED takes as given rests on, in the words the decision, the
/// attestation, the pages and the docs use. "Lean's kernel checked at build time" holds where no
/// pinned source or package option turned the check off; the one-time scan of the pinned sources
/// that ADR 0058 records for each image is what supports it, as a signal and not a proof.
pub const GUARANTEE: &str = "Library constants rest on QED's own build of the pinned sources, which Lean's kernel checked at build time; QED's counted kernels do not check them again (ADR 0058).";

/// A library image QED takes as given.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Given {
    /// The environment the image serves, as `environments.id`.
    pub environment: &'static str,
    /// The image's digest, without `sha256:`.
    pub image_sha256: &'static str,
}

/// The library images QED takes as given. Formal Conjectures 9097e2f9 with Mathlib 0df444a3,
/// Batteries, Aesop and the rest at the commits of `deploy/environments/v4.33.1-fc-9097e2f9`,
/// built from source by the Library images workflow and repacked into one library directory
/// (ADR 0019, ADR 0033).
pub const GIVEN: &[Given] = &[Given {
    environment: "v4.33.1-fc-9097e2f9",
    image_sha256: "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef",
}];

/// What a library environment's compiled library rests on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Basis {
    /// QED takes the image as given and does not check its modules again (ADR 0058).
    Given,
    /// The run's kernels count only on a sealed replay of the image (ADR 0048).
    Replayed,
}

impl Basis {
    pub fn as_str(self) -> &'static str {
        match self {
            Basis::Given => "given",
            Basis::Replayed => "replayed",
        }
    }
}

/// The basis of the library image `image` (a reference pinned by digest) in `environment`:
/// `given` only when [`GIVEN`] names both.
pub fn basis(environment: &str, image: &str) -> Basis {
    match image_sha256(image) {
        Some(digest) => basis_of_digest(environment, digest),
        None => Basis::Replayed,
    }
}

/// [`basis`], for an image named by its digest alone (64 hexadecimal digits).
pub fn basis_of_digest(environment: &str, image_sha256: &str) -> Basis {
    if GIVEN
        .iter()
        .any(|g| g.environment == environment && g.image_sha256 == image_sha256)
    {
        Basis::Given
    } else {
        Basis::Replayed
    }
}

/// What an attestation records of a library taken as given (`environment.library`): the basis,
/// the image by digest, the decision and what that means. Only a `given` library is recorded, so
/// the attestations of every other environment keep their form and digests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryRecord {
    pub basis: Basis,
    /// The library image, pinned by digest, as `environment.images.environment`.
    pub image: String,
    /// The decision that takes it as given ([`DECISION`]).
    pub decision: String,
    /// What the run's library constants rest on ([`GUARANTEE`]), so that a reader of the record
    /// alone sees that QED's kernels did not check them.
    pub note: String,
}

impl LibraryRecord {
    /// The record of a run in `environment` that mounts the library image `image`: `Some` only
    /// when the image is taken as given.
    pub fn of(environment: &str, image: Option<&str>) -> Option<LibraryRecord> {
        let image = image?;
        (basis(environment, image) == Basis::Given).then(|| LibraryRecord {
            basis: Basis::Given,
            image: image.to_string(),
            decision: DECISION.to_string(),
            note: GUARANTEE.to_string(),
        })
    }

    /// Well formed: `given`, an image pinned by digest, a decision and a note.
    pub fn valid(&self) -> bool {
        self.basis == Basis::Given
            && image_sha256(&self.image).is_some()
            && !self.decision.is_empty()
            && !self.note.is_empty()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// The image reference of the library QED takes as given.
    pub fn given_image() -> String {
        format!("ghcr.io/stubbi/qed-env@sha256:{}", GIVEN[0].image_sha256)
    }

    #[test]
    fn only_the_named_environment_and_image_are_given() {
        let image = given_image();
        assert_eq!(basis("v4.33.1-fc-9097e2f9", &image), Basis::Given);
        // Another environment, another digest, or no digest: replayed.
        assert_eq!(basis("v4.33.1-fc-00000000", &image), Basis::Replayed);
        let other = format!("ghcr.io/stubbi/qed-env@sha256:{}", "a".repeat(64));
        assert_eq!(basis("v4.33.1-fc-9097e2f9", &other), Basis::Replayed);
        assert_eq!(
            basis("v4.33.1-fc-9097e2f9", "ghcr.io/stubbi/qed-env:latest"),
            Basis::Replayed
        );
        assert_eq!(
            basis("v4.33.1-fc-9097e2f9", GIVEN[0].image_sha256),
            Basis::Replayed
        );
    }

    #[test]
    fn a_record_names_the_image_and_the_decision() {
        let image = given_image();
        let r = LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image)).unwrap();
        assert!(r.valid());
        assert_eq!(r.image, image);
        assert_eq!(r.decision, DECISION);
        assert_eq!(
            serde_json::to_value(&r).unwrap(),
            serde_json::json!({"basis": "given", "image": image, "decision": DECISION,
                               "note": GUARANTEE})
        );
        assert!(LibraryRecord::of("v4.33.1-fc-9097e2f9", None).is_none());
        assert!(LibraryRecord::of("v4.33.1-core", Some(&image)).is_none());
        let mut replayed = r.clone();
        replayed.basis = Basis::Replayed;
        assert!(!replayed.valid());
        let mut unpinned = r;
        unpinned.image = "ghcr.io/stubbi/qed-env:latest".into();
        assert!(!unpinned.valid());
    }

    /// The decision the records name exists, so that a reader of an attestation finds it.
    #[test]
    fn the_decision_is_in_the_repository() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert!(root.join(DECISION).is_file(), "{DECISION}");
    }
}
