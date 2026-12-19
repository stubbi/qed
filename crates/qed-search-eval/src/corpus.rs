//! The corpus a benchmark searches: the declarations of a Lean environment as an exporter wrote
//! them, one JSON object a line, reduced to what QED would list from a run of them.
//!
//! The corpus the workflow uses is the one published with the `index-v4.36.0-54500a67` release
//! of aqora-io/pisa (Lean v4.36.0 with Mathlib, Physlib and CSLib), whose records carry the
//! constants each type and value mention. QED lists theorems only, without Lean's auxiliary
//! declarations (`qed_core::listing::auxiliary`), so the rest of the corpus is left out.

use std::collections::{BTreeSet, HashSet};
use std::io::BufRead;

use serde::Deserialize;

/// One record of the corpus, as far as the benchmark reads it.
#[derive(Debug, Deserialize)]
struct Record {
    name: String,
    kind: String,
    #[serde(default)]
    module: String,
    #[serde(default)]
    library: String,
    #[serde(default)]
    signature: String,
    /// The type printed with full names and without notation.
    #[serde(default)]
    type_pp_full: String,
    #[serde(default)]
    type_refs: Vec<String>,
    #[serde(default)]
    value_refs: Vec<String>,
    #[serde(default)]
    docstring: Option<String>,
    /// `instance`, `simp`, `deprecated`.
    #[serde(default)]
    attrs: Vec<String>,
    #[serde(default)]
    range: Option<Range>,
    #[serde(default)]
    deprecated_to: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Range {
    start: u32,
}

/// A theorem as QED would list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theorem {
    pub name: String,
    pub module: String,
    pub library: String,
    pub line: Option<i32>,
    /// The statement as QED's printer writes it (`sugar::qed_form`), or the corpus's text when
    /// the rewrite does not read it.
    pub type_text: String,
    pub docstring: Option<String>,
    /// The constants its type and value mention, sorted: `declarations.uses`.
    pub uses: Vec<String>,
    /// The constants its type mentions, sorted.
    pub type_refs: Vec<String>,
    /// The constants its proof mentions and its type does not, sorted. The exporter leaves out
    /// private and internal names, so what a proof cites through an auxiliary lemma is missing.
    pub proof_refs: Vec<String>,
    /// The type printed with full names and without notation, as the corpus has it.
    pub type_full: String,
    /// An instance: type class resolution finds it, nobody names it.
    pub instance: bool,
    /// The statement as Lean prints it with the libraries' notation, without the name: what a
    /// person or an agent writes when asking whether it has been proved.
    pub written: Option<String>,
    pub deprecated_to: Option<String>,
}

/// What reading a corpus found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Read {
    pub theorems: Vec<Theorem>,
    /// Declarations of every kind.
    pub declarations: usize,
    /// Theorems left out as Lean's auxiliary ones.
    pub auxiliary: usize,
    /// Theorems whose statement the rewrite did not read, kept as the corpus printed them.
    pub unrewritten: usize,
    /// Names of every declaration, any kind, with what a deprecated one redirects to.
    pub renamed: Vec<(String, String)>,
    /// The theorems left out as auxiliary, by name.
    pub auxiliary_theorems: HashSet<String>,
}

/// Read a corpus, one JSON record a line.
pub fn read(input: impl BufRead) -> anyhow::Result<Read> {
    let mut out = Read::default();
    for (k, line) in input.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let r: Record = serde_json::from_str(&line)
            .map_err(|e| anyhow::anyhow!("corpus line {}: {e}", k + 1))?;
        out.declarations += 1;
        if let Some(to) = &r.deprecated_to {
            out.renamed.push((r.name.clone(), to.clone()));
        }
        if r.kind != "theorem" {
            continue;
        }
        if qed_core::listing::auxiliary(&r.name, "theorem") {
            out.auxiliary += 1;
            out.auxiliary_theorems.insert(r.name);
            continue;
        }
        let type_text = match crate::sugar::qed_form(&r.type_pp_full) {
            Some(t) => t,
            None => {
                out.unrewritten += 1;
                r.type_pp_full.clone()
            }
        };
        let uses: BTreeSet<String> = r.type_refs.iter().chain(&r.value_refs).cloned().collect();
        let type_refs: BTreeSet<String> = r.type_refs.iter().cloned().collect();
        let proof_refs: BTreeSet<String> = (r.value_refs.into_iter())
            .filter(|v| !type_refs.contains(v))
            .collect();
        out.theorems.push(Theorem {
            written: written(&r.name, &r.signature),
            name: r.name,
            module: r.module,
            library: r.library,
            line: r.range.map(|r| r.start as i32),
            type_text,
            docstring: r.docstring.filter(|d| !d.trim().is_empty()),
            uses: uses.into_iter().collect(),
            type_refs: type_refs.into_iter().collect(),
            proof_refs: proof_refs.into_iter().collect(),
            type_full: r.type_pp_full,
            instance: r.attrs.iter().any(|a| a == "instance"),
            deprecated_to: r.deprecated_to,
        });
    }
    Ok(out)
}

/// A signature, `Nat.Prime.two_le {p : ℕ} : Nat.Prime p → 2 ≤ p`, without its name and universe
/// parameters: `{p : ℕ} : Nat.Prime p → 2 ≤ p`.
fn written(name: &str, signature: &str) -> Option<String> {
    let rest = signature.trim().strip_prefix(name)?;
    let rest = match rest.strip_prefix(".{") {
        Some(r) => &r[r.find('}')? + 1..],
        None => rest,
    };
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let text = rest.split_whitespace().collect::<Vec<_>>().join(" ");
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theorems_are_kept_as_qed_lists_them() {
        let lines = [
            r#"{"name": "Nat.Prime.two_le", "kind": "theorem", "module": "Mathlib.Data.Nat.Prime.Defs", "library": "Mathlib", "signature": "Nat.Prime.two_le {p : ℕ} : Nat.Prime p → 2 ≤ p", "type_pp_full": "∀ {p : Nat}, Nat.Prime p → LE.le 2 p", "type_refs": ["Nat", "Nat.Prime", "LE.le"], "value_refs": ["Nat.Prime", "False.elim"], "docstring": null, "range": {"start": 71, "end": 74}}"#,
            r#"{"name": "Lattice", "kind": "class", "signature": "Lattice.{u} (α : Type u) : Type u", "type_pp_full": "Type u → Type u"}"#,
            r#"{"name": "Foo._proof_1", "kind": "theorem", "type_pp_full": "True"}"#,
            r#"{"name": "old_name", "kind": "theorem", "signature": "old_name.{u} : True", "type_pp_full": "match x with | _ => True", "deprecated_to": "new_name", "docstring": "  "}"#,
        ];
        let r = read(lines.join("\n").as_bytes()).unwrap();
        assert_eq!(r.declarations, 4);
        assert_eq!(r.auxiliary, 1);
        assert_eq!(r.unrewritten, 1);
        assert_eq!(
            r.renamed,
            [("old_name".to_string(), "new_name".to_string())]
        );
        let t = &r.theorems[0];
        assert_eq!(t.type_text, "∀ {p : Nat}, Nat.Prime p → 2 ≤ p");
        assert_eq!(t.uses, ["False.elim", "LE.le", "Nat", "Nat.Prime"]);
        assert_eq!(t.type_refs, ["LE.le", "Nat", "Nat.Prime"]);
        assert_eq!(t.proof_refs, ["False.elim"]);
        assert_eq!(t.type_full, "∀ {p : Nat}, Nat.Prime p → LE.le 2 p");
        assert!(!t.instance);
        assert!(r.auxiliary_theorems.contains("Foo._proof_1"));
        assert_eq!(t.written.as_deref(), Some("{p : ℕ} : Nat.Prime p → 2 ≤ p"));
        assert_eq!(t.line, Some(71));
        let old = &r.theorems[1];
        assert_eq!(old.type_text, "match x with | _ => True");
        assert_eq!(old.written.as_deref(), Some(": True"));
        assert_eq!(old.docstring, None);
    }
}
