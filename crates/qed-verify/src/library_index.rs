//! The steps of a library index (ADR 0057, Work 2; docs/library-index.md): which modules each step
//! indexes, where the indexer is, and how its output is read.
//!
//! `qed-index` (deploy/lean/index/QedIndex.lean) imports the modules of one step together and
//! writes their declarations. A step's time grows with the constants of its modules, and its
//! memory with the import closure they load, so [`plan`] packs modules in name order into parts of
//! at most [`PART_BYTES`] of `.olean` and [`PART_MODULES`] modules: a part of Mathlib then shares
//! most of its imports, and stays well under the step limit of 1,800 seconds (the measured numbers
//! are in docs/library-index.md).

use std::path::{Path, PathBuf};

use qed_core::library_index::{self, Module, ReadError};
use serde::{Deserialize, Serialize};

use crate::env::Environment;
use crate::library_replay::{components, library_modules};

/// The most `.olean` bytes the modules of one part may have together.
pub const PART_BYTES: u64 = 256 << 20;

/// The most modules one part may have.
pub const PART_MODULES: usize = 400;

/// One step of an index: the modules it indexes, in name order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub index: u32,
    pub modules: Vec<String>,
    pub olean_bytes: u64,
}

/// The indexer of an environment: `qed-index`, beside the environment's exporter in the verify
/// image (deploy/verify/Dockerfile).
pub fn indexer(env: &Environment) -> PathBuf {
    env.exporter
        .parent()
        .map(|d| d.join("qed-index"))
        .unwrap_or_else(|| PathBuf::from("qed-index"))
}

/// The `.olean` file of `module` in the library directories of `env`. The file name is built
/// whole, since a component such as `«0805.3777»` has a dot of its own.
pub fn olean(env: &Environment, module: &str) -> Option<PathBuf> {
    let parts = components(module);
    let (last, rest) = parts.split_last()?;
    env.lean_path.iter().find_map(|dir| {
        let mut file = dir.clone();
        for c in rest {
            file.push(c);
        }
        file.push(format!("{last}.olean"));
        file.is_file().then_some(file)
    })
}

/// Every module of the library of `env` with its `.olean` size, in name order.
pub fn library(env: &Environment) -> Result<Vec<(String, u64)>, String> {
    library_modules(env)?
        .into_iter()
        .map(|m| {
            let file = olean(env, &m).ok_or_else(|| format!("module {m} has no .olean"))?;
            let bytes = std::fs::metadata(&file)
                .map_err(|e| format!("{}: {e}", file.display()))?
                .len();
            Ok((m, bytes))
        })
        .collect()
}

/// Pack `modules`, in the order given, into parts of at most `max_bytes` of `.olean` and
/// `max_modules` modules. A module larger than `max_bytes` gets a part of its own. Deterministic.
pub fn plan(modules: &[(String, u64)], max_bytes: u64, max_modules: usize) -> Vec<Part> {
    let max_modules = max_modules.max(1);
    let mut parts: Vec<Part> = Vec::new();
    let mut current = Part {
        index: 0,
        modules: Vec::new(),
        olean_bytes: 0,
    };
    for (m, bytes) in modules {
        let full = !current.modules.is_empty()
            && (current.modules.len() >= max_modules
                || current.olean_bytes.saturating_add(*bytes) > max_bytes);
        if full {
            let index = current.index + 1;
            parts.push(std::mem::replace(
                &mut current,
                Part {
                    index,
                    modules: Vec::new(),
                    olean_bytes: 0,
                },
            ));
        }
        current.modules.push(m.clone());
        current.olean_bytes = current.olean_bytes.saturating_add(*bytes);
    }
    if !current.modules.is_empty() {
        parts.push(current);
    }
    parts
}

/// The argument vector of the step that indexes `part` into `out`.
pub fn argv(env: &Environment, out: &Path, part: &Part) -> Vec<String> {
    let mut v = vec![
        indexer(env).to_string_lossy().into_owned(),
        out.to_string_lossy().into_owned(),
    ];
    v.extend(part.modules.iter().cloned());
    v
}

/// Read the output of a step for `modules` with QED's bounded reader.
pub fn read(
    path: &Path,
    modules: &[String],
    lean_githash: Option<&str>,
) -> Result<Vec<Module>, ReadError> {
    let file = std::fs::File::open(path)?;
    library_index::read_all(std::io::BufReader::new(file), modules, lean_githash)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(name: &str, bytes: u64) -> (String, u64) {
        (name.to_string(), bytes)
    }

    #[test]
    fn parts_hold_every_module_once_within_their_bounds() {
        let modules = vec![
            m("A.a", 40),
            m("A.b", 40),
            m("A.c", 40),
            m("B.big", 500),
            m("B.c", 10),
            m("C", 10),
            m("D", 10),
        ];
        let parts = plan(&modules, 100, 2);
        let names: Vec<Vec<&str>> = parts
            .iter()
            .map(|p| p.modules.iter().map(String::as_str).collect())
            .collect();
        assert_eq!(
            names,
            vec![
                vec!["A.a", "A.b"],
                vec!["A.c"],
                vec!["B.big"],
                vec!["B.c", "C"],
                vec!["D"]
            ]
        );
        assert_eq!(
            parts.iter().map(|p| p.index).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        assert_eq!(parts[2].olean_bytes, 500);
        assert_eq!(plan(&modules, 100, 2), parts);
        assert!(plan(&[], 100, 2).is_empty());
    }

    #[test]
    fn the_indexer_is_beside_the_exporter() {
        let env: Environment = serde_json::from_value(serde_json::json!({
            "id": "v4.33.1-fc-9097e2f9",
            "toolchain": "v4.33.1",
            "toolchain_dir": "/opt/lean",
            "exporter": "/opt/qed-export/v4.33.1/bin/qed-export",
            "reference": "/opt/ref",
            "kernel_profile": "p",
            "kernels": []
        }))
        .unwrap();
        assert_eq!(
            indexer(&env),
            PathBuf::from("/opt/qed-export/v4.33.1/bin/qed-index")
        );
        let part = Part {
            index: 0,
            modules: vec!["A".into(), "B.«1»".into()],
            olean_bytes: 0,
        };
        assert_eq!(
            argv(&env, Path::new("/out/index.ndjson"), &part),
            [
                "/opt/qed-export/v4.33.1/bin/qed-index",
                "/out/index.ndjson",
                "A",
                "B.«1»"
            ]
        );
    }

    #[test]
    fn a_module_file_is_found_under_its_escaped_name() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("FC/Arxiv")).unwrap();
        std::fs::write(dir.path().join("FC/Arxiv/0805.3777.olean"), b"x").unwrap();
        std::fs::write(dir.path().join("FC/One.olean"), b"xy").unwrap();
        let env: Environment = serde_json::from_value(serde_json::json!({
            "id": "e",
            "toolchain": "v4.33.1",
            "toolchain_dir": "/opt/lean",
            "lean_path": [dir.path()],
            "exporter": "/x/qed-export",
            "reference": "/opt/ref",
            "kernel_profile": "p",
            "kernels": []
        }))
        .unwrap();
        assert!(olean(&env, "FC.Arxiv.«0805.3777»").is_some());
        let lib = library(&env).unwrap();
        assert_eq!(
            lib,
            vec![
                ("FC.Arxiv.«0805.3777»".to_string(), 1),
                ("FC.One".to_string(), 2)
            ]
        );
    }
}
