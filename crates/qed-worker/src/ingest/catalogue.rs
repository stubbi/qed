//! A statement catalogue: a repository of formal statements, reductions and proofs, in this layout
//! (directory names and module prefixes come from the source's configuration):
//!
//! ```text
//! proofs/<id>.lean                 a proof; it declares one of the candidate names
//! statements/<id>.lean             module <statement prefix><san id>, statement <namespace>.S_<san id>.main
//! reductions/<id>.R<k>.lean        module <reduction prefix><san>, hypotheses H1 … Hn and
//!                                  theorem main : H1 → … → Hn → <the statement of id>
//! proofs/<id>.R<k>.H<j>.lean       a step: a proof of hypothesis Hj of that reduction
//! ```
//!
//! `<id>.R<k>.H<j>` is a step only when the reduction file `<id>.R<k>` exists. Every proof becomes a
//! pair candidate. A feed the repository publishes (who solved what, and the repository's own
//! outcome) is kept as provenance and never as a verdict.
//!
//! The checkout is untrusted data. It is read as bytes, regular files only (a link in it is refused,
//! so it cannot make QED read some other file of this machine), and nothing in it is run here.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION, SourceFile, Spec};
use serde_json::{Value, json};

use super::lean_text;
use super::{CatalogueItem, Discovery, Found, ProjectInfo, SourceAdapter, SourceInfo};

const MAX_FILE: u64 = 4 << 20;

/// Where a catalogue keeps its files and how it names modules and declarations.
#[derive(Debug, Clone)]
pub struct Layout {
    pub statement_prefix: String,
    pub reduction_prefix: String,
    /// The namespace of statements (`<ns>.S_<id>.main`) and reductions (`<ns>.R_<id>.H<j>`).
    pub namespace: String,
    /// The names a proof may declare its theorem under, in order of preference.
    pub candidates: Vec<String>,
}

pub struct Catalogue {
    pub source: SourceInfo,
    /// The repository's public URL, recorded as provenance and in every attestation.
    pub repo_url: String,
    pub layout: Layout,
    pub repo: PathBuf,
    pub feed: Option<PathBuf>,
    /// The environment these proofs are checked in, and the module roots it provides.
    pub environment: String,
    pub env_roots: Vec<String>,
    /// Only these proof ids (for tests and sweeps); all when empty.
    pub only: Vec<String>,
}

/// Read one file of the checkout: a regular file, not a link, at most `MAX_FILE` bytes.
pub fn read_file(path: &Path) -> anyhow::Result<String> {
    read_file_max(path, MAX_FILE)
}

/// The same, with another size limit (a feed is larger than a source file).
pub fn read_file_max(path: &Path, max: u64) -> anyhow::Result<String> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc_flags())
        .open(path)
        .map_err(|e| anyhow::anyhow!("{} cannot be read as a plain file: {e}", path.display()))?;
    let md = f.metadata()?;
    anyhow::ensure!(
        md.file_type().is_file(),
        "{} is not a regular file",
        path.display()
    );
    anyhow::ensure!(
        md.len() <= max,
        "{} is larger than {max} bytes",
        path.display()
    );
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::Read::take(f, max), &mut s)?;
    Ok(s)
}

fn libc_flags() -> i32 {
    // O_NOFOLLOW | O_NONBLOCK
    0o400000 | 0o4000
}

fn checked_dir(repo: &Path, sub: &str) -> anyhow::Result<PathBuf> {
    let d = repo.join(sub);
    let md = std::fs::symlink_metadata(&d)?;
    anyhow::ensure!(
        md.file_type().is_dir(),
        "{} is a link or not a directory",
        d.display()
    );
    Ok(d)
}

pub fn san(stem: &str) -> String {
    stem.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

impl Layout {
    pub fn statement_module(&self, pid: &str) -> String {
        format!("{}{}", self.statement_prefix, san(pid))
    }

    pub fn reduction_module(&self, rid: &str) -> String {
        format!("{}{}", self.reduction_prefix, san(rid))
    }

    /// The module roots of the catalogue's own modules.
    pub fn roots(&self) -> Vec<String> {
        [&self.statement_prefix, &self.reduction_prefix]
            .iter()
            .filter_map(|p| p.split('.').next().map(String::from))
            .collect()
    }

    /// `(module that declares the registered statement, its full name)`.
    pub fn target_of(&self, pid: &str, reductions: &BTreeSet<String>) -> (String, String) {
        match step_of(pid, reductions) {
            Some((rid, j)) => (
                self.reduction_module(&rid),
                format!("{}.R_{}.H{j}", self.namespace, san(&rid)),
            ),
            None => (
                self.statement_module(pid),
                format!("{}.S_{}.main", self.namespace, san(pid)),
            ),
        }
    }
}

/// `(reduction id, hypothesis number)` when `pid` is a step of a reduction that exists.
pub fn step_of(pid: &str, reductions: &BTreeSet<String>) -> Option<(String, u32)> {
    let (head, h) = pid.rsplit_once(".H")?;
    let j: u32 = h.parse().ok()?;
    let (_, k) = head.rsplit_once(".R")?;
    k.parse::<u32>().ok()?;
    reductions.contains(head).then(|| (head.to_string(), j))
}

/// The catalogue problem a proof or reduction belongs to, and how many reductions deep it sits.
pub fn root_of(node: &str, reductions: &BTreeSet<String>) -> (String, u32) {
    let mut node = node.to_string();
    let mut depth = 0;
    loop {
        if let Some((rid, _)) = step_of(&node, reductions) {
            node = rid
                .rsplit_once(".R")
                .map(|(a, _)| a.to_string())
                .unwrap_or(rid);
            depth += 1;
            continue;
        }
        if reductions.contains(&node)
            && let Some((a, k)) = node.rsplit_once(".R")
            && k.parse::<u32>().is_ok()
        {
            node = a.to_string();
            continue;
        }
        return (node, depth);
    }
}

/// What a proof needs: the statement-side modules in build order, and imports nobody provides.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub modules: Vec<String>,
    pub target_module: String,
    pub target: String,
    pub unsupported: Vec<String>,
}

fn in_roots(m: &str, roots: &[&str]) -> bool {
    roots
        .iter()
        .any(|r| m == *r || m.starts_with(&format!("{r}.")))
}

pub fn plan(
    layout: &Layout,
    pid: &str,
    proof_imports: &[String],
    imports_of: &dyn Fn(&str) -> Vec<String>,
    modules: &BTreeMap<String, PathBuf>,
    reductions: &BTreeSet<String>,
    env_roots: &[String],
) -> Plan {
    let own_roots = layout.roots();
    let own: Vec<&str> = own_roots.iter().map(|s| s.as_str()).collect();
    let env: Vec<&str> = env_roots.iter().map(|s| s.as_str()).collect();
    let (target_module, target) = layout.target_of(pid, reductions);
    struct Walk<'a> {
        imports_of: &'a dyn Fn(&str) -> Vec<String>,
        modules: &'a BTreeMap<String, PathBuf>,
        env: &'a [&'a str],
        own: &'a [&'a str],
        seen: BTreeSet<String>,
        order: Vec<String>,
        unsupported: BTreeSet<String>,
    }
    impl Walk<'_> {
        fn visit(&mut self, m: &str) {
            if !self.seen.insert(m.to_string()) {
                return;
            }
            if !self.modules.contains_key(m) {
                self.unsupported.insert(m.to_string());
                return;
            }
            for imp in (self.imports_of)(m) {
                if in_roots(&imp, self.own) {
                    self.visit(&imp);
                } else if !in_roots(&imp, self.env) {
                    self.unsupported.insert(imp);
                }
            }
            self.order.push(m.to_string());
        }
    }
    let mut walk = Walk {
        imports_of,
        modules,
        env: &env,
        own: &own,
        seen: BTreeSet::new(),
        order: Vec::new(),
        unsupported: BTreeSet::new(),
    };
    for imp in proof_imports {
        if in_roots(imp, &own) {
            walk.visit(imp);
        } else if !in_roots(imp, &env) {
            walk.unsupported.insert(imp.clone());
        }
    }
    if !walk.seen.contains(&target_module) {
        walk.visit(&target_module);
    }
    Plan {
        modules: walk.order,
        target_module,
        target,
        unsupported: walk.unsupported.into_iter().collect(),
    }
}

/// The checkout's commit, read from `.git` as text (git is not run on an untrusted checkout).
pub fn head_commit(repo: &Path) -> Option<String> {
    let head = read_file(&repo.join(".git/HEAD")).ok()?;
    let head = head.trim();
    if let Some(r) = head.strip_prefix("ref: ") {
        if let Ok(c) = read_file(&repo.join(".git").join(r)) {
            return Some(c.trim().to_string());
        }
        let packed = read_file(&repo.join(".git/packed-refs")).ok()?;
        return packed
            .lines()
            .find(|l| l.ends_with(&format!(" {r}")))
            .map(|l| l[..40].to_string());
    }
    (head.len() == 40).then(|| head.to_string())
}

fn doc_title(text: &str) -> Option<String> {
    text.lines().take(60).find_map(|l| {
        l.trim()
            .strip_prefix("# ")
            .map(|t| t.trim().chars().take(160).collect())
    })
}

#[async_trait]
impl SourceAdapter for Catalogue {
    fn info(&self) -> SourceInfo {
        self.source.clone()
    }

    async fn discover(&self, _cursor: &Value, limit: Option<usize>) -> anyhow::Result<Discovery> {
        let repo = self.repo.clone();
        let commit = head_commit(&repo);
        let mut modules: BTreeMap<String, PathBuf> = BTreeMap::new();
        let mut reductions: BTreeSet<String> = BTreeSet::new();
        let mut catalogue = Vec::new();
        for (sub, is_red) in [("statements", false), ("reductions", true)] {
            let dir = checked_dir(&repo, sub)?;
            let mut names: Vec<String> = std::fs::read_dir(&dir)?
                .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
                .filter(|n| n.ends_with(".lean"))
                .collect();
            names.sort();
            for n in names {
                let stem = n.trim_end_matches(".lean").to_string();
                let m = if is_red {
                    self.layout.reduction_module(&stem)
                } else {
                    self.layout.statement_module(&stem)
                };
                modules.insert(m, dir.join(&n));
                if is_red {
                    reductions.insert(stem);
                }
            }
        }
        let cache: std::sync::Mutex<HashMap<String, Vec<String>>> =
            std::sync::Mutex::new(HashMap::new());
        let imports_of = |m: &str| -> Vec<String> {
            if let Some(v) = cache.lock().ok().and_then(|c| c.get(m).cloned()) {
                return v;
            }
            let v = modules
                .get(m)
                .and_then(|p| read_file(p).ok())
                .map(|t| lean_text::imports(&t))
                .unwrap_or_default();
            if let Ok(mut c) = cache.lock() {
                c.insert(m.to_string(), v.clone());
            }
            v
        };
        let feed: HashMap<String, Value> = match &self.feed {
            Some(f) => {
                let v: Value = serde_json::from_str(&read_file_max(f, 256 << 20)?)?;
                v["solved"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|r| {
                                Some((r["problem_id"].as_str()?.to_string(), r.clone()))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            }
            None => HashMap::new(),
        };
        let proofs_dir = checked_dir(&repo, "proofs")?;
        let mut ids: Vec<String> = std::fs::read_dir(&proofs_dir)?
            .filter_map(|e| e.ok().and_then(|e| e.file_name().into_string().ok()))
            .filter_map(|n| n.strip_suffix(".lean").map(String::from))
            .collect();
        ids.sort();
        if !self.only.is_empty() {
            ids.retain(|i| self.only.contains(i));
        }
        let mut candidates = Vec::new();
        for pid in ids.iter().take(limit.unwrap_or(usize::MAX)) {
            let path = proofs_dir.join(format!("{pid}.lean"));
            let text = match read_file(&path) {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(proof = %pid, error = %e, "unreadable proof file");
                    continue;
                }
            };
            let p = plan(
                &self.layout,
                pid,
                &lean_text::imports(&text),
                &imports_of,
                &modules,
                &reductions,
                &self.env_roots,
            );
            let mut challenge = Vec::new();
            let mut problem = None;
            for m in &p.modules {
                match modules.get(m).map(|f| (f, read_file(f))) {
                    Some((f, Ok(t))) => challenge.push(SourceFile {
                        module: m.clone(),
                        path: f.strip_prefix(&repo).unwrap_or(f).display().to_string(),
                        text: t,
                    }),
                    Some((_, Err(e))) => problem = Some(e.to_string()),
                    None => problem = Some(format!("{m} is not in the checkout")),
                }
            }
            let skip = if !p.unsupported.is_empty() {
                Some(format!(
                    "needs modules this environment does not provide: {}",
                    p.unsupported
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            } else {
                problem
            };
            let (root, depth) = root_of(pid, &reductions);
            let spec = Spec::Pair(PairSpec {
                source: self.source.id.clone(),
                external_id: pid.clone(),
                origin: commit.clone().map(|c| qed_verify::spec::Origin {
                    repo: self.repo_url.clone(),
                    commit: c,
                }),
                challenge,
                solution: SourceFile {
                    module: SUBMISSION.into(),
                    path: format!("proofs/{pid}.lean"),
                    text,
                },
                target: p.target.clone(),
                target_module: p.target_module.clone(),
                candidates: self.layout.candidates.clone(),
                style: PairStyle::Statement,
                theorem_names: vec![],
            });
            let mut prov = json!({"repository": self.repo_url, "commit": commit, "licence": self.source.licence,
                "problem": root, "depth": depth, "path": format!("proofs/{pid}.lean")});
            if let Some(f) = feed.get(pid) {
                prov["feed"] = f.clone();
            }
            candidates.push(Found {
                external_id: pid.clone(),
                spec,
                environment: Some(self.environment.clone()),
                provenance: prov,
                skip,
                project: None,
            });
            catalogue.push(CatalogueItem {
                external_id: pid.clone(),
                kind: if step_of(pid, &reductions).is_some() {
                    "step".into()
                } else {
                    "problem".into()
                },
                parent: step_of(pid, &reductions).map(|(r, _)| r),
                title: None,
                data: json!({"target": p.target, "root": root, "depth": depth}),
                content_sha256: None,
            });
        }
        for rid in &reductions {
            if !self.only.is_empty() && !self.only.iter().any(|o| o.starts_with(rid.as_str())) {
                continue;
            }
            let path = repo.join("reductions").join(format!("{rid}.lean"));
            let text = read_file(&path).unwrap_or_default();
            let code = lean_text::strip_comments(&text);
            let hyps: BTreeSet<u32> = code
                .split_whitespace()
                .collect::<Vec<_>>()
                .windows(2)
                .filter(|w| w[0] == "def" || w[0] == "abbrev")
                .filter_map(|w| w[1].strip_prefix('H').and_then(|n| n.parse().ok()))
                .collect();
            let parent = rid.rsplit_once(".R").map(|(a, _)| a.to_string());
            catalogue.push(CatalogueItem {
                external_id: rid.clone(),
                kind: "reduction".into(),
                parent,
                title: doc_title(&text),
                data: json!({"hypotheses": hyps.len(), "module": self.layout.reduction_module(rid)}),
                content_sha256: Some(qed_core::sha256_hex(text.as_bytes())),
            });
        }
        Ok(Discovery {
            project: Some(ProjectInfo {
                slug: self.source.id.clone(),
                name: self.source.name.clone(),
                repo: Some(self.repo_url.clone()),
            }),
            candidates,
            catalogue,
            cursor: json!({"commit": commit, "proofs": ids.len()}),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            statement_prefix: "CatStatements.S_".into(),
            reduction_prefix: "CatReductions.R_".into(),
            namespace: "Cat".into(),
            candidates: vec!["Cat.solution".into(), "Cat.disproof".into()],
        }
    }

    fn reds(v: &[&str]) -> BTreeSet<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn steps_and_roots_follow_the_reduction_files() {
        let r = reds(&["mo-1.R1", "mo-1.R1.H1.R1"]);
        assert_eq!(step_of("mo-1.R1.H2", &r), Some(("mo-1.R1".into(), 2)));
        assert_eq!(step_of("Erdos503.erdos_503.variants.R2", &r), None);
        assert_eq!(
            step_of("mo-2.R1.H1", &r),
            None,
            "no reduction file, no step"
        );
        assert_eq!(root_of("mo-1.R1.H1.R1.H3", &r), ("mo-1".into(), 2));
        assert_eq!(
            layout().target_of("mo-1.R1.H2", &r),
            ("CatReductions.R_mo_1_R1".into(), "Cat.R_mo_1_R1.H2".into())
        );
        assert_eq!(
            layout().target_of("seq-a1", &r),
            ("CatStatements.S_seq_a1".into(), "Cat.S_seq_a1.main".into())
        );
    }

    #[test]
    fn a_plan_orders_modules_and_names_what_is_missing() {
        let mut modules = BTreeMap::new();
        modules.insert("CatStatements.S_mo_1".to_string(), PathBuf::from("s"));
        modules.insert("CatReductions.R_mo_1_R1".to_string(), PathBuf::from("r"));
        let imports = |m: &str| -> Vec<String> {
            match m {
                "CatReductions.R_mo_1_R1" => vec![
                    "CatStatements.S_mo_1".into(),
                    "Mathlib.Data.Nat.Basic".into(),
                ],
                "CatStatements.S_mo_1" => vec!["Elsewhere.Util".into()],
                _ => vec![],
            }
        };
        let roots = vec!["Mathlib".to_string()];
        let p = plan(
            &layout(),
            "mo-1.R1.H1",
            &["CatReductions.R_mo_1_R1".into()],
            &imports,
            &modules,
            &reds(&["mo-1.R1"]),
            &roots,
        );
        assert_eq!(
            p.modules,
            vec!["CatStatements.S_mo_1", "CatReductions.R_mo_1_R1"]
        );
        assert_eq!(p.target, "Cat.R_mo_1_R1.H1");
        assert_eq!(p.unsupported, vec!["Elsewhere.Util"]);
    }

    #[test]
    fn links_are_refused() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("real"), "x").unwrap();
        std::os::unix::fs::symlink(d.path().join("real"), d.path().join("link")).unwrap();
        assert!(read_file(&d.path().join("real")).is_ok());
        assert!(read_file(&d.path().join("link")).is_err());
    }
}
