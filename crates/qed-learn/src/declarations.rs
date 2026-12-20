//! What QED records of a run's own declarations, from its export and the describe lines: the
//! declarations it lists, with their hashes and axioms, and the graph of what the run's constants
//! refer to. The verifier lists a run's declarations with [`list`] and adds the text of each
//! statement (`qed-verify`, `analysis::list`). A course check is judged by what [`course`] gives,
//! the same records as the worker stores them and the check reads them back.

use std::collections::HashSet;

use crate::describe::Described;
use crate::export::{Export, Kind, hx};
use crate::learn_rules::{Decl, MAX_GRAPH_NAMES, ModuleGraph};

/// The module a standalone source is built as, a course draft's among them (`qed-verify`,
/// `pipeline::SOURCE_MODULE`). The check in the browser names its module the same.
pub const SOURCE_MODULE: &str = "Proof";

/// One declaration QED lists from a run: everything the verifier records of it but the text of
/// its statement and its docstring, which the verifier adds (`qed-verify`, `analysis::Listed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Own {
    /// Its index in the export.
    pub index: usize,
    /// The index of its describe line.
    pub described: usize,
    pub name: String,
    /// The export's kind (`theorem`, `def`, ...).
    pub kind: String,
    pub type_sha256: String,
    pub statement_sha256: String,
    pub axioms: Vec<String>,
    pub value_sha256: Option<String>,
    pub module: String,
    pub line: u64,
    pub uses: Vec<String>,
    /// Its statement rests on `sorryAx`, through its type or a constant the type mentions.
    pub sorry_in_statement: bool,
    /// Its own proof mentions `sorryAx`.
    pub sorry_in_proof: bool,
    /// For a course draft: the constant's closure hash ([`Export::closure_hash`]), which
    /// follows every constant it refers to, the run's unlisted ones included.
    pub closure_sha256: Option<String>,
}

/// The declarations a project run lists: the own declarations the export step named (its describe
/// lines), each found in the export by name, without Lean's auxiliary ones, sorted by name. Kinds,
/// hashes and axioms come from the export. A named declaration the export does not contain, or
/// one placed in a module the run did not build, is an error: the two files come from one process,
/// which describes only those modules. Declarations of `packages` (the modules of the packages the
/// run fetched and built) are not listed; with the own ones they are the constants the run
/// declared. With `course`, each listed declaration also records [`Own::closure_sha256`].
pub fn list(
    export: &Export,
    described: &[Described],
    modules: &[String],
    packages: &[String],
    course: bool,
) -> Result<Vec<Own>, String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (k, d) in described.iter().enumerate() {
        let Some(name) = d.name() else {
            return Err("the declaration list names a declaration without a name".into());
        };
        let Some(i) = export.index_of(&name) else {
            return Err(format!(
                "the declaration list names {name}, which the export does not contain"
            ));
        };
        // Lean escapes a module part such as `fun` as `«fun»`; QED's module names are unescaped.
        let module = d.module.replace(['«', '»'], "");
        if packages.contains(&module) {
            continue;
        }
        if !modules.contains(&module) {
            return Err(format!(
                "the declaration list puts {name} in module {}, which this run did not build",
                d.module
            ));
        }
        let c = &export.consts[i];
        // No kernel checks an unsafe or partial declaration (`Export::unchecked`), so none is
        // listed. A `partial def` is listed by its safe opaque constant; its twin is left out.
        if export.is_unchecked(i) || is_auxiliary(&name, c.kind) || !seen.insert(name) {
            continue;
        }
        out.push(Own {
            index: i,
            described: k,
            name: c.name.clone(),
            kind: c.kind.as_str().to_string(),
            type_sha256: hx(&export.type_hash(c)),
            statement_sha256: hx(&export.statement_hash(i)),
            axioms: export.axioms(i),
            value_sha256: export.value_hash(c).map(|h| hx(&h)),
            module: d.module.clone(),
            line: d.line,
            uses: export.uses(i),
            sorry_in_statement: export.statement_rests_on_sorry(i),
            sorry_in_proof: export.proof_mentions_sorry(i),
            closure_sha256: course.then(|| hx(&export.closure_hash(i))),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// Names Lean generates for its own bookkeeping, which are checked but not listed
/// ([`crate::listing::auxiliary`], shared with the course's checks, which must know which
/// constants QED does not list).
pub fn is_auxiliary(name: &str, kind: Kind) -> bool {
    crate::listing::auxiliary(name, kind.as_str())
}

/// The names of the declarations the describe lines name: the constants the run declared.
pub fn run_names(described: &[Described]) -> HashSet<String> {
    described.iter().filter_map(|d| d.name()).collect()
}

/// What the constants of the run's own `modules` refer to: each with the constants its type and
/// value name directly, sorted. The run's own constants are those of the describe lines, which
/// the export step writes for every constant a module adds, auxiliary and private ones included.
/// Past [`MAX_GRAPH_NAMES`] names in all, the graph is cut: empty, and marked so.
pub fn module_graph(export: &Export, described: &[Described], modules: &[String]) -> ModuleGraph {
    let mut refs = std::collections::BTreeMap::new();
    let mut names = 0usize;
    for d in described {
        if !modules.contains(&d.module.replace(['«', '»'], "")) {
            continue;
        }
        let Some(i) = d.name().and_then(|n| export.index_of(&n)) else {
            continue;
        };
        let mut to: Vec<String> = export
            .refs(i)
            .map(|r| export.consts[r].name.clone())
            .collect();
        to.sort();
        to.dedup();
        names += 1 + to.len();
        if names > MAX_GRAPH_NAMES {
            return ModuleGraph {
                refs: Default::default(),
                cut: true,
            };
        }
        refs.insert(export.consts[i].name.clone(), to);
    }
    ModuleGraph { refs, cut: false }
}

/// What a course check is judged by, from a course draft's export and describe lines: the
/// declarations [`list`] gives with closure hashes, as the worker stores them (`qed-worker`,
/// `verify::declaration_rows`) and the check reads them back (`qed-core`, `db::learn`), and the
/// graph of the module's constants ([`module_graph`]). The verifier runs both on a course draft
/// (`qed-verify`, `pipeline`, the analyze step).
pub fn course(
    export: &Export,
    described: &[Described],
    modules: &[String],
    packages: &[String],
) -> Result<(Vec<Decl>, ModuleGraph), String> {
    let declarations = list(export, described, modules, packages, true)?
        .into_iter()
        .map(|o| Decl {
            name: o.name,
            kind: o.kind,
            type_sha256: o.type_sha256,
            value_sha256: o.value_sha256,
            statement_sha256: o.statement_sha256,
            axioms: o.axioms,
            uses: o.uses,
            closure_sha256: o.closure_sha256,
            // The worker stores no line for 0, and the database holds it as an `int`.
            line: (o.line != 0)
                .then(|| i32::try_from(o.line).ok())
                .flatten()
                .and_then(|l| u32::try_from(l).ok()),
        })
        .collect();
    Ok((declarations, module_graph(export, described, modules)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::describe::read;
    use crate::export::testing::W;
    use crate::export::{Export, Limits};

    /// A course draft's run: `t : True := d`, `d : True := True.intro` and Lean's `t.match_1`,
    /// declared in `Proof`; `True` comes from the library.
    fn draft() -> (Export, String) {
        let mut w = W::whole();
        let prop = w.prop();
        w.inductive(
            &[("True", &["True"], &["True.intro"])],
            &[("True.intro", "True")],
            &["True.rec"],
            prop,
        );
        let tt = w.c("True", &[]);
        let intro = w.c("True.intro", &[]);
        w.def("d", &[], tt, intro);
        w.def("t.match_1", &[], tt, intro);
        let d = w.c("d", &[]);
        w.thm("t", &[], tt, d);
        let described = [("t", 7), ("d", 5), ("t.match_1", 0)]
            .iter()
            .map(|(n, line)| {
                format!(
                    "{{\"parts\":{},\"module\":\"Proof\",\"line\":{line}}}\n",
                    serde_json::to_string(&n.split('.').collect::<Vec<_>>()).unwrap()
                )
            })
            .collect();
        let export = Export::parse(w.finish().as_bytes(), Limits::default()).unwrap();
        (export, described)
    }

    fn modules() -> Vec<String> {
        vec![SOURCE_MODULE.to_string()]
    }

    #[test]
    fn a_course_draft_is_judged_by_its_listed_declarations_and_its_graph() {
        let (export, text) = draft();
        let described = read(text.as_bytes(), u64::MAX).unwrap();
        let (decls, graph) = course(&export, &described, &modules(), &[]).unwrap();
        // Sorted by name, as the check reads them back; Lean's own `t.match_1` is not listed.
        let names: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["d", "t"]);
        let t = &decls[1];
        let i = export.index_of("t").unwrap();
        assert_eq!(t.kind, "theorem");
        assert_eq!(t.type_sha256, hx(&export.type_hash(&export.consts[i])));
        assert_eq!(t.statement_sha256, hx(&export.statement_hash(i)));
        assert_eq!(t.closure_sha256, Some(hx(&export.closure_hash(i))));
        assert_eq!(t.uses, ["True", "d"]);
        assert!(t.axioms.is_empty());
        assert_eq!(t.line, Some(7));
        assert_eq!(decls[0].line, Some(5));
        // The graph holds every constant of the module, unlisted ones included.
        assert_eq!(graph.refs["t"], ["True", "d"]);
        assert_eq!(graph.refs["t.match_1"], ["True", "True.intro"]);
        assert!(!graph.cut);
        // The same declarations the verifier lists, with their closure hashes.
        let listed = list(&export, &described, &modules(), &[], true).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].closure_sha256, t.closure_sha256);
        assert_eq!(listed[1].index, i);
        assert_eq!(described[listed[1].described].name().as_deref(), Some("t"));
        let plain = list(&export, &described, &modules(), &[], false).unwrap();
        assert!(plain.iter().all(|o| o.closure_sha256.is_none()));
    }

    #[test]
    fn describe_lines_that_do_not_match_the_export_are_an_error() {
        let (export, text) = draft();
        let mut described = read(text.as_bytes(), u64::MAX).unwrap();
        assert!(
            course(&export, &described, &["Other".to_string()], &[])
                .unwrap_err()
                .contains("which this run did not build")
        );
        // A package's declarations are not the run's own.
        let (decls, _) = course(&export, &described, &[], &modules()).unwrap();
        assert!(decls.is_empty());
        described.push(Described {
            parts: vec![serde_json::json!("missing")],
            module: SOURCE_MODULE.into(),
            ..Described::default()
        });
        assert!(
            course(&export, &described, &modules(), &[])
                .unwrap_err()
                .contains("which the export does not contain")
        );
    }
}
