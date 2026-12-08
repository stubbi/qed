//! Internal comparator preparation shared by the worker and the pinned verifier.

use std::io::{Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Leave room in the comparator's existing 1 GiB scratch volume and memory limit.
pub const MAX_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub sha256: String,
    pub bytes: u64,
}

impl Identity {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            sha256: hex::encode(Sha256::digest(bytes)),
            bytes: bytes.len() as u64,
        }
    }
}

/// Read and check the same bytes that will be transformed. Never parse a different read.
pub fn derive(source: &Path, original: &Identity, from: &str, to: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        original.bytes <= MAX_BYTES,
        "original export exceeds derivation limit"
    );
    let mut file = crate::pipeline::open_export(source).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        file.metadata()?.len() == original.bytes,
        "original export size differs"
    );
    let mut bytes = vec![0; usize::try_from(original.bytes)?];
    file.read_exact(&mut bytes)?;
    let mut end = [0];
    anyhow::ensure!(
        file.read(&mut end)? == 0 && &Identity::of(&bytes) == original,
        "original export identity differs"
    );
    let text = String::from_utf8(bytes)?;
    crate::pipeline::rename_for_comparator_text(&text, from, to)
}

/// The worker computes the expected bytes without writing a duplicate into the run's paths.
/// An oversized input or result keeps the established staged path.
pub fn trial(
    source: &Path,
    original: &Identity,
    from: &str,
    to: &str,
) -> anyhow::Result<Option<Identity>> {
    if original.bytes > MAX_BYTES {
        return Ok(None);
    }
    let derived = derive(source, original, from, to)?;
    let expected = Identity::of(derived.as_bytes());
    Ok((expected.bytes <= MAX_BYTES).then_some(expected))
}

/// Derive into this Job's private scratch only after verifying both identities.
pub fn derive_file(
    source: &Path,
    original: &Identity,
    from: &str,
    to: &str,
    output: &Path,
    expected: &Identity,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        expected.bytes <= MAX_BYTES,
        "derived export exceeds derivation limit"
    );
    let derived = derive(source, original, from, to)?;
    anyhow::ensure!(
        &Identity::of(derived.as_bytes()) == expected,
        "derived export identity differs"
    );
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(output)?;
    file.write_all(derived.as_bytes())?;
    drop(file);
    anyhow::ensure!(
        std::fs::metadata(output)?.len() == expected.bytes
            && crate::pipeline::file_sha256(output)? == expected.sha256,
        "written export identity differs"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_over_the_trial_bound_keeps_the_staged_path() {
        let oversized = Identity {
            sha256: String::new(),
            bytes: MAX_BYTES + 1,
        };
        assert_eq!(
            trial(Path::new("not-read"), &oversized, "S", "T").unwrap(),
            None
        );
    }

    #[test]
    fn derivation_matches_the_existing_rename_and_executes_only_after_checking() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("solution.ndjson");
        std::fs::write(&source, b"{\"in\":1,\"str\":{\"pre\":0,\"str\":\"S\"}}\n{\"thm\":{\"name\":1,\"all\":[1],\"type\":1,\"value\":1}}\n").unwrap();
        let legacy = tmp.path().join("legacy.ndjson");
        crate::pipeline::rename_for_comparator(&source, &legacy, "S", "Topic.T").unwrap();
        let original = Identity::of(&std::fs::read(&source).unwrap());
        let derived = derive(&source, &original, "S", "Topic.T").unwrap();
        let expected = Identity::of(&std::fs::read(&legacy).unwrap());
        assert_eq!(Identity::of(derived.as_bytes()), expected);
        let output = tmp.path().join("new.ndjson");
        derive_file(&source, &original, "S", "Topic.T", &output, &expected).unwrap();
        assert_eq!(
            std::fs::read(&output).unwrap(),
            std::fs::read(&legacy).unwrap()
        );
        let other = Identity::of(b"different ordinary export");
        let unmade = tmp.path().join("unmade.ndjson");
        assert!(derive_file(&source, &other, "S", "Topic.T", &unmade, &expected).is_err());
        assert!(!unmade.exists());
        assert!(derive_file(&source, &original, "S", "Topic.T", &unmade, &other).is_err());
        assert!(!unmade.exists());
    }
}
