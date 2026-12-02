//! Lean statements as text, written by QED from the export the kernels checked.
//!
//! The text on a theorem page is the claim, so it is printed here, on the trusted side, from the
//! same expressions QED hashes: nothing a submission compiled or registered runs to produce it.
//! It follows Lean's pretty printer with its default options for core notation (`=`, `≠`, `<`,
//! `≤`, `+`, `-`, `*`, `/`, `%`, `^`, `∣`, `∈`, `::`, `[]`, `¬`, `∧`, `∨`, `↔`, `→`, `∀`, `∃`,
//! `fun`, numerals), hides implicit and instance arguments, and writes everything else as an
//! application of the constant's full name. Notation a library or project defines is not applied:
//! its constants appear by name, so the text never shows what the export does not contain.
//!
//! The export shares expressions up to alpha-equivalence, so the binder names and kinds it holds
//! for a type can be another declaration's. The exporter therefore also writes each declaration's
//! own binders in pre-order ([`Binder`]); they are used when they fit the type exactly. Renaming a
//! bound variable or changing a binder's kind does not change the proposition, so wrong binder
//! data can make the text read differently, never state something else.
//!
//! The hashes are untouched: they come from `export.rs`, never from this text.

use std::collections::HashMap;

use crate::export::{Export, Expr, Level};

/// Text longer than this ends with `…`. Exports share subterms, so a type printed as a tree can be
/// far larger than the export.
const MAX_CHARS: usize = 16 * 1024;
/// Deeper expressions are printed as `…`.
const MAX_DEPTH: usize = 400;

const MAX_PREC: u32 = 1024;
const APP_PREC: u32 = 1023;

/// A binder of a declaration's type as the exporter read it from the environment: its name and its
/// kind (0 default, 1 implicit, 2 strict implicit, 3 instance), in pre-order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binder {
    pub name: String,
    pub kind: u8,
}

/// The type of constant `i` of the export, as Lean would print it, with the declaration's own
/// binders when they fit.
pub fn type_text(x: &Export, i: usize, own: Option<&[Binder]>) -> String {
    let root = x.type_root(i);
    let mut p = Printer {
        x,
        used: 0,
        depth: 0,
        counts: HashMap::new(),
        own: None,
    };
    if let Some(b) = own
        && p.count(root) == b.len()
    {
        p.own = Some(b);
    }
    let mut scope = Vec::new();
    let s = p.at((root, 0), &mut scope, 0, true);
    if p.used > MAX_CHARS {
        let mut cut: String = s.chars().take(MAX_CHARS).collect();
        cut.push('…');
        return cut;
    }
    s
}

/// The binder kind of an exporter's `binderInfo` string.
pub fn binder_kind(s: &str) -> Option<u8> {
    Some(match s {
        "default" => 0,
        "implicit" => 1,
        "strictImplicit" => 2,
        "instImplicit" => 3,
        _ => return None,
    })
}

/// An expression and its position in the pre-order of binders of the type being printed.
type Sub = (u32, usize);

struct Printer<'a> {
    x: &'a Export,
    used: usize,
    depth: usize,
    counts: HashMap<u32, usize>,
    own: Option<&'a [Binder]>,
}

/// A bound variable: its display name and its binder's type.
#[derive(Clone)]
struct Var {
    name: String,
    ty: Option<u32>,
}

type Scope = Vec<Var>;

fn taken(scope: &Scope, n: &str) -> bool {
    scope.iter().any(|v| v.name == n)
}

/// How an expression is written, before its parts are printed.
enum View {
    Atom,
    App(Sub, Vec<Sub>),
    Infix {
        op: &'static str,
        prec: u32,
        lhs: (Sub, u32),
        rhs: (Sub, u32),
    },
    Prefix {
        op: &'static str,
        prec: u32,
        arg: (Sub, u32),
    },
    Binder,
    Exists(Sub),
}

impl View {
    fn prec(&self) -> u32 {
        match self {
            View::Atom => MAX_PREC,
            View::App(..) => APP_PREC,
            View::Infix { prec, .. } | View::Prefix { prec, .. } => *prec,
            View::Binder | View::Exists(_) => 0,
        }
    }
}

/// Binary notation: constant, arity, the two explicit arguments, symbol, precedence, associativity
/// (`l`, `r` or `n`), as Lean's `Init` declares it.
const INFIX: &[(&str, usize, usize, usize, &str, u32, char)] = &[
    ("Eq", 3, 1, 2, "=", 50, 'n'),
    ("Ne", 3, 1, 2, "≠", 50, 'n'),
    ("LT.lt", 4, 2, 3, "<", 50, 'n'),
    ("LE.le", 4, 2, 3, "≤", 50, 'n'),
    ("GT.gt", 4, 2, 3, ">", 50, 'n'),
    ("GE.ge", 4, 2, 3, "≥", 50, 'n'),
    ("Dvd.dvd", 4, 2, 3, "∣", 50, 'n'),
    ("BEq.beq", 4, 2, 3, "==", 50, 'n'),
    ("HasSubset.Subset", 4, 2, 3, "⊆", 50, 'n'),
    ("HasSSubset.SSubset", 4, 2, 3, "⊂", 50, 'n'),
    ("Iff", 2, 0, 1, "↔", 20, 'n'),
    ("And", 2, 0, 1, "∧", 35, 'r'),
    ("Or", 2, 0, 1, "∨", 30, 'r'),
    ("HAdd.hAdd", 6, 4, 5, "+", 65, 'l'),
    ("HSub.hSub", 6, 4, 5, "-", 65, 'l'),
    ("HMul.hMul", 6, 4, 5, "*", 70, 'l'),
    ("HDiv.hDiv", 6, 4, 5, "/", 70, 'l'),
    ("HMod.hMod", 6, 4, 5, "%", 70, 'l'),
    ("HPow.hPow", 6, 4, 5, "^", 80, 'r'),
    ("HAppend.hAppend", 6, 4, 5, "++", 65, 'l'),
    ("HSMul.hSMul", 6, 4, 5, "•", 73, 'r'),
    ("Union.union", 4, 2, 3, "∪", 65, 'l'),
    ("Inter.inter", 4, 2, 3, "∩", 70, 'l'),
    ("Function.comp", 5, 3, 4, "∘", 90, 'r'),
    ("Prod", 2, 0, 1, "×", 35, 'r'),
];

impl Printer<'_> {
    /// Binders in the tree below `e`, the exporter's pre-order count.
    fn count(&mut self, e: u32) -> usize {
        if let Some(&n) = self.counts.get(&e) {
            return n;
        }
        let n = match *self.x.expr(e) {
            Expr::Binder { ty, body, .. } => 1usize
                .saturating_add(self.count(ty))
                .saturating_add(self.count(body)),
            Expr::Let(ty, val, body) => 1usize
                .saturating_add(self.count(ty))
                .saturating_add(self.count(val))
                .saturating_add(self.count(body)),
            Expr::App(f, a) => self.count(f).saturating_add(self.count(a)),
            Expr::MData(i) | Expr::Proj(_, _, i) => self.count(i),
            Expr::BVar(_) | Expr::Sort(_) | Expr::Const(_) | Expr::NatLit(_) | Expr::StrLit(_) => 0,
        };
        self.counts.insert(e, n);
        n
    }

    /// The binder at position `pos`, when the declaration's own binders are known.
    fn own_binder(&self, pos: usize) -> Option<&Binder> {
        self.own.and_then(|b| b.get(pos))
    }

    fn const_name(&self, n: u32) -> String {
        display_name(self.x.name_str(n))
    }

    fn strip(&self, mut s: Sub) -> Sub {
        while let Expr::MData(i) = self.x.expr(s.0) {
            s.0 = *i;
        }
        s
    }

    /// The head of an application and its arguments, with their positions.
    fn spine(&mut self, s: Sub) -> (Sub, Vec<Sub>) {
        let mut apps = Vec::new();
        let mut e = self.strip(s);
        while let Expr::App(f, a) = *self.x.expr(e.0) {
            apps.push(a);
            e = self.strip((f, e.1));
        }
        let head = e;
        let mut pos = head.1 + self.count(head.0);
        let mut args = Vec::with_capacity(apps.len());
        for a in apps.into_iter().rev() {
            args.push((a, pos));
            pos += self.count(a);
        }
        (head, args)
    }

    fn head_const(&self, s: Sub) -> Option<&str> {
        match self.x.expr(s.0) {
            Expr::Const(n) => Some(self.x.name_str(*n)),
            _ => None,
        }
    }

    fn is_lambda(&self, s: Sub) -> bool {
        matches!(self.x.expr(self.strip(s).0), Expr::Binder { lam: true, .. })
    }

    fn view(&mut self, s: Sub) -> View {
        match self.x.expr(s.0) {
            Expr::Binder { .. } | Expr::Let(..) => return View::Binder,
            Expr::App(..) => {}
            _ => return View::Atom,
        }
        let (f, args) = self.spine(s);
        let Some(c) = self.head_const(f) else {
            return View::App(f, args);
        };
        for &(name, arity, l, r, op, prec, assoc) in INFIX {
            if c == name && args.len() == arity {
                let (lp, rp) = match assoc {
                    'l' => (prec, prec + 1),
                    'r' => (prec + 1, prec),
                    _ => (prec + 1, prec + 1),
                };
                return View::Infix {
                    op,
                    prec,
                    lhs: (args[l], lp),
                    rhs: (args[r], rp),
                };
            }
        }
        match (c, args.len()) {
            ("Membership.mem", 5) => View::Infix {
                op: "∈",
                prec: 50,
                lhs: (args[4], 51),
                rhs: (args[3], 51),
            },
            ("List.cons", 3) => View::Infix {
                op: "::",
                prec: 67,
                lhs: (args[1], 68),
                rhs: (args[2], 67),
            },
            ("List.nil", 1) => View::Atom,
            ("Not", 1) => View::Prefix {
                op: "¬",
                prec: MAX_PREC,
                arg: (args[0], 40),
            },
            ("Neg.neg", 3) => View::Prefix {
                op: "-",
                prec: 75,
                arg: (args[2], 75),
            },
            ("Exists", 2) if self.is_lambda(args[1]) => View::Exists(args[1]),
            ("OfNat.ofNat", 3) => match self.x.expr(args[1].0) {
                Expr::NatLit(_) => View::Atom,
                _ => View::App(f, args),
            },
            _ => View::App(f, args),
        }
    }

    /// Print `s` where the context needs precedence `prec`. `tail`: nothing follows it in its
    /// enclosing group, so a binder (`∀`, `∃`, `fun`) needs no parentheses there.
    fn at(&mut self, s: Sub, scope: &mut Scope, prec: u32, tail: bool) -> String {
        if self.used > MAX_CHARS || self.depth > MAX_DEPTH {
            return "…".into();
        }
        let s = self.strip(s);
        // Every node costs at least one, so a shared subterm printed many times stops the printer.
        self.used += 1;
        self.depth += 1;
        let v = self.view(s);
        let binder = matches!(v, View::Binder | View::Exists(_));
        let paren = v.prec() < prec && !(binder && tail);
        let text = self.show(s, v, scope, paren || tail);
        self.depth -= 1;
        if paren { format!("({text})") } else { text }
    }

    fn show(&mut self, s: Sub, v: View, scope: &mut Scope, tail: bool) -> String {
        match v {
            View::Atom => {
                let a = self.atom(s, scope);
                self.used += a.len();
                a
            }
            View::Infix { op, lhs, rhs, .. } => {
                let a = self.at(lhs.0, scope, lhs.1, false);
                let b = self.at(rhs.0, scope, rhs.1, tail);
                format!("{a} {op} {b}")
            }
            View::Prefix { op, arg, .. } => {
                let a = self.at(arg.0, scope, arg.1, tail);
                format!("{op}{a}")
            }
            View::App(f, args) => self.app(f, &args, scope, tail),
            View::Exists(lam) => self.exists(lam, scope),
            View::Binder => self.binder(s, scope),
        }
    }

    fn atom(&mut self, s: Sub, scope: &mut Scope) -> String {
        match *self.x.expr(s.0) {
            Expr::BVar(k) => {
                let k = k as usize;
                if k < scope.len() {
                    scope[scope.len() - 1 - k].name.clone()
                } else {
                    format!("#{k}")
                }
            }
            Expr::Const(n) => self.const_name(n),
            Expr::Sort(l) => sort(self.x, l),
            Expr::NatLit(k) => self.x.literal(k).to_string(),
            Expr::StrLit(k) => format!("{:?}", self.x.literal(k)),
            Expr::Proj(_, idx, inner) => {
                let t = self.at((inner, s.1), scope, MAX_PREC, false);
                format!("{t}.{}", idx + 1)
            }
            Expr::App(..) => {
                // `List.nil α`, written `[]`, and `OfNat.ofNat α n _`, written as the numeral `n`.
                let (f, args) = self.spine(s);
                if self.head_const(f) == Some("List.nil") {
                    return "[]".into();
                }
                match args.get(1).map(|a| *self.x.expr(a.0)) {
                    Some(Expr::NatLit(k)) => self.x.literal(k).to_string(),
                    _ => "…".into(),
                }
            }
            Expr::MData(_) | Expr::Binder { .. } | Expr::Let(..) => "…".into(),
        }
    }

    /// Explicit arguments only: an argument is hidden when the head constant's type binds it as
    /// implicit, strict implicit or an instance.
    fn app(&mut self, f: Sub, args: &[Sub], scope: &mut Scope, tail: bool) -> String {
        let infos = match self.x.expr(f.0) {
            Expr::Const(n) => self.binder_infos(*n, args.len()),
            _ => vec![0; args.len()],
        };
        let mut out = self.at(f, scope, MAX_PREC, false);
        let shown: Vec<Sub> = args
            .iter()
            .zip(infos)
            .filter(|(_, bi)| *bi == 0)
            .map(|(a, _)| *a)
            .collect();
        let last = shown.len().saturating_sub(1);
        for (k, a) in shown.into_iter().enumerate() {
            let s = self.at(a, scope, MAX_PREC, tail && k == last);
            out.push(' ');
            out.push_str(&s);
        }
        out
    }

    /// The binder kinds of the first `n` arguments of constant `name`, from its type in the export.
    /// Arguments past the type's leading binders are shown.
    fn binder_infos(&self, name: u32, n: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(n);
        let mut t = self.x.const_type_by_name(self.x.name_str(name));
        while out.len() < n {
            match t.map(|t| *self.x.expr(t)) {
                Some(Expr::Binder {
                    lam: false,
                    bi,
                    body,
                    ..
                }) => {
                    out.push(bi);
                    t = Some(body);
                }
                Some(Expr::MData(i)) => t = Some(i),
                _ => out.push(0),
            }
        }
        out
    }

    /// The name and kind of the binder at `pos` whose export node names `n` with kind `bi`: the
    /// declaration's own when known, else the export's. The third value says whether the name is
    /// one Lean made up (it has macro scopes).
    fn binder_at(&self, pos: usize, n: u32, bi: u8) -> (String, u8, bool) {
        let (raw, kind) = match self.own_binder(pos) {
            Some(b) => (b.name.as_str(), b.kind),
            None => (self.x.name_str(n), bi),
        };
        let hygienic = raw.contains("._@.") || raw.is_empty();
        (shown_binder_name(raw), kind, hygienic)
    }

    /// A display name not used by an enclosing binder: `x`, else `x_1`, `x_2`, … as Lean does.
    fn fresh(&self, base: String, scope: &Scope) -> String {
        if !taken(scope, &base) {
            return base;
        }
        (1..)
            .map(|k| format!("{base}_{k}"))
            .find(|c| !taken(scope, c))
            .unwrap_or(base)
    }

    /// `∃ x, ∃ y, p` is written `∃ x y, p`.
    fn exists(&mut self, lam: Sub, scope: &mut Scope) -> String {
        let pushed = scope.len();
        let mut names = Vec::new();
        let mut cur = self.strip(lam);
        while let Expr::Binder {
            lam: true,
            name,
            bi,
            ty,
            body,
        } = *self.x.expr(cur.0)
        {
            let (base, _, _) = self.binder_at(cur.1, name, bi);
            let v = self.fresh(base, scope);
            names.push(v.clone());
            scope.push(Var {
                name: v,
                ty: Some(ty),
            });
            let next = cur.1 + 1 + self.count(ty);
            cur = self.strip((body, next));
            let (g, args) = self.spine(cur);
            if self.head_const(g) == Some("Exists") && args.len() == 2 && self.is_lambda(args[1]) {
                cur = self.strip(args[1]);
            } else {
                break;
            }
        }
        let b = self.at(cur, scope, 0, true);
        scope.truncate(pushed);
        format!("∃ {}, {b}", names.join(" "))
    }

    fn binder(&mut self, s: Sub, scope: &mut Scope) -> String {
        let pushed = scope.len();
        let out = match *self.x.expr(s.0) {
            Expr::Let(ty, val, body) => {
                let tpos = s.1 + 1;
                let vpos = tpos + self.count(ty);
                let bpos = vpos + self.count(val);
                let t = self.at((ty, tpos), scope, 0, true);
                let v = self.at((val, vpos), scope, 0, true);
                let raw = match (self.own_binder(s.1), self.x.let_name(s.0)) {
                    (Some(b), _) => b.name.clone(),
                    (None, Some(n)) => self.x.name_str(n).to_string(),
                    (None, None) => String::new(),
                };
                let n = self.fresh(shown_binder_name(&raw), scope);
                scope.push(Var {
                    name: n.clone(),
                    ty: Some(ty),
                });
                let b = self.at((body, bpos), scope, 0, true);
                format!("let {n} : {t} := {v}; {b}")
            }
            Expr::Binder { lam: true, .. } => {
                let mut names = Vec::new();
                let mut cur = s;
                while let Expr::Binder {
                    lam: true,
                    name,
                    bi,
                    ty,
                    body,
                } = *self.x.expr(cur.0)
                {
                    let (base, _, _) = self.binder_at(cur.1, name, bi);
                    let n = self.fresh(base, scope);
                    names.push(n.clone());
                    scope.push(Var {
                        name: n,
                        ty: Some(ty),
                    });
                    let next = cur.1 + 1 + self.count(ty);
                    cur = self.strip((body, next));
                }
                let b = self.at(cur, scope, 0, true);
                format!("fun {} => {b}", names.join(" "))
            }
            Expr::Binder {
                lam: false,
                name,
                bi,
                ty,
                body,
            } => {
                let (_, kind, hygienic) = self.binder_at(s.1, name, bi);
                if self.arrow(kind, hygienic, ty, body, scope) {
                    let a = self.at((ty, s.1 + 1), scope, 26, false);
                    scope.push(Var {
                        name: String::new(),
                        ty: Some(ty),
                    });
                    let bpos = s.1 + 1 + self.count(ty);
                    let b = self.at((body, bpos), scope, 25, true);
                    format!("{a} → {b}")
                } else {
                    self.forall(s, scope)
                }
            }
            _ => "…".into(),
        };
        scope.truncate(pushed);
        out
    }

    /// `∀ (a b : T) {c : U} [V], body`: consecutive binders that are not arrows in one `∀`,
    /// neighbours of the same kind and type in one group.
    fn forall(&mut self, start: Sub, scope: &mut Scope) -> String {
        let mut groups: Vec<(u8, String, Vec<String>)> = Vec::new();
        let mut cur = start;
        while let Expr::Binder {
            lam: false,
            name,
            bi,
            ty,
            body,
        } = *self.x.expr(cur.0)
        {
            let (base, kind, _) = self.binder_at(cur.1, name, bi);
            let t = self.at((ty, cur.1 + 1), scope, 0, true);
            let n = self.fresh(base, scope);
            match groups.last_mut() {
                Some((b, gt, ns)) if *b == kind && *gt == t && kind != 3 => ns.push(n.clone()),
                _ => groups.push((kind, t, vec![n.clone()])),
            }
            scope.push(Var {
                name: n,
                ty: Some(ty),
            });
            let next = cur.1 + 1 + self.count(ty);
            cur = self.strip((body, next));
            let Expr::Binder {
                lam: false,
                name: n2,
                bi: b2,
                ty: t2,
                body: body2,
            } = *self.x.expr(cur.0)
            else {
                break;
            };
            let (_, k2, h2) = self.binder_at(cur.1, n2, b2);
            if self.arrow(k2, h2, t2, body2, scope) {
                break;
            }
        }
        let body = self.at(cur, scope, 0, true);
        let mut out = String::from("∀");
        for (b, t, ns) in groups {
            let ns = ns.join(" ");
            out.push(' ');
            out.push_str(&match b {
                1 => format!("{{{ns} : {t}}}"),
                2 => format!("⦃{ns} : {t}⦄"),
                3 => format!("[{ns} : {t}]"),
                _ => format!("({ns} : {t})"),
            });
        }
        format!("{out}, {body}")
    }

    /// Lean writes an explicit binder its body does not use as `A → B` when its name is not one a
    /// person wrote, or when `A` is a proposition; otherwise as `∀`.
    fn arrow(&self, kind: u8, hygienic: bool, ty: u32, body: u32, scope: &Scope) -> bool {
        kind == 0 && !self.uses_bvar(body, 0) && (hygienic || self.is_prop(ty, scope))
    }

    /// Whether `e` is a proposition, as far as its shape tells: an application of a constant or a
    /// variable whose type ends in `Prop`, or a `∀` over one. Anything else counts as data.
    fn is_prop(&self, e: u32, scope: &Scope) -> bool {
        let mut e = e;
        let mut depth = 0usize;
        loop {
            match self.x.expr(e) {
                Expr::MData(i) => e = *i,
                Expr::Binder {
                    lam: false, body, ..
                } => {
                    e = *body;
                    depth += 1;
                }
                _ => break,
            }
            if depth > MAX_DEPTH {
                return false;
            }
        }
        let mut head = e;
        let mut nargs = 0;
        loop {
            match self.x.expr(head) {
                Expr::App(f, _) => {
                    head = *f;
                    nargs += 1;
                }
                Expr::MData(i) => head = *i,
                _ => break,
            }
        }
        let ty = match self.x.expr(head) {
            Expr::Const(n) => self.x.const_type_by_name(self.x.name_str(*n)),
            Expr::BVar(k) => {
                let k = *k as usize;
                match k.checked_sub(depth) {
                    Some(k) if k < scope.len() => scope[scope.len() - 1 - k].ty,
                    _ => None,
                }
            }
            _ => None,
        };
        let Some(mut t) = ty else {
            return false;
        };
        for _ in 0..nargs {
            loop {
                match self.x.expr(t) {
                    Expr::MData(i) => t = *i,
                    Expr::Binder {
                        lam: false, body, ..
                    } => {
                        t = *body;
                        break;
                    }
                    _ => return false,
                }
            }
        }
        loop {
            match self.x.expr(t) {
                Expr::Sort(l) => return matches!(self.x.level(*l), Level::Zero),
                Expr::MData(i) => t = *i,
                _ => return false,
            }
        }
    }

    /// Whether `e` mentions the variable bound `k` binders above it.
    fn uses_bvar(&self, e: u32, k: u32) -> bool {
        let mut stack = vec![(e, k)];
        let mut seen = std::collections::HashSet::new();
        while let Some((e, k)) = stack.pop() {
            if !seen.insert((e, k)) || seen.len() > 1_000_000 {
                continue;
            }
            match self.x.expr(e) {
                Expr::BVar(i) => {
                    if *i == k {
                        return true;
                    }
                }
                Expr::App(f, a) => {
                    stack.push((*f, k));
                    stack.push((*a, k));
                }
                Expr::Binder { ty, body, .. } => {
                    stack.push((*ty, k));
                    stack.push((*body, k + 1));
                }
                Expr::Let(ty, val, body) => {
                    stack.push((*ty, k));
                    stack.push((*val, k));
                    stack.push((*body, k + 1));
                }
                Expr::Proj(_, _, s) => stack.push((*s, k)),
                Expr::MData(i) => stack.push((*i, k)),
                Expr::Const(_) | Expr::Sort(_) | Expr::NatLit(_) | Expr::StrLit(_) => {}
            }
        }
        false
    }
}

/// A bound variable's name as shown: without macro scopes, and `x` when it is not one plain
/// identifier (spaces, brackets or dots could change how the text reads).
fn shown_binder_name(raw: &str) -> String {
    let base = raw.split("._@.").next().unwrap_or_default();
    let mut chars = base.chars();
    let ok = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && base.len() <= 64
        && chars.all(|c| {
            c.is_alphanumeric()
                || matches!(c, '_' | '\'' | '!' | '?')
                || ('\u{2080}'..='\u{2089}').contains(&c)
        });
    if ok { base.to_string() } else { "x".into() }
}

/// A constant's name as Lean prints it: a private name without its `_private.<module>.<n>.`
/// prefix.
fn display_name(full: &str) -> String {
    if let Some(rest) = full.strip_prefix("_private.") {
        let parts: Vec<&str> = rest.split('.').collect();
        if let Some(i) = parts
            .iter()
            .position(|p| p.chars().all(|c| c.is_ascii_digit()))
        {
            return parts[i + 1..].join(".");
        }
    }
    full.to_string()
}

fn sort(x: &Export, l: u32) -> String {
    // `Sort 0` is `Prop`, `Sort (u+1)` is `Type u`.
    match x.level(l) {
        Level::Zero => "Prop".into(),
        Level::Succ(a) => match x.level(*a) {
            Level::Zero => "Type".into(),
            _ => format!("Type {}", level_arg(x, *a)),
        },
        _ => format!("Sort {}", level_arg(x, l)),
    }
}

fn level_arg(x: &Export, l: u32) -> String {
    let s = level(x, l);
    if s.contains(' ') { format!("({s})") } else { s }
}

fn level(x: &Export, l: u32) -> String {
    let mut k = 0;
    let mut cur = l;
    while let Level::Succ(a) = x.level(cur) {
        k += 1;
        cur = *a;
    }
    let base = match x.level(cur) {
        Level::Zero => return k.to_string(),
        Level::Param(n) => x.name_str(*n).to_string(),
        Level::Max(a, b) => format!("max {} {}", level_arg(x, *a), level_arg(x, *b)),
        Level::IMax(a, b) => format!("imax {} {}", level_arg(x, *a), level_arg(x, *b)),
        Level::Succ(_) => "?".into(),
    };
    if k == 0 {
        base
    } else {
        format!("{base} + {k}")
    }
}
