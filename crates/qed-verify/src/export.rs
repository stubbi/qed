//! QED's own reading of a Lean 4 NDJSON export (format 3.x), the trusted half of every verdict.
//!
//! An export is written by a process that loaded untrusted compiled modules, so every byte of it is
//! untrusted. This parser is plain Rust: it checks that every reference points to an entry defined
//! earlier, that no name is declared twice, and it bounds line length and file size. It then gives
//! each expression, constant and statement a structural SHA-256:
//!
//! * `type_sha256`: the hash of a declaration's type, with binder names and binder kinds left out
//!   (they do not change what is stated, and the exporter does not keep binder kinds faithfully),
//!   and universe parameter names, constant names and literals kept;
//! * `closure_sha256`: a Merkle hash of a constant and everything it refers to, transitively. For a
//!   theorem only its statement counts (its proof is irrelevant to what it states); for a definition
//!   its value counts too; an inductive type counts with its constructors and recursors;
//! * `statement_sha256`: what a theorem states, in its environment: its universe parameters, its type
//!   and the closure hashes of the constants its type mentions. Two declarations with the same
//!   statement hash state the same proposition about the same definitions.
//!
//! The axioms of a declaration are the `axiom` declarations reachable from it through types and
//! values, as Lean's `collectAxioms` computes them.
//!
//! A delta export (docs/export-format.md, "The delta export") holds one module's own declarations
//! and an `extern` line for every constant they refer to outside the module: its name, universe
//! parameters and type, and nothing else. Its constants of kind [`Kind::Extern`] have no closure
//! of their own in the export: until [`Export::settle_externs`] gives each the closure hash and
//! axioms QED trusts for that name, the closure hashes of everything that mentions one are
//! placeholders, and no statement hash of it means anything.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Read, Write};

use serde_json::Value;
use sha2::{Digest, Sha256};

pub type Hash = [u8; 32];

pub const STANDARD_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];

/// Bounds on what a parse accepts.
#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct Limits {
    pub max_bytes: u64,
    pub max_line_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_bytes: 16 << 30,
            max_line_bytes: 64 << 20,
        }
    }
}

/// Bounds a delta export's reader adds to [`Limits`]: what a submitter controls beyond the bytes
/// (docs/export-format.md, "The reading").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeltaLimits {
    /// The longest name, spelled as QED spells names. Each name is held whole, so a long chain of
    /// name parts would otherwise cost memory quadratic in the export's size.
    pub max_name_bytes: usize,
    /// The most expression nodes the walks that find each constant's references visit, over all
    /// constants. A walk starts again for each constant, so expressions shared by many
    /// declarations would otherwise cost time quadratic in the export's size.
    pub max_walk: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum ExportError {
    #[error("line {line}: {msg}")]
    Malformed { line: u64, msg: String },
    #[error("the export is larger than {0} bytes")]
    TooLarge(u64),
    #[error("line {0} is longer than the limit")]
    LineTooLong(u64),
    #[error("line {line}: a name is longer than {max} bytes")]
    NameTooLong { line: u64, max: usize },
    #[error("finding what each declaration refers to visits more than {0} expressions")]
    Walk(u64),
    #[error("reading the export: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    pub exporter: String,
    pub exporter_version: String,
    pub format_version: String,
    pub lean_version: String,
    pub lean_githash: String,
    /// The `qed` header of a delta export; `None` for a whole export.
    pub delta: Option<DeltaHeader>,
}

/// The format a delta export names in its `qed.delta` header.
pub const DELTA_FORMAT: &str = "qed.delta-export/v1";

/// What a delta export's first line says about its module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaHeader {
    /// The module whose declarations the export holds, spelled as QED spells names.
    pub module: String,
    /// Its direct imports, in the order its header lists them.
    pub imports: Vec<String>,
}

/// What QED trusts about a constant a delta export names in an `extern` line: its closure hash
/// and the axioms it rests on (docs/export-format.md, "The library name table").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternFacts {
    pub closure: Hash,
    pub axioms: Vec<String>,
    /// Whether its closure mentions `Lean.reduceBool` or `Lean.reduceNat` ([`Export::native`]).
    pub native: bool,
}

/// The constants a kernel evaluates with compiled code when it meets them applied: what
/// `native_decide` rests on before v4.36.
pub const NATIVE_CONSTANTS: [&str; 2] = ["Lean.reduceBool", "Lean.reduceNat"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Axiom,
    Def,
    Thm,
    Opaque,
    Quot,
    Inductive,
    Ctor,
    Rec,
    /// A constant outside the module of a delta export: an `extern` line. Last, so that the other
    /// kinds keep the bytes they are hashed as.
    Extern,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Axiom => "axiom",
            Kind::Def => "def",
            Kind::Thm => "theorem",
            Kind::Opaque => "opaque",
            Kind::Quot => "quot",
            Kind::Inductive => "inductive",
            Kind::Ctor => "constructor",
            Kind::Rec => "recursor",
            Kind::Extern => "extern",
        }
    }
}

/// An expression of the export, by the indices of its parts: what the reference walk and
/// [`crate::pretty`] read. Binder kinds and names are kept for display only; hashes leave them out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Expr {
    BVar(u32),
    /// A level index.
    Sort(u32),
    /// A name index, and an index into [`Export::level_lists`]: the universe arguments.
    Const(u32, u32),
    App(u32, u32),
    /// `lam` or `forallE`: binder kind (0 default, 1 implicit, 2 strict implicit, 3 instance), name,
    /// type and body.
    Binder {
        lam: bool,
        bi: u8,
        name: u32,
        ty: u32,
        body: u32,
    },
    /// Type, value and body; the name is in [`Export::let_names`], to keep this enum small.
    Let(u32, u32, u32),
    /// The structure's name, the field index (from 0), the structure value.
    Proj(u32, u32, u32),
    /// An index into [`Export::literals`].
    NatLit(u32),
    StrLit(u32),
    MData(u32),
}

/// A universe level of the export.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Level {
    Zero,
    Succ(u32),
    Max(u32, u32),
    IMax(u32, u32),
    /// A name index.
    Param(u32),
}

/// The last part of a name, as the export writes it: a string or a number.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum NamePart {
    Anonymous,
    Str(String),
    Num(u64),
}

/// A definition's reducibility hints, as the export writes them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Hints {
    Opaque,
    Abbrev,
    Regular(u64),
}

/// One constant of the export.
#[derive(Debug, Clone)]
pub struct Const {
    pub name: String,
    pub kind: Kind,
    pub level_params: Vec<String>,
    ty: u32,
    value: Option<u32>,
    /// Recursor rule right-hand sides, with their constructor names and field counts.
    rules: Vec<(String, u64, u32)>,
    /// Index of the inductive block this constant belongs to, if any.
    pub block: Option<usize>,
    /// Numbers that identify inductive types, constructors and recursors (params, indices, …).
    shape: Vec<u64>,
    /// For a definition: its safety (`safe`, `partial`, `unsafe`); for others empty.
    pub safety: String,
    pub is_unsafe: bool,
    /// The line of the export the constant is declared on.
    pub line: u64,
    /// The names of `all`, for the kinds that have it (definitions, theorems, opaques, inductive
    /// types and recursors), as the export lists them.
    pub all: Vec<String>,
    /// A definition's reducibility hints, when the export gives them.
    pub hints: Option<Hints>,
}

/// A parsed, hashed export.
pub struct Export {
    pub meta: Meta,
    names: Vec<String>,
    /// Each name's prefix and last part, by name index: what a writer of the export needs.
    name_parts: Vec<(u32, NamePart)>,
    levels: Vec<Level>,
    /// The distinct lists of universe arguments of the export's constants, as level indices.
    level_lists: Vec<Vec<u32>>,
    exprs: Vec<Expr>,
    literals: Vec<String>,
    let_names: HashMap<u32, u32>,
    expr_hash: Vec<Hash>,
    pub consts: Vec<Const>,
    by_name: HashMap<String, usize>,
    blocks: Vec<Vec<usize>>,
    /// SHA-256 of the file and its size.
    pub sha256: String,
    pub bytes: u64,
    analysis: Analysis,
    /// For a delta export: the facts [`Export::settle_externs`] gave its `extern` constants.
    extern_facts: HashMap<usize, ExternFacts>,
    /// Each name's index by its spelling, the first index where two names are spelled alike;
    /// built when first asked.
    name_ids: std::sync::OnceLock<HashMap<String, u32>>,
    /// How many expression nodes the walks for references visited.
    walked: u64,
}

#[derive(Default)]
struct Analysis {
    type_refs: Vec<Vec<usize>>,
    value_refs: Vec<Vec<usize>>,
    closure: Vec<Hash>,
    /// Whether each constant's closure mentions one of [`NATIVE_CONSTANTS`].
    native: Vec<bool>,
    /// Each constant's axioms, as indices into `axiom_names`.
    axioms: Vec<Vec<u32>>,
    /// The names of the axioms: the export's `axiom` declarations, then those the facts of its
    /// `extern` lines name.
    axiom_names: Vec<String>,
}

fn h(parts: &[&[u8]]) -> Hash {
    let mut s = Sha256::new();
    for p in parts {
        s.update(p);
    }
    s.finalize().into()
}

fn lp(bytes: &[u8]) -> Vec<u8> {
    let mut v = (bytes.len() as u64).to_be_bytes().to_vec();
    v.extend_from_slice(bytes);
    v
}

// The hashes of levels and expressions, from the hashes of their parts. The parser and the renaming
// of universe parameters ([`Export::type_hash_as`]) both use these, so they cannot disagree.

fn zero_hash() -> Hash {
    h(&[&[0x10]])
}

fn succ_hash(l: &Hash) -> Hash {
    h(&[&[0x11], l])
}

fn max_hash(is_max: bool, a: &Hash, b: &Hash) -> Hash {
    h(&[&[if is_max { 0x12 } else { 0x13 }], a, b])
}

fn param_hash(name: &str) -> Hash {
    h(&[&[0x14], &lp(name.as_bytes())])
}

fn sort_hash(l: &Hash) -> Hash {
    h(&[&[0x21], l])
}

fn const_hash<'a>(name: &str, levels: impl ExactSizeIterator<Item = &'a Hash>) -> Hash {
    let mut s = Sha256::new();
    s.update([0x22]);
    s.update(lp(name.as_bytes()));
    s.update((levels.len() as u64).to_be_bytes());
    for l in levels {
        s.update(l);
    }
    s.finalize().into()
}

fn app_hash(f: &Hash, a: &Hash) -> Hash {
    h(&[&[0x23], f, a])
}

/// `tag` is 0x24 for `lam`, 0x25 for `forallE`.
fn binder_hash(tag: u8, ty: &Hash, body: &Hash) -> Hash {
    h(&[&[tag], ty, body])
}

fn let_hash(ty: &Hash, value: &Hash, body: &Hash) -> Hash {
    h(&[&[0x26], ty, value, body])
}

fn proj_hash(type_name: &str, field: u64, s: &Hash) -> Hash {
    h(&[&[0x27], &lp(type_name.as_bytes()), &field.to_be_bytes(), s])
}

fn bi_byte(s: &str) -> Option<u8> {
    Some(match s {
        "default" => 0,
        "implicit" => 1,
        "strictImplicit" => 2,
        "instImplicit" => 3,
        _ => return None,
    })
}

struct Parser {
    line: u64,
}

impl Parser {
    fn err<T>(&self, msg: impl Into<String>) -> Result<T, ExportError> {
        Err(ExportError::Malformed {
            line: self.line,
            msg: msg.into(),
        })
    }

    fn u(&self, v: &Value, what: &str) -> Result<u64, ExportError> {
        match v.as_u64() {
            Some(x) => Ok(x),
            None => self.err(format!("{what} is not a non-negative integer")),
        }
    }

    fn idx(&self, v: &Value, len: usize, what: &str) -> Result<u32, ExportError> {
        let x = self.u(v, what)?;
        if (x as usize) < len && x <= u32::MAX as u64 {
            Ok(x as u32)
        } else {
            self.err(format!(
                "{what} {x} refers to an entry not defined before it"
            ))
        }
    }

    fn b(&self, v: &Value, what: &str) -> Result<bool, ExportError> {
        match v.as_bool() {
            Some(x) => Ok(x),
            None => self.err(format!("{what} is not a boolean")),
        }
    }
}

impl Export {
    /// Parse and hash an export read from `r`.
    pub fn parse<R: Read>(r: R, limits: Limits) -> Result<Export, ExportError> {
        Self::parse_with(r, limits, None)
    }

    /// Parse and hash a submitted export, within `delta`'s bounds too.
    pub fn parse_delta<R: Read>(
        r: R,
        limits: Limits,
        delta: DeltaLimits,
    ) -> Result<Export, ExportError> {
        Self::parse_with(r, limits, Some(delta))
    }

    fn parse_with<R: Read>(
        r: R,
        limits: Limits,
        delta_limits: Option<DeltaLimits>,
    ) -> Result<Export, ExportError> {
        let mut e = Self::decode(r, limits, delta_limits)?;
        let budget = delta_limits.map_or(u64::MAX, |d| d.max_walk);
        e.find_refs(budget)?;
        e.hash_closures();
        Ok(e)
    }

    // A stored canonical unit can mention declarations outside its own lines. It has no
    // externs. Only parse_with can return an Export to a caller, after reference analysis.
    fn decode<R: Read>(
        r: R,
        limits: Limits,
        delta_limits: Option<DeltaLimits>,
    ) -> Result<Export, ExportError> {
        let mut reader = BufReader::with_capacity(1 << 20, r);
        let mut file_hash = Sha256::new();
        let mut total: u64 = 0;
        let mut p = Parser { line: 0 };
        let mut names: Vec<String> = vec![String::new()];
        let mut name_parts: Vec<(u32, NamePart)> = vec![(0, NamePart::Anonymous)];
        let mut level_hash: Vec<Hash> = vec![zero_hash()];
        let mut levels: Vec<Level> = vec![Level::Zero];
        let mut level_lists: Vec<Vec<u32>> = Vec::new();
        let mut level_list_index: HashMap<Vec<u32>, u32> = HashMap::new();
        let mut exprs: Vec<Expr> = Vec::new();
        let mut literals: Vec<String> = Vec::new();
        let mut let_names: HashMap<u32, u32> = HashMap::new();
        let mut expr_hash: Vec<Hash> = Vec::new();
        let mut consts: Vec<Const> = Vec::new();
        let mut by_name: HashMap<String, usize> = HashMap::new();
        let mut blocks: Vec<Vec<usize>> = Vec::new();
        let mut meta: Option<Meta> = None;
        // A delta export: `extern` lines are taken, and `mdata` and name parts with `«` or `»`
        // are refused.
        let mut delta = false;
        let mut buf: Vec<u8> = Vec::new();
        loop {
            buf.clear();
            let n = read_line_bounded(&mut reader, &mut buf, limits.max_line_bytes).map_err(
                |e| match e {
                    LineError::TooLong => ExportError::LineTooLong(p.line + 1),
                    LineError::Io(e) => ExportError::Io(e),
                },
            )?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > limits.max_bytes {
                return Err(ExportError::TooLarge(limits.max_bytes));
            }
            file_hash.update(&buf);
            p.line += 1;
            let text = match std::str::from_utf8(&buf) {
                Ok(t) => t.trim_end_matches(['\n', '\r']),
                Err(_) => return p.err("not UTF-8"),
            };
            if text.is_empty() {
                return p.err("empty line");
            }
            let v: Value = match serde_json::from_str(text) {
                Ok(v) => v,
                Err(e) => return p.err(format!("not JSON: {e}")),
            };
            let Value::Object(obj) = &v else {
                return p.err("not a JSON object");
            };
            if p.line == 1 {
                let m = &v["meta"];
                if !m.is_object() {
                    return p.err("the first line is not the meta object");
                }
                meta = Some(Meta {
                    exporter: m["exporter"]["name"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    exporter_version: m["exporter"]["version"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    format_version: m["format"]["version"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    lean_version: m["lean"]["version"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    lean_githash: m["lean"]["githash"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                    delta: match m.get("qed") {
                        None => None,
                        Some(q) => Some(delta_header(&p, q)?),
                    },
                });
                delta = meta.as_ref().is_some_and(|m| m.delta.is_some());
                let fv = meta
                    .as_ref()
                    .map(|m| m.format_version.clone())
                    .unwrap_or_default();
                if !fv.starts_with("3.") {
                    return p.err(format!("export format {fv:?} is not 3.x"));
                }
                continue;
            }
            if let Some(i) = obj.get("in") {
                let i = p.u(i, "name index")?;
                if i as usize != names.len() {
                    return p.err(format!(
                        "name index {i} is not the next one ({})",
                        names.len()
                    ));
                }
                let full = if let Some(s) = obj.get("str") {
                    let pre = p.idx(&s["pre"], names.len(), "name prefix")?;
                    let Some(part) = s["str"].as_str() else {
                        return p.err("name part is not a string");
                    };
                    if delta && part.contains(['«', '»']) {
                        return p.err(format!(
                            "the name part {part:?} has « or », which a delta export may not have"
                        ));
                    }
                    name_parts.push((pre, NamePart::Str(part.to_string())));
                    join_name(&names[pre as usize], &escape_part(part))
                } else if let Some(s) = obj.get("num") {
                    let pre = p.idx(&s["pre"], names.len(), "name prefix")?;
                    let k = p.u(&s["i"], "name number")?;
                    name_parts.push((pre, NamePart::Num(k)));
                    join_name(&names[pre as usize], &k.to_string())
                } else {
                    return p.err("a name entry is neither str nor num");
                };
                if let Some(d) = delta_limits
                    && full.len() > d.max_name_bytes
                {
                    return Err(ExportError::NameTooLong {
                        line: p.line,
                        max: d.max_name_bytes,
                    });
                }
                names.push(full);
                continue;
            }
            if let Some(i) = obj.get("il") {
                let i = p.u(i, "level index")?;
                if i as usize != level_hash.len() {
                    return p.err(format!(
                        "level index {i} is not the next one ({})",
                        level_hash.len()
                    ));
                }
                let n = level_hash.len();
                let (hash, level) = if let Some(x) = obj.get("succ") {
                    let a = p.idx(x, n, "level")?;
                    (succ_hash(&level_hash[a as usize]), Level::Succ(a))
                } else if let Some(x) = obj.get("max").or_else(|| obj.get("imax")) {
                    let is_max = obj.contains_key("max");
                    let (Some(a), Some(b)) = (x.get(0), x.get(1)) else {
                        return p.err("max/imax needs two levels");
                    };
                    let (a, b) = (p.idx(a, n, "level")?, p.idx(b, n, "level")?);
                    let level = if is_max {
                        Level::Max(a, b)
                    } else {
                        Level::IMax(a, b)
                    };
                    (
                        max_hash(is_max, &level_hash[a as usize], &level_hash[b as usize]),
                        level,
                    )
                } else if let Some(x) = obj.get("param") {
                    let nm = p.idx(x, names.len(), "level parameter name")?;
                    (param_hash(&names[nm as usize]), Level::Param(nm))
                } else {
                    return p.err("unknown level entry");
                };
                level_hash.push(hash);
                levels.push(level);
                continue;
            }
            if let Some(i) = obj.get("ie") {
                let i = p.u(i, "expression index")?;
                if i as usize != exprs.len() {
                    return p.err(format!(
                        "expression index {i} is not the next one ({})",
                        exprs.len()
                    ));
                }
                let n = exprs.len();
                let (e, hash) = parse_expr(
                    &p,
                    obj,
                    n,
                    &names,
                    &level_hash,
                    &expr_hash,
                    &mut literals,
                    &mut LevelLists {
                        lists: &mut level_lists,
                        index: &mut level_list_index,
                    },
                )?;
                if delta && matches!(e, Expr::MData(_)) {
                    return p.err("a delta export has no mdata");
                }
                if matches!(e, Expr::Let(..))
                    && let Some(nm) = obj.get("letE").map(|x| &x["name"])
                {
                    let_names.insert(n as u32, p.idx(nm, names.len(), "let name")?);
                }
                exprs.push(e);
                expr_hash.push(hash);
                continue;
            }
            // A declaration.
            let line = p.line;
            let mut new_consts: Vec<Const> = Vec::new();
            let mk = |p: &Parser, d: &Value, kind: Kind| -> Result<Const, ExportError> {
                let name = p.idx(&d["name"], names.len(), "declaration name")?;
                let Some(lps) = d["levelParams"].as_array() else {
                    return p.err("levelParams is not an array");
                };
                let mut level_params = Vec::new();
                for l in lps {
                    level_params
                        .push(names[p.idx(l, names.len(), "level parameter")? as usize].clone());
                }
                let ty = p.idx(&d["type"], exprs.len(), "type")?;
                Ok(Const {
                    name: names[name as usize].clone(),
                    kind,
                    level_params,
                    ty,
                    value: None,
                    rules: vec![],
                    block: None,
                    shape: vec![],
                    safety: String::new(),
                    is_unsafe: false,
                    line,
                    all: match d.get("all").and_then(Value::as_array) {
                        None => vec![],
                        Some(all) => {
                            let mut v = Vec::with_capacity(all.len());
                            for a in all {
                                v.push(names[p.idx(a, names.len(), "all")? as usize].clone());
                            }
                            v
                        }
                    },
                    hints: None,
                })
            };
            if let Some(d) = obj.get("axiom") {
                let mut c = mk(&p, d, Kind::Axiom)?;
                c.is_unsafe = p.b(&d["isUnsafe"], "isUnsafe")?;
                new_consts.push(c);
            } else if let Some(d) = obj.get("def") {
                let mut c = mk(&p, d, Kind::Def)?;
                c.value = Some(p.idx(&d["value"], exprs.len(), "value")?);
                c.safety = d["safety"].as_str().unwrap_or_default().to_string();
                if !matches!(c.safety.as_str(), "safe" | "partial" | "unsafe") {
                    return p.err("unknown definition safety");
                }
                c.is_unsafe = c.safety == "unsafe";
                c.hints = match &d["hints"] {
                    Value::String(h) if h == "opaque" => Some(Hints::Opaque),
                    Value::String(h) if h == "abbrev" => Some(Hints::Abbrev),
                    h => h["regular"].as_u64().map(Hints::Regular),
                };
                if delta && c.hints.is_none() {
                    return p.err("a definition without reducibility hints");
                }
                new_consts.push(c);
            } else if let Some(d) = obj.get("thm") {
                let mut c = mk(&p, d, Kind::Thm)?;
                c.value = Some(p.idx(&d["value"], exprs.len(), "value")?);
                new_consts.push(c);
            } else if let Some(d) = obj.get("opaque") {
                let mut c = mk(&p, d, Kind::Opaque)?;
                c.value = Some(p.idx(&d["value"], exprs.len(), "value")?);
                c.is_unsafe = p.b(&d["isUnsafe"], "isUnsafe")?;
                new_consts.push(c);
            } else if let Some(d) = obj.get("extern") {
                if !delta {
                    return p.err("an extern line outside a delta export");
                }
                new_consts.push(mk(&p, d, Kind::Extern)?);
            } else if let Some(d) = obj.get("quot") {
                let mut c = mk(&p, d, Kind::Quot)?;
                c.shape = vec![match d["kind"].as_str() {
                    Some("type") => 0,
                    Some("ctor") => 1,
                    Some("lift") => 2,
                    Some("ind") => 3,
                    _ => return p.err("unknown quot kind"),
                }];
                new_consts.push(c);
            } else if let Some(d) = obj.get("inductive") {
                let block = blocks.len();
                let empty = vec![];
                for t in d["types"].as_array().unwrap_or(&empty) {
                    let mut c = mk(&p, t, Kind::Inductive)?;
                    c.shape = vec![
                        p.u(&t["numParams"], "numParams")?,
                        p.u(&t["numIndices"], "numIndices")?,
                        p.u(&t["numNested"], "numNested")?,
                        p.b(&t["isRec"], "isRec")? as u64,
                        p.b(&t["isReflexive"], "isReflexive")? as u64,
                    ];
                    c.is_unsafe = p.b(&t["isUnsafe"], "isUnsafe")?;
                    for ctor in t["ctors"].as_array().unwrap_or(&empty) {
                        let n = p.idx(ctor, names.len(), "constructor name")?;
                        c.rules.push((names[n as usize].clone(), 0, 0));
                    }
                    c.block = Some(block);
                    new_consts.push(c);
                }
                for t in d["ctors"].as_array().unwrap_or(&empty) {
                    let mut c = mk(&p, t, Kind::Ctor)?;
                    c.shape = vec![
                        p.u(&t["cidx"], "cidx")?,
                        p.u(&t["numParams"], "numParams")?,
                        p.u(&t["numFields"], "numFields")?,
                    ];
                    c.is_unsafe = p.b(&t["isUnsafe"], "isUnsafe")?;
                    let induct = p.idx(&t["induct"], names.len(), "constructor's type")?;
                    c.rules.push((names[induct as usize].clone(), 0, 0));
                    c.block = Some(block);
                    new_consts.push(c);
                }
                for t in d["recs"].as_array().unwrap_or(&empty) {
                    let mut c = mk(&p, t, Kind::Rec)?;
                    c.shape = vec![
                        p.u(&t["numParams"], "numParams")?,
                        p.u(&t["numIndices"], "numIndices")?,
                        p.u(&t["numMotives"], "numMotives")?,
                        p.u(&t["numMinors"], "numMinors")?,
                        p.b(&t["k"], "k")? as u64,
                    ];
                    c.is_unsafe = p.b(&t["isUnsafe"], "isUnsafe")?;
                    for r in t["rules"].as_array().unwrap_or(&empty) {
                        let ctor = p.idx(&r["ctor"], names.len(), "rule constructor")?;
                        let nf = p.u(&r["nfields"], "nfields")?;
                        let rhs = p.idx(&r["rhs"], exprs.len(), "rule rhs")?;
                        c.rules.push((names[ctor as usize].clone(), nf, rhs));
                    }
                    c.block = Some(block);
                    new_consts.push(c);
                }
                if new_consts.is_empty() {
                    return p.err("an inductive declaration with no types");
                }
                if delta {
                    let mut recs = Vec::new();
                    for t in d["recs"].as_array().unwrap_or(&empty) {
                        recs.push(p.idx(&t["name"], names.len(), "declaration name")?);
                    }
                    if let Err(msg) = block_in_order(&new_consts, &recs, &name_parts) {
                        return p.err(msg);
                    }
                }
                blocks.push(vec![]);
            } else {
                return p.err("unknown entry");
            }
            for c in new_consts {
                if by_name.contains_key(&c.name) {
                    return p.err(format!("{} is declared twice", c.name));
                }
                let i = consts.len();
                if let Some(b) = c.block {
                    blocks[b].push(i);
                }
                by_name.insert(c.name.clone(), i);
                consts.push(c);
            }
        }
        let Some(meta) = meta else {
            return Err(ExportError::Malformed {
                line: 0,
                msg: "empty export".into(),
            });
        };
        let e = Export {
            meta,
            names,
            name_parts,
            levels,
            level_lists,
            exprs,
            literals,
            let_names,
            expr_hash,
            consts,
            by_name,
            blocks,
            sha256: hex::encode(file_hash.finalize()),
            bytes: total,
            analysis: Analysis::default(),
            extern_facts: HashMap::new(),
            name_ids: std::sync::OnceLock::new(),
            walked: 0,
        };
        Ok(e)
    }

    /// Recover binder kinds from a sealed unit. Only theorems and named propositions have a target hash. Never return an unanalyzed export.
    pub(crate) fn registry_target(
        entry: &qed_core::registry_entries::Entry,
        version: &str,
        githash: &str,
    ) -> Result<(String, Option<String>, Kind), String> {
        use crate::{canonical, delta};
        let [constant] = entry.constants.as_slice() else {
            return Err("expected one registry constant".into());
        };
        let x = Self::decode(
            entry.lines.as_bytes(),
            Limits {
                max_bytes: delta::MAX_EXPORT_BYTES,
                max_line_bytes: delta::MAX_LINE_BYTES,
            },
            Some(DeltaLimits {
                max_name_bytes: delta::MAX_NAME_BYTES,
                max_walk: delta::MAX_WALK,
            }),
        )
        .map_err(|e| e.to_string())?;
        let [c] = x.consts.as_slice() else {
            return Err("expected one canonical declaration".into());
        };
        let statement = match (c.kind, constant.kind) {
            (Kind::Thm, qed_core::registry_entries::ConstantKind::Theorem) => Some(
                constant
                    .statement_sha256
                    .clone()
                    .ok_or("missing statement hash")?,
            ),
            (Kind::Def, qed_core::registry_entries::ConstantKind::Definition)
                if c.hints.is_some()
                    && !c.is_unsafe
                    && c.safety == "safe"
                    && crate::analysis::is_prop_sort(&x, c) =>
            {
                // `H : Prop` names a proposition. A solution must prove H, never Prop.
                let closure: Hash = hex::decode(&entry.closure_sha256)
                    .map_err(|_| "invalid entry closure")?
                    .try_into()
                    .map_err(|_| "invalid closure length")?;
                let ty = x.const_expr_hash(&c.name, &c.level_params);
                Some(hx(&Self::resolved_statement(
                    &c.level_params,
                    ty,
                    [(&c.name, closure)],
                )))
            }
            (Kind::Def, qed_core::registry_entries::ConstantKind::Definition)
                if c.hints.is_some() && c.safety == "safe" && !c.is_unsafe =>
            {
                None
            }
            _ => return Err("unsupported registry target".into()),
        };
        if c.name != constant.name
            || c.level_params != entry.levels
            || hx(&x.type_hash(c)) != constant.type_sha256
            || x.value_hash(c).map(|v| hx(&v)) != constant.value_sha256
            || x.max_depth() > delta::MAX_DEPTH
            || canonical::write(&x, &[canonical::Unit::Decl(0)], version, githash).bytes
                != entry.lines.as_bytes()
        {
            return Err("canonical target differs from registry or toolchain".into());
        }
        Ok((x.binder_kinds(0), statement, c.kind))
    }

    /// How many expression nodes the walks for references visited, over all constants.
    pub fn walked(&self) -> u64 {
        self.walked
    }

    pub(crate) fn expr(&self, e: u32) -> &Expr {
        &self.exprs[e as usize]
    }

    pub(crate) fn level(&self, l: u32) -> &Level {
        &self.levels[l as usize]
    }

    pub(crate) fn name_str(&self, n: u32) -> &str {
        &self.names[n as usize]
    }

    /// Name `n`'s prefix and last part.
    pub(crate) fn name_part(&self, n: u32) -> &(u32, NamePart) {
        &self.name_parts[n as usize]
    }

    /// The index of the name spelled `name`, when the export has it: the first, where two names
    /// are spelled alike.
    pub(crate) fn name_index(&self, name: &str) -> Option<u32> {
        let ids = self.name_ids.get_or_init(|| {
            let mut m = HashMap::with_capacity(self.names.len());
            for (k, n) in self.names.iter().enumerate() {
                m.entry(n.clone()).or_insert(k as u32);
            }
            m
        });
        ids.get(name).copied()
    }

    /// The universe arguments of a `const` expression, by the index [`Expr::Const`] holds.
    pub(crate) fn level_list(&self, ls: u32) -> &[u32] {
        &self.level_lists[ls as usize]
    }

    /// Recursor rules and constructor links of constant `i`: `(constructor or type name, fields,
    /// right-hand side)`; see [`Const`].
    pub(crate) fn rules_of(&self, i: usize) -> &[(String, u64, u32)] {
        &self.consts[i].rules
    }

    /// The numbers that make up the shape of an inductive type, a constructor or a recursor.
    pub(crate) fn shape_of(&self, i: usize) -> &[u64] {
        &self.consts[i].shape
    }

    /// The members of inductive block `b`, by constant index, in the order of the export.
    pub(crate) fn block(&self, b: usize) -> &[usize] {
        &self.blocks[b]
    }

    /// The deepest nesting of any expression of the export: a leaf counts 1, and every other
    /// expression one more than its deepest part. Computed in one pass, since every part comes
    /// before the expression that uses it.
    pub fn max_depth(&self) -> u64 {
        let mut depth: Vec<u64> = Vec::with_capacity(self.exprs.len());
        let mut max = 0;
        for e in &self.exprs {
            let d = |x: &u32| depth[*x as usize];
            let mine = 1 + match e {
                Expr::App(a, b) | Expr::Binder { ty: a, body: b, .. } => d(a).max(d(b)),
                Expr::Let(a, b, c) => d(a).max(d(b)).max(d(c)),
                Expr::Proj(_, _, a) | Expr::MData(a) => d(a),
                _ => 0,
            };
            depth.push(mine);
            max = max.max(mine);
        }
        max
    }

    pub(crate) fn let_name(&self, e: u32) -> Option<u32> {
        self.let_names.get(&e).copied()
    }

    pub(crate) fn literal(&self, k: u32) -> &str {
        &self.literals[k as usize]
    }

    /// The root expression of constant `i`'s type.
    pub(crate) fn type_root(&self, i: usize) -> u32 {
        self.consts[i].ty
    }

    /// The root expression of constant `i`'s value, for a definition, theorem or opaque.
    pub(crate) fn value_root(&self, i: usize) -> Option<u32> {
        self.consts[i].value
    }

    /// The type of the constant called `name`, when the export declares it.
    pub(crate) fn const_type_by_name(&self, name: &str) -> Option<u32> {
        self.by_name.get(name).map(|&i| self.consts[i].ty)
    }

    pub fn find(&self, name: &str) -> Option<&Const> {
        self.by_name.get(name).map(|&i| &self.consts[i])
    }

    /// The inductive block of constant `name`, one member a line in block order: kind, name,
    /// type hash, shape and rules. For comparing two exports' blocks when their hashes differ.
    pub fn describe_block(&self, name: &str) -> Option<Vec<String>> {
        let i = self.index_of(name)?;
        let members = match self.consts[i].block {
            Some(b) => self.blocks[b].clone(),
            None => vec![i],
        };
        Some(
            members
                .iter()
                .map(|&m| {
                    let c = &self.consts[m];
                    let rules: Vec<String> = c
                        .rules
                        .iter()
                        .map(|(n, f, rhs)| {
                            format!("{n}/{f}/{}", &hx(&self.expr_hash[*rhs as usize])[..12])
                        })
                        .collect();
                    format!(
                        "{} {} type {} shape {:?} rules [{}] unsafe {} safety {}",
                        c.kind.as_str(),
                        c.name,
                        &hx(&self.expr_hash[c.ty as usize])[..12],
                        c.shape,
                        rules.join(", "),
                        c.is_unsafe,
                        c.safety
                    )
                })
                .collect(),
        )
    }

    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }

    pub fn type_hash(&self, c: &Const) -> Hash {
        self.expr_hash[c.ty as usize]
    }

    pub fn value_hash(&self, c: &Const) -> Option<Hash> {
        c.value.map(|v| self.expr_hash[v as usize])
    }

    fn a(&self) -> &Analysis {
        &self.analysis
    }

    pub fn closure_hash(&self, i: usize) -> Hash {
        self.a().closure[i]
    }

    /// What declaration `i` states (see the module documentation).
    pub fn statement_hash(&self, i: usize) -> Hash {
        let c = &self.consts[i];
        self.statement_hash_of(&c.level_params, self.type_hash(c), &self.a().type_refs[i])
    }

    fn statement_hash_of(&self, lps: &[String], ty: Hash, refs: &[usize]) -> Hash {
        let mut sorted: Vec<&usize> = refs.iter().collect();
        sorted.sort_by(|a, b| self.consts[**a].name.cmp(&self.consts[**b].name));
        Self::resolved_statement(
            lps,
            ty,
            sorted
                .into_iter()
                .map(|&r| (&self.consts[r].name, self.a().closure[r])),
        )
    }

    /// The caller orders resolved declarations by name.
    fn resolved_statement<'a>(
        lps: &[String],
        ty: Hash,
        refs: impl IntoIterator<Item = (&'a String, Hash)>,
    ) -> Hash {
        let mut s = Sha256::new();
        s.update(b"qed-statement/v1");
        s.update((lps.len() as u64).to_be_bytes());
        for l in lps {
            s.update(lp(l.as_bytes()));
        }
        s.update(ty);
        for (name, closure) in refs {
            s.update(lp(name.as_bytes()));
            s.update(closure);
        }
        s.finalize().into()
    }

    /// The hash of declaration `i`'s type with its universe parameters renamed to `to`, position by
    /// position and all at once (ADR 0049). `None` when the two lists differ in length, when either
    /// names a parameter twice, when the type mentions a level parameter the declaration does not
    /// list, or when the lists differ and a name in either is not [`plain_name`]: no renaming makes
    /// those the statement of a declaration with the parameters `to`.
    pub fn type_hash_as(&self, i: usize, to: &[String]) -> Option<Hash> {
        self.expr_hash_as(i, self.consts[i].ty, to)
    }

    /// The hash of expression `root`, a part of declaration `i`, with `i`'s universe parameters
    /// renamed to `to` as [`Export::type_hash_as`] renames them.
    fn expr_hash_as(&self, i: usize, root: u32, to: &[String]) -> Option<Hash> {
        let c = &self.consts[i];
        if c.level_params.len() != to.len() || named_twice(&c.level_params) || named_twice(to) {
            return None;
        }
        if c.level_params != to && !c.level_params.iter().chain(to).all(|n| plain_name(n)) {
            return None;
        }
        let rename: HashMap<&str, &str> = c
            .level_params
            .iter()
            .map(String::as_str)
            .zip(to.iter().map(String::as_str))
            .collect();
        let mut levels: HashMap<u32, Hash> = HashMap::new();
        let mut done: HashMap<u32, Hash> = HashMap::new();
        // Children before parents, without recursion: an untrusted export can nest deeply.
        let mut stack = vec![(root, false)];
        while let Some((e, ready)) = stack.pop() {
            if done.contains_key(&e) {
                continue;
            }
            let expr = self.exprs[e as usize];
            if !ready {
                stack.push((e, true));
                let parts: [Option<u32>; 3] = match expr {
                    Expr::App(a, b) | Expr::Binder { ty: a, body: b, .. } => {
                        [Some(a), Some(b), None]
                    }
                    Expr::Let(a, b, c) => [Some(a), Some(b), Some(c)],
                    Expr::Proj(_, _, s) | Expr::MData(s) => [Some(s), None, None],
                    _ => [None; 3],
                };
                stack.extend(parts.into_iter().flatten().map(|p| (p, false)));
                continue;
            }
            let part = |x: u32| done.get(&x).copied();
            let hash = match expr {
                Expr::BVar(_) | Expr::NatLit(_) | Expr::StrLit(_) => self.expr_hash[e as usize],
                Expr::Sort(l) => sort_hash(&self.level_hash_as(l, &rename, &mut levels)?),
                Expr::Const(n, ls) => {
                    let mut us = Vec::new();
                    for &l in &self.level_lists[ls as usize] {
                        us.push(self.level_hash_as(l, &rename, &mut levels)?);
                    }
                    const_hash(&self.names[n as usize], us.iter())
                }
                Expr::App(f, a) => app_hash(&part(f)?, &part(a)?),
                Expr::Binder { lam, ty, body, .. } => {
                    binder_hash(if lam { 0x24 } else { 0x25 }, &part(ty)?, &part(body)?)
                }
                Expr::Let(t, v, b) => let_hash(&part(t)?, &part(v)?, &part(b)?),
                Expr::Proj(t, field, s) => {
                    proj_hash(&self.names[t as usize], u64::from(field), &part(s)?)
                }
                Expr::MData(x) => part(x)?,
            };
            done.insert(e, hash);
        }
        done.get(&root).copied()
    }

    /// The hash of level `l` with its parameters renamed by `rename`; `None` when it mentions a
    /// parameter `rename` does not have.
    fn level_hash_as(
        &self,
        l: u32,
        rename: &HashMap<&str, &str>,
        done: &mut HashMap<u32, Hash>,
    ) -> Option<Hash> {
        let mut stack = vec![(l, false)];
        while let Some((x, ready)) = stack.pop() {
            if done.contains_key(&x) {
                continue;
            }
            let level = self.levels[x as usize];
            if !ready {
                stack.push((x, true));
                match level {
                    Level::Succ(a) => stack.push((a, false)),
                    Level::Max(a, b) | Level::IMax(a, b) => stack.extend([(a, false), (b, false)]),
                    Level::Zero | Level::Param(_) => {}
                }
                continue;
            }
            let hash = match level {
                Level::Zero => zero_hash(),
                Level::Succ(a) => succ_hash(done.get(&a)?),
                Level::Max(a, b) => max_hash(true, done.get(&a)?, done.get(&b)?),
                Level::IMax(a, b) => max_hash(false, done.get(&a)?, done.get(&b)?),
                Level::Param(n) => param_hash(rename.get(self.names[n as usize].as_str())?),
            };
            done.insert(x, hash);
        }
        done.get(&l).copied()
    }

    /// What declaration `i` states with its universe parameters renamed to `to`
    /// ([`Export::type_hash_as`]).
    pub fn statement_hash_as(&self, i: usize, to: &[String]) -> Option<Hash> {
        let ty = self.type_hash_as(i, to)?;
        Some(self.statement_hash_of(to, ty, &self.a().type_refs[i]))
    }

    /// For a theorem `i` whose type is `Not t`: what `t` states with `i`'s universe parameters
    /// renamed to `to`, as [`Export::statement_hash_as`] computes it for a type. `None` when the
    /// type is not `Not` applied to one argument, or the renaming does not apply.
    pub fn negated_statement_hash_as(&self, i: usize, to: &[String]) -> Option<Hash> {
        let Expr::App(f, t) = self.exprs[self.consts[i].ty as usize] else {
            return None;
        };
        let Expr::Const(n, ls) = self.exprs[f as usize] else {
            return None;
        };
        if self.names[n as usize] != "Not" || !self.level_lists[ls as usize].is_empty() {
            return None;
        }
        let hash = self.expr_hash_as(i, t, to)?;
        let refs = self
            .collect_refs(&[t], self.consts[i].block, i, &mut u64::MAX.clone())
            .ok()??;
        Some(self.statement_hash_of(to, hash, &refs))
    }

    /// The lines of the declarations that rest on an axiom outside `permitted`, and how many
    /// declarations that is. Such a declaration's dependents rest on it too, and an inductive block
    /// shares its axioms, so leaving out these lines ([`copy_without_lines`]) leaves a closed
    /// export. Name, level and expression lines all stay.
    pub fn resting_outside(&self, permitted: &[&str]) -> (BTreeSet<u64>, usize) {
        let a = self.a();
        let mut lines: BTreeSet<u64> = BTreeSet::new();
        let mut declarations = 0;
        for (i, c) in self.consts.iter().enumerate() {
            if a.axioms[i]
                .iter()
                .any(|&j| !permitted.contains(&a.axiom_names[j as usize].as_str()))
            {
                lines.insert(c.line);
                declarations += 1;
            }
        }
        (lines, declarations)
    }

    /// The lines of the unsafe and the partial declarations, with how many of each. No kernel
    /// checks them: Lean's checker and lean4lean skip them on replay, nanoda panics on them, and
    /// con-leche and con-ron decline them. Lean adds a partial `f._unsafe_rec` for every recursive
    /// definition, so almost every project has some. Lean's kernel refuses a safe declaration that
    /// mentions one, so leaving them out leaves a closed export; that is checked here, not assumed,
    /// and an export where a kept declaration mentions one is an error.
    pub fn unchecked(&self) -> Result<(BTreeSet<u64>, usize, usize), String> {
        let a = self.a();
        // An inductive block is one line and goes as a whole; Lean marks all its members alike.
        for block in &self.blocks {
            let flagged = |i: &&usize| Self::flagged(&self.consts[**i]);
            if block.iter().any(|i| flagged(&i)) && !block.iter().all(|i| flagged(&i)) {
                return Err(format!(
                    "the inductive block of {} marks some members unsafe and not others",
                    self.consts[block[0]].name
                ));
            }
        }
        let out = |c: &Const| Self::flagged(c);
        let (mut lines, mut unsafe_, mut partial) = (BTreeSet::new(), 0, 0);
        for c in self.consts.iter().filter(|c| out(c)) {
            lines.insert(c.line);
            if c.is_unsafe {
                unsafe_ += 1;
            } else {
                partial += 1;
            }
        }
        for (i, c) in self.consts.iter().enumerate().filter(|(_, c)| !out(c)) {
            if let Some(&j) = a.type_refs[i]
                .iter()
                .chain(&a.value_refs[i])
                .find(|&&j| out(&self.consts[j]))
            {
                return Err(format!(
                    "{} is safe but mentions {}, which is {}; Lean's kernel refuses that",
                    c.name,
                    self.consts[j].name,
                    if self.consts[j].is_unsafe {
                        "unsafe"
                    } else {
                        "partial"
                    }
                ));
            }
        }
        Ok((lines, unsafe_, partial))
    }

    /// True for a declaration no kernel checks: one marked unsafe or partial, or a member of an
    /// inductive block with such a member. [`Export::unchecked`] leaves these out of what the
    /// kernels see, and the analysis never lists them.
    pub fn is_unchecked(&self, i: usize) -> bool {
        let c = &self.consts[i];
        Self::flagged(c)
            || c.block.is_some_and(|b| {
                self.blocks[b]
                    .iter()
                    .any(|&j| Self::flagged(&self.consts[j]))
            })
    }

    fn flagged(c: &Const) -> bool {
        c.is_unsafe || c.safety == "partial"
    }

    /// Whether constant `i`'s closure mentions one of [`NATIVE_CONSTANTS`], which a kernel
    /// evaluates with compiled code: in its own type or value, or through a constant it mentions.
    pub fn native(&self, i: usize) -> bool {
        self.a().native[i]
    }

    /// The axioms declaration `i` depends on, sorted by name.
    pub fn axioms(&self, i: usize) -> Vec<String> {
        let a = self.a();
        let mut v: Vec<String> = a.axioms[i]
            .iter()
            .map(|&j| a.axiom_names[j as usize].clone())
            .collect();
        v.sort();
        v
    }

    /// Constants the type and value of `i` mention directly, sorted by name.
    pub fn uses(&self, i: usize) -> Vec<String> {
        let a = self.a();
        let set: BTreeSet<String> = a.type_refs[i]
            .iter()
            .chain(a.value_refs[i].iter())
            .map(|&j| self.consts[j].name.clone())
            .collect();
        set.into_iter().collect()
    }

    /// Whether the statement of `i` has a hole: its type mentions `sorryAx`, or a constant that
    /// rests on it, so that even an argument Lean prints hidden counts.
    pub fn statement_rests_on_sorry(&self, i: usize) -> bool {
        let a = self.a();
        a.type_refs[i].iter().any(|&j| {
            self.consts[j].name == "sorryAx"
                || a.axioms[j]
                    .iter()
                    .any(|&k| a.axiom_names[k as usize] == "sorryAx")
        })
    }

    /// Whether the value of `i` mentions `sorryAx` itself: its own proof has a `sorry`, as opposed
    /// to resting on another declaration's.
    pub fn proof_mentions_sorry(&self, i: usize) -> bool {
        self.a().value_refs[i]
            .iter()
            .any(|&j| self.consts[j].name == "sorryAx")
    }

    /// Constants the type and value of `i` refer to directly, by index.
    pub fn refs(&self, i: usize) -> impl Iterator<Item = usize> + '_ {
        let a = self.a();
        a.type_refs[i].iter().chain(a.value_refs[i].iter()).copied()
    }

    /// Constants the type of `i` mentions directly.
    pub fn uses_in_type(&self, i: usize) -> Vec<usize> {
        self.a().type_refs[i].clone()
    }

    /// Hash of `Not t` as the export would write it, for disproofs.
    pub fn not_of(&self, ty: Hash) -> Hash {
        app_hash(&const_hash("Not", std::iter::empty()), &ty)
    }

    /// Hash of the constant `name` applied to its own universe parameters, as a statement `Hj` names it.
    pub fn const_expr_hash(&self, name: &str, lps: &[String]) -> Hash {
        let levels: Vec<Hash> = lps.iter().map(|l| param_hash(l)).collect();
        const_hash(name, levels.iter())
    }

    /// The constants the expressions `roots` mention, outside constant `me` and its block. Each
    /// expression node visited costs one of `budget`; `Ok(None)` when it runs out.
    fn collect_refs(
        &self,
        roots: &[u32],
        self_block: Option<usize>,
        me: usize,
        budget: &mut u64,
    ) -> Result<Option<Vec<usize>>, String> {
        let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut stack: Vec<u32> = roots.to_vec();
        let mut out: BTreeSet<usize> = BTreeSet::new();
        while let Some(e) = stack.pop() {
            if !seen.insert(e) {
                continue;
            }
            if *budget == 0 {
                return Ok(None);
            }
            *budget -= 1;
            match &self.exprs[e as usize] {
                Expr::BVar(_) | Expr::Sort(_) | Expr::NatLit(_) | Expr::StrLit(_) => {}
                Expr::Const(n, _) => {
                    let name = &self.names[*n as usize];
                    let Some(&j) = self.by_name.get(name) else {
                        return Err(format!(
                            "{} refers to {name}, which the export does not declare",
                            self.consts[me].name
                        ));
                    };
                    if j != me && (self_block.is_none() || self.consts[j].block != self_block) {
                        out.insert(j);
                    }
                }
                Expr::App(a, b) | Expr::Binder { ty: a, body: b, .. } => {
                    stack.push(*a);
                    stack.push(*b);
                }
                Expr::Let(a, b, c) => {
                    stack.push(*a);
                    stack.push(*b);
                    stack.push(*c);
                }
                Expr::Proj(t, _, s) => {
                    let name = &self.names[*t as usize];
                    let Some(&j) = self.by_name.get(name) else {
                        return Err(format!(
                            "{} projects from {name}, which the export does not declare",
                            self.consts[me].name
                        ));
                    };
                    if j != me && (self_block.is_none() || self.consts[j].block != self_block) {
                        out.insert(j);
                    }
                    stack.push(*s);
                }
                Expr::MData(x) => stack.push(*x),
            }
        }
        Ok(Some(out.into_iter().collect()))
    }

    /// Find what each constant's type and value mention, visiting at most `budget` expression
    /// nodes in all. The references do not change when [`Export::settle_externs`] gives the
    /// `extern` constants their facts, so this runs once.
    fn find_refs(&mut self, budget: u64) -> Result<(), ExportError> {
        let malformed = |msg| ExportError::Malformed { line: 0, msg };
        let n = self.consts.len();
        let mut left = budget;
        let mut type_refs = Vec::with_capacity(n);
        let mut value_refs = Vec::with_capacity(n);
        for i in 0..n {
            let c = &self.consts[i];
            if c.kind == Kind::Extern {
                // What an extern constant rests on is in its facts, not in the export.
                type_refs.push(vec![]);
                value_refs.push(vec![]);
                continue;
            }
            let Some(t) = self
                .collect_refs(&[c.ty], c.block, i, &mut left)
                .map_err(malformed)?
            else {
                return Err(ExportError::Walk(budget));
            };
            type_refs.push(t);
            let mut vroots: Vec<u32> = c.value.into_iter().collect();
            if c.kind == Kind::Rec {
                vroots.extend(c.rules.iter().map(|r| r.2));
            }
            let Some(v) = self
                .collect_refs(&vroots, c.block, i, &mut left)
                .map_err(malformed)?
            else {
                return Err(ExportError::Walk(budget));
            };
            value_refs.push(v);
            // Constructor-of and type-of links inside a block are by name; check they exist.
            for (nm, _, _) in &c.rules {
                if !self.by_name.contains_key(nm) {
                    return Err(malformed(format!(
                        "{} names {nm}, which the export does not declare",
                        c.name
                    )));
                }
            }
        }
        self.walked = budget - left;
        self.analysis.type_refs = type_refs;
        self.analysis.value_refs = value_refs;
        Ok(())
    }

    /// Hash every constant's closure and gather its axioms, from the references [`find_refs`]
    /// found and the facts of the `extern` constants.
    fn hash_closures(&mut self) {
        let n = self.consts.len();
        let type_refs = std::mem::take(&mut self.analysis.type_refs);
        let value_refs = std::mem::take(&mut self.analysis.value_refs);
        // Nodes: an inductive block is one node; every other constant is its own node.
        let nnodes = n + self.blocks.len();
        let node_of = |i: usize| self.consts[i].block.map(|b| n + b).unwrap_or(i);
        let mut members: Vec<Vec<usize>> = vec![vec![]; nnodes];
        for i in 0..n {
            members[node_of(i)].push(i);
        }
        let mut adj: Vec<Vec<usize>> = vec![vec![]; nnodes];
        for (node, ms) in members.iter().enumerate() {
            let mut out: BTreeSet<usize> = BTreeSet::new();
            for &i in ms {
                for &r in type_refs[i].iter().chain(value_refs[i].iter()) {
                    out.insert(node_of(r));
                }
            }
            adj[node] = out.into_iter().collect();
        }
        // Strongly connected components (Tarjan, iterative), emitted dependencies first. Only
        // `partial` and `unsafe` definitions refer to each other in a cycle; the kernels judge them.
        let sccs = tarjan(&adj, &members);
        let mut closure: Vec<Hash> = vec![[0; 32]; n];
        let mut node_axioms: Vec<BTreeSet<u32>> = vec![BTreeSet::new(); nnodes];
        let mut axioms: Vec<Vec<u32>> = vec![vec![]; n];
        // Each axiom's index in `axiom_names`: the export's own axioms, then those of extern facts.
        let mut axiom_names: Vec<String> = Vec::new();
        let mut axiom_index: HashMap<String, u32> = HashMap::new();
        let mut intern = |name: &str| -> u32 {
            if let Some(&k) = axiom_index.get(name) {
                return k;
            }
            let k = axiom_names.len() as u32;
            axiom_names.push(name.to_string());
            axiom_index.insert(name.to_string(), k);
            k
        };
        let mut own_axioms: Vec<Vec<u32>> = vec![vec![]; n];
        for (i, c) in self.consts.iter().enumerate() {
            if c.kind == Kind::Axiom {
                own_axioms[i].push(intern(&c.name));
            }
        }
        for (&i, facts) in &self.extern_facts {
            own_axioms[i] = facts.axioms.iter().map(|a| intern(a)).collect();
        }
        let own_native: Vec<bool> = (0..n)
            .map(|i| match self.extern_facts.get(&i) {
                Some(f) => f.native,
                None => NATIVE_CONSTANTS.contains(&self.consts[i].name.as_str()),
            })
            .collect();
        let mut node_native: Vec<bool> = vec![false; nnodes];
        let mut native: Vec<bool> = vec![false; n];
        let mut comp_of: Vec<usize> = vec![usize::MAX; nnodes];
        for (k, scc) in sccs.iter().enumerate() {
            for &node in scc {
                comp_of[node] = k;
            }
        }
        for (k, scc) in sccs.iter().enumerate() {
            let inside: BTreeSet<usize> = scc
                .iter()
                .flat_map(|&nd| members[nd].iter().copied())
                .collect();
            let mut ax: BTreeSet<u32> = BTreeSet::new();
            let mut nat = false;
            for &node in scc {
                for &i in &members[node] {
                    ax.extend(own_axioms[i].iter().copied());
                    nat |= own_native[i];
                }
                for &r in &adj[node] {
                    if comp_of[r] != k {
                        ax.extend(node_axioms[r].iter().copied());
                        nat |= node_native[r];
                    }
                }
            }
            for &node in scc {
                node_native[node] = nat;
                for &i in &members[node] {
                    native[i] = nat;
                }
            }
            let mut sorted: Vec<usize> = scc.clone();
            sorted.sort_by(|a, b| {
                self.consts[members[*a][0]]
                    .name
                    .cmp(&self.consts[members[*b][0]].name)
            });
            let hashes: Vec<Hash> = sorted
                .iter()
                .map(|&node| {
                    self.node_hash(
                        node,
                        n,
                        &members[node],
                        &type_refs,
                        &value_refs,
                        &closure,
                        &inside,
                    )
                })
                .collect();
            let cyclic = scc.len() > 1 || adj[scc[0]].contains(&scc[0]);
            let scc_hash = if cyclic {
                let mut s = Sha256::new();
                s.update(b"c-scc");
                for hsh in &hashes {
                    s.update(hsh);
                }
                Some(<Hash>::from(s.finalize()))
            } else {
                None
            };
            for (node, hsh) in sorted.iter().zip(hashes.iter()) {
                for &i in &members[*node] {
                    if self.consts[i].kind == Kind::Extern {
                        // A leaf: its closure is the one QED trusts for its name, or, until the
                        // facts are in, a placeholder that no trusted closure equals.
                        closure[i] = match self.extern_facts.get(&i) {
                            Some(f) => f.closure,
                            None => {
                                h(&[b"c-extern-unsettled", &lp(self.consts[i].name.as_bytes())])
                            }
                        };
                        axioms[i] = ax.iter().copied().collect();
                        continue;
                    }
                    let base = match scc_hash {
                        Some(sh) => h(&[b"c-scc-member", &lp(self.consts[i].name.as_bytes()), &sh]),
                        None => *hsh,
                    };
                    closure[i] = if self.consts[i].block.is_some() {
                        h(&[b"c-ind-member", &lp(self.consts[i].name.as_bytes()), &base])
                    } else {
                        base
                    };
                    axioms[i] = ax.iter().copied().collect();
                }
            }
            for &node in scc {
                node_axioms[node] = ax.clone();
            }
        }
        self.analysis = Analysis {
            type_refs,
            value_refs,
            closure,
            native,
            axioms,
            axiom_names,
        };
    }

    /// Whether this is a delta export (its first line has the `qed` header).
    pub fn is_delta(&self) -> bool {
        self.meta.delta.is_some()
    }

    /// The constants of the export's `extern` lines, by index.
    pub fn externs(&self) -> impl Iterator<Item = usize> + '_ {
        (0..self.consts.len()).filter(|&i| self.consts[i].kind == Kind::Extern)
    }

    /// Give every `extern` constant of a delta export the closure hash and axioms QED trusts for
    /// its name, and hash the export again with them. `facts` gives them by name; a name it does
    /// not have is an error, and so is an export that is not a delta export.
    pub fn settle_externs(
        &mut self,
        mut facts: impl FnMut(&Const) -> Option<ExternFacts>,
    ) -> Result<(), String> {
        if !self.is_delta() {
            return Err("only a delta export has extern constants".into());
        }
        let mut settled = HashMap::new();
        for i in self.externs() {
            let Some(f) = facts(&self.consts[i]) else {
                return Err(format!("nothing is known of {}", self.consts[i].name));
            };
            settled.insert(i, f);
        }
        self.extern_facts = settled;
        self.hash_closures();
        Ok(())
    }

    /// Whether every `extern` constant has its facts (always true of a whole export).
    pub fn is_settled(&self) -> bool {
        self.externs().all(|i| self.extern_facts.contains_key(&i))
    }

    /// The binder kinds of the leading `∀`s of constant `i`'s type, one digit each: `0` default,
    /// `1` implicit, `2` strict implicit, `3` instance implicit. A delta export shares expressions
    /// only where binder kinds agree, so there these are the declaration's own; in a whole export
    /// they can be another declaration's (module documentation of [`crate::pretty`]).
    pub fn binder_kinds(&self, i: usize) -> String {
        let mut out = String::new();
        let mut e = self.consts[i].ty;
        loop {
            match self.exprs[e as usize] {
                Expr::Binder {
                    lam: false,
                    bi,
                    body,
                    ..
                } => {
                    out.push(char::from(b'0' + bi));
                    e = body;
                }
                Expr::MData(x) => e = x,
                _ => return out,
            }
        }
    }

    /// A declaration's own content: kind, name, universe parameters, type, value (not a theorem's
    /// proof), and an inductive block's shape, constructors and recursor rules, with the constants
    /// it mentions by name only. Unlike [`Export::closure_hash`] it does not follow references.
    pub fn local_hash(&self, i: usize) -> Hash {
        let n = self.consts.len();
        let members: Vec<usize> = match self.consts[i].block {
            Some(b) => self.blocks[b].clone(),
            None => vec![i],
        };
        let node = self.consts[i].block.map(|b| n + b).unwrap_or(i);
        let empty: Vec<Vec<usize>> = vec![vec![]; n];
        let none = BTreeSet::new();
        let base = self.node_hash(node, n, &members, &empty, &empty, &[], &none);
        h(&[b"local", &lp(self.consts[i].name.as_bytes()), &base])
    }

    #[allow(clippy::too_many_arguments)]
    fn node_hash(
        &self,
        node: usize,
        n: usize,
        members: &[usize],
        type_refs: &[Vec<usize>],
        value_refs: &[Vec<usize>],
        closure: &[Hash],
        inside: &BTreeSet<usize>,
    ) -> Hash {
        let mut s = Sha256::new();
        let mut ext: BTreeMap<String, Hash> = BTreeMap::new();
        let block = node >= n;
        s.update(if block {
            b"c-ind".as_slice()
        } else {
            b"c-decl".as_slice()
        });
        for &i in members {
            let c = &self.consts[i];
            s.update([c.kind as u8]);
            s.update(lp(c.name.as_bytes()));
            s.update((c.level_params.len() as u64).to_be_bytes());
            for l in &c.level_params {
                s.update(lp(l.as_bytes()));
            }
            s.update(self.expr_hash[c.ty as usize]);
            s.update([c.is_unsafe as u8]);
            s.update(lp(c.safety.as_bytes()));
            for x in &c.shape {
                s.update(x.to_be_bytes());
            }
            for (nm, nf, rhs) in &c.rules {
                s.update(lp(nm.as_bytes()));
                s.update(nf.to_be_bytes());
                if c.kind == Kind::Rec {
                    s.update(self.expr_hash[*rhs as usize]);
                }
            }
            // A theorem's proof does not change what it states; everything else's value does.
            let count_value = c.kind != Kind::Thm;
            if count_value && let Some(v) = c.value {
                s.update(self.expr_hash[v as usize]);
            }
            let refh = |r: usize| {
                if inside.contains(&r) {
                    h(&[b"c-scc-internal"])
                } else {
                    closure[r]
                }
            };
            for &r in &type_refs[i] {
                ext.insert(self.consts[r].name.clone(), refh(r));
            }
            if count_value {
                for &r in &value_refs[i] {
                    ext.insert(self.consts[r].name.clone(), refh(r));
                }
            }
        }
        for (name, hash) in ext {
            s.update(lp(name.as_bytes()));
            s.update(hash);
        }
        s.finalize().into()
    }

    pub fn names_count(&self) -> usize {
        self.names.len()
    }

    pub fn exprs_count(&self) -> usize {
        self.exprs.len()
    }

    pub fn levels_count(&self) -> usize {
        self.levels.len()
    }

    /// The local hash of every constant, by name, for a reference file.
    pub fn local_table(&self) -> BTreeMap<String, String> {
        (0..self.consts.len())
            .map(|i| (self.consts[i].name.clone(), hex::encode(self.local_hash(i))))
            .collect()
    }
}

/// Strongly connected components of the nodes that have members, dependencies first.
fn tarjan(adj: &[Vec<usize>], members: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = adj.len();
    let mut index = vec![usize::MAX; n];
    let mut low = vec![0usize; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut out: Vec<Vec<usize>> = Vec::new();
    let mut next = 0usize;
    for root in 0..n {
        if index[root] != usize::MAX || members[root].is_empty() {
            continue;
        }
        let mut call: Vec<(usize, usize)> = vec![(root, 0)];
        index[root] = next;
        low[root] = next;
        next += 1;
        stack.push(root);
        on_stack[root] = true;
        while let Some(&mut (v, ref mut pos)) = call.last_mut() {
            if *pos < adj[v].len() {
                let w = adj[v][*pos];
                *pos += 1;
                if index[w] == usize::MAX {
                    index[w] = next;
                    low[w] = next;
                    next += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    call.push((w, 0));
                } else if on_stack[w] {
                    low[v] = low[v].min(index[w]);
                }
            } else {
                call.pop();
                if let Some(&(u, _)) = call.last() {
                    low[u] = low[u].min(low[v]);
                }
                if low[v] == index[v] {
                    let mut comp = Vec::new();
                    while let Some(w) = stack.pop() {
                        on_stack[w] = false;
                        comp.push(w);
                        if w == v {
                            break;
                        }
                    }
                    out.push(comp);
                }
            }
        }
    }
    out
}

/// The distinct lists of universe arguments, interned while parsing.
struct LevelLists<'a> {
    lists: &'a mut Vec<Vec<u32>>,
    index: &'a mut HashMap<Vec<u32>, u32>,
}

impl LevelLists<'_> {
    fn intern(&mut self, us: Vec<u32>) -> u32 {
        if let Some(&i) = self.index.get(&us) {
            return i;
        }
        let i = self.lists.len() as u32;
        self.lists.push(us.clone());
        self.index.insert(us, i);
        i
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_expr(
    p: &Parser,
    obj: &serde_json::Map<String, Value>,
    n: usize,
    names: &[String],
    level_hash: &[Hash],
    expr_hash: &[Hash],
    literals: &mut Vec<String>,
    level_lists: &mut LevelLists<'_>,
) -> Result<(Expr, Hash), ExportError> {
    let name_at =
        |v: &Value, what: &str| -> Result<u32, ExportError> { p.idx(v, names.len(), what) };
    if let Some(x) = obj.get("bvar") {
        let k = p.u(x, "bvar")?;
        let Ok(i) = u32::try_from(k) else {
            return p.err("bvar index too large");
        };
        return Ok((Expr::BVar(i), h(&[&[0x20], &k.to_be_bytes()])));
    }
    if let Some(x) = obj.get("sort") {
        let l = p.idx(x, level_hash.len(), "sort level")?;
        return Ok((Expr::Sort(l), sort_hash(&level_hash[l as usize])));
    }
    if let Some(x) = obj.get("const") {
        let nm = name_at(&x["name"], "constant name")?;
        let Some(us) = x["us"].as_array() else {
            return p.err("const us is not an array");
        };
        let mut ls = Vec::with_capacity(us.len());
        for u in us {
            ls.push(p.idx(u, level_hash.len(), "universe")?);
        }
        let hash = const_hash(
            &names[nm as usize],
            ls.iter().map(|&l| &level_hash[l as usize]),
        );
        return Ok((Expr::Const(nm, level_lists.intern(ls)), hash));
    }
    if let Some(x) = obj.get("app") {
        let f = p.idx(&x["fn"], n, "app fn")?;
        let a = p.idx(&x["arg"], n, "app arg")?;
        return Ok((
            Expr::App(f, a),
            app_hash(&expr_hash[f as usize], &expr_hash[a as usize]),
        ));
    }
    for (key, tag) in [("lam", 0x24u8), ("forallE", 0x25u8)] {
        if let Some(x) = obj.get(key) {
            let name = name_at(&x["name"], "binder name")?;
            let ty = p.idx(&x["type"], n, "binder type")?;
            let body = p.idx(&x["body"], n, "binder body")?;
            // The binder kind is checked but not hashed: the exporter shares expressions up to
            // `Expr.eqv`, which ignores binder kinds, so the kind an export shows for a binder
            // depends on the order declarations were written in (measured). The kernel ignores it too.
            let Some(bi) = x["binderInfo"].as_str().and_then(bi_byte) else {
                return p.err("unknown binderInfo");
            };
            let hash = binder_hash(tag, &expr_hash[ty as usize], &expr_hash[body as usize]);
            let e = Expr::Binder {
                lam: key == "lam",
                bi,
                name,
                ty,
                body,
            };
            return Ok((e, hash));
        }
    }
    if let Some(x) = obj.get("letE") {
        name_at(&x["name"], "let name")?;
        let ty = p.idx(&x["type"], n, "let type")?;
        let v = p.idx(&x["value"], n, "let value")?;
        let b = p.idx(&x["body"], n, "let body")?;
        let hash = let_hash(
            &expr_hash[ty as usize],
            &expr_hash[v as usize],
            &expr_hash[b as usize],
        );
        return Ok((Expr::Let(ty, v, b), hash));
    }
    if let Some(x) = obj.get("proj") {
        let t = name_at(&x["typeName"], "projection type")?;
        let i = p.u(&x["idx"], "projection index")?;
        let Ok(field) = u32::try_from(i) else {
            return p.err("projection index too large");
        };
        let s = p.idx(&x["struct"], n, "projection struct")?;
        let hash = proj_hash(&names[t as usize], i, &expr_hash[s as usize]);
        return Ok((Expr::Proj(t, field, s), hash));
    }
    if let Some(x) = obj.get("natVal") {
        let Some(s) = x.as_str() else {
            return p.err("natVal is not a string");
        };
        if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return p.err("natVal is not a decimal numeral");
        }
        let norm = s.trim_start_matches('0');
        let norm = if norm.is_empty() { "0" } else { norm };
        literals.push(norm.to_string());
        let k = (literals.len() - 1) as u32;
        return Ok((Expr::NatLit(k), h(&[&[0x28], &lp(norm.as_bytes())])));
    }
    if let Some(x) = obj.get("strVal") {
        let Some(s) = x.as_str() else {
            return p.err("strVal is not a string");
        };
        literals.push(s.to_string());
        let k = (literals.len() - 1) as u32;
        return Ok((Expr::StrLit(k), h(&[&[0x29], &lp(s.as_bytes())])));
    }
    if let Some(x) = obj.get("mdata") {
        let e = p.idx(&x["expr"], n, "mdata expr")?;
        return Ok((Expr::MData(e), expr_hash[e as usize]));
    }
    p.err("unknown expression entry")
}

/// The `qed` object of a delta export's first line.
fn delta_header(p: &Parser, q: &Value) -> Result<DeltaHeader, ExportError> {
    if q["delta"].as_str() != Some(DELTA_FORMAT) {
        return p.err(format!(
            "the qed header names {}, not {DELTA_FORMAT}",
            q["delta"]
        ));
    }
    let name = |v: &Value, what: &str| -> Result<String, ExportError> {
        let parts = v.as_array().map(Vec::as_slice).unwrap_or_default();
        let quoted = parts
            .iter()
            .any(|x| x.as_str().is_some_and(|s| s.contains(['«', '»'])));
        match name_from_parts(parts) {
            Some(n) if !quoted => Ok(n),
            _ => p.err(format!("the {what} in the qed header is not a name")),
        }
    };
    let module = name(&q["module"], "module")?;
    let Some(imports) = q["imports"].as_array() else {
        return p.err("the imports in the qed header are not an array");
    };
    let imports = imports
        .iter()
        .map(|i| name(i, "import"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(DeltaHeader { module, imports })
}

/// A name from its parts (strings and numbers, as the exporter writes them), spelled as this
/// parser spells the export's names.
pub(crate) fn name_from_parts(parts: &[Value]) -> Option<String> {
    if parts.is_empty() {
        return None;
    }
    let mut name = String::new();
    for p in parts {
        let part = match p {
            Value::String(s) => escape_part(s),
            Value::Number(n) => n.as_u64()?.to_string(),
            _ => return None,
        };
        name = join_name(&name, &part);
    }
    Some(name)
}

/// Whether an inductive line of a delta export lists its members in the one order lean4export
/// writes: the types in the order of the first type's `all`, which every type lists alike; the
/// constructors type by type, each type's in the order of its `ctors`, each naming the type that
/// lists it; the recursors, by name index `recs`, in the order of Lean's `Name.quickCmp`. A block
/// in any other order would hash as another block (docs/export-format.md, "The delta export").
fn block_in_order(
    members: &[Const],
    recs: &[u32],
    parts: &[(u32, NamePart)],
) -> Result<(), String> {
    let types: Vec<&Const> = members
        .iter()
        .filter(|c| c.kind == Kind::Inductive)
        .collect();
    let ctors: Vec<&Const> = members.iter().filter(|c| c.kind == Kind::Ctor).collect();
    let Some(first) = types.first() else {
        return Err("an inductive declaration with no types".into());
    };
    if first.all.len() != types.len() || first.all.iter().zip(&types).any(|(a, t)| *a != t.name) {
        return Err(format!(
            "the types of the block of {} are not the ones its `all` lists, in that order",
            first.name
        ));
    }
    if let Some(t) = types.iter().find(|t| t.all != first.all) {
        return Err(format!(
            "{} and {} list different types in `all`",
            t.name, first.name
        ));
    }
    let listed: Vec<(&str, &str)> = types
        .iter()
        .flat_map(|t| t.rules.iter().map(|r| (r.0.as_str(), t.name.as_str())))
        .collect();
    if listed.len() != ctors.len() || ctors.iter().zip(&listed).any(|(c, (n, _))| c.name != *n) {
        return Err(format!(
            "the constructors of the block of {} are not the ones its types list, in that order",
            first.name
        ));
    }
    for (c, (_, t)) in ctors.iter().zip(&listed) {
        if c.rules.first().map(|r| r.0.as_str()) != Some(*t) {
            return Err(format!(
                "{t} lists {} as a constructor, which names another type",
                c.name
            ));
        }
    }
    if recs
        .windows(2)
        .any(|w| quick_cmp(parts, w[0], w[1]) != std::cmp::Ordering::Less)
    {
        return Err(format!(
            "the recursors of the block of {} are not in the order of Lean's Name.quickCmp",
            first.name
        ));
    }
    Ok(())
}

/// Lean's `Name.quickCmp` of names `a` and `b` of `parts`: by [`lean_name_hash`] first, then part
/// by part from the last (`Lean.Name.quickCmpAux`).
pub(crate) fn quick_cmp(parts: &[(u32, NamePart)], a: u32, b: u32) -> std::cmp::Ordering {
    use std::cmp::Ordering::{Equal, Greater, Less};
    match lean_name_hash(parts, a).cmp(&lean_name_hash(parts, b)) {
        Equal => {}
        o => return o,
    }
    let (mut a, mut b) = (a, b);
    loop {
        match (a, b) {
            (0, 0) => return Equal,
            (0, _) => return Less,
            (_, 0) => return Greater,
            _ => {}
        }
        let (pa, xa) = &parts[a as usize];
        let (pb, xb) = &parts[b as usize];
        let o = match (xa, xb) {
            (NamePart::Num(x), NamePart::Num(y)) => x.cmp(y),
            (NamePart::Num(_), _) => Less,
            (_, NamePart::Num(_)) => Greater,
            (NamePart::Str(x), NamePart::Str(y)) => x.as_bytes().cmp(y.as_bytes()),
            _ => Equal,
        };
        if o != Equal {
            return o;
        }
        (a, b) = (*pa, *pb);
    }
}

/// Lean's `Name.hash` of name `n` of `parts`: 1723 for the anonymous name, and `mixHash` of the
/// prefix's hash with the part's (a string's `String.hash`, a number itself).
pub(crate) fn lean_name_hash(parts: &[(u32, NamePart)], n: u32) -> u64 {
    let mut chain = Vec::new();
    let mut at = n;
    while at != 0 {
        chain.push(at);
        at = parts[at as usize].0;
    }
    let mut h: u64 = 1723;
    for &k in chain.iter().rev() {
        h = match &parts[k as usize].1 {
            NamePart::Str(s) => mix_hash(h, lean_string_hash(s.as_bytes())),
            NamePart::Num(v) => mix_hash(h, *v),
            NamePart::Anonymous => h,
        };
    }
    h
}

const MURMUR_M: u64 = 0xc6a4_a793_5bd1_e995;

/// `lean_uint64_mix_hash` of Lean's runtime (`lean.h`), as it is written there.
fn mix_hash(mut h: u64, mut k: u64) -> u64 {
    k = k.wrapping_mul(MURMUR_M);
    k ^= k >> 47;
    k ^= MURMUR_M;
    h ^= k;
    h.wrapping_mul(MURMUR_M)
}

/// `lean_string_hash`: MurmurHash64A of the string's UTF-8 bytes with seed 11 (`runtime/hash.cpp`).
fn lean_string_hash(data: &[u8]) -> u64 {
    let mut h: u64 = 11 ^ (data.len() as u64).wrapping_mul(MURMUR_M);
    let (chunks, rest) = data.as_chunks::<8>();
    for c in chunks {
        let mut k = u64::from_le_bytes(*c);
        k = k.wrapping_mul(MURMUR_M);
        k ^= k >> 47;
        k = k.wrapping_mul(MURMUR_M);
        h ^= k;
        h = h.wrapping_mul(MURMUR_M);
    }
    if !rest.is_empty() {
        for (i, &b) in rest.iter().enumerate() {
            h ^= u64::from(b) << (8 * i);
        }
        h = h.wrapping_mul(MURMUR_M);
    }
    h ^= h >> 47;
    h = h.wrapping_mul(MURMUR_M);
    h ^ (h >> 47)
}

/// Lean's printing of a name part: parts that are not plain identifiers are quoted with « ».
pub(crate) fn escape_part(part: &str) -> String {
    if plain_name(part) {
        part.to_string()
    } else {
        format!("«{part}»")
    }
}

/// Whether `name` is one part that both of QED's readers of an export spell the same way: a
/// character Rust counts as alphabetic, or `_`, then characters it counts as alphanumeric, `_`,
/// `'`, `!` or `?`, and so no `.`, `«` or `»`. This is QED's rule, not Lean's: Lean quotes `«λ»`
/// and `«ж»`, which this accepts, and not `℘`, which this refuses. QED's parser quotes every part
/// this refuses, so it spells no other name like one this accepts. A reader that joins parts with
/// `.` and quotes nothing does: it spells `«».u` (an empty part, then `u`) as `u`. The comparator's
/// copy therefore tells names apart by their parts ([`crate::comparator_derivation::Names`]).
pub(crate) fn plain_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '!' || c == '?')
}

pub(crate) fn join_name(pre: &str, part: &str) -> String {
    if pre.is_empty() {
        part.to_string()
    } else {
        format!("{pre}.{part}")
    }
}

/// Copy an export from `raw` to `out` without the lines numbered in `drop`, one bounded line at a
/// time, so an export of any size the limits admit is never held whole. Returns the SHA-256 of
/// what was read and of what was written.
pub fn copy_without_lines<R: Read, W: Write>(
    raw: R,
    mut out: W,
    drop: &BTreeSet<u64>,
    limits: Limits,
) -> Result<(String, String), ExportError> {
    let mut reader = BufReader::with_capacity(1 << 20, raw);
    let mut read = Sha256::new();
    let mut written = Sha256::new();
    let mut buf = Vec::new();
    let mut line = 0u64;
    let mut total = 0u64;
    loop {
        buf.clear();
        let n = read_line_bounded(&mut reader, &mut buf, limits.max_line_bytes).map_err(
            |e| match e {
                LineError::TooLong => ExportError::LineTooLong(line + 1),
                LineError::Io(e) => ExportError::Io(e),
            },
        )?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > limits.max_bytes {
            return Err(ExportError::TooLarge(limits.max_bytes));
        }
        line += 1;
        read.update(&buf);
        if !drop.contains(&line) {
            written.update(&buf);
            out.write_all(&buf)?;
        }
    }
    out.flush()?;
    Ok((
        hex::encode(read.finalize()),
        hex::encode(written.finalize()),
    ))
}

enum LineError {
    TooLong,
    Io(std::io::Error),
}

fn read_line_bounded<R: BufRead>(
    r: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> Result<usize, LineError> {
    let mut read = 0;
    loop {
        let available = r.fill_buf().map_err(LineError::Io)?;
        if available.is_empty() {
            return Ok(read);
        }
        let (done, used) = match memchr(b'\n', available) {
            Some(i) => {
                buf.extend_from_slice(&available[..=i]);
                (true, i + 1)
            }
            None => {
                buf.extend_from_slice(available);
                (false, available.len())
            }
        };
        r.consume(used);
        read += used;
        if buf.len() > max {
            return Err(LineError::TooLong);
        }
        if done {
            return Ok(read);
        }
    }
}

fn memchr(b: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&x| x == b)
}

/// Whether `names` has a name twice.
fn named_twice(names: &[String]) -> bool {
    let mut seen = BTreeSet::new();
    !names.iter().all(|n| seen.insert(n))
}

/// Hex of a hash.
pub fn hx(h: &Hash) -> String {
    hex::encode(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SMALL: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.33.1"}}}
{"in":1,"str":{"pre":0,"str":"P"}}
{"in":2,"str":{"pre":0,"str":"p"}}
{"in":3,"str":{"pre":0,"str":"cheat"}}
{"in":4,"str":{"pre":0,"str":"t"}}
{"il":1,"succ":0}
{"ie":0,"sort":0}
{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":1,"us":[]}}
{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}
{"ie":2,"const":{"name":2,"us":[]}}
{"thm":{"name":4,"levelParams":[],"type":1,"value":2,"all":[4]}}
"#;

    use super::testing::W;

    fn delta_b() -> W {
        let mut w = W::delta("B", &["A"]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        w.ext("T", &[], ty1);
        let t = w.c("T", &[]);
        w.ext("t1", &[], t);
        let t1 = w.c("t1", &[]);
        w.thm("t2", &[], t, t1);
        w
    }

    /// A delta export's inductive block parses only in lean4export's order (docs/export-format.md,
    /// "The delta export").
    #[test]
    fn a_delta_block_is_taken_only_in_lean4exports_order() {
        let block = |types: &[(&str, &[&str], &[&str])], ctors: &[(&str, &str)], recs: &[&str]| {
            let mut w = testing::W::delta("Sub", &[]);
            let prop = w.prop();
            w.inductive(types, ctors, recs, prop);
            let text = w.finish();
            let limits = DeltaLimits {
                max_name_bytes: 4096,
                max_walk: u64::MAX,
            };
            Export::parse_delta(text.as_bytes(), Limits::default(), limits).map(|_| ())
        };
        let two = [
            ("T", &["T", "U"][..], &["T.mk"][..]),
            ("U", &["T", "U"], &["U.mk"]),
        ];
        let ctors = [("T.mk", "T"), ("U.mk", "U")];
        let recs = if block(&two, &ctors, &["T.rec", "U.rec"]).is_ok() {
            ["T.rec", "U.rec"]
        } else {
            ["U.rec", "T.rec"]
        };
        block(&two, &ctors, &recs).unwrap();
        // The recursors in the other order.
        assert!(block(&two, &ctors, &[recs[1], recs[0]]).is_err());
        // A second type that is not in the first type's `all` (the review's probe).
        let probe = block(
            &[("T", &["T"], &["T.mk"]), ("U", &["T"], &["U.cheat"])],
            &[("T.mk", "T"), ("U.cheat", "U")],
            &["T.rec"],
        );
        assert!(probe.is_err());
        // Types whose `all` lists differ.
        let other_all = [
            ("T", &["T", "U"][..], &["T.mk"][..]),
            ("U", &["U", "T"], &["U.mk"]),
        ];
        assert!(block(&other_all, &ctors, &recs).is_err());
        // A constructor no type lists.
        let unlisted = [
            ("T", &["T", "U"][..], &["T.mk"][..]),
            ("U", &["T", "U"], &[]),
        ];
        assert!(block(&unlisted, &ctors, &recs).is_err());
        // A constructor that names another type than the one that lists it.
        assert!(block(&two, &[("T.mk", "U"), ("U.mk", "U")], &recs).is_err());
    }

    /// The walks that find each declaration's references stop at the delta limits' budget,
    /// however much the declarations share.
    #[test]
    fn the_walk_for_references_stops_at_its_budget() {
        let mut w = testing::W::delta("Sub", &[]);
        let prop = w.prop();
        w.axiom("P", &[], prop);
        let mut e = w.c("P", &[]);
        let g_ty = w.pi("a", "default", prop, prop);
        w.axiom("g", &[], g_ty);
        let g = w.c("g", &[]);
        for _ in 0..50 {
            e = w.e(format!(r#""app":{{"arg":{e},"fn":{g}}}"#));
        }
        // Ten theorems share one expression of 52 nodes as their proof: each walk visits it.
        let p = w.c("P", &[]);
        for k in 0..10 {
            w.thm(&format!("t{k}"), &[], p, e);
        }
        let text = w.finish();
        let limits = |max_walk| DeltaLimits {
            max_name_bytes: 4096,
            max_walk,
        };
        let x = Export::parse_delta(text.as_bytes(), Limits::default(), limits(10_000)).unwrap();
        let walked = x.walked();
        assert!(walked >= 10 * 52, "{walked}");
        let err = Export::parse_delta(text.as_bytes(), Limits::default(), limits(walked - 1))
            .err()
            .unwrap();
        assert!(
            matches!(err, ExportError::Walk(n) if n == walked - 1),
            "{err}"
        );
        // A name over the limit.
        let err = Export::parse_delta(
            text.as_bytes(),
            Limits::default(),
            DeltaLimits {
                max_name_bytes: 1,
                max_walk: u64::MAX,
            },
        )
        .err()
        .unwrap();
        assert!(matches!(err, ExportError::NameTooLong { .. }), "{err}");
    }

    /// lean4export keeps a block's recursors in a `NameSet`, ordered by `Name.quickCmp`. Its
    /// export of Lean v4.33.1's `Init.Prelude` lists `Lean.Syntax`'s as `rec_2`, `rec`, `rec_1`
    /// (scripts/export-delta-check.sh compares the delta export with it).
    #[test]
    fn recursors_order_as_leans_name_quick_cmp_orders_them() {
        let s = |pre: u32, x: &str| (pre, NamePart::Str(x.into()));
        let parts = vec![
            (0, NamePart::Anonymous),
            s(0, "Lean"),
            s(1, "Syntax"),
            s(2, "rec"),
            s(2, "rec_1"),
            s(2, "rec_2"),
        ];
        let mut recs = vec![3u32, 4, 5];
        recs.sort_by(|&a, &b| quick_cmp(&parts, a, b));
        assert_eq!(recs, vec![5, 3, 4]);
        // The anonymous name and a name's own hash, as Lean's `Name.hash` gives them.
        assert_eq!(lean_name_hash(&parts, 0), 1723);
        assert_eq!(quick_cmp(&parts, 3, 3), std::cmp::Ordering::Equal);
    }

    fn parse_str(s: &str) -> Result<Export, ExportError> {
        Export::parse(s.as_bytes(), Limits::default())
    }

    #[test]
    fn a_delta_export_reads_its_header_and_settles_its_externs() {
        let mut e = parse_str(&delta_b().finish()).unwrap();
        assert!(e.is_delta() && !e.is_settled());
        assert_eq!(
            e.meta.delta,
            Some(DeltaHeader {
                module: "B".into(),
                imports: vec!["A".into()]
            })
        );
        assert_eq!(e.externs().count(), 2);
        let t2 = e.index_of("t2").unwrap();
        let before = e.closure_hash(t2);
        // Nothing is known of t1: settling fails and names it.
        let err = e
            .settle_externs(|c| {
                (c.name == "T").then(|| ExternFacts {
                    closure: [1; 32],
                    axioms: vec![],
                    native: false,
                })
            })
            .unwrap_err();
        assert_eq!(err, "nothing is known of t1");
        e.settle_externs(|c| {
            Some(ExternFacts {
                closure: if c.name == "T" { [1; 32] } else { [2; 32] },
                axioms: if c.name == "t1" {
                    vec!["ax".into(), "propext".into()]
                } else {
                    vec![]
                },
                native: c.name == "t1",
            })
        })
        .unwrap();
        assert!(e.is_settled());
        // What an extern's facts say of native evaluation reaches what mentions it.
        assert!(e.native(t2));
        assert!(!e.native(e.index_of("T").unwrap()));
        assert_ne!(e.closure_hash(t2), before);
        assert_eq!(e.axioms(t2), vec!["ax".to_string(), "propext".to_string()]);
        assert_eq!(e.closure_hash(e.index_of("T").unwrap()), [1; 32]);
        // The statement rests on T's closure only, the proof on t1's axioms.
        let other_t1 = {
            let mut e2 = parse_str(&delta_b().finish()).unwrap();
            e2.settle_externs(|c| {
                Some(ExternFacts {
                    closure: if c.name == "T" { [1; 32] } else { [3; 32] },
                    axioms: vec![],
                    native: false,
                })
            })
            .unwrap();
            e2.statement_hash(t2)
        };
        assert_eq!(e.statement_hash(t2), other_t1);
        // A whole export has nothing to settle.
        let mut w = parse_str(SMALL).unwrap();
        assert!(!w.is_delta() && w.is_settled());
        assert!(w.settle_externs(|_| None).is_err());
    }

    #[test]
    fn a_delta_export_refuses_what_only_a_whole_export_may_have() {
        // An extern line outside a delta export.
        let mut w = W::whole();
        let prop = w.prop();
        w.ext("P", &[], prop);
        let err = parse_str(&w.finish()).err().unwrap().to_string();
        assert!(
            err.contains("an extern line outside a delta export"),
            "{err}"
        );
        // mdata: a whole export may have it, a delta export may not.
        for delta in [false, true] {
            let mut w = if delta {
                W::delta("M", &[])
            } else {
                W::whole()
            };
            let prop = w.prop();
            let m = w.mdata(prop);
            let one = w.succ(0);
            let ty1 = w.sort(one);
            w.def("D", &[], ty1, m);
            let r = parse_str(&w.finish());
            assert_eq!(r.is_ok(), !delta);
            if delta {
                assert!(
                    r.err()
                        .unwrap()
                        .to_string()
                        .contains("a delta export has no mdata")
                );
            }
        }
        // A name part with « or », which could spell another name.
        for delta in [false, true] {
            let mut w = if delta {
                W::delta("M", &[])
            } else {
                W::whole()
            };
            let prop = w.prop();
            let one = w.succ(0);
            let ty1 = w.sort(one);
            w.raw(r#"{"in":1,"str":{"pre":0,"str":"x»"}}"#);
            w.raw(&format!(
                r#"{{"def":{{"all":[1],"hints":"abbrev","levelParams":[],"name":1,"safety":"safe","type":{ty1},"value":{prop}}}}}"#
            ));
            let r = parse_str(&w.finish());
            assert_eq!(r.is_ok(), !delta);
            if delta {
                assert!(r.err().unwrap().to_string().contains("has « or »"));
            }
        }
        // A header of another format, and a header whose module is not a name.
        let text = delta_b().finish();
        let other = text.replacen(
            "\"delta\":\"qed.delta-export/v1\"",
            "\"delta\":\"qed.delta-export/v2\"",
            1,
        );
        assert!(
            parse_str(&other)
                .err()
                .unwrap()
                .to_string()
                .contains("not qed.delta-export/v1")
        );
        let bad = text.replacen("\"module\":[\"B\"]", "\"module\":[]", 1);
        assert!(
            parse_str(&bad)
                .err()
                .unwrap()
                .to_string()
                .contains("the module in the qed header is not a name")
        );
        let quoted = text.replacen("\"module\":[\"B\"]", "\"module\":[\"«B»\"]", 1);
        assert!(parse_str(&quoted).is_err());
        // An extern constant must be declared before use, like any other.
        let mut w = W::delta("M", &[]);
        let prop = w.prop();
        let p = w.c("P", &[]);
        w.thm("q", &[], p, p);
        w.ext("P", &[], prop);
        assert!(
            parse_str(&w.finish()).is_ok(),
            "the reader orders nothing itself (step 3 does)"
        );
    }

    #[test]
    fn binder_kinds_are_read_from_the_leading_foralls() {
        let mut w = W::delta("M", &[]);
        let prop = w.prop();
        let b0 = w.bvar(0);
        let inner = w.pi("h", "instImplicit", prop, b0);
        let mid = w.pi("y", "strictImplicit", prop, inner);
        let ty = w.pi("x", "implicit", prop, mid);
        let outer = w.pi("z", "default", prop, ty);
        w.axiom("a", &[], outer);
        w.axiom("b", &[], prop);
        let e = parse_str(&w.finish()).unwrap();
        assert_eq!(e.binder_kinds(e.index_of("a").unwrap()), "0123");
        assert_eq!(e.binder_kinds(e.index_of("b").unwrap()), "");
    }

    #[test]
    fn parses_hashes_and_finds_axioms() {
        let e = Export::parse(SMALL.as_bytes(), Limits::default()).unwrap();
        assert_eq!(e.consts.len(), 3);
        let t = e.index_of("t").unwrap();
        assert_eq!(e.axioms(t), vec!["P".to_string(), "p".to_string()]);
        assert_eq!(e.uses(t), vec!["P".to_string(), "p".to_string()]);
        assert_eq!(e.meta.lean_version, "4.33.1");
        assert_eq!(e.sha256, hex::encode(Sha256::digest(SMALL.as_bytes())));
    }

    /// `qed_same : Iff qed_statement T` with `T` the type of `mine`, as the course's checked
    /// file declares it (qed-web `Course::file`), here as axioms: the parser does not need proofs.
    const EQUIVALENCE: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.36.0"}}}
{"in":1,"str":{"pre":0,"str":"Iff"}}
{"in":2,"str":{"pre":0,"str":"qed_statement"}}
{"in":3,"str":{"pre":0,"str":"mine"}}
{"in":4,"str":{"pre":0,"str":"qed_same"}}
{"in":5,"str":{"pre":0,"str":"a"}}
{"ie":0,"sort":0}
{"ie":1,"forallE":{"name":5,"type":0,"body":0,"binderInfo":"default"}}
{"ie":2,"forallE":{"name":5,"type":0,"body":1,"binderInfo":"default"}}
{"axiom":{"name":1,"levelParams":[],"type":2,"isUnsafe":false}}
{"axiom":{"name":2,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":3,"const":{"name":2,"us":[]}}
{"ie":4,"forallE":{"name":5,"type":3,"body":3,"binderInfo":"default"}}
{"axiom":{"name":3,"levelParams":[],"type":4,"isUnsafe":false}}
{"ie":5,"const":{"name":1,"us":[]}}
{"ie":6,"app":{"fn":5,"arg":3}}
{"ie":7,"app":{"fn":6,"arg":4}}
{"axiom":{"name":4,"levelParams":[],"type":7,"isUnsafe":false}}
"#;

    /// The course judges an equivalence from recorded hashes alone
    /// (`qed_core::learn_rules::iff_type_sha256`); it must hash `Iff` as this parser does.
    #[test]
    fn the_course_hashes_an_equivalence_as_the_export_does() {
        let e = Export::parse(EQUIVALENCE.as_bytes(), Limits::default()).unwrap();
        let ty = |n: &str| hx(&e.type_hash(&e.consts[e.index_of(n).unwrap()]));
        assert_eq!(
            qed_core::learn_rules::iff_type_sha256("qed_statement", &ty("mine")),
            Some(ty("qed_same"))
        );
        assert_ne!(
            qed_core::learn_rules::iff_type_sha256("Mine.qed_statement", &ty("mine")),
            Some(ty("qed_same"))
        );
    }

    /// A safe definition `f`, its partial twin `f._unsafe_rec` as Lean adds for a recursive
    /// definition, an unsafe `g` that uses the twin, and a theorem.
    const WITH_UNSAFE: &str = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.36.0"}}}
{"in":1,"str":{"pre":0,"str":"T"}}
{"in":2,"str":{"pre":0,"str":"f"}}
{"in":3,"str":{"pre":2,"str":"_unsafe_rec"}}
{"in":4,"str":{"pre":0,"str":"g"}}
{"in":5,"str":{"pre":0,"str":"t"}}
{"ie":0,"sort":0}
{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}
{"ie":1,"const":{"name":1,"us":[]}}
{"def":{"name":2,"levelParams":[],"type":0,"value":1,"hints":"opaque","safety":"safe","all":[2]}}
{"def":{"name":3,"levelParams":[],"type":0,"value":1,"hints":"opaque","safety":"partial","all":[3]}}
{"ie":2,"const":{"name":3,"us":[]}}
{"def":{"name":4,"levelParams":[],"type":0,"value":2,"hints":"opaque","safety":"unsafe","all":[4]}}
{"thm":{"name":5,"levelParams":[],"type":1,"value":1,"all":[5]}}
"#;

    #[test]
    fn unsafe_and_partial_declarations_are_left_out_and_the_rest_stays_closed() {
        let e = Export::parse(WITH_UNSAFE.as_bytes(), Limits::default()).unwrap();
        let (lines, unsafe_, partial) = e.unchecked().unwrap();
        assert_eq!((unsafe_, partial), (1, 1));
        let mut bytes = Vec::new();
        copy_without_lines(
            WITH_UNSAFE.as_bytes(),
            &mut bytes,
            &lines,
            Limits::default(),
        )
        .unwrap();
        let r = Export::parse(bytes.as_slice(), Limits::default()).unwrap();
        let names: Vec<&str> = r.consts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["T", "f", "t"]);
        assert_eq!(r.unchecked().unwrap(), (BTreeSet::new(), 0, 0));
    }

    /// Lean marks every member of an inductive block alike. A crafted block that marks only its
    /// constructor unsafe would be left out whole while its type looked safe, so it is refused, and
    /// its type is never listed.
    #[test]
    fn an_inductive_block_with_mixed_safety_is_refused_and_never_listed() {
        let crafted = r#"{"meta":{"exporter":{"name":"lean4export","version":"3.1.0"},"format":{"version":"3.1.0"},"lean":{"githash":"x","version":"4.36.0"}}}
{"in":1,"str":{"pre":0,"str":"A"}}
{"in":2,"str":{"pre":1,"str":"mk"}}
{"il":1,"succ":0}
{"ie":0,"sort":1}
{"ie":1,"const":{"name":1,"us":[]}}
{"inductive":{"types":[{"name":1,"levelParams":[],"type":0,"numParams":0,"numIndices":0,"numNested":0,"isRec":false,"isReflexive":false,"isUnsafe":false,"ctors":[2]}],"ctors":[{"name":2,"levelParams":[],"type":1,"induct":1,"cidx":0,"numParams":0,"numFields":0,"isUnsafe":true}],"recs":[]}}
"#;
        let e = Export::parse(crafted.as_bytes(), Limits::default()).unwrap();
        let a = e.index_of("A").unwrap();
        assert!(e.is_unchecked(a));
        let err = e.unchecked().unwrap_err();
        assert!(
            err.contains("block of A marks some members unsafe"),
            "{err}"
        );
    }

    #[test]
    fn a_safe_declaration_that_mentions_a_partial_one_is_refused() {
        // Lean's kernel never writes this; a crafted export can. Leaving the partial declaration
        // out would leave `h` pointing at nothing, so the export is refused instead.
        let crafted = format!(
            "{WITH_UNSAFE}{}\n{}\n",
            r#"{"in":6,"str":{"pre":0,"str":"h"}}"#,
            r#"{"def":{"name":6,"levelParams":[],"type":0,"value":2,"hints":"opaque","safety":"safe","all":[6]}}"#
        );
        let e = Export::parse(crafted.as_bytes(), Limits::default()).unwrap();
        let err = e.unchecked().unwrap_err();
        assert!(
            err.contains("h is safe but mentions f._unsafe_rec, which is partial"),
            "{err}"
        );
    }

    #[test]
    fn a_restricted_export_leaves_out_what_rests_on_other_axioms() {
        let e = Export::parse(SMALL.as_bytes(), Limits::default()).unwrap();
        let (lines, n) = e.resting_outside(&["P", "p"]);
        assert!(lines.is_empty());
        assert_eq!(n, 0);
        // Without `p`: the axiom and the theorem that uses it go; `P` and every other line stay.
        let (lines, n) = e.resting_outside(&["P"]);
        assert_eq!(n, 2);
        // The copy streams from a reader, and reports what it read, so a caller can tell that the
        // file it copied is the one it parsed.
        let mut bytes = Vec::new();
        let (read, written) =
            copy_without_lines(SMALL.as_bytes(), &mut bytes, &lines, Limits::default()).unwrap();
        assert_eq!(read, e.sha256);
        assert_eq!(written, hex::encode(Sha256::digest(&bytes)));
        let r = Export::parse(bytes.as_slice(), Limits::default()).unwrap();
        let names: Vec<&str> = r.consts.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["P"]);
        assert_eq!(
            bytes.len(),
            SMALL.len()
                - 2
                - r#"{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}"#.len()
                - r#"{"thm":{"name":4,"levelParams":[],"type":1,"value":2,"all":[4]}}"#.len()
        );
    }

    #[test]
    fn a_theorems_closure_ignores_its_proof() {
        let other = SMALL.replace(
            r#"{"ie":2,"const":{"name":2,"us":[]}}"#,
            r#"{"ie":2,"const":{"name":2,"us":[]}}
{"ie":3,"app":{"fn":2,"arg":2}}"#,
        );
        // Same statement, different (ill-typed, but that is the kernels' business) proof term.
        let a = Export::parse(SMALL.as_bytes(), Limits::default()).unwrap();
        let b = Export::parse(
            other.replace(r#""value":2,"#, r#""value":3,"#).as_bytes(),
            Limits::default(),
        )
        .unwrap();
        let (ta, tb) = (a.index_of("t").unwrap(), b.index_of("t").unwrap());
        assert_eq!(a.closure_hash(ta), b.closure_hash(tb));
        assert_eq!(a.statement_hash(ta), b.statement_hash(tb));
        assert_ne!(a.sha256, b.sha256);
    }

    #[test]
    fn forward_references_duplicates_and_garbage_are_refused() {
        let fwd = SMALL.replace(
            r#"{"ie":1,"const":{"name":1,"us":[]}}"#,
            r#"{"ie":1,"app":{"fn":0,"arg":5}}"#,
        );
        assert!(Export::parse(fwd.as_bytes(), Limits::default()).is_err());
        let dup = format!(
            "{SMALL}{}\n",
            r#"{"axiom":{"name":3,"levelParams":[],"type":0,"isUnsafe":false}}"#
        )
        .replace(r#""name":3,"levelParams""#, r#""name":1,"levelParams""#);
        assert!(
            matches!(Export::parse(dup.as_bytes(), Limits::default()), Err(ExportError::Malformed { msg, .. }) if msg.contains("twice"))
        );
        assert!(Export::parse(&b"QED_AUDIT garbage\n"[..], Limits::default()).is_err());
        assert!(Export::parse(&b""[..], Limits::default()).is_err());
        let skip = SMALL.replace(r#"{"in":2,"#, r#"{"in":7,"#);
        assert!(Export::parse(skip.as_bytes(), Limits::default()).is_err());
        let small = Limits {
            max_bytes: 100,
            max_line_bytes: 1 << 20,
        };
        assert!(matches!(
            Export::parse(SMALL.as_bytes(), small),
            Err(ExportError::TooLarge(_))
        ));
        let short_lines = Limits {
            max_bytes: 1 << 20,
            max_line_bytes: 20,
        };
        assert!(matches!(
            Export::parse(SMALL.as_bytes(), short_lines),
            Err(ExportError::LineTooLong(_))
        ));
    }

    #[test]
    fn an_undeclared_reference_is_refused() {
        let missing = SMALL
            .replace(
                r#"{"axiom":{"name":2,"levelParams":[],"type":1,"isUnsafe":false}}"#,
                "",
            )
            .replace("\n\n", "\n");
        assert!(
            matches!(Export::parse(missing.as_bytes(), Limits::default()), Err(ExportError::Malformed { msg, .. }) if msg.contains("does not declare"))
        );
    }

    /// `t.{a, b}`, with sorts, constants with universe arguments, `succ`, `max` and `imax` levels,
    /// literals, a projection, a `let` and metadata in its type. `K.{k1, k2}` is the same in every
    /// export.
    fn polymorphic(a: &str, b: &str) -> String {
        format!(
            r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"K"}}}}
{{"in":2,"str":{{"pre":0,"str":"{a}"}}}}
{{"in":3,"str":{{"pre":0,"str":"{b}"}}}}
{{"in":4,"str":{{"pre":0,"str":"t"}}}}
{{"in":5,"str":{{"pre":0,"str":"x"}}}}
{{"in":6,"str":{{"pre":0,"str":"k1"}}}}
{{"in":7,"str":{{"pre":0,"str":"k2"}}}}
{{"il":1,"param":2}}
{{"il":2,"param":3}}
{{"il":3,"succ":1}}
{{"il":4,"max":[3,2]}}
{{"il":5,"imax":[2,1]}}
{{"il":6,"param":6}}
{{"il":7,"param":7}}
{{"il":8,"max":[6,7]}}
{{"ie":0,"sort":8}}
{{"axiom":{{"name":1,"levelParams":[6,7],"type":0,"isUnsafe":false}}}}
{{"ie":1,"const":{{"name":1,"us":[3,5]}}}}
{{"ie":2,"natVal":"7"}}
{{"ie":3,"strVal":"s"}}
{{"ie":4,"proj":{{"typeName":1,"idx":0,"struct":1}}}}
{{"ie":5,"mdata":{{"expr":4,"data":{{}}}}}}
{{"ie":6,"app":{{"fn":1,"arg":5}}}}
{{"ie":7,"sort":4}}
{{"ie":8,"letE":{{"name":5,"type":7,"value":2,"body":6,"nondep":false}}}}
{{"ie":9,"lam":{{"name":5,"type":7,"body":8,"binderInfo":"default"}}}}
{{"ie":10,"forallE":{{"name":5,"type":7,"body":9,"binderInfo":"implicit"}}}}
{{"ie":11,"app":{{"fn":10,"arg":3}}}}
{{"thm":{{"name":4,"levelParams":[2,3],"type":11,"value":2,"all":[4]}}}}
"#
        )
    }

    /// The renaming walk rehashes a type exactly as the parser hashed it.
    #[test]
    fn a_type_renamed_to_its_own_universe_names_keeps_its_hash() {
        let e = Export::parse(polymorphic("u", "v").as_bytes(), Limits::default()).unwrap();
        for (i, c) in e.consts.iter().enumerate() {
            assert_eq!(
                e.type_hash_as(i, &c.level_params),
                Some(e.type_hash(c)),
                "{}",
                c.name
            );
        }
    }

    /// Universe parameters are renamed by position and all at once (ADR 0049).
    #[test]
    fn a_type_renamed_in_order_hashes_as_the_type_with_those_names() {
        let target = Export::parse(polymorphic("u", "v").as_bytes(), Limits::default()).unwrap();
        let t = target.index_of("t").unwrap();
        let want = target.type_hash(&target.consts[t]);
        let uv = ["u".to_string(), "v".to_string()];
        let renamed =
            Export::parse(polymorphic("u_1", "u_2").as_bytes(), Limits::default()).unwrap();
        let r = renamed.index_of("t").unwrap();
        assert_ne!(renamed.type_hash(&renamed.consts[r]), want);
        assert_eq!(renamed.type_hash_as(r, &uv), Some(want));
        assert_eq!(
            renamed.statement_hash_as(r, &uv),
            Some(target.statement_hash(t))
        );
        let crossed = Export::parse(polymorphic("v", "u").as_bytes(), Limits::default()).unwrap();
        let x = crossed.index_of("t").unwrap();
        assert_eq!(crossed.type_hash_as(x, &uv), Some(want));
        assert_eq!(target.type_hash_as(t, &uv), Some(want));
        // In the other order, the type is another one.
        let vu = ["v".to_string(), "u".to_string()];
        assert_ne!(renamed.type_hash_as(r, &vu), Some(want));
        for bad in [
            vec!["u".to_string()],
            vec!["u".into(), "v".into(), "w".into()],
            vec!["u".into(), "u".into()],
        ] {
            assert_eq!(renamed.type_hash_as(r, &bad), None, "{bad:?}");
        }
        let twice = polymorphic("u_1", "u_2").replace(
            r#""levelParams":[2,3],"type":11"#,
            r#""levelParams":[2,2],"type":11"#,
        );
        let twice = Export::parse(twice.as_bytes(), Limits::default()).unwrap();
        let i = twice.index_of("t").unwrap();
        assert_eq!(twice.type_hash_as(i, &uv), None);
        // A level parameter the declaration does not list is not renamed into a match.
        let undeclared = polymorphic("u_1", "v").replace(
            r#""levelParams":[2,3],"type":11"#,
            r#""levelParams":[2,5],"type":11"#,
        );
        let undeclared = Export::parse(undeclared.as_bytes(), Limits::default()).unwrap();
        let i = undeclared.index_of("t").unwrap();
        assert_eq!(undeclared.consts[i].level_params, vec!["u_1", "x"]);
        assert_eq!(undeclared.type_hash_as(i, &uv), None);
    }

    /// A renaming reads only plain one-part names as others (ADR 0049), the names every reader of
    /// an export spells alike. Names kept as they are need not be plain.
    #[test]
    fn only_plain_universe_names_are_renamed() {
        let e = Export::parse(polymorphic("x.y", "v").as_bytes(), Limits::default()).unwrap();
        let t = e.index_of("t").unwrap();
        let own = vec!["«x.y»".to_string(), "v".to_string()];
        assert_eq!(e.consts[t].level_params, own);
        assert_eq!(e.type_hash_as(t, &own), Some(e.type_hash(&e.consts[t])));
        assert_eq!(e.type_hash_as(t, &["u".into(), "v".into()]), None);
        let plain = Export::parse(polymorphic("u_1", "u_2").as_bytes(), Limits::default()).unwrap();
        let r = plain.index_of("t").unwrap();
        for to in [["«x.y»", "v"], ["u", "x.y"], ["1u", "v"], ["u", ""]] {
            let to: Vec<String> = to.iter().map(|s| s.to_string()).collect();
            assert_eq!(plain.type_hash_as(r, &to), None, "{to:?}");
        }
        for (name, is_plain) in [
            ("u", true),
            ("u_1", true),
            ("u₁", true),
            ("α'", true),
            ("λ", true),
            ("℘", false),
            ("x.y", false),
            ("«x.y»", false),
            ("1a", false),
            ("1", false),
            ("", false),
        ] {
            assert_eq!(plain_name(name), is_plain, "{name}");
        }
    }

    #[test]
    fn names_print_like_lean() {
        assert_eq!(escape_part("main"), "main");
        assert_eq!(escape_part("x'"), "x'");
        assert_eq!(escape_part("a.b"), "«a.b»");
        assert_eq!(escape_part("1x"), "«1x»");
    }
}

/// A writer of small exports for tests: names, levels and expressions are written on first use
/// and shared when the same line would be written again.
#[cfg(test)]
pub(crate) mod testing {
    use std::collections::HashMap;

    pub(crate) struct W {
        lines: Vec<String>,
        names: HashMap<String, u32>,
        levels: HashMap<String, u32>,
        exprs: HashMap<String, u32>,
    }

    impl W {
        fn start(qed: Option<String>) -> W {
            let qed = qed.map(|q| format!(r#","qed":{q}"#)).unwrap_or_default();
            W {
                lines: vec![format!(
                    r#"{{"meta":{{"exporter":{{"name":"qed-export","version":"qed.delta-export/v1"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"abc","version":"4.33.1"}}{qed}}}}}"#
                )],
                names: HashMap::from([(String::new(), 0)]),
                levels: HashMap::from([("zero".to_string(), 0)]),
                exprs: HashMap::new(),
            }
        }

        /// A delta export of `module`, which imports `imports`.
        pub(crate) fn delta(module: &str, imports: &[&str]) -> W {
            let parts = |n: &str| serde_json::to_string(&n.split('.').collect::<Vec<_>>()).unwrap();
            let imports: Vec<String> = imports.iter().map(|i| parts(i)).collect();
            W::start(Some(format!(
                r#"{{"delta":"qed.delta-export/v1","imports":[{}],"module":{}}}"#,
                imports.join(","),
                parts(module)
            )))
        }

        /// A whole export.
        pub(crate) fn whole() -> W {
            W::start(None)
        }

        /// A name, by its dotted spelling: plain parts, and numeric parts of digits only.
        pub(crate) fn name(&mut self, n: &str) -> u32 {
            if let Some(&i) = self.names.get(n) {
                return i;
            }
            let (pre, last) = match n.rfind('.') {
                Some(k) => (self.name(&n[..k]), &n[k + 1..]),
                None => (0, n),
            };
            let i = self.names.len() as u32;
            // A part of digits only is a numeric part, as in `_private.M.0.x`.
            if !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()) {
                self.lines
                    .push(format!(r#"{{"in":{i},"num":{{"i":{last},"pre":{pre}}}}}"#));
            } else {
                self.lines.push(format!(
                    r#"{{"in":{i},"str":{{"pre":{pre},"str":{}}}}}"#,
                    serde_json::to_string(last).unwrap()
                ));
            }
            self.names.insert(n.to_string(), i);
            i
        }

        fn level(&mut self, body: String) -> u32 {
            if let Some(&i) = self.levels.get(&body) {
                return i;
            }
            let i = self.levels.len() as u32;
            self.lines.push(format!(r#"{{"il":{i},{body}}}"#));
            self.levels.insert(body, i);
            i
        }

        pub(crate) fn param(&mut self, u: &str) -> u32 {
            let n = self.name(u);
            self.level(format!(r#""param":{n}"#))
        }

        pub(crate) fn succ(&mut self, l: u32) -> u32 {
            self.level(format!(r#""succ":{l}"#))
        }

        /// An expression line with the given body, shared with an equal one written before.
        pub(crate) fn e(&mut self, body: String) -> u32 {
            if let Some(&i) = self.exprs.get(&body) {
                return i;
            }
            let i = self.exprs.len() as u32;
            self.lines.push(format!(r#"{{"ie":{i},{body}}}"#));
            self.exprs.insert(body, i);
            i
        }

        pub(crate) fn sort(&mut self, l: u32) -> u32 {
            self.e(format!(r#""sort":{l}"#))
        }

        pub(crate) fn prop(&mut self) -> u32 {
            self.sort(0)
        }

        pub(crate) fn bvar(&mut self, k: u32) -> u32 {
            self.e(format!(r#""bvar":{k}"#))
        }

        pub(crate) fn c(&mut self, name: &str, us: &[u32]) -> u32 {
            let n = self.name(name);
            self.e(format!(r#""const":{{"name":{n},"us":{us:?}}}"#))
        }

        /// `∀`, with binder kind `bi` (`default`, `implicit`, `strictImplicit`, `instImplicit`).
        pub(crate) fn pi(&mut self, x: &str, bi: &str, ty: u32, body: u32) -> u32 {
            let n = self.name(x);
            self.e(format!(
                r#""forallE":{{"binderInfo":"{bi}","body":{body},"name":{n},"type":{ty}}}"#
            ))
        }

        pub(crate) fn lam(&mut self, x: &str, bi: &str, ty: u32, body: u32) -> u32 {
            let n = self.name(x);
            self.e(format!(
                r#""lam":{{"binderInfo":"{bi}","body":{body},"name":{n},"type":{ty}}}"#
            ))
        }

        pub(crate) fn mdata(&mut self, x: u32) -> u32 {
            self.e(format!(r#""mdata":{{"data":{{}},"expr":{x}}}"#))
        }

        fn lps(&mut self, lps: &[&str]) -> Vec<u32> {
            lps.iter().map(|l| self.name(l)).collect()
        }

        pub(crate) fn axiom(&mut self, name: &str, lps: &[&str], ty: u32) {
            let n = self.name(name);
            let l = self.lps(lps);
            self.lines.push(format!(
                r#"{{"axiom":{{"isUnsafe":false,"levelParams":{l:?},"name":{n},"type":{ty}}}}}"#
            ));
        }

        pub(crate) fn def(&mut self, name: &str, lps: &[&str], ty: u32, value: u32) {
            self.def_with(name, lps, ty, value, "safe");
        }

        pub(crate) fn def_with(
            &mut self,
            name: &str,
            lps: &[&str],
            ty: u32,
            value: u32,
            safety: &str,
        ) {
            let n = self.name(name);
            let l = self.lps(lps);
            self.lines.push(format!(
                r#"{{"def":{{"all":[{n}],"hints":{{"regular":1}},"levelParams":{l:?},"name":{n},"safety":"{safety}","type":{ty},"value":{value}}}}}"#
            ));
        }

        pub(crate) fn thm(&mut self, name: &str, lps: &[&str], ty: u32, value: u32) {
            let n = self.name(name);
            let l = self.lps(lps);
            self.lines.push(format!(
                r#"{{"thm":{{"all":[{n}],"levelParams":{l:?},"name":{n},"type":{ty},"value":{value}}}}}"#
            ));
        }

        pub(crate) fn ext(&mut self, name: &str, lps: &[&str], ty: u32) {
            let n = self.name(name);
            let l = self.lps(lps);
            self.lines.push(format!(
                r#"{{"extern":{{"levelParams":{l:?},"name":{n},"type":{ty}}}}}"#
            ));
        }

        /// An inductive line as given, every member of type `ty` with no parameters: the types
        /// with their `all` and `ctors`, the constructors with the type each names, and the
        /// recursors.
        pub(crate) fn inductive(
            &mut self,
            types: &[(&str, &[&str], &[&str])],
            ctors: &[(&str, &str)],
            recs: &[&str],
            ty: u32,
        ) {
            let names =
                |w: &mut W, ns: &[&str]| -> Vec<u32> { ns.iter().map(|n| w.name(n)).collect() };
            let mut tj = Vec::new();
            for (n, all, cs) in types {
                let (n, all, cs) = (self.name(n), names(self, all), names(self, cs));
                tj.push(format!(
                    r#"{{"all":{all:?},"ctors":{cs:?},"isRec":false,"isReflexive":false,"isUnsafe":false,"levelParams":[],"name":{n},"numIndices":0,"numNested":0,"numParams":0,"type":{ty}}}"#
                ));
            }
            let mut cj = Vec::new();
            for (k, (n, t)) in ctors.iter().enumerate() {
                let (n, t) = (self.name(n), self.name(t));
                cj.push(format!(
                    r#"{{"cidx":{k},"induct":{t},"isUnsafe":false,"levelParams":[],"name":{n},"numFields":0,"numParams":0,"type":{ty}}}"#
                ));
            }
            let all = names(self, &[types[0].0]);
            let mut rj = Vec::new();
            for n in recs {
                let n = self.name(n);
                rj.push(format!(
                    r#"{{"all":{all:?},"isUnsafe":false,"k":false,"levelParams":[],"name":{n},"numIndices":0,"numMinors":0,"numMotives":1,"numParams":0,"rules":[],"type":{ty}}}"#
                ));
            }
            self.lines.push(format!(
                r#"{{"inductive":{{"ctors":[{}],"recs":[{}],"types":[{}]}}}}"#,
                cj.join(","),
                rj.join(","),
                tj.join(",")
            ));
        }

        /// A raw line.
        pub(crate) fn raw(&mut self, line: &str) {
            self.lines.push(line.to_string());
        }

        pub(crate) fn finish(&self) -> String {
            let mut s = self.lines.join("\n");
            s.push('\n');
            s
        }
    }
}
