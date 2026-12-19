//! What a project run may bring, and the modules it leaves for the kernels.
//!
//! The counted kernels of the module-replay profile read compiled modules, so every compiled module
//! a kernel loads must be one QED built from source in the run, or one of the environment's own
//! (docs/decisions/0005-modules-qed-built.md):
//!
//! - Before the build, a checkout or a fetched package that holds a compiled Lean file, Lake's
//!   build directory, or a native library is refused ([`refuse_compiled`]). That is a refusal
//!   ([`Refused::Policy`], `qed_core::refusal`): decided from the tree alone, so the same inputs
//!   are refused again and are not run again under the same policy and verifier.
//! - After the build, every module on the run's part of `LEAN_PATH` is named and replayed, has one
//!   part when module kernels count, and has a root that no library of the environment has
//!   ([`run_modules`]). Lean takes a root from the first directory on `LEAN_PATH` that has it, and
//!   the environment comes first, so the name a kernel is given is the module every import loads.
//!
//! Everything here reads directory listings only, never a file's content, and follows no link.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use crate::spec::module_path;

/// Directory entries a scan reads before it gives up: far more than any Lean repository has, and
/// small enough that a hostile tree cannot keep the trusted side busy.
const MAX_ENTRIES: usize = 2_000_000;

/// Directories Lake keeps builds and packages in: `.lake`, and `lake-packages` in Lake before
/// v4.3.
const LAKE_DIRS: [&str; 2] = [".lake", "lake-packages"];

/// Why `name` is a file Lake or Lean would use instead of building it, if it is one: a compiled
/// module or one of its parts (`.olean`, `.olean.server`, `.ilean`, `.ir`, `.ir.sig`), a build
/// trace, or a native object or library.
fn compiled_kind(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let ends = |s: &str| lower.ends_with(s);
    let part = |s: &str| lower.contains(s);
    if ends(".olean") || part(".olean.") || ends(".ilean") || part(".ilean.") {
        Some("a compiled Lean module")
    } else if ends(".ir") || part(".ir.") {
        Some("compiled Lean code")
    } else if ends(".trace") {
        Some("a Lake build trace")
    } else if [".so", ".dylib", ".dll", ".a", ".o", ".bc"]
        .iter()
        .any(|x| ends(x))
    {
        Some("a native library or object")
    } else {
        None
    }
}

/// Why a scan did not admit a checkout or its packages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// The tree holds what the input policy refuses (`qed_core::refusal::INPUT_POLICY`). The scan
    /// decided from the tree alone, so the same inputs are refused again: a refusal.
    Policy(String),
    /// The scan could not decide: a directory it could not read, or a package the environment
    /// links that the fetch step replaced, which depends on what Lake did. A fault like any other,
    /// retried as before.
    Undecided(String),
}

impl Refused {
    /// The policy that refused, when the scan decided.
    pub fn policy(&self) -> Option<&'static str> {
        match self {
            Refused::Policy(_) => Some(qed_core::refusal::INPUT_POLICY),
            Refused::Undecided(_) => None,
        }
    }

    /// What a person reads: the path and what to remove, or what could not be read.
    pub fn reason(&self) -> &str {
        match self {
            Refused::Policy(why) | Refused::Undecided(why) => why,
        }
    }
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.reason())
    }
}

fn refused(rel: &Path, what: &str) -> Refused {
    Refused::Policy(format!(
        "{} is {what}; QED builds every module from source and refuses compiled Lean files, \
         Lake's build directories (.lake) and native libraries in a repository or a package. \
         Remove it from the repository (and add /.lake to .gitignore)",
        rel.display()
    ))
}

/// Refuse a checkout that holds anything Lake would reuse instead of building: a compiled file
/// ([`compiled_kind`]), or a `.lake` or `lake-packages` directory.
///
/// `fetched` is `None` right after the checkout. After the dependencies were fetched it names the
/// environment's packages the run links, by name and path. Then the root's `.lake` may hold
/// `packages` and Lake's cache of elaborated lakefiles (`config`), which configures the build and
/// is never on a module path. In `packages`, a linked package must still be a link to the
/// environment's directory, and every other package is scanned like the checkout; its own `.lake`
/// may hold `config` only.
pub fn refuse_compiled(root: &Path, fetched: Option<&[(String, PathBuf)]>) -> Result<(), Refused> {
    let mut seen = 0usize;
    let Some(linked) = fetched else {
        return scan(root, root, Lake::Refused, None, &mut seen);
    };
    refuse_compiled_dependencies(root, linked, &BTreeMap::new())
}

/// The same checkout guard for an ordinary Lake fetch. A git dependency may
/// declare one exact nested project directory, in which Lake can cache only
/// its elaborated lakefile. Build output and every unrelated nested cache remain forbidden.
pub fn refuse_compiled_dependencies(
    root: &Path,
    linked: &[(String, PathBuf)],
    subdirs: &BTreeMap<String, String>,
) -> Result<(), Refused> {
    let mut seen = 0usize;
    scan(root, root, Lake::Fetched, None, &mut seen)?;
    let lake = root.join(".lake");
    match std::fs::symlink_metadata(&lake) {
        Err(_) => return Ok(()),
        Ok(m) if !m.is_dir() => return Err(refused(Path::new(".lake"), "not a directory")),
        Ok(_) => {}
    }
    for e in read_dir(root, &lake)? {
        let (name, ft) = e;
        let p = lake.join(&name);
        match (name.as_str(), ft.is_dir()) {
            ("config", true) => {}
            ("packages", true) => packages(root, &p, linked, subdirs, &mut seen)?,
            _ => {
                return Err(refused(
                    &rel(root, &p),
                    "in Lake's directory, where only packages are fetched",
                ));
            }
        }
    }
    Ok(())
}

/// What a scan does with a `.lake` directory at the top of the tree it scans; one anywhere else is
/// always refused.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lake {
    Refused,
    /// The checkout after the fetch: [`refuse_compiled`] reads it itself.
    Fetched,
    /// A fetched package's own: Lake's lakefile cache (`config`) only.
    ConfigOnly,
}

fn packages(
    root: &Path,
    dir: &Path,
    linked: &[(String, PathBuf)],
    subdirs: &BTreeMap<String, String>,
    seen: &mut usize,
) -> Result<(), Refused> {
    for (name, ft) in read_dir(root, dir)? {
        let p = dir.join(&name);
        if let Some((_, target)) = linked.iter().find(|(n, _)| *n == name) {
            let ok = ft.is_symlink() && std::fs::read_link(&p).is_ok_and(|t| t == *target);
            if !ok {
                return Err(Refused::Undecided(format!(
                    "{} is not the environment's package any more; the fetch step replaced it",
                    rel(root, &p).display()
                )));
            }
            continue;
        }
        if !ft.is_dir() {
            return Err(refused(
                &rel(root, &p),
                "not a directory; a fetched package is a directory Lake cloned",
            ));
        }
        let config_at = subdirs.get(&name).map(|s| p.join(s));
        scan(root, &p, Lake::ConfigOnly, config_at.as_deref(), seen)?;
    }
    Ok(())
}

fn scan(
    root: &Path,
    dir: &Path,
    lake: Lake,
    config_at: Option<&Path>,
    seen: &mut usize,
) -> Result<(), Refused> {
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for (name, ft) in read_dir(root, &d)? {
            *seen += 1;
            if *seen > MAX_ENTRIES {
                return Err(Refused::Policy(format!(
                    "the repository and its packages have more than {MAX_ENTRIES} files"
                )));
            }
            let p = d.join(&name);
            if ft.is_dir() && name == ".git" {
                continue;
            }
            if LAKE_DIRS.contains(&name.as_str()) {
                let top = d == dir && name == ".lake" && ft.is_dir();
                if top && lake == Lake::Fetched {
                    continue;
                }
                let nested_config =
                    config_at == Some(d.as_path()) && name == ".lake" && ft.is_dir();
                if (top || nested_config) && lake == Lake::ConfigOnly {
                    for (inner, ift) in read_dir(root, &p)? {
                        if inner != "config" || !ift.is_dir() {
                            return Err(refused(
                                &rel(root, &p.join(inner)),
                                "in a package's own Lake directory",
                            ));
                        }
                    }
                    continue;
                }
                return Err(refused(&rel(root, &p), "a Lake build or package directory"));
            }
            if let Some(what) = compiled_kind(&name) {
                return Err(refused(&rel(root, &p), what));
            }
            if ft.is_dir() {
                stack.push(p);
            }
        }
    }
    Ok(())
}

/// Entries of `dir` with their types, links not followed.
fn read_dir(root: &Path, dir: &Path) -> Result<Vec<(String, std::fs::FileType)>, Refused> {
    let unread = |p: &Path, e: std::io::Error| {
        Refused::Undecided(format!("{}: {e}", rel(root, p).display()))
    };
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).map_err(|e| unread(dir, e))? {
        let e = e.map_err(|e| unread(dir, e))?;
        let ft = e.file_type().map_err(|err| unread(&e.path(), err))?;
        out.push((e.file_name().to_string_lossy().to_string(), ft));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn rel(root: &Path, p: &Path) -> PathBuf {
    p.strip_prefix(root).unwrap_or(p).to_path_buf()
}

/// The modules a project run wrote, read from directory listings alone.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RunModules {
    /// The project's own modules: exported, described and listed.
    pub own: Vec<String>,
    /// The modules of the packages the run fetched and built.
    pub packages: Vec<String>,
    /// What module kernels replay: the project's modules and, when the profile has module kernels,
    /// every module of every package the run fetched and built.
    pub replay: Vec<String>,
    /// The package libraries to put on `LEAN_PATH` after the project's.
    pub libs: Vec<PathBuf>,
}

/// How [`run_modules`] judges the run's libraries.
pub struct Rules<'a> {
    /// Counted kernels read the run's modules (module replay or fresh replay), so every package
    /// module is checked and replayed too.
    pub module_kernels: bool,
    /// Module-replay kernels count, which read a module's last part where Lean's import reads its
    /// first: a module in parts faults the run.
    pub single_part: bool,
    /// Every root the environment provides (`Environment::module_roots`).
    pub env_roots: &'a BTreeSet<String>,
}

/// The project's modules and the modules of the packages it built itself (`run_libs`, under
/// `root`). An error is a fault with its reason: a library that is a link, a link or a special file
/// inside one, a module whose name QED cannot pass on, a module under a root of the environment, a
/// root two libraries of the run share, or, when module kernels count, a module in parts. Nothing
/// on `LEAN_PATH` under the run is ever left out of the replay.
pub fn run_modules(
    root: &Path,
    build_lib: &Path,
    run_libs: &[PathBuf],
    rules: &Rules<'_>,
) -> Result<RunModules, String> {
    let mut owner: BTreeMap<String, PathBuf> = BTreeMap::new();
    let mut claim = |modules: &[String], lib: &Path| -> Result<(), String> {
        for m in modules {
            let r = m.split('.').next().unwrap_or_default().to_string();
            if r == crate::env::ROOT_MODULE {
                return Err(format!(
                    "the run built module {m}; {r} is the name of the module QED's kernels replay"
                ));
            }
            if rules.env_roots.contains(&r) {
                return Err(format!(
                    "the run built module {m} under {r}, a library the environment provides; \
                     it would take the place of the environment's own modules. Rename the \
                     module, or use the environment's revision of the package"
                ));
            }
            match owner.get(&r) {
                Some(other) if other != lib => {
                    return Err(format!(
                        "two libraries of the run have modules under {r}: {} and {}; a module \
                         name must name one file",
                        shown(root, other),
                        shown(root, lib)
                    ));
                }
                _ => {
                    owner.insert(r, lib.to_path_buf());
                }
            }
        }
        Ok(())
    };
    let own = library_modules(root, build_lib, rules.single_part)?.unwrap_or_default();
    claim(&own, build_lib)?;
    let mut packages = Vec::new();
    let mut libs = Vec::new();
    for lib in run_libs {
        let Some(m) = library_modules(root, lib, rules.single_part)? else {
            continue;
        };
        claim(&m, lib)?;
        libs.push(lib.clone());
        packages.extend(m);
    }
    packages.sort();
    let mut replay = own.clone();
    if rules.module_kernels {
        replay.extend(packages.iter().cloned());
    }
    replay.sort();
    replay.dedup();
    Ok(RunModules {
        own,
        packages,
        replay,
        libs,
    })
}

/// Module names of the `.olean` files under `lib`, which must be a directory inside `root` reached
/// without a link. `None` when it does not exist. The names come from paths alone: every part must
/// be a plain module name part, so that the name QED passes to a kernel is the module Lean loads.
///
/// With `single_part`, a module in parts (`X.olean.server`, `X.olean.private`, `X.ir`) is a fault:
/// Lean v4.33.1's import reads the first part of a module whose first part says it is not a
/// module-system file, and its `leanchecker` and lean4lean replay the last part they find, so the
/// kernels could check one part and every importer load another.
fn library_modules(
    root: &Path,
    lib: &Path,
    single_part: bool,
) -> Result<Option<Vec<String>>, String> {
    let rel = lib
        .strip_prefix(root)
        .map_err(|_| format!("{} is outside the run", lib.display()))?;
    let mut cur = root.to_path_buf();
    for part in rel.components() {
        cur.push(part);
        match std::fs::symlink_metadata(&cur) {
            Err(_) => return Ok(None),
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{} is a link; a library on the module path must be the run's own directory",
                    shown(root, &cur)
                ));
            }
            Ok(m) if !m.is_dir() => return Ok(None),
            Ok(_) => {}
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![lib.to_path_buf()];
    while let Some(d) = stack.pop() {
        let entries = std::fs::read_dir(&d).map_err(|e| format!("{}: {e}", shown(root, &d)))?;
        for e in entries {
            let e = e.map_err(|e| format!("{}: {e}", shown(root, &d)))?;
            let p = e.path();
            let ft = e
                .file_type()
                .map_err(|e| format!("{}: {e}", shown(root, &p)))?;
            if ft.is_symlink() {
                return Err(format!(
                    "the build left a link on the module path: {}",
                    shown(root, &p)
                ));
            }
            if ft.is_dir() {
                stack.push(p);
                continue;
            }
            let file = e.file_name().to_string_lossy().to_string();
            if single_part && is_part(&file) {
                return Err(format!(
                    "the build left a module in parts, {}; on this toolchain Lean's import reads \
                     one part and the counted kernels another, so QED checks modules of one part \
                     only (files without a `module` header)",
                    shown(root, &p)
                ));
            }
            if p.extension().is_none_or(|x| x != "olean") {
                continue;
            }
            if !ft.is_file() {
                return Err(format!(
                    "the build left a module that is not a file: {}",
                    shown(root, &p)
                ));
            }
            let rel = p.strip_prefix(lib).map_err(|e| e.to_string())?;
            let stem = rel.with_extension("");
            let parts: Vec<String> = stem
                .components()
                .map(|c| c.as_os_str().to_string_lossy().to_string())
                .collect();
            let name = parts.join(".");
            if parts
                .iter()
                .any(|part| part.contains('.') || module_path(part).is_err())
            {
                return Err(format!(
                    "the build left a module QED cannot name for its kernels, {name} ({}); \
                     QED checks modules whose name parts are ASCII letters, digits, _ and '",
                    shown(root, &p)
                ));
            }
            out.push(name);
        }
    }
    out.sort();
    Ok(Some(out))
}

/// A part of a compiled module besides its `.olean`: `.olean.server`, `.olean.private`, or the IR
/// parts `.ir` and `.ir.sig`. Lake's `X.olean.hash` holds a hash of the `.olean` and is no part.
fn is_part(file: &str) -> bool {
    match file.split_once(".olean.") {
        Some((_, rest)) => rest != "hash",
        None => file.ends_with(".ir") || file.ends_with(".ir.sig"),
    }
}

/// A path for a reason: relative to the run's source when it is inside it.
fn shown(root: &Path, p: &Path) -> String {
    p.strip_prefix(root)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    /// The first path from `dir` towards `rel` that does not exist yet.
    fn first_new(dir: &Path, rel: &str) -> PathBuf {
        let mut p = dir.to_path_buf();
        for c in Path::new(rel) {
            p.push(c);
            if !p.exists() {
                return p;
            }
        }
        p
    }

    fn remove(p: &Path) {
        if p.is_dir() {
            std::fs::remove_dir_all(p).unwrap();
        } else {
            std::fs::remove_file(p).unwrap();
        }
    }

    /// A checkout passes with sources only; each kind of file Lake or Lean would reuse instead of
    /// building is refused, wherever it is, and the repository's own `.git` is not read.
    #[test]
    fn only_the_locked_nested_package_may_have_a_config_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let base = root.join(".lake/packages/base");
        std::fs::create_dir_all(base.join("lean/base/.lake/config")).unwrap();
        let subdirs = BTreeMap::from([("base".into(), "lean/base".into())]);
        assert!(refuse_compiled_dependencies(root, &[], &subdirs).is_ok());
        assert!(refuse_compiled(root, Some(&[])).is_err());
        std::fs::create_dir_all(base.join("lean/base/.lake/build")).unwrap();
        assert!(refuse_compiled_dependencies(root, &[], &subdirs).is_err());
    }

    #[test]
    fn a_checkout_with_compiled_files_is_refused() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("src");
        file(&root, "Proj.lean");
        file(&root, "Proj/Sub.lean");
        file(&root, "c/ffi.c");
        file(&root, "lakefile.toml");
        file(&root, ".git/objects/pack/x.olean");
        refuse_compiled(&root, None).unwrap();
        for bad in [
            ".lake/build/lib/lean/Fake.olean",
            "Fake.olean",
            "lib/Fake.olean.server",
            "lib/Fake.olean.private",
            "Proj/Sub.ilean",
            "Init.ir",
            "Init.ir.sig",
            "out/Proj.trace",
            "lake-packages/dep/Dep.lean",
            "deep/er/.lake/x",
            "native/libfoo.so",
            "native/foo.o",
            "LIB.A",
        ] {
            let added = first_new(&root, bad);
            file(&root, bad);
            let refusal = refuse_compiled(&root, None).unwrap_err();
            assert_eq!(
                refusal.policy(),
                Some(qed_core::refusal::INPUT_POLICY),
                "{bad}"
            );
            let e = refusal.to_string();
            let first = Path::new(bad).iter().next().unwrap().to_string_lossy();
            assert!(e.contains(&*first), "{bad}: {e}");
            assert!(e.contains("from source"), "{bad}: {e}");
            remove(&added);
            refuse_compiled(&root, None).unwrap();
        }
    }

    /// After the fetch, the root's `.lake` holds the packages Lake cloned and its lakefile cache.
    /// A fetched package is scanned like the checkout, and a linked one must still be the
    /// environment's.
    #[test]
    fn fetched_packages_are_sources_too() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("src");
        let env_pkg = t.path().join("env/mathlib");
        std::fs::create_dir_all(&env_pkg).unwrap();
        file(&root, "Proj.lean");
        file(&root, ".lake/config/0/lakefile.olean");
        file(&root, ".lake/packages/dep/Dep.lean");
        file(&root, ".lake/packages/dep/.git/HEAD");
        file(&root, ".lake/packages/dep/.lake/config/1/lakefile.olean");
        std::os::unix::fs::symlink(&env_pkg, root.join(".lake/packages/mathlib")).unwrap();
        let linked = vec![("mathlib".to_string(), env_pkg.clone())];
        refuse_compiled(&root, Some(&linked)).unwrap();
        assert!(
            refuse_compiled(&root, None).is_err(),
            "before the fetch, .lake is refused"
        );

        for bad in [
            ".lake/build/lib/lean/Proj.olean",
            ".lake/packages/dep/.lake/build/lib/lean/Dep.olean",
            ".lake/packages/dep/Dep.olean",
            ".lake/packages/dep/sub/.lake/x",
            ".lake/lakefile.olean",
            "Proj.olean",
        ] {
            let added = first_new(&root, bad);
            file(&root, bad);
            let refusal = refuse_compiled(&root, Some(&linked)).unwrap_err();
            assert!(matches!(refusal, Refused::Policy(_)), "{bad}: {refusal}");
            let e = refusal.to_string();
            assert!(e.contains("from source"), "{bad}: {e}");
            remove(&added);
            refuse_compiled(&root, Some(&linked)).unwrap();
        }

        let other = t.path().join("elsewhere");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::remove_file(root.join(".lake/packages/mathlib")).unwrap();
        std::os::unix::fs::symlink(&other, root.join(".lake/packages/mathlib")).unwrap();
        let replaced = refuse_compiled(&root, Some(&linked)).unwrap_err();
        assert!(
            matches!(&replaced, Refused::Undecided(e) if e.contains("not the environment's package")),
            "{replaced}"
        );
        assert_eq!(
            replaced.policy(),
            None,
            "what Lake did, not the inputs alone"
        );
        std::fs::remove_file(root.join(".lake/packages/mathlib")).unwrap();
        file(&root, ".lake/packages/mathlib/Mathlib.lean");
        assert!(
            matches!(
                refuse_compiled(&root, Some(&linked)),
                Err(Refused::Undecided(_))
            ),
            "a copy in its place"
        );
    }

    /// The dependency scan after `fetch:dependencies` that refused projects pinning ProofWidgets:
    /// its repository holds `widget/package-lock.json.trace`, which has a Lake trace's name. The
    /// scan decides from the tree alone, so it is a refusal by the input policy, at the package
    /// as in the checkout. A tree that cannot be read is no decision.
    #[test]
    fn a_traced_dependency_is_a_refusal_and_an_unreadable_tree_is_not() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("src");
        file(&root, "Proj.lean");
        file(&root, ".lake/packages/proofwidgets/ProofWidgets.lean");
        refuse_compiled_dependencies(&root, &[], &BTreeMap::new()).unwrap();
        file(
            &root,
            ".lake/packages/proofwidgets/widget/package-lock.json.trace",
        );
        let refusal = refuse_compiled_dependencies(&root, &[], &BTreeMap::new()).unwrap_err();
        assert_eq!(refusal.policy(), Some(qed_core::refusal::INPUT_POLICY));
        assert!(
            refusal.reason().starts_with(
                ".lake/packages/proofwidgets/widget/package-lock.json.trace is a Lake build trace"
            ),
            "{refusal}"
        );
        // A package Lake left that is no directory is refused by the same policy.
        file(&root, ".lake/packages/stray");
        std::fs::remove_dir_all(root.join(".lake/packages/proofwidgets")).unwrap();
        assert!(matches!(
            refuse_compiled_dependencies(&root, &[], &BTreeMap::new()),
            Err(Refused::Policy(_))
        ));
        let missing = t.path().join("missing");
        let unread = refuse_compiled(&missing, None).unwrap_err();
        assert!(matches!(unread, Refused::Undecided(_)), "{unread}");
        assert_eq!(unread.policy(), None);
    }

    fn olean(dir: &Path, rel: &str) {
        file(dir, rel);
    }

    fn rules(module_kernels: bool, env_roots: &BTreeSet<String>) -> Rules<'_> {
        Rules {
            module_kernels,
            single_part: module_kernels,
            env_roots,
        }
    }

    /// Every module on the run's part of `LEAN_PATH` is replayed or the run faults: a name QED
    /// cannot pass on, a link and a package library that is a link are faults, never left out.
    #[test]
    fn every_module_the_run_wrote_is_replayed_or_the_run_faults() {
        let t = tempfile::tempdir().unwrap();
        let none = BTreeSet::new();
        let root = t.path().join("src");
        let lib = root.join(".lake/build/lib/lean");
        let dep = root.join(".lake/packages/dep/.lake/build/lib/lean");
        olean(&lib, "Proj.olean");
        olean(&lib, "Proj/Sub.olean");
        std::fs::write(lib.join("Proj.ilean"), b"x").unwrap();
        olean(&dep, "Dep.olean");
        let missing = root.join(".lake/packages/gone/.lake/build/lib/lean");
        let m = run_modules(
            &root,
            &lib,
            &[dep.clone(), missing.clone()],
            &rules(true, &none),
        )
        .unwrap();
        assert_eq!(m.own, ["Proj", "Proj.Sub"]);
        assert_eq!(m.packages, ["Dep"]);
        assert_eq!(m.replay, ["Dep", "Proj", "Proj.Sub"]);
        assert_eq!(m.libs, std::slice::from_ref(&dep));
        let m = run_modules(
            &root,
            &lib,
            std::slice::from_ref(&dep),
            &rules(false, &none),
        )
        .unwrap();
        assert_eq!(
            m.replay,
            ["Proj", "Proj.Sub"],
            "an export profile replays no package"
        );

        olean(&lib, "Badα.olean");
        let e = run_modules(&root, &lib, &[], &rules(true, &none)).unwrap_err();
        assert!(e.contains("Badα"), "{e}");
        std::fs::remove_file(lib.join("Badα.olean")).unwrap();
        olean(&lib, "A.B/C.olean");
        assert!(
            run_modules(&root, &lib, &[], &rules(true, &none)).is_err(),
            "a dotted directory"
        );
        std::fs::remove_dir_all(lib.join("A.B")).unwrap();

        std::os::unix::fs::symlink(t.path().join("elsewhere.olean"), lib.join("Link.olean"))
            .unwrap();
        let e = run_modules(&root, &lib, &[], &rules(true, &none)).unwrap_err();
        assert!(e.contains("link"), "{e}");
        std::fs::remove_file(lib.join("Link.olean")).unwrap();

        let fake = root.join(".lake/packages/fake");
        std::fs::create_dir_all(root.join(".lake/packages")).unwrap();
        std::os::unix::fs::symlink(t.path(), &fake).unwrap();
        let e = run_modules(
            &root,
            &lib,
            &[fake.join(".lake/build/lib/lean")],
            &rules(true, &none),
        )
        .unwrap_err();
        assert!(e.contains("is a link"), "{e}");
    }

    /// SEC2-02: a module of the run under a root of the environment would replace the
    /// environment's module for every import, the environment's own modules included.
    #[test]
    fn a_run_module_under_an_environment_root_faults() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("src");
        let lib = root.join(".lake/build/lib/lean");
        let dep = root.join(".lake/packages/dep/.lake/build/lib/lean");
        olean(&lib, "P.olean");
        let env_roots: BTreeSet<String> = ["Init", "Base", "Mathlib"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        run_modules(&root, &lib, &[], &rules(true, &env_roots)).unwrap();
        for (lib_of, bad) in [
            (&lib, "Base.olean"),
            (&lib, "Init/Data/Fake.olean"),
            (&dep, "Mathlib/Order/Fake.olean"),
        ] {
            olean(lib_of, bad);
            for module_kernels in [true, false] {
                let e = run_modules(
                    &root,
                    &lib,
                    std::slice::from_ref(&dep),
                    &rules(module_kernels, &env_roots),
                )
                .unwrap_err();
                assert!(
                    e.contains("a library the environment provides"),
                    "{bad}: {e}"
                );
            }
            remove(&lib_of.join(Path::new(bad).iter().next().unwrap()));
        }
        olean(&dep, "P/Q.olean");
        let e = run_modules(
            &root,
            &lib,
            std::slice::from_ref(&dep),
            &rules(true, &env_roots),
        )
        .unwrap_err();
        assert!(e.contains("two libraries of the run"), "{e}");
        remove(&dep.join("P"));
        olean(&lib, "QedRoot.olean");
        let e = run_modules(&root, &lib, &[], &rules(false, &env_roots)).unwrap_err();
        assert!(e.contains("the module QED's kernels replay"), "{e}");
    }

    /// SEC2-01: a module in parts faults a profile whose counted kernels replay modules; an export
    /// profile reads modules through Lean's own import, so parts are fine there.
    #[test]
    fn a_module_in_parts_faults_a_module_replay_profile() {
        let t = tempfile::tempdir().unwrap();
        let none = BTreeSet::new();
        let root = t.path().join("src");
        let lib = root.join(".lake/build/lib/lean");
        olean(&lib, "Fake.olean");
        olean(&lib, "Proj.olean");
        olean(&lib, "Proj.olean.hash");
        olean(&lib, "Proj.ilean.hash");
        run_modules(&root, &lib, &[], &rules(true, &none)).unwrap();
        for part in [
            "Fake.olean.server",
            "Fake.olean.private",
            "Fake.ir",
            "Fake.ir.sig",
        ] {
            olean(&lib, part);
            let e = run_modules(&root, &lib, &[], &rules(true, &none)).unwrap_err();
            assert!(e.contains("in parts") && e.contains(part), "{part}: {e}");
            let m = run_modules(&root, &lib, &[], &rules(false, &none)).unwrap();
            assert_eq!(m.own, ["Fake", "Proj"]);
            std::fs::remove_file(lib.join(part)).unwrap();
        }
    }
}
