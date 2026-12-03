//! A Lean statement's shape: its text with what does not change the proposition set aside, so
//! that two spellings of one statement compare equal without elaborating either.
//!
//! The shape drops `theorem name`, attributes and the proof, names bound variables by position,
//! writes `∀ x : T,` binders and arguments `(x : T)` the same way, gives each bound variable a
//! binder of its own, leaves out the types of `∃` and `fun` binders as Lean prints them, turns an
//! unused hypothesis into an implication, spells `Nat`, `Int`, `Rat`, `Real` and `Complex` as `ℕ`,
//! `ℤ`, `ℚ`, `ℝ`, `ℂ` and ASCII notation as Unicode, writes `a ∉ b` as `¬a ∈ b`, drops brackets
//! that change nothing, and writes `x.Prime` as `Nat.Prime x` when `x : ℕ`. A statement that is
//! the negation of another, `¬ ∀ l, …`, has the shape `¬ ( S )` where `S` is the other's shape, so
//! a disproof is found by the statement it refutes ([`negated`]). It does not unfold definitions,
//! resolve `open` namespaces or apply coercions, so equal shapes mean "very probably the same
//! statement" and different shapes mean nothing. Only a type hash from Lean itself is exact.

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
        if c == '∃' && chars.get(i + 1) == Some(&'!') {
            out.push(Tok::Sym("∃!".into()));
            i += 2;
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
    let mut t = normalise(tokens(&key));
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
    shape_of(binders, t)
}

/// The shape of a body under a telescope of binders.
fn shape_of(mut binders: Vec<Binder>, mut t: Vec<Tok>) -> Option<String> {
    // Leading ∀ binders and top-level premises of the body join the telescope.
    loop {
        t = unwrap(t);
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
    // A whole statement that is a negation: `¬ ∀ l, …`, `¬(∀ (l : …), …)` and `¬ p = q` read as the
    // negation of the statement after `¬`, shaped as a statement of its own.
    if binders.is_empty() && t[0].is("¬") && negation_covers(&t[1..]) {
        let inner = shape_of(vec![], t[1..].to_vec())?;
        return Some(format!("¬ ( {inner} )"));
    }
    // Name bound variables by position and resolve dot notation on them.
    let mut names: HashMap<String, String> = HashMap::new();
    let mut types: HashMap<String, Option<String>> = HashMap::new();
    let mut next = 0usize;
    let mut out: Vec<String> = Vec::new();
    for b in &mut binders {
        b.ty = unwrap(std::mem::take(&mut b.ty));
    }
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

/// The statement a whole-statement negation shape `¬ ( S )` negates: `S`.
pub fn negated(shape: &str) -> Option<String> {
    let inner = shape.strip_prefix("¬ ( ")?.strip_suffix(" )")?;
    // The bracket after `¬` must close at the very end: `¬ ( a ) ∧ ( b )` is no negation of a whole.
    let mut depth = 0i32;
    for w in inner.split_whitespace() {
        match w {
            "(" | "[" | "{" | "⦃" | "⟨" => depth += 1,
            ")" | "]" | "}" | "⦄" | "⟩" => {
                depth -= 1;
                if depth < 0 {
                    return None;
                }
            }
            _ => {}
        }
    }
    (depth == 0).then(|| inner.to_string())
}

/// Connectives that bind more loosely than `¬`: a `¬` before them negates only what comes first.
const LOOSER_THAN_NOT: &[&str] = &["∧", "∨", "→", "↔", ","];

/// Whether `¬` followed by `rest` negates all of `rest`.
fn negation_covers(rest: &[Tok]) -> bool {
    if rest.is_empty() {
        return false;
    }
    if matches!(rest[0].text(), "∀" | "∃" | "∃!") {
        return true;
    }
    LOOSER_THAN_NOT
        .iter()
        .all(|c| top_level(rest, c).is_empty())
}

/// `t` without brackets around all of it: `(∀ n, P n)` gives `∀ n, P n`.
fn unwrap(mut t: Vec<Tok>) -> Vec<Tok> {
    while t.first().is_some_and(|x| x.is("(")) && group_end(&t, 0) == Some(t.len()) {
        t = t[1..t.len() - 1].to_vec();
    }
    t
}

/// Spellings of one term that Lean prints one way: brackets around a single token or after `¬`
/// where they change nothing are dropped, and `a ∉ b` is written `¬a ∈ b`.
fn normalise(t: Vec<Tok>) -> Vec<Tok> {
    let mut out: Vec<Tok> = Vec::with_capacity(t.len());
    let mut i = 0;
    while i < t.len() {
        if t[i].is("(")
            && let Some(end) = group_end(&t, i)
        {
            let inner = normalise(t[i + 1..end - 1].to_vec());
            let after_not = out.last().is_some_and(|x| x.is("¬"));
            let redundant = inner.len() == 1
                || (after_not
                    && !inner.is_empty()
                    && (LOOSER_THAN_NOT
                        .iter()
                        .all(|c| top_level(&inner, c).is_empty())
                        || (matches!(inner[0].text(), "∀" | "∃" | "∃!") && end == t.len())));
            if redundant {
                out.extend(inner);
            } else {
                out.push(t[i].clone());
                out.extend(inner);
                out.push(t[end - 1].clone());
            }
            i = end;
            continue;
        }
        if t[i].is("∉") {
            // The left side runs back to the nearest token that binds more loosely than `∈`.
            let mut k = out.len();
            while k > 0 {
                let x = &out[k - 1];
                if matches!(x.text(), ")" | "]" | "}" | "⟩") {
                    let mut depth = 0;
                    let mut j = k;
                    while j > 0 {
                        j -= 1;
                        match out[j].text() {
                            ")" | "]" | "}" | "⟩" => depth += 1,
                            "(" | "[" | "{" | "⟨" => {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    k = j;
                    continue;
                }
                if matches!(
                    x.text(),
                    "," | "("
                        | "["
                        | "{"
                        | "⟨"
                        | ":"
                        | "=>"
                        | "¬"
                        | "→"
                        | "↔"
                        | "∧"
                        | "∨"
                        | "="
                        | "≠"
                        | "<"
                        | ">"
                        | "≤"
                        | "≥"
                        | "∈"
                        | "∣"
                ) || BINDS.contains(&x.text())
                {
                    break;
                }
                k -= 1;
            }
            out.insert(k, Tok::Sym("¬".into()));
            out.push(Tok::Sym("∈".into()));
            i += 1;
            continue;
        }
        out.push(t[i].clone());
        i += 1;
    }
    out
}

/// Whether `name` occurs in `t`, alone or as the head of `name.field`.
fn mentions(t: &[Tok], name: &str) -> bool {
    t.iter().any(|x| match x {
        Tok::Ident(s) => s == name || s.strip_prefix(name).is_some_and(|r| r.starts_with('.')),
        _ => false,
    })
}

const BINDS: &[&str] = &["∀", "∃", "∃!", "fun", "∑", "∏", "⋃", "⋂", "Σ", "Π"];

/// Binders Lean prints without the bound variable's type (`∃ n, n > 5`, `fun x => x`): their
/// shape leaves the type out, so `∃ n : ℕ, n > 5` and `∃ n, n > 5` compare equal.
const UNTYPED: &[&str] = &["∃", "∃!", "fun"];

/// Relations a binder may bound its variable with: `∀ x ∈ s, …`, `∃ n < 5, …`.
const BINDER_PREDICATES: &[&str] = &["∈", "∉", "<", "≤", ">", "≥", "≠", "⊆", "⊂"];

/// Rename bound names in `t`: those already known, and those bound inside it, in order. Each
/// variable a binder introduces gets a binder of its own (`∃ a b, …` is `∃ a, ∃ b, …`), with its
/// type in one spelling (`∀ (x : T),` and `∀ x : T,` are the same).
fn rename(
    t: &[Tok],
    outer: &HashMap<String, String>,
    types: &HashMap<String, Option<String>>,
    next: &mut usize,
) -> String {
    let mut names = outer.clone();
    let mut types = types.clone();
    let mut out: Vec<String> = Vec::new();
    let mut binding = false;
    let mut i = 0;
    while i < t.len() {
        let tok = &t[i];
        if BINDS.contains(&tok.text()) {
            if let Some((parts, end)) = binder(t, i, &mut names, &mut types, next) {
                out.extend(parts);
                i = end;
                continue;
            }
            binding = true;
            out.push(tok.text().to_string());
            i += 1;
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
                i += 1;
                continue;
            }
        }
        match tok {
            Tok::Ident(s) => out.push(resolve(s, &names, &types, out.last())),
            Tok::Sym(s) => out.push(s.clone()),
        }
        i += 1;
    }
    out.join(" ")
}

/// One group of a binder: its names, its type, and a relation that bounds it (`∀ x ∈ s,`).
type BinderGroup = (Vec<String>, Option<Vec<Tok>>, Option<Vec<Tok>>);

/// The binder that starts at `t[i]` (`∀`, `∃`, `fun`, …) up to its `,` or `=>`, in one spelling,
/// and the index after it. `None` when it is not one QED reads.
fn binder(
    t: &[Tok],
    i: usize,
    names: &mut HashMap<String, String>,
    types: &mut HashMap<String, Option<String>>,
    next: &mut usize,
) -> Option<(Vec<String>, usize)> {
    let q = t[i].text();
    let sep = if q == "fun" { "=>" } else { "," };
    let rel = top_level(&t[i + 1..], sep).first().copied()?;
    let head = &t[i + 1..i + 1 + rel];
    let end = i + rel + 2;
    let mut groups: Vec<BinderGroup> = Vec::new();
    if head.first().is_some_and(|x| closing(x.text()).is_some()) {
        let mut j = 0;
        while j < head.len() {
            let e = group_end(head, j)?;
            let b = binder_group(&head[j..e])?;
            groups.push((b.names, Some(unwrap(b.ty)), None));
            j = e;
        }
    } else {
        let idents = head
            .iter()
            .take_while(|x| matches!(x, Tok::Ident(_)))
            .count();
        if idents == 0 {
            return None;
        }
        let ns: Vec<String> = head[..idents]
            .iter()
            .map(|x| x.text().to_string())
            .collect();
        match head.get(idents) {
            None => groups.push((ns, None, None)),
            Some(x) if x.is(":") => {
                groups.push((ns, Some(unwrap(head[idents + 1..].to_vec())), None))
            }
            Some(x) if BINDER_PREDICATES.contains(&x.text()) => {
                groups.push((ns, None, Some(head[idents..].to_vec())))
            }
            Some(_) => return None,
        }
    }
    let mut parts = Vec::new();
    for (ns, ty, bound) in groups {
        let ty_text = ty.as_ref().map(|ty| rename(ty, names, types, next));
        let bound_text = bound.as_ref().map(|b| rename(b, names, types, next));
        if ns.is_empty() {
            // An instance binder: `∀ [Foo α], …` reads as `Foo α → …`.
            parts.push(format!("{} →", ty_text?));
            continue;
        }
        for n in ns {
            let p = format!("${next}");
            *next += 1;
            names.insert(n.clone(), p.clone());
            types.insert(n, ty.as_deref().and_then(namespace_of));
            let mut part = format!("{q} {p}");
            if let Some(ty) = &ty_text
                && !UNTYPED.contains(&q)
            {
                part.push_str(&format!(" : {ty}"));
            }
            if let Some(b) = &bound_text {
                part.push_str(&format!(" {b}"));
            }
            part.push_str(&format!(" {sep}"));
            parts.push(part);
        }
    }
    Some((parts, end))
}

/// A name in a body: a bound variable by position, and dot notation on one spelled out, with the
/// brackets Lean prints when the result is an argument: `f l.reverse` is `f (List.reverse l)`.
fn resolve(
    s: &str,
    names: &HashMap<String, String>,
    types: &HashMap<String, Option<String>>,
    before: Option<&String>,
) -> String {
    if let Some(p) = names.get(s) {
        return p.clone();
    }
    let Some((head, fields)) = s.split_once('.') else {
        return s.to_string();
    };
    let Some(p) = names.get(head) else {
        return s.to_string();
    };
    let Some(ns) = types.get(head).cloned().flatten() else {
        return format!("{p}.{fields}");
    };
    // `l.reverse.length`: each field after the first applies to the one before, in the same
    // namespace as far as QED can tell without elaborating.
    let mut cur = p.clone();
    for (k, f) in fields.split('.').enumerate() {
        cur = if k == 0 {
            format!("{ns}.{f} {cur}")
        } else {
            format!("{ns}.{f} ( {cur} )")
        };
    }
    let argument = before
        .and_then(|b| b.split_whitespace().last())
        .is_some_and(|w| {
            matches!(w, ")" | "]")
                || w.starts_with(['#', '$'])
                || (w
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
                    && !matches!(w, "fun" | "then" | "else" | "if" | "in"))
        });
    if argument { format!("( {cur} )") } else { cur }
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

    /// Each input as people write it, beside the text the engine stores for the same theorem (Lean's
    /// printed form: `∀` binders, `Nat`, `∃` without binder types, dot notation spelled out).
    const SAME: &[(&str, &str)] = &[
        (
            "theorem t (a b : Nat) : a + b = b + a",
            "∀ (a b : Nat), a + b = b + a",
        ),
        (
            "theorem Demo.add_comm' (a b : Nat) : a + b = b + a := Nat.add_comm a b",
            "∀ (a b : Nat), a + b = b + a",
        ),
        (
            "(a b : Nat) : a + b = b + a",
            "∀ (a b : Nat), a + b = b + a",
        ),
        (
            "theorem t (a b : ℕ) : a + b = b + a",
            "∀ (a b : Nat), a + b = b + a",
        ),
        ("∀ a b : Nat, a + b = b + a", "∀ (a b : Nat), a + b = b + a"),
        (
            "theorem x (a b : ℕ) : a + b = b + a",
            "∀ (a b : Nat), a + b = b + a",
        ),
        ("theorem q : ∃ n : Nat, n > 5", "∃ n, n > 5"),
        ("theorem q : ∃ n : Nat, n > 5", "∃ (n : Nat), n > 5"),
        ("theorem e (p : Prop) : p ∨ ¬p", "∀ (p : Prop), p ∨ ¬p"),
        ("theorem t (n : Nat) : n * 1 = n", "∀ (n : Nat), n * 1 = n"),
        ("theorem t : ∀ n : Nat, n * 1 = n", "∀ (n : Nat), n * 1 = n"),
        ("theorem t : ∀ n : Nat, n + 0 = n", "∀ (n : Nat), n + 0 = n"),
        ("(n : ℕ) : n + 0 = n", "∀ (n : Nat), n + 0 = n"),
        ("theorem t (n : ℕ) : n + 0 = n", "∀ (n : Nat), n + 0 = n"),
        ("∀ n : Nat, n + 0 = n", "∀ (n : Nat), n + 0 = n"),
        (
            "@[simp] theorem foo (n : ℕ) : n + 0 = n := rfl",
            "∀ (n : Nat), n + 0 = n",
        ),
        (
            "/-- Adding zero. -/\nprotected lemma Foo.bar\n    (n : Nat) :\n    n + 0 = n := by simp",
            "∀ (n : Nat), n + 0 = n",
        ),
        (
            "theorem t (l : List Nat) : l.reverse.reverse = l",
            "∀ (l : List Nat), List.reverse (List.reverse l) = l",
        ),
        (
            "theorem x (l : List Nat) : List.reverse (List.reverse l) = l",
            "∀ (l : List Nat), List.reverse (List.reverse l) = l",
        ),
        (
            "theorem t (l : List ℕ) (f : List ℕ → ℕ) : f l.reverse = f l.reverse",
            "∀ (l : List Nat) (f : List Nat → Nat), f (List.reverse l) = f (List.reverse l)",
        ),
        ("theorem t (x : Nat) : x ∉ []", "∀ (x : Nat), ¬x ∈ []"),
        ("theorem t : ∃ a b : Nat, a + b = 2", "∃ a b, a + b = 2"),
        ("theorem t : ∃ a, ∃ b, a + b = 2", "∃ a b, a + b = 2"),
        (
            "theorem t : ∃ a b : Nat, a + b = 2",
            "∃ (a b : Nat), a + b = 2",
        ),
        (
            "theorem t : ∃ a, ∃ b, a + b = 2",
            "∃ (a b : Nat), a + b = 2",
        ),
        (
            "theorem t (p : ℕ → Prop) (h : ∀ n : ℕ, p n) (n : ℕ) : p n → p n",
            "∀ (p : Nat → Prop), (∀ (n : Nat), p n) → ∀ (n : Nat), p n → p n",
        ),
        (
            "theorem t (a b : Nat) : ¬(a = b) ∨ a = b",
            "∀ (a b : Nat), ¬a = b ∨ a = b",
        ),
        (
            "theorem t : ¬ ∀ l : List Nat, List.reverse l = l",
            "¬∀ (l : List Nat), List.reverse l = l",
        ),
        (
            "¬(∀ (l : List Nat), List.reverse l = l)",
            "¬∀ (l : List Nat), List.reverse l = l",
        ),
        (
            "theorem t : ¬∀ (l : List Nat), List.reverse l = l",
            "¬∀ (l : List Nat), List.reverse l = l",
        ),
        (
            "theorem t : (∀ n : Nat, n + 0 = n)",
            "∀ (n : Nat), n + 0 = n",
        ),
        (
            "theorem «my theorem» (n : Nat) : n + 0 = n",
            "∀ (n : Nat), n + 0 = n",
        ),
    ];

    #[test]
    fn statements_as_people_write_them_have_the_engines_shape() {
        for (input, stored) in SAME {
            let a = shape(input);
            assert!(a.is_some(), "{input} does not parse");
            assert_eq!(a, shape(stored), "{input}  vs  {stored}");
        }
    }

    #[test]
    fn different_statements_keep_different_shapes() {
        for (a, b) in [
            ("(n : ℕ) : n + 0 = n", "(n : ℤ) : n + 0 = n"),
            (
                "theorem t (a b : Prop) : ¬a ∧ b",
                "theorem t (a b : Prop) : ¬(a ∧ b)",
            ),
            (
                "theorem t (a b : Nat) : a + b = b + a",
                "theorem t (a b : Nat) : a + b = a + b",
            ),
            ("∀ (a b : Nat), a ≤ b", "∀ (a b : Nat), b ≤ a"),
            (
                "theorem t : ¬∀ (n : Nat), n = 0",
                "theorem t : ∀ (n : Nat), ¬n = 0",
            ),
        ] {
            assert_ne!(shape(a), shape(b), "{a}  vs  {b}");
        }
    }

    #[test]
    fn the_negation_of_a_whole_statement_is_found() {
        let stored = shape("¬∀ (l : List Nat), List.reverse l = l").expect("stored");
        let refuted = negated(&stored).expect("a negation");
        for asked in [
            "theorem t (l : List Nat) : List.reverse l = l",
            "theorem t (l : List Nat) : l.reverse = l",
            "∀ (l : List Nat), List.reverse l = l",
            "∀ l : List ℕ, l.reverse = l",
        ] {
            assert_eq!(shape(asked).as_deref(), Some(refuted.as_str()), "{asked}");
        }
        for not_negations in [
            "∀ (x : Nat), ¬x = 1",
            "theorem t (a b : Prop) : ¬a ∧ b",
            "theorem t (a b : Prop) : ¬(a ∨ b) ∧ (a ∨ b)",
            "∀ (n : Nat), n + 0 = n",
        ] {
            let s = shape(not_negations).expect("parses");
            assert_eq!(negated(&s), None, "{not_negations}: {s}");
        }
        assert_eq!(
            negated(&shape("theorem t : ¬ (2 = 3)").expect("parses")),
            shape("2 = 3")
        );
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
