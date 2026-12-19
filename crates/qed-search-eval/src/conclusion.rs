//! A sketch of a type-directed lane, in the benchmark only: theorems found by matching their
//! conclusions against a goal up to instantiation, as Lean's `exact?` and Loogle find lemmas,
//! and by matching each side of an `=` or `↔` against the goal's subterms, as `rw?` does.
//!
//! It reads a statement printed without notation and with full names ([`crate::sugar`]), strips
//! its binders and hypotheses, and writes what is left as keys in preorder: an application as
//! its head with its number of explicit arguments, a bound variable of a theorem as a wildcard,
//! a bound variable of the goal as a local that only a wildcard matches. The printed text shows
//! no implicit or instance arguments, so they are not compared. A wildcard matches any one
//! subterm; one variable used twice is not checked to match the same subterm both times, as
//! Lean's `DiscrTree` does not check it either.

use std::collections::HashMap;

use crate::sugar::{Binder, Term};

/// A key: a symbol and its number of explicit arguments.
pub type Key = (u32, u16);

const STAR: u32 = 0;
const LOCAL: u32 = 1;
const OTHER: u32 = 2;

/// The symbols keys name, each by a number.
#[derive(Debug, Clone)]
pub struct Symbols {
    ids: HashMap<String, u32>,
}

impl Default for Symbols {
    fn default() -> Symbols {
        let mut s = Symbols {
            ids: HashMap::new(),
        };
        for reserved in ["*", "#local", "◾"] {
            s.id(reserved);
        }
        s
    }
}

impl Symbols {
    fn id(&mut self, name: &str) -> u32 {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = self.ids.len() as u32;
        self.ids.insert(name.to_string(), id);
        id
    }
}

/// A statement as keys: its conclusion, and each hypothesis and binder type but instances.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shape {
    pub conclusion: Vec<Key>,
    pub hypotheses: Vec<Vec<Key>>,
}

/// `text`, a statement printed without notation and with full names, as keys: its variables as
/// wildcards when it is a theorem's, as locals when it is a goal's. `None` when it does not read.
pub fn shape(text: &str, symbols: &mut Symbols, goal: bool) -> Option<Shape> {
    let mut t = crate::sugar::parse(text)?;
    let mut bound: Vec<String> = Vec::new();
    let mut hypotheses: Vec<Term> = Vec::new();
    let mut take = |bs: Vec<Binder>, bound: &mut Vec<String>| {
        for b in bs {
            bound.extend(b.names.iter().cloned());
            if b.open != '['
                && let Some(ty) = b.ty
            {
                hypotheses.push(ty);
            }
        }
    };
    let t = loop {
        t = match t {
            Term::Pi(bs, body) => {
                take(bs, &mut bound);
                *body
            }
            Term::DepArrow(b, body) => {
                take(vec![*b], &mut bound);
                *body
            }
            Term::Arrow(a, b) => {
                take(
                    vec![Binder {
                        open: '(',
                        names: vec![],
                        ty: Some(*a),
                    }],
                    &mut bound,
                );
                *b
            }
            other => break other,
        };
    };
    let var = if goal { LOCAL } else { STAR };
    let mut k = Keys {
        bound: &bound,
        var,
        symbols,
    };
    let mut conclusion = Vec::new();
    k.push(&t, &mut conclusion);
    let hypotheses = hypotheses
        .iter()
        .map(|h| {
            let mut out = Vec::new();
            k.push(h, &mut out);
            out
        })
        .collect();
    Some(Shape {
        conclusion,
        hypotheses,
    })
}

struct Keys<'a> {
    bound: &'a [String],
    var: u32,
    symbols: &'a mut Symbols,
}

impl Keys<'_> {
    fn bound(&self, name: &str) -> bool {
        self.bound.iter().any(|b| b == name)
    }

    fn atom(&mut self, a: &str) -> u32 {
        let a = a.strip_prefix('@').unwrap_or(a);
        if self.bound(a) {
            self.var
        } else if a == "⋯" || a.contains(' ') {
            OTHER
        } else {
            self.symbols.id(a)
        }
    }

    fn push(&mut self, t: &Term, out: &mut Vec<Key>) {
        match t {
            Term::Atom(a) => {
                let k = self.atom(a);
                out.push((k, 0));
            }
            Term::App(f, args) => {
                let n = args.len() as u16;
                match f.as_ref() {
                    // A variable applied to arguments: a wildcard stands for all of it, its
                    // arguments included.
                    Term::Atom(a) if self.var == STAR && self.bound(a) => {
                        out.push((STAR, 0));
                        return;
                    }
                    Term::Atom(a) => {
                        let k = self.atom(a);
                        out.push((k, n));
                    }
                    Term::Coe(arrow, x) => {
                        out.push((self.symbols.id(arrow), n + 1));
                        self.push(x, out);
                    }
                    Term::Proj(x, field) => {
                        out.push((self.symbols.id(&format!(".{field}")), n + 1));
                        self.push(x, out);
                    }
                    _ => out.push((OTHER, n)),
                }
                for a in args {
                    self.push(a, out);
                }
            }
            Term::Arrow(a, b) => {
                out.push((self.symbols.id("→"), 2));
                self.push(a, out);
                self.push(b, out);
            }
            Term::Ascribe(e, _) => self.push(e, out),
            Term::Coe(arrow, x) => {
                out.push((self.symbols.id(arrow), 1));
                self.push(x, out);
            }
            Term::Proj(x, field) => {
                out.push((self.symbols.id(&format!(".{field}")), 1));
                self.push(x, out);
            }
            Term::Pi(..) | Term::Lam(..) | Term::Ex(..) | Term::Anon(_) | Term::DepArrow(..) => {
                out.push((OTHER, 0))
            }
        }
    }
}

/// Just past the subterm of `term` that starts at `at`.
fn skip(term: &[Key], mut at: usize) -> usize {
    let mut open = 1usize;
    while open > 0 && at < term.len() {
        open = open - 1 + term[at].1 as usize;
        at += 1;
    }
    at
}

/// Whether `pattern` matches the subterm of `term` that starts at `at`, each wildcard of the
/// pattern standing for one subterm.
pub fn matches(pattern: &[Key], term: &[Key], at: usize) -> bool {
    let mut j = at;
    for &(k, n) in pattern {
        if j >= term.len() {
            return false;
        }
        if k == STAR {
            j = skip(term, j);
            continue;
        }
        if term[j] != (k, n) {
            return false;
        }
        j += 1;
    }
    true
}

/// The sides of an `=` or `↔`, as ranges of its keys.
fn sides(conclusion: &[Key], eq: u32, iff: u32) -> Option<[(usize, usize); 2]> {
    let &(head, n) = conclusion.first()?;
    if n != 2 || (head != eq && head != iff) {
        return None;
    }
    let mid = skip(conclusion, 1);
    let end = skip(conclusion, mid);
    (end == conclusion.len()).then_some([(1, mid), (mid, end)])
}

/// One theorem the lane can find.
#[derive(Debug, Clone)]
struct Pattern {
    keys: Vec<Key>,
    /// The specificity of the whole conclusion and of each side.
    weight: f64,
    sides: Option<[(usize, usize, f64); 2]>,
}

/// The lane: every theorem's conclusion, indexed by its head and by the heads of its sides.
pub struct Lane {
    symbols: Symbols,
    patterns: Vec<Option<Pattern>>,
    by_head: HashMap<Key, Vec<u32>>,
    by_side: HashMap<Key, Vec<(u32, u8)>>,
    /// How many proofs cite each theorem, to order matches of equal weight.
    cited: Vec<u32>,
    /// Theorems whose statement it read.
    pub read: usize,
}

/// How a theorem matched a goal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// Its conclusion is the goal's, instantiated.
    Closes,
    /// A side of its `=` or `↔` is a subterm of the goal or of a hypothesis, instantiated.
    Rewrites,
}

impl Lane {
    /// Index `statements`, each printed without notation and with full names, and `cited`, how
    /// many proofs cite each.
    pub fn new(statements: &[&str], cited: Vec<u32>) -> Lane {
        let mut symbols = Symbols::default();
        let eq = symbols.id("Eq");
        let iff = symbols.id("Iff");
        let shapes: Vec<Option<Vec<Key>>> = statements
            .iter()
            .map(|s| shape(s, &mut symbols, false).map(|s| s.conclusion))
            .collect();
        let read = shapes.iter().filter(|s| s.is_some()).count();
        // Specificity: the rarer the symbols a pattern names, the more it says.
        let mut df: HashMap<u32, u32> = HashMap::new();
        for keys in shapes.iter().flatten() {
            let mut seen: Vec<u32> = keys.iter().map(|k| k.0).filter(|&k| k > OTHER).collect();
            seen.sort_unstable();
            seen.dedup();
            for k in seen {
                *df.entry(k).or_default() += 1;
            }
        }
        let n = read.max(1) as f64;
        let weigh = |keys: &[Key]| -> f64 {
            keys.iter()
                .filter(|k| k.0 > OTHER)
                .map(|k| (1.0 + n / df.get(&k.0).copied().unwrap_or(1) as f64).ln())
                .sum()
        };
        let mut lane = Lane {
            symbols,
            patterns: Vec::with_capacity(shapes.len()),
            by_head: HashMap::new(),
            by_side: HashMap::new(),
            cited,
            read,
        };
        for (i, keys) in shapes.into_iter().enumerate() {
            let Some(keys) = keys else {
                lane.patterns.push(None);
                continue;
            };
            let head = keys[0];
            if head.0 > OTHER {
                lane.by_head.entry(head).or_default().push(i as u32);
            }
            let sides = sides(&keys, eq, iff).map(|s| s.map(|(a, b)| (a, b, weigh(&keys[a..b]))));
            for (side, &(a, b, _)) in sides.iter().flatten().enumerate() {
                // A side that is one symbol or a variable would match almost anything.
                if b - a >= 2 && keys[a].0 > OTHER {
                    lane.by_side
                        .entry(keys[a])
                        .or_default()
                        .push((i as u32, side as u8));
                }
            }
            lane.patterns.push(Some(Pattern {
                weight: weigh(&keys),
                keys,
                sides,
            }));
        }
        lane
    }

    /// `text` as a goal: its variables fixed.
    pub fn goal(&mut self, text: &str) -> Option<Shape> {
        shape(text, &mut self.symbols, true)
    }

    /// The theorems that match `goal`, best first, at most `limit`, without those `skip` names
    /// by index: a closing match by the specificity of its conclusion, a rewrite by that of its
    /// side, ties by how many proofs cite them.
    pub fn search(
        &self,
        goal: &Shape,
        skip: impl Fn(usize) -> bool,
        limit: usize,
    ) -> Vec<(usize, Fit)> {
        let mut best: HashMap<u32, (f64, Fit)> = HashMap::new();
        let mut offer = |t: u32, score: f64, fit: Fit| {
            let e = best.entry(t).or_insert((score, fit));
            if score > e.0 {
                *e = (score, fit);
            }
        };
        if let Some(head) = goal.conclusion.first() {
            for &t in self.by_head.get(head).into_iter().flatten() {
                let Some(p) = &self.patterns[t as usize] else {
                    continue;
                };
                if matches(&p.keys, &goal.conclusion, 0) {
                    offer(t, p.weight, Fit::Closes);
                }
            }
        }
        for term in std::iter::once(&goal.conclusion).chain(&goal.hypotheses) {
            for at in 0..term.len() {
                for &(t, side) in self.by_side.get(&term[at]).into_iter().flatten() {
                    let Some(p) = &self.patterns[t as usize] else {
                        continue;
                    };
                    let Some(sides) = &p.sides else { continue };
                    let (a, b, w) = sides[side as usize];
                    if matches(&p.keys[a..b], term, at) {
                        offer(t, w, Fit::Rewrites);
                    }
                }
            }
        }
        let mut out: Vec<(u32, f64, Fit)> = best
            .into_iter()
            .filter(|(t, _)| !skip(*t as usize))
            .map(|(t, (s, f))| (t, s, f))
            .collect();
        out.sort_by(|a, b| {
            b.1.total_cmp(&a.1)
                .then(self.cited[b.0 as usize].cmp(&self.cited[a.0 as usize]))
                .then(a.0.cmp(&b.0))
        });
        out.truncate(limit);
        out.into_iter().map(|(t, _, f)| (t as usize, f)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LE_TWO: &str = "∀ {p : Nat}, Nat.Prime p → LE.le 2 p";
    const ADD_COMM: &str =
        "∀ {G : Type u_1} [inst : AddCommMagma G] (a b : G), Eq (HAdd.hAdd a b) (HAdd.hAdd b a)";
    const ADD_ZERO: &str = "∀ {M : Type u_1} [inst : AddZeroClass M] (a : M), Eq (HAdd.hAdd a 0) a";
    const LE_REFL: &str = "∀ {α : Type u_1} [inst : Preorder α] (a : α), LE.le a a";
    const TWO_LE_GOAL: &str = "∀ (q : Nat), Nat.Prime q → LE.le 2 q";
    const SUM_GOAL: &str = "∀ (x y : Nat), LE.le (HAdd.hAdd (HAdd.hAdd x 0) y) (HAdd.hAdd y x)";

    #[test]
    fn a_theorems_variables_are_wildcards_and_a_goals_are_locals() {
        let mut sy = Symbols::default();
        let t = shape(LE_TWO, &mut sy, false).unwrap();
        assert_eq!(t.conclusion.len(), 3);
        assert_eq!(t.conclusion[2], (STAR, 0));
        assert_eq!(t.hypotheses.len(), 2, "{t:?}");
        let g = shape(TWO_LE_GOAL, &mut sy, true).unwrap();
        assert_eq!(g.conclusion[2], (LOCAL, 0));
        assert_eq!(g.conclusion[..2], t.conclusion[..2]);
    }

    #[test]
    fn a_wildcard_matches_one_whole_subterm() {
        let mut sy = Symbols::default();
        let refl = shape(LE_REFL, &mut sy, false).unwrap().conclusion;
        let goal = shape(SUM_GOAL, &mut sy, true).unwrap().conclusion;
        // `a ≤ a` matches `x + 0 + y ≤ y + x` once each `a` may stand for another subterm.
        assert!(matches(&refl, &goal, 0));
        let two = shape(LE_TWO, &mut sy, false).unwrap().conclusion;
        assert!(!matches(&two, &goal, 0));
    }

    #[test]
    fn an_applied_variable_is_one_wildcard() {
        let mut sy = Symbols::default();
        let le = shape(
            "∀ (f : Nat → Nat) (x : Nat), LE.le (f x) (f x)",
            &mut sy,
            false,
        )
        .unwrap()
        .conclusion;
        assert_eq!(le.len(), 3, "{le:?}");
        assert_eq!(le[1..], [(STAR, 0), (STAR, 0)]);
        let goal = shape(
            "∀ (g : Nat → Nat) (y : Nat), LE.le (g (Nat.succ y)) (g y)",
            &mut sy,
            true,
        )
        .unwrap()
        .conclusion;
        assert!(matches(&le, &goal, 0));
        // An `↔` whose side applies a variable is indexed for rewriting, and rewrites.
        let statements = ["∀ (p : Nat → Prop) (n : Nat), Iff (Not (Not (p n))) (p n)"];
        let mut lane = Lane::new(&statements, vec![0]);
        let goal = lane
            .goal("∀ (q : Nat → Prop) (m : Nat), Not (Not (q (Nat.succ m)))")
            .unwrap();
        assert_eq!(lane.search(&goal, |_| false, 10), [(0, Fit::Rewrites)]);
    }

    #[test]
    fn the_lane_finds_closing_theorems_and_rewrites() {
        let statements = [LE_TWO, ADD_COMM, ADD_ZERO, LE_REFL];
        let mut lane = Lane::new(&statements, vec![0, 5, 1, 9]);
        assert_eq!(lane.read, 4);
        let goal = lane.goal(TWO_LE_GOAL).unwrap();
        let hits = lane.search(&goal, |_| false, 10);
        assert_eq!(hits[0], (0, Fit::Closes), "{hits:?}");
        assert!(hits.contains(&(3, Fit::Closes)));
        let goal = lane.goal(SUM_GOAL).unwrap();
        let hits = lane.search(&goal, |_| false, 10);
        // `a + 0 = a` rewrites `x + 0`; `a + b = b + a` rewrites either sum; `a ≤ a` closes it.
        assert!(hits.contains(&(2, Fit::Rewrites)), "{hits:?}");
        assert!(hits.contains(&(1, Fit::Rewrites)), "{hits:?}");
        assert!(hits.contains(&(3, Fit::Closes)), "{hits:?}");
        assert!(!hits.iter().any(|h| h.0 == 0));
        // Those it is told to skip stay out.
        let hits = lane.search(&goal, |t| t == 2, 10);
        assert!(!hits.iter().any(|h| h.0 == 2));
    }
}
