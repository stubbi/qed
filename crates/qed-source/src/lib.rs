//! Portable source for an immutable QED revision.

pub mod check;
pub mod verification;

use std::io::Read;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::Url;

pub const SOURCE_FILE: &str = "Proof.lean";
pub const MAX_SOURCE_BYTES: usize = 256 * 1024;
// JSON can encode a byte from a text field with up to six bytes.
const MAX_REVISION_BYTES: usize = 6 * (MAX_SOURCE_BYTES + 4096);
const SCHEMA: &str = "qed.source/v1";

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Citation {
    pub url: String,
    pub locator: String,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[cfg_attr(feature = "schemars", schemars(rename = "NativeLeanSource"))]
struct Source {
    schema: String,
    toolchain: String,
    lean: String,
    citation: Option<Citation>,
}

/// A standalone Lean file and the inputs needed to identify and reproduce it.
/// The revision is the SHA-256 of the compact JSON encoding of `source`, with the
/// fields in schema order. It includes the exact source bytes and the citation.
#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(try_from = "RevisionInput")]
pub struct Revision {
    revision: String,
    source: Source,
}

#[cfg_attr(feature = "schemars", derive(schemars::JsonSchema))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevisionInput {
    revision: String,
    source: Source,
}

impl TryFrom<RevisionInput> for Revision {
    type Error = anyhow::Error;

    fn try_from(input: RevisionInput) -> Result<Self> {
        let revision = Self {
            revision: input.revision,
            source: input.source,
        };
        revision.source.validate()?;
        ensure!(
            revision.revision == revision.source.digest()?,
            "revision digest does not match its source"
        );
        Ok(revision)
    }
}

impl Revision {
    pub fn new(toolchain: String, lean: String, citation: Option<Citation>) -> Result<Self> {
        let source = Source {
            schema: SCHEMA.into(),
            toolchain,
            lean,
            citation,
        };
        source.validate()?;
        Ok(Self {
            revision: source.digest()?,
            source,
        })
    }

    pub fn read(input: impl Read) -> Result<Self> {
        let bytes = read_limited(input, MAX_REVISION_BYTES).context("read QED revision")?;
        serde_json::from_slice(&bytes).context("parse QED revision")
    }

    pub fn id(&self) -> &str {
        &self.revision
    }

    pub fn toolchain(&self) -> &str {
        &self.source.toolchain
    }

    pub fn lean(&self) -> &str {
        &self.source.lean
    }

    pub fn citation(&self) -> Option<&Citation> {
        self.source.citation.as_ref()
    }
}

impl Source {
    fn digest(&self) -> Result<String> {
        Ok(hex::encode(Sha256::digest(serde_json::to_vec(self)?)))
    }

    fn validate(&self) -> Result<()> {
        ensure!(self.schema == SCHEMA, "unsupported QED source schema");
        validate_toolchain(&self.toolchain)?;
        ensure!(
            !self.lean.trim().is_empty() && self.lean.len() <= MAX_SOURCE_BYTES,
            "Lean source must contain text and fit within {MAX_SOURCE_BYTES} bytes"
        );
        if let Some(citation) = &self.citation {
            ensure!(
                citation.url.len() <= 2048
                    && citation.locator.len() <= 512
                    && !citation.locator.trim().is_empty()
                    && !citation.locator.chars().any(char::is_control),
                "give an artifact URL and a result locator of at most 512 bytes"
            );
            https_url(&citation.url).context("citation URL")?;
        }
        Ok(())
    }
}

pub fn validate_toolchain(toolchain: &str) -> Result<()> {
    let valid = toolchain
        .strip_prefix("leanprover/lean4:v")
        .is_some_and(|version| {
            let (version, rc) = version
                .split_once("-rc")
                .map_or((version, None), |(v, rc)| (v, Some(rc)));
            let decimal = |part: &str| {
                !part.is_empty()
                    && part.len() <= 10
                    && part.bytes().all(|digit| digit.is_ascii_digit())
                    && (part.len() == 1 || !part.starts_with('0'))
            };
            version.split('.').count() == 3
                && version.split('.').all(decimal)
                && rc.is_none_or(|rc| decimal(rc) && rc != "0")
        });
    ensure!(valid, "pin a Lean release such as leanprover/lean4:v4.36.0");
    Ok(())
}

pub fn https_url(input: &str) -> Result<Url> {
    ensure!(
        input.starts_with("https://")
            && !input.chars().any(|c| c.is_whitespace() || c.is_control()),
        "use a complete HTTPS URL"
    );
    let url = Url::parse(input)?;
    ensure!(
        url.has_host() && url.username().is_empty() && url.password().is_none(),
        "use an HTTPS URL without credentials"
    );
    Ok(url)
}

pub fn read_limited(input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "input exceeds {limit} bytes");
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_binds_source_toolchain_and_citation() -> Result<()> {
        let source = "theorem exampleProof : True := by trivial\n";
        let toolchain = "leanprover/lean4:v4.36.0";
        let make = |toolchain: &str, lean: &str, citation| {
            Revision::new(toolchain.into(), lean.into(), citation)
        };
        let revision = make(toolchain, source, None)?;
        assert_eq!(revision, Revision::read(&*serde_json::to_vec(&revision)?)?);
        assert_ne!(revision.id(), make(toolchain, source.trim(), None)?.id());
        assert_ne!(
            revision.id(),
            make("leanprover/lean4:v4.36.0-rc1", source, None)?.id()
        );
        assert_ne!(
            revision.id(),
            make(
                toolchain,
                source,
                Some(Citation {
                    url: "https://arxiv.org/abs/1234.56789v2".into(),
                    locator: "Lemma 2".into(),
                })
            )?
            .id()
        );
        let mut forged = serde_json::to_value(&revision)?;
        forged["source"]["lean"] = "theorem different : True := by trivial".into();
        assert!(Revision::read(&*serde_json::to_vec(&forged)?).is_err());
        Ok(())
    }

    #[test]
    fn rejects_unpinned_toolchains_and_oversize_input() {
        for wrong in [
            "stable",
            "leanprover/lean4:v4",
            "leanprover/lean4:v4.36.0\n",
            "leanprover/lean4:v4.36.0-rc0",
        ] {
            assert!(validate_toolchain(wrong).is_err(), "{wrong:?}");
        }
        assert!(read_limited(&b"abc"[..], 2).is_err());
        assert!(https_url("https://user@example.org/paper").is_err());
    }
}
