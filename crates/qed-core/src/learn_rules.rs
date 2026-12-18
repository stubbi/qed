//! What QED must find in a course task's checked file before the task counts as solved.
//!
//! The course definition (`web/courses/*.json`, read by `qed-web`) states these requirements
//! per task. They live in the domain crate, beside the verification records they are judged
//! against, so every service reads one definition. Nothing here judges what a statement means:
//! where a task asks for the learner's own statement, Lean must prove it equivalent to the
//! course's ([`Equivalent`]).

use serde::{Deserialize, Serialize};

/// The checks a Lean task adds to "every theorem of the file verified".
///
/// Every field defaults to "no requirement", so a plain proof task states none.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Requirements {
    /// The build must report no warnings.
    pub clean: bool,
    /// Constants no declaration of the file may use, directly or through another declaration of
    /// the file.
    pub forbid: Vec<String>,
    /// The build must fail, and its first error must be this text. The learner's lines may then
    /// hold at most `max_declarations` declarations, so the error is the smallest example.
    pub error: Option<String>,
    pub max_declarations: Option<u32>,
    /// The learner's own statement must be provably the same as the course's.
    pub equivalent: Option<Equivalent>,
    /// `sorry` is allowed: the task asks for a plan, not a proof.
    pub sorry: bool,
    /// Lines the region must still hold, as the starter gave them.
    pub contains: Vec<String>,
    /// The ID of a task whose solved file's theorems must all be present with the same types: the
    /// project built on the learner's own plan.
    pub plan_of: Option<String>,
    /// The fewest theorems the file must declare.
    pub min_theorems: u32,
}

impl Requirements {
    /// Whether the task asks for nothing beyond a verified file.
    pub fn is_empty(&self) -> bool {
        *self == Requirements::default()
    }
}

/// A learner's statement that Lean must prove equivalent to the course's.
///
/// The checked file ends with `theorem qed_same : {statement} ↔ type_of% @{theorem} := by
/// {tactic}`. `type_of%` binds the equivalence to the exact type of the learner's theorem, so no
/// other declaration can stand in for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Equivalent {
    /// The name of the learner's theorem.
    pub theorem: String,
    /// The course's proposition.
    pub statement: String,
    /// The fixed proof of `statement ↔ type_of% @theorem`.
    pub tactic: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_requirement_list_reads_from_nothing() {
        let r: Requirements = serde_json::from_str("{}").expect("an empty object");
        assert!(r.is_empty());
        let r: Requirements =
            serde_json::from_str(r#"{"error": "unknown identifier", "max_declarations": 1}"#)
                .expect("an error requirement");
        assert!(!r.is_empty());
        assert!(serde_json::from_str::<Requirements>(r#"{"clear": true}"#).is_err());
    }
}
