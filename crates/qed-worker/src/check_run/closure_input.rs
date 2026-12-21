//! Translate an owner-resolved registry closure into a counted-kernel request.
//! Registry keys bind the image and the complete entry records. The kernel
//! transport hashes only fields sent to the process. Never substitute one
//! for the other in the database, a target, or an attestation.
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, ensure};
use qed_core::{
    db::registry_entries::{LoadedEntry, LoadedModule},
    library_replay::image_sha256,
    registry_entries::{Import, Limits, ModuleKey, Sizes},
};
use qed_verify::kernel_export as ke;

/// Input to dispatch, and the original registry module keys in kernel order.
pub struct Bound {
    pub request: ke::KernelRequest,
    pub registry_order: Vec<String>,
    pub library_order: Vec<String>,
}

fn unit(row: &LoadedEntry, environment: &str) -> anyhow::Result<ke::Entry> {
    let e = &row.entry;
    ensure!(
        e.environment == environment
            && e.problem(&Limits::INITIAL).is_none()
            && !e.copy
            && e.key() == row.entry_sha256
            && e.lines_sha256() == row.lines_sha256
            && e.lines.ends_with('\n')
            && !e.lines.contains('\r')
            && !e.lines.starts_with('\n')
            && !e.lines.contains("\n\n"),
        "invalid, changed or unsupported registry entry"
    );
    Ok(ke::Entry {
        name: e
            .constants
            .first()
            .context("missing entry name")?
            .name
            .clone(),
        entry_sha256: row.entry_sha256.clone(),
        form: e.form.clone(),
        lines_sha256: row.lines_sha256.clone(),
        copy: false,
        lines: e.lines.split_terminator('\n').map(str::to_owned).collect(),
    })
}

/// Bind a child reading to the complete set of requested registry roots and
/// the modules resolved for this owner. Preserve repeated library imports.
pub fn imports(
    reading: &qed_verify::delta::Reading,
    requested: &[qed_core::export_check::Import],
    loaded: &[LoadedModule],
) -> anyhow::Result<Vec<ke::Import>> {
    let resolved: BTreeMap<_, _> = loaded
        .iter()
        .map(|m| (m.module_sha256.as_str(), m.lean_module.as_str()))
        .collect();
    let seen: BTreeSet<_> = reading
        .registry_modules
        .iter()
        .map(String::as_str)
        .collect();
    ensure!(
        resolved.len() == loaded.len()
            && seen.len() == reading.registry_modules.len()
            && seen.iter().copied().eq(resolved.keys().copied()),
        "reader and worker resolved different registry modules"
    );
    for i in requested {
        ensure!(
            resolved.get(i.hash.as_str()) == Some(&i.module.as_str()),
            "registry import identity differs"
        );
    }
    header(&reading.direct_imports, &reading.library_imports, requested)
}

fn header(
    direct: &[String],
    library: &[String],
    requested: &[qed_core::export_check::Import],
) -> anyhow::Result<Vec<ke::Import>> {
    ensure!(
        direct.len() <= qed_verify::delta::MAX_IMPORTS && requested.len() <= direct.len(),
        "too many imports"
    );
    let roots: BTreeMap<_, _> = requested
        .iter()
        .map(|i| (i.module.as_str(), i.hash.as_str()))
        .collect();
    ensure!(roots.len() == requested.len(), "duplicate registry binding");
    let mut names = BTreeSet::new();
    let mut libs = library.iter();
    let mut result = Vec::new();
    for name in direct {
        let registry = if let Some(hash) = roots.get(name.as_str()) {
            names.insert(name);
            Some(hash.to_string())
        } else {
            ensure!(libs.next() == Some(name), "library order differs");
            None
        };
        result.push(ke::Import {
            module: name.clone(),
            registry,
        });
    }
    ensure!(
        libs.next().is_none() && names.len() == requested.len(),
        "unused import"
    );
    Ok(result)
}

/// The caller must resolve scope, counting and defects before calling this.
/// The header uses original registry hashes and the reader's exact import
/// order. The input must not already contain any transport modules.
pub fn bind(
    mut request: ke::KernelRequest,
    pool: &ke::Pool,
    image: &str,
    declarations: u64,
    loaded: &[LoadedModule],
) -> anyhow::Result<Bound> {
    let limits = Limits::INITIAL;
    ensure!(
        pool.image_digest == format!("sha256:{}", image_sha256(image).context("unpinned image")?)
            && request.registry_modules.is_empty()
            && declarations > 0
            && !request.export.lines.is_empty()
            && !request.export.lines.iter().any(String::is_empty)
            && request.imports.len() as u64 <= limits.imports
            && loaded.len() as u64 <= limits.modules,
        "unexpected closure or image"
    );
    let mut sizes = Sizes {
        bytes: request
            .export
            .lines
            .iter()
            .map(|l| l.len() as u64 + 1)
            .sum(),
        lines: request.export.lines.len() as u64,
        declarations,
        modules: loaded.len() as u64,
    };
    let mut pending = BTreeMap::new();
    let mut names = BTreeSet::new();
    for m in loaded {
        ensure!(
            m.image_digest == image
                && m.environment == pool.environment
                && !m.entries.is_empty()
                && m.imports.len() as u64 <= limits.imports
                && names.insert(m.lean_module.as_str())
                && pending.insert(m.module_sha256.as_str(), m).is_none(),
            "invalid or duplicate registry module"
        );
        for row in &m.entries {
            sizes = sizes.plus(Sizes::of_entries(std::slice::from_ref(&row.entry)));
        }
    }
    limits
        .check(sizes)
        .map_err(|_| anyhow::anyhow!("registry closure exceeds limits"))?;
    let mut by_key: BTreeMap<&str, ke::Import> = BTreeMap::new();
    let mut originals = BTreeMap::new();
    while !pending.is_empty() {
        let before = pending.len();
        for (key, m) in pending.clone() {
            if m.imports
                .iter()
                .filter_map(Import::registry)
                .any(|h| !by_key.contains_key(h))
            {
                continue;
            }
            let verified = ModuleKey {
                environment: &m.environment,
                image_digest: image,
                lean_module: &m.lean_module,
                imports: &m.imports,
                entries: m
                    .entries
                    .iter()
                    .map(|e| (e.entry_sha256.clone(), e.lines_sha256.clone()))
                    .collect(),
            }
            .sha256();
            ensure!(
                verified == key && !key.is_empty(),
                "registry module identity differs"
            );
            let mut wire = ke::RegistryModule {
                hash: String::new(),
                module: m.lean_module.clone(),
                environment: m.environment.clone(),
                imports: m
                    .imports
                    .iter()
                    .map(|i| match i {
                        Import::Registry(hash) => Ok(by_key[hash.as_str()].clone()),
                        Import::Library(name) => library(name, &names),
                    })
                    .collect::<anyhow::Result<_>>()?,
                entries: m
                    .entries
                    .iter()
                    .map(|e| unit(e, &pool.environment))
                    .collect::<anyhow::Result<_>>()?,
            };
            wire.hash = ke::registry_module_sha256(&wire)?;
            ensure!(
                originals.insert(wire.hash.clone(), key).is_none(),
                "duplicate kernel module"
            );
            by_key.insert(
                key,
                ke::Import {
                    module: m.lean_module.clone(),
                    registry: Some(wire.hash.clone()),
                },
            );
            request.registry_modules.push(wire);
            pending.remove(key);
        }
        ensure!(
            pending.len() < before,
            "missing or cyclic registry dependency"
        );
    }
    for i in &mut request.imports {
        if let Some(key) = &i.registry {
            let translated = by_key
                .get(key.as_str())
                .context("missing registry import")?;
            ensure!(
                translated.module == i.module,
                "registry import name differs"
            );
            *i = translated.clone();
        } else {
            library(&i.module, &names)?;
        }
    }
    let input = request.kernel_input(pool)?;
    let registry_order = input
        .registry_modules
        .iter()
        .map(|h| originals[h].to_string())
        .collect();
    Ok(Bound {
        library_order: input.library_imports,
        request,
        registry_order,
    })
}

fn library(name: &str, registry: &BTreeSet<&str>) -> anyhow::Result<ke::Import> {
    ensure!(
        !registry.contains(name),
        "library and registry module names overlap"
    );
    Ok(ke::Import {
        module: name.into(),
        registry: None,
    })
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use qed_core::registry_entries::{Constant, ConstantKind, Entry, EntryKind};

    fn image() -> String {
        format!("qed-env@sha256:{}", "a".repeat(64))
    }
    fn pool() -> ke::Pool {
        ke::Pool {
            environment: "v4.33.1-fc-9097e2f9".into(),
            image_digest: format!("sha256:{}", "a".repeat(64)),
            name_table_sha256: "b".repeat(64),
        }
    }

    pub(in crate::check_run) fn module(name: &str, imports: Vec<Import>) -> LoadedModule {
        let entry = Entry {
            environment: pool().environment,
            kind: EntryKind::Theorem,
            levels: vec![],
            constants: vec![Constant {
                name: format!("{name}.t"),
                kind: ConstantKind::Theorem,
                type_sha256: "1".repeat(64),
                value_sha256: Some("2".repeat(64)),
                statement_sha256: Some("3".repeat(64)),
            }],
            lines: format!("{{\"unit\":\"{name}\"}}\n"),
            form: ke::CANONICAL_FORM.into(),
            library: vec![],
            entries: vec![],
            closure_sha256: "4".repeat(64),
            axioms: vec![],
            statement: false,
            copy: false,
        };
        let row = LoadedEntry {
            entry_sha256: entry.key(),
            lines_sha256: entry.lines_sha256(),
            entry,
        };
        let key = ModuleKey {
            environment: &pool().environment,
            image_digest: &image(),
            lean_module: name,
            imports: &imports,
            entries: vec![(row.entry_sha256.clone(), row.lines_sha256.clone())],
        }
        .sha256();
        LoadedModule {
            module_sha256: key,
            lean_module: name.into(),
            environment: pool().environment,
            image_digest: image(),
            imports,
            entries: vec![row],
        }
    }

    fn request(m: &LoadedModule) -> ke::KernelRequest {
        let lines = vec!["{\"submission\":true}".to_string()];
        ke::KernelRequest {
            schema: ke::REQUEST_SCHEMA.into(),
            environment: pool().environment,
            library: ke::Library {
                image_digest: pool().image_digest,
                name_table_sha256: pool().name_table_sha256,
            },
            export: ke::CanonicalExport {
                form: ke::CANONICAL_FORM.into(),
                sha256: ke::lines_sha256(&lines),
                lines,
            },
            imports: vec![ke::Import {
                module: m.lean_module.clone(),
                registry: Some(m.module_sha256.clone()),
            }],
            registry_modules: vec![],
        }
    }

    #[test]
    fn hashes_each_format_separately_and_preserves_kernel_order() {
        let a = module("A", vec![Import::Library("Init".into())]);
        let b = module("B", vec![Import::Registry(a.module_sha256.clone())]);
        let load = [b.clone(), a.clone()];
        let bound = bind(request(&b), &pool(), &image(), 1, &load).unwrap();
        let input = bound.request.kernel_input(&pool()).unwrap();
        assert_eq!(input.library_imports, ["Init"]);
        assert_eq!(bound.registry_order, [a.module_sha256, b.module_sha256]);
        assert_ne!(input.registry_modules, bound.registry_order);
        let text = String::from_utf8(input.bytes).unwrap();
        assert!(
            text.find(&a.entries[0].entry.lines).unwrap()
                < text.find(&b.entries[0].entry.lines).unwrap()
        );
    }

    #[test]
    fn changed_records_wrong_scope_and_unused_or_missing_modules_fail() {
        let a = module("A", vec![Import::Library("Init".into())]);
        let b = module("B", vec![Import::Registry(a.module_sha256.clone())]);
        let run = |r, mods: &[LoadedModule]| bind(r, &pool(), &image(), 1, mods);
        assert!(run(request(&b), std::slice::from_ref(&b)).is_err());
        assert!(run(request(&a), &[a.clone(), b.clone()]).is_err());
        let mut alias = request(&a);
        alias.imports[0].module = "Other".into();
        assert!(run(alias, std::slice::from_ref(&a)).is_err());
        for change in [
            (|m: &mut LoadedModule| m.image_digest.push('0')) as fn(&mut LoadedModule),
            |m| m.environment.push('0'),
            |m| m.entries[0].entry.lines.push(' '),
            |m| m.entries[0].entry.constants[0].name.push('x'),
            |m| m.entries[0].entry.statement = true,
            |m| m.entries[0].entry_sha256 = "b".repeat(64),
            |m| m.imports.clear(),
        ] {
            let mut bad = a.clone();
            change(&mut bad);
            assert!(run(request(&b), &[b.clone(), bad]).is_err());
        }
        assert!(
            bind(
                request(&a),
                &pool(),
                &image(),
                Limits::INITIAL.declarations,
                &[a]
            )
            .is_err()
        );
    }

    #[test]
    fn direct_imports_keep_the_headers_order_and_exclude_transitive_roots() {
        let binding = qed_core::export_check::Import {
            module: "R".into(),
            hash: "b".repeat(64),
        };
        let req = std::slice::from_ref(&binding);
        let direct = ["Init".into(), "R".into(), "Other".into(), "Init".into()];
        let libs = ["Init".into(), "Other".into(), "Init".into()];
        let ordered = header(&direct, &libs, req).unwrap();
        assert_eq!(ordered[1].registry.as_ref(), Some(&binding.hash));
        assert_eq!(ordered[2].module, "Other");
        assert_eq!(ordered.len(), 4);
        assert!(header(&libs, &libs, req).is_err());
        assert!(header(&direct, &libs[..2], req).is_err());
        assert!(header(&direct, &libs, &[binding.clone(), binding]).is_err());
    }

    #[tokio::test]
    async fn resolved_statement_binds_both_paths_to_the_owner_and_immutable_input() {
        use super::super::{
            imports as registry, input,
            tests::{read_of, request_in},
        };
        use qed_core::export_check::{Subject, Target};
        let mut m = module("Challenge", vec![Import::Library("Init".into())]);
        let row = &mut m.entries[0];
        row.entry.statement = true;
        row.entry.axioms = vec!["sorryAx".into()];
        row.entry_sha256 = row.entry.key();
        let target = row.entry_sha256.clone();
        m.module_sha256 = ModuleKey {
            environment: &m.environment,
            image_digest: &m.image_digest,
            lean_module: &m.lean_module,
            imports: &m.imports,
            entries: vec![(target.clone(), row.lines_sha256.clone())],
        }
        .sha256();
        let mut req = request_in(&pool().environment);
        req.fresh = true;
        req.imports = vec![qed_core::export_check::Import {
            module: m.lean_module.clone(),
            hash: m.module_sha256.clone(),
        }];
        req.subject = Subject::Pair {
            target: Target::Statement {
                entry_sha256: target.clone(),
            },
            expected: vec!["OMA.solution".into()],
            style: "statement".into(),
        };
        let dir = tempfile::tempdir().unwrap();
        let mut read = read_of(dir.path());
        read.image = image();
        read.library_modules.clear();
        read.name_table_sha256 = pool().name_table_sha256;
        read.target_sha256 = Some(target);
        read.claim.target = Some("Challenge.t".into());
        let imports = request(&m).imports;
        let bound = registry::bind(&req, &read, imports.clone(), std::slice::from_ref(&m)).unwrap();
        read.resolved = Some(std::sync::Arc::new(bound));
        assert!(registry::matches(&req, &read));
        assert_eq!(registry::libraries(&read), ["Init"]);
        let first = input::encode(&read, pool()).await.unwrap();
        let checked: ke::KernelRequest = serde_json::from_slice(&first).unwrap();
        assert_eq!(
            checked.kernel_input(&pool()).unwrap().library_imports,
            ["Init"]
        );
        let mut other = req.clone();
        other.owner = uuid::Uuid::new_v4();
        assert!(!registry::matches(&other, &read));
        other = req.clone();
        other.fresh = false;
        assert!(!registry::matches(&other, &read));
        let mut bad = read.clone();
        bad.target_sha256 = Some("0".repeat(64));
        assert!(!registry::matches(&req, &bad));
        assert!(registry::bind(&req, &bad, imports.clone(), std::slice::from_ref(&m)).is_err());
        std::fs::write(&read.canonical, b"changed").unwrap();
        assert!(registry::bind(&req, &read, imports, &[m]).is_err());
        assert_eq!(input::encode(&read, pool()).await.unwrap(), first);
        read.canonical_sha256 = "0".repeat(64);
        assert!(input::encode(&read, pool()).await.is_err());
    }
}
