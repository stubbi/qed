//! Wire encodings of the unchanged transfer archive.
//!
//! The archive digest always names the uncompressed bytes. The optional wire digest names
//! exactly one gzip member. Both are checked before handing the archive to the existing reader.

use std::io::{BufRead, BufReader, Read, Seek, Write};

use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    #[default]
    Raw,
    Gzip1,
}

impl Codec {
    pub fn is_raw(&self) -> bool {
        *self == Self::Raw
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digest {
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArchiveDigest {
    pub raw: Digest,
    pub wire: Option<Digest>,
}

impl ArchiveDigest {
    /// Old raw envelopes have no separate wire digest. A mismatched envelope is refused.
    /// The same cap applies to both representations.
    pub fn wire_digest(&self, codec: Codec, max: u64) -> anyhow::Result<&Digest> {
        let wire = match (codec, &self.wire) {
            (Codec::Raw, None) => &self.raw,
            (Codec::Gzip1, Some(wire)) => wire,
            _ => anyhow::bail!("the archive codec and wire digest disagree"),
        };
        anyhow::ensure!(
            self.raw.size <= max && wire.size <= max,
            "the archive exceeds its packed byte limit"
        );
        Ok(wire)
    }
}

/// Count and hash every byte while keeping a finite limit and using the writer's own buffers.
struct Measured<W> {
    inner: W,
    hash: Sha256,
    size: u64,
    max: u64,
}

impl<W: Write> Measured<W> {
    fn new(inner: W, max: u64) -> Self {
        Self {
            inner,
            hash: Sha256::new(),
            size: 0,
            max,
        }
    }

    fn finish(mut self) -> std::io::Result<(W, Digest)> {
        self.flush()?;
        Ok((
            self.inner,
            Digest {
                size: self.size,
                sha256: hex::encode(self.hash.finalize()),
            },
        ))
    }
}

impl<W: Write> Write for Measured<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.len() as u64 > self.max - self.size {
            return Err(std::io::Error::other(
                "the archive exceeds its packed byte limit",
            ));
        }
        let n = self.inner.write(buf)?;
        self.hash.update(&buf[..n]);
        self.size += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Pack directly to one scratch file. The gzip stream is split into transport chunks later,
/// without first making a second, uncompressed scratch archive.
pub fn pack(
    out: impl Write,
    codec: Codec,
    max_raw: u64,
    max_wire: u64,
    archive: impl FnOnce(&mut dyn Write) -> anyhow::Result<()>,
) -> anyhow::Result<ArchiveDigest> {
    match codec {
        Codec::Raw => {
            let mut writer = Measured::new(out, max_raw.min(max_wire));
            archive(&mut writer)?;
            let (_, raw) = writer.finish()?;
            Ok(ArchiveDigest { raw, wire: None })
        }
        Codec::Gzip1 => {
            let encoder = GzEncoder::new(Measured::new(out, max_wire), Compression::fast());
            let mut writer = Measured::new(encoder, max_raw);
            archive(&mut writer)?;
            let (encoder, raw) = writer.finish()?;
            let (_, wire) = encoder.finish()?.finish()?;
            Ok(ArchiveDigest {
                raw,
                wire: Some(wire),
            })
        }
    }
}

/// Verify the exact wire length and hash, then for gzip verify the complete decoded stream before
/// making changes to the destination. Rewind the trusted scratch file and decode into the archive
/// parser on a second pass so that no second large scratch file is needed.
pub fn verified<'a>(
    file: &'a mut std::fs::File,
    codec: Codec,
    digest: &ArchiveDigest,
    max: u64,
) -> anyhow::Result<Box<dyn BufRead + Send + 'a>> {
    let wire = digest.wire_digest(codec, max)?;
    file.rewind()?;
    anyhow::ensure!(
        file.metadata()?.len() == wire.size,
        "the archive is not the named length"
    );
    let mut hash = Sha256::new();
    std::io::copy(&mut file.take(wire.size), &mut hash)?;
    anyhow::ensure!(
        hex::encode(hash.finalize()) == wire.sha256,
        "the archive is not the named SHA-256"
    );
    file.rewind()?;
    if codec == Codec::Raw {
        return Ok(Box::new(BufReader::new(file)));
    }

    // Only accept the fixed header our writer emits: no variable-length optional header fields.
    let mut header = [0; 10];
    file.read_exact(&mut header)?;
    anyhow::ensure!(
        header[..4] == [0x1f, 0x8b, 8, 0],
        "the archive's gzip header is not supported"
    );
    file.rewind()?;
    {
        let mut decoder = GzDecoder::new(BufReader::new(&mut *file));
        let mut hash = Sha256::new();
        // Read at most one byte past the claimed raw length, including the end of the member
        // and its checksum if it has exactly the promised length.
        let n = std::io::copy(
            &mut decoder.by_ref().take(digest.raw.size.saturating_add(1)),
            &mut hash,
        )?;
        anyhow::ensure!(
            n == digest.raw.size && hex::encode(hash.finalize()) == digest.raw.sha256,
            "the decoded archive is not the named length and SHA-256"
        );
        anyhow::ensure!(
            decoder.get_mut().fill_buf()?.is_empty(),
            "there are bytes after the gzip member"
        );
    }
    file.rewind()?;
    Ok(Box::new(BufReader::new(GzDecoder::new(BufReader::new(
        file,
    )))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(codec: Codec, data: &[u8]) -> (std::fs::File, ArchiveDigest) {
        let mut file = tempfile::tempfile().unwrap();
        let digest = pack(&mut file, codec, 1 << 20, 1 << 20, |w| {
            w.write_all(data)?;
            Ok(())
        })
        .unwrap();
        (file, digest)
    }

    #[test]
    fn raw_is_the_exact_original_byte_stream() {
        let data = b"some archive bytes";
        let (mut file, digest) = packed(Codec::Raw, data);
        assert_eq!(digest.raw.size, data.len() as u64);
        assert_eq!(digest.raw.sha256, hex::encode(Sha256::digest(data)));
        assert!(digest.wire.is_none());
        let mut reader = verified(&mut file, Codec::Raw, &digest, 1 << 20).unwrap();
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert_eq!(got, data);
    }

    #[test]
    fn gzip_preserves_raw_bytes_and_digest() {
        let data = b"some repetitive proof export\n".repeat(1000);
        let (mut file, digest) = packed(Codec::Gzip1, &data);
        let (mut raw, raw_digest) = packed(Codec::Raw, &data);
        assert_eq!(digest.raw, raw_digest.raw);
        assert!(digest.wire.as_ref().unwrap().size < digest.raw.size);
        let mut reader = verified(&mut file, Codec::Gzip1, &digest, 1 << 20).unwrap();
        let mut expected = Vec::new();
        verified(&mut raw, Codec::Raw, &raw_digest, 1 << 20)
            .unwrap()
            .read_to_end(&mut expected)
            .unwrap();
        let mut got = Vec::new();
        reader.read_to_end(&mut got).unwrap();
        assert_eq!(got, expected);
    }

    #[test]
    fn both_size_bounds_are_enforced() {
        let data = b"ordinary archive bytes".repeat(1000);
        for (raw, wire) in [(10, 1 << 20), (1 << 20, 10)] {
            assert!(
                pack(Vec::new(), Codec::Gzip1, raw, wire, |w| {
                    w.write_all(&data)?;
                    Ok(())
                })
                .is_err()
            );
        }
        let (mut f, digest) = packed(Codec::Gzip1, &data);
        assert!(verified(&mut f, Codec::Gzip1, &digest, digest.raw.size - 1).is_err());
    }

    #[test]
    fn one_archive_uses_one_gzip_member() {
        let data = b"ordinary proof export";
        let (mut f, mut digest) = packed(Codec::Gzip1, data);
        // Two individually valid archives concatenated are not this codec's wire format.
        let (mut second, _) = packed(Codec::Gzip1, data);
        second.rewind().unwrap();
        std::io::copy(&mut second, &mut f).unwrap();
        f.rewind().unwrap();
        let mut hash = Sha256::new();
        let size = std::io::copy(&mut f, &mut hash).unwrap();
        digest.wire = Some(Digest {
            size,
            sha256: hex::encode(hash.finalize()),
        });
        assert!(verified(&mut f, Codec::Gzip1, &digest, 1 << 20).is_err());
    }

    #[test]
    fn exact_raw_and_wire_identity_is_checked() {
        let data = b"ordinary proof bytes".repeat(1000);
        let (mut f, digest) = packed(Codec::Gzip1, &data);
        for bad in [
            ArchiveDigest {
                raw: Digest {
                    size: digest.raw.size - 1,
                    ..digest.raw.clone()
                },
                ..digest.clone()
            },
            ArchiveDigest {
                raw: Digest {
                    sha256: "0".repeat(64),
                    ..digest.raw.clone()
                },
                ..digest.clone()
            },
            ArchiveDigest {
                wire: Some(Digest {
                    size: digest.wire.as_ref().unwrap().size + 1,
                    ..digest.wire.clone().unwrap()
                }),
                ..digest.clone()
            },
            ArchiveDigest {
                wire: Some(Digest {
                    sha256: "0".repeat(64),
                    ..digest.wire.clone().unwrap()
                }),
                ..digest.clone()
            },
        ] {
            assert!(verified(&mut f, Codec::Gzip1, &bad, 1 << 20).is_err());
        }
        assert!(verified(&mut f, Codec::Raw, &digest, 1 << 20).is_err());
        assert!(
            verified(
                &mut f,
                Codec::Gzip1,
                &ArchiveDigest {
                    wire: None,
                    ..digest
                },
                1 << 20
            )
            .is_err()
        );
    }
}
