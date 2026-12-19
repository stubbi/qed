//! A statement printed by Lean without notation and with full names (`pp.notation false`,
//! `pp.fullNames true`), rewritten as QED's own printer (`qed-verify/src/pretty.rs`) writes it:
//! the core notation of `Init` (`=`, `≤`, `+`, `∣`, `∈`, `¬`, `∧`, `↔`, `∃`, …) applied, every other
//! constant by its full name, no library notation.
//!
//! The corpus a benchmark loads was exported by another tool, which writes statements this way.
//! QED's search indexes the text its printer wrote, so the benchmark rewrites the corpus's text
//! first. The rewrite reads the text, not the expression: when it meets something it does not
//! know (a `match`, a structure instance), it gives `None`, and the caller keeps the text as it
//! was.

/// Binary notation as QED's printer applies it: constant, symbol, precedence, associativity
/// (`l`, `r` or `n`). The same table as `INFIX` in `qed-verify/src/pretty.rs`, by explicit
/// arguments: Lean's printer without notation shows only those.
const INFIX: &[(&str, &str, u32, char)] = &[
    ("Eq", "=", 50, 'n'),
    ("Ne", "≠", 50, 'n'),
    ("LT.lt", "<", 50, 'n'),
    ("LE.le", "≤", 50, 'n'),
    ("GT.gt", ">", 50, 'n'),
    ("GE.ge", "≥", 50, 'n'),
    ("Dvd.dvd", "∣", 50, 'n'),
    ("BEq.beq", "==", 50, 'n'),
    ("HasSubset.Subset", "⊆", 50, 'n'),
    ("HasSSubset.SSubset", "⊂", 50, 'n'),
    ("Iff", "↔", 20, 'n'),
    ("And", "∧", 35, 'r'),
    ("Or", "∨", 30, 'r'),
    ("HAdd.hAdd", "+", 65, 'l'),
    ("HSub.hSub", "-", 65, 'l'),
    ("HMul.hMul", "*", 70, 'l'),
    ("HDiv.hDiv", "/", 70, 'l'),
    ("HMod.hMod", "%", 70, 'l'),
    ("HPow.hPow", "^", 80, 'r'),
    ("HAppend.hAppend", "++", 65, 'l'),
    ("HSMul.hSMul", "•", 73, 'r'),
    ("Union.union", "∪", 65, 'l'),
    ("Inter.inter", "∩", 70, 'l'),
    ("Function.comp", "∘", 90, 'r'),
    ("Prod", "×", 35, 'r'),
];

/// Coercions QED's printer writes as `↑x`.
const COERCIONS: &[&str] = &["Nat.cast", "Int.cast", "Fin.val"];

const MAX_PREC: u32 = 1024;
/// A term that starts with a keyword (`∀`, `∃`, `if`) may stand anywhere but as an argument.
const LEAD_PREC: u32 = 1022;
/// The deepest nesting read; deeper text is left as it was.
const MAX_DEPTH: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Tok {
    Ident(String),
    Lit(String),
    Sym(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Term {
    Atom(String),
    App(Box<Term>, Vec<Term>),
    Arrow(Box<Term>, Box<Term>),
    Pi(Vec<Binder>, Box<Term>),
    Lam(Vec<Binder>, Box<Term>),
    Ex(Vec<Binder>, Box<Term>),
    Ascribe(Box<Term>, Box<Term>),
    /// `↑x`, `⇑f`, `↥S`: a coercion Lean's printer shows by its arrow.
    Coe(String, Box<Term>),
    /// `⟨a, b⟩`.
    Anon(Vec<Term>),
    /// `(f x).1`, `(f x).toFun`.
    Proj(Box<Term>, String),
    /// `{R : Type u} → body`.
    DepArrow(Box<Binder>, Box<Term>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Binder {
    /// `(`, `{`, `[`, `⦃`, or ` ` for a bare name.
    pub(crate) open: char,
    pub(crate) names: Vec<String>,
    pub(crate) ty: Option<Term>,
}

/// `text` as QED's printer writes it, or `None` when it does not read as a term this knows.
pub fn qed_form(text: &str) -> Option<String> {
    Some(show(&parse(text)?, 0, true))
}

/// `text`, printed without notation and with full names, as a term, field notation on bound
/// variables resolved; `None` when it does not read as a term this knows.
pub(crate) fn parse(text: &str) -> Option<Term> {
    let toks = tokens(text)?;
    let mut p = Parser {
        toks: &toks,
        at: 0,
        depth: 0,
    };
    let t = p.expr()?;
    if p.at != toks.len() {
        return None;
    }
    Some(fields(t, &mut Vec::new()))
}

/// Bound variables in scope, innermost last, with the namespace of their type.
type Scope = Vec<(String, Option<String>)>;

/// The namespace field notation on a variable of type `ty` resolves in: `List` for `List α`.
fn namespace_of(ty: &Term, scope: &Scope) -> Option<String> {
    let head = match ty {
        Term::App(f, _) => f.as_ref(),
        t => t,
    };
    match head {
        Term::Atom(a)
            if !matches!(a.as_str(), "Type" | "Sort" | "Prop")
                && !a.starts_with('@')
                && !scope.iter().any(|(n, _)| n == a) =>
        {
            Some(a.clone())
        }
        _ => None,
    }
}

/// `t` with field notation on bound variables written as QED's printer writes it: `l.length`, for
/// `l : List α`, as `List.length l`.
fn fields(t: Term, scope: &mut Scope) -> Term {
    match t {
        Term::Atom(a) => {
            if let Some((x, field)) = a.split_once('.')
                && !field.contains('.')
                && !field.starts_with(|c: char| c.is_ascii_digit())
                && let Some((_, Some(ns))) = scope.iter().rev().find(|(n, _)| n == x)
            {
                return Term::App(
                    Box::new(Term::Atom(format!("{ns}.{field}"))),
                    vec![Term::Atom(x.to_string())],
                );
            }
            Term::Atom(a)
        }
        Term::App(f, args) => {
            let args: Vec<Term> = args.into_iter().map(|a| fields(a, scope)).collect();
            match fields(*f, scope) {
                Term::App(g, mut first) => {
                    first.extend(args);
                    Term::App(g, first)
                }
                f => Term::App(Box::new(f), args),
            }
        }
        Term::Arrow(a, b) => Term::Arrow(Box::new(fields(*a, scope)), Box::new(fields(*b, scope))),
        Term::Pi(bs, body) => {
            let (bs, body) = bound(bs, *body, scope);
            Term::Pi(bs, body)
        }
        Term::Lam(bs, body) => {
            let (bs, body) = bound(bs, *body, scope);
            Term::Lam(bs, body)
        }
        Term::Ex(bs, body) => {
            let (bs, body) = bound(bs, *body, scope);
            Term::Ex(bs, body)
        }
        Term::Ascribe(e, ty) => {
            Term::Ascribe(Box::new(fields(*e, scope)), Box::new(fields(*ty, scope)))
        }
        Term::Coe(arrow, a) => Term::Coe(arrow, Box::new(fields(*a, scope))),
        Term::Anon(items) => Term::Anon(items.into_iter().map(|i| fields(i, scope)).collect()),
        Term::Proj(inner, f) => Term::Proj(Box::new(fields(*inner, scope)), f),
        Term::DepArrow(b, body) => {
            let (mut bs, body) = bound(vec![*b], *body, scope);
            match bs.pop() {
                Some(b) => Term::DepArrow(Box::new(b), body),
                None => *body,
            }
        }
    }
}

fn bound(bs: Vec<Binder>, body: Term, scope: &mut Scope) -> (Vec<Binder>, Box<Term>) {
    let depth = scope.len();
    let mut out = Vec::with_capacity(bs.len());
    for b in bs {
        let ty = b.ty.map(|t| fields(t, scope));
        let ns = ty.as_ref().and_then(|t| namespace_of(t, scope));
        for n in &b.names {
            scope.push((n.clone(), ns.clone()));
        }
        out.push(Binder { ty, ..b });
    }
    let body = fields(body, scope);
    scope.truncate(depth);
    (out, Box::new(body))
}

fn ident_start(c: char) -> bool {
    c.is_alphabetic() || c == '_' || ('\u{2100}'..='\u{214f}').contains(&c)
}

fn ident_rest(c: char) -> bool {
    ident_start(c)
        || c.is_alphanumeric()
        || matches!(
            c,
            '\'' | '!' | '?' | '✝' | '₀'..='₉' | 'ᵢ' | 'ⱼ' | 'ₖ' | 'ₗ' | 'ₘ' | 'ₙ'
        )
}

fn tokens(text: &str) -> Option<Vec<Tok>> {
    let cs: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if ident_start(c) || c == '«' {
            let mut s = String::new();
            loop {
                if i < cs.len() && cs[i] == '«' {
                    let end = cs[i..].iter().position(|&c| c == '»')? + i;
                    s.extend(&cs[i..=end]);
                    i = end + 1;
                } else {
                    while i < cs.len() && ident_rest(cs[i]) {
                        s.push(cs[i]);
                        i += 1;
                    }
                }
                // A dot joins the parts of a name, and `x.1` is a projection.
                if i + 1 < cs.len()
                    && cs[i] == '.'
                    && (ident_start(cs[i + 1]) || cs[i + 1] == '«' || cs[i + 1].is_ascii_digit())
                {
                    s.push('.');
                    i += 1;
                    if cs[i].is_ascii_digit() {
                        while i < cs.len() && cs[i].is_ascii_digit() {
                            s.push(cs[i]);
                            i += 1;
                        }
                        break;
                    }
                    continue;
                }
                break;
            }
            // Universe arguments, `List.{u}`, are not printed.
            if i + 1 < cs.len() && cs[i] == '.' && cs[i + 1] == '{' {
                let end = cs[i..].iter().position(|&c| c == '}')? + i;
                i = end + 1;
            }
            out.push(Tok::Ident(s));
            continue;
        }
        if c.is_ascii_digit() {
            let mut s = String::new();
            while i < cs.len() && (cs[i].is_ascii_alphanumeric() || cs[i] == '.') {
                // `2.5` is a literal; `x.1` after a number does not occur.
                if cs[i] == '.' && !cs.get(i + 1).is_some_and(|c| c.is_ascii_digit()) {
                    break;
                }
                s.push(cs[i]);
                i += 1;
            }
            out.push(Tok::Lit(s));
            continue;
        }
        if c == '"' {
            let mut s = String::from('"');
            i += 1;
            while i < cs.len() && cs[i] != '"' {
                if cs[i] == '\\' {
                    s.push(cs[i]);
                    i += 1;
                }
                if i < cs.len() {
                    s.push(cs[i]);
                    i += 1;
                }
            }
            if i >= cs.len() {
                return None;
            }
            s.push('"');
            i += 1;
            out.push(Tok::Lit(s));
            continue;
        }
        let two: String = cs[i..(i + 2).min(cs.len())].iter().collect();
        if two == "=>" || two == ":=" {
            out.push(Tok::Sym(two));
            i += 2;
            continue;
        }
        out.push(Tok::Sym(c.to_string()));
        i += 1;
    }
    Some(out)
}

struct Parser<'a> {
    toks: &'a [Tok],
    at: usize,
    depth: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn sym(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Sym(x)) if x == s)
    }

    fn word(&self, s: &str) -> bool {
        matches!(self.peek(), Some(Tok::Ident(x)) if x == s)
    }

    fn eat(&mut self, s: &str) -> Option<()> {
        if self.sym(s) {
            self.at += 1;
            Some(())
        } else {
            None
        }
    }

    fn expr(&mut self) -> Option<Term> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return None;
        }
        let t = self.expr_inner();
        self.depth -= 1;
        t
    }

    /// At `{`: a structure instance, `{ x := 1 }` or `{}`, rather than a binder.
    fn structure_instance(&self) -> bool {
        matches!(
            (self.toks.get(self.at + 1), self.toks.get(self.at + 2)),
            (Some(Tok::Sym(c)), _) if c == "}"
        ) || matches!(
            (self.toks.get(self.at + 1), self.toks.get(self.at + 2)),
            (Some(Tok::Ident(_)), Some(Tok::Sym(c))) if c == ":="
        )
    }

    fn expr_inner(&mut self) -> Option<Term> {
        // A dependent arrow, `{R : Type u} → [inst : Ring R] → R → Prop`.
        if (self.sym("{") || self.sym("[") || self.sym("⦃")) && !self.structure_instance() {
            let mut bs = self.group()?;
            bs.truncate(1);
            self.eat("→")?;
            let body = self.expr()?;
            return Some(Term::DepArrow(Box::new(bs.pop()?), Box::new(body)));
        }
        if self.sym("∀") || self.sym("∃") {
            let ex = self.sym("∃");
            self.at += 1;
            let bs = self.binders()?;
            self.eat(",")?;
            let body = Box::new(self.expr()?);
            return Some(if ex {
                Term::Ex(bs, body)
            } else {
                Term::Pi(bs, body)
            });
        }
        if self.word("fun") || self.sym("λ") {
            self.at += 1;
            let bs = self.binders()?;
            if self.eat("=>").is_none() {
                self.eat("↦")?;
            }
            let body = Box::new(self.expr()?);
            return Some(Term::Lam(bs, body));
        }
        let lhs = self.app()?;
        if self.eat("→").is_some() {
            let rhs = self.expr()?;
            return Some(Term::Arrow(Box::new(lhs), Box::new(rhs)));
        }
        Some(lhs)
    }

    /// One binder group in brackets.
    fn group(&mut self) -> Option<Vec<Binder>> {
        let open = match self.peek()? {
            Tok::Sym(s) if matches!(s.as_str(), "{" | "[" | "⦃" | "(") => s.chars().next()?,
            _ => return None,
        };
        let close = match open {
            '(' => ")",
            '{' => "}",
            '[' => "]",
            _ => "⦄",
        };
        self.at += 1;
        let idents = self.toks[self.at..]
            .iter()
            .take_while(|t| matches!(t, Tok::Ident(_)))
            .count();
        let named =
            idents > 0 && matches!(self.toks.get(self.at + idents), Some(Tok::Sym(c)) if c == ":");
        if !named {
            let ty = self.expr()?;
            self.eat(close)?;
            return Some(vec![Binder {
                open,
                names: vec![],
                ty: Some(ty),
            }]);
        }
        let mut names = Vec::new();
        while let Some(Tok::Ident(n)) = self.peek() {
            names.push(n.clone());
            self.at += 1;
        }
        self.eat(":")?;
        let ty = Some(self.expr()?);
        self.eat(close)?;
        Some(vec![Binder { open, names, ty }])
    }

    /// Binders up to `,`, `=>` or `↦`: groups in brackets, or bare names with one type,
    /// `x y : T`.
    fn binders(&mut self) -> Option<Vec<Binder>> {
        let mut out = Vec::new();
        loop {
            match self.peek()? {
                Tok::Sym(s) if matches!(s.as_str(), "(" | "{" | "[" | "⦃") => {
                    let open = s.chars().next()?;
                    let close = match open {
                        '(' => ")",
                        '{' => "}",
                        '[' => "]",
                        _ => "⦄",
                    };
                    self.at += 1;
                    // `[Group α]` names no instance: what is in the brackets is its class.
                    let named = matches!(self.toks.get(self.at + 1), Some(Tok::Sym(c)) if c == ":");
                    if open == '[' && !named {
                        let ty = self.expr()?;
                        self.eat(close)?;
                        out.push(Binder {
                            open,
                            names: vec![],
                            ty: Some(ty),
                        });
                        if self.sym(",") || self.sym("=>") || self.sym("↦") {
                            break;
                        }
                        continue;
                    }
                    let mut names = Vec::new();
                    while let Some(Tok::Ident(n)) = self.peek() {
                        names.push(n.clone());
                        self.at += 1;
                    }
                    let ty = if self.eat(":").is_some() {
                        Some(self.expr()?)
                    } else {
                        None
                    };
                    self.eat(close)?;
                    out.push(Binder { open, names, ty });
                }
                Tok::Ident(_) => {
                    let mut names = Vec::new();
                    while let Some(Tok::Ident(n)) = self.peek() {
                        names.push(n.clone());
                        self.at += 1;
                    }
                    let ty = if self.eat(":").is_some() {
                        Some(self.expr()?)
                    } else {
                        None
                    };
                    out.push(Binder {
                        open: ' ',
                        names,
                        ty,
                    });
                }
                _ => break,
            }
            if self.sym(",") || self.sym("=>") || self.sym("↦") {
                break;
            }
        }
        (!out.is_empty()).then_some(out)
    }

    fn starts_arg(&self) -> bool {
        match self.peek() {
            Some(Tok::Ident(w)) => !matches!(w.as_str(), "then" | "else" | "with" | "fun"),
            Some(Tok::Lit(_)) => true,
            Some(Tok::Sym(s)) => {
                matches!(s.as_str(), "(" | "@" | "⟨" | "↑" | "⇑" | "↥" | "⋯")
                    || (s == "{" && self.structure_instance())
            }
            None => false,
        }
    }

    fn app(&mut self) -> Option<Term> {
        let head = self.arg()?;
        let mut args = Vec::new();
        loop {
            if self.starts_arg() {
                args.push(self.arg()?);
            } else if self.word("fun") || self.sym("λ") || self.sym("∀") || self.sym("∃") {
                // A binder as the last argument runs to the end of the group.
                args.push(self.expr()?);
                break;
            } else {
                break;
            }
        }
        Some(if args.is_empty() {
            head
        } else {
            Term::App(Box::new(head), args)
        })
    }

    fn arg(&mut self) -> Option<Term> {
        match self.peek()?.clone() {
            Tok::Ident(w) => {
                if matches!(
                    w.as_str(),
                    "fun" | "let" | "have" | "match" | "if" | "then" | "else" | "with" | "do"
                ) {
                    return None;
                }
                self.at += 1;
                Some(Term::Atom(w))
            }
            Tok::Lit(l) => {
                self.at += 1;
                Some(Term::Atom(l))
            }
            Tok::Sym(s) if s == "@" => {
                self.at += 1;
                match self.peek()?.clone() {
                    Tok::Ident(w) => {
                        self.at += 1;
                        Some(Term::Atom(format!("@{w}")))
                    }
                    _ => None,
                }
            }
            Tok::Sym(s) if matches!(s.as_str(), "↑" | "⇑" | "↥") => {
                self.at += 1;
                let a = self.arg()?;
                Some(Term::Coe(s, Box::new(a)))
            }
            Tok::Sym(s) if s == "⋯" => {
                self.at += 1;
                Some(Term::Atom(s))
            }
            Tok::Sym(s) if s == "{" && self.structure_instance() => {
                // `{ len := 0 }`: kept as Lean printed it.
                let start = self.at;
                let mut depth = 0usize;
                while let Some(t) = self.peek() {
                    if let Tok::Sym(x) = t {
                        match x.as_str() {
                            "{" | "(" | "[" | "⟨" => depth += 1,
                            "}" | ")" | "]" | "⟩" => depth = depth.checked_sub(1)?,
                            _ => {}
                        }
                    }
                    self.at += 1;
                    if depth == 0 {
                        break;
                    }
                }
                let text: Vec<String> = self.toks[start..self.at]
                    .iter()
                    .map(|t| match t {
                        Tok::Ident(x) | Tok::Lit(x) | Tok::Sym(x) => x.clone(),
                    })
                    .collect();
                Some(Term::Atom(text.join(" ").replace(" ,", ",")))
            }
            Tok::Sym(s) if s == "⟨" => {
                self.at += 1;
                let mut items = Vec::new();
                if self.eat("⟩").is_none() {
                    loop {
                        items.push(self.expr()?);
                        if self.eat("⟩").is_some() {
                            break;
                        }
                        self.eat(",")?;
                    }
                }
                Some(Term::Anon(items))
            }
            Tok::Sym(s) if s == "(" => {
                self.at += 1;
                let e = self.expr()?;
                let t = if self.eat(":").is_some() {
                    Term::Ascribe(Box::new(e), Box::new(self.expr()?))
                } else {
                    e
                };
                self.eat(")")?;
                // A projection of a bracketed term, `(f x).1`.
                if self.sym(".")
                    && let Some(Tok::Lit(n) | Tok::Ident(n)) = self.toks.get(self.at + 1)
                {
                    let n = n.clone();
                    self.at += 2;
                    return Some(Term::Proj(Box::new(t), n));
                }
                Some(t)
            }
            _ => None,
        }
    }
}

fn infix(c: &str) -> Option<(&'static str, u32, char)> {
    INFIX
        .iter()
        .find(|(n, ..)| *n == c)
        .map(|&(_, s, p, a)| (s, p, a))
}

fn head_name(t: &Term) -> Option<&str> {
    match t {
        Term::Atom(a) => Some(a.as_str()),
        _ => None,
    }
}

/// Print `t` where its context asks for precedence `prec`; `tail` when nothing follows it in its
/// group, so that a binder needs no brackets.
fn show(t: &Term, prec: u32, tail: bool) -> String {
    let (text, own, leading) = view(t, tail);
    let paren = if leading {
        prec > own || !tail
    } else {
        own < prec
    };
    if paren { format!("({text})") } else { text }
}

/// The text of `t`, its precedence, and whether it starts with a keyword and runs to the end of its
/// group.
fn view(t: &Term, tail: bool) -> (String, u32, bool) {
    match t {
        Term::Atom(a) if a == "List.nil" => ("[]".into(), MAX_PREC, false),
        Term::Atom(a) => (a.clone(), MAX_PREC, false),
        Term::Arrow(a, b) => (
            format!("{} → {}", show(a, 26, false), show(b, 25, tail)),
            25,
            false,
        ),
        Term::Pi(bs, body) => (
            format!("∀ {}, {}", binders(bs), show(body, 0, true)),
            LEAD_PREC,
            true,
        ),
        Term::Ex(bs, body) => (
            format!("∃ {}, {}", binders(bs), show(body, 0, true)),
            LEAD_PREC,
            true,
        ),
        Term::Lam(bs, body) => (
            format!("fun {} => {}", binders(bs), show(body, 0, true)),
            MAX_PREC,
            true,
        ),
        Term::Proj(inner, f) => (format!("({}).{f}", show(inner, 0, true)), MAX_PREC, false),
        Term::DepArrow(b, body) => (
            format!(
                "{} → {}",
                binders(std::slice::from_ref(b.as_ref())),
                show(body, 25, tail)
            ),
            25,
            false,
        ),
        Term::Coe(arrow, a) => (
            format!("{arrow}{}", show(a, MAX_PREC, tail)),
            MAX_PREC,
            false,
        ),
        Term::Anon(items) => (
            format!(
                "⟨{}⟩",
                items
                    .iter()
                    .map(|i| show(i, 0, true))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            MAX_PREC,
            false,
        ),
        Term::Ascribe(e, ty) => (
            format!("({} : {})", show(e, 0, true), show(ty, 0, true)),
            MAX_PREC,
            false,
        ),
        Term::App(f, args) => app(f, args, tail),
    }
}

fn app(f: &Term, args: &[Term], tail: bool) -> (String, u32, bool) {
    let name = head_name(f).unwrap_or_default();
    if let Some((op, p, assoc)) = infix(name)
        && args.len() >= 2
    {
        let (l, r) = match assoc {
            'l' => (p, p + 1),
            'r' => (p + 1, p),
            _ => (p + 1, p + 1),
        };
        if args.len() == 2 {
            return (
                format!(
                    "{} {op} {}",
                    show(&args[0], l, false),
                    show(&args[1], r, tail)
                ),
                p,
                false,
            );
        }
        let mut out = format!(
            "({} {op} {})",
            show(&args[0], l, false),
            show(&args[1], r, true)
        );
        push_args(&mut out, &args[2..], tail);
        return (out, MAX_PREC - 1, false);
    }
    match (name, args) {
        ("Membership.mem", [coll, elem]) => {
            return (
                format!("{} ∈ {}", show(elem, 51, false), show(coll, 51, tail)),
                50,
                false,
            );
        }
        ("Not", [a]) => return (format!("¬{}", show(a, 40, tail)), MAX_PREC, false),
        ("Neg.neg", [a]) => return (format!("-{}", show(a, 75, tail)), 75, false),
        ("Exists", [Term::Lam(bs, body)]) => {
            return (
                format!("∃ {}, {}", binders(bs), show(body, 0, true)),
                LEAD_PREC,
                true,
            );
        }
        ("ite", [c, a, b]) => {
            return (
                format!(
                    "if {} then {} else {}",
                    show(c, 0, true),
                    show(a, 0, true),
                    show(b, 0, true)
                ),
                LEAD_PREC,
                true,
            );
        }
        ("Prod.mk", [a, b]) => {
            return (
                format!("({}, {})", show(a, 0, true), show(b, 0, true)),
                MAX_PREC,
                false,
            );
        }
        ("List.cons", [a, b]) => {
            return (
                format!("{} :: {}", show(a, 68, false), show(b, 67, tail)),
                67,
                false,
            );
        }
        (c, [a]) if COERCIONS.contains(&c) => {
            return (format!("↑{}", show(a, MAX_PREC, tail)), MAX_PREC, false);
        }
        ("OfNat.ofNat", [Term::Atom(n)]) if n.chars().all(|c| c.is_ascii_digit()) => {
            return (n.clone(), MAX_PREC, false);
        }
        _ => {}
    }
    // An application whose last argument is a binder ends in it, as Lean prints it: the
    // application takes the brackets, `(Finset.sum s fun i => f i) = 0`.
    let ends_in_binder = args
        .last()
        .is_some_and(|a| matches!(a, Term::Lam(..) | Term::Pi(..) | Term::Ex(..)));
    let mut out = show(f, MAX_PREC, false);
    push_args(&mut out, args, ends_in_binder || tail);
    (out, MAX_PREC - 1, ends_in_binder)
}

fn push_args(out: &mut String, args: &[Term], tail: bool) {
    let last = args.len().saturating_sub(1);
    for (k, a) in args.iter().enumerate() {
        out.push(' ');
        out.push_str(&show(a, MAX_PREC, tail && k == last));
    }
}

fn binders(bs: &[Binder]) -> String {
    bs.iter()
        .map(|b| {
            let names = b.names.join(" ");
            let close = match b.open {
                '(' => ")",
                '{' => "}",
                '[' => "]",
                '⦃' => "⦄",
                _ => "",
            };
            match (&b.ty, b.open) {
                (Some(ty), ' ') => format!("({names} : {})", show(ty, 0, true)),
                (Some(ty), '[') if names.is_empty() => format!("[{}]", show(ty, 0, true)),
                (Some(ty), o) => format!("{o}{names} : {}{close}", show(ty, 0, true)),
                (None, ' ') => names,
                (None, o) => format!("{o}{names}{close}"),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::qed_form;

    fn same(raw: &str, printed: &str) {
        assert_eq!(qed_form(raw).as_deref(), Some(printed), "{raw}");
    }

    #[test]
    fn core_notation_is_applied() {
        same(
            "∀ {p : Nat}, Nat.Prime p → LE.le 2 p",
            "∀ {p : Nat}, Nat.Prime p → 2 ≤ p",
        );
        same(
            "∀ (n : Nat), Exists fun p => And (LE.le n p) (Nat.Prime p)",
            "∀ (n : Nat), ∃ p, n ≤ p ∧ Nat.Prime p",
        );
        same("Irrational (Real.sqrt 2)", "Irrational (Real.sqrt 2)");
        same(
            "∀ {a b : Nat}, Eq (HAdd.hAdd a b) (HAdd.hAdd b a)",
            "∀ {a b : Nat}, a + b = b + a",
        );
        same("Not (Membership.mem s a)", "¬a ∈ s");
        same(
            "Eq (HMul.hMul (HAdd.hAdd a b) c) (HPow.hPow a (HPow.hPow b 2))",
            "(a + b) * c = a ^ b ^ 2",
        );
        same(
            "Iff (Dvd.dvd a b) (Exists fun c => Eq b (HMul.hMul a c))",
            "a ∣ b ↔ ∃ c, b = a * c",
        );
    }

    #[test]
    fn binders_and_arguments_keep_their_brackets() {
        same(
            "∀ {α : Type u_1} [inst : Group α] (a : α), Eq (HMul.hMul a (Inv.inv a)) 1",
            "∀ {α : Type u_1} [inst : Group α] (a : α), a * Inv.inv a = 1",
        );
        same(
            "Eq (Finset.sum s fun i => f i) 0",
            "(Finset.sum s fun i => f i) = 0",
        );
        same(
            "Eq (HDiv.hDiv (HMul.hMul n (HSub.hSub n 1)) 2) (Finset.sum (Finset.range n) fun i => i)",
            "n * (n - 1) / 2 = Finset.sum (Finset.range n) fun i => i",
        );
        same(
            "List.Pairwise (fun x y => Ne x y) l",
            "List.Pairwise (fun x y => x ≠ y) l",
        );
        same("Type (max u v) → Prop", "Type (max u v) → Prop");
        same(
            "(∀ (x : α), p x) → Exists fun x => p x",
            "(∀ (x : α), p x) → ∃ x, p x",
        );
        same("Eq (Nat.cast n) (Int.natAbs z)", "↑n = Int.natAbs z");
        same("Eq (f x).1 List.nil", "(f x).1 = []");
        same(
            "∀ {α : Type u_1} (l : List α), LE.le l.length (HAdd.hAdd l.length 1)",
            "∀ {α : Type u_1} (l : List α), List.length l ≤ List.length l + 1",
        );
        same(
            "∀ {n : Nat} [inst : n.AtLeastTwo] (f : α → β), Eq (f.comp g) (⇑e x)",
            "∀ {n : Nat} [inst : Nat.AtLeastTwo n] (f : α → β), f.comp g = ⇑e x",
        );
        same(
            "∀ {G : Type u_1} [inst : AddGroup G] [T0Space (AddCircle p)] (a : G) (ha : Membership.mem H a), Eq (addOrderOf ⟨a, ha⟩) (@addOrderOf G a)",
            "∀ {G : Type u_1} [inst : AddGroup G] [T0Space (AddCircle p)] (a : G) (ha : a ∈ H), addOrderOf ⟨a, ha⟩ = @addOrderOf G a",
        );
        same("Eq (↑(f x)) (Real.sqrt ↑n)", "↑(f x) = Real.sqrt ↑n");
        same(
            "∀ {Q : {R S : Type u} → [inst : CommRing R] → RingHom R S → Prop}, Eq (f ⋯) { toFin := n }",
            "∀ {Q : {R S : Type u} → [inst : CommRing R] → RingHom R S → Prop}, f ⋯ = { toFin := n }",
        );
    }

    #[test]
    fn what_it_does_not_know_is_left_alone() {
        assert_eq!(qed_form("match x with | 0 => True"), None);
        assert_eq!(qed_form("Eq (let x := 1; x) y"), None);
        assert_eq!(qed_form("(a"), None);
    }
}
