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

struct Input {
    source: ArtifactStream,
    verification: Verification,
    complete: Arc<AtomicBool>,
}

/// Verify bytes while the trusted staging adapter consumes them. The completion flag is set only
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
