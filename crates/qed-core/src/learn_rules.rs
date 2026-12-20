//! What QED must find in a course task's checked file before the task counts as solved.
//!
//! The rules are `qed_learn::learn_rules`, re-exported here, so that the check in the browser
//! (`qed-learn-wasm`) runs the same code as the server. What only the server does stays here:
//! the fingerprint of a final project, which is hashed as canonical JSON ([`crate::canonical`]).

use std::collections::BTreeSet;

pub use qed_learn::learn_rules::*;

/// A final project's fingerprint: SHA-256 of the canonical JSON array of the statement hashes of
/// the theorems in the learner's lines, without the names QED gives (`qed_…`), sorted and without
/// repeats. Neither the order nor the names of the theorems, nor a statement made twice, make
/// another project; changing or adding a statement does. `None` when there is no theorem, or
/// when one has no recorded statement hash: a partial fingerprint would match projects that
/// differ.
pub fn project_sha256(rec: &Recorded) -> Option<String> {
    let mut statements = BTreeSet::new();
    for d in rec
        .declarations
        .iter()
        .filter(|d| d.kind == "theorem" && !d.name.starts_with("qed_"))
        .filter(|d| d.line.is_some_and(|l| rec.region_lines.contains(&l)))
    {
        if d.statement_sha256.is_empty() {
            return None;
        }
        statements.insert(d.statement_sha256.as_str());
    }
    if statements.is_empty() {
        return None;
    }
    crate::canonical::sha256_of_serializable(&statements).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decl(name: &str, ty: &str, line: u32) -> Decl {
        Decl {
            name: name.into(),
            kind: "theorem".into(),
            type_sha256: ty.into(),
            value_sha256: None,
            statement_sha256: format!("s:{ty}"),
            axioms: vec!["propext".into()],
            uses: vec![],
            closure_sha256: None,
            line: Some(line),
        }
    }

    /// A passing file whose learner wrote lines 5 to 7.
    fn passed(declarations: Vec<Decl>) -> Recorded {
        Recorded {
            result: Built::Pass,
            graph: None,
            declarations,
            kernels: vec![],
            messages: vec![],
            log_complete: true,
            region_lines: 5..8,
            region: "theorem mine : P := by\n  simp\n".into(),
        }
    }

    #[test]
    fn a_projects_fingerprint_is_its_set_of_statements() {
        let fp = |ds: Vec<Decl>| project_sha256(&passed(ds));
        let project = fp(vec![decl("step", "A", 5), decl("main", "M", 6)]).expect("theorems");
        assert_eq!(project.len(), 64);
        // Order and names do not matter, and a statement made twice is the same project.
        let swapped = fp(vec![decl("other", "M", 5), decl("step", "A", 6)]);
        assert_eq!(swapped.as_ref(), Some(&project));
        let twice = fp(vec![
            decl("step", "A", 5),
            decl("main", "M", 6),
            decl("again", "A", 7),
        ]);
        assert_eq!(twice.as_ref(), Some(&project));
        // Only the learner's own theorems count: not QED's, not the fixed lines'.
        let around = fp(vec![
            decl("step", "A", 5),
            decl("main", "M", 6),
            decl("qed_same", "Q", 7),
            decl("given", "G", 2),
        ]);
        assert_eq!(around.as_ref(), Some(&project));
        // Another statement, or one more, is another project.
        assert_ne!(
            fp(vec![decl("step", "A", 5), decl("main", "N", 6)]).as_ref(),
            Some(&project)
        );
        assert_ne!(
            fp(vec![
                decl("step", "A", 5),
                decl("main", "M", 6),
                decl("more", "B", 7)
            ])
            .as_ref(),
            Some(&project)
        );
        // No theorem, or one without a statement hash, gives no fingerprint.
        assert_eq!(fp(vec![]), None);
        let mut blank = decl("main", "M", 6);
        blank.statement_sha256.clear();
        assert_eq!(fp(vec![decl("step", "A", 5), blank]), None);
    }
}
