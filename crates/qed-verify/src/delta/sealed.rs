//! Reconstruct registry facts inside the limited analysis child. The worker
//! resolves owner scope, active defects and counting first, then writes only
//! these modules into the check's private scratch directory.
use super::{DeltaRequest, InMemoryRegistry, RegistryEntry, RegistryModule};
use anyhow::{Context, ensure};
use qed_core::registry_entries::{Entry, Import, Limits, ModuleKey, Sizes};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;

/// Worker-owned input, bounded separately from the canonical closure so
/// encoding and metadata cannot make the child read an unbounded file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct File {
    pub path: PathBuf,
    pub sha256: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub hash: String,
    pub name: String,
    pub imports: Vec<Import>,
    pub entries: Vec<Entry>,
}

pub(super) fn resolve(req: &DeltaRequest, file: &File) -> anyhow::Result<InMemoryRegistry> {
    ensure!(
        req.registry.is_empty() && !req.registry_imports.is_empty(),
        "mixed or missing registry inputs"
    );
    let mut bytes = Vec::new();
    let input = std::fs::File::open(&file.path)?;
    ensure!(input.metadata()?.is_file(), "invalid registry file");
    input
        .take(super::MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= super::MAX_ENTRY_BYTES && qed_core::sha256_hex(&bytes) == file.sha256,
        "registry file changed or too large"
    );
    let modules: Vec<Module> = serde_json::from_slice(&bytes)?;
    drop(bytes);
    let limits = Limits::INITIAL;
    ensure!(
        modules.len() as u64 <= limits.modules
            && req.registry_imports.len() as u64 <= limits.imports,
        "too many modules"
    );
    let mut remaining = BTreeMap::new();
    let mut names = BTreeSet::new();
    let mut sizes = Sizes::default();
    for m in modules {
        ensure!(
            !m.entries.is_empty()
                && m.imports.len() as u64 <= limits.imports
                && names.insert(m.name.clone())
                && qed_core::registry_entries::is_lean_module(&m.name),
            "invalid registry module"
        );
        sizes = sizes.plus(Sizes::of_entries(&m.entries));
        limits
            .check(sizes)
            .map_err(|_| anyhow::anyhow!("registry closure exceeds limits"))?;
        let key = ModuleKey {
            environment: &req.environment,
            image_digest: &req.image,
            lean_module: &m.name,
            imports: &m.imports,
            entries: m
                .entries
                .iter()
                .map(|e| (e.key(), e.lines_sha256()))
                .collect(),
        }
        .sha256();
        ensure!(
            !key.is_empty() && key == m.hash && remaining.insert(key, m).is_none(),
            "changed or repeated registry module"
        );
    }
    let mut stack = Vec::new();
    for (name, hash) in &req.registry_imports {
        ensure!(
            remaining.get(hash).is_some_and(|m| &m.name == name),
            "wrong registry root"
        );
        stack.push(hash.clone());
    }
    let mut resolved = Vec::new();
    let mut seen = BTreeSet::new();
    while let Some(hash) = stack.pop() {
        if !seen.insert(hash.clone()) {
            continue;
        }
        let m = remaining
            .remove(&hash)
            .context("missing registry dependency")?;
        let mut library_imports = Vec::new();
        let mut registry_imports = Vec::new();
        for i in m.imports {
            match i {
                Import::Library(name) => library_imports.push(name),
                Import::Registry(h) => {
                    stack.push(h.clone());
                    registry_imports.push(h)
                }
            }
        }
        let sizes = Sizes::of_entries(&m.entries);
        let entries = m
            .entries
            .iter()
            .map(|e| {
                RegistryEntry::from_stored(e, &e.key(), req, None, true).map_err(anyhow::Error::msg)
            })
            .collect::<anyhow::Result<_>>()?;
        resolved.push(RegistryModule {
            hash,
            module: m.name,
            library_imports,
            registry_imports,
            entries,
            bytes: sizes.bytes,
            declarations: sizes.declarations,
        });
    }
    ensure!(remaining.is_empty(), "unrequested registry module");
    Ok(InMemoryRegistry::new(resolved))
}
