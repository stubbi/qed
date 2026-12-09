//! Held identities for Lake transport, separate from a mounted package manifest.
//!
//! The observed stock mapping format names input and output cache hashes. These 64-bit
//! hashes are indexes, not cryptographic identities or module names. The transport
//! descriptor names the exact mapping bytes and archive bytes. It does not inspect any
//! archive, establish its members' identities or checked views, or grant admission.
//! Only the observed one-archive-per-row profile is supported. Other facets (including
//! native objects) and repeated input or archive hashes are outside this profile.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{
    IdentityError, Result, canonical_bytes, decode_canonical, digest, lowercase_hex, require,
};
use crate::sha256_hex;

pub const LAKE_TRANSPORT_SCHEMA: &str = "qed.lake-transport/v1";
const MAPPING_HEADER: &[u8] = b"\"2026-03-17\"";
const MAX_MAPPING_BYTES: usize = 16 << 20;
const MAX_MAPPING_ROWS: usize = 65_536;
const MAX_ROW_BYTES: usize = 128;
const MAX_TRANSPORT_BYTES: usize = 16 << 20;
const MAX_ARCHIVE_BYTES: u64 = 1 << 30;

/// One ordered association from Lake's input hash to its archive content hash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakeMapRow {
    pub input_hash: String,
    pub lake_hash: String,
}

/// A parsed stock Lake mapping, with the digest and length of its original bytes.
/// Rows remain in file order. No caller can modify them independently of that digest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LakeMapping {
    sha256: String,
    bytes: u64,
    rows: Vec<LakeMapRow>,
}

impl LakeMapping {
    /// Parse the observed JSONL mapping format from Lean 4.33.1 and 4.36.0.
    /// This checks its shape alone, not whether the archives exist or how Lake produced them.
    pub fn parse(raw: &[u8]) -> Result<Self> {
        require(
            raw.len() <= MAX_MAPPING_BYTES,
            "lake.mapping",
            "mapping exceeds the byte limit",
        )?;
        // Accept a file with or without its final line terminator. Hash the original bytes,
        // not a re-encoding. Blank lines within the file are not rows.
        let mut lines = raw
            .strip_suffix(b"\n")
            .unwrap_or(raw)
            .split(|&b| b == b'\n');
        require(
            lines.next() == Some(MAPPING_HEADER),
            "lake.mapping.header",
            "unsupported mapping version",
        )?;
        let mut rows = Vec::new();
        let mut inputs = BTreeSet::new();
        let mut archives = BTreeSet::new();
        for line in lines {
            require(
                rows.len() < MAX_MAPPING_ROWS && line.len() <= MAX_ROW_BYTES,
                "lake.mapping.row",
                "mapping exceeds the row limit",
            )?;
            let [input_hash, artifact]: [String; 2] =
                serde_json::from_slice(line).map_err(|_| IdentityError::Invalid {
                    field: "lake.mapping.row",
                    reason: "expected a pair of JSON strings",
                })?;
            let archive_hash = artifact.strip_suffix(".ltar").unwrap_or_default();
            require(
                lowercase_hex(&input_hash, 16) && lowercase_hex(archive_hash, 16),
                "lake.mapping.row",
                "expected a 64-bit input hash and .ltar archive hash",
            )?;
            require(
                inputs.insert(input_hash.clone()) && archives.insert(archive_hash.to_owned()),
                "lake.mapping.row",
                "repeated input or archive hash is outside the supported profile",
            )?;
            rows.push(LakeMapRow {
                input_hash,
                lake_hash: archive_hash.to_owned(),
            });
        }
        require(!rows.is_empty(), "lake.mapping", "empty mapping")?;
        Ok(Self {
            sha256: sha256_hex(raw),
            bytes: raw.len() as u64,
            rows,
        })
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    pub fn rows(&self) -> &[LakeMapRow] {
        &self.rows
    }
}

/// Archive byte identity and its explicit association in the stock mapping.
/// A later archive reader must establish which module and other files the archive contains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LakeArchive {
    pub input_hash: String,
    pub lake_hash: String,
    pub sha256: String,
    pub bytes: u64,
}

/// Transport-only descriptor for an exact immutable package version. The archive list has
/// exactly one record for each mapping row, in that order. A trusted caller must supply the
/// independently selected package manifest digest and measure the archive bytes; this type
/// does not establish that the archive was built from or contains that package's files.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LakeTransport {
    pub schema: String,
    pub package_version_sha256: String,
    pub mapping_sha256: String,
    pub mapping_bytes: u64,
    pub archives: Vec<LakeArchive>,
}

impl LakeTransport {
    pub fn new(
        package_version_sha256: &str,
        mapping: &LakeMapping,
        archives: Vec<LakeArchive>,
    ) -> Result<Self> {
        digest(package_version_sha256, "lake.package_version_sha256")?;
        let transport = Self {
            schema: LAKE_TRANSPORT_SCHEMA.into(),
            package_version_sha256: package_version_sha256.into(),
            mapping_sha256: mapping.sha256.clone(),
            mapping_bytes: mapping.bytes,
            archives,
        };
        transport.validate(package_version_sha256, mapping)?;
        Ok(transport)
    }

    /// Check exact correspondence to a selected package digest and parsed mapping.
    pub fn validate(&self, package_version_sha256: &str, mapping: &LakeMapping) -> Result<()> {
        require(
            self.schema == LAKE_TRANSPORT_SCHEMA,
            "lake.schema",
            "unsupported transport identity",
        )?;
        digest(package_version_sha256, "lake.package_version_sha256")?;
        require(
            self.package_version_sha256 == package_version_sha256,
            "lake.package_version_sha256",
            "transport names a different package version",
        )?;
        require(
            self.mapping_sha256 == mapping.sha256 && self.mapping_bytes == mapping.bytes,
            "lake.mapping",
            "transport names different mapping bytes",
        )?;
        require(
            self.archives.len() == mapping.rows.len(),
            "lake.archives",
            "archive count differs from mapping",
        )?;
        // The mapping parser already enforces a one-to-one correspondence. Comparing the
        // ordered pairs also bounds the row count and hash lengths before canonical encoding.
        for (archive, row) in self.archives.iter().zip(&mapping.rows) {
            require(
                archive.input_hash == row.input_hash && archive.lake_hash == row.lake_hash,
                "lake.archives",
                "archive association differs from mapping row",
            )?;
            digest(&archive.sha256, "lake.archives.sha256")?;
            require(
                (1..=MAX_ARCHIVE_BYTES).contains(&archive.bytes),
                "lake.archives.bytes",
                "archive size outside the supported range",
            )?;
        }
        Ok(())
    }

    pub fn canonical_bytes(
        &self,
        package_version_sha256: &str,
        mapping: &LakeMapping,
    ) -> Result<Vec<u8>> {
        self.validate(package_version_sha256, mapping)?;
        canonical_bytes(self, MAX_TRANSPORT_BYTES)
    }

    pub fn from_canonical(
        bytes: &[u8],
        package_version_sha256: &str,
        mapping: &LakeMapping,
    ) -> Result<Self> {
        decode_canonical(bytes, MAX_TRANSPORT_BYTES, |transport: &Self| {
            transport.canonical_bytes(package_version_sha256, mapping)
        })
    }

    pub fn digest(&self, package_version_sha256: &str, mapping: &LakeMapping) -> Result<String> {
        Ok(sha256_hex(
            &self.canonical_bytes(package_version_sha256, mapping)?,
        ))
    }
}
