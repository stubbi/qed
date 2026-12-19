//! The structural lane of search: the constants a statement's type names, and the constants a
//! query mentions.
//!
//! A stored statement's constants are the names its printed type (`declarations.type_text`)
//! writes, and the constants behind the notation it writes (`≤` is `LE.le`), each kept only when
//! the declaration's exported `uses` has it. That drops most bound variables, though one named
//! like a constant the proof uses (`uses` lists the value's constants too) still counts. They are computed
//! with the shapes ([`super::shapes`]) into `statement_shapes.constants`, under a GIN index, and
//! `web_search_constants` counts how many listed theorems name each one.
//!
//! A query's [`Mention`]s are the Lean names, notation and LaTeX commands it writes, and its
//! lower-case words of three or more letters. Each is resolved against `web_search_constants`: a
//! name with a dot by its exact name, else by its last part (`Prime` finds `Nat.Prime` and
//! `Prime`), and a word by a last part that is the word or `is` and the word (`compact` finds
//! `IsCompact`). A theorem's structural score is the share of the query's mentions its statement
//! names, each weighted by how rare its constants are.

use std::collections::{BTreeSet, HashMap, HashSet};

use sqlx::PgPool;

/// Notation and the constants it stands for. QED's printer writes the core infix forms
/// (`qed-verify/src/pretty.rs`, `INFIX`); people also write Mathlib's notation, so both are here.
const NOTATION: &[(&str, &[&str])] = &[
    ("=", &["Eq"]),
    ("≠", &["Ne"]),
    ("<", &["LT.lt"]),
    ("≤", &["LE.le"]),
    (">", &["GT.gt"]),
    ("≥", &["GE.ge"]),
    ("∣", &["Dvd.dvd"]),
    ("==", &["BEq.beq"]),
    ("⊆", &["HasSubset.Subset"]),
    ("⊂", &["HasSSubset.SSubset"]),
    ("↔", &["Iff"]),
    ("∧", &["And"]),
    ("∨", &["Or"]),
    ("¬", &["Not"]),
    ("∃", &["Exists"]),
    ("∃!", &["ExistsUnique"]),
    ("+", &["HAdd.hAdd"]),
    ("-", &["HSub.hSub", "Neg.neg"]),
    ("*", &["HMul.hMul"]),
    ("·", &["HMul.hMul"]),
    ("/", &["HDiv.hDiv"]),
    ("%", &["HMod.hMod"]),
    ("^", &["HPow.hPow"]),
    ("++", &["HAppend.hAppend"]),
    ("•", &["HSMul.hSMul"]),
    ("∪", &["Union.union"]),
    ("∩", &["Inter.inter"]),
    ("∘", &["Function.comp"]),
    ("×", &["Prod"]),
    ("∈", &["Membership.mem"]),
    ("∉", &["Membership.mem"]),
    ("⁻¹", &["Inv.inv"]),
    ("⁻¹'", &["Set.preimage"]),
    ("''", &["Set.image"]),
    ("∑", &["Finset.sum"]),
    ("∏", &["Finset.prod"]),
    ("⨆", &["iSup"]),
    ("⨅", &["iInf"]),
    ("⋃", &["Set.iUnion"]),
    ("⋂", &["Set.iInter"]),
    ("⊔", &["Max.max", "Sup.sup", "SemilatticeSup.sup"]),
    ("⊓", &["Min.min", "Inf.inf", "SemilatticeInf.inf"]),
    ("⊥", &["Bot.bot"]),
    ("⊤", &["Top.top"]),
    ("∅", &["EmptyCollection.emptyCollection"]),
    ("√", &["Real.sqrt"]),
    ("∫", &["MeasureTheory.integral"]),
    ("‖", &["Norm.norm"]),
    ("π", &["Real.pi"]),
    ("ℕ", &["Nat"]),
    ("ℤ", &["Int"]),
    ("ℚ", &["Rat"]),
    ("ℝ", &["Real"]),
    ("ℂ", &["Complex"]),
    ("!", &["Nat.factorial"]),
];

/// LaTeX commands and the notation they write.
const LATEX: &[(&str, &str)] = &[
    ("le", "≤"),
    ("leq", "≤"),
    ("ge", "≥"),
    ("geq", "≥"),
    ("lt", "<"),
    ("gt", ">"),
    ("ne", "≠"),
    ("neq", "≠"),
    ("mid", "∣"),
    ("subseteq", "⊆"),
    ("subset", "⊂"),
    ("iff", "↔"),
    ("Leftrightarrow", "↔"),
    ("land", "∧"),
    ("wedge", "∧"),
    ("lor", "∨"),
    ("vee", "∨"),
    ("neg", "¬"),
    ("lnot", "¬"),
    ("exists", "∃"),
    ("cdot", "*"),
    ("times", "×"),
    ("circ", "∘"),
    ("cup", "∪"),
    ("cap", "∩"),
    ("in", "∈"),
    ("notin", "∉"),
    ("sum", "∑"),
    ("prod", "∏"),
    ("bigcup", "⋃"),
    ("bigcap", "⋂"),
    ("sqcup", "⊔"),
    ("sqcap", "⊓"),
    ("bot", "⊥"),
    ("top", "⊤"),
    ("emptyset", "∅"),
    ("varnothing", "∅"),
    ("sqrt", "√"),
    ("int", "∫"),
    ("pi", "π"),
    ("sup", "⨆"),
    ("inf", "⨅"),
    ("Vert", "‖"),
    ("|", "‖"),
];

/// Words too common in a question to stand for a constant.
const STOP: &[&str] = &[
    "all",
    "and",
    "any",
    "are",
    "as",
    "at",
    "be",
    "but",
    "by",
    "can",
    "each",
    "every",
    "for",
    "from",
    "given",
    "has",
    "have",
    "if",
    "iff",
    "in",
    "into",
    "is",
    "its",
    "it",
    "let",
    "not",
    "of",
    "on",
    "one",
    "onto",
    "or",
    "some",
    "such",
    "than",
    "that",
    "the",
    "then",
    "there",
    "this",
    "to",
    "two",
    "under",
    "when",
    "where",
    "which",
    "with",
    "whose",
    "fun",
    "theorem",
    "lemma",
    "show",
    "prove",
    "proof",
    "statement",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    /// A name or a word, as written.
    Name(String),
    /// Notation, as a key of [`NOTATION`].
    Sym(&'static str),
}

fn name_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || c == '«'
}

fn name_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '\'' | '.' | '!' | '?' | '«' | '»')
        || ('\u{2080}'..='\u{2089}').contains(&c)
}

fn notation(s: &str) -> Option<&'static str> {
    NOTATION.iter().find(|(k, _)| *k == s).map(|(k, _)| *k)
}

/// The names and notation of `text`, LaTeX commands read as the notation they write.
fn tokens(text: &str) -> Vec<Tok> {
    // ASCII notation, and arrows and separators that stand for no constant, so that `=>` is not
    // read as `=` and `>`.
    const ASCII: &[(&str, &str)] = &[
        ("<->", "↔"),
        ("<;>", ""),
        ("->", ""),
        ("=>", ""),
        (":=", ""),
        ("<|", ""),
        ("|>", ""),
        ("<=", "≤"),
        (">=", "≥"),
        ("!=", "≠"),
        ("/\\", "∧"),
        ("\\/", "∨"),
    ];
    let chars: Vec<char> = text.chars().collect();
    let at = |i: usize, s: &str| {
        let n = s.chars().count();
        i + n <= chars.len() && chars[i..i + n].iter().copied().eq(s.chars())
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if let Some((a, u)) = ASCII.iter().find(|(a, _)| at(i, a)) {
            out.extend(notation(u).map(Tok::Sym));
            i += a.chars().count();
            continue;
        }
        if c == '\\' {
            let start = i + 1;
            let mut j = start;
            while j < chars.len() && chars[j].is_ascii_alphabetic() {
                j += 1;
            }
            if j == start && chars.get(j) == Some(&'|') {
                j += 1;
            }
            let command: String = chars[start..j].iter().collect();
            i = j;
            match command.as_str() {
                "mathbb" | "mathrm" | "operatorname" | "mathit" | "text" | "mathsf" => {
                    if chars.get(i) == Some(&'{') {
                        // A brace closes within a few characters or the command is dropped, so
                        // that text without closing braces costs linear time.
                        let close = chars[i..]
                            .iter()
                            .take(BRACED)
                            .position(|&c| c == '}')
                            .map(|p| i + p);
                        if let Some(close) = close {
                            let inner: String = chars[i + 1..close].iter().collect();
                            i = close + 1;
                            let blackboard = match inner.as_str() {
                                "N" => Some("ℕ"),
                                "Z" => Some("ℤ"),
                                "Q" => Some("ℚ"),
                                "R" => Some("ℝ"),
                                "C" => Some("ℂ"),
                                _ => None,
                            };
                            match blackboard.filter(|_| command == "mathbb") {
                                Some(b) => out.extend(notation(b).map(Tok::Sym)),
                                None => out.extend(tokens(&inner)),
                            }
                        }
                    }
                }
                _ => {
                    if let Some((_, u)) = LATEX.iter().find(|(k, _)| *k == command) {
                        out.extend(notation(u).map(Tok::Sym));
                    }
                }
            }
            continue;
        }
        if let Some(k) = ["⁻¹'", "⁻¹", "''", "++", "==", "∃!"]
            .iter()
            .find(|k| at(i, k))
        {
            out.extend(notation(k).map(Tok::Sym));
            i += k.chars().count();
            continue;
        }
        if name_start(c) && notation(&c.to_string()).is_none() {
            let start = i;
            while i < chars.len() && name_char(chars[i]) {
                i += 1;
            }
            let mut w: String = chars[start..i].iter().collect();
            while w.ends_with('.') {
                w.pop();
            }
            out.push(Tok::Name(w.replace(['«', '»'], "")));
            continue;
        }
        out.extend(notation(&c.to_string()).map(Tok::Sym));
        i += 1;
    }
    out
}

/// A name as the environment has it: without `@`, which only makes arguments explicit, and
/// without `_root_.`, which only says the name is not in the current namespace.
fn plain(n: &str) -> &str {
    let n = n.trim_start_matches('@');
    n.strip_prefix("_root_.").unwrap_or(n)
}

/// The constants a stored statement names: the names in its printed type and the constants behind
/// its notation that `uses`, the constants its declaration refers to, has. Sorted, each once.
pub fn of_statement(type_text: &str, uses: &[String]) -> Vec<String> {
    let uses: HashSet<&str> = uses.iter().map(String::as_str).collect();
    let mut out = BTreeSet::new();
    for t in tokens(type_text) {
        match t {
            Tok::Name(n) => {
                let n = plain(&n);
                if uses.contains(n) {
                    out.insert(n.to_string());
                }
            }
            Tok::Sym(s) => {
                for c in NOTATION
                    .iter()
                    .find(|(k, _)| *k == s)
                    .map_or(&[][..], |x| x.1)
                {
                    if uses.contains(c) {
                        out.insert(c.to_string());
                    }
                }
            }
        }
    }
    out.into_iter().collect()
}

/// The longest LaTeX argument read, `\\mathbb{R}` or `\\text{prime}`, in characters.
const BRACED: usize = 64;
/// The characters of a query read for mentions, and the most mentions kept.
const MENTIONED_TEXT: usize = 4000;
const MENTIONS: usize = 64;

/// What a query mentions that may be a constant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mention {
    /// Constants by their exact names: notation, or a name with a dot.
    Exact(Vec<String>),
    /// Constants by the lower-case last part of their names: a name without a dot, or a word
    /// (with `is` before it, for `IsCompact`).
    Last(Vec<String>),
}

/// The mentions of `q`, each once. A name with a dot is looked up by its exact name and, should
/// none match, by its last part.
pub fn mentions(q: &str) -> Vec<Mention> {
    let q: String = q.chars().take(MENTIONED_TEXT).collect();
    let mut out: Vec<Mention> = Vec::new();
    let mut push = |m: Mention| {
        if out.len() < MENTIONS && !out.contains(&m) {
            out.push(m);
        }
    };
    for t in tokens(&q) {
        match t {
            Tok::Sym(s) => {
                if let Some((_, cs)) = NOTATION.iter().find(|(k, _)| *k == s) {
                    push(Mention::Exact(cs.iter().map(|c| c.to_string()).collect()));
                }
            }
            Tok::Name(n) => {
                let n = plain(&n).to_string();
                let last = n.rsplit('.').next().unwrap_or(&n).to_lowercase();
                let lean = n.contains(['.', '_']) || n.chars().any(char::is_uppercase);
                if n.contains('.') {
                    push(Mention::Exact(vec![n.clone()]));
                } else if lean && n.chars().count() >= 2 {
                    push(Mention::Last(vec![last]));
                } else if last.chars().count() >= 3
                    && last.chars().all(|c| c.is_ascii_lowercase())
                    && !STOP.contains(&last.as_str())
                {
                    let mut lasts = vec![last.clone(), format!("is{last}")];
                    for s in super::query::stems(&last) {
                        lasts.push(format!("is{s}"));
                        lasts.push(s);
                    }
                    push(Mention::Last(lasts));
                }
            }
        }
    }
    out
}

/// A query's mentions resolved to constants: each group the constants one mention may stand for,
/// with its weight, `ln(1 + listed / named)`, where `named` is how many listed theorems name one
/// of them. A mention no constant answers is dropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub groups: Vec<(Vec<String>, f64, i64)>,
}

impl Resolved {
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// The sum of the weights.
    pub fn total(&self) -> f64 {
        self.groups.iter().map(|g| g.1).sum()
    }

    /// The constants to find candidates by: the rarest groups while together they name at most
    /// `cap` theorems, so every theorem that names one of them is found. `None` when even the
    /// rarest names more: the query mentions only constants too common to find anything by.
    pub fn rare(&self, cap: i64) -> Option<Vec<String>> {
        let mut order: Vec<&(Vec<String>, f64, i64)> = self.groups.iter().collect();
        order.sort_by_key(|g| g.2);
        let mut out = Vec::new();
        let mut named = 0;
        for g in order {
            if named + g.2 > cap {
                break;
            }
            named += g.2;
            out.extend(g.0.iter().cloned());
        }
        (!out.is_empty()).then_some(out)
    }
}

/// The most constants one mention may stand for; a word that ends more names says little.
const PER_MENTION: usize = 64;
/// The most constants a query resolves to, over all its mentions, which bounds the arrays search
/// binds.
const MAX_NAMES: usize = 256;

/// Resolve `mentions` against `web_search_constants`. A failure resolves nothing: the lane is a
/// ranking signal and never fails a search.
pub async fn resolve(pool: &PgPool, mentions: &[Mention]) -> Resolved {
    if mentions.is_empty() {
        return Resolved::default();
    }
    let mut exact: Vec<String> = Vec::new();
    let mut lasts: Vec<String> = Vec::new();
    for m in mentions {
        match m {
            Mention::Exact(names) => {
                exact.extend(names.iter().cloned());
                lasts.extend(
                    names
                        .iter()
                        .filter(|n| n.contains('.'))
                        .filter_map(|n| n.rsplit('.').next())
                        .map(str::to_lowercase),
                );
            }
            Mention::Last(l) => lasts.extend(l.iter().cloned()),
        }
    }
    let rows: Result<Vec<(String, String, i64)>, sqlx::Error> = sqlx::query_as(
        "select name, last, n::int8 from web_search_constants
         where name = any($1) or last = any($2)",
    )
    .bind(&exact)
    .bind(&lasts)
    .fetch_all(pool)
    .await;
    // How many statements the most common constant is named by, which stands for how many there
    // are. It changes only when the view is refreshed, so the scores a page continues after stay
    // the same between pages.
    let listed: Result<f64, sqlx::Error> = sqlx::query_scalar(
        "select greatest(coalesce(max(n), 0), 1)::float8 from web_search_constants",
    )
    .fetch_one(pool)
    .await;
    let (rows, listed) = match (rows, listed) {
        (Ok(r), Ok(l)) => (r, l),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!(error = %e, "resolving the constants of a query failed");
            return Resolved::default();
        }
    };
    group(&rows, listed, mentions)
}

/// The groups of `mentions`, given the rows of `web_search_constants` they may stand for (name,
/// last part, count) and the count `listed` the weights divide.
fn group(rows: &[(String, String, i64)], listed: f64, mentions: &[Mention]) -> Resolved {
    let by_name: HashMap<&str, i64> = rows.iter().map(|(n, _, c)| (n.as_str(), *c)).collect();
    let mut by_last: HashMap<&str, Vec<(&str, i64)>> = HashMap::new();
    for (n, l, c) in rows {
        by_last
            .entry(l.as_str())
            .or_default()
            .push((n.as_str(), *c));
    }
    let mut candidates: Vec<Vec<(&str, i64)>> = Vec::new();
    for m in mentions {
        let mut found: Vec<(&str, i64)> = match m {
            Mention::Exact(names) => {
                let hit: Vec<(&str, i64)> = names
                    .iter()
                    .filter_map(|n| by_name.get(n.as_str()).map(|c| (n.as_str(), *c)))
                    .collect();
                if hit.is_empty() && names.len() == 1 && names[0].contains('.') {
                    let last = names[0].rsplit('.').next().unwrap_or("").to_lowercase();
                    let suffix = format!(".{}", names[0]);
                    let mut near: Vec<(&str, i64)> = by_last
                        .get(last.as_str())
                        .into_iter()
                        .flatten()
                        .copied()
                        .filter(|(n, _)| n.ends_with(&suffix))
                        .collect();
                    if near.is_empty() {
                        near = by_last.get(last.as_str()).cloned().unwrap_or_default();
                    }
                    near
                } else {
                    hit
                }
            }
            Mention::Last(l) => l
                .iter()
                .flat_map(|x| by_last.get(x.as_str()).into_iter().flatten().copied())
                .collect(),
        };
        found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        found.dedup();
        found.truncate(PER_MENTION);
        if !found.is_empty() && !candidates.iter().any(|c| same_names(c, &found)) {
            candidates.push(found);
        }
    }
    // The budget of names goes to the rarest mentions first, so that common words a query starts
    // with leave room for a rare constant it names later. A stable sort keeps ties in query order.
    let named = |g: &[(&str, i64)]| g.iter().map(|x| x.1).sum::<i64>();
    let weight = |named: i64| (1.0 + listed / named.max(1) as f64).ln();
    candidates.sort_by(|a, b| weight(named(b)).total_cmp(&weight(named(a))));
    let mut groups: Vec<(Vec<String>, f64, i64)> = Vec::new();
    let mut left = MAX_NAMES;
    for mut found in candidates {
        if left == 0 {
            break;
        }
        found.truncate(left);
        left -= found.len();
        let n = named(&found);
        let mut names: Vec<String> = found.iter().map(|x| x.0.to_string()).collect();
        names.sort();
        groups.push((names, weight(n), n));
    }
    Resolved { groups }
}

/// Whether two groups stand for the same constants.
fn same_names(a: &[(&str, i64)], b: &[(&str, i64)]) -> bool {
    a.len() == b.len() && b.iter().all(|x| a.iter().any(|y| y.0 == x.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn uses(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_statement_names_its_constants_and_notation() {
        let u = uses(&[
            "Nat",
            "Nat.Prime",
            "LE.le",
            "instLENat",
            "OfNat.ofNat",
            "Nat.Prime.two_le",
        ]);
        assert_eq!(
            of_statement("{p : ℕ} (hp : Nat.Prime p) : 2 ≤ p", &u),
            vec!["LE.le", "Nat", "Nat.Prime"]
        );
        // A bound variable that shares a name with nothing in `uses` is not a constant.
        assert_eq!(
            of_statement("(s : Set α) : IsCompact s", &uses(&["IsCompact", "Set"])),
            vec!["IsCompact", "Set"]
        );
        assert_eq!(
            of_statement(
                "Continuous f ↔ ∀ (s : Set β), IsClosed s → IsClosed (f ⁻¹' s)",
                &uses(&["Continuous", "Iff", "Set", "IsClosed", "Set.preimage"])
            ),
            vec!["Continuous", "Iff", "IsClosed", "Set", "Set.preimage"]
        );
    }

    #[test]
    fn a_query_mentions_names_notation_latex_and_words() {
        assert_eq!(
            mentions("`Continuous f ↔ ∀ s, IsClosed s → IsClosed (f ⁻¹' s)`"),
            vec![
                Mention::Last(vec!["continuous".into()]),
                Mention::Exact(vec!["Iff".into()]),
                Mention::Last(vec!["isclosed".into()]),
                Mention::Exact(vec!["Set.preimage".into()]),
            ]
        );
        assert_eq!(
            mentions("$K$ compact $\\iff$ $\\mathbb{R}$, $x \\le y$"),
            vec![
                Mention::Last(vec!["compact".into(), "iscompact".into()]),
                Mention::Exact(vec!["Iff".into()]),
                Mention::Exact(vec!["Real".into()]),
                Mention::Exact(vec!["LE.le".into()]),
            ]
        );
        assert_eq!(
            mentions("Nat.Prime p and the primes"),
            vec![
                Mention::Exact(vec!["Nat.Prime".into()]),
                Mention::Last(vec![
                    "primes".into(),
                    "isprimes".into(),
                    "isprime".into(),
                    "prime".into()
                ]),
            ]
        );
    }

    #[test]
    fn arrows_and_separators_name_no_constant() {
        assert_eq!(
            mentions("∀ f : ℕ → ℕ, (fun x => f x) = f -> True := rfl"),
            vec![
                Mention::Exact(vec!["Nat".into()]),
                Mention::Exact(vec!["Eq".into()]),
                Mention::Last(vec!["true".into()]),
                Mention::Last(vec!["rfl".into(), "isrfl".into()]),
            ]
        );
        // A LaTeX command whose brace never closes is dropped, in linear time.
        let long = "\\text{".repeat(20_000);
        assert!(mentions(&long).is_empty());
    }

    #[test]
    fn root_and_explicit_names_are_the_constant() {
        let u = uses(&["Nat", "Nat.Prime"]);
        assert_eq!(
            of_statement("∀ (p : ℕ), _root_.Nat.Prime p → @Nat.Prime p", &u),
            ["Nat", "Nat.Prime"]
        );
        assert_eq!(
            mentions("@_root_.Nat.Prime"),
            vec![Mention::Exact(vec!["Nat.Prime".into()])]
        );
    }

    #[test]
    fn a_query_resolves_to_at_most_max_names_constants() {
        // 64 words, each the last part of 64 constants.
        let letters: Vec<char> = ('a'..='z').collect();
        let mut rows = Vec::new();
        let mut words = Vec::new();
        for w in 0..64 {
            let word = format!("zq{}{}", letters[w / 26], letters[w % 26]);
            for c in 0..64 {
                rows.push((format!("N{c}.{word}"), word.clone(), 10 + c));
            }
            words.push(word);
        }
        let m = mentions(&words.join(" "));
        assert_eq!(m.len(), 64);
        let r = group(&rows, 1000.0, &m);
        let names: usize = r.groups.iter().map(|g| g.0.len()).sum();
        assert_eq!(names, MAX_NAMES);
        assert_eq!(r.groups.len(), MAX_NAMES / PER_MENTION);
    }

    #[test]
    fn rare_constants_are_kept_before_common_words() {
        // Ten common words, each the last part of 64 constants, then one rare constant.
        let mut rows = vec![("Nat.Prime".to_string(), "prime".to_string(), 5)];
        let mut words = Vec::new();
        for w in 0..10 {
            let word = format!("zq{}", ('a'..='z').nth(w).unwrap().to_string().repeat(2));
            for c in 0..64 {
                rows.push((format!("N{c}.{word}"), word.clone(), 1000 + c));
            }
            words.push(word);
        }
        let m = mentions(&format!("{} Nat.Prime", words.join(" ")));
        let r = group(&rows, 100_000.0, &m);
        assert_eq!(r.groups[0].0, ["Nat.Prime"], "{r:?}");
        let names: usize = r.groups.iter().map(|g| g.0.len()).sum();
        assert_eq!(names, MAX_NAMES);
    }

    #[test]
    fn rare_groups_find_candidates() {
        let r = Resolved {
            groups: vec![
                (vec!["Eq".into()], 0.1, 300_000),
                (vec!["IsClosed".into()], 3.0, 800),
                (vec!["Set.preimage".into()], 3.5, 900),
            ],
        };
        assert_eq!(
            r.rare(2000),
            Some(vec!["IsClosed".to_string(), "Set.preimage".to_string()])
        );
        assert_eq!(r.rare(1000), Some(vec!["IsClosed".to_string()]));
        assert_eq!(r.rare(100), None);
        assert!((r.total() - 6.6).abs() < 1e-9);
    }
}
