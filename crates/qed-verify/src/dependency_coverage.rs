//! Trusted evidence from the parsed export and the measured declarations of ordinary modules.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::export::{Export, Kind, STANDARD_AXIOMS, hx};

/// Names reported by the measured Lean module reader. They are not inferred from descriptions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObservedModuleDeclarations {
    pub module: String,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseDeclarationEvidence {
    pub name: String,
    pub kind: String,
    pub type_sha256: String,
    pub statement_sha256: String,
    pub value_sha256: Option<String>,
    pub local_sha256: String,
    pub axioms: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseModuleEvidence {
    pub module: String,
    pub declarations: Vec<BaseDeclarationEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseAxiomEvidence {
    pub export_sha256: String,
    pub modules: Vec<BaseModuleEvidence>,
}

/// Bind every measured declaration of the selected, ordinary base modules to the parsed export.
/// This does not establish completeness of the module observation or kernel coverage; the caller
/// must establish those separately before the evidence can authorize any incremental replay.
pub fn checked_base_declarations(
    export: &Export,
    expected_modules: &[String],
    observed: &[ObservedModuleDeclarations],
) -> Result<BaseAxiomEvidence, String> {
    checked_declarations(export, expected_modules, observed, true, 16)
}

/// Ordinary package libraries may include aggregator modules containing only imports.
/// Their independently observed empty declaration inventory is retained, not inferred.
pub fn checked_package_declarations(
    export: &Export,
    expected_modules: &[String],
    observed: &[ObservedModuleDeclarations],
) -> Result<BaseAxiomEvidence, String> {
    checked_declarations(export, expected_modules, observed, false, 16)
}

/// The dependent package profile checks the entire flattened module roster. Each of
/// the at most five admitted dependencies and the own package has at most 16 modules.
/// Declaration count and axiom policy are unchanged from the leaf profile.
pub fn checked_dependent_package_declarations(
    export: &Export,
    expected_modules: &[String],
    observed: &[ObservedModuleDeclarations],
) -> Result<BaseAxiomEvidence, String> {
    checked_declarations(
        export,
        expected_modules,
        observed,
        false,
        16 * (1 + crate::import_observation::MAX_PACKAGE_DEPENDENCIES),
    )
}

fn checked_declarations(
    export: &Export,
    expected_modules: &[String],
    observed: &[ObservedModuleDeclarations],
    require_nonempty: bool,
    max_modules: usize,
) -> Result<BaseAxiomEvidence, String> {
    const MAX_DECLARATIONS: usize = 4096;
    const MAX_NAME_BYTES: usize = 512;
    if expected_modules.is_empty()
        || expected_modules.len() > max_modules
        || expected_modules.len() != observed.len()
    {
        return Err("base module observation does not match selected modules".into());
    }
    let mut seen_modules = BTreeSet::new();
    let mut seen_names = BTreeSet::new();
    let mut modules = Vec::with_capacity(observed.len());
    for (expected, observed) in expected_modules.iter().zip(observed) {
        if expected != &observed.module
            || expected.is_empty()
            || expected.len() > MAX_NAME_BYTES
            || !seen_modules.insert(expected)
            || (require_nonempty && observed.names.is_empty())
        {
            return Err("base module observation is missing, repeated or out of order".into());
        }
        let mut declarations = Vec::new();
        for name in &observed.names {
            if name.is_empty()
                || name.len() > MAX_NAME_BYTES
                || seen_names.len() >= MAX_DECLARATIONS
                || !seen_names.insert(name)
            {
                return Err("base declaration names are missing, repeated or exceed limits".into());
            }
            let index = export
                .index_of(name)
                .ok_or_else(|| format!("base declaration {name} is missing from the export"))?;
            let c = &export.consts[index];
            let axioms = export.axioms(index);
            if c.kind == Kind::Axiom
                || export.is_unchecked(index)
                || export.statement_rests_on_sorry(index)
                || export.proof_mentions_sorry(index)
                || axioms
                    .iter()
                    .any(|a| !STANDARD_AXIOMS.contains(&a.as_str()))
            {
                return Err(format!(
                    "base declaration {name} is not unconditionally checked"
                ));
            }
            let value = export.value_hash(c);
            if matches!(c.kind, Kind::Def | Kind::Thm | Kind::Opaque) && value.is_none() {
                return Err(format!("base declaration {name} has no exported value"));
            }
            declarations.push(BaseDeclarationEvidence {
                name: name.clone(),
                kind: c.kind.as_str().into(),
                type_sha256: hx(&export.type_hash(c)),
                statement_sha256: hx(&export.statement_hash(index)),
                value_sha256: value.as_ref().map(hx),
                local_sha256: hx(&export.local_hash(index)),
                axioms,
            });
        }
        modules.push(BaseModuleEvidence {
            module: observed.module.clone(),
            declarations,
        });
    }
    Ok(BaseAxiomEvidence {
        export_sha256: export.sha256.clone(),
        modules,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::{Export, Limits};

    const ORDINARY: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"fixture","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"Base"}}
{"in":2,"str":{"pre":1,"str":"identity"}}
{"in":3,"str":{"pre":0,"str":"P"}}
{"in":4,"str":{"pre":0,"str":"h"}}
{"ie":0,"sort":0}
{"ie":1,"bvar":0}
{"ie":2,"bvar":1}
{"ie":3,"forallE":{"name":4,"type":1,"body":2,"binderInfo":"default"}}
{"ie":4,"forallE":{"name":3,"type":0,"body":3,"binderInfo":"default"}}
{"ie":5,"lam":{"name":4,"type":1,"body":1,"binderInfo":"default"}}
{"ie":6,"lam":{"name":3,"type":0,"body":5,"binderInfo":"default"}}
{"thm":{"name":2,"levelParams":[],"type":4,"value":6,"all":[2]}}
"#;

    fn module(names: &[&str]) -> ObservedModuleDeclarations {
        ObservedModuleDeclarations {
            module: "Base".into(),
            names: names.iter().map(|n| (*n).into()).collect(),
        }
    }

    #[test]
    #[ignore = "requires actual pinned observer and exporter fixtures at QED_PLANNED_COVERAGE_SAMPLE"]
    fn actual_planned_exports_cover_every_ordinary_declaration() {
        let dir = std::path::PathBuf::from(std::env::var("QED_PLANNED_COVERAGE_SAMPLE").unwrap());
        for case in ["base", "fresh-1", "fresh-2"] {
            let root = dir.join(case);
            let challenge_names = match case {
                "base" => vec![
                    "QedRegistryBaseA20261208".to_string(),
                    "QedRegistryBaseB20261208".to_string(),
                ],
                "fresh-1" => vec!["QedRegistryFresh120261208".to_string()],
                _ => vec!["QedRegistryFresh220261208".to_string()],
            };
            let mut observed = Vec::new();
            for name in &challenge_names {
                let report = crate::import_observation::read(
                    &root.join("reports").join(format!("lean-{name}.json")),
                )
                .unwrap();
                observed.push(ObservedModuleDeclarations {
                    module: name.clone(),
                    names: report.target_run_declared_names.unwrap(),
                });
            }
            let export = Export::parse(
                std::fs::File::open(root.join("exports/challenge.ndjson")).unwrap(),
                Limits::default(),
            )
            .unwrap();
            let coverage = checked_base_declarations(&export, &challenge_names, &observed).unwrap();
            assert_eq!(coverage.modules.len(), challenge_names.len());
            let solution =
                crate::import_observation::read(&root.join("reports/lean-QedSubmission.json"))
                    .unwrap();
            let export = Export::parse(
                std::fs::File::open(root.join("exports/solution.ndjson")).unwrap(),
                Limits::default(),
            )
            .unwrap();
            let coverage = checked_base_declarations(
                &export,
                &["QedSubmission".into()],
                &[ObservedModuleDeclarations {
                    module: "QedSubmission".into(),
                    names: solution.target_run_declared_names.unwrap(),
                }],
            )
            .unwrap();
            assert_eq!(coverage.modules[0].declarations.len(), 1);
            assert!(coverage.modules[0].declarations[0].axioms.is_empty());
            assert!(coverage.modules[0].declarations[0].value_sha256.is_some());
        }
    }

    #[test]
    #[ignore = "requires native registry example reports and toolchain manifest"]
    fn actual_registry_example_is_eligible_for_ordinary_coverage() {
        use crate::import_observation::{FrozenImportHashes, Mode, Observer, Root, RootRole, read};
        let dir =
            std::path::PathBuf::from(std::env::var_os("QED_REGISTRY_EXAMPLE_FIXTURE").unwrap());
        let toolchain = qed_core::package::ToolchainManifest::from_canonical(
            &std::fs::read(std::env::var_os("QED_FROZEN_TOOLCHAIN_MANIFEST").unwrap()).unwrap(),
        )
        .unwrap();
        let names =
            ["QedRegistryBase", "QedRegistryListSum", "QedRegistryScalar"].map(str::to_owned);
        let mut observed = Vec::new();
        for (kind, observer) in [("lean", Observer::Lean), ("lean4lean", Observer::Lean4Lean)] {
            let raw = dir.join(format!("raw-{kind}"));
            let report = read(&raw.join("fresh.json")).unwrap();
            let roots = report
                .roots
                .iter()
                .cloned()
                .zip([RootRole::Toolchain, RootRole::Solution, RootRole::Synthetic])
                .map(|(path, role)| Root { path, role })
                .collect::<Vec<_>>();
            let release = roots[0].path.parent().unwrap().parent().unwrap();
            let mut fresh_hashes =
                FrozenImportHashes::new(release, &toolchain, &toolchain.digest().unwrap(), &roots)
                    .unwrap();
            let fresh = fresh_hashes
                .bind(report, Mode::Fresh, "QedRoot", observer)
                .unwrap();
            let mut module_hashes = FrozenImportHashes::new(
                release,
                &toolchain,
                &toolchain.digest().unwrap(),
                &roots[..2],
            )
            .unwrap();
            for (i, name) in names.iter().enumerate() {
                let bound = module_hashes
                    .bind(
                        read(&raw.join(format!("{i}.json"))).unwrap(),
                        Mode::Module,
                        name,
                        observer,
                    )
                    .unwrap();
                crate::import_coverage::check_package_ordinary_coverage(&fresh, &bound, observer)
                    .unwrap();
                let current = ObservedModuleDeclarations {
                    module: name.clone(),
                    names: bound.observation.target_run_declared_names.unwrap(),
                };
                if observer == Observer::Lean {
                    observed.push(current);
                } else {
                    assert_eq!(observed[i], current);
                }
            }
        }
        let export = Export::parse(
            std::fs::File::open(dir.join("project.ndjson")).unwrap(),
            Limits::default(),
        )
        .unwrap();
        let coverage = checked_package_declarations(&export, &names, &observed).unwrap();
        assert_eq!(
            coverage
                .modules
                .iter()
                .map(|m| m.declarations.len())
                .collect::<Vec<_>>(),
            [0, 3, 2]
        );
        println!(
            "{} independently observed declarations in {} modules",
            5,
            coverage.modules.len()
        );
    }

    #[test]
    fn exact_observed_base_declarations_bind_values_and_axioms() {
        let export = Export::parse(ORDINARY.as_bytes(), Limits::default()).unwrap();
        let evidence =
            checked_base_declarations(&export, &["Base".into()], &[module(&["Base.identity"])])
                .unwrap();
        assert_eq!(evidence.export_sha256, export.sha256);
        assert_eq!(evidence.modules.len(), 1);
        let actual = &evidence.modules[0].declarations[0];
        assert_eq!(actual.name, "Base.identity");
        assert_eq!(actual.kind, "theorem");
        assert!(actual.axioms.is_empty());
        assert_eq!(actual.value_sha256.as_ref().unwrap().len(), 64);
        assert_eq!(actual.local_sha256.len(), 64);
    }

    #[test]
    fn ordinary_package_retains_empty_observed_aggregator() {
        let export = Export::parse(ORDINARY.as_bytes(), Limits::default()).unwrap();
        let empty = module(&[]);
        let selected = ["Base".into()];
        assert!(
            checked_base_declarations(&export, &selected, std::slice::from_ref(&empty)).is_err()
        );
        let evidence = checked_package_declarations(&export, &selected, &[empty]).unwrap();
        assert_eq!(evidence.modules.len(), 1);
        assert!(evidence.modules[0].declarations.is_empty());
        assert_eq!(evidence.export_sha256, export.sha256);
    }

    #[test]
    fn missing_duplicate_or_wrong_module_does_not_establish_coverage() {
        let export = Export::parse(ORDINARY.as_bytes(), Limits::default()).unwrap();
        for bad in [
            vec![],
            vec![module(&[])],
            vec![module(&["Base.absent"])],
            vec![module(&["Base.identity", "Base.identity"])],
        ] {
            assert!(checked_base_declarations(&export, &["Base".into()], &bad).is_err());
        }
        assert!(
            checked_base_declarations(&export, &["Other".into()], &[module(&["Base.identity"])])
                .is_err()
        );
    }

    #[test]
    fn a_declared_axiom_is_not_an_unconditional_dependency() {
        let ordinary = ORDINARY.replace(
            r#"{"thm":{"name":2,"levelParams":[],"type":4,"value":6,"all":[2]}}"#,
            r#"{"axiom":{"name":2,"levelParams":[],"type":4,"isUnsafe":false}}"#,
        );
        let export = Export::parse(ordinary.as_bytes(), Limits::default()).unwrap();
        assert!(
            checked_base_declarations(&export, &["Base".into()], &[module(&["Base.identity"])])
                .is_err()
        );
    }
}
