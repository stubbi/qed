//! The evaluation sets: queries, each with the theorems that answer it.
//!
//! - MathlibQR, LeanSearch v2's retrieval benchmark (Apache-2.0,
//!   <https://github.com/frenzymath/LeanSearch-v2>, `benchmark/MathlibQR.json` at the commit
//!   below): 200 Mathlib declarations, each asked for in up to six styles, 946 queries in all.
//!   It is downloaded at a pinned commit and checked by SHA-256, never copied into this
//!   repository.
//! - Statements: theorems of the corpus asked for by their statement as Lean prints it with the
//!   libraries' notation (`{p : ℕ} : Nat.Prime p → 2 ≤ p`), the way a person or an agent asks
//!   whether something has been proved. Chosen by the SHA-256 of their names, so every run asks
//!   the same ones.
//! - Long queries: no answer, timed only. As long as search takes (`search::QUERY_CHARS`), of
//!   words that end many names, of names, of LaTeX commands whose braces never close, and of
//!   notation, so that the lanes' limits are measured.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::corpus::Theorem;

pub const MATHLIB_QR_URL: &str = "https://raw.githubusercontent.com/frenzymath/LeanSearch-v2/94f4888cbaf9f4322535755f86cbac690ec18080/benchmark/MathlibQR.json";
pub const MATHLIB_QR_SHA256: &str =
    "0ce093ebb9da90c046d10b4e50a901edd8237a5aef357df1a3e08f5f5c1a1294";

/// MathlibQR's query styles, as it names them.
pub const STYLES: [&str; 6] = [
    "q1a_lean",
    "q1b_latex",
    "q1c_natural",
    "q2_slogan",
    "q3_nickname",
    "q4_special_case",
];

/// The style of the statement set's queries.
pub const STATEMENT: &str = "statement";

/// Half of a set to tune on, and half to report on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Split {
    Dev,
    Test,
}

impl Split {
    pub fn as_str(self) -> &'static str {
        match self {
            Split::Dev => "dev",
            Split::Test => "test",
        }
    }
}

/// The split of a target, from its name: every query for one target is on one side, on every run.
pub fn split_of(target: &str) -> Split {
    if Sha256::digest(target.as_bytes())[0] & 1 == 0 {
        Split::Dev
    } else {
        Split::Test
    }
}

/// One query and what answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Item {
    pub set: &'static str,
    pub id: String,
    pub style: String,
    pub split: Split,
    pub query: String,
    /// The declaration the set names.
    pub target: String,
    /// The kind the set gives the target (`theorem`, `structure`, …), when it gives one.
    pub kind: Option<String>,
    /// Listed theorems that answer the query: the target, or what it was renamed to, or for a
    /// statement every theorem with the same printed statement. Empty when QED lists none of them.
    pub answers: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct QrItem {
    full_name: String,
    #[serde(default)]
    kind: Option<String>,
    #[serde(flatten)]
    queries: BTreeMap<String, serde_json::Value>,
}

/// Where names land in the index: a listed theorem by its name, a deprecated one also by what it
/// redirects to.
pub struct Index<'a> {
    listed: HashMap<&'a str, ()>,
    renamed: HashMap<&'a str, &'a str>,
}

impl<'a> Index<'a> {
    pub fn new(theorems: &'a [Theorem], renamed: &'a [(String, String)]) -> Index<'a> {
        Index {
            listed: theorems.iter().map(|t| (t.name.as_str(), ())).collect(),
            renamed: renamed
                .iter()
                .map(|(a, b)| (a.as_str(), b.as_str()))
                .collect(),
        }
    }

    /// The listed theorems that stand for `name`: itself, and the declaration it was renamed to.
    pub fn answers(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        if self.listed.contains_key(name) {
            out.push(name.to_string());
        }
        if let Some(to) = self.renamed.get(name)
            && self.listed.contains_key(to)
        {
            out.push(to.to_string());
        }
        out
    }
}

/// MathlibQR's items as queries: one per style a target has, in the order of the file.
pub fn mathlib_qr(json: &str, index: &Index<'_>) -> anyhow::Result<Vec<Item>> {
    let items: Vec<QrItem> = serde_json::from_str(json)?;
    let mut out = Vec::new();
    for item in items {
        for style in STYLES {
            let Some(text) = item
                .queries
                .get(style)
                .and_then(|q| q.as_str())
                .filter(|q| !q.trim().is_empty())
            else {
                continue;
            };
            out.push(Item {
                set: "MathlibQR",
                id: format!("{}#{style}", item.full_name),
                style: style.to_string(),
                split: split_of(&item.full_name),
                query: text.to_string(),
                target: item.full_name.clone(),
                kind: item.kind.clone(),
                answers: index.answers(&item.full_name),
            });
        }
    }
    Ok(out)
}

/// `n` theorems of `library` asked for by their statement as written with notation. Theorems
/// with a deprecated name and those whose statement the corpus did not print are left out. The
/// answers are every listed theorem whose printed statement is the same.
pub fn statements(theorems: &[Theorem], library: &str, n: usize) -> Vec<Item> {
    let mut by_text: HashMap<&str, Vec<&str>> = HashMap::new();
    for t in theorems {
        by_text.entry(&t.type_text).or_default().push(&t.name);
    }
    let mut chosen: Vec<(Vec<u8>, &Theorem)> = theorems
        .iter()
        .filter(|t| t.library == library && t.deprecated_to.is_none() && t.written.is_some())
        .map(|t| (Sha256::digest(format!("statement\n{}", t.name)).to_vec(), t))
        .collect();
    chosen.sort_by(|a, b| a.0.cmp(&b.0));
    chosen
        .into_iter()
        .take(n)
        .filter_map(|(_, t)| {
            let written = t.written.as_ref()?;
            let mut answers: Vec<String> = by_text[t.type_text.as_str()]
                .iter()
                .map(|s| s.to_string())
                .collect();
            answers.sort();
            Some(Item {
                set: "statements",
                id: format!("{}#{STATEMENT}", t.name),
                style: STATEMENT.to_string(),
                split: split_of(&t.name),
                query: written.clone(),
                target: t.name.clone(),
                kind: Some("theorem".into()),
                answers,
            })
        })
        .collect()
}

/// The set of [`long_queries`].
pub const LONG: &str = "long queries";
/// The longest query search takes; the API refuses a longer `q`.
pub const LONG_LENGTHS: [usize; 1] = [qed_core::read::search::QUERY_CHARS];
const LONG_VARIANTS: usize = 4;

/// Queries without an answer, to time: each kind at each of [`LONG_LENGTHS`], in
/// [`LONG_VARIANTS`] variants that start at different places.
pub fn long_queries(theorems: &[Theorem]) -> Vec<Item> {
    let mut ends: BTreeMap<&str, usize> = BTreeMap::new();
    for t in theorems {
        let last = t.name.rsplit('.').next().unwrap_or(&t.name);
        for w in last.split('_') {
            if w.len() >= 3 && w.chars().all(|c| c.is_ascii_lowercase()) {
                *ends.entry(w).or_default() += 1;
            }
        }
    }
    let mut words: Vec<(usize, &str)> = ends.into_iter().map(|(w, n)| (n, w)).collect();
    words.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(b.1)));
    let words: Vec<&str> = words.into_iter().map(|x| x.1).collect();
    let mut names: Vec<(Vec<u8>, &str)> = theorems
        .iter()
        .map(|t| {
            (
                Sha256::digest(format!("long\n{}", t.name)).to_vec(),
                t.name.as_str(),
            )
        })
        .collect();
    names.sort();
    let names: Vec<&str> = names.into_iter().map(|x| x.1).collect();
    let latex = ["\\text{", "\\mathbb{", "\\operatorname{", "\\mathrm{"];
    let notation = ["≤", "∣", "⁻¹'", "∑", "⨆", "⊔", "√", "=", "→", "↔", "∈", "⊆"];
    let kinds: [(&str, &[&str], &str); 4] = [
        ("words", &words, " "),
        ("names", &names, " "),
        ("unclosed LaTeX", &latex, ""),
        ("notation", &notation, " "),
    ];
    let mut out = Vec::new();
    for (kind, parts, sep) in kinds {
        for len in LONG_LENGTHS {
            for v in 0..LONG_VARIANTS {
                out.push(Item {
                    set: LONG,
                    id: format!("{kind}#{len}#{v}"),
                    style: format!("{kind}, {len} characters"),
                    split: Split::Test,
                    query: fill(parts, v * 64, sep, len),
                    target: String::new(),
                    kind: None,
                    answers: vec![],
                });
            }
        }
    }
    out
}

/// `parts` from `start` on, around again when they run out, joined by `sep` and cut at `len`
/// characters.
fn fill(parts: &[&str], start: usize, sep: &str, len: usize) -> String {
    let mut out = String::new();
    let mut chars = 0;
    for (i, part) in parts
        .iter()
        .cycle()
        .skip(start % parts.len().max(1))
        .enumerate()
    {
        if chars >= len || parts.is_empty() {
            break;
        }
        for c in if i == 0 { "" } else { sep }.chars().chain(part.chars()) {
            if chars == len {
                break;
            }
            out.push(c);
            chars += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_queries_have_their_length_and_no_answer() {
        let theorems = vec![
            theorem("Nat.add_comm", "", None),
            theorem("Nat.mul_comm", "", None),
            theorem("Real.sqrt_nonneg", "", None),
        ];
        let long = long_queries(&theorems);
        assert_eq!(long.len(), 4 * LONG_LENGTHS.len() * LONG_VARIANTS);
        for item in &long {
            assert!(item.answers.is_empty());
            let len: usize = item.id.split('#').nth(1).unwrap().parse().unwrap();
            assert_eq!(item.query.chars().count(), len, "{}", item.id);
        }
        let words = long.iter().find(|i| i.id == "words#300#0").unwrap();
        assert!(
            words.query.starts_with("comm add mul nonneg sqrt comm"),
            "{}",
            words.query
        );
        assert!(long.iter().any(|i| i.query.starts_with("\\text{\\mathbb{")));
    }

    fn theorem(name: &str, ty: &str, written: Option<&str>) -> Theorem {
        Theorem {
            name: name.into(),
            module: "M".into(),
            library: "Mathlib".into(),
            line: None,
            type_text: ty.into(),
            docstring: None,
            uses: vec![],
            type_refs: vec![],
            proof_refs: vec![],
            type_full: String::new(),
            instance: false,
            written: written.map(String::from),
            deprecated_to: None,
        }
    }

    #[test]
    fn mathlib_qr_asks_each_style_and_maps_answers() {
        let theorems = vec![theorem(
            "Nat.add_comm",
            "∀ (n m : Nat), n + m = m + n",
            None,
        )];
        let renamed = vec![("Nat.add_comm'".to_string(), "Nat.add_comm".to_string())];
        let index = Index::new(&theorems, &renamed);
        let json = r#"[
            {"full_name": "Nat.add_comm", "kind": "theorem", "id": "N1", "q1a_lean": "a + b = b + a",
             "q2_slogan": "addition commutes", "q3_nickname": ""},
            {"full_name": "Lattice", "kind": "class", "q3_nickname": "lattice"},
            {"full_name": "Nat.add_comm'", "kind": "theorem", "q1c_natural": "addition commutes"}
        ]"#;
        let items = mathlib_qr(json, &index).unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "Nat.add_comm#q1a_lean",
                "Nat.add_comm#q2_slogan",
                "Lattice#q3_nickname",
                "Nat.add_comm'#q1c_natural"
            ]
        );
        assert_eq!(items[0].answers, ["Nat.add_comm"]);
        assert!(items[2].answers.is_empty());
        assert_eq!(items[3].answers, ["Nat.add_comm"]);
        assert_eq!(items[0].split, items[1].split);
        assert_eq!(items[0].split, split_of("Nat.add_comm"));
    }

    #[test]
    fn statements_are_chosen_the_same_way_every_time() {
        let theorems: Vec<Theorem> = (0..40)
            .map(|i| {
                theorem(
                    &format!("t{i}"),
                    if i % 2 == 0 { "True" } else { "False → True" },
                    Some(": True"),
                )
            })
            .collect();
        let a = statements(&theorems, "Mathlib", 10);
        let b = statements(&theorems, "Mathlib", 10);
        assert_eq!(a, b);
        assert_eq!(a.len(), 10);
        let one = &a[0];
        assert!(one.answers.contains(&one.target));
        // Every theorem printed the same way answers.
        assert_eq!(one.answers.len(), 20);
        // Both halves get targets.
        let dev = (0..200)
            .filter(|i| split_of(&format!("t{i}")) == Split::Dev)
            .count();
        assert!((60..140).contains(&dev), "{dev}");
    }
}
