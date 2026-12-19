//! The verifier a refusal is decided under (`qed_core::refusal`, docs/verification.md,
//! "Refusals").

use std::collections::BTreeMap;

use crate::app::App;
use crate::config::Environments;

/// The verifier this worker runs, as a run's refusal records it and as the fault sweep compares
/// it: the SHA-256 of its verify image, its default environment, and each environment it serves
/// with that environment's images. Every worker of a deployment runs the same one. A new verify
/// image gives another; it is built whenever the verifier's code changes, the input and capture
/// policies included. So does an environment that is added, changed or removed: a candidate's run
/// may then take another environment, or link a package it fetched. Which environment a candidate
/// takes is the worker's own code (`Environments::choose`) and is not part of it.
pub fn verifier(app: &App) -> String {
    verifier_of(
        &app.config.verify_image,
        app.config.default_environment.as_deref(),
        &app.environments,
    )
}

fn verifier_of(
    verify_image: &str,
    default_environment: Option<&str>,
    environments: &Environments,
) -> String {
    let environments: BTreeMap<&str, &BTreeMap<String, String>> = environments
        .by_id
        .iter()
        .map(|(id, (env, _, _))| (id.as_str(), &env.images))
        .collect();
    let served = serde_json::json!({
        "verify_image": verify_image,
        "default_environment": default_environment,
        "environments": environments,
    });
    qed_core::sha256_hex(served.to_string().as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verifier_changes_with_its_image_and_its_environments() {
        let core: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let reference = qed_verify::env::Reference {
            toolchain: core.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: Default::default(),
        };
        let mut environments = Environments {
            by_id: Default::default(),
        };
        environments.by_id.insert(
            core.id.clone(),
            (core.clone(), reference.clone(), String::new()),
        );
        let image = "ghcr.io/stubbi/qed-verify@sha256:1";
        let v = verifier_of(image, None, &environments);
        assert_eq!(v.len(), 64);
        assert_eq!(
            v,
            verifier_of(image, None, &environments),
            "the same each time"
        );
        assert_ne!(
            v,
            verifier_of("ghcr.io/stubbi/qed-verify@sha256:2", None, &environments)
        );
        assert_ne!(v, verifier_of(image, Some(&core.id), &environments));
        // Another environment, such as one that provides a package the core one fetches.
        let mut library = core.clone();
        library.id = "v4.33.1-library".into();
        environments.by_id.insert(
            library.id.clone(),
            (library.clone(), reference, String::new()),
        );
        let added = verifier_of(image, None, &environments);
        assert_ne!(v, added);
        let pinned = environments.by_id.get_mut(&library.id).unwrap();
        pinned
            .0
            .images
            .insert("library".into(), "ghcr.io/stubbi/qed-env@sha256:3".into());
        assert_ne!(added, verifier_of(image, None, &environments));
    }

    /// A release that changes the capture policy ships a new verify image. That moves the
    /// verifier and the registry build profile together, as `RegistryRuntime::load` derives the
    /// profile from the core environment's verify image, which is `QED_VERIFY_IMAGE`
    /// (`Environments::bind_verify_image`). So a capture's refusal needs no verifier of its own:
    /// the profile its ledger row is keyed by already names the image.
    #[test]
    fn a_new_verify_image_moves_the_verifier_and_the_capture_profile_together() {
        use qed_core::package::{RegistryBuildProfile, StrictDependencyReadback};

        let core: qed_verify::env::Environment = serde_json::from_str(include_str!(
            "../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        let reference = qed_verify::env::Reference {
            toolchain: core.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: Default::default(),
        };
        let served = |image: &str| {
            let mut environments = Environments {
                by_id: Default::default(),
            };
            environments.by_id.insert(
                core.id.clone(),
                (core.clone(), reference.clone(), String::new()),
            );
            environments.bind_verify_image(image).unwrap();
            let (env, _, _) = &environments.by_id[&core.id];
            let digest = StrictDependencyReadback::pinned_digest(&env.images["verify"]).unwrap();
            let profile = RegistryBuildProfile::new("leanprover/lean4:v4.33.1", digest)
                .unwrap()
                .digest()
                .unwrap();
            (verifier_of(image, None, &environments), profile)
        };
        let old = served(&format!(
            "ghcr.io/stubbi/qed-verify@sha256:{}",
            "a".repeat(64)
        ));
        let new = served(&format!(
            "ghcr.io/stubbi/qed-verify@sha256:{}",
            "b".repeat(64)
        ));
        assert_ne!(old.0, new.0, "a new verifier");
        assert_ne!(old.1, new.1, "a new capture profile");
    }
}
