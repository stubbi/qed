//! Immutable identity of the code-owned offline Lake recipe. A profile identifies
//! the exact build image and Lake reader; it is not a qualification or admission.

use super::{LakeOverrideVersion, Result, canonical_bytes, decode_canonical, digest, require};
use serde::{Deserialize, Serialize};

const SCHEMA: &str = "qed.registry-build-profile/v1";
const MAX_BYTES: usize = 4096;
const RECIPE: &str = "pure-lean-toml-offline-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum LakeReader {
    #[serde(rename = "leanprover/lean4:v4.33.1")]
    V4331,
    #[serde(rename = "leanprover/lean4:v4.36.0")]
    V4360,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryBuildProfile {
    schema: String,
    recipe: String,
    verifier_image_sha256: String,
    release: LakeReader,
}

impl RegistryBuildProfile {
    pub fn new(release: &str, verifier_image_sha256: &str) -> Result<Self> {
        let release = match release {
            "leanprover/lean4:v4.33.1" => LakeReader::V4331,
            "leanprover/lean4:v4.36.0" => LakeReader::V4360,
            _ => {
                return Err(super::IdentityError::Invalid {
                    field: "build_profile.release",
                    reason: "no supported Lake reader recipe for this release",
                });
            }
        };
        let profile = Self {
            schema: SCHEMA.into(),
            recipe: RECIPE.into(),
            verifier_image_sha256: verifier_image_sha256.into(),
            release,
        };
        profile.validate()?;
        Ok(profile)
    }

    fn validate(&self) -> Result<()> {
        require(
            self.schema == SCHEMA && self.recipe == RECIPE,
            "build_profile.recipe",
            "unsupported build recipe",
        )?;
        digest(
            &self.verifier_image_sha256,
            "build_profile.verifier_image_sha256",
        )
    }

    pub fn release(&self) -> &'static str {
        match self.release {
            LakeReader::V4331 => "leanprover/lean4:v4.33.1",
            LakeReader::V4360 => "leanprover/lean4:v4.36.0",
        }
    }
    pub fn override_version(&self) -> LakeOverrideVersion {
        match self.release {
            LakeReader::V4331 => LakeOverrideVersion::V1_2,
            LakeReader::V4360 => LakeOverrideVersion::V1_3,
        }
    }
    pub fn verifier_image_sha256(&self) -> &str {
        &self.verifier_image_sha256
    }
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        canonical_bytes(self, MAX_BYTES)
    }
    pub fn from_canonical(bytes: &[u8]) -> Result<Self> {
        decode_canonical(bytes, MAX_BYTES, Self::canonical_bytes)
    }
    pub fn digest(&self) -> Result<String> {
        Ok(crate::sha256_hex(&self.canonical_bytes()?))
    }
}
