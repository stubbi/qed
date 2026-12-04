//! Challenge configurations a repository ships for `lake comparator` (`comparator.json`, as in
//! repositories that publish a challenge and its solution side by side).

use serde::{Deserialize, Serialize};

/// `lake comparator`'s configuration file.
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
        qed_verify::spec::module_path(&c.challenge_module)?;
        qed_verify::spec::module_path(&c.solution_module)?;
        Ok(c)
    }

    /// Axioms the challenge permits beyond the standard three: a solution that uses them proves its
    /// theorems from those assumptions (conditional).
    pub fn extra_axioms(&self) -> Vec<String> {
        self.permitted_axioms
            .iter()
            .filter(|a| !qed_verify::export::STANDARD_AXIOMS.contains(&a.as_str()))
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_names_extra_axioms() {
        let c = ComparatorConfig::parse(
            r#"{"challenge_module":"Challenge","solution_module":"Solution","theorem_names":["main"],
                "permitted_axioms":["propext","Quot.sound","Classical.choice","Proj.hyp"]}"#,
        )
        .unwrap();
        assert_eq!(c.extra_axioms(), vec!["Proj.hyp".to_string()]);
        assert!(ComparatorConfig::parse(r#"{"challenge_module":"../x","solution_module":"S","theorem_names":["a"],"permitted_axioms":[]}"#).is_err());
    }
}
