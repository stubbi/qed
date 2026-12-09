//! Scoped logical keys and exact immutable provider references.

use super::{ArtifactError, ArtifactResult};
use crate::package::Scope;

const MAX_ARTIFACT_BYTES: u64 = 1 << 30;
const MAX_VERSION_BYTES: usize = 1024;

fn sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn scope_valid(scope: Scope) -> bool {
    match scope {
        Scope::Public => true,
        Scope::Owner { owner_id } => !owner_id.is_nil(),
    }
}

/// Operator-pinned identity of a concrete configured storage namespace and immutable version
/// policy. The provider adapter must establish it. The digest alone does not establish that
/// the provider is configured correctly or grants access.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StoreId(String);

impl StoreId {
    pub fn new(value: String) -> ArtifactResult<Self> {
        if !sha256(&value) {
            return Err(ArtifactError::InvalidIdentity(
                "store id must be a lowercase SHA-256",
            ));
        }
        Ok(Self(value))
    }

    pub fn digest(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ArtifactDigest {
    sha256: String,
    bytes: u64,
}

impl ArtifactDigest {
    pub fn new(sha256_value: String, bytes: u64) -> ArtifactResult<Self> {
        if !sha256(&sha256_value) || bytes > MAX_ARTIFACT_BYTES {
            return Err(ArtifactError::InvalidIdentity(
                "artifact digest or byte length",
            ));
        }
        Ok(Self {
            sha256: sha256_value,
            bytes,
        })
    }

    pub fn sha256(&self) -> &str {
        &self.sha256
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

pub(super) fn scoped_path(scope: Scope, key: &str) -> String {
    match scope {
        Scope::Public => key.into(),
        Scope::Owner { owner_id } => format!("owners/{owner_id}/{key}"),
    }
}

/// A provider-issued immutable version of one logical key. The provider namespace is explicit:
/// a version id from a different bucket or configuration never authorizes a read here.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version<K> {
    store: StoreId,
    key: K,
    version_id: String,
}

impl<K> Version<K> {
    pub fn new(store: StoreId, key: K, version_id: String) -> ArtifactResult<Self> {
        // A provider's actual versioning support must be qualified separately. Reject the common
        // unversioned sentinel and malformed identifiers even before asking that adapter.
        if version_id.is_empty()
            || version_id.len() > MAX_VERSION_BYTES
            || version_id == "null"
            || version_id
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(ArtifactError::InvalidIdentity(
                "immutable provider version id",
            ));
        }
        Ok(Self {
            store,
            key,
            version_id,
        })
    }

    pub fn store_id(&self) -> &StoreId {
        &self.store
    }

    pub fn key(&self) -> &K {
        &self.key
    }

    pub fn version_id(&self) -> &str {
        &self.version_id
    }
}
