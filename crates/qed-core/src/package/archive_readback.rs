//! Evidence from independent stock Lake archive restoration in an isolated run.
//! The checked module bytes and transport bytes are distinct identities. Admission
//! requires their observed relationship, including the trace Lake reconstructs.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context as _, ensure};
use serde::{Deserialize, Serialize};

use super::{Artifact, ArtifactRole, LakeTransport, PackageVersion, PartKind};

pub const ARCHIVE_READBACK_SCHEMA: &str = "qed.lake-archive-readback/v1";
const TRACE_SCHEMA: &str = "2025-09-10";
const MAX_TRACE_BYTES: usize = 16 << 10;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoredFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveReadbackRecord {
    pub module: String,
    pub input_hash: String,
    pub lake_hash: String,
    pub archive_sha256: String,
    pub archive_bytes: u64,
    /// The exact restored non-trace file roster, sorted by portable path.
    pub files: Vec<RestoredFile>,
    /// Lake strips the original input hash and diagnostic log when packing.
    /// This is the actual reconstructed trace text from the stock reader.
    pub trace_json: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArchiveReadback {
    pub schema: String,
    /// In exact Lake map order, one record for each own ordinary module.
    pub records: Vec<ArchiveReadbackRecord>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RestoredTrace {
    schema_version: String,
    dep_hash: String,
    outputs: TraceOutputs,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TraceOutputs {
    m: bool,
    o: Vec<String>,
    i: String,
    c: String,
}

fn output(file: &Artifact, suffix: &str) -> anyhow::Result<String> {
    Ok(format!(
        "{}.{suffix}",
        file.lake_hash
            .as_deref()
            .context("missing Lake file hash")?
    ))
}

impl ArchiveReadback {
    /// Compare the measured restoration against the exact package and transport.
    /// This validates evidence data, not execution; the admission caller must bind
    /// successful sandbox readback in the sealed attestation.
    pub fn validate(
        &self,
        version: &PackageVersion,
        transport: &LakeTransport,
    ) -> anyhow::Result<()> {
        version.validate()?;
        ensure!(
            self.schema == ARCHIVE_READBACK_SCHEMA
                && self.records.len() == version.modules.len()
                && self.records.len() == transport.archives.len()
                && (1..=16).contains(&self.records.len()),
            "archive readback roster differs from the ordinary package"
        );
        let modules: BTreeMap<_, _> = version
            .modules
            .iter()
            .map(|m| (m.identity.module.as_str(), m))
            .collect();
        let files: BTreeMap<_, _> = version.files.iter().map(|f| (f.path.as_str(), f)).collect();
        let mut seen_modules = BTreeSet::new();
        let mut seen_files = BTreeSet::new();
        for (row, archive) in self.records.iter().zip(&transport.archives) {
            ensure!(
                row.input_hash == archive.input_hash
                    && row.lake_hash == archive.lake_hash
                    && row.archive_sha256 == archive.sha256
                    && row.archive_bytes == archive.bytes
                    && seen_modules.insert(row.module.as_str()),
                "restored archive identity differs"
            );
            let module = modules
                .get(row.module.as_str())
                .context("restored module missing from package")?;
            ensure!(
                module.parts.len() == 1 && module.parts[0].kind == PartKind::Olean,
                "archive readback requires ordinary module parts"
            );
            let prefix = row.module.replace('.', "/");
            let olean = format!(".lake/build/lib/lean/{prefix}.olean");
            let ilean = format!(".lake/build/lib/lean/{prefix}.ilean");
            let c = format!(".lake/build/ir/{prefix}.c");
            let trace = format!(".lake/build/lib/lean/{prefix}.trace");
            ensure!(
                module.parts[0].path == olean && row.files.len() == 3,
                "restored ordinary file roster differs"
            );
            let o = *files.get(olean.as_str()).context("package olean missing")?;
            let i = *files.get(ilean.as_str()).context("package ilean missing")?;
            let c_file = *files.get(c.as_str()).context("package C file missing")?;
            let producer_trace = *files.get(trace.as_str()).context("package trace missing")?;
            ensure!(
                o.role == ArtifactRole::Module
                    && o.sha256 == module.parts[0].sha256
                    && i.role == ArtifactRole::Lake
                    && c_file.role == ArtifactRole::Lake
                    && producer_trace.role == ArtifactRole::Lake,
                "restored module file roles differ"
            );
            let mut expected = [o, i, c_file];
            expected.sort_by(|a, b| a.path.cmp(&b.path));
            for (actual, file) in row.files.iter().zip(expected) {
                ensure!(
                    actual.path == file.path
                        && actual.sha256 == file.sha256
                        && actual.bytes == file.size
                        && seen_files.insert(actual.path.as_str()),
                    "restored file differs from the checked producer"
                );
            }
            ensure!(
                row.trace_json.len() <= MAX_TRACE_BYTES,
                "restored trace exceeds bound"
            );
            let trace_value: RestoredTrace = serde_json::from_str(&row.trace_json)?;
            ensure!(
                trace_value.schema_version == TRACE_SCHEMA
                    && trace_value.dep_hash == row.input_hash
                    && !trace_value.outputs.m
                    && trace_value.outputs.o == [output(o, "olean")?]
                    && trace_value.outputs.i == output(i, "ilean")?
                    && trace_value.outputs.c == output(c_file, "c")?,
                "restored trace differs from exact input and output identities"
            );
            // The original producer trace is retained separately as a transport artifact.
            ensure!(
                seen_files.insert(producer_trace.path.as_str()),
                "duplicate restored trace"
            );
        }
        ensure!(
            seen_modules.len() == modules.len()
                && version
                    .files
                    .iter()
                    .filter(|f| f.role != ArtifactRole::Source)
                    .all(|f| seen_files.contains(f.path.as_str())),
            "archive readback omitted a package build file"
        );
        Ok(())
    }

    pub fn digest(&self) -> anyhow::Result<String> {
        Ok(crate::canonical::sha256_of_serializable(self)?)
    }
}
