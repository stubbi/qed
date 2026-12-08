//! Scoped logical keys and exact immutable provider references.

use uuid::Uuid;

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

    fn content_path(&self) -> String {
        format!("sha256/{}/{}", &self.sha256[..2], self.sha256)
    }
}

pub(super) fn scoped_path(scope: Scope, key: &str) -> String {
    match scope {
        Scope::Public => key.into(),
        Scope::Owner { owner_id } => format!("owners/{owner_id}/{key}"),
    }
}

/// One input object of a particular immutable writer generation. A failed or ambiguous
/// conditional creation cannot be resumed by reading the newest staged object.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StageKey {
    scope: Scope,
    generation: Uuid,
    artifact: ArtifactDigest,
}

impl StageKey {
    pub fn new(scope: Scope, generation: Uuid, artifact: ArtifactDigest) -> ArtifactResult<Self> {
        if !scope_valid(scope) || generation.is_nil() {
            return Err(ArtifactError::InvalidIdentity(
                "staging scope or generation",
            ));
        }
        Ok(Self {
            scope,
            generation,
            artifact,
        })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn generation(&self) -> Uuid {
        self.generation
    }

    pub fn artifact(&self) -> &ArtifactDigest {
        &self.artifact
    }

    pub fn storage_path(&self) -> String {
        scoped_path(
            self.scope,
            &format!("tmp/{}/{}", self.generation, self.artifact.content_path()),
        )
    }
}

/// The immutable content address within one visibility scope. Its byte length remains part of the
/// checked descriptor even though the storage path is selected by the digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FinalKey {
    scope: Scope,
    artifact: ArtifactDigest,
}

impl FinalKey {
    pub fn new(scope: Scope, artifact: ArtifactDigest) -> ArtifactResult<Self> {
        if !scope_valid(scope) {
            return Err(ArtifactError::InvalidIdentity("final artifact scope"));
        }
        Ok(Self { scope, artifact })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn artifact(&self) -> &ArtifactDigest {
        &self.artifact
    }

    pub fn storage_path(&self) -> String {
        scoped_path(self.scope, &self.artifact.content_path())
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

pub type StageVersion = Version<StageKey>;
pub type FinalVersion = Version<FinalKey>;
