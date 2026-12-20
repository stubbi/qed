//! The library index of a pinned library image (ADR 0057, decision 2 and Work 2;
//! docs/library-index.md): what `qed-index` writes for each module of the image, and the bounded
//! reader that turns its output into rows.
//!
//! `qed-index OUT MODULE...` (deploy/lean/index/QedIndex.lean) writes `qed.library-index/v1`: a
//! `meta` line, then for each module it was given, in that order, a `module` line, its `decl` and
//! `syntax` lines and an `end` line that counts them. [`Reader`] reads it one module at a time and
//! refuses a line over [`MAX_LINE_BYTES`] and a module over [`MAX_MODULE_BYTES`], a module out of
//! order or missing, counts that do not add up to the module's constants, and keys that do not
//! read ([`crate::search::keys`]). It applies QED's own rules again: a declaration that
//! [`crate::listing::auxiliary`] calls auxiliary, or whose axioms include `sorryAx`, is left out
//! here too and counted.
//!
//! The index is search data. No verdict, listing or attestation reads it: a wrong row costs an
//! agent a compile.

use std::collections::{BTreeMap, BTreeSet};
use std::io::BufRead;

use serde::{Deserialize, Serialize};

use crate::listing::{STANDARD_AXIOMS, auxiliary};
use crate::search::keys::{self, Key, KeyError};

/// The format `qed-index` writes.
pub const FORMAT: &str = "qed.library-index/v1";

/// The most bytes a line may have, its newline included (ADR 0057, decision 2).
pub const MAX_LINE_BYTES: usize = 1 << 20;

/// The most bytes the lines of one module may have together, from its `module` line to its `end`
/// line (ADR 0057, decision 2).
pub const MAX_MODULE_BYTES: u64 = 64 << 20;

/// The most declarations, syntax lines, imports or tokens one module may list. Lean's largest
/// modules declare a few thousand constants; this bound keeps a module's rows in memory small.
pub const MAX_ITEMS: usize = 1 << 20;

/// An image QED takes as given (ADR 0058, decision 1). The same table as
/// `qed_core::library_basis::GIVEN` of stubbi/qed#343; whichever of the two lands second makes
/// [`basis`] read that one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Given {
    pub environment: &'static str,
    pub image_sha256: &'static str,
}

pub const GIVEN: &[Given] = &[Given {
    environment: "v4.33.1-fc-9097e2f9",
    image_sha256: "ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef",
}];

/// The basis of a library image's rows (ADR 0058, decision 1): `given` for an image QED takes as
/// it is, `replayed` for any other.
pub fn basis(environment: &str, image_sha256: &str) -> &'static str {
    if GIVEN
        .iter()
        .any(|g| g.environment == environment && g.image_sha256 == image_sha256)
    {
        "given"
    } else {
        "replayed"
    }
}

/// The kinds of constant Lean has, as `qed-index` names them.
pub const KINDS: [&str; 8] = [
    "axiom",
    "definition",
    "theorem",
    "opaque",
    "quot",
    "inductive",
    "constructor",
    "recursor",
];

/// The first line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MetaLine {
    pub format: String,
    pub lean: Lean,
    pub modules: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lean {
    pub version: String,
    pub githash: String,
}

/// A module's first line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModuleLine {
    pub name: String,
    /// Its direct imports, as its `.olean` records them.
    pub imports: Vec<String>,
    /// The constants it declares, every one of them.
    pub constants: u64,
    /// The tokens it adds to Lean's parser.
    pub tokens: Vec<String>,
}

/// A key path as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PathLine {
    pub head: Option<String>,
    pub keys: Vec<String>,
    pub constants: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceLine {
    pub class: Option<String>,
    pub priority: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeprecatedLine {
    pub replacement: Option<String>,
}

/// A declaration a proof can name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeclLine {
    pub name: String,
    pub kind: String,
    #[serde(rename = "type")]
    pub type_text: Option<String>,
    pub signature: Option<String>,
    pub conclusion: Option<PathLine>,
    /// `eq` or `iff` when the conclusion is an `=` or an `↔`.
    pub relation: Option<String>,
    pub lhs: Option<PathLine>,
    pub rhs: Option<PathLine>,
    /// The constants of the statement: its conclusion's and its binders' types'.
    pub constants: Vec<String>,
    pub explicit_binders: Option<u32>,
    pub explicit_hypotheses: Option<u32>,
    pub axioms: Vec<String>,
    pub instance: Option<InstanceLine>,
    pub simp: bool,
    pub deprecated: Option<DeprecatedLine>,
    /// For a theorem, the theorems its proof cites that its type does not name.
    pub cites: Vec<String>,
    /// The line was too long and was written without its texts, keys and citations.
    pub truncated: bool,
    /// What Lean could not print or key, by part.
    pub errors: Vec<String>,
}

/// A parser the module adds to a syntax category.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyntaxLine {
    pub name: String,
    pub category: String,
    pub priority: u64,
    /// The namespace of a `scoped` parser.
    pub scope: Option<String>,
    pub tokens: Vec<String>,
}

/// What a module's constants that have no line were left out for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeftOut {
    /// A name with a part that starts with `_`: private and internal names.
    pub internal: u64,
    /// A name Lean generates for its own bookkeeping (`listing::auxiliary`).
    pub auxiliary: u64,
    /// The constant rests on `sorryAx`.
    pub sorry: u64,
}

impl LeftOut {
    pub fn total(&self) -> u64 {
        self.internal + self.auxiliary + self.sorry
    }
}

/// A module's last line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EndLine {
    pub module: String,
    pub declarations: u64,
    pub syntax: u64,
    pub truncated: u64,
    pub errors: u64,
    pub left_out: LeftOut,
}

/// One line of the output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Line {
    Meta(MetaLine),
    Module(ModuleLine),
    Decl(Box<DeclLine>),
    Syntax(SyntaxLine),
    End(EndLine),
}

/// A key path as the index stores it, read and checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Path {
    pub head: Option<String>,
    pub keys: Vec<Key>,
    pub constants: Vec<String>,
}

impl Path {
    fn read(p: PathLine) -> Result<Path, KeyError> {
        let keys = keys::parse_path(&p.keys)?;
        // The head and the constants are what the keys say, whatever the line says.
        let head = keys::head(&keys).map(str::to_string);
        let constants = keys::constants(&keys)
            .into_iter()
            .map(str::to_string)
            .collect();
        Ok(Path {
            head,
            keys,
            constants,
        })
    }

    /// The keys as the index stores them.
    pub fn encoded(&self) -> Vec<String> {
        keys::encode_path(&self.keys)
    }
}

/// A declaration's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Declaration {
    pub name: String,
    pub kind: String,
    pub type_text: Option<String>,
    pub signature: Option<String>,
    pub conclusion: Option<Path>,
    pub relation: Option<String>,
    pub lhs: Option<Path>,
    pub rhs: Option<Path>,
    pub constants: Vec<String>,
    pub explicit_binders: Option<u32>,
    pub explicit_hypotheses: Option<u32>,
    pub axioms: Vec<String>,
    /// Its axioms go beyond `propext`, `Classical.choice` and `Quot.sound`. Such a constant is
    /// kept and marked; `find_lemmas` leaves it out by default (ADR 0057, decision 2).
    pub nonstandard_axioms: bool,
    pub instance_class: Option<String>,
    pub instance_priority: Option<u64>,
    pub simp: bool,
    pub deprecated: bool,
    pub deprecated_by: Option<String>,
    pub cites: Vec<String>,
    pub truncated: bool,
    pub errors: Vec<String>,
}

/// A module as read: its line, its rows and what was left out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Module {
    pub name: String,
    pub imports: Vec<String>,
    pub constants: u64,
    pub tokens: Vec<String>,
    pub declarations: Vec<Declaration>,
    pub syntax: Vec<SyntaxLine>,
    /// What `qed-index` left out.
    pub left_out: LeftOut,
    /// Lines the reader left out by QED's own rules, which `qed-index` should have left out:
    /// auxiliary names and constants that rest on `sorryAx`. Zero when the two agree.
    pub dropped: LeftOut,
    pub truncated: u64,
    pub errors: u64,
    /// The module's bytes, its `module` and `end` lines included.
    pub bytes: u64,
    /// Its longest line, in bytes.
    pub longest_line: u64,
}

/// Why an output does not read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("the index cannot be read: {0}")]
    Io(#[from] std::io::Error),
    #[error("line {line} is longer than {MAX_LINE_BYTES} bytes")]
    LineTooLong { line: u64 },
    #[error("module {module} has more than {MAX_MODULE_BYTES} bytes")]
    ModuleTooLarge { module: String },
    #[error("line {line} is not a line of {FORMAT}: {why}")]
    Malformed { line: u64, why: String },
    #[error("line {line}: {why}")]
    Invalid { line: u64, why: String },
    #[error("the index ends before {0}")]
    Truncated(String),
}

/// Reads `qed-index`'s output one module at a time, within the bounds of this module.
pub struct Reader<R> {
    input: R,
    expected: Vec<String>,
    next: usize,
    line: u64,
    meta: Option<MetaLine>,
    buf: Vec<u8>,
}

impl<R: BufRead> Reader<R> {
    /// A reader of the output for `modules`, in that order. `lean_githash`, when given, must be
    /// the Lean build the output names.
    pub fn new(
        mut input: R,
        modules: &[String],
        lean_githash: Option<&str>,
    ) -> Result<Reader<R>, ReadError> {
        let mut buf = Vec::new();
        let mut line = 0;
        let first = next_line(&mut input, &mut buf, &mut line)?
            .ok_or_else(|| ReadError::Truncated("its first line".into()))?;
        let Line::Meta(meta) = parse(first, line)? else {
            return Err(ReadError::Invalid {
                line,
                why: "the first line is not the meta line".into(),
            });
        };
        if meta.format != FORMAT {
            return Err(ReadError::Invalid {
                line,
                why: format!("the format is {:?}, not {FORMAT}", meta.format),
            });
        }
        if meta.modules != modules {
            return Err(ReadError::Invalid {
                line,
                why: "the meta line names other modules than were asked for".into(),
            });
        }
        if let Some(g) = lean_githash
            && meta.lean.githash != g
        {
            return Err(ReadError::Invalid {
                line,
                why: format!(
                    "the index was written by Lean {}, not {g}",
                    meta.lean.githash
                ),
            });
        }
        Ok(Reader {
            input,
            expected: modules.to_vec(),
            next: 0,
            line,
            meta: Some(meta),
            buf,
        })
    }

    /// The meta line.
    pub fn meta(&self) -> Option<&MetaLine> {
        self.meta.as_ref()
    }

    /// The next module, or `None` after the last, once nothing follows it.
    pub fn next_module(&mut self) -> Result<Option<Module>, ReadError> {
        let Some(name) = self.expected.get(self.next).cloned() else {
            return match next_line(&mut self.input, &mut self.buf, &mut self.line)? {
                None => Ok(None),
                Some(_) => Err(ReadError::Invalid {
                    line: self.line,
                    why: "a line follows the last module".into(),
                }),
            };
        };
        self.next += 1;
        let mut bytes = 0u64;
        let mut longest = 0u64;
        let mut take = |len: usize, name: &str| -> Result<(), ReadError> {
            bytes += len as u64;
            longest = longest.max(len as u64);
            if bytes > MAX_MODULE_BYTES {
                return Err(ReadError::ModuleTooLarge {
                    module: name.to_string(),
                });
            }
            Ok(())
        };
        let raw = next_line(&mut self.input, &mut self.buf, &mut self.line)?
            .ok_or_else(|| ReadError::Truncated(format!("module {name}")))?;
        take(raw.len() + 1, &name)?;
        let Line::Module(m) = parse(raw, self.line)? else {
            return Err(self.invalid(format!("module {name} does not start with its module line")));
        };
        if m.name != name {
            return Err(self.invalid(format!("module {} comes where {name} should", m.name)));
        }
        if m.imports.len() > MAX_ITEMS || m.tokens.len() > MAX_ITEMS {
            return Err(self.invalid(format!("module {name} lists too many imports or tokens")));
        }
        let mut module = Module {
            name: name.clone(),
            imports: m.imports,
            constants: m.constants,
            tokens: m.tokens,
            declarations: Vec::new(),
            syntax: Vec::new(),
            left_out: LeftOut::default(),
            dropped: LeftOut::default(),
            truncated: 0,
            errors: 0,
            bytes: 0,
            longest_line: 0,
        };
        let mut names: BTreeSet<String> = BTreeSet::new();
        let mut decl_lines = 0u64;
        loop {
            let raw = next_line(&mut self.input, &mut self.buf, &mut self.line)?
                .ok_or_else(|| ReadError::Truncated(format!("the end of module {name}")))?;
            take(raw.len() + 1, &name)?;
            match parse(raw, self.line)? {
                Line::Decl(d) => {
                    decl_lines += 1;
                    if module.declarations.len() >= MAX_ITEMS {
                        return Err(self.invalid(format!("module {name} has too many lines")));
                    }
                    if !names.insert(d.name.clone()) {
                        return Err(self.invalid(format!("{} is declared twice", d.name)));
                    }
                    match self.declaration(*d)? {
                        Ok(row) => module.declarations.push(row),
                        Err(Dropped::Auxiliary) => module.dropped.auxiliary += 1,
                        Err(Dropped::Sorry) => module.dropped.sorry += 1,
                    }
                }
                Line::Syntax(s) => {
                    if module.syntax.len() >= MAX_ITEMS {
                        return Err(self.invalid(format!("module {name} has too many lines")));
                    }
                    if s.name.is_empty() || s.category.is_empty() {
                        return Err(self.invalid("a syntax line without a name or category".into()));
                    }
                    module.syntax.push(s);
                }
                Line::End(e) => {
                    if e.module != name {
                        return Err(self.invalid(format!("module {name} ends as {}", e.module)));
                    }
                    if e.declarations != decl_lines || e.syntax != module.syntax.len() as u64 {
                        return Err(self.invalid(format!(
                            "module {name} counts {} declarations and {} syntax lines, and has \
                             {decl_lines} and {}",
                            e.declarations,
                            e.syntax,
                            module.syntax.len()
                        )));
                    }
                    if e.declarations + e.left_out.total() != module.constants {
                        return Err(self.invalid(format!(
                            "module {name} declares {} constants, and its lines and what was left \
                             out make {}",
                            module.constants,
                            e.declarations + e.left_out.total()
                        )));
                    }
                    module.left_out = e.left_out;
                    module.truncated = e.truncated;
                    module.errors = e.errors;
                    break;
                }
                Line::Meta(_) | Line::Module(_) => {
                    return Err(self.invalid(format!("module {name} has no end line")));
                }
            }
        }
        module.bytes = bytes;
        module.longest_line = longest;
        Ok(Some(module))
    }

    fn invalid(&self, why: String) -> ReadError {
        ReadError::Invalid {
            line: self.line,
            why,
        }
    }

    /// The row of a declaration line, or why QED's rules leave it out.
    fn declaration(&self, d: DeclLine) -> Result<Result<Declaration, Dropped>, ReadError> {
        if d.name.is_empty() || !KINDS.contains(&d.kind.as_str()) {
            return Err(self.invalid(format!("{:?} is no declaration QED reads", d.name)));
        }
        if auxiliary(&d.name, &d.kind) {
            return Ok(Err(Dropped::Auxiliary));
        }
        if d.axioms.iter().any(|a| a == "sorryAx") {
            return Ok(Err(Dropped::Sorry));
        }
        let path = |p: Option<PathLine>, part: &str| -> Result<Option<Path>, ReadError> {
            p.map(Path::read)
                .transpose()
                .map_err(|e| self.invalid(format!("{} ({part}): {e}", d.name)))
        };
        let conclusion = path(d.conclusion, "conclusion")?;
        let lhs = path(d.lhs, "left side")?;
        let rhs = path(d.rhs, "right side")?;
        if let Some(r) = &d.relation
            && r != "eq"
            && r != "iff"
        {
            return Err(self.invalid(format!("{}: the relation {r:?}", d.name)));
        }
        let nonstandard_axioms = d
            .axioms
            .iter()
            .any(|a| !STANDARD_AXIOMS.contains(&a.as_str()));
        let mut constants = d.constants;
        constants.sort();
        constants.dedup();
        let mut axioms = d.axioms;
        axioms.sort();
        axioms.dedup();
        let mut cites = d.cites;
        cites.sort();
        cites.dedup();
        Ok(Ok(Declaration {
            name: d.name,
            kind: d.kind,
            type_text: d.type_text,
            signature: d.signature,
            conclusion,
            relation: d.relation,
            lhs,
            rhs,
            constants,
            explicit_binders: d.explicit_binders,
            explicit_hypotheses: d.explicit_hypotheses,
            axioms,
            nonstandard_axioms,
            instance_class: d.instance.as_ref().and_then(|i| i.class.clone()),
            instance_priority: d.instance.map(|i| i.priority),
            simp: d.simp,
            deprecated: d.deprecated.is_some(),
            deprecated_by: d.deprecated.and_then(|x| x.replacement),
            cites,
            truncated: d.truncated,
            errors: d.errors,
        }))
    }
}

enum Dropped {
    Auxiliary,
    Sorry,
}

/// The next line without its newline, at most [`MAX_LINE_BYTES`] with it; `None` at the end.
fn next_line<'b, R: BufRead>(
    input: &mut R,
    buf: &'b mut Vec<u8>,
    line: &mut u64,
) -> Result<Option<&'b [u8]>, ReadError> {
    use std::io::Read;
    buf.clear();
    *line += 1;
    let n = input
        .by_ref()
        .take(MAX_LINE_BYTES as u64 + 1)
        .read_until(b'\n', buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if n > MAX_LINE_BYTES {
        return Err(ReadError::LineTooLong { line: *line });
    }
    if buf.len() + 1 > MAX_LINE_BYTES {
        return Err(ReadError::LineTooLong { line: *line });
    }
    Ok(Some(buf.as_slice()))
}

fn parse(raw: &[u8], line: u64) -> Result<Line, ReadError> {
    serde_json::from_slice(raw).map_err(|e| ReadError::Malformed {
        line,
        why: e.to_string(),
    })
}

/// Read a whole output for `modules`: every module, in order.
pub fn read_all<R: BufRead>(
    input: R,
    modules: &[String],
    lean_githash: Option<&str>,
) -> Result<Vec<Module>, ReadError> {
    let mut r = Reader::new(input, modules, lean_githash)?;
    let mut out = Vec::with_capacity(modules.len());
    while let Some(m) = r.next_module()? {
        out.push(m);
    }
    Ok(out)
}

/// How many declarations of `modules` cite each name: each citing declaration counts once.
pub fn use_counts<'a>(modules: impl IntoIterator<Item = &'a Module>) -> BTreeMap<String, u64> {
    let mut out: BTreeMap<String, u64> = BTreeMap::new();
    for m in modules {
        for d in &m.declarations {
            for c in &d.cites {
                *out.entry(c.clone()).or_default() += 1;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
