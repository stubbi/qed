//! Private direct-library exports. Registration consumes the reader's exact entries only
//! after the database has sealed the matching kernel evidence. No reuse or public listing.
use super::{KernelRun, Read, Request};
use anyhow::{Context, ensure};
use qed_core::{
    export_check::Visibility,
    library_replay::{image_sha256, is_sha256},
    registry_entries::{Entry, Import, ModuleKey},
    run::{StepKind, StepVerdict},
};
use qed_verify::delta::{DeltaRequest, MAX_ENTRY_BYTES, Reading};
use std::io::{BufRead, BufReader, Read as _};

pub(super) const FC: &str = "v4.33.1-fc-9097e2f9";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    entry: Entry,
    entry_sha256: String,
}

pub(super) fn verified(ask: &DeltaRequest, r: &Reading) -> anyhow::Result<Vec<Entry>> {
    let Some(path) = &ask.entries_out else {
        return Ok(Vec::new());
    };
    let file = std::fs::File::open(path)?;
    // The limit on the units excludes JSON quoting and references.
    let max = MAX_ENTRY_BYTES * 3;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= max,
        "entry file too large"
    );
    let mut rows = BufReader::new(file.take(max + 1)).lines();
    let mut result = Vec::new();
    let mut declared = r.declarations.iter();
    let mut size = 0u64;
    for summary in &r.entries {
        let row: Row = serde_json::from_str(&rows.next().context("missing entry")??)?;
        let entry = row.entry;
        size += entry.lines.len() as u64;
        ensure!(
            size <= MAX_ENTRY_BYTES
                && entry.environment == ask.environment
                && entry.form == r.canonical.form
                && !entry.statement
                && entry.lines.ends_with('\n')
                && entry.lines.len() as u64 == summary.lines_bytes
                && entry.lines_sha256() == summary.lines_sha256
                && row.entry_sha256 == summary.entry_sha256
                && entry.key() == summary.entry_sha256
                && entry.constants.len() == summary.names.len()
                && !entry.constants.is_empty(),
            "entry differs from the reading"
        );
        for (i, c) in entry.constants.iter().enumerate() {
            let d = declared.next().context("missing declaration")?;
            ensure!(
                d.name == c.name
                    && summary.names[i] == c.name
                    && (if d.kind == "def" {
                        "definition"
                    } else {
                        &d.kind
                    }) == c.kind.as_str()
                    && d.type_sha256 == c.type_sha256
                    && c.statement_sha256
                        .as_ref()
                        .is_none_or(|s| s == &d.statement_sha256)
                    && (i != 0
                        || (d.closure_sha256 == entry.closure_sha256
                            && d.copy == entry.copy
                            && d.level_params == entry.levels
                            && d.axioms == entry.axioms)),
                "entry constant differs from the reading"
            );
        }
        result.push(entry);
    }
    ensure!(
        size == r.entry_bytes && rows.next().is_none(),
        "entry file differs"
    );
    Ok(result)
}

fn imports(read: &Read) -> Vec<Import> {
    read.library_modules
        .iter()
        .cloned()
        .map(Import::Library)
        .collect()
}

pub(super) fn bind(
    req: &Request,
    read: &Read,
    kernels: &mut [KernelRun],
    expected: &[(String, String)],
) -> anyhow::Result<()> {
    if read.entries.is_empty()
        || kernels.is_empty()
        || !kernels.iter().all(|k| k.step.verdict == StepVerdict::Ok)
    {
        return Ok(());
    }
    ensure!(
        req.environment == FC
            && req.visibility == Visibility::Private
            && req.imports.is_empty()
            && !req.namespace.is_empty()
            && kernels.len() == expected.len()
            && kernels.len() == 2,
        "unexpected registry scope or profile"
    );
    let entries = read
        .entries
        .iter()
        .map(|e| (e.key(), e.lines_sha256()))
        .collect();
    let module = ModuleKey {
        environment: &req.environment,
        image_digest: &read.image,
        lean_module: &req.module,
        imports: &imports(read),
        entries,
    }
    .sha256();
    ensure!(is_sha256(&module), "invalid module identity");
    for k in kernels {
        let step = &mut k.step;
        let name = step
            .name
            .strip_prefix("kernel:")
            .context("missing kernel name")?;
        let binary = &expected
            .iter()
            .find(|(n, _)| n == name)
            .context("unknown kernel")?
            .1;
        // The build identity is the immutable verifier image containing the export
        // binary. Its binary identity is measured separately from the mounted profile.
        let build = image_sha256(&step.image).context("unpinned checker build")?;
        ensure!(
            step.kind == StepKind::Kernel
                && step.counts
                && step.exit_code == Some(0)
                && step.signal.is_none()
                && is_sha256(binary)
                && step
                    .outputs
                    .get("parser")
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty()),
            "missing counted checker evidence"
        );
        step.outputs
            .insert("registry_module_sha256".into(), module.clone().into());
        step.outputs
            .insert("binary_sha256".into(), binary.clone().into());
        step.outputs
            .insert("kernel_build_sha256".into(), build.into());
    }
    Ok(())
}
