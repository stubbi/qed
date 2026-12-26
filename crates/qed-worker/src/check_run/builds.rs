//! ADR 0028. The build describes how to produce a binary. The binary pin is a
//! separate check on the result, independent of the enclosing verifier release.
use anyhow::{Context, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pin {
    build: serde_json::Value,
    identity_sha256: String,
    binary_sha256: String,
}

fn pin(kernel: &str) -> anyhow::Result<Pin> {
    let source = match kernel {
        "lean-4.33.1" => include_str!("builds/lean-4.33.1.json"),
        "lean4lean-4.33.1" => include_str!("builds/lean4lean-4.33.1.json"),
        _ => anyhow::bail!("unidentified export kernel {kernel}"),
    };
    let p: Pin = serde_json::from_str(source)?;
    ensure!(
        p.build["schema"] == "qed.kernel-build/v1"
            && p.build["kernel"] == kernel
            && qed_core::canonical::sha256_of(&p.build)? == p.identity_sha256,
        "export kernel build manifest changed"
    );
    Ok(p)
}

pub(super) fn identity(kernel: &str, binary: &str, parser: &str) -> anyhow::Result<String> {
    let p = pin(kernel)?;
    let spec: qed_verify::env::ExportInputSpec =
        serde_json::from_value(p.build["export_input"].clone())
            .context("invalid export command in kernel build manifest")?;
    ensure!(
        binary == p.binary_sha256 && parser == spec.parser.id(),
        "unrecognized export kernel binary or parser"
    );
    Ok(p.identity_sha256)
}

/// A matching executable with different fuel flags is a different check.
pub(super) fn profile(
    kernel: &str,
    binary: &str,
    command: &qed_verify::env::ExportInputSpec,
    lean_revision: &str,
) -> anyhow::Result<()> {
    let p = pin(kernel)?;
    ensure!(
        p.build["toolchain"]["revision"] == lean_revision
            && p.build["export_input"] == serde_json::to_value(command)?
            && p.binary_sha256 == binary,
        "mounted export kernel differs from its pinned build"
    );
    Ok(())
}

/// The queue can outlive a change of policy. Check the exact mounted
/// profile again before reading an export, consulting reuse or taking a slot.
pub(super) fn blocking_defect<'a>(
    records: &'a [super::defects::DefectRecord],
    environment: &str,
    env: &qed_core::attestation::EnvironmentRecord,
    counted: &[(String, String)],
) -> anyhow::Result<Option<&'a super::defects::DefectRecord>> {
    ensure!(environment == env.id, "mounted environment differs");
    if records.is_empty() {
        return Ok(None);
    }
    let mut identities = vec![
        env.id.clone(),
        env.verifier.clone(),
        env.verifier_sha256.clone(),
    ];
    for image in env.images.values() {
        identities.push(image.clone());
        if let Some(sha) = qed_core::library_replay::image_sha256(image) {
            identities.push(sha.into());
            identities.push(format!("sha256:{sha}"));
        }
    }
    for (name, binary) in counted {
        identities.push(binary.clone());
        if env.id == super::entries::FC {
            let p = pin(name)?;
            ensure!(
                p.binary_sha256 == *binary,
                "unexpected counted binary at defect gate"
            );
            identities.push(p.identity_sha256);
        }
    }
    let ids: Vec<_> = identities.iter().map(String::as_str).collect();
    Ok(super::defects::gate(records, &ids))
}

#[cfg(test)]
pub(super) fn fixture(kernel: &str) -> (String, String) {
    let p = pin(kernel).unwrap();
    let spec: qed_verify::env::ExportInputSpec =
        serde_json::from_value(p.build["export_input"].clone()).unwrap();
    (p.binary_sha256, spec.parser.id())
}

/// The kernel as an environment names it, with its pinned export command.
#[cfg(test)]
pub(super) fn spec(kernel: &str) -> qed_verify::env::KernelSpec {
    serde_json::from_value(serde_json::json!({
        "name": kernel, "input": "export", "argv": ["k"], "from": "t", "version": "1",
        "counts": true, "note": "", "export_input": pin(kernel).unwrap().build["export_input"],
    }))
    .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, path::Path};

    #[test]
    fn exact_recipe_inputs_and_distinct_export_pins() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let read = |path: &str| fs::read_to_string(root.join(path)).unwrap();
        let docker = read("deploy/verify/Dockerfile");
        let stage = &docker[docker
            .find("FROM ghcr.io/stubbi/qed-mirror/debian:")
            .unwrap()..];
        let last = "build.sh lean4lean /opt/lean4lean/v4.33.1 /opt/qed-export-input/v4.33.1\n";
        let recipe = &stage[..stage.find(last).unwrap() + last.len()];
        let binaries = read("deploy/verify/keyed-binaries.sha256");
        let profile: serde_json::Value =
            serde_json::from_str(&read("deploy/verify/environments/env-v4.33.1-core.json"))
                .unwrap();
        let mut ids = std::collections::BTreeSet::new();
        for kernel in ["lean-4.33.1", "lean4lean-4.33.1"] {
            let p = pin(kernel).unwrap();
            // Append new identities here. A new output under an existing build is a
            // reproducibility failure even if both copies of the release pin changed.
            let prior = [
                (
                    "8cde213f88f8fdb66a680590092162d40a5e6cb492f9bff1fc976ba7a3dd7487",
                    "4c76bf11aa51135bfe5a466cca2a99e6f86e6e9fb865fdddbd681750a065f516",
                ),
                (
                    "3436cf2f84d4a0b6fc63c769df4e3e5c10e63a09998c610c2c8a146f2585c902",
                    "352ccaedcca97ad6b0cf36178c918378d9c198be90999c37506956dc1023b6df",
                ),
            ];
            assert_eq!(
                prior
                    .iter()
                    .filter(|(id, _)| *id == p.identity_sha256)
                    .map(|(_, digest)| *digest)
                    .collect::<Vec<_>>(),
                [p.binary_sha256.as_str()]
            );
            let b = &p.build;
            assert_eq!(b["recipe_sha256"], qed_core::sha256_hex(recipe.as_bytes()));
            assert_eq!(b["build_image"], recipe.split_whitespace().nth(1).unwrap());
            assert!(recipe.contains(b["toolchain"]["archive_sha256"].as_str().unwrap()));
            if kernel.starts_with("lean4lean") {
                assert!(recipe.contains(b["lean4lean_revision"].as_str().unwrap()));
            }
            let mut required = vec!["export-input/build.sh", "replay/QedModules.lean"];
            if kernel.starts_with("lean4lean") {
                required.extend([
                    "replay/lean4lean.patch",
                    "replay/lean4lean-replay.sha256",
                    "build-lean4lean-view-report.sh",
                    "view-report/QedViewObservation.lean",
                    "view-report/QedLean4leanViewReport.lean",
                    "export-input/lean4lean/QedLean4leanExport.lean",
                    "export-input/lean4lean/QedLean4leanForm.lean",
                ]);
            } else {
                required.extend([
                    "export-input/leanchecker/QedLeancheckerExport.lean",
                    "export-input/leanchecker/QedLeancheckerForm.lean",
                    "export-input/leanchecker/QedCanonicalDump.lean",
                ]);
            }
            for file in required {
                assert!(
                    b["inputs"][format!("deploy/lean/{file}")].is_string(),
                    "{file}"
                );
            }
            for (file, sha) in b["inputs"].as_object().unwrap() {
                assert_eq!(
                    *sha,
                    qed_core::sha256_hex(&fs::read(root.join(file)).unwrap()),
                    "{file}"
                );
            }
            let spec = &profile["kernels"]
                .as_array()
                .unwrap()
                .iter()
                .find(|k| k["name"] == kernel)
                .unwrap()["export_input"];
            assert_eq!(*spec, b["export_input"]);
            let path = spec["argv"][0].as_str().unwrap();
            assert!(
                binaries
                    .lines()
                    .any(|l| l == format!("{}  {path}", p.binary_sha256))
            );
            let mut command: qed_verify::env::ExportInputSpec =
                serde_json::from_value(spec.clone()).unwrap();
            let revision = b["toolchain"]["revision"].as_str().unwrap();
            super::profile(kernel, &p.binary_sha256, &command, revision).unwrap();
            assert!(super::profile(kernel, &p.binary_sha256, &command, "wrong").is_err());
            command.argv.push("--config:whnf=1".into());
            assert!(super::profile(kernel, &p.binary_sha256, &command, revision).is_err());
            let (binary, parser) = fixture(kernel);
            assert!(ids.insert(identity(kernel, &binary, &parser).unwrap()));
            assert!(identity(kernel, &"0".repeat(64), &parser).is_err());
            assert!(identity(kernel, &binary, "wrong").is_err());
        }
    }
}

#[test]
fn active_defects_cover_mounted_binaries_builds_verifier_and_image() {
    use super::defects::{DefectRecord, Effect};
    let env = super::tests::environment();
    let kernel = "lean-4.33.1";
    let counted = [(kernel.into(), fixture(kernel).0)];
    for affects in [
        &["8cde213f88f8fdb66a680590092162d40a5e6cb492f9bff1fc976ba7a3dd7487"],
        &["4c76bf11aa51135bfe5a466cca2a99e6f86e6e9fb865fdddbd681750a065f516"],
        &["qed-verify test"],
        &["eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"],
        &["ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654ab24a654"],
    ] {
        let d = DefectRecord {
            id: "bad",
            effect: Effect::MayAccept,
            affects,
            supersedes: &[],
            fixed_by: None,
        };
        let fixed = DefectRecord {
            id: "cleared",
            effect: Effect::MayFault,
            supersedes: &["bad"],
            ..d
        };
        assert_eq!(
            blocking_defect(&[d], &env.id, &env, &counted)
                .unwrap()
                .unwrap()
                .id,
            "bad"
        );
        assert!(
            blocking_defect(&[d, fixed], &env.id, &env, &counted)
                .unwrap()
                .is_none()
        );
        assert!(
            blocking_defect(&[d], &env.id, &env, &[(kernel.into(), "unexpected".into())]).is_err()
        );
    }
}
