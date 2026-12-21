//! The library name table, `qed.library-name-table/v1` (docs/export-format.md, "The library name
//! table"): what QED trusts about each constant of a pinned library image, keyed on the image's
//! digest alone (ADR 0056, decision 2).
//!
//! [`build`] makes it from `qed-export --library`, which writes the delta export of every module of
//! the library, each after its imports. Trusted code runs it once per image. It reads each module
//! with QED's own reader ([`crate::export`]) and settles the module's `extern` lines against the
//! modules already read, within the module's import closure, under ADR 0055's rule: a name that
//! several modules of the closure declare resolves only when their `closure_sha256` values are
//! identical, and a name declared only outside the closure does not resolve.
//!
//! [`Table`] reads a table from a file without loading it. Its constants are sorted by name, and
//! its index section holds the name and place of every [`STRIDE`]th of them: a lookup searches the
//! index in memory, then reads the one stretch of at most [`STRIDE`] lines the name can be in. The
//! reader of a submission runs in the analysis child, whose address space is limited, so it never
//! holds the whole table.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::export::{Export, ExternFacts, Hash, Kind, Limits, hx};

/// The format this module writes and reads.
pub const FORMAT: &str = "qed.library-name-table/v1";

/// Every how many lines of the constants and display sections the index section names one.
pub const STRIDE: u64 = 32;

/// The longest stretch of lines between two index lines that [`Table`] reads. Each of its lines is
/// one name and its declarations, so a stretch this long is a broken table.
const MAX_STRETCH_BYTES: u64 = 16 << 20;

/// Line 1 of a table. Its fields are in the order of their names, so it is written with its keys
/// sorted, as every line of the table is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub constants: u64,
    pub display: u64,
    pub environment: String,
    pub exporter: String,
    pub format: String,
    pub image: String,
    pub lean: Lean,
    pub modules: u64,
    pub sections: Sections,
    /// [`STRIDE`] when the table was written.
    pub stride: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lean {
    pub githash: String,
    pub version: String,
}

/// The size in bytes of each section that follows the header, in this order: modules, constants,
/// display names, index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sections {
    pub constants: u64,
    pub display: u64,
    pub index: u64,
    pub modules: u64,
}

/// A line of the modules section: a module and the line numbers of its direct imports.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModuleLine {
    pub imports: Vec<u32>,
    pub module: String,
}

/// What one module declares under a name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decl {
    pub axioms: Vec<String>,
    /// The binder kinds of the type's leading `∀`s ([`Export::binder_kinds`]).
    pub binders: String,
    pub closure: String,
    pub kind: String,
    #[serde(rename = "levelParams")]
    pub level_params: Vec<String>,
    /// The module's line number in the modules section.
    pub module: u32,
    /// Whether its closure mentions `Lean.reduceBool` or `Lean.reduceNat` ([`Export::native`]);
    /// absent when it does not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub native: bool,
    pub statement: String,
    #[serde(rename = "type")]
    pub ty: String,
    /// The value's hash, for a definition, theorem or opaque; absent for every other kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

impl Decl {
    /// The closure hash and axioms an `extern` line that resolves here takes.
    pub fn facts(&self) -> Result<ExternFacts, String> {
        Ok(ExternFacts {
            closure: unhex(&self.closure)?,
            axioms: self.axioms.clone(),
            native: self.native,
        })
    }
}

/// A line of the constants section: a name and every module that declares it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConstLine {
    pub decls: Vec<Decl>,
    pub name: String,
}

/// A line of the display section: a display name and the private names that display as it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayLine {
    pub display: String,
    pub names: Vec<String>,
}

/// A line of the index section: the key of a line of the constants or display section, and where
/// that line starts, in bytes from the start of its section.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexLine {
    pub at: u64,
    pub key: String,
    /// `constants` or `display`.
    pub section: String,
}

/// What a name resolves to within a set of modules.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Resolution {
    /// No module of the set declares it.
    None,
    /// One declaration, or several with the same closure hash (the first of them).
    One(Decl),
    /// Several modules of the set declare it with different closure hashes.
    Ambiguous(Vec<Decl>),
}

/// Resolve among the declarations of a name those whose module is in `closure` (by module line
/// number).
pub fn resolve(decls: &[Decl], closure: &[bool]) -> Resolution {
    let inside: Vec<&Decl> = decls
        .iter()
        .filter(|d| closure.get(d.module as usize).copied().unwrap_or(false))
        .collect();
    match inside.first() {
        None => Resolution::None,
        Some(first) if inside.iter().all(|d| d.closure == first.closure) => {
            Resolution::One((*first).clone())
        }
        Some(_) => Resolution::Ambiguous(inside.into_iter().cloned().collect()),
    }
}

/// The modules `roots` reach through their imports, themselves included, as a set of module line
/// numbers. `imports` gives each module's direct imports; every import is an earlier module.
pub fn closure_of(imports: &[Vec<u32>], roots: &[u32]) -> Vec<bool> {
    let mut seen = vec![false; imports.len()];
    let mut stack: Vec<u32> = roots.to_vec();
    while let Some(m) = stack.pop() {
        let Some(s) = seen.get_mut(m as usize) else {
            continue;
        };
        if !*s {
            *s = true;
            stack.extend(&imports[m as usize]);
        }
    }
    seen
}

/// What [`build`] read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    pub modules: usize,
    pub constants: usize,
    pub declarations: usize,
    pub display: usize,
    pub sha256: String,
    pub bytes: u64,
}

/// The table as it is built: every module read so far, and what each declares.
struct Builder {
    modules: Vec<ModuleLine>,
    module_index: HashMap<String, u32>,
    closures: Vec<Vec<bool>>,
    consts: BTreeMap<String, Vec<Decl>>,
    lean: Option<Lean>,
    limits: Limits,
}

impl Builder {
    fn add_module(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut e = Export::parse(bytes, self.limits).map_err(|e| e.to_string())?;
        let Some(header) = e.meta.delta.clone() else {
            return Err("a module of the library stream is not a delta export".into());
        };
        let m = &header.module;
        let lean = Lean {
            githash: e.meta.lean_githash.clone(),
            version: e.meta.lean_version.clone(),
        };
        match &self.lean {
            None => self.lean = Some(lean),
            Some(l) if *l == lean => {}
            Some(l) => {
                return Err(format!(
                    "{m} was exported by Lean {} ({}), the modules before it by {} ({})",
                    lean.version, lean.githash, l.version, l.githash
                ));
            }
        }
        if self.module_index.contains_key(m) {
            return Err(format!("{m} is in the library stream twice"));
        }
        let mut imports = Vec::with_capacity(header.imports.len());
        for i in &header.imports {
            let Some(&k) = self.module_index.get(i) else {
                return Err(format!("{m} imports {i}, which comes later or not at all"));
            };
            imports.push(k);
        }
        let index = self.modules.len() as u32;
        let mut closure = vec![false; self.modules.len() + 1];
        closure[index as usize] = true;
        for &k in &imports {
            for (j, &x) in self.closures[k as usize].iter().enumerate() {
                closure[j] |= x;
            }
        }
        // Settle each extern line against the modules of the closure read so far, and check its
        // type against the one the declaring module gave.
        let mut failure: Option<String> = None;
        let consts = &self.consts;
        let settle = |c: &crate::export::Const, ty: Hash| -> Result<ExternFacts, String> {
            let decls = consts.get(&c.name).map(Vec::as_slice).unwrap_or_default();
            match resolve(decls, &closure) {
                Resolution::None => Err(format!(
                    "{m} refers to {}, which no module of its closure declares",
                    c.name
                )),
                Resolution::Ambiguous(_) => Err(format!(
                    "{m} refers to {}, which modules of its closure declare differently",
                    c.name
                )),
                Resolution::One(d) => {
                    if d.level_params != c.level_params || d.ty != hx(&ty) {
                        return Err(format!(
                            "{m} gives {} another type than the module that declares it",
                            c.name
                        ));
                    }
                    d.facts()
                }
            }
        };
        let types: HashMap<usize, Hash> = e
            .externs()
            .map(|i| (i, e.type_hash(&e.consts[i])))
            .collect();
        let by_name: HashMap<String, usize> =
            e.externs().map(|i| (e.consts[i].name.clone(), i)).collect();
        e.settle_externs(|c| {
            let i = by_name[&c.name];
            match settle(c, types[&i]) {
                Ok(f) => Some(f),
                Err(msg) => {
                    failure.get_or_insert(msg);
                    None
                }
            }
        })
        .map_err(|msg| failure.clone().unwrap_or(msg))?;
        for (i, c) in e.consts.iter().enumerate() {
            if c.kind == Kind::Extern {
                continue;
            }
            let decl = Decl {
                axioms: e.axioms(i),
                binders: e.binder_kinds(i),
                closure: hx(&e.closure_hash(i)),
                kind: c.kind.as_str().to_string(),
                level_params: c.level_params.clone(),
                module: index,
                native: e.native(i),
                statement: hx(&e.statement_hash(i)),
                ty: hx(&e.type_hash(c)),
                value: e.value_hash(c).map(|v| hx(&v)),
            };
            self.consts.entry(c.name.clone()).or_default().push(decl);
        }
        self.module_index.insert(m.clone(), index);
        self.modules.push(ModuleLine {
            imports,
            module: m.clone(),
        });
        self.closures.push(closure);
        Ok(())
    }

    fn write<W: Write>(self, image: &str, environment: &str, out: W) -> Result<Built, String> {
        let lean = self.lean.clone().unwrap_or(Lean {
            githash: String::new(),
            version: String::new(),
        });
        write_table(
            &self.modules,
            self.consts.into_iter(),
            lean,
            image,
            environment,
            out,
        )
    }
}

/// Write a table of `modules` and `consts` (sorted by name) to `out`.
fn write_table<W: Write>(
    modules: &[ModuleLine],
    consts: impl Iterator<Item = (String, Vec<Decl>)>,
    lean: Lean,
    image: &str,
    environment: &str,
    mut out: W,
) -> Result<Built, String> {
    let mut module_bytes = Vec::new();
    for m in modules {
        line(&mut module_bytes, m)?;
    }
    let mut constants = Vec::new();
    let mut index = Vec::new();
    let mut display: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let (mut count, mut declarations) = (0u64, 0usize);
    for (name, decls) in consts {
        if count.is_multiple_of(STRIDE) {
            let at = constants.len() as u64;
            line(&mut index, &index_line(at, &name, "constants"))?;
        }
        declarations += decls.len();
        count += 1;
        if name.starts_with("_private.") {
            display
                .entry(crate::pretty::display_name(&name))
                .or_default()
                .push(name.clone());
        }
        line(&mut constants, &ConstLine { decls, name })?;
    }
    let mut display_bytes = Vec::new();
    for (k, (d, names)) in display.iter().enumerate() {
        if (k as u64).is_multiple_of(STRIDE) {
            let at = display_bytes.len() as u64;
            line(&mut index, &index_line(at, d, "display"))?;
        }
        line(
            &mut display_bytes,
            &DisplayLine {
                display: d.clone(),
                names: names.clone(),
            },
        )?;
    }
    let header = Header {
        constants: count,
        display: display.len() as u64,
        environment: environment.to_string(),
        exporter: crate::export::DELTA_FORMAT.to_string(),
        format: FORMAT.to_string(),
        image: image.to_string(),
        lean,
        modules: modules.len() as u64,
        sections: Sections {
            constants: constants.len() as u64,
            display: display_bytes.len() as u64,
            index: index.len() as u64,
            modules: module_bytes.len() as u64,
        },
        stride: STRIDE,
    };
    let mut head = Vec::new();
    line(&mut head, &header)?;
    let mut sha = sha2::Sha256::new();
    use sha2::Digest;
    let mut bytes = 0u64;
    for part in [&head, &module_bytes, &constants, &display_bytes, &index] {
        sha.update(part);
        bytes += part.len() as u64;
        out.write_all(part).map_err(|e| e.to_string())?;
    }
    out.flush().map_err(|e| e.to_string())?;
    Ok(Built {
        modules: modules.len(),
        constants: count as usize,
        declarations,
        display: display.len(),
        sha256: hex::encode(sha.finalize()),
        bytes,
    })
}

fn index_line(at: u64, key: &str, section: &str) -> IndexLine {
    IndexLine {
        at,
        key: key.to_string(),
        section: section.to_string(),
    }
}

fn line<T: Serialize>(out: &mut Vec<u8>, v: &T) -> Result<(), String> {
    serde_json::to_writer(&mut *out, v).map_err(|e| e.to_string())?;
    out.push(b'\n');
    Ok(())
}

fn unhex(s: &str) -> Result<Hash, String> {
    let v = hex::decode(s).map_err(|e| format!("{s:?} is not hex: {e}"))?;
    v.try_into().map_err(|_| format!("{s:?} is not a SHA-256"))
}

/// Build a table from the library stream `stream` (`qed-export --library`) and write it to `out`.
/// `image` is the library image's digest and `environment` its environment id; both go in the
/// header. Each module of the stream is held whole while it is read, within `limits`.
pub fn build<R: BufRead, W: Write>(
    mut stream: R,
    image: &str,
    environment: &str,
    limits: Limits,
    out: W,
) -> Result<Built, String> {
    let mut b = Builder {
        modules: Vec::new(),
        module_index: HashMap::new(),
        closures: Vec::new(),
        consts: BTreeMap::new(),
        lean: None,
        limits,
    };
    let mut module: Vec<u8> = Vec::new();
    let mut buf: Vec<u8> = Vec::new();
    let mut line_no = 0u64;
    loop {
        buf.clear();
        let n = stream
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if n > limits.max_line_bytes {
            return Err(format!(
                "line {} of the library stream is too long",
                line_no + 1
            ));
        }
        line_no += 1;
        if n == 0 || buf.starts_with(b"{\"meta\"") {
            if !module.is_empty() {
                b.add_module(&module)
                    .map_err(|e| format!("before line {line_no} of the library stream: {e}"))?;
                module.clear();
            }
            if n == 0 {
                break;
            }
        } else if module.is_empty() {
            return Err("the library stream does not start with a meta line".into());
        }
        module.extend_from_slice(&buf);
        if module.len() as u64 > limits.max_bytes {
            return Err(format!(
                "a module of the library stream is larger than {} bytes",
                limits.max_bytes
            ));
        }
    }
    if b.modules.is_empty() {
        return Err("the library stream is empty".into());
    }
    b.write(image, environment, out)
}

/// Settle the `extern` lines of delta export `e` against `table`, within the closure of the
/// table modules that `e`'s header imports. Every extern must resolve to one declaration of the
/// closure with the type and universe parameters the export gives it; the error names the first
/// that does not. A header import the table does not have is an error too: here every import is a
/// library module (registry modules are the reader's, ADR 0056 decision 6).
pub fn settle_from_table(table: &Table, e: &mut Export) -> Result<(), String> {
    let Some(header) = e.meta.delta.clone() else {
        return Err("not a delta export".into());
    };
    let mut roots = Vec::new();
    for i in &header.imports {
        match table.module(i) {
            Some(k) => roots.push(k),
            None => return Err(format!("the name table has no module {i}")),
        }
    }
    let closure = table.closure(&roots);
    let mut facts: HashMap<usize, ExternFacts> = HashMap::new();
    for i in e.externs().collect::<Vec<_>>() {
        let c = &e.consts[i];
        let decls = table.lookup(&c.name)?.map(|l| l.decls).unwrap_or_default();
        let d = match resolve(&decls, &closure) {
            Resolution::One(d) => d,
            Resolution::None => {
                return Err(format!("{} resolves to no module of the closure", c.name));
            }
            Resolution::Ambiguous(_) => {
                return Err(format!("{} resolves to two different declarations", c.name));
            }
        };
        if d.level_params != c.level_params || d.ty != hx(&e.type_hash(c)) {
            return Err(format!(
                "the export gives {} another type than the library",
                c.name
            ));
        }
        facts.insert(i, d.facts()?);
    }
    let by_name: HashMap<String, usize> =
        e.externs().map(|i| (e.consts[i].name.clone(), i)).collect();
    e.settle_externs(|c| facts.get(&by_name[&c.name]).cloned())
}

/// What [`compare_with_whole`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    /// The delta export's own declarations compared.
    pub declarations: usize,
    /// Those whose closure hash, statement hash, type hash or axioms differ, with what differs.
    pub differ: Vec<String>,
    /// Own declarations of the delta export that the whole export does not have.
    pub missing: Vec<String>,
}

/// The library constants whose record in `table` does not hash as the whole export `whole` has
/// them: closure, statement or axioms differ, or no record has the whole export's type. Those whose
/// own mentions all agree come first, since a difference is theirs, not inherited. At most `max`.
pub fn library_differences(
    table: &Table,
    whole: &Export,
    max: usize,
) -> Result<Vec<String>, String> {
    let mut differ: HashMap<usize, Vec<&'static str>> = HashMap::new();
    for (i, c) in whole.consts.iter().enumerate() {
        let Some(line) = table.lookup(&c.name)? else {
            continue;
        };
        let ty = hx(&whole.type_hash(c));
        let Some(d) = line.decls.iter().find(|d| d.ty == ty) else {
            differ.insert(i, vec!["type"]);
            continue;
        };
        let mut what = Vec::new();
        if d.closure != hx(&whole.closure_hash(i)) {
            what.push("closure");
        }
        if d.statement != hx(&whole.statement_hash(i)) {
            what.push("statement");
        }
        if d.axioms != whole.axioms(i) {
            what.push("axioms");
        }
        if !what.is_empty() {
            differ.insert(i, what);
        }
    }
    let mut out: Vec<(usize, String)> = differ
        .iter()
        .map(|(&i, what)| {
            let c = &whole.consts[i];
            let inherited: Vec<&str> = whole
                .refs(i)
                .filter(|r| differ.contains_key(r))
                .map(|r| whole.consts[r].name.as_str())
                .collect();
            let line = format!(
                "{} ({}): {}{}",
                c.name,
                c.kind.as_str(),
                what.join(", "),
                if inherited.is_empty() {
                    String::new()
                } else {
                    format!(", mentions {}", inherited.join(", "))
                }
            );
            (inherited.len(), line)
        })
        .collect();
    out.sort();
    Ok(out.into_iter().take(max).map(|(_, l)| l).collect())
}

/// Compare every own declaration of the settled delta export `delta` with the declaration of the
/// same name in `whole`, a whole export of the same module: closure, statement and type hashes and
/// axioms must be equal.
pub fn compare_with_whole(delta: &Export, whole: &Export) -> Comparison {
    let mut out = Comparison::default();
    for (i, c) in delta.consts.iter().enumerate() {
        if c.kind == Kind::Extern {
            continue;
        }
        out.declarations += 1;
        let Some(j) = whole.index_of(&c.name) else {
            out.missing.push(c.name.clone());
            continue;
        };
        let w = &whole.consts[j];
        let mut what = Vec::new();
        if delta.closure_hash(i) != whole.closure_hash(j) {
            what.push("closure");
        }
        if delta.statement_hash(i) != whole.statement_hash(j) {
            what.push("statement");
        }
        if delta.type_hash(c) != whole.type_hash(w) {
            what.push("type");
        }
        if delta.axioms(i) != whole.axioms(j) {
            what.push("axioms");
        }
        if !what.is_empty() {
            // What a difference comes from: the value, and the constants mentioned whose closure
            // hashes differ between the two.
            if delta.value_hash(c) != whole.value_hash(w) {
                what.push("value");
            }
            let mut refs: Vec<String> = Vec::new();
            for r in delta.refs(i) {
                let n = &delta.consts[r].name;
                let other = whole.index_of(n).map(|k| whole.closure_hash(k));
                if other != Some(delta.closure_hash(r)) {
                    refs.push(format!("{n} ({})", delta.consts[r].kind.as_str()));
                }
            }
            if !refs.is_empty() {
                what.push("mentions");
            }
            out.differ.push(format!(
                "{} ({}): {}{}",
                c.name,
                c.kind.as_str(),
                what.join(", "),
                if refs.is_empty() {
                    String::new()
                } else {
                    format!(" {}", refs.join(", "))
                }
            ));
        }
    }
    out
}

/// Check that the file at `path` has SHA-256 `expected`, the table's as the image's record gives
/// it. A file this process has checked before, by path, size and modification time, is not read
/// again: a reading runs in a child the worker starts for it, and the worker checks the table
/// once.
pub fn check_sha256(path: &Path, expected: &str) -> Result<(), String> {
    use sha2::Digest;
    use std::sync::{Mutex, OnceLock};
    type Seen = HashMap<std::path::PathBuf, (u64, std::time::SystemTime, String)>;
    static CHECKED: OnceLock<Mutex<Seen>> = OnceLock::new();
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mtime = meta.modified().map_err(|e| e.to_string())?;
    let seen = CHECKED.get_or_init(|| Mutex::new(HashMap::new()));
    let known = seen
        .lock()
        .ok()
        .and_then(|m| m.get(path).cloned())
        .filter(|(len, at, _)| *len == meta.len() && *at == mtime)
        .map(|(_, _, sha)| sha);
    let sha = match known {
        Some(sha) => sha,
        None => {
            let mut file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut h = sha2::Sha256::new();
            std::io::copy(&mut file, &mut h).map_err(|e| format!("{}: {e}", path.display()))?;
            let sha = hex::encode(h.finalize());
            if let Ok(mut m) = seen.lock() {
                m.insert(path.to_path_buf(), (meta.len(), mtime, sha.clone()));
            }
            sha
        }
    };
    if sha != expected {
        return Err(format!(
            "the name table {} has SHA-256 {sha}, not {expected}",
            path.display()
        ));
    }
    Ok(())
}

/// A table on disk. [`Table::open`] reads its header, modules and index; a lookup reads one
/// stretch of lines.
pub struct Table {
    file: File,
    pub header: Header,
    pub modules: Vec<ModuleLine>,
    module_index: HashMap<String, u32>,
    constants: Section,
    display: Section,
}

/// The registry's view of an immutable library mount. Open once when loading
/// the profile. The table and every lookup use the exact descriptor hashed here.
pub struct CountingTable(Table);

impl CountingTable {
    pub fn open(path: &Path, sha256: &str, environment: &str, image: &str) -> Result<Self, String> {
        use sha2::Digest;
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let mut hash = sha2::Sha256::new();
        std::io::copy(&mut file, &mut hash).map_err(|e| e.to_string())?;
        if hex::encode(hash.finalize()) != sha256 {
            return Err("unrecognized registry name table".into());
        }
        let table = Table::from_file(file)?;
        if table.header.image != image
            || table.header.environment != environment
            || qed_core::library_replay::image_sha256(image).is_none()
        {
            return Err("registry table differs from the mounted environment".into());
        }
        Ok(Self(table))
    }

    fn clash(
        &self,
        c: &qed_core::registry_entries::counting::ConstantFacts,
    ) -> Result<Option<String>, String> {
        if let Some(line) = self.0.lookup(&c.name)? {
            let copy = c.copy
                && c.kind == qed_core::registry_entries::ConstantKind::Theorem
                && crate::delta::same_as_library(
                    &line.decls,
                    &c.levels,
                    &c.type_sha256,
                    c.value_sha256.as_deref(),
                );
            return Ok((!copy).then(|| c.name.clone()));
        }
        // A successor's new private helper may print just like an older declaration.
        // Counting lacks the resolution evidence needed to exempt a re-realized helper.
        // Require a fresh check instead of granting that exception from hashes alone.
        let display = crate::pretty::display_name(&c.name);
        if display != c.name && self.0.lookup(&display)?.is_some() {
            return Ok(Some(display));
        }
        Ok(self
            .0
            .private_names_displayed_as(&display)?
            .into_iter()
            .next())
    }
}

impl qed_core::registry_entries::counting::LibraryImage for CountingTable {
    fn digest(&self) -> &str {
        &self.0.header.image
    }

    fn closure_sha256(&self, module: &str, name: &str) -> Option<String> {
        let id = self.0.module(module)?;
        let line = self.0.lookup(name).ok()??;
        let mut decls = line.decls.iter().filter(|d| d.module == id);
        let first = decls.next()?;
        decls.next().is_none().then(|| first.closure.clone())
    }

    fn name_conflict(
        &self,
        c: &qed_core::registry_entries::counting::ConstantFacts,
    ) -> Option<String> {
        // The trait uses None for no conflict. An unreadable section must block reuse.
        self.clash(c).unwrap_or_else(|_| Some(c.name.clone()))
    }
}

/// Where a section of sorted lines is in the file, and the key and place of every [`STRIDE`]th
/// line of it, by byte offset in the file.
struct Section {
    end: u64,
    index: Vec<(String, u64)>,
}

impl Section {
    /// Check the index lines of a section of `lines` lines that runs from `start` to `end`.
    fn new(
        name: &str,
        start: u64,
        end: u64,
        lines: u64,
        stride: u64,
        index: Vec<IndexLine>,
    ) -> Result<Section, String> {
        let want = lines.div_ceil(stride);
        if index.len() as u64 != want {
            return Err(format!(
                "the name table's index has {} lines for its {name} section, not {want}",
                index.len()
            ));
        }
        let mut out: Vec<(String, u64)> = Vec::with_capacity(index.len());
        for (k, i) in index.into_iter().enumerate() {
            let at = start + i.at;
            let in_order = match out.last() {
                None => i.at == 0,
                Some((key, last)) => *key < i.key && *last < at,
            };
            if !in_order || at >= end {
                return Err(format!(
                    "line {k} of the name table's index for its {name} section is out of order"
                ));
            }
            out.push((i.key, at));
        }
        Ok(Section { end, index: out })
    }

    /// Where the lines that `key` can be among start and end: from the last index line whose key is
    /// at most `key` to the next index line. `None` when `key` comes before every line.
    fn stretch(&self, key: &str) -> Option<(u64, u64)> {
        let k = self.index.partition_point(|(k, _)| k.as_str() <= key);
        let (_, from) = self.index.get(k.checked_sub(1)?)?;
        let to = self.index.get(k).map_or(self.end, |(_, at)| *at);
        Some((*from, to))
    }
}

/// The key of a constants line, read without its declarations.
#[derive(Deserialize)]
struct ConstKey {
    name: String,
}

/// The key of a display line, read without its names.
#[derive(Deserialize)]
struct DisplayKey {
    display: String,
}

impl Table {
    /// Open the table at `path` and read its header, modules and index.
    pub fn open(path: &Path) -> Result<Table, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_file(file)
    }

    fn from_file(file: File) -> Result<Table, String> {
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        let (first, head_len) = read_line_at(&file, 0, len)?;
        let header: Header =
            serde_json::from_slice(&first).map_err(|e| format!("the name table's header: {e}"))?;
        if header.format != FORMAT {
            return Err(format!("the name table is {}, not {FORMAT}", header.format));
        }
        if header.stride == 0 {
            return Err("the name table's stride is 0".into());
        }
        let s = header.sections;
        let modules_at = head_len;
        let constants_at = modules_at + s.modules;
        let display_at = constants_at + s.constants;
        let index_at = display_at + s.display;
        let end = index_at + s.index;
        if end != len {
            return Err(format!(
                "the name table has {len} bytes, its header says {end}"
            ));
        }
        let mut modules = Vec::with_capacity(header.modules as usize);
        let mut module_index = HashMap::new();
        for bytes in lines_of(&read_at(&file, modules_at, constants_at)?)? {
            let m: ModuleLine = serde_json::from_slice(bytes)
                .map_err(|e| format!("a module line of the name table: {e}"))?;
            if m.imports.iter().any(|&i| i as usize >= modules.len()) {
                return Err(format!(
                    "{} imports a module that does not come before it",
                    m.module
                ));
            }
            module_index.insert(m.module.clone(), modules.len() as u32);
            modules.push(m);
        }
        if modules.len() as u64 != header.modules {
            return Err("the name table's modules are not as many as its header says".into());
        }
        let (mut of_constants, mut of_display) = (Vec::new(), Vec::new());
        for bytes in lines_of(&read_at(&file, index_at, end)?)? {
            let i: IndexLine = serde_json::from_slice(bytes)
                .map_err(|e| format!("an index line of the name table: {e}"))?;
            match i.section.as_str() {
                "constants" if of_display.is_empty() => of_constants.push(i),
                "display" => of_display.push(i),
                _ => {
                    return Err(format!(
                        "an index line of the name table names {:?}",
                        i.section
                    ));
                }
            }
        }
        let constants = Section::new(
            "constants",
            constants_at,
            display_at,
            header.constants,
            header.stride,
            of_constants,
        )?;
        let display = Section::new(
            "display",
            display_at,
            index_at,
            header.display,
            header.stride,
            of_display,
        )?;
        Ok(Table {
            file,
            header,
            modules,
            module_index,
            constants,
            display,
        })
    }

    /// The line number of module `name`.
    pub fn module(&self, name: &str) -> Option<u32> {
        self.module_index.get(name).copied()
    }

    /// The modules that `roots` (by line number) reach, themselves included.
    pub fn closure(&self, roots: &[u32]) -> Vec<bool> {
        let imports: Vec<Vec<u32>> = self.modules.iter().map(|m| m.imports.clone()).collect();
        closure_of(&imports, roots)
    }

    /// Every declaration of `name`, or `None` when no module declares it.
    pub fn lookup(&self, name: &str) -> Result<Option<ConstLine>, String> {
        self.find(&self.constants, name, |bytes| {
            serde_json::from_slice::<ConstKey>(bytes)
                .map(|k| k.name)
                .map_err(|e| format!("a constant line: {e}"))
        })
    }

    /// The private names that display as `display`.
    pub fn private_names_displayed_as(&self, display: &str) -> Result<Vec<String>, String> {
        let found: Option<DisplayLine> = self.find(&self.display, display, |bytes| {
            serde_json::from_slice::<DisplayKey>(bytes)
                .map(|k| k.display)
                .map_err(|e| format!("a display line: {e}"))
        })?;
        Ok(found.map(|d| d.names).unwrap_or_default())
    }

    /// The line of `section` whose key is `key`: one read of the stretch the index gives, then a
    /// binary search over its lines that reads only their keys until it finds the line.
    fn find<T: serde::de::DeserializeOwned>(
        &self,
        section: &Section,
        key: &str,
        key_of: impl Fn(&[u8]) -> Result<String, String>,
    ) -> Result<Option<T>, String> {
        let Some((from, to)) = section.stretch(key) else {
            return Ok(None);
        };
        if to - from > MAX_STRETCH_BYTES {
            return Err(format!(
                "the name table has a stretch of {} bytes between two index lines",
                to - from
            ));
        }
        let bytes = read_at(&self.file, from, to)?;
        let lines = lines_of(&bytes)?;
        let (mut lo, mut hi) = (0, lines.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            match key_of(lines[mid])?.as_str().cmp(key) {
                std::cmp::Ordering::Equal => {
                    return serde_json::from_slice(lines[mid])
                        .map(Some)
                        .map_err(|e| format!("a line of the name table: {e}"));
                }
                std::cmp::Ordering::Less => lo = mid + 1,
                std::cmp::Ordering::Greater => hi = mid,
            }
        }
        Ok(None)
    }
}

/// The bytes of `file` from `from` to `to`.
fn read_at(file: &File, from: u64, to: u64) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; (to - from) as usize];
    file.read_exact_at(&mut out, from)
        .map_err(|e| format!("the name table at byte {from}: {e}"))?;
    Ok(out)
}

/// The lines of `bytes`, each without its newline. Every line must end with one.
fn lines_of(bytes: &[u8]) -> Result<Vec<&[u8]>, String> {
    if bytes.last().is_some_and(|&b| b != b'\n') {
        return Err("a section of the name table does not end with a newline".into());
    }
    let mut out: Vec<&[u8]> = bytes.split(|&b| b == b'\n').collect();
    out.pop();
    Ok(out)
}

/// The line that starts at `at`, without its newline, and where the next one starts. The line
/// must end before `limit`.
fn read_line_at(file: &File, at: u64, limit: u64) -> Result<(Vec<u8>, u64), String> {
    let mut out = Vec::new();
    let mut pos = at;
    let mut buf = [0u8; 8192];
    while pos < limit {
        let want = ((limit - pos) as usize).min(buf.len());
        let n = file
            .read_at(&mut buf[..want], pos)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&buf[..i]);
            return Ok((out, pos + i as u64 + 1));
        }
        out.extend_from_slice(&buf[..n]);
        pos += n as u64;
    }
    Err(format!("the name table has no whole line at byte {at}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export::testing::W;

    /// Module `A`: `def T : Type := Prop`, `axiom ax : T`, `theorem t1 : T := ax`, a private
    /// theorem, and a polymorphic `id'` with an implicit binder.
    fn module_a() -> String {
        let mut w = W::delta("A", &[]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        let prop = w.prop();
        w.def("T", &[], ty1, prop);
        let t = w.c("T", &[]);
        w.axiom("ax", &[], t);
        let ax = w.c("ax", &[]);
        w.thm("t1", &[], t, ax);
        let t1 = w.c("t1", &[]);
        w.thm("_private.A.0.secret", &[], t, t1);
        let u = w.param("u");
        let su = w.sort(u);
        let b0 = w.bvar(0);
        let b1 = w.bvar(1);
        let arrow = w.pi("x", "default", b0, b1);
        let ty = w.pi("α", "implicit", su, arrow);
        let body = w.lam("x", "default", b0, b0);
        let val = w.lam("α", "implicit", su, body);
        w.def("id'", &["u"], ty, val);
        w.finish()
    }

    /// Module `B`, importing `A`: `theorem t2 : T := t1`.
    fn module_b() -> String {
        let mut w = W::delta("B", &["A"]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        w.ext("T", &[], ty1);
        let t = w.c("T", &[]);
        w.ext("t1", &[], t);
        let t1 = w.c("t1", &[]);
        w.thm("t2", &[], t, t1);
        w.finish()
    }

    /// `B` and everything it rests on, as one whole export.
    fn whole_b() -> String {
        let mut w = W::whole();
        let one = w.succ(0);
        let ty1 = w.sort(one);
        let prop = w.prop();
        w.def("T", &[], ty1, prop);
        let t = w.c("T", &[]);
        w.axiom("ax", &[], t);
        let ax = w.c("ax", &[]);
        w.thm("t1", &[], t, ax);
        let t1 = w.c("t1", &[]);
        w.thm("t2", &[], t, t1);
        w.finish()
    }

    fn build_table(stream: &str) -> Result<(tempfile::NamedTempFile, Built), String> {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let built = build(
            stream.as_bytes(),
            "img@sha256:00",
            "env-1",
            Limits::default(),
            &mut f,
        )?;
        Ok((f, built))
    }

    fn whole(s: &str) -> Export {
        Export::parse(s.as_bytes(), Limits::default()).unwrap()
    }

    #[test]
    fn a_settled_delta_hashes_as_the_whole_export_does() {
        let (f, built) = build_table(&(module_a() + &module_b())).unwrap();
        assert_eq!((built.modules, built.constants, built.display), (2, 6, 1));
        let table = Table::open(f.path()).unwrap();
        assert_eq!(table.header.image, "img@sha256:00");
        assert_eq!(table.header.lean.version, "4.33.1");
        let w = whole(&whole_b());
        for name in ["T", "ax", "t1", "t2"] {
            let line = table.lookup(name).unwrap().unwrap();
            assert_eq!(line.decls.len(), 1, "{name}");
            let d = &line.decls[0];
            let i = w.index_of(name).unwrap();
            assert_eq!(d.closure, hx(&w.closure_hash(i)), "{name}");
            assert_eq!(d.statement, hx(&w.statement_hash(i)), "{name}");
            assert_eq!(d.ty, hx(&w.type_hash(&w.consts[i])), "{name}");
            assert_eq!(d.axioms, w.axioms(i), "{name}");
        }
        let t2 = table.lookup("t2").unwrap().unwrap();
        assert_eq!(t2.decls[0].module, 1);
        assert_eq!(t2.decls[0].axioms, vec!["ax".to_string()]);
        assert!(t2.decls[0].value.is_some());
        let t = table.lookup("T").unwrap().unwrap();
        assert_eq!(t.decls[0].kind, "def");
        assert!(t.decls[0].value.is_some());
        let ax = table.lookup("ax").unwrap().unwrap();
        assert_eq!(
            (ax.decls[0].kind.as_str(), ax.decls[0].value.as_ref()),
            ("axiom", None)
        );
        let id = table.lookup("id'").unwrap().unwrap();
        assert_eq!(
            (
                id.decls[0].binders.as_str(),
                id.decls[0].level_params.clone()
            ),
            ("10", vec!["u".to_string()])
        );
        assert_eq!(table.lookup("t3").unwrap(), None);
        assert_eq!(
            table.private_names_displayed_as("secret").unwrap(),
            vec!["_private.A.0.secret".to_string()]
        );
        assert!(table.private_names_displayed_as("t1").unwrap().is_empty());
        assert_eq!(table.module("B"), Some(1));
        assert_eq!(table.closure(&[1]), vec![true, true]);
        assert_eq!(table.closure(&[0]), vec![true, false]);
    }

    #[test]
    fn a_submission_settles_against_the_table_and_compares_with_its_whole_export() {
        let (f, _) = build_table(&module_a()).unwrap();
        let table = Table::open(f.path()).unwrap();
        let mut d = Export::parse(module_b().as_bytes(), Limits::default()).unwrap();
        settle_from_table(&table, &mut d).unwrap();
        let c = compare_with_whole(&d, &whole(&whole_b()));
        assert_eq!((c.declarations, c.differ.len(), c.missing.len()), (1, 0, 0));
        // A whole export whose t1 rests on another proof states t2 alike but has other axioms.
        let other = whole_b().replace(r#""str":"ax"}"#, r#""str":"ax2"}"#);
        let c = compare_with_whole(&d, &whole(&other));
        assert_eq!(c.differ, vec!["t2 (theorem): axioms".to_string()]);
        // A whole export whose T is another definition: closure and statement differ.
        let other = whole_b().replacen(r#"{"ie":1,"sort":0}"#, r#"{"ie":1,"sort":1}"#, 1);
        let c = compare_with_whole(&d, &whole(&other));
        assert_eq!(
            c.differ,
            vec!["t2 (theorem): closure, statement, mentions T (extern), t1 (extern)".to_string()]
        );
        // The library constants behind it: T is another definition in that whole export, and
        // ax and t1, which mention T, inherit the difference; T comes first.
        assert!(
            library_differences(&table, &whole(&whole_b()), 10)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            library_differences(&table, &whole(&other), 10).unwrap(),
            vec![
                "T (def): closure".to_string(),
                "ax (axiom): closure, statement, mentions T".to_string(),
                "t1 (theorem): closure, statement, mentions T, ax".to_string()
            ]
        );
        // An extern whose type is not the library's, and an import the table does not have.
        let wrong = module_b().replacen(
            r#"{"extern":{"levelParams":[],"name":2,"type":1}}"#,
            r#"{"extern":{"levelParams":[],"name":2,"type":0}}"#,
            1,
        );
        let mut d = Export::parse(wrong.as_bytes(), Limits::default()).unwrap();
        assert_eq!(
            settle_from_table(&table, &mut d).unwrap_err(),
            "the export gives t1 another type than the library"
        );
        let mut d = Export::parse(
            module_b().replace(r#"[["A"]]"#, r#"[["Z"]]"#).as_bytes(),
            Limits::default(),
        )
        .unwrap();
        assert_eq!(
            settle_from_table(&table, &mut d).unwrap_err(),
            "the name table has no module Z"
        );
    }

    #[test]
    fn the_table_is_the_same_bytes_each_time() {
        let stream = module_a() + &module_b();
        let (f1, b1) = build_table(&stream).unwrap();
        let (f2, b2) = build_table(&stream).unwrap();
        assert_eq!(b1, b2);
        assert_eq!(
            std::fs::read(f1.path()).unwrap(),
            std::fs::read(f2.path()).unwrap()
        );
        let bytes = std::fs::read(f1.path()).unwrap();
        use sha2::Digest;
        assert_eq!(b1.sha256, hex::encode(sha2::Sha256::digest(&bytes)));
    }

    #[test]
    fn a_name_declared_twice_alike_resolves_and_differently_does_not() {
        // C declares t1 again as A does: D, importing B and C, resolves t1.
        let mut c = W::delta("C", &["A"]);
        let one = c.succ(0);
        let ty1 = c.sort(one);
        c.ext("T", &[], ty1);
        let t = c.c("T", &[]);
        c.ext("ax", &[], t);
        let ax = c.c("ax", &[]);
        c.thm("t1", &[], t, ax);
        let mut d = W::delta("D", &["B", "C"]);
        let one = d.succ(0);
        let ty1 = d.sort(one);
        d.ext("T", &[], ty1);
        let t = d.c("T", &[]);
        d.ext("t1", &[], t);
        let t1 = d.c("t1", &[]);
        d.thm("t3", &[], t, t1);
        let stream = module_a() + &module_b() + &c.finish() + &d.finish();
        let (f, _) = build_table(&stream).unwrap();
        let table = Table::open(f.path()).unwrap();
        let t1 = table.lookup("t1").unwrap().unwrap();
        assert_eq!(
            t1.decls.iter().map(|d| d.module).collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert_eq!(
            resolve(&t1.decls, &table.closure(&[3])),
            Resolution::One(t1.decls[0].clone())
        );
        // E declares t1 as an axiom instead: F, importing B and E, cannot resolve it.
        let mut e = W::delta("E", &["A"]);
        let one = e.succ(0);
        let ty1 = e.sort(one);
        e.ext("T", &[], ty1);
        let t = e.c("T", &[]);
        e.axiom("t1", &[], t);
        let mut f2 = W::delta("F", &["B", "E"]);
        let one = f2.succ(0);
        let ty1 = f2.sort(one);
        f2.ext("T", &[], ty1);
        let t = f2.c("T", &[]);
        f2.ext("t1", &[], t);
        let t1 = f2.c("t1", &[]);
        f2.thm("t4", &[], t, t1);
        let stream = module_a() + &module_b() + &e.finish() + &f2.finish();
        let err = build_table(&stream).unwrap_err();
        assert!(
            err.contains("F refers to t1, which modules of its closure declare differently"),
            "{err}"
        );
        // Outside F's closure, E's t1 does not count: B alone resolves it.
        let mut g = W::delta("G", &["B"]);
        let one = g.succ(0);
        let ty1 = g.sort(one);
        g.ext("T", &[], ty1);
        let t = g.c("T", &[]);
        g.ext("t1", &[], t);
        let t1 = g.c("t1", &[]);
        g.thm("t5", &[], t, t1);
        let stream = module_a() + &module_b() + &e.finish() + &g.finish();
        build_table(&stream).unwrap();
    }

    #[test]
    fn an_extern_outside_the_closure_or_with_another_type_stops_the_build() {
        // H imports nothing, so A's T is outside its closure.
        let mut h = W::delta("H", &[]);
        let one = h.succ(0);
        let ty1 = h.sort(one);
        h.ext("T", &[], ty1);
        let t = h.c("T", &[]);
        let prop = h.prop();
        h.def("h", &[], ty1, t);
        let _ = prop;
        let err = build_table(&(module_a() + &h.finish())).unwrap_err();
        assert!(
            err.contains("H refers to T, which no module of its closure declares"),
            "{err}"
        );
        // I gives t1 the type Prop, where A gave it T.
        let mut i = W::delta("I", &["A"]);
        let prop = i.prop();
        i.ext("t1", &[], prop);
        let t1 = i.c("t1", &[]);
        i.thm("t6", &[], prop, t1);
        let err = build_table(&(module_a() + &i.finish())).unwrap_err();
        assert!(err.contains("I gives t1 another type"), "{err}");
        // An import that comes later, and a module twice.
        let err = build_table(&(module_b() + &module_a())).unwrap_err();
        assert!(
            err.contains("B imports A, which comes later or not at all"),
            "{err}"
        );
        let err = build_table(&(module_a() + &module_a())).unwrap_err();
        assert!(err.contains("A is in the library stream twice"), "{err}");
        // A whole export is not a module of the stream.
        let err = build_table(&whole_b()).unwrap_err();
        assert!(err.contains("not a delta export"), "{err}");
    }

    #[test]
    fn counting_uses_the_pinned_module_and_every_theorem_hash() {
        use qed_core::registry_entries::{
            ConstantKind,
            counting::{ConstantFacts, LibraryImage},
        };
        let mut f = tempfile::NamedTempFile::new().unwrap();
        let image = format!("img@sha256:{}", "a".repeat(64));
        let built = build(
            module_a().as_bytes(),
            &image,
            "env-1",
            Limits::default(),
            &mut f,
        )
        .unwrap();
        let open = |sha: &str, env: &str, img: &str| CountingTable::open(f.path(), sha, env, img);
        assert!(open(&"a".repeat(64), "env-1", &image).is_err());
        assert!(open(&built.sha256, "env-2", &image).is_err());
        assert!(open(&built.sha256, "env-1", "other").is_err());
        let table = open(&built.sha256, "env-1", &image).unwrap();
        assert_eq!(table.digest(), image);
        let d = table.0.lookup("t1").unwrap().unwrap().decls.remove(0);
        assert_eq!(table.closure_sha256("A", "t1"), Some(d.closure));
        assert_eq!(table.closure_sha256("Other", "t1"), None);
        let mut c = ConstantFacts {
            name: "t1".into(),
            kind: ConstantKind::Theorem,
            levels: d.level_params,
            type_sha256: d.ty,
            value_sha256: d.value,
            copy: true,
        };
        assert_eq!(table.name_conflict(&c), None);
        c.copy = false;
        assert!(table.name_conflict(&c).is_some());
        c.copy = true;
        c.value_sha256 = Some("c".repeat(64));
        assert!(table.name_conflict(&c).is_some());
        c.copy = false;
        c.name = "secret".into();
        assert_eq!(
            table.name_conflict(&c).as_deref(),
            Some("_private.A.0.secret")
        );
        c.name = "free".into();
        assert_eq!(table.name_conflict(&c), None);
        f.as_file().set_len(0).unwrap();
        assert!(table.name_conflict(&c).is_some());
        assert!(table.closure_sha256("A", "t1").is_none());
    }

    #[test]
    fn lookups_find_every_name_through_the_index() {
        let mut w = W::delta("A", &[]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        let prop = w.prop();
        let mut names: Vec<String> = (0..300).map(|k| format!("n{}", k * 7 % 300)).collect();
        let mut shown: Vec<String> = (0..70).map(|k| format!("p{k}")).collect();
        for n in &names {
            w.def(n, &[], ty1, prop);
        }
        for p in &shown {
            w.def(&format!("_private.A.0.{p}"), &[], ty1, prop);
        }
        let (f, built) = build_table(&w.finish()).unwrap();
        assert_eq!((built.constants, built.display), (370, 70));
        let table = Table::open(f.path()).unwrap();
        // 370 constants and 70 display names make 12 and 3 index lines.
        assert_eq!(table.constants.index.len(), 12);
        assert_eq!(table.display.index.len(), 3);
        names.sort();
        for n in &names {
            assert_eq!(table.lookup(n).unwrap().unwrap().name, *n);
        }
        for missing in ["", "a", "n", "n1000", "n299x", "o", "zzz"] {
            assert_eq!(table.lookup(missing).unwrap(), None, "{missing}");
        }
        shown.sort();
        for p in &shown {
            assert_eq!(
                table.private_names_displayed_as(p).unwrap(),
                vec![format!("_private.A.0.{p}")]
            );
        }
        for missing in ["", "n1", "p", "p70", "q"] {
            assert!(
                table
                    .private_names_displayed_as(missing)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn a_table_is_checked_against_its_sha256_and_again_when_it_changes() {
        let (f, built) = build_table(&module_a()).unwrap();
        check_sha256(f.path(), &built.sha256).unwrap();
        let err = check_sha256(f.path(), &"0".repeat(64)).unwrap_err();
        assert!(err.contains(&built.sha256), "{err}");
        // Other bytes of another size: read again, not taken from the first check.
        let mut bytes = std::fs::read(f.path()).unwrap();
        bytes.push(b'\n');
        std::fs::write(f.path(), &bytes).unwrap();
        assert!(check_sha256(f.path(), &built.sha256).is_err());
    }

    #[test]
    fn a_table_whose_index_is_out_of_order_or_short_does_not_open() {
        let mut w = W::delta("A", &[]);
        let one = w.succ(0);
        let ty1 = w.sort(one);
        let prop = w.prop();
        for k in 0..100 {
            w.def(&format!("n{k:03}"), &[], ty1, prop);
        }
        let (f, _) = build_table(&w.finish()).unwrap();
        let text = std::fs::read_to_string(f.path()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let n = lines.len();
        // The last four lines are the index of the constants section.
        assert!(
            lines[n - 4..]
                .iter()
                .all(|l| l.contains(r#""section":"constants""#))
        );
        let mut swapped = lines.clone();
        swapped.swap(n - 1, n - 2);
        let out = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(out.path(), swapped.join("\n") + "\n").unwrap();
        let err = Table::open(out.path()).err().unwrap();
        assert!(err.contains("out of order"), "{err}");
        // The first index line must point at the first line of its section.
        std::fs::write(out.path(), text.replacen(r#"{"at":0,"#, r#"{"at":9,"#, 1)).unwrap();
        let err = Table::open(out.path()).err().unwrap();
        assert!(err.contains("out of order"), "{err}");
        // One index line too few, with a header that agrees.
        let mut header: Header = serde_json::from_str(lines[0]).unwrap();
        header.sections.index -= lines[n - 1].len() as u64 + 1;
        let mut fewer = vec![serde_json::to_string(&header).unwrap()];
        fewer.extend(lines[1..n - 1].iter().map(|l| l.to_string()));
        std::fs::write(out.path(), fewer.join("\n") + "\n").unwrap();
        let err = Table::open(out.path()).err().unwrap();
        assert!(
            err.contains("3 lines for its constants section, not 4"),
            "{err}"
        );
    }

    /// A made-up table of the size the FC image's would have: 12,000 modules and 1,000,000
    /// constants, a sixth of them private. It prints how long opening the table and looking names
    /// up takes, with the file in the page cache, as the analysis child finds it. Run it with
    /// `cargo test --release -p qed-verify --lib fc_size -- --ignored --nocapture`.
    #[test]
    #[ignore = "writes a table of some 400 MB; run by hand to measure"]
    fn an_fc_size_table_is_quick_to_open_and_search() {
        const MODULES: u32 = 12_000;
        const CONSTANTS: u64 = 1_000_000;
        let modules: Vec<ModuleLine> = (0..MODULES)
            .map(|k| ModuleLine {
                imports: (k.saturating_sub(40)..k).step_by(4).collect(),
                module: format!("Lib.Area{}.Module{k}", k % 97),
            })
            .collect();
        let name = |k: u64| {
            if k.is_multiple_of(6) {
                format!(
                    "_private.Lib.Area{}.Module{}.0.Lib.aux_{k:07}",
                    k % 97,
                    k % 12_000
                )
            } else {
                format!("Lib.Area{}.Topic{}.lemma_{k:07}", k % 97, k % 1_013)
            }
        };
        let mut names: Vec<(String, u64)> = (0..CONSTANTS).map(|k| (name(k), k)).collect();
        names.sort();
        let h = |k: u64, salt: u64| {
            let a = (k as u128 + 1) * 0x9e37_79b9_7f4a_7c15_f39c_c060_5ced_c835;
            format!("{a:032x}{:032x}", a ^ salt as u128)
        };
        let consts = names.iter().map(|(n, k)| {
            let decl = Decl {
                axioms: vec![
                    "Classical.choice".into(),
                    "Quot.sound".into(),
                    "propext".into(),
                ],
                binders: "1103".into(),
                closure: h(*k, 1),
                kind: "theorem".into(),
                level_params: vec!["u".into()],
                module: (*k % MODULES as u64) as u32,
                native: false,
                statement: h(*k, 2),
                ty: h(*k, 3),
                value: Some(h(*k, 4)),
            };
            (n.clone(), vec![decl])
        });
        let f = tempfile::NamedTempFile::new().unwrap();
        let started = std::time::Instant::now();
        let built = write_table(
            &modules,
            consts,
            Lean {
                githash: "0".into(),
                version: "4.33.1".into(),
            },
            "image",
            "environment",
            std::io::BufWriter::new(f.as_file()),
        )
        .unwrap();
        eprintln!(
            "wrote {} constants, {} display names, {} bytes in {:?}",
            built.constants,
            built.display,
            built.bytes,
            started.elapsed()
        );
        let opens = 20;
        let started = std::time::Instant::now();
        for _ in 0..opens {
            Table::open(f.path()).unwrap();
        }
        eprintln!("open: {:?} each", started.elapsed() / opens);
        let table = Table::open(f.path()).unwrap();
        let mut x: u64 = 12_345;
        let mut next = || {
            x = x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (x >> 33) % CONSTANTS
        };
        let lookups = 20_000;
        let (mut total, mut worst) = (std::time::Duration::ZERO, std::time::Duration::ZERO);
        for i in 0..lookups {
            let k = next();
            let wanted = if i % 10 == 9 {
                format!("{}x", name(k))
            } else {
                name(k)
            };
            let started = std::time::Instant::now();
            let found = table.lookup(&wanted).unwrap();
            let took = started.elapsed();
            assert_eq!(found.is_some(), i % 10 != 9, "{wanted}");
            total += took;
            worst = worst.max(took);
        }
        eprintln!(
            "lookup: {:?} each, {:?} at most, over {lookups} names (one in ten absent)",
            total / lookups,
            worst
        );
        let started = std::time::Instant::now();
        for _ in 0..1_000 {
            let k = next() / 6 * 6;
            let shown = format!("Lib.aux_{k:07}");
            assert_eq!(table.private_names_displayed_as(&shown).unwrap().len(), 1);
        }
        eprintln!("display lookup: {:?} each", started.elapsed() / 1_000);
    }

    #[test]
    fn a_table_cut_short_or_of_another_format_does_not_open() {
        let (f, _) = build_table(&module_a()).unwrap();
        let bytes = std::fs::read(f.path()).unwrap();
        let cut = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(cut.path(), &bytes[..bytes.len() - 3]).unwrap();
        assert!(
            Table::open(cut.path())
                .err()
                .unwrap()
                .contains("its header says")
        );
        let other = tempfile::NamedTempFile::new().unwrap();
        let text =
            String::from_utf8(bytes)
                .unwrap()
                .replacen(FORMAT, "qed.library-name-table/v0", 1);
        std::fs::write(other.path(), text).unwrap();
        assert!(
            Table::open(other.path())
                .err()
                .unwrap()
                .contains("not qed.library-name-table/v1")
        );
    }
}
