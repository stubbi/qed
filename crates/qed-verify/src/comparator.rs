//! Challenge configurations a repository ships for `lake comparator` (`comparator.json`): which
//! module states the challenge, which module proves it, and the theorems both declare. A project
//! run compares each configuration it finds (docs/verification.md, "Comparator configurations").
//!
//! The file comes from the untrusted checkout. It only chooses which theorems are compared; what
//! decides is QED's statement check on the two exports, and `lake comparator` where it counts.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// The largest configuration file QED reads.
pub const MAX_CONFIG_BYTES: u64 = 64 << 10;

/// `lake comparator`'s configuration file. Fields QED does not use (`enable_nanoda`, say) are
/// ignored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComparatorConfig {
    pub challenge_module: String,
    pub solution_module: String,
    pub theorem_names: Vec<String>,
    #[serde(default)]
    pub definition_names: Vec<String>,
    pub permitted_axioms: Vec<String>,
}

impl ComparatorConfig {
    pub fn parse(text: &str) -> anyhow::Result<ComparatorConfig> {
        let c: ComparatorConfig = serde_json::from_str(text)?;
        anyhow::ensure!(
            !c.theorem_names.is_empty(),
            "the configuration names no theorem"
        );
        anyhow::ensure!(
            c.theorem_names.len() <= 4096 && c.definition_names.len() <= 4096,
            "the configuration names more than 4,096 theorems or definitions"
        );
        crate::spec::module_path(&c.challenge_module)?;
        crate::spec::module_path(&c.solution_module)?;
        anyhow::ensure!(
            c.challenge_module != c.solution_module,
            "the challenge and the solution are the same module, {}",
            c.challenge_module
        );
        for n in c.theorem_names.iter().chain(&c.definition_names) {
            anyhow::ensure!(
                !n.is_empty() && n.len() <= 1024 && !n.contains(['\n', '\0']),
                "the configuration names {n:?}, which is not a Lean name"
            );
        }
        Ok(c)
    }

    /// Axioms the challenge permits beyond the standard three: a solution that uses them proves its
    /// theorems from those assumptions (conditional).
    pub fn extra_axioms(&self) -> Vec<String> {
        self.permitted_axioms
            .iter()
            .filter(|a| !crate::export::STANDARD_AXIOMS.contains(&a.as_str()))
            .cloned()
            .collect()
    }
}

/// The configurations a project run compares: those its spec names, or `comparator.json` at the
/// project's root when the spec names none and the file is there (a link there is returned too, so
/// that [`read`] refuses it with a reason).
pub fn configs_to_compare(project_dir: &Path, named: &[String]) -> Vec<String> {
    if !named.is_empty() {
        let mut v = named.to_vec();
        v.sort();
        v.dedup();
        return v;
    }
    match std::fs::symlink_metadata(project_dir.join("comparator.json")) {
        Ok(_) => vec!["comparator.json".into()],
        Err(_) => vec![],
    }
}

/// Read the configuration at `rel` inside `project_dir`: every part a real directory, the file a
/// regular file of at most [`MAX_CONFIG_BYTES`], no link anywhere. Returns it with the SHA-256 of
/// its bytes; an error is a fault's reason.
pub fn read(project_dir: &Path, rel: &str) -> Result<(ComparatorConfig, String), String> {
    let rel = crate::spec::config_path(rel).map_err(|e| e.to_string())?;
    let mut p = project_dir.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        p.push(part);
        let last = i + 1 == parts.len();
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "the comparator configuration {rel} is reached through a link, and QED does not follow links in a checkout"
                ));
            }
            Ok(m) if last && m.is_file() => {}
            Ok(m) if !last && m.is_dir() => {}
            Ok(_) => {
                return Err(format!(
                    "the comparator configuration {rel} is not a regular file"
                ));
            }
            Err(_) => {
                return Err(format!(
                    "the project has no comparator configuration {rel} at this commit"
                ));
            }
        }
    }
    let bytes = crate::local::read_capped(&p, MAX_CONFIG_BYTES + 1)
        .map_err(|e| format!("the comparator configuration {rel} cannot be read: {e}"))?;
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!(
            "the comparator configuration {rel} is larger than {} KiB",
            MAX_CONFIG_BYTES >> 10
        ));
    }
    let text = String::from_utf8(bytes)
        .map_err(|_| format!("the comparator configuration {rel} is not UTF-8"))?;
    let c = ComparatorConfig::parse(&text)
        .map_err(|e| format!("the comparator configuration {rel} cannot be used: {e}"))?;
    Ok((c, qed_core::sha256_hex(text.as_bytes())))
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"challenge_module":"Challenge","solution_module":"Solution","theorem_names":["main"],
        "permitted_axioms":["propext","Quot.sound","Classical.choice"],"enable_nanoda":true}"#;

    #[test]
    fn parses_and_names_extra_axioms() {
        let c = ComparatorConfig::parse(
            r#"{"challenge_module":"Challenge","solution_module":"Solution","theorem_names":["main"],
                "permitted_axioms":["propext","Quot.sound","Classical.choice","Proj.hyp"]}"#,
        )
        .unwrap();
        assert_eq!(c.extra_axioms(), vec!["Proj.hyp".to_string()]);
        assert!(
            ComparatorConfig::parse(GOOD).is_ok(),
            "unknown fields are ignored"
        );
        for bad in [
            r#"{"challenge_module":"../x","solution_module":"S","theorem_names":["a"],"permitted_axioms":[]}"#,
            r#"{"challenge_module":"C","solution_module":"C","theorem_names":["a"],"permitted_axioms":[]}"#,
            r#"{"challenge_module":"C","solution_module":"S","theorem_names":[],"permitted_axioms":[]}"#,
            r#"{"challenge_module":"C","solution_module":"S","theorem_names":["a\nb"],"permitted_axioms":[]}"#,
            r#"{"challenge_module":"C","solution_module":"S"}"#,
        ] {
            assert!(ComparatorConfig::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn configurations_are_read_from_the_project_and_never_through_a_link() {
        let t = tempfile::tempdir().unwrap();
        let d = t.path();
        assert!(
            configs_to_compare(d, &[]).is_empty(),
            "no file, no comparison"
        );
        std::fs::write(d.join("comparator.json"), GOOD).unwrap();
        assert_eq!(configs_to_compare(d, &[]), vec!["comparator.json"]);
        let named = vec![
            "b/x.json".to_string(),
            "a.json".to_string(),
            "a.json".to_string(),
        ];
        assert_eq!(configs_to_compare(d, &named), vec!["a.json", "b/x.json"]);
        let (c, sha) = read(d, "comparator.json").unwrap();
        assert_eq!(c.solution_module, "Solution");
        assert_eq!(sha, qed_core::sha256_hex(GOOD.as_bytes()));

        std::fs::create_dir_all(d.join("real")).unwrap();
        std::fs::write(d.join("real/c.json"), GOOD).unwrap();
        std::os::unix::fs::symlink(d.join("real"), d.join("via")).unwrap();
        std::os::unix::fs::symlink(d.join("real/c.json"), d.join("link.json")).unwrap();
        std::fs::write(
            d.join("big.json"),
            " ".repeat(MAX_CONFIG_BYTES as usize + 1),
        )
        .unwrap();
        std::fs::create_dir_all(d.join("dir.json")).unwrap();
        assert!(read(d, "real/c.json").is_ok());
        for (rel, why) in [
            ("via/c.json", "link"),
            ("link.json", "link"),
            ("big.json", "larger"),
            ("dir.json", "not a regular file"),
            ("missing.json", "no comparator configuration"),
            ("../c.json", "dot"),
            ("c.yaml", ".json"),
        ] {
            let e = read(d, rel).unwrap_err();
            assert!(e.contains(why), "{rel}: {e}");
        }
        std::fs::write(d.join("bad.json"), r#"{"challenge_module":"C"}"#).unwrap();
        assert!(read(d, "bad.json").unwrap_err().contains("cannot be used"));
    }
}
