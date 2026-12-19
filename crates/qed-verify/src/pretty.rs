//! Lean statements as text, written by QED from the export the kernels checked.
//!
//! The text on a theorem page is the claim, so it is printed here, on the trusted side, from the
//! same expressions QED hashes: nothing a submission compiled or registered runs to produce it.
//! It follows Lean's pretty printer with its default options for core notation (`=`, `≠`, `<`,
//! `≤`, `+`, `-`, `*`, `/`, `%`, `^`, `∣`, `∈`, `∘`, `::`, `[a, b]`, `(a, b)`, `¬`, `∧`, `∨`, `↔`,
//! `→`, `∀`, `∃`, `fun`, `if … then … else`, numerals), hides implicit and instance arguments, and
//! writes everything else as an application of the constant's full name. Notation a library or
//! project defines is not applied: its constants appear by name, so the text never shows what the
//! export does not contain. To preserve the term when Lean reads it back (`tests/statements.rs`
//! checks every fixture), binders retain their types, a coercion shows its target, `(↑n : Int)`,
//! field notation (`l.length`) is not used, and `@fun` keeps Lean from inserting implicit binders
//! that the export already contains.
//!
//! A hidden instance argument can change what notation means: with a project's
//! `instance : OfNat Nat 2 := ⟨1⟩`, Lean prints `1 = 2` for a true statement. So an application
//! whose hidden instance mentions a constant the run declared is printed with `@` and every
//! argument, `1 = @OfNat.ofNat Nat 2 N.two`; see [`Printer::run_meaning`].
//!
//! The export shares expressions up to alpha-equivalence, so the binder names and kinds it holds
//! for a type can be another declaration's. The exporter therefore also writes each declaration's
//! own binders in pre-order ([`Binder`]); they are used when they fit the type exactly. Renaming a
//! bound variable or changing a binder's kind does not change the proposition, so wrong binder
//! data can make the text read differently, never state something else.
//!
//! The hashes are untouched: they come from `export.rs`, never from this text.

use std::collections::{HashMap, HashSet};

use crate::export::{Export, Expr, Kind, Level};

/// Text longer than this ends with `…`. Exports share subterms, so a type printed as a tree can be
/// far larger than the export.
const MAX_CHARS: usize = 16 * 1024;
/// Deeper expressions are printed as `…`.
const MAX_DEPTH: usize = 400;

const MAX_PREC: u32 = 1024;
const APP_PREC: u32 = 1023;
/// Lean's `leadPrec`: a term that starts with a keyword and runs to the end of its group (`∀`,
/// `∃`, `fun`, `let`, `if`) may stand where this precedence is asked, never as an argument.
const LEAD_PREC: u32 = 1022;

/// Classes with at most one instance up to equality: an instance of one cannot change a value.
const SUBSINGLETON_CLASSES: [&str; 6] = [
    "Decidable",
    "DecidableEq",
    "DecidablePred",
    "DecidableRel",
    "DecidableLT",
    "DecidableLE",
];

/// A binder of a declaration's type as the exporter read it from the environment: its name and its
/// kind (0 default, 1 implicit, 2 strict implicit, 3 instance), in pre-order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binder {
    pub name: String,
    pub kind: u8,
}

/// What a delta export's reader trusts about the constants outside it (ADR 0056, decision 3): the
/// binder kinds of each constant's leading `∀`s, from the name table for a library constant and
/// from the entry for a registry entry, and which of them are inductive types. The printer takes
/// these, never the kinds the client's `extern` lines give.
#[derive(Debug, Clone, Default)]
pub struct Trusted {
    /// Binder kinds by constant name, one digit each ([`crate::export::Export::binder_kinds`]).
    pub binders: HashMap<String, String>,
    /// The inductive types among the constants outside the export.
    pub inductives: HashSet<String>,
}

/// The type of constant `i` of the export, as Lean would print it, with the declaration's own
/// binders when they fit. `run` names the constants the run declared (its own modules' and its
/// fetched packages'); an instance among them is never hidden behind notation.
pub fn type_text(x: &Export, i: usize, own: Option<&[Binder]>, run: &HashSet<String>) -> String {
    print_root(x, x.type_root(i), own, run, None)
}

/// The type of constant `i` of a delta export, with the binder kinds of the constants outside it
/// taken from `trusted`.
pub fn type_text_trusted(x: &Export, i: usize, run: &HashSet<String>, trusted: &Trusted) -> String {
    print_root(x, x.type_root(i), None, run, Some(trusted))
}

/// The value of definition `i`, for a statement that is a `def … : Prop`: what a proof of it
/// proves.
pub fn value_text(x: &Export, i: usize, run: &HashSet<String>) -> Option<String> {
    value_text_with(x, i, run, None)
}

/// The value of constant `i` of a delta export, with binder kinds from `trusted`.
pub fn value_text_trusted(
    x: &Export,
    i: usize,
    run: &HashSet<String>,
    trusted: &Trusted,
) -> Option<String> {
    value_text_with(x, i, run, Some(trusted))
}

fn value_text_with(
    x: &Export,
    i: usize,
    run: &HashSet<String>,
    trusted: Option<&Trusted>,
) -> Option<String> {
    Some(print_root(x, x.value_root(i)?, None, run, trusted))
}

fn print_root(
    x: &Export,
    root: u32,
    own: Option<&[Binder]>,
    run: &HashSet<String>,
    trusted: Option<&Trusted>,
) -> String {
    let mut p = Printer {
        x,
        used: 0,
        depth: 0,
        counts: HashMap::new(),
        own: None,
        run,
        mentions: HashMap::new(),
        trusted,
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
    run: &'a HashSet<String>,
    /// Whether an expression mentions a constant of `run`, by expression index.
    mentions: HashMap<u32, bool>,
    /// For a delta export: binder kinds and inductive types of the constants outside it.
    trusted: Option<&'a Trusted>,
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

/// A constant's name as it reads back in `scope`. A bound variable named as the constant, or as
/// its first part (`id` for `id.run`, read as field notation), would capture it: Lean writes
/// `_root_.id` there.
fn rooted(name: String, scope: &Scope) -> String {
    let first = name.split('.').next().unwrap_or_default();
    if !first.is_empty() && taken(scope, first) {
        format!("_root_.{name}")
    } else {
        name
    }
}

/// How an expression is written, before its parts are printed.
enum View {
    Atom,
    App(Sub, Vec<Sub>),
    /// `@f a b c`: every argument shown.
    Explicit(Sub, Vec<Sub>),
    Infix {
        op: &'static str,
        prec: u32,
        lhs: (Sub, u32),
        rhs: (Sub, u32),
    },
    /// Binary notation applied to more arguments: `(f ∘ g) x`.
    OverApplied {
        op: &'static str,
        lhs: (Sub, u32),
        rhs: (Sub, u32),
        extra: Vec<Sub>,
    },
    Prefix {
        op: &'static str,
        prec: u32,
        arg: (Sub, u32),
    },
    /// A non-dependent `∀`, written `a → b` (`infixr:25`).
    Arrow,
    /// `∀`, `let`: a leading term that runs to the end of its group.
    Binder,
    /// `fun x => b`: leading too, but Lean takes it as an argument (`P fun x => b`).
    Lambda,
    Exists(Sub),
    /// `if c then t else e`.
    Ite(Sub, Sub, Sub),
    /// `if h : c then t else e`, from `dite c (fun h => t) (fun h => e)`.
    Dite(Sub, Sub, Sub),
    /// `(a, b, c)`.
    Tuple(Vec<Sub>),
    /// `[a, b, c]`.
    List(Vec<Sub>),
    /// `(↑a : T)`: the coerced term, and its target as a term or a name.
    Coe(Sub, Target),
    /// A raw natural number literal outside a numeral, `nat_lit 2`: where a numeral would read
    /// back as `OfNat.ofNat 2`.
    RawNat(u32),
    /// A numeral of a type other than `Nat`, with its type, `(2 : Int)`: Lean reads a bare
    /// numeral as `Nat` where nothing else fixes its type (`pp.numericTypes`).
    Numeral(u32, Sub),
}

enum Target {
    Term(Sub),
    Name(&'static str),
}

impl View {
    fn prec(&self) -> u32 {
        match self {
            View::Atom | View::Tuple(_) | View::List(_) | View::Coe(..) | View::Numeral(..) => {
                MAX_PREC
            }
            View::App(..) | View::Explicit(..) | View::OverApplied { .. } | View::RawNat(_) => {
                APP_PREC
            }
            View::Infix { prec, .. } | View::Prefix { prec, .. } => *prec,
            View::Arrow => 25,
            View::Lambda => MAX_PREC,
            View::Binder | View::Exists(_) | View::Ite(..) | View::Dite(..) => LEAD_PREC,
        }
    }

    /// A leading term runs to the end of its group, so it needs parentheses wherever something
    /// follows it.
    fn leading(&self) -> bool {
        matches!(
            self,
            View::Binder | View::Lambda | View::Exists(_) | View::Ite(..) | View::Dite(..)
        )
    }
}

/// Coercion functions Lean marks `@[coe]` in its core and prints as `↑`: the arity, the coerced
/// argument, and the target, an argument or a name.
const COERCIONS: &[(&str, usize, usize, Result<usize, &str>)] = &[
    ("Nat.cast", 3, 2, Ok(0)),
    ("Int.cast", 3, 2, Ok(0)),
    ("Fin.val", 2, 1, Err("Nat")),
];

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
    /// The binders in `e`, memoised. Iterative: an expression may be nested deeper than the stack
    /// would follow.
    fn count(&mut self, e: u32) -> usize {
        let mut stack = vec![(e, false)];
        while let Some((e, ready)) = stack.pop() {
            if self.counts.contains_key(&e) {
                continue;
            }
            let (binders, children): (usize, Vec<u32>) = match *self.x.expr(e) {
                Expr::Binder { ty, body, .. } => (1, vec![ty, body]),
                Expr::Let(ty, val, body) => (1, vec![ty, val, body]),
                Expr::App(f, a) => (0, vec![f, a]),
                Expr::MData(i) | Expr::Proj(_, _, i) => (0, vec![i]),
                Expr::BVar(_)
                | Expr::Sort(_)
                | Expr::Const(..)
                | Expr::NatLit(_)
                | Expr::StrLit(_) => (0, vec![]),
            };
            if ready {
                let n = children
                    .iter()
                    .fold(binders, |n, c| n.saturating_add(self.counts[c]));
                self.counts.insert(e, n);
            } else {
                stack.push((e, true));
                stack.extend(children.into_iter().map(|c| (c, false)));
            }
        }
        self.counts[&e]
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

    fn is_const(&self, s: Sub, name: &str) -> bool {
        matches!(self.x.expr(self.strip(s).0), Expr::Const(n, _) if self.x.name_str(*n) == name)
    }

    fn head_const(&self, s: Sub) -> Option<&str> {
        match self.x.expr(s.0) {
            Expr::Const(n, _) => Some(self.x.name_str(*n)),
            _ => None,
        }
    }

    fn is_lambda(&self, s: Sub) -> bool {
        matches!(self.x.expr(self.strip(s).0), Expr::Binder { lam: true, .. })
    }

    fn view(&mut self, s: Sub, scope: &Scope) -> View {
        match *self.x.expr(s.0) {
            Expr::Binder {
                lam: false,
                name,
                bi,
                ty,
                body,
            } => {
                let (_, kind, hygienic) = self.binder_at(s.1, name, bi);
                return if self.arrow(kind, hygienic, ty, body, scope) {
                    View::Arrow
                } else {
                    View::Binder
                };
            }
            Expr::Binder { lam: true, .. } => return View::Lambda,
            Expr::Let(..) => return View::Binder,
            Expr::NatLit(k) => return View::RawNat(k),
            Expr::App(..) => {}
            _ => return View::Atom,
        }
        let (f, args) = self.spine(s);
        let Some(c) = self.head_const(f) else {
            return View::App(f, args);
        };
        let c = c.to_string();
        if self.run_meaning(&c, &args) {
            return View::Explicit(f, args);
        }
        let c = c.as_str();
        for &(name, arity, l, r, op, prec, assoc) in INFIX {
            if c == name && args.len() >= arity {
                let (lp, rp) = match assoc {
                    'l' => (prec, prec + 1),
                    'r' => (prec + 1, prec),
                    _ => (prec + 1, prec + 1),
                };
                if args.len() > arity {
                    return View::OverApplied {
                        op,
                        lhs: (args[l], lp),
                        rhs: (args[r], rp),
                        extra: args[arity..].to_vec(),
                    };
                }
                return View::Infix {
                    op,
                    prec,
                    lhs: (args[l], lp),
                    rhs: (args[r], rp),
                };
            }
        }
        for &(name, arity, arg, target) in COERCIONS {
            if c == name && args.len() == arity {
                let target = match target {
                    Ok(k) => Target::Term(args[k]),
                    Err(n) => Target::Name(n),
                };
                return View::Coe(args[arg], target);
            }
        }
        match (c, args.len()) {
            ("ite", 5) => return View::Ite(args[1], args[3], args[4]),
            ("dite", 5) if self.is_lambda(args[3]) && self.is_lambda(args[4]) => {
                return View::Dite(args[1], args[3], args[4]);
            }
            ("Prod.mk", 4) => {
                let mut items = vec![args[2]];
                let mut rest = args[3];
                loop {
                    let (g, more) = self.spine(rest);
                    if self.head_const(g) == Some("Prod.mk") && more.len() == 4 {
                        items.push(more[2]);
                        rest = more[3];
                    } else {
                        break;
                    }
                }
                items.push(rest);
                return View::Tuple(items);
            }
            ("List.cons", 3) => {
                let mut items = vec![args[1]];
                let mut rest = args[2];
                loop {
                    let (g, more) = self.spine(rest);
                    match (self.head_const(g), more.len()) {
                        (Some("List.cons"), 3) => {
                            items.push(more[1]);
                            rest = more[2];
                        }
                        (Some("List.nil"), 1) => return View::List(items),
                        _ => break,
                    }
                }
            }
            _ => {}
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
            ("OfNat.ofNat", 3) => match *self.x.expr(args[1].0) {
                Expr::NatLit(_) if self.is_const(args[0], "Nat") => View::Atom,
                Expr::NatLit(k) => View::Numeral(k, args[0]),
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
        let v = self.view(s, scope);
        // A leading term (`∀ x, p`, `if c then a else b`) at the end of its group needs no
        // parentheses where its precedence fits; anywhere else it would take in what follows. An
        // application whose last argument is a `fun` ends in one, as Lean prints it.
        let paren = if v.leading() || self.ends_in_lambda(&v) {
            prec > v.prec() || !tail
        } else {
            v.prec() < prec
        };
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
            View::OverApplied {
                op,
                lhs,
                rhs,
                extra,
            } => {
                let a = self.at(lhs.0, scope, lhs.1, false);
                let b = self.at(rhs.0, scope, rhs.1, true);
                let mut out = format!("({a} {op} {b})");
                let last = extra.len().saturating_sub(1);
                for (k, e) in extra.into_iter().enumerate() {
                    out.push(' ');
                    out.push_str(&self.at(e, scope, MAX_PREC, tail && k == last));
                }
                out
            }
            View::Prefix { op, arg, .. } => {
                let a = self.at(arg.0, scope, arg.1, tail);
                format!("{op}{a}")
            }
            View::App(f, args) => self.app(f, &args, scope, tail),
            View::Explicit(f, args) => {
                let mut out = format!("@{}", self.at(f, scope, MAX_PREC, false));
                let last = args.len().saturating_sub(1);
                for (k, a) in args.into_iter().enumerate() {
                    out.push(' ');
                    out.push_str(&self.at(a, scope, MAX_PREC, tail && k == last));
                }
                out
            }
            View::Exists(lam) => self.exists(lam, scope),
            View::Arrow | View::Binder | View::Lambda => self.binder(s, scope, tail),
            View::Ite(c, t, e) => {
                let c = self.at(c, scope, 0, true);
                let t = self.at(t, scope, 0, true);
                let e = self.at(e, scope, 0, true);
                format!("if {c} then {t} else {e}")
            }
            View::Dite(c, t, e) => self.dite(c, t, e, scope),
            View::Tuple(items) => {
                let parts: Vec<String> = items
                    .into_iter()
                    .map(|i| self.at(i, scope, 0, true))
                    .collect();
                format!("({})", parts.join(", "))
            }
            View::List(items) => {
                let parts: Vec<String> = items
                    .into_iter()
                    .map(|i| self.at(i, scope, 0, true))
                    .collect();
                format!("[{}]", parts.join(", "))
            }
            View::RawNat(k) => format!("nat_lit {}", self.x.literal(k)),
            View::Numeral(k, ty) => {
                let t = self.at(ty, scope, 0, true);
                format!("({} : {t})", self.x.literal(k))
            }
            View::Coe(a, target) => {
                let a = self.at(a, scope, MAX_PREC, false);
                let t = match target {
                    Target::Term(t) => self.at(t, scope, 0, true),
                    Target::Name(n) => rooted(n.to_string(), scope),
                };
                format!("(↑{a} : {t})")
            }
        }
    }

    /// Whether an application's last shown argument is a `fun`, which Lean prints without
    /// parentheses there.
    fn ends_in_lambda(&self, v: &View) -> bool {
        let (f, args) = match v {
            View::App(f, args) => (*f, args),
            View::Explicit(_, args) => return args.last().is_some_and(|a| self.is_lambda(*a)),
            _ => return false,
        };
        let infos = match self.x.expr(f.0) {
            Expr::Const(n, _) => self.binder_infos(*n, args.len()),
            _ => vec![0; args.len()],
        };
        args.iter()
            .zip(infos)
            .rev()
            .find(|(_, bi)| *bi == 0)
            .is_some_and(|(a, _)| self.is_lambda(*a))
    }

    /// `if h : c then t else e`: both branches bind `h`, to `c` and to `¬c`.
    fn dite(&mut self, c: Sub, t: Sub, e: Sub, scope: &mut Scope) -> String {
        let cond = self.at(c, scope, 0, true);
        let (h, then) = self.branch(t, scope);
        let (_, els) = self.branch(e, scope);
        format!("if {h} : {cond} then {then} else {els}")
    }

    /// A branch of `dite`, `fun h => b`: the name `h` is shown as, and `b`.
    fn branch(&mut self, lam: Sub, scope: &mut Scope) -> (String, String) {
        let lam = self.strip(lam);
        let Expr::Binder {
            name, bi, ty, body, ..
        } = *self.x.expr(lam.0)
        else {
            return ("h".into(), "…".into());
        };
        let (base, _, _) = self.binder_at(lam.1, name, bi);
        let n = self.fresh(base, scope);
        scope.push(Var {
            name: n.clone(),
            ty: Some(ty),
        });
        let next = lam.1 + 1 + self.count(ty);
        let b = self.at((body, next), scope, 0, true);
        scope.pop();
        (n, b)
    }

    /// Whether the application of `head` to `args` hides an instance that makes its meaning the
    /// run's: an instance argument mentions a constant the run declared, and the operation is on
    /// no type the run declared (where the run's instance is the only meaning there is).
    /// Instances of [`SUBSINGLETON_CLASSES`] cannot change a value and stay hidden. Such an
    /// application is printed with `@` and every argument (SEC2-04).
    fn run_meaning(&mut self, head: &str, args: &[Sub]) -> bool {
        if self.run.is_empty() || self.run.contains(head) {
            return false;
        }
        let Some(n) = self.x.index_of(head) else {
            return false;
        };
        let mut binders = self.binders_of(self.x.type_root(n), args.len());
        self.trust_kinds(head, &mut binders);
        let on_run_type = args
            .iter()
            .zip(&binders)
            .any(|(a, (bi, _))| matches!(bi, 1 | 2) && self.is_run_type(*a));
        if on_run_type {
            return false;
        }
        args.iter().zip(&binders).any(|(a, (bi, ty))| {
            *bi == 3
                && !ty.is_some_and(|t| {
                    self.class_of(t)
                        .is_some_and(|c| SUBSINGLETON_CLASSES.contains(&c))
                })
                && self.mentions_run(a.0)
        })
    }

    /// Whether `a` is a type the run declared: an inductive of the run, applied or not.
    fn is_run_type(&mut self, a: Sub) -> bool {
        let (h, _) = self.spine(a);
        match self.head_const(h) {
            Some(n) => {
                self.run.contains(n)
                    && (self.x.find(n).is_some_and(|c| c.kind == Kind::Inductive)
                        || self.trusted.is_some_and(|t| t.inductives.contains(n)))
            }
            None => false,
        }
    }

    /// The class an instance binder's type names, under its own binders: `DecidableEq` for
    /// `[DecidableEq α]` and for `[∀ a b, Decidable (a = b)]` alike up to the class.
    fn class_of(&self, ty: u32) -> Option<&str> {
        let mut t = ty;
        loop {
            match self.x.expr(t) {
                Expr::Binder {
                    lam: false, body, ..
                } => t = *body,
                Expr::MData(i) => t = *i,
                Expr::App(f, _) => t = *f,
                Expr::Const(n, _) => return Some(self.x.name_str(*n)),
                _ => return None,
            }
        }
    }

    /// Whether `e` mentions a constant of `run`, memoised. Export expressions refer only to earlier
    /// ones, so the walk ends; it visits each node once.
    fn mentions_run(&mut self, e: u32) -> bool {
        let mut stack = vec![(e, false)];
        while let Some((e, ready)) = stack.pop() {
            if self.mentions.contains_key(&e) {
                continue;
            }
            let children: Vec<u32> = match *self.x.expr(e) {
                Expr::App(f, a) => vec![f, a],
                Expr::Binder { ty, body, .. } => vec![ty, body],
                Expr::Let(t, v, b) => vec![t, v, b],
                Expr::Proj(_, _, i) | Expr::MData(i) => vec![i],
                _ => vec![],
            };
            if ready {
                let m = match *self.x.expr(e) {
                    Expr::Const(n, _) => self.run.contains(self.x.name_str(n)),
                    _ => children.iter().any(|c| self.mentions[c]),
                };
                self.mentions.insert(e, m);
            } else {
                stack.push((e, true));
                stack.extend(children.into_iter().map(|c| (c, false)));
            }
        }
        self.mentions[&e]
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
            Expr::Const(n, _) => rooted(self.const_name(n), scope),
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
            Expr::Const(n, _) => self.binder_infos(*n, args.len()),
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
        let head = self.x.name_str(name);
        match self.x.const_type_by_name(head) {
            Some(t) => {
                let mut binders = self.binders_of(t, n);
                self.trust_kinds(head, &mut binders);
                binders.into_iter().map(|(bi, _)| bi).collect()
            }
            None => vec![0; n],
        }
    }

    /// For a delta export, replace the binder kinds of `head`, a constant outside it, by the
    /// trusted ones. Past the trusted leading `∀`s an argument is shown, as past the export's.
    fn trust_kinds(&self, head: &str, binders: &mut [(u8, Option<u32>)]) {
        let Some(kinds) = self.trusted.and_then(|t| t.binders.get(head)) else {
            return;
        };
        let kinds = kinds.as_bytes();
        for (k, b) in binders.iter_mut().enumerate() {
            b.0 = match kinds.get(k) {
                Some(d @ b'0'..=b'3') => d - b'0',
                _ => 0,
            };
        }
    }

    /// The kinds and types of the first `n` binders of type `t`; past its leading binders, shown
    /// arguments of unknown type.
    fn binders_of(&self, t: u32, n: usize) -> Vec<(u8, Option<u32>)> {
        let mut out = Vec::with_capacity(n);
        let mut t = Some(t);
        while out.len() < n {
            match t.map(|t| *self.x.expr(t)) {
                Some(Expr::Binder {
                    lam: false,
                    bi,
                    ty,
                    body,
                    ..
                }) => {
                    out.push((bi, Some(ty)));
                    t = Some(body);
                }
                Some(Expr::MData(i)) => t = Some(i),
                _ => out.push((0, None)),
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
        // One pass over the scope, not one for each candidate: a long run of binders of one name
        // would otherwise take time cubic in its length.
        let names: HashSet<&str> = scope.iter().map(|v| v.name.as_str()).collect();
        (1..)
            .map(|k| format!("{base}_{k}"))
            .find(|c| !names.contains(c.as_str()))
            .unwrap_or(base)
    }

    /// `∃ x, ∃ y, p` is written `∃ (x y : T), p`. The types are always shown: nothing in `p` need
    /// fix them, and Lean reads an untyped numeral variable as a `Nat`.
    fn exists(&mut self, lam: Sub, scope: &mut Scope) -> String {
        let pushed = scope.len();
        let mut groups: Vec<(String, Vec<String>)> = Vec::new();
        let mut cur = self.strip(lam);
        while let Expr::Binder {
            lam: true,
            name,
            bi,
            ty,
            body,
        } = *self.x.expr(cur.0)
        {
            if self.used > MAX_CHARS {
                break;
            }
            let (base, _, _) = self.binder_at(cur.1, name, bi);
            let t = self.at((ty, cur.1 + 1), scope, 0, true);
            let v = self.fresh(base, scope);
            match groups.last_mut() {
                Some((gt, ns)) if *gt == t => ns.push(v.clone()),
                _ => groups.push((t, vec![v.clone()])),
            }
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
        let binders: Vec<String> = groups
            .into_iter()
            .map(|(t, ns)| format!("({} : {t})", ns.join(" ")))
            .collect();
        format!("∃ {}, {b}", binders.join(" "))
    }

    fn binder(&mut self, s: Sub, scope: &mut Scope, tail: bool) -> String {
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
                    if self.used > MAX_CHARS {
                        break;
                    }
                    let (base, _, _) = self.binder_at(cur.1, name, bi);
                    // A hidden application argument may be the only other record of this domain.
                    // Print it before adding the binder, so dependent types use the outer scope.
                    let t = self.at((ty, cur.1 + 1), scope, 0, true);
                    let n = self.fresh(base, scope);
                    // Keep the existing explicit lambda syntax: applications already print
                    // every argument, including those implicit in the exported lambda.
                    names.push(format!("({n} : {t})"));
                    scope.push(Var {
                        name: n,
                        ty: Some(ty),
                    });
                    let next = cur.1 + 1 + self.count(ty);
                    cur = self.strip((body, next));
                }
                let b = self.at(cur, scope, 0, true);
                // Disable Lean's expected-type-driven implicit lambda insertion. The export
                // already contains every binder, and applications print every lambda argument.
                format!("@fun {} => {b}", names.join(" "))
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
                    let b = self.at((body, bpos), scope, 25, tail);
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
            // Past what the printer prints, the rest is cut anyway.
            if self.used > MAX_CHARS {
                break;
            }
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
            Expr::Const(n, _) => self.x.const_type_by_name(self.x.name_str(*n)),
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
                Expr::Const(..) | Expr::Sort(_) | Expr::NatLit(_) | Expr::StrLit(_) => {}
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
pub(crate) fn display_name(full: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    // The domain is an implicit argument in many applications (for example Summable). Retain
    // it even when the body never mentions the bound variable.
    #[test]
    fn lambda_binders_keep_their_domains_and_scope() {
        let text = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"Nat"}}
{"in":2,"str":{"pre":0,"str":"Int"}}
{"in":3,"str":{"pre":0,"str":"n"}}
{"in":4,"str":{"pre":0,"str":"True"}}
{"in":5,"str":{"pre":0,"str":"nat_fn"}}
{"in":6,"str":{"pre":0,"str":"int_fn"}}
{"in":7,"str":{"pre":0,"str":"dep_fn"}}
{"in":8,"str":{"pre":0,"str":"A"}}
{"in":9,"str":{"pre":0,"str":"kind_fn"}}
{"il":1,"succ":0}
{"ie":0,"sort":0}
{"ie":1,"sort":1}
{"axiom":{"name":1,"levelParams":[],"type":1,"isUnsafe":false}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"axiom":{"name":4,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":2,"const":{"name":1,"us":[]}}
{"ie":3,"const":{"name":2,"us":[]}}
{"ie":4,"const":{"name":4,"us":[]}}
{"ie":5,"lam":{"name":3,"type":2,"body":4,"binderInfo":"default"}}
{"ie":6,"lam":{"name":3,"type":3,"body":4,"binderInfo":"default"}}
{"ie":7,"forallE":{"name":3,"type":2,"body":0,"binderInfo":"default"}}
{"ie":8,"forallE":{"name":3,"type":3,"body":0,"binderInfo":"default"}}
{"def":{"name":5,"levelParams":[],"type":7,"value":5,"safety":"safe"}}
{"def":{"name":6,"levelParams":[],"type":8,"value":6,"safety":"safe"}}
{"ie":9,"bvar":0}
{"ie":10,"lam":{"name":8,"type":9,"body":9,"binderInfo":"default"}}
{"ie":11,"lam":{"name":8,"type":1,"body":10,"binderInfo":"implicit"}}
{"def":{"name":7,"levelParams":[],"type":1,"value":11,"safety":"safe"}}
{"ie":12,"lam":{"name":3,"type":2,"body":4,"binderInfo":"instImplicit"}}
{"ie":13,"lam":{"name":3,"type":2,"body":12,"binderInfo":"strictImplicit"}}
{"def":{"name":9,"levelParams":[],"type":1,"value":13,"safety":"safe"}}
"#;
        let x = Export::parse(text.as_bytes(), crate::export::Limits::default()).unwrap();
        for (name, want) in [
            ("nat_fn", "@fun (n : Nat) => True"),
            ("int_fn", "@fun (n : Int) => True"),
            ("dep_fn", "@fun (A : Type) (A_1 : A) => A_1"),
            ("kind_fn", "@fun (n : Nat) (n_1 : Nat) => True"),
        ] {
            assert_eq!(
                value_text(&x, x.index_of(name).unwrap(), &HashSet::new()).as_deref(),
                Some(want),
                "{name}"
            );
        }
    }
}
