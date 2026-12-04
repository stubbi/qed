//! Which of QED's environments can check a project, from what the source says about it: its
//! `lean-toolchain` and the package revisions its Lake manifest pins. The rule is the run's own
//! (`qed_verify::pipeline`): the toolchain must be the environment's, a package the environment
//! provides must be pinned at the environment's revision, and Mathlib is never built from source
//! in a run, so a project that needs Mathlib needs an environment that has it.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

/// What an adapter needs to know of an environment (`env-*.json`); the rest of the file is the
/// run's business.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct EnvSummary {
    pub id: String,
    pub toolchain: String,
    #[serde(default)]
    pub packages: BTreeMap<String, String>,
}

/// The package a project needs that no run builds from source.
const NEVER_BUILT: &str = "mathlib";

impl EnvSummary {
    pub fn of(envs: &crate::config::Environments) -> Vec<EnvSummary> {
        envs.by_id
            .values()
            .map(|(e, _, _)| EnvSummary {
                id: e.id.clone(),
                toolchain: e.toolchain.clone(),
                packages: e.packages.clone(),
            })
            .collect()
    }

    /// The environments of `env-*.json` files in `dir`, or of a JSON file holding a list of them.
    pub fn load(path: &Path) -> anyhow::Result<Vec<EnvSummary>> {
        let read =
            |p: &Path| -> anyhow::Result<String> { super::catalogue::read_file_max(p, 16 << 20) };
        if path.is_file() {
            return Ok(serde_json::from_str(&read(path)?)?);
        }
        let mut out = Vec::new();
        if path.is_dir() {
            let mut files: Vec<_> = std::fs::read_dir(path)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with("env-") && n.ends_with(".json"))
                })
                .collect();
            files.sort();
            for f in files {
                out.push(serde_json::from_str(&read(&f)?)?);
            }
        }
        Ok(out)
    }
}

/// The environment to check a project in: one of `toolchain` that agrees with every package the
/// project pins (`deps`, name and revision) and provides Mathlib if the project needs it; of
/// those, the one with the fewest packages the project does not use. The error is the reason to
/// skip it, naming what QED has.
pub fn choose<'a>(
    envs: &'a [EnvSummary],
    toolchain: &str,
    deps: &[(String, String)],
) -> Result<&'a EnvSummary, String> {
    let toolchain = toolchain.trim();
    let needs = |name: &str| {
        deps.iter()
            .find(|(n, _)| n == name)
            .map(|(_, r)| r.as_str())
    };
    let fits = |e: &EnvSummary| {
        e.toolchain == toolchain
            && deps
                .iter()
                .all(|(n, r)| e.packages.get(n).is_none_or(|have| have == r))
            && needs(NEVER_BUILT).is_none_or(|_| e.packages.contains_key(NEVER_BUILT))
    };
    envs.iter()
        .filter(|e| fits(e))
        .min_by_key(|e| {
            let unused = e.packages.keys().filter(|k| needs(k).is_none()).count();
            (unused, e.id.clone())
        })
        .ok_or_else(|| {
            let wanted = match needs(NEVER_BUILT) {
                Some(rev) => format!("{toolchain} with Mathlib {}", short(rev)),
                None => format!("{toolchain} without Mathlib"),
            };
            let have: Vec<String> = envs
                .iter()
                .map(|e| match e.packages.get(NEVER_BUILT) {
                    Some(rev) => format!("{} with Mathlib {}", e.toolchain, short(rev)),
                    None => format!("{} without Mathlib", e.toolchain),
                })
                .collect();
            if have.is_empty() {
                format!("QED has no environment for {wanted}; it has none yet")
            } else {
                format!(
                    "QED has no environment for {wanted}; it has {}",
                    have.join(", ")
                )
            }
        })
}

fn short(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(id: &str, t: &str, p: &[(&str, &str)]) -> EnvSummary {
        EnvSummary {
            id: id.into(),
            toolchain: format!("leanprover/lean4:{t}"),
            packages: p
                .iter()
                .map(|(a, b)| (a.to_string(), b.to_string()))
                .collect(),
        }
    }

    fn deps(p: &[(&str, &str)]) -> Vec<(String, String)> {
        p.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn a_project_gets_the_environment_the_run_would_accept() {
        let envs = vec![
            env("v4.36.0-core", "v4.36.0", &[]),
            env(
                "v4.33.1-mathlib",
                "v4.33.1",
                &[("mathlib", "m1"), ("batteries", "b1")],
            ),
            env("v4.33.1-core", "v4.33.1", &[]),
        ];
        let pick = |t: &str, d: &[(&str, &str)]| {
            choose(&envs, &format!("leanprover/lean4:{t}"), &deps(d)).map(|e| e.id.as_str())
        };
        assert_eq!(pick("v4.36.0", &[]), Ok("v4.36.0-core"));
        assert_eq!(
            pick("v4.33.1", &[]),
            Ok("v4.33.1-core"),
            "fewest unused packages"
        );
        assert_eq!(
            pick(
                "v4.33.1",
                &[("mathlib", "m1"), ("batteries", "b1"), ("extra", "x")]
            ),
            Ok("v4.33.1-mathlib"),
            "a package the environment lacks is fetched and built by the run"
        );
        let other_rev = pick("v4.33.1", &[("mathlib", "m1"), ("batteries", "b2")]).unwrap_err();
        assert!(other_rev.contains("with Mathlib m1"), "{other_rev}");
        let no_mathlib = pick("v4.36.0", &[("mathlib", "m9")]).unwrap_err();
        assert!(
            no_mathlib.contains("v4.36.0 with Mathlib m9"),
            "{no_mathlib}"
        );
        let other_tc = pick("v4.35.0", &[]).unwrap_err();
        assert!(
            other_tc.contains("leanprover/lean4:v4.35.0 without Mathlib")
                && other_tc.contains("leanprover/lean4:v4.36.0 without Mathlib"),
            "{other_tc}"
        );
        assert!(choose(&[], "leanprover/lean4:v4.36.0", &[]).is_err());
    }

    #[test]
    fn summaries_load_from_environment_files_or_a_list() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(
            d.path().join("env-a.json"),
            r#"{"id":"a","toolchain":"leanprover/lean4:v4.36.0","kernels":[],"exporter":"/x"}"#,
        )
        .unwrap();
        std::fs::write(d.path().join("other.json"), "{}").unwrap();
        let v = EnvSummary::load(d.path()).unwrap();
        assert_eq!(v.len(), 1);
        assert!(v[0].packages.is_empty());
        let list = d.path().join("other.json");
        std::fs::write(
            &list,
            r#"[{"id":"b","toolchain":"t","packages":{"mathlib":"m"}}]"#,
        )
        .unwrap();
        assert_eq!(EnvSummary::load(&list).unwrap()[0].packages["mathlib"], "m");
    }
}
