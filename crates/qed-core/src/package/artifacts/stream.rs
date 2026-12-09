//! Streaming verification retains only a hash state and the current bounded chunk.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use futures::{StreamExt, stream};
use sha2::{Digest, Sha256};

use super::{ArtifactDigest, ArtifactError, ArtifactResult, ArtifactStream};

pub(super) const MAX_CHUNK_BYTES: usize = 1 << 20;
const MAX_CHUNKS: u64 = 1 << 20;

struct Verification {
    expected: ArtifactDigest,
    hash: Sha256,
    bytes: u64,
    chunks: u64,
}

impl Verification {
    fn new(expected: ArtifactDigest) -> Self {
        Self {
            expected,
            hash: Sha256::new(),
            bytes: 0,
            chunks: 0,
        }
    }

    fn push(&mut self, chunk: &[u8]) -> ArtifactResult<()> {
        self.chunks += 1;
        if chunk.is_empty() || chunk.len() > MAX_CHUNK_BYTES || self.chunks > MAX_CHUNKS {
            return Err(ArtifactError::ChunkBounds);
        }
        self.bytes += chunk.len() as u64;
        if self.bytes > self.expected.bytes() {
            return Err(ArtifactError::LengthMismatch);
        }
        self.hash.update(chunk);
        Ok(())
    }

    fn finish(self) -> ArtifactResult<()> {
        if self.bytes != self.expected.bytes() {
            return Err(ArtifactError::LengthMismatch);
        }
        if hex::encode(self.hash.finalize()) != self.expected.sha256() {
            return Err(ArtifactError::DigestMismatch);
        }
        Ok(())
    }
}

pub(super) async fn verify(
    mut source: ArtifactStream,
    expected: &ArtifactDigest,
) -> ArtifactResult<()> {
    let mut verification = Verification::new(expected.clone());
    while let Some(chunk) = source.next().await {
        verification.push(&chunk?)?;
    }
    verification.finish()
}

/// Bounded complete read for small immutable artifacts before HTTP delivery or
/// canonical descriptor decoding. Never return a partial or unverified prefix.
pub(super) async fn collect_verified(
    mut source: ArtifactStream,
    expected: &ArtifactDigest,
    limit: u64,
) -> ArtifactResult<Vec<u8>> {
    if expected.bytes() > limit {
        return Err(ArtifactError::TransportLimit);
    }
    let mut out = Vec::with_capacity(expected.bytes() as usize);
    let mut verification = Verification::new(expected.clone());
    while let Some(chunk) = source.next().await {
        let chunk = chunk?;
        verification.push(&chunk)?;
        out.extend_from_slice(&chunk);
    }
    verification.finish()?;
    Ok(out)
}

struct Input {
    source: ArtifactStream,
    verification: Verification,
    complete: Arc<AtomicBool>,
}

/// Verify bytes while the trusted allocation adapter consumes them. The completion flag is set only
/// after the exact stream reaches EOF, and the independent exact read still has to succeed.
pub(super) fn checked_input(
    source: ArtifactStream,
    expected: &ArtifactDigest,
) -> (ArtifactStream, Arc<AtomicBool>) {
    let complete = Arc::new(AtomicBool::new(false));
    let state = Input {
        source,
        verification: Verification::new(expected.clone()),
        complete: complete.clone(),
    };
    let verified = stream::unfold(Some(state), |state| async {
        let mut state = state?;
        match state.source.next().await {
            Some(Ok(chunk)) => match state.verification.push(&chunk) {
                Ok(()) => Some((Ok(chunk), Some(state))),
                Err(error) => Some((Err(error), None)),
            },
            Some(Err(error)) => Some((Err(error), None)),
            None => match state.verification.finish() {
                Ok(()) => {
                    state.complete.store(true, Ordering::Release);
                    None
                }
                Err(error) => Some((Err(error), None)),
            },
        }
    });
    (Box::pin(verified), complete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn digest(bytes: &[u8]) -> ArtifactDigest {
        ArtifactDigest::new(crate::sha256_hex(bytes), bytes.len() as u64).unwrap()
    }

    fn input(chunks: Vec<Vec<u8>>) -> ArtifactStream {
        Box::pin(stream::iter(chunks.into_iter().map(Ok)))
    }

    #[tokio::test]
    async fn empty_artifact_is_valid_but_empty_chunk_is_not() {
        let expected = digest(b"");
        verify(input(vec![]), &expected).await.unwrap();
        let (mut checked, complete) = checked_input(input(vec![]), &expected);
        assert!(!complete.load(Ordering::Acquire));
        assert!(checked.next().await.is_none());
        assert!(complete.load(Ordering::Acquire));
        assert_eq!(
            verify(input(vec![vec![]]), &expected).await.unwrap_err(),
            ArtifactError::ChunkBounds
        );
        let (mut checked, complete) = checked_input(input(vec![vec![]]), &expected);
        assert_eq!(checked.next().await, Some(Err(ArtifactError::ChunkBounds)));
        assert!(checked.next().await.is_none());
        assert!(!complete.load(Ordering::Acquire));
    }

    #[tokio::test]
    async fn delivery_returns_only_complete_verified_bounded_bytes() {
        let expected = digest(b"abc");
        assert_eq!(
            collect_verified(input(vec![b"a".to_vec(), b"bc".to_vec()]), &expected, 3)
                .await
                .unwrap(),
            b"abc"
        );
        assert_eq!(
            collect_verified(input(vec![b"abc".to_vec()]), &expected, 2)
                .await
                .unwrap_err(),
            ArtifactError::TransportLimit
        );
        assert_eq!(
            collect_verified(input(vec![b"ab".to_vec()]), &expected, 3)
                .await
                .unwrap_err(),
            ArtifactError::LengthMismatch
        );
        assert_eq!(
            collect_verified(input(vec![b"xyz".to_vec()]), &expected, 3)
                .await
                .unwrap_err(),
            ArtifactError::DigestMismatch
        );
    }

    #[tokio::test]
    async fn both_stream_paths_reject_short_long_wrong_digest_and_oversized_chunks() {
        let expected = digest(b"abc");
        for (bytes, error) in [
            (b"ab".to_vec(), ArtifactError::LengthMismatch),
            (b"abcd".to_vec(), ArtifactError::LengthMismatch),
            (b"xyz".to_vec(), ArtifactError::DigestMismatch),
            (vec![0; MAX_CHUNK_BYTES + 1], ArtifactError::ChunkBounds),
        ] {
            assert_eq!(
                verify(input(vec![bytes.clone()]), &expected)
                    .await
                    .unwrap_err(),
                error
            );
            let (mut checked, complete) = checked_input(input(vec![bytes]), &expected);
            let mut failure = None;
            while let Some(chunk) = checked.next().await {
                if let Err(error) = chunk {
                    failure = Some(error);
                }
            }
            assert_eq!(failure, Some(error));
            assert!(!complete.load(Ordering::Acquire));
        }
    }

    #[tokio::test]
    async fn exact_bytes_are_incomplete_until_eof_and_stream_errors_never_complete() {
        let expected = digest(b"abc");
        let (mut checked, complete) =
            checked_input(input(vec![b"a".to_vec(), b"bc".to_vec()]), &expected);
        assert_eq!(checked.next().await, Some(Ok(b"a".to_vec())));
        assert_eq!(checked.next().await, Some(Ok(b"bc".to_vec())));
        assert!(!complete.load(Ordering::Acquire));
        assert!(checked.next().await.is_none());
        assert!(complete.load(Ordering::Acquire));

        let failed = || -> ArtifactStream {
            Box::pin(stream::iter([
                Ok(b"abc".to_vec()),
                Err(ArtifactError::StoreFailure),
            ]))
        };
        assert_eq!(
            verify(failed(), &expected).await.unwrap_err(),
            ArtifactError::StoreFailure
        );
        let (mut checked, complete) = checked_input(failed(), &expected);
        assert_eq!(checked.next().await, Some(Ok(b"abc".to_vec())));
        assert_eq!(checked.next().await, Some(Err(ArtifactError::StoreFailure)));
        assert!(checked.next().await.is_none());
        assert!(!complete.load(Ordering::Acquire));
    }

    #[test]
    fn a_bounded_artifact_cannot_consume_unbounded_chunks() {
        let mut verification =
            Verification::new(ArtifactDigest::new("a".repeat(64), MAX_CHUNKS + 1).unwrap());
        for _ in 0..MAX_CHUNKS {
            verification.push(b"a").unwrap();
        }
        assert_eq!(verification.push(b"a"), Err(ArtifactError::ChunkBounds));
    }
}
