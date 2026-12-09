//! Canonical identity of a staged source tree. It names the exact mounted files, directory
//! structure and normalized modes. The trusted capture adapter must compare these fields to a
//! frozen filesystem. This descriptor does not establish repository provenance or entitlement.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::{Result, canonical_bytes, decode_canonical, digest, path, require};
use crate::sha256_hex;

pub const SOURCE_TREE_SCHEMA: &str = "qed.source-tree/v1";
const MAX_ENTRIES: usize = 65_536;
const MAX_FILE_BYTES: u64 = 64 << 20;
const MAX_TOTAL_BYTES: u64 = 512 << 20;
const MAX_METADATA_BYTES: usize = 32 << 20;
const MAX_COMPONENT_BYTES: usize = 255;
const MAX_COMPONENTS: usize = 128;
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

/// A directory or regular file in the source mount, relative to its root. Symbolic links, Git
/// metadata, Lake's working directory, and special files are outside the first profile.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum SourceTreeEntry {
    Directory {
        path: String,
        mode: u32,
    },
    File {
        path: String,
        mode: u32,
        bytes: u64,
        sha256: String,
    },
}

impl SourceTreeEntry {
    pub fn path(&self) -> &str {
        match self {
            Self::Directory { path, .. } | Self::File { path, .. } => path,
        }
    }
    fn bytes(&self) -> u64 {
        match self {
            Self::Directory { .. } => 0,
            Self::File { bytes, .. } => *bytes,
        }
    }
}

/// A bounded accounting gate shared by the descriptor validator and the filesystem inventory.
/// Reserve each entry before reading its file or retaining its metadata. It validates path shape
/// and sizes, not uniqueness, directory ancestry or byte identity.
#[derive(Debug, Default)]
pub struct SourceTreeBudget {
    entries: usize,
    file_bytes: u64,
    metadata_bytes: usize,
}

impl SourceTreeBudget {
    pub fn reserve(&mut self, name: &str, bytes: u64) -> Result<()> {
        require(
            path(name)
                && name.split('/').count() <= MAX_COMPONENTS
                && name.split('/').all(|component| {
                    component.len() <= MAX_COMPONENT_BYTES
                        && !component.eq_ignore_ascii_case(".git")
                        && !component.eq_ignore_ascii_case(".lake")
                }),
            "source.entries.path",
            "unsupported source path",
        )?;
        require(
            self.entries < MAX_ENTRIES,
            "source.entries",
            "source entry count exceeds the limit",
        )?;
        require(
            bytes <= MAX_FILE_BYTES,
            "source.entries.bytes",
            "source file exceeds the byte limit",
        )?;
        require(
            bytes <= MAX_TOTAL_BYTES - self.file_bytes,
            "source.entries.bytes",
            "source tree exceeds the total file byte limit",
        )?;
        // Bound the worst case for UTF-8 JSON escaping and entry framing, before canonical
        // serialization or retention of the next entry. Reserve room for the descriptor itself.
        let metadata = name.len().saturating_mul(6).saturating_add(256);
        require(
            metadata <= (MAX_METADATA_BYTES - 128) - self.metadata_bytes,
            "source.entries",
            "source metadata exceeds the limit",
        )?;
        self.entries += 1;
        self.file_bytes += bytes;
        self.metadata_bytes += metadata;
        Ok(())
    }
}

/// The root is an implicit directory of mode 0755, even for an empty tree. Every child directory,
/// including an empty one, has an explicit entry. Entries are strictly ordered by their exact
/// UTF-8 path bytes. A file's mode is either 0644 or 0755. File lengths and digests are the bytes
/// observed at the frozen source mount, with no newline or text normalization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceTree {
    pub schema: String,
    pub entries: Vec<SourceTreeEntry>,
}

impl SourceTree {
    pub fn new(entries: Vec<SourceTreeEntry>) -> Result<Self> {
        let tree = Self {
            schema: SOURCE_TREE_SCHEMA.into(),
            entries,
        };
        tree.validate()?;
        Ok(tree)
    }

    pub fn validate(&self) -> Result<()> {
        require(
            self.schema == SOURCE_TREE_SCHEMA,
            "source.schema",
            "unsupported source tree schema",
        )?;
        require(
            self.entries.len() <= MAX_ENTRIES,
            "source.entries",
            "source entry count exceeds the limit",
        )?;
        require(
            self.entries.windows(2).all(|p| p[0].path() < p[1].path()),
            "source.entries",
            "source paths must be strictly sorted and distinct",
        )?;
        let mut budget = SourceTreeBudget::default();
        let mut directories = BTreeSet::new();
        for entry in &self.entries {
            let name = entry.path();
            budget.reserve(name, entry.bytes())?;
            if let Some((parent, _)) = name.rsplit_once('/') {
                require(
                    directories.contains(parent),
                    "source.entries.path",
                    "source path's parent must be a listed directory",
                )?;
            }
            match entry {
                SourceTreeEntry::Directory { mode, .. } => {
                    require(
                        *mode == 0o755,
                        "source.entries.mode",
                        "expected directory mode 0755",
                    )?;
                    directories.insert(name);
                }
                SourceTreeEntry::File {
                    mode,
                    bytes,
                    sha256,
                    ..
                } => {
                    require(
                        matches!(mode, 0o644 | 0o755),
                        "source.entries.mode",
                        "expected file mode 0644 or 0755",
                    )?;
                    digest(sha256, "source.entries.sha256")?;
                    require(
                        *bytes != 0 || sha256 == EMPTY_SHA256,
                        "source.entries.sha256",
                        "empty file has the wrong SHA-256",
                    )?;
                }
            }
        }
        Ok(())
    }

    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        canonical_bytes(self, MAX_METADATA_BYTES)
    }

    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        decode_canonical(bytes, MAX_METADATA_BYTES, Self::canonical_bytes)
    }

    /// Digest used as `BuildInputs.source_tree_sha256` after trusted source capture.
    pub fn digest(&self) -> Result<String> {
        Ok(sha256_hex(&self.canonical_bytes()?))
    }
}
