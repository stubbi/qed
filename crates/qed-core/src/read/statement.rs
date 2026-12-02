//! A Lean statement's shape: its text with what does not change the proposition set aside, so
//! that two spellings of one statement compare equal without elaborating either.
//!
//! The shape drops `theorem name` and the proof, names bound variables by position, writes
//! `∀ x : T,` binders and arguments `(x : T)` the same way, turns an unused hypothesis into an
//! implication, spells `Nat`, `Int`, `Rat`, `Real` and `Complex` as `ℕ`, `ℤ`, `ℚ`, `ℝ`, `ℂ` and
//! ASCII notation as Unicode, and writes `x.Prime` as `Nat.Prime x` when `x : ℕ`. It does not
//! unfold definitions, resolve `open` namespaces or apply coercions, so equal shapes mean "very
//! probably the same statement" and different shapes mean nothing. Only a type hash from Lean
//! itself is exact.

use std::collections::HashMap;

/// Why a text does not read as a Lean statement, or `None` when it does.
pub fn problem(text: &str) -> Option<String> {
    let key = super::search::statement_key(text);
    if key.trim().is_empty() {
        return Some("it is empty once the theorem name and the proof are taken off.".into());
    }
    let mut depth: Vec<char> = Vec::new();
    for c in key.chars() {
        match c {
            '(' | '{' | '[' | '⦃' | '⟨' => depth.push(c),
            ')' | '}' | ']' | '⦄' | '⟩' => {
                let want = match c {
                    ')' => '(',
                    '}' => '{',
                    ']' => '[',
                    '⦄' => '⦃',
                    _ => '⟨',
                };
                if depth.pop() != Some(want) {
                    return Some(format!("its brackets do not balance at '{c}'."));
                }
            }
            _ => {}
        }
    }
    if let Some(c) = depth.last() {
        return Some(format!("'{c}' is never closed."));
    }
    let lean_like = key.chars().any(|c| {
        matches!(
            c,
            ':' | '='
                | '≤'
                | '<'
                | '≥'
                | '>'
                | '≠'
                | '→'
                | '↔'
                | '∧'
                | '∨'
                | '¬'
                | '∀'
                | '∃'
                | '∣'
                | '∈'
                | '∉'
                | '⊆'
                | '⊂'
                | '∑'
                | '∏'
                | '.'
                | '^'
                | '+'
                | '*'
                | '-'
                | '/'
                | '('
        ) || c.is_ascii_digit()
            || ('\u{2100}'..='\u{214F}').contains(&c)
    });
    if !lean_like {
        return Some(
            "it reads as words. Give a Lean statement, such as (n : ℕ) : n + 0 = n.".into(),
        );
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Sym(String),
}

impl Tok {
    fn text(&self) -> &str {
        match self {
            Tok::Ident(s) | Tok::Sym(s) => s,
        }
    }
    fn is(&self, s: &str) -> bool {
        self.text() == s
    }
}

fn ident_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '_' | '\'' | '!' | '?' | '.')
        || ('\u{2080}'..='\u{2089}').contains(&c)
        || ('\u{1D62}'..='\u{1D6A}').contains(&c)
}

fn tokens(s: &str) -> Vec<Tok> {
    const ASCII: &[(&str, &str)] = &[
        ("<->", "↔"),
        ("->", "→"),
        ("<=", "≤"),
        (">=", "≥"),
        ("!=", "≠"),
        ("=>", "=>"),
        (":=", ":="),
    ];
    let chars: Vec<char> = s.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if let Some((a, u)) = ASCII.iter().find(|(a, _)| {
            let n = a.chars().count();
            i + n <= chars.len() && chars[i..i + n].iter().collect::<String>() == *a
        }) {
            out.push(Tok::Sym(u.to_string()));
            i += a.chars().count();
            continue;
        }
        if ident_char(c) && c != '.' && c != '!' && c != '?' {
            let start = i;
            while i < chars.len() && ident_char(chars[i]) {
                i += 1;
            }
            let mut w: String = chars[start..i].iter().collect();
            while w.ends_with('.') {
                w.pop();
                i -= 1;
            }
            out.push(Tok::Ident(w));
            continue;
        }
        out.push(Tok::Sym(c.to_string()));
        i += 1;
    }
    for t in &mut out {
        if let Tok::Ident(w) = t {
            let u = match w.as_str() {
                "Nat" => Some("ℕ"),
                "Int" => Some("ℤ"),
                "Rat" => Some("ℚ"),
                "Real" => Some("ℝ"),
                "Complex" => Some("ℂ"),
                "forall" => Some("∀"),
                "exists" => Some("∃"),
                "fun" | "λ" => Some("fun"),
                _ => None,
            };
            if let Some(u) = u {
                *t = if u == "fun" {
                    Tok::Ident(u.into())
                } else {
                    Tok::Sym(u.into())
                };
            }
        } else if t.is("↦") {
            *t = Tok::Sym("=>".into());
        }
    }
    // Universe levels by order of appearance: `Type u_1` and `Type u` are the same.
    let mut levels: HashMap<String, String> = HashMap::new();
    for i in 1..out.len() {
        if matches!(out[i - 1].text(), "Type" | "Sort")
            && let Tok::Ident(u) = &out[i]
            && u.chars().next().is_some_and(char::is_lowercase)
        {
            let n = levels.len();
            let p = levels
                .entry(u.clone())
                .or_insert_with(|| format!("u#{n}"))
                .clone();
            out[i] = Tok::Ident(p);
        }
    }
    out
}

/// The namespace dot notation on a value of this type resolves to: `ℕ` gives `Nat`.
fn namespace_of(ty: &[Tok]) -> Option<String> {
    let first = ty.first()?;
    match first.text() {
        "ℕ" => Some("Nat".into()),
        "ℤ" => Some("Int".into()),
        "ℚ" => Some("Rat".into()),
        "ℝ" => Some("Real".into()),
        "ℂ" => Some("Complex".into()),
        s if matches!(first, Tok::Ident(_)) && s.chars().next().is_some_and(char::is_uppercase) => {
            Some(s.to_string())
        }
        _ => None,
    }
}

/// A binder of the telescope: names (empty for an instance or a premise) and a type.
struct Binder {
    names: Vec<String>,
    ty: Vec<Tok>,
}

fn closing(open: &str) -> Option<&'static str> {
    match open {
        "(" => Some(")"),
        "{" => Some("}"),
        "[" => Some("]"),
        "⦃" => Some("⦄"),
        "{{" => Some("}}"),
        _ => None,
    }
}

/// The index just after the bracket group that opens at `i`.
fn group_end(t: &[Tok], i: usize) -> Option<usize> {
    let open = t.get(i)?.text().to_string();
    let close = closing(&open)?;
    let mut depth = 0;
    for (j, tok) in t.iter().enumerate().skip(i) {
        if tok.is(&open) {
            depth += 1;
        } else if tok.is(close) {
            depth -= 1;
            if depth == 0 {
                return Some(j + 1);
            }
        }
    }
    None
}

/// `(a b : T)`, `{a : T}`, `[T]`, `[inst : T]` as a binder.
fn binder_group(g: &[Tok]) -> Option<Binder> {
    let inner = &g[1..g.len() - 1];
    let colon = inner.iter().position(|t| t.is(":"));
    match colon {
        Some(c) if inner[..c].iter().all(|t| matches!(t, Tok::Ident(_))) && c > 0 => Some(Binder {
            names: if g[0].is("[") {
                vec![]
            } else {
                inner[..c].iter().map(|t| t.text().to_string()).collect()
            },
            ty: inner[c + 1..].to_vec(),
        }),
        None if g[0].is("[") => Some(Binder {
            names: vec![],
            ty: inner.to_vec(),
        }),
        _ => None,
    }
}

/// Top-level positions of `sym` in `t`, outside brackets.
fn top_level(t: &[Tok], sym: &str) -> Vec<usize> {
    let mut depth = 0i32;
    let mut out = Vec::new();
    for (i, tok) in t.iter().enumerate() {
        match tok.text() {
            "(" | "{" | "[" | "⦃" | "⟨" => depth += 1,
            ")" | "}" | "]" | "⦄" | "⟩" => depth -= 1,
            s if s == sym && depth == 0 => out.push(i),
            _ => {}
        }
    }
    out
}

/// The statement's shape as one string, or `None` when the text does not parse far enough.
pub fn shape(text: &str) -> Option<String> {
    let key = super::search::statement_key(text);
    // Universe parameters, as exported types start: `.{u_1} {α : Type u_1} ...`.
    let key = match key.strip_prefix(".{").and_then(|r| r.split_once('}')) {
        Some((_, rest)) => rest.trim_start().to_string(),
        None => key,
    };
    let mut t = tokens(&key);
    let mut binders: Vec<Binder> = Vec::new();
    // Arguments before the colon.
    let mut i = 0;
    while let Some(end) = t.get(i).and_then(|_| group_end(&t, i)) {
        match binder_group(&t[i..end]) {
            Some(b) => binders.push(b),
            None => break,
        }
        i = end;
    }
    if i > 0 {
        if !t.get(i).is_some_and(|x| x.is(":")) {
            return None;
        }
        t = t[i + 1..].to_vec();
    } else if t.first().is_some_and(|x| x.is(":")) {
        t.remove(0);
    }
    // Leading ∀ binders and top-level premises of the body join the telescope.
    loop {
        if t.first().is_some_and(|x| x.is("∀")) {
            let comma = top_level(&t, ",").first().copied()?;
            let head = &t[1..comma];
            let mut j = 0;
            let mut found = false;
            while let Some(end) = head.get(j).and_then(|_| group_end(head, j)) {
                binders.push(binder_group(&head[j..end])?);
                j = end;
                found = true;
            }
            if !found {
                let colon = head.iter().position(|x| x.is(":"));
                let (names, ty) = match colon {
                    Some(c) => (&head[..c], head[c + 1..].to_vec()),
                    None => (head, vec![Tok::Sym("_".into())]),
                };
                if names.is_empty() || !names.iter().all(|x| matches!(x, Tok::Ident(_))) {
                    return None;
                }
                binders.push(Binder {
                    names: names.iter().map(|x| x.text().to_string()).collect(),
                    ty,
                });
            }
            t = t[comma + 1..].to_vec();
            continue;
        }
        let arrows = top_level(&t, "→");
        match arrows.first() {
            Some(&a) if a > 0 => {
                binders.push(Binder {
                    names: vec![],
                    ty: t[..a].to_vec(),
                });
                t = t[a + 1..].to_vec();
            }
            _ => break,
        }
    }
    if t.is_empty() {
        return None;
    }
    // Name bound variables by position and resolve dot notation on them.
    let mut names: HashMap<String, String> = HashMap::new();
    let mut types: HashMap<String, Option<String>> = HashMap::new();
    let mut next = 0usize;
    let mut out: Vec<String> = Vec::new();
    let all_later: Vec<Vec<Tok>> = (0..binders.len())
        .map(|k| {
            binders[k + 1..]
                .iter()
                .flat_map(|b| b.ty.clone())
                .chain(t.iter().cloned())
                .collect()
        })
        .collect();
    for (k, b) in binders.iter().enumerate() {
        let ty = rename(&b.ty, &names, &types, &mut next);
        let used: Vec<&String> = b
            .names
            .iter()
            .filter(|n| mentions(&all_later[k], n))
            .collect();
        if used.is_empty() {
            out.push(format!("{ty} →"));
            continue;
        }
        for n in &b.names {
            let p = format!("#{next}");
            next += 1;
            names.insert(n.clone(), p.clone());
            types.insert(n.clone(), namespace_of(&b.ty));
            out.push(format!("∀ {p} : {ty} ,"));
        }
    }
    out.push(rename(&t, &names, &types, &mut next));
    Some(out.join(" "))
}

/// Whether `name` occurs in `t`, alone or as the head of `name.field`.
fn mentions(t: &[Tok], name: &str) -> bool {
    t.iter().any(|x| match x {
        Tok::Ident(s) => s == name || s.strip_prefix(name).is_some_and(|r| r.starts_with('.')),
        _ => false,
    })
}

const BINDS: &[&str] = &["∀", "∃", "∃!", "fun", "∑", "∏", "⋃", "⋂", "Σ", "Π"];

/// Rename bound names in `t`: those already known, and those bound inside it, in order.
fn rename(
    t: &[Tok],
    outer: &HashMap<String, String>,
    types: &HashMap<String, Option<String>>,
    next: &mut usize,
) -> String {
    let mut names = outer.clone();
    let mut out: Vec<String> = Vec::new();
    let mut binding = false;
    for (i, tok) in t.iter().enumerate() {
        if BINDS.contains(&tok.text()) {
            binding = true;
            out.push(tok.text().to_string());
            continue;
        }
        if binding {
            if matches!(tok.text(), "," | "=>" | ":" | "∈" | "in") {
                binding = false;
            } else if let Tok::Ident(n) = tok
                && !t.get(i + 1).is_some_and(|x| x.is("."))
            {
                let p = format!("${next}");
                *next += 1;
                names.insert(n.clone(), p.clone());
                out.push(p);
                continue;
            }
        }
        match tok {
            Tok::Ident(s) => {
                if let Some(p) = names.get(s) {
                    out.push(p.clone());
                } else if let Some((head, field)) = s.split_once('.')
                    && let Some(p) = names.get(head)
                {
                    match types.get(head).cloned().flatten() {
                        Some(ns) => out.push(format!("{ns}.{field} {p}")),
                        None => out.push(format!("{p}.{field}")),
                    }
                } else {
                    out.push(s.clone());
                }
            }
            Tok::Sym(s) => out.push(s.clone()),
        }
    }
    out.join(" ")
}

/// How alike two shapes are, from 0 to 1: the Dice coefficient of their token pairs.
pub fn similarity(a: &str, b: &str) -> f64 {
    fn pairs(s: &str) -> HashMap<(String, String), usize> {
        let w: Vec<&str> = s.split_whitespace().collect();
        let mut m = HashMap::new();
        for p in w.windows(2) {
            *m.entry((p[0].to_string(), p[1].to_string())).or_insert(0) += 1;
        }
        m
    }
    let (pa, pb) = (pairs(a), pairs(b));
    let total: usize = pa.values().sum::<usize>() + pb.values().sum::<usize>();
    if total == 0 {
        return if a.trim() == b.trim() { 1.0 } else { 0.0 };
    }
    let common: usize = pa
        .iter()
        .map(|(k, n)| (*n).min(pb.get(k).copied().unwrap_or(0)))
        .sum();
    2.0 * common as f64 / total as f64
}

/// The words of a shape that say what it is about, for finding candidates by full text: names
/// of three or more letters, lower case, at most eight, longest first.
pub fn words(shape: &str) -> Vec<String> {
    super::search::statement_tokens(
        &shape
            .split_whitespace()
            .filter(|w| !w.starts_with('#') && !w.starts_with('$'))
            .collect::<Vec<_>>()
            .join(" "),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const STORED: &str = "(n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p";

    #[test]
    fn spellings_of_one_statement_have_one_shape() {
        let s = shape(STORED).expect("stored parses");
        for text in [
            "theorem foo (m : ℕ) : ∃ q, m ≤ q ∧ Nat.Prime q",
            "theorem t (n : Nat) : ∃ p, n ≤ p ∧ Nat.Prime p",
            "∀ n : ℕ, ∃ p, n ≤ p ∧ Nat.Prime p",
            "∀ (k : ℕ), ∃ p, k ≤ p ∧ Nat.Prime p",
            "lemma x (n : ℕ) : ∃ p, n ≤ p ∧ Nat.Prime p := by exact?",
        ] {
            assert_eq!(shape(text).as_deref(), Some(s.as_str()), "{text}");
        }
    }

    #[test]
    fn universe_parameters_are_set_aside() {
        assert_eq!(
            shape(
                ".{u_1} {α : Type u_1} [AddGroup α] (s : AddSubgroup α) : Nat.card s ∣ Nat.card α"
            ),
            shape(
                "theorem x {β : Type u} [AddGroup β] (t : AddSubgroup β) : Nat.card t ∣ Nat.card β"
            )
        );
    }

    #[test]
    fn hypotheses_and_premises_match() {
        let a = shape("theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p").expect("a");
        let b = shape("∀ {p : ℕ}, Nat.Prime p → 2 ≤ p").expect("b");
        assert_eq!(a, b);
    }

    #[test]
    fn different_statements_differ() {
        let a = shape(STORED).expect("a");
        let b = shape("(n : ℕ) : ∃ p, n < p ∧ Nat.Prime p").expect("b");
        assert_ne!(a, b);
        let s = similarity(&a, &b);
        assert!(s > 0.5 && s < 1.0, "{s}");
        assert_eq!(similarity(&a, &a), 1.0);
    }

    #[test]
    fn problems_are_named() {
        assert!(problem("hello world").is_some());
        assert!(problem("theorem t (n : ℕ : n = n").is_some());
        assert!(problem("").is_some());
        assert!(problem("(n : ℕ) : n + 0 = n").is_none());
        assert!(problem("Nat.Prime 7").is_none());
    }

    #[test]
    fn shape_words_leave_out_bound_names() {
        let s =
            shape("theorem t (prime_bound : ℕ) : ∃ p, prime_bound ≤ p ∧ Nat.Prime p").expect("s");
        let w = words(&s);
        assert!(w.contains(&"prime".to_string()), "{w:?}");
        assert!(!w.iter().any(|x| x.contains("bound")), "{w:?}");
    }
}
