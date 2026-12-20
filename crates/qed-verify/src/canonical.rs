//! The canonical form, `qed.canonical-export/v1` (docs/export-format.md, "The canonical form"):
//! what QED's reader writes from a submission's delta export, and what the counted kernels read.
//!
//! One spelling for each value and one order, so that a kernel's own writer can write the same
//! bytes again from the declarations it added (ADR 0056, decision 5, rule 1). Names, levels and
//! expressions are written when first used, children first, in the order the format document
//! gives; two expressions are one line when they are equal as Lean's `Expr.equal` sees them (the
//! same tree with the same binder names and kinds). Every walk here is iterative: the export is
//! untrusted and can nest deeply.

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use crate::export::{Export, Expr, Hints, Kind, Level, NamePart};

/// The form this module writes.
pub const FORM: &str = "qed.canonical-export/v1";

/// A canonical export.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Canonical {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub lines: u64,
    /// The constants it declares: every member of an inductive block counts.
    pub declarations: u64,
    /// The constants it declares, by index in the export, in the order of its lines: what the
    /// reader checks against the declarations its reading lists.
    pub written: Vec<usize>,
}

/// A declaration of the canonical export: a constant, or an inductive block by its members.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unit {
    Decl(usize),
    Block(usize),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum LevelKey {
    Succ(u32),
    Max(u32, u32),
    IMax(u32, u32),
    Param(u32),
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ExprKey {
    BVar(u32),
    Sort(u32),
    Const(u32, Vec<u32>),
    App(u32, u32),
    Binder {
        lam: bool,
        bi: u8,
        name: u32,
        ty: u32,
        body: u32,
    },
    Let(u32, u32, u32, u32),
    Proj(u32, u32, u32),
    Nat(String),
    Str(String),
}

struct Writer<'a> {
    x: &'a Export,
    out: Vec<u8>,
    lines: u64,
    written: Vec<usize>,
    names: HashMap<(u32, NamePart), u32>,
    levels: HashMap<LevelKey, u32>,
    exprs: HashMap<ExprKey, u32>,
    /// Canonical indices of the export's names, levels and expressions already visited.
    name_memo: HashMap<u32, u32>,
    level_memo: HashMap<u32, u32>,
    expr_memo: HashMap<u32, u32>,
}

/// Write the units of `x` in the order given, after a line 1 that names the environment's Lean
/// `version` and `githash`.
pub fn write(x: &Export, units: &[Unit], version: &str, githash: &str) -> Canonical {
    let mut w = Writer {
        x,
        out: Vec::new(),
        lines: 0,
        written: Vec::new(),
        names: HashMap::new(),
        levels: HashMap::new(),
        exprs: HashMap::new(),
        name_memo: HashMap::from([(0, 0)]),
        level_memo: HashMap::new(),
        expr_memo: HashMap::new(),
    };
    w.line(format!(
        r#"{{"meta":{{"exporter":{{"name":"qed","version":"{FORM}"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":{},"version":{}}}}}}}"#,
        string(githash),
        string(version)
    ));
    for u in units {
        match *u {
            Unit::Decl(i) => w.decl(i),
            Unit::Block(b) => w.block(b),
        }
    }
    let sha256 = hex::encode(Sha256::digest(&w.out));
    Canonical {
        bytes: w.out,
        sha256,
        lines: w.lines,
        declarations: w.written.len() as u64,
        written: w.written,
    }
}

impl Writer<'_> {
    fn line(&mut self, s: String) {
        self.out.extend_from_slice(s.as_bytes());
        self.out.push(b'\n');
        self.lines += 1;
    }

    /// Name `n` of the export, its prefixes first.
    fn name(&mut self, n: u32) -> u32 {
        if let Some(&c) = self.name_memo.get(&n) {
            return c;
        }
        // The chain of prefixes not yet visited, innermost last.
        let mut chain = vec![n];
        let mut at = self.x.name_part(n).0;
        while !self.name_memo.contains_key(&at) {
            chain.push(at);
            at = self.x.name_part(at).0;
        }
        while let Some(m) = chain.pop() {
            let (pre, part) = self.x.name_part(m).clone();
            let pre = self.name_memo[&pre];
            let key = (pre, part.clone());
            let c = match self.names.get(&key) {
                Some(&c) => c,
                None => {
                    let c = self.names.len() as u32 + 1;
                    match &part {
                        NamePart::Str(s) => self.line(format!(
                            r#"{{"in":{c},"str":{{"pre":{pre},"str":{}}}}}"#,
                            string(s)
                        )),
                        NamePart::Num(k) => {
                            self.line(format!(r#"{{"in":{c},"num":{{"i":{k},"pre":{pre}}}}}"#))
                        }
                        // Only name 0 is anonymous, and it is in the memo from the start.
                        NamePart::Anonymous => unreachable!("an anonymous name with a prefix"),
                    }
                    self.names.insert(key, c);
                    c
                }
            };
            self.name_memo.insert(m, c);
        }
        self.name_memo[&n]
    }

    /// Level `l` of the export, its parts first.
    fn level(&mut self, l: u32) -> u32 {
        let mut stack = vec![(l, false)];
        while let Some((v, ready)) = stack.pop() {
            if self.level_memo.contains_key(&v) {
                continue;
            }
            let level = *self.x.level(v);
            if !ready {
                if let Level::Param(n) = level {
                    self.name(n);
                }
                stack.push((v, true));
                match level {
                    Level::Succ(a) => stack.push((a, false)),
                    Level::Max(a, b) | Level::IMax(a, b) => {
                        stack.push((b, false));
                        stack.push((a, false));
                    }
                    Level::Zero | Level::Param(_) => {}
                }
                continue;
            }
            let m = |w: &Self, a: u32| w.level_memo[&a];
            let key = match level {
                Level::Zero => {
                    self.level_memo.insert(v, 0);
                    continue;
                }
                Level::Succ(a) => LevelKey::Succ(m(self, a)),
                Level::Max(a, b) => LevelKey::Max(m(self, a), m(self, b)),
                Level::IMax(a, b) => LevelKey::IMax(m(self, a), m(self, b)),
                Level::Param(n) => LevelKey::Param(self.name_memo[&n]),
            };
            let c = match self.levels.get(&key) {
                Some(&c) => c,
                None => {
                    let c = self.levels.len() as u32 + 1;
                    self.line(match &key {
                        LevelKey::Succ(a) => format!(r#"{{"il":{c},"succ":{a}}}"#),
                        LevelKey::Max(a, b) => format!(r#"{{"il":{c},"max":[{a},{b}]}}"#),
                        LevelKey::IMax(a, b) => format!(r#"{{"il":{c},"imax":[{a},{b}]}}"#),
                        LevelKey::Param(n) => format!(r#"{{"il":{c},"param":{n}}}"#),
                    });
                    self.levels.insert(key, c);
                    c
                }
            };
            self.level_memo.insert(v, c);
        }
        self.level_memo[&l]
    }

    /// Expression `e` of the export, its parts first, in the order of the format document.
    fn expr(&mut self, e: u32) -> u32 {
        let mut stack = vec![(e, false)];
        while let Some((v, ready)) = stack.pop() {
            if self.expr_memo.contains_key(&v) {
                continue;
            }
            let expr = *self.x.expr(v);
            if let Expr::MData(inner) = expr {
                // A delta export has none; a whole export's are left out, as lean4export leaves
                // them out by default.
                if ready {
                    let c = self.expr_memo[&inner];
                    self.expr_memo.insert(v, c);
                } else {
                    stack.push((v, true));
                    stack.push((inner, false));
                }
                continue;
            }
            if !ready {
                // Names and levels come before every expression part, so they are visited now.
                let parts: Vec<u32> = match expr {
                    Expr::Sort(l) => {
                        self.level(l);
                        vec![]
                    }
                    Expr::Const(n, ls) => {
                        self.name(n);
                        for &l in self.x.level_list(ls) {
                            self.level(l);
                        }
                        vec![]
                    }
                    Expr::App(f, a) => vec![f, a],
                    Expr::Binder { name, ty, body, .. } => {
                        self.name(name);
                        vec![ty, body]
                    }
                    Expr::Let(t, val, b) => {
                        if let Some(n) = self.x.let_name(v) {
                            self.name(n);
                        }
                        vec![t, val, b]
                    }
                    Expr::Proj(t, _, s) => {
                        self.name(t);
                        vec![s]
                    }
                    _ => vec![],
                };
                stack.push((v, true));
                stack.extend(parts.into_iter().rev().map(|p| (p, false)));
                continue;
            }
            let m = |w: &Self, a: u32| w.expr_memo[&a];
            let key = match expr {
                Expr::BVar(k) => ExprKey::BVar(k),
                Expr::Sort(l) => ExprKey::Sort(self.level_memo[&l]),
                Expr::Const(n, ls) => ExprKey::Const(
                    self.name_memo[&n],
                    self.x
                        .level_list(ls)
                        .iter()
                        .map(|l| self.level_memo[l])
                        .collect(),
                ),
                Expr::App(f, a) => ExprKey::App(m(self, f), m(self, a)),
                Expr::Binder {
                    lam,
                    bi,
                    name,
                    ty,
                    body,
                } => ExprKey::Binder {
                    lam,
                    bi,
                    name: self.name_memo[&name],
                    ty: m(self, ty),
                    body: m(self, body),
                },
                Expr::Let(t, val, b) => ExprKey::Let(
                    self.x.let_name(v).map_or(0, |n| self.name_memo[&n]),
                    m(self, t),
                    m(self, val),
                    m(self, b),
                ),
                Expr::Proj(t, i, s) => ExprKey::Proj(self.name_memo[&t], i, m(self, s)),
                Expr::NatLit(k) => ExprKey::Nat(self.x.literal(k).to_string()),
                Expr::StrLit(k) => ExprKey::Str(self.x.literal(k).to_string()),
                Expr::MData(_) => unreachable!("handled above"),
            };
            let c = match self.exprs.get(&key) {
                Some(&c) => c,
                None => {
                    let c = self.exprs.len() as u32;
                    let body = expr_line(&key);
                    self.line(match &key {
                        // Keys sorted: `app`, `bvar`, `const` and `forallE` before `ie`.
                        ExprKey::App(..)
                        | ExprKey::BVar(_)
                        | ExprKey::Const(..)
                        | ExprKey::Binder { lam: false, .. } => format!(r#"{{{body},"ie":{c}}}"#),
                        _ => format!(r#"{{"ie":{c},{body}}}"#),
                    });
                    self.exprs.insert(key, c);
                    c
                }
            };
            self.expr_memo.insert(v, c);
        }
        self.expr_memo[&e]
    }

    fn names_of(&mut self, names: &[String]) -> Vec<u32> {
        names
            .iter()
            .map(|n| {
                let i = self.x.name_index(n).expect("a name the export declares");
                self.name(i)
            })
            .collect()
    }

    fn name_of(&mut self, n: &str) -> u32 {
        self.names_of(&[n.to_string()])[0]
    }

    /// A definition, theorem or opaque.
    fn decl(&mut self, i: usize) {
        let x = self.x;
        let c = &x.consts[i];
        let name = self.name_of(&c.name);
        let lps = self.names_of(&c.level_params);
        let ty = self.expr(x.type_root(i));
        let value = x.value_root(i).map(|v| self.expr(v));
        let all = self.names_of(&c.all);
        let value = value.expect("a definition, theorem or opaque has a value");
        let line = match c.kind {
            Kind::Def => {
                let hints = match c.hints {
                    Some(Hints::Opaque) => r#""opaque""#.to_string(),
                    Some(Hints::Abbrev) => r#""abbrev""#.to_string(),
                    Some(Hints::Regular(h)) => format!(r#"{{"regular":{h}}}"#),
                    None => unreachable!("the reader refuses a definition without hints"),
                };
                format!(
                    r#"{{"def":{{"all":{},"hints":{hints},"levelParams":{},"name":{name},"safety":"safe","type":{ty},"value":{value}}}}}"#,
                    list(&all),
                    list(&lps)
                )
            }
            Kind::Thm => format!(
                r#"{{"thm":{{"all":{},"levelParams":{},"name":{name},"type":{ty},"value":{value}}}}}"#,
                list(&all),
                list(&lps)
            ),
            Kind::Opaque => format!(
                r#"{{"opaque":{{"all":{},"isUnsafe":false,"levelParams":{},"name":{name},"type":{ty},"value":{value}}}}}"#,
                list(&all),
                list(&lps)
            ),
            k => unreachable!("the reader refuses a {} line", k.as_str()),
        };
        self.line(line);
        self.written.push(i);
    }

    /// An inductive block: types in the order of the first type's `all`, constructors type by
    /// type in the order each lists them, recursors in name order.
    fn block(&mut self, b: usize) {
        let x = self.x;
        let members = x.block(b);
        let by_name: HashMap<&str, usize> = members
            .iter()
            .map(|&i| (x.consts[i].name.as_str(), i))
            .collect();
        let first = members
            .iter()
            .copied()
            .find(|&i| x.consts[i].kind == Kind::Inductive)
            .expect("a block has a type");
        let types: Vec<usize> = x.consts[first]
            .all
            .iter()
            .filter_map(|n| by_name.get(n.as_str()).copied())
            .collect();
        let ctors: Vec<usize> = types
            .iter()
            .flat_map(|&t| x.rules_of(t).iter().map(|r| r.0.as_str()))
            .filter_map(|n| by_name.get(n).copied())
            .collect();
        let recs: BTreeSet<(&str, usize)> = members
            .iter()
            .filter(|&&i| x.consts[i].kind == Kind::Rec)
            .map(|&i| (x.consts[i].name.as_str(), i))
            .collect();
        let mut tj = Vec::new();
        for &t in &types {
            let c = &x.consts[t];
            let name = self.name_of(&c.name);
            let lps = self.names_of(&c.level_params);
            let ty = self.expr(x.type_root(t));
            let all = self.names_of(&c.all);
            let ctor_names: Vec<String> = x.rules_of(t).iter().map(|r| r.0.clone()).collect();
            let cs = self.names_of(&ctor_names);
            let s = x.shape_of(t);
            tj.push(format!(
                r#"{{"all":{},"ctors":{},"isRec":{},"isReflexive":{},"isUnsafe":false,"levelParams":{},"name":{name},"numIndices":{},"numNested":{},"numParams":{},"type":{ty}}}"#,
                list(&all),
                list(&cs),
                s[3] == 1,
                s[4] == 1,
                list(&lps),
                s[1],
                s[2],
                s[0]
            ));
        }
        let mut cj = Vec::new();
        for &k in &ctors {
            let c = &x.consts[k];
            let name = self.name_of(&c.name);
            let lps = self.names_of(&c.level_params);
            let ty = self.expr(x.type_root(k));
            let induct = self.name_of(&x.rules_of(k)[0].0);
            let s = x.shape_of(k);
            cj.push(format!(
                r#"{{"cidx":{},"induct":{induct},"isUnsafe":false,"levelParams":{},"name":{name},"numFields":{},"numParams":{},"type":{ty}}}"#,
                s[0],
                list(&lps),
                s[2],
                s[1]
            ));
        }
        let mut rj = Vec::new();
        for &(_, r) in &recs {
            let c = &x.consts[r];
            let name = self.name_of(&c.name);
            let lps = self.names_of(&c.level_params);
            let ty = self.expr(x.type_root(r));
            let all = self.names_of(&c.all);
            let mut rules = Vec::new();
            for (ctor, nfields, rhs) in x.rules_of(r).to_vec() {
                let ctor = self.name_of(&ctor);
                let rhs = self.expr(rhs);
                rules.push(format!(
                    r#"{{"ctor":{ctor},"nfields":{nfields},"rhs":{rhs}}}"#
                ));
            }
            let s = x.shape_of(r);
            rj.push(format!(
                r#"{{"all":{},"isUnsafe":false,"k":{},"levelParams":{},"name":{name},"numIndices":{},"numMinors":{},"numMotives":{},"numParams":{},"rules":[{}],"type":{ty}}}"#,
                list(&all),
                s[4] == 1,
                list(&lps),
                s[1],
                s[3],
                s[2],
                s[0],
                rules.join(",")
            ));
        }
        self.line(format!(
            r#"{{"inductive":{{"ctors":[{}],"recs":[{}],"types":[{}]}}}}"#,
            cj.join(","),
            rj.join(","),
            tj.join(",")
        ));
        self.written.extend(types.iter().chain(&ctors).copied());
        self.written.extend(recs.iter().map(|&(_, r)| r));
    }
}

/// The body of an expression line, without its index.
fn expr_line(key: &ExprKey) -> String {
    let bi = |b: u8| match b {
        1 => "implicit",
        2 => "strictImplicit",
        3 => "instImplicit",
        _ => "default",
    };
    match key {
        ExprKey::BVar(k) => format!(r#""bvar":{k}"#),
        ExprKey::Sort(l) => format!(r#""sort":{l}"#),
        ExprKey::Const(n, us) => format!(r#""const":{{"name":{n},"us":{}}}"#, list(us)),
        ExprKey::App(f, a) => format!(r#""app":{{"arg":{a},"fn":{f}}}"#),
        ExprKey::Binder {
            lam,
            bi: b,
            name,
            ty,
            body,
        } => format!(
            r#""{}":{{"binderInfo":"{}","body":{body},"name":{name},"type":{ty}}}"#,
            if *lam { "lam" } else { "forallE" },
            bi(*b)
        ),
        ExprKey::Let(n, t, v, b) => {
            format!(r#""letE":{{"body":{b},"name":{n},"nondep":false,"type":{t},"value":{v}}}"#)
        }
        ExprKey::Proj(t, i, s) => format!(r#""proj":{{"idx":{i},"struct":{s},"typeName":{t}}}"#),
        ExprKey::Nat(k) => format!(r#""natVal":{}"#, string(k)),
        ExprKey::Str(s) => format!(r#""strVal":{}"#, string(s)),
    }
}

fn list(v: &[u32]) -> String {
    let mut s = String::from("[");
    for (k, x) in v.iter().enumerate() {
        if k > 0 {
            s.push(',');
        }
        let _ = write!(s, "{x}");
    }
    s.push(']');
    s
}

/// A JSON string as Lean's `Json.compress` writes it: `"` and `\` escaped, newline and carriage
/// return as `\n` and `\r`, other characters below U+0020 as `\u00xx` in lowercase hex, and every
/// other character as itself.
pub fn string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::Limits;
    use crate::export::testing::W;

    fn parse(s: &str) -> Export {
        Export::parse(s.as_bytes(), Limits::default()).unwrap()
    }

    #[test]
    fn strings_are_spelled_as_lean_spells_them() {
        assert_eq!(string("a\"b\\c"), r#""a\"b\\c""#);
        assert_eq!(string("\n\r\t\u{1}\u{1f}"), r#""\n\r\u0009\u0001\u001f""#);
        assert_eq!(string("λ ∀ \u{7f} é"), "\"λ ∀ \u{7f} é\"");
    }

    /// `x` as a whole export, written with sharing up to binder names (one `fun x => x` for both
    /// definitions), and again written in another order.
    #[test]
    fn equal_terms_share_a_line_and_the_bytes_do_not_depend_on_the_input_order() {
        let build = |swap: bool| {
            let mut w = W::delta("M", &[]);
            let one = w.succ(0);
            let ty1 = w.sort(one);
            let prop = w.prop();
            let b0 = w.bvar(0);
            let arrow = w.pi("p", "default", prop, prop);
            let id_x = w.lam("x", "default", prop, b0);
            let id_y = w.lam("y", "default", prop, b0);
            if swap {
                w.def("g", &[], arrow, id_y);
                w.def("f", &[], arrow, id_x);
            } else {
                w.def("f", &[], arrow, id_x);
                w.def("g", &[], arrow, id_y);
            }
            let _ = ty1;
            parse(&w.finish())
        };
        let write_in = |x: &Export, order: [&str; 2]| {
            let units: Vec<Unit> = order
                .iter()
                .map(|n| Unit::Decl(x.index_of(n).unwrap()))
                .collect();
            write(x, &units, "4.33.1", "abc")
        };
        let a = build(false);
        let b = build(true);
        let ca = write_in(&a, ["f", "g"]);
        let cb = write_in(&b, ["f", "g"]);
        // The bytes are the same; `written` names each export's own indices.
        assert_eq!(
            (&ca.bytes, &ca.sha256, ca.lines),
            (&cb.bytes, &cb.sha256, cb.lines)
        );
        let at = |x: &Export, n: &str| x.index_of(n).unwrap();
        assert_eq!(ca.written, [at(&a, "f"), at(&a, "g")]);
        assert_eq!(cb.written, [at(&b, "f"), at(&b, "g")]);
        let text = String::from_utf8(ca.bytes.clone()).unwrap();
        // `fun x => x` and `fun y => y` differ in a binder name: two lines. The arrow is one.
        assert_eq!(text.matches(r#""lam""#).count(), 2, "{text}");
        assert_eq!(text.matches(r#""forallE""#).count(), 1, "{text}");
        assert!(text.starts_with(
            r#"{"meta":{"exporter":{"name":"qed","version":"qed.canonical-export/v1"},"format":{"version":"3.1.0"},"lean":{"githash":"abc","version":"4.33.1"}}}"#
        ));
        // First use, children first: the name f, the sort, the arrow, `x`, the body, then f.
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[1..7],
            [
                r#"{"in":1,"str":{"pre":0,"str":"f"}}"#,
                r#"{"in":2,"str":{"pre":0,"str":"p"}}"#,
                r#"{"ie":0,"sort":0}"#,
                r#"{"forallE":{"binderInfo":"default","body":0,"name":2,"type":0},"ie":1}"#,
                r#"{"in":3,"str":{"pre":0,"str":"x"}}"#,
                r#"{"bvar":0,"ie":2}"#,
            ]
        );
        // The canonical export reads back, and writing it again gives the same bytes.
        let again = parse(&text);
        assert_eq!(write_in(&again, ["f", "g"]), ca);
        // Another order of declarations is another canonical export.
        assert_ne!(write_in(&a, ["g", "f"]).sha256, ca.sha256);
    }

    #[test]
    fn mdata_is_left_out_and_shared_terms_written_once() {
        let mut w = W::whole();
        let prop = w.prop();
        let m = w.mdata(prop);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        w.def("a", &[], ty1, m);
        w.def("b", &[], ty1, prop);
        let x = parse(&w.finish());
        let units = [
            Unit::Decl(x.index_of("a").unwrap()),
            Unit::Decl(x.index_of("b").unwrap()),
        ];
        let c = write(&x, &units, "4.33.1", "abc");
        let text = String::from_utf8(c.bytes).unwrap();
        assert!(!text.contains("mdata"));
        assert_eq!(text.matches(r#""sort":0"#).count(), 1, "{text}");
        assert_eq!(c.declarations, 2);
    }
}
