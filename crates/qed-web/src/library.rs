//! What pages and the API say of the compiled library under a run's own modules (ADR 0021,
//! ADR 0048, ADR 0058). A run in a library environment replays only its own modules; its kernels
//! count when QED takes the library image as given, or when the run names a replay of it.

use qed_core::read::verifications::{RunLibrary, run_library};
use sqlx::PgPool;
use uuid::Uuid;

use crate::responses as r;

/// The note of an `unchecked` theorem whose run took its library as given with no basis: its
/// counted kernels accepted it, so the generic note would contradict them.
pub const UNCHECKED_API: &str = "This theorem's run replayed only its own modules, on top of its library's compiled modules. Its record names neither a replay of that library nor QED's decision to take the library as given, so QED counts none of its kernels and does not list the theorem (docs/decisions/0021-library-module-replay.md, docs/decisions/0058-library-images-taken-as-given.md). A new run in an environment whose library QED takes as given can list it. kernel_verdicts shows what each kernel of this run did.";

/// The same, as the theorem's page says it.
pub const UNCHECKED_PAGE: &str = "Its run checked only its own modules, on top of its library's compiled modules. Its record names neither a replay of that library nor QED's decision to take the library as given, so QED does not list it.";

/// What the library under run `verification` rests on. A listed record's run is read only when
/// its environment's `packages` hold a library; an `unchecked` one's is always read, since its
/// note says why its kernels count for nothing, as the attestation alone decides.
pub async fn of_run(
    db: &PgPool,
    packages: Option<&serde_json::Value>,
    verification: Option<Uuid>,
    unchecked: bool,
) -> Result<RunLibrary, sqlx::Error> {
    let has_library = packages
        .and_then(|p| p.as_object())
        .is_some_and(|p| !p.is_empty());
    match verification {
        Some(v) if has_library || unchecked => run_library(db, v).await,
        _ => Ok(RunLibrary::None),
    }
}

/// What the counted kernels checked of a run in a library environment. A theorem of the run that
/// is the same, proof included, as one the library declares is taken from the library and not
/// checked again (`QedModules.toReplay`, docs/verification.md).
const OWN_MODULES: &str = "Every counted kernel checked each declaration of the run's own modules, except a theorem identical to one the library declares, which they take from the library.";

/// What a listed record says of its library, under its kernels: `None` when its run took no
/// library as given. A run on a library QED takes as given that also names a replay of it says
/// both; no run recorded since ADR 0058 names a replay.
pub fn listed_note(environment: &str, library: &RunLibrary) -> Option<String> {
    let replayed = format!(
        "The same kernels replayed every module of the library under them, {environment}, in a replay QED holds (ADR 0048)."
    );
    match library {
        RunLibrary::None | RunLibrary::WithoutBasis => None,
        RunLibrary::Replayed { .. } => Some(format!("{OWN_MODULES} {replayed}")),
        RunLibrary::Given {
            replay_set_sha256, ..
        } => {
            let given = format!(
                "{OWN_MODULES} QED takes the library under them, {environment}, as given. {}",
                qed_core::library_basis::GUARANTEE
            );
            Some(match replay_set_sha256 {
                Some(_) => format!("{given} {replayed}"),
                None => given,
            })
        }
    }
}

/// What a run's page says of its library, beside its environment.
pub fn rail(library: &RunLibrary) -> Option<&'static str> {
    match library {
        RunLibrary::None => None,
        RunLibrary::Replayed { .. } => Some("Replayed by the same kernels (ADR 0048)"),
        RunLibrary::Given {
            replay_set_sha256: Some(_),
            ..
        } => Some(
            "Taken as given: QED's own build, which Lean's kernel checked at build time; QED's counted kernels do not check it again (ADR 0058). Also replayed by the same kernels (ADR 0048)",
        ),
        RunLibrary::Given {
            replay_set_sha256: None,
            ..
        } => Some(
            "Taken as given: QED's own build, which Lean's kernel checked at build time; QED's counted kernels do not check it again (ADR 0058)",
        ),
        RunLibrary::WithoutBasis => Some("No basis, so the kernels count for nothing (ADR 0021)"),
    }
}

/// The API's `environment.library`.
pub fn json(environment: &str, library: &RunLibrary) -> Option<r::Library> {
    let basis = library.basis()?;
    let note = listed_note(environment, library).unwrap_or_else(|| {
        "Its record names neither a replay of this library nor QED's decision to take it as given, so the run's kernels count for nothing and its declarations are unchecked (ADR 0021).".to_string()
    });
    Some(match library {
        RunLibrary::Given {
            record,
            replay_set_sha256,
        } => r::Library {
            basis,
            image: Some(record.image.clone()),
            decision: Some(record.decision.clone()),
            replay_set_sha256: replay_set_sha256.clone(),
            note,
        },
        RunLibrary::Replayed { replay_set_sha256 } => r::Library {
            basis,
            image: None,
            decision: None,
            replay_set_sha256: Some(replay_set_sha256.clone()),
            note,
        },
        RunLibrary::None | RunLibrary::WithoutBasis => r::Library {
            basis,
            image: None,
            decision: None,
            replay_set_sha256: None,
            note,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn given(replayed: bool) -> RunLibrary {
        let image = format!(
            "ghcr.io/stubbi/qed-env@sha256:{}",
            qed_core::library_basis::GIVEN[0].image_sha256
        );
        RunLibrary::Given {
            record: qed_core::library_basis::LibraryRecord::of("v4.33.1-fc-9097e2f9", Some(&image))
                .unwrap(),
            replay_set_sha256: replayed.then(|| "a".repeat(64)),
        }
    }

    /// A record whose library QED takes as given says so, names the image, and never says that
    /// QED checked the library.
    #[test]
    fn a_library_taken_as_given_is_named_and_never_called_checked() {
        let env = "v4.33.1-fc-9097e2f9";
        let note = listed_note(env, &given(false)).unwrap();
        assert!(note.contains("QED takes the library under them, v4.33.1-fc-9097e2f9, as given"));
        assert!(note.contains(qed_core::library_basis::GUARANTEE));
        let j = json(env, &given(false)).unwrap();
        assert_eq!(j.basis, "given");
        assert!(
            j.image
                .unwrap()
                .ends_with(qed_core::library_basis::GIVEN[0].image_sha256)
        );
        assert_eq!(
            j.decision.as_deref(),
            Some(qed_core::library_basis::DECISION)
        );
        assert!(j.replay_set_sha256.is_none());
        // A run that also names a sealed replay says both.
        let both = listed_note(env, &given(true)).unwrap();
        assert!(both.contains("as given"), "{both}");
        assert!(
            both.contains("replayed every module of the library"),
            "{both}"
        );
        assert!(rail(&given(true)).unwrap().contains("Taken as given"));
        assert!(rail(&given(true)).unwrap().contains("Also replayed"));
        assert!(!rail(&given(false)).unwrap().contains("replayed"));
        // A theorem the library already has is not checked again, and the note says so.
        assert!(note.contains("except a theorem identical to one the library declares"));
        assert!(listed_note(env, &RunLibrary::WithoutBasis).is_none());
        assert_eq!(json(env, &RunLibrary::WithoutBasis).unwrap().basis, "none");
        assert!(json(env, &RunLibrary::None).is_none());
    }
}
