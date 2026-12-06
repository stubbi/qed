//! A search query read as full-text terms. People write `a divides b`, `≤`, `square root` and
//! `primes`; Mathlib writes `dvd`, `le`, `sqrt` and `prime`. Each word of a query becomes a term
//! with alternatives: the word, its plain English stem, and the token Mathlib's naming conventions
//! use for it. A theorem matches a term when it matches any alternative.
//!
//! `"quoted words"` must stand next to each other, and `-word` leaves out theorems with the word.
//! In a query of several words, English filler words such as `the` and `of` are not required.

/// One alternative of a term, as `to_tsquery` text.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Alt {
    /// A word, matched as the start of a word: `'prime':*`.
    Word(String),
    /// A token of Lean names: a short one matched whole, so that `le` does not find `legendre`,
    /// a longer one as the start of a word: `'le'`, `'tendsto':*`.
    Token(String),
    /// Words that must all occur: `('square':* & 'root':*)`.
    All(Vec<String>),
    /// Words next to each other: `('square':* <-> 'root':*)`.
    Phrase(Vec<String>),
}

/// A term: a theorem matches it when it matches one of the alternatives.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Term {
    alts: Vec<Alt>,
}

/// A query as terms. Every word in it is lower case and made of letters and digits only, so the
/// expressions it gives are safe to pass to `to_tsquery`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    terms: Vec<Term>,
    excluded: Vec<String>,
    /// The words of the query as typed, lower case, in order: what a spelling correction checks.
    typed: Vec<String>,
}

/// Symbols and the tokens of Lean names that stand for them.
const SYMBOLS: &[(&str, &[&str])] = &[
    ("≤", &["le"]),
    ("<=", &["le"]),
    ("≥", &["le", "ge"]),
    (">=", &["le", "ge"]),
    ("<", &["lt"]),
    (">", &["lt", "gt"]),
    ("≠", &["ne"]),
    ("!=", &["ne"]),
    ("=", &["eq"]),
    ("∣", &["dvd"]),
    ("∈", &["mem"]),
    ("∪", &["union"]),
    ("∩", &["inter"]),
    ("⊆", &["subset", "le"]),
    ("⊂", &["ssubset", "lt"]),
    ("+", &["add"]),
    ("*", &["mul"]),
    ("×", &["mul", "prod"]),
    ("·", &["mul"]),
    ("^", &["pow"]),
    ("/", &["div"]),
    ("•", &["smul"]),
    ("⁻¹", &["inv"]),
    ("∑", &["sum"]),
    ("∏", &["prod"]),
    ("∘", &["comp"]),
    ("⊔", &["sup"]),
    ("⊓", &["inf"]),
    ("⨆", &["sup"]),
    ("⨅", &["inf"]),
    ("⊥", &["bot"]),
    ("⊤", &["top"]),
    ("√", &["sqrt"]),
    ("∫", &["integral"]),
    ("↔", &["iff"]),
    ("¬", &["not"]),
    ("∃", &["exists"]),
    ("π", &["pi"]),
    ("ℕ", &["nat"]),
    ("ℤ", &["int"]),
    ("ℚ", &["rat"]),
    ("ℝ", &["real"]),
    ("ℂ", &["complex"]),
];

/// `∉` is `not` and `mem` together; older names say `nmem`.
const NOT_MEM: &str = "∉";

/// Phrases and the tokens of Lean names that stand for them. The longest phrase wins.
const PHRASES: &[(&str, &[&str])] = &[
    ("if and only if", &["iff"]),
    ("less than or equal to", &["le"]),
    ("less than or equal", &["le"]),
    ("less or equal", &["le"]),
    ("at most", &["le"]),
    ("greater than or equal to", &["le", "ge"]),
    ("greater than or equal", &["le", "ge"]),
    ("at least", &["le", "ge"]),
    ("less than", &["lt"]),
    ("smaller than", &["lt"]),
    ("greater than", &["lt", "gt"]),
    ("larger than", &["lt", "gt"]),
    ("not equal to", &["ne"]),
    ("not equal", &["ne"]),
    ("square root", &["sqrt"]),
    ("absolute value", &["abs"]),
    ("greatest common divisor", &["gcd"]),
    ("least common multiple", &["lcm"]),
    ("natural number", &["nat"]),
    ("natural numbers", &["nat"]),
    ("real number", &["real"]),
    ("real numbers", &["real"]),
    ("complex number", &["complex"]),
    ("complex numbers", &["complex"]),
    ("rational number", &["rat"]),
    ("rational numbers", &["rat"]),
    ("prime number", &["prime"]),
    ("prime numbers", &["prime"]),
    ("infinitely many", &["infinite"]),
    ("empty set", &["empty"]),
    ("power set", &["powerset"]),
    ("there exists", &["exists"]),
    ("binomial coefficient", &["choose"]),
    ("inner product", &["inner"]),
    ("dot product", &["inner", "dot"]),
];

/// Words and the tokens of Lean names that stand for them, by Mathlib's naming conventions.
const WORDS: &[(&str, &[&str])] = &[
    ("divides", &["dvd"]),
    ("divide", &["dvd"]),
    ("divisible", &["dvd"]),
    ("divisibility", &["dvd"]),
    ("divisor", &["dvd"]),
    ("divisors", &["dvd"]),
    ("multiplication", &["mul"]),
    ("multiply", &["mul"]),
    ("times", &["mul"]),
    ("product", &["mul", "prod"]),
    ("products", &["mul", "prod"]),
    ("summation", &["sum"]),
    ("series", &["tsum", "summable"]),
    ("addition", &["add"]),
    ("plus", &["add"]),
    ("subtraction", &["sub"]),
    ("minus", &["sub", "neg"]),
    ("difference", &["sub"]),
    ("division", &["div"]),
    ("quotient", &["div", "quot"]),
    ("power", &["pow"]),
    ("powers", &["pow"]),
    ("exponent", &["pow"]),
    ("squared", &["sq", "pow"]),
    ("square", &["sq"]),
    ("squares", &["sq"]),
    ("inverse", &["inv"]),
    ("reciprocal", &["inv"]),
    ("negation", &["neg", "not"]),
    ("negative", &["neg"]),
    ("logarithm", &["log"]),
    ("exponential", &["exp"]),
    ("sine", &["sin"]),
    ("cosine", &["cos"]),
    ("tangent", &["tan"]),
    ("derivative", &["deriv"]),
    ("derivatives", &["deriv"]),
    ("differentiate", &["deriv"]),
    ("integrate", &["integral"]),
    ("integration", &["integral"]),
    ("limit", &["tendsto"]),
    ("limits", &["tendsto"]),
    ("converges", &["tendsto"]),
    ("convergence", &["tendsto"]),
    ("tends", &["tendsto"]),
    ("equal", &["eq"]),
    ("equals", &["eq"]),
    ("equality", &["eq"]),
    ("unequal", &["ne"]),
    ("distinct", &["ne"]),
    ("intersection", &["inter"]),
    ("intersect", &["inter"]),
    ("element", &["mem"]),
    ("member", &["mem"]),
    ("membership", &["mem"]),
    ("belongs", &["mem"]),
    ("composition", &["comp"]),
    ("compose", &["comp"]),
    ("natural", &["nat"]),
    ("naturals", &["nat"]),
    ("integer", &["int"]),
    ("integers", &["int"]),
    ("rational", &["rat"]),
    ("rationals", &["rat"]),
    ("reals", &["real"]),
    ("cardinality", &["card"]),
    ("cardinal", &["card"]),
    ("maximum", &["max"]),
    ("minimum", &["min"]),
    ("supremum", &["sup"]),
    ("infimum", &["inf"]),
    ("determinant", &["det"]),
    ("positive", &["pos"]),
    ("nonnegative", &["nonneg"]),
    ("permutation", &["perm"]),
    ("permutations", &["perm"]),
    ("fibonacci", &["fib"]),
    ("implies", &["imp"]),
    ("implication", &["imp"]),
    ("existence", &["exists"]),
    ("uniqueness", &["unique"]),
    ("commutative", &["comm"]),
    ("commutativity", &["comm"]),
    ("commutes", &["comm"]),
    ("associative", &["assoc"]),
    ("associativity", &["assoc"]),
    ("distributive", &["distrib"]),
    ("distributivity", &["distrib"]),
    ("transitive", &["trans"]),
    ("transitivity", &["trans"]),
    ("reflexive", &["refl"]),
    ("reflexivity", &["refl"]),
    ("symmetric", &["symm"]),
    ("symmetry", &["symm"]),
    ("increasing", &["monotone", "mono"]),
    ("monotonic", &["monotone", "mono"]),
    ("decreasing", &["antitone", "anti"]),
    ("bounded", &["bdd"]),
    ("isomorphism", &["iso", "equiv"]),
    ("isomorphic", &["iso", "equiv"]),
    ("homomorphism", &["hom"]),
    ("injection", &["injective"]),
    ("surjection", &["surjective"]),
    ("bijection", &["bijective"]),
    ("0", &["zero"]),
    ("1", &["one"]),
    ("2", &["two"]),
    ("3", &["three"]),
];

/// English words a query of several words does not require.
pub const FILLER: &[&str] = &[
    "a", "an", "the", "of", "is", "are", "be", "for", "to", "in", "on", "that", "which", "with",
    "by", "as", "at", "it", "its", "this", "these", "those", "some", "every", "each", "such",
    "has", "have", "holds", "then", "we", "any", "there", "theorem", "lemma", "proof", "prove",
    "proves",
];

/// The longest phrase in a query, at most this many words.
const PHRASE_WORDS: usize = 5;

/// A piece of a query before it becomes terms.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    /// A word of the text, lower case.
    Word(String),
    /// A symbol from `SYMBOLS`, by its tokens.
    Symbol(&'static [&'static str]),
    NotMem,
    /// Words in double quotes.
    Quoted(Vec<String>),
    /// The words after a minus sign.
    Excluded(Vec<String>),
}

/// The lower-case letters and digits of `w`, or nothing.
fn clean(w: &str) -> String {
    w.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// The words of a run of name characters: `Nat.Prime.two_le` gives `nat prime two le`.
fn run_words(run: &str) -> Vec<String> {
    super::search::words(run)
        .split_whitespace()
        .map(clean)
        .filter(|w| !w.is_empty())
        .collect()
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '.' || c == '_' || c == '\''
}

fn symbol_at(s: &str) -> Option<(usize, Piece)> {
    if s.starts_with(NOT_MEM) {
        return Some((NOT_MEM.len(), Piece::NotMem));
    }
    // Two-character symbols first, so that `<=` is not read as `<`.
    let mut best: Option<(usize, Piece)> = None;
    for (sym, tokens) in SYMBOLS {
        if s.starts_with(sym) && best.as_ref().is_none_or(|(n, _)| sym.len() > *n) {
            best = Some((sym.len(), Piece::Symbol(tokens)));
        }
    }
    best
}

/// Split a query into pieces: words, symbols, quoted phrases and excluded words.
fn pieces(q: &str) -> Vec<Piece> {
    let mut out = Vec::new();
    let mut i = 0;
    let mut start_of_word = true;
    while i < q.len() {
        let rest = &q[i..];
        let Some(c) = rest.chars().next() else { break };
        if c == '"' || c == '“' || c == '”' {
            let body = &rest[c.len_utf8()..];
            let end = body.find(['"', '“', '”']).unwrap_or(body.len());
            let words: Vec<String> = body[..end].split_whitespace().flat_map(run_words).collect();
            match words.len() {
                0 => {}
                1 => out.push(Piece::Word(words[0].clone())),
                _ => out.push(Piece::Quoted(words)),
            }
            i += c.len_utf8() + end;
            if let Some(close) = body[end..].chars().next() {
                i += close.len_utf8();
            }
            start_of_word = true;
            continue;
        }
        if c == '-' && start_of_word && rest[1..].starts_with(|n: char| n.is_alphabetic()) {
            let run: String = rest[1..].chars().take_while(|c| is_name_char(*c)).collect();
            let words = run_words(&run);
            if !words.is_empty() {
                out.push(Piece::Excluded(words));
            }
            i += 1 + run.len();
            start_of_word = false;
            continue;
        }
        if is_name_char(c) {
            let run: String = rest.chars().take_while(|c| is_name_char(*c)).collect();
            // `⁻¹` and `ℕ` are letters to Unicode, but symbols here.
            let mut cut = run.len();
            for (k, ch) in run.char_indices() {
                if symbol_at(&run[k..]).is_some() && !ch.is_ascii() {
                    cut = k;
                    break;
                }
            }
            if cut == 0 {
                match symbol_at(rest) {
                    Some((n, piece)) => {
                        out.push(piece);
                        i += n;
                    }
                    None => i += c.len_utf8(),
                }
                start_of_word = false;
                continue;
            }
            out.extend(run_words(&run[..cut]).into_iter().map(Piece::Word));
            i += cut;
            start_of_word = false;
            continue;
        }
        if let Some((n, piece)) = symbol_at(rest) {
            out.push(piece);
            i += n;
            start_of_word = false;
            continue;
        }
        start_of_word = c.is_whitespace() || c == '(' || c == '[' || c == '{';
        i += c.len_utf8();
    }
    out
}

/// Plain English stems of a word, as starts of words: `primes` gives `prime`, `infinitely`
/// gives `infinite`, `mapping` gives `map`. Not a full stemmer: the alternatives only add
/// matches, and a stem is only kept when it is long enough to mean something.
pub fn stems(w: &str) -> Vec<String> {
    if !w.chars().all(|c| c.is_ascii_lowercase()) {
        return vec![];
    }
    let n = w.len();
    let undouble = |s: &str| -> String {
        let b = s.as_bytes();
        let k = b.len();
        if k >= 4 && b[k - 1] == b[k - 2] && !b"aeioulsz".contains(&b[k - 1]) {
            s[..k - 1].to_string()
        } else {
            s.to_string()
        }
    };
    let stem = if n >= 7 && w.ends_with("ies") {
        Some(format!("{}y", &w[..n - 3]))
    } else if n >= 5
        && (w.ends_with("sses") || w.ends_with("xes") || w.ends_with("ches") || w.ends_with("shes"))
    {
        Some(w[..n - 2].to_string())
    } else if n >= 4
        && w.ends_with('s')
        && !w.ends_with("ss")
        && !w.ends_with("ies")
        && !w.ends_with("us")
        && !w.ends_with("is")
    {
        Some(w[..n - 1].to_string())
    } else if n >= 6 && w.ends_with("ing") {
        Some(undouble(&w[..n - 3]))
    } else if n >= 5 && w.ends_with("ed") && !w.ends_with("eed") {
        Some(undouble(&w[..n - 2]))
    } else if n >= 6 && w.ends_with("ly") {
        Some(w[..n - 2].to_string())
    } else {
        None
    };
    stem.filter(|s| s.len() >= 3 && s != w)
        .into_iter()
        .collect()
}

fn lookup(table: &'static [(&str, &'static [&'static str])], key: &str) -> &'static [&'static str] {
    table
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or(&[])
}

/// The term for one word: the word, its stems and its Mathlib tokens.
fn word_term(w: &str) -> Term {
    let mut alts = vec![Alt::Word(w.to_string())];
    let mut push = |a: Alt| {
        if !alts.contains(&a) {
            alts.push(a);
        }
    };
    for s in stems(w) {
        push(Alt::Word(s));
    }
    let mut tokens: Vec<&str> = lookup(WORDS, w).to_vec();
    for s in stems(w) {
        tokens.extend(lookup(WORDS, &s));
    }
    for t in tokens {
        push(Alt::Token(t.to_string()));
    }
    Term { alts }
}

fn token_term(tokens: &[&str]) -> Term {
    Term {
        alts: tokens.iter().map(|t| Alt::Token(t.to_string())).collect(),
    }
}

/// Tokens this long or shorter are matched whole.
const WHOLE_TOKEN: usize = 3;

fn token_sql(t: &str, weight: &str) -> String {
    if t.chars().count() > WHOLE_TOKEN {
        format!("'{t}':*{weight}")
    } else if weight.is_empty() {
        format!("'{t}'")
    } else {
        format!("'{t}':{weight}")
    }
}

fn alt_sql(a: &Alt, cut: bool, weight: Option<char>) -> String {
    let weight = weight.map(String::from).unwrap_or_default();
    let w = |t: &str| {
        let t = if cut { cut_word(t) } else { t.to_string() };
        format!("'{t}':*{weight}")
    };
    match a {
        Alt::Word(t) => w(t),
        Alt::Token(t) => token_sql(t, &weight),
        Alt::All(ws) => format!(
            "({})",
            ws.iter().map(|t| w(t)).collect::<Vec<_>>().join(" & ")
        ),
        Alt::Phrase(ws) => {
            format!(
                "({})",
                ws.iter().map(|t| w(t)).collect::<Vec<_>>().join(" <-> ")
            )
        }
    }
}

/// A word cut to its first part, for the search that matches some words: `infinitely` gives
/// `infinit`.
fn cut_word(t: &str) -> String {
    let n = t.chars().count();
    let keep = if n <= 4 {
        n
    } else {
        (n * 7).div_ceil(10).max(4)
    };
    t.chars().take(keep).collect()
}

impl Parsed {
    /// Read a query. Never fails: a query with nothing to search for gives no terms.
    pub fn parse(q: &str) -> Parsed {
        let pieces = pieces(q);
        let mut typed = Vec::new();
        let mut excluded = Vec::new();
        let mut words_seen = 0usize;
        for p in &pieces {
            match p {
                Piece::Word(w) => {
                    typed.push(w.clone());
                    words_seen += 1;
                }
                Piece::Quoted(ws) => {
                    typed.extend(ws.iter().cloned());
                    words_seen += ws.len();
                }
                Piece::Excluded(ws) => excluded.extend(ws.iter().cloned()),
                Piece::Symbol(_) | Piece::NotMem => words_seen += 1,
            }
        }
        let several = q.trim().contains(char::is_whitespace) && words_seen > 1;
        let mut terms: Vec<Term> = Vec::new();
        let mut i = 0;
        while i < pieces.len() {
            match &pieces[i] {
                Piece::Word(_) => {
                    // The longest phrase that starts here.
                    let mut found = None;
                    for len in (2..=PHRASE_WORDS).rev() {
                        if i + len > pieces.len() {
                            continue;
                        }
                        let ws: Option<Vec<&str>> = pieces[i..i + len]
                            .iter()
                            .map(|p| match p {
                                Piece::Word(w) => Some(w.as_str()),
                                _ => None,
                            })
                            .collect();
                        let Some(ws) = ws else { continue };
                        let tokens = lookup(PHRASES, &ws.join(" "));
                        if !tokens.is_empty() {
                            found = Some((
                                len,
                                ws.iter().map(|w| w.to_string()).collect::<Vec<_>>(),
                                tokens,
                            ));
                            break;
                        }
                    }
                    if let Some((len, words, tokens)) = found {
                        let mut alts = vec![Alt::All(words)];
                        alts.extend(tokens.iter().map(|t| Alt::Token(t.to_string())));
                        terms.push(Term { alts });
                        i += len;
                        continue;
                    }
                    let Piece::Word(w) = &pieces[i] else {
                        unreachable!()
                    };
                    let filler = FILLER.contains(&w.as_str())
                        || (w.chars().count() == 1 && w.chars().all(char::is_alphabetic));
                    if !(several && filler) {
                        terms.push(word_term(w));
                    }
                }
                Piece::Symbol(tokens) => terms.push(token_term(tokens)),
                Piece::NotMem => terms.push(Term {
                    alts: vec![
                        Alt::All(vec!["not".into(), "mem".into()]),
                        Alt::Token("nmem".into()),
                    ],
                }),
                Piece::Quoted(ws) => terms.push(Term {
                    alts: vec![Alt::Phrase(ws.clone())],
                }),
                Piece::Excluded(_) => {}
            }
            i += 1;
        }
        // A query of filler words only still searches for them.
        if terms.is_empty() && excluded.is_empty() {
            for p in &pieces {
                if let Piece::Word(w) = p {
                    terms.push(word_term(w));
                }
            }
        }
        terms.dedup();
        excluded.dedup();
        Parsed {
            terms,
            excluded,
            typed,
        }
    }

    /// True when the query has nothing to search for.
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// How many terms a theorem must match.
    pub fn len(&self) -> usize {
        self.terms.len()
    }

    fn not_sql(&self) -> String {
        self.excluded
            .iter()
            .map(|w| format!(" & !'{w}':*"))
            .collect()
    }

    /// Every term: `('two':*) & ('le':* | 'lt':*)`, without the excluded words. Empty when there
    /// is nothing to search for.
    pub fn all(&self) -> String {
        self.all_weighted(None)
    }

    /// Every term, matched only in the parts of the search vector with this weight: `Some('A')`
    /// matches only names.
    pub fn all_weighted(&self, weight: Option<char>) -> String {
        if self.terms.is_empty() {
            return String::new();
        }
        let body = self
            .terms
            .iter()
            .map(|t| {
                let alts: Vec<String> = t.alts.iter().map(|a| alt_sql(a, false, weight)).collect();
                format!("({})", alts.join(" | "))
            })
            .collect::<Vec<_>>()
            .join(" & ");
        format!("{body}{}", self.not_sql())
    }

    /// Any term, each word cut to its first part: the search used when no theorem matches every
    /// term. Empty when there is nothing to search for.
    pub fn any(&self) -> String {
        // The word as typed is cut; its stems and tokens are already short. A word that starts
        // with one already offered adds nothing.
        let mut words: Vec<String> = Vec::new();
        let mut alts: Vec<String> = Vec::new();
        for t in &self.terms {
            for (k, a) in t.alts.iter().enumerate() {
                let sql = match a {
                    Alt::Word(w) => {
                        let w = if k == 0 { cut_word(w) } else { w.clone() };
                        if words.iter().any(|o| w.starts_with(o.as_str())) {
                            continue;
                        }
                        words.push(w.clone());
                        format!("'{w}':*")
                    }
                    _ => alt_sql(a, k == 0, None),
                };
                if !alts.contains(&sql) {
                    alts.push(sql);
                }
            }
        }
        if alts.is_empty() {
            return String::new();
        }
        format!("({}){}", alts.join(" | "), self.not_sql())
    }

    /// The words to mark in results: every word a term matches, including stems and Mathlib
    /// tokens, longest first.
    pub fn marks(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut add = |w: &str| {
            if !w.is_empty() && !out.iter().any(|o| o == w) {
                out.push(w.to_string());
            }
        };
        for t in &self.terms {
            for a in &t.alts {
                match a {
                    Alt::Word(w) | Alt::Token(w) => add(w),
                    Alt::All(ws) | Alt::Phrase(ws) => ws.iter().for_each(|w| add(w)),
                }
            }
        }
        out.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
        out
    }

    /// The words of the query as typed, lower case.
    pub fn typed(&self) -> &[String] {
        &self.typed
    }
}

/// `q` with the word `from` (any letter case, at the start of a word) replaced by `to`, keeping
/// a capital first letter: `Nat.Prme.two_le` with `prme` → `prime` gives `Nat.Prime.two_le`.
pub fn replace_word(q: &str, from: &str, to: &str) -> String {
    let cs: Vec<(usize, char)> = q.char_indices().collect();
    let from_chars: Vec<char> = from.chars().collect();
    for (k, &(i, _)) in cs.iter().enumerate() {
        if k + from_chars.len() > cs.len() {
            break;
        }
        let at_start = k == 0 || !cs[k - 1].1.is_alphanumeric() || {
            let prev = cs[k - 1].1;
            prev.is_lowercase() && cs[k].1.is_uppercase()
        };
        if !at_start {
            continue;
        }
        let matches = from_chars
            .iter()
            .enumerate()
            .all(|(j, f)| cs[k + j].1.to_lowercase().eq(f.to_lowercase()));
        let ends = cs
            .get(k + from_chars.len())
            .is_none_or(|(_, c)| !c.is_alphanumeric() || c.is_uppercase());
        if matches && ends {
            let end = cs
                .get(k + from_chars.len())
                .map(|(e, _)| *e)
                .unwrap_or(q.len());
            let mut word = to.to_string();
            if cs[k].1.is_uppercase() {
                let mut cs = word.chars();
                if let Some(f) = cs.next() {
                    word = f.to_uppercase().chain(cs).collect();
                }
            }
            return format!("{}{word}{}", &q[..i], &q[end..]);
        }
    }
    q.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words_get_stems_and_mathlib_tokens() {
        let p = Parsed::parse("a divides b");
        assert_eq!(p.all(), "('divides':* | 'divide':* | 'dvd')");
        let p = Parsed::parse("infinitely many primes");
        assert_eq!(
            p.all(),
            "(('infinitely':* & 'many':*) | 'infinite':*) & ('primes':* | 'prime':*)"
        );
        assert_eq!(p.typed(), ["infinitely", "many", "primes"]);
    }

    #[test]
    fn symbols_become_name_tokens() {
        // Short tokens match whole words, so that `le` does not find `legendre`.
        assert_eq!(Parsed::parse("≤").all(), "('le')");
        assert_eq!(Parsed::parse("a ∣ b").all(), "('dvd')");
        assert_eq!(Parsed::parse("n ≤ m").all(), "('le')");
        assert_eq!(Parsed::parse("x <= y").all(), "('le')");
        assert_eq!(Parsed::parse("x⁻¹").all(), "('x':*) & ('inv')");
        assert_eq!(
            Parsed::parse("a ∉ s").all(),
            "(('not':* & 'mem':*) | 'nmem':*)"
        );
        assert_eq!(Parsed::parse("p ≠ 0").all(), "('ne') & ('0':* | 'zero':*)");
        assert_eq!(Parsed::parse("ℕ").all(), "('nat')");
        assert_eq!(Parsed::parse("fibonacci").all(), "('fibonacci':* | 'fib')");
    }

    #[test]
    fn phrases_and_filler() {
        let p = Parsed::parse("the square root of two is irrational");
        assert_eq!(
            p.all(),
            "(('square':* & 'root':*) | 'sqrt':*) & ('two':*) & ('irrational':*)"
        );
        // A Lean name keeps every word.
        assert_eq!(
            Parsed::parse("le_of_lt").all(),
            "('le':*) & ('of':*) & ('lt':*)"
        );
        assert_eq!(Parsed::parse("of").all(), "('of':*)");
        assert_eq!(
            Parsed::parse("less than or equal").all(),
            "(('less':* & 'than':* & 'or':* & 'equal':*) | 'le')"
        );
    }

    #[test]
    fn quotes_and_exclusions() {
        let p = Parsed::parse("\"quadratic reciprocity\" -jacobi");
        assert_eq!(
            p.all(),
            "(('quadratic':* <-> 'reciprocity':*)) & !'jacobi':*"
        );
        assert!(p.marks().contains(&"quadratic".to_string()));
        assert!(!p.marks().contains(&"jacobi".to_string()));
        // A minus inside a word or before a digit is not an exclusion.
        assert_eq!(Parsed::parse("x-y").all(), "('x':*) & ('y':*)");
        assert_eq!(Parsed::parse("-1").all(), "('1':* | 'one')");
        assert!(Parsed::parse("-jacobi").all().is_empty());
    }

    #[test]
    fn the_partial_search_cuts_words() {
        let p = Parsed::parse("infinitely many primes");
        assert_eq!(
            p.any(),
            "(('infinit':* & 'many':*) | 'infinite':* | 'prime':*)"
        );
        let p = Parsed::parse("primes in arithmetic progressions");
        assert_eq!(p.any(), "('prime':* | 'arithme':* | 'progressi':*)");
        let p = Parsed::parse("the square root of 2");
        assert_eq!(
            p.any(),
            "(('squar':* & 'root':*) | 'sqrt':* | '2':* | 'two')"
        );
    }

    #[test]
    fn weights_restrict_to_names() {
        assert_eq!(
            Parsed::parse("two le").all_weighted(Some('A')),
            "('two':*A) & ('le':*A)"
        );
    }

    #[test]
    fn stems_are_conservative() {
        assert_eq!(stems("primes"), ["prime"]);
        assert_eq!(stems("properties"), ["property"]);
        assert_eq!(stems("series"), Vec::<String>::new());
        assert_eq!(stems("mapping"), ["map"]);
        assert_eq!(stems("bounded"), ["bound"]);
        assert_eq!(stems("infinitely"), ["infinite"]);
        assert_eq!(stems("basis"), Vec::<String>::new());
        assert_eq!(stems("class"), Vec::<String>::new());
        assert_eq!(stems("classes"), ["class"]);
        assert_eq!(stems("is"), Vec::<String>::new());
    }

    #[test]
    fn marks_include_tokens() {
        let m = Parsed::parse("divides").marks();
        assert_eq!(m, ["divides", "divide", "dvd"]);
    }

    #[test]
    fn replaces_words_keeping_case() {
        assert_eq!(
            replace_word("Nat.Prme.two_le", "prme", "prime"),
            "Nat.Prime.two_le"
        );
        assert_eq!(
            replace_word("quadratc reciprocity", "quadratc", "quadratic"),
            "quadratic reciprocity"
        );
        assert_eq!(replace_word("isPrme", "prme", "prime"), "isPrime");
        assert_eq!(replace_word("abc", "zzz", "y"), "abc");
    }
}
