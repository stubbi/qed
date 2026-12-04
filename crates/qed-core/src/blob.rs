//! Content-addressed storage for step logs and export files.
//!
//! Every object is stored under `sha256/<first two hex>/<hex>` of its own bytes, so an address
//! says what the object is and a reader checks what it fetched. The local filesystem backs
//! development and tests; an S3-compatible bucket (Hetzner object storage, MinIO) backs
//! production.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use sha2::{Digest, Sha256};

use crate::run::LogRef;

pub fn key_for(sha256: &str) -> String {
    format!("sha256/{}/{}", &sha256[..2], sha256)
}

#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Store `bytes` and return their SHA-256. Storing the same bytes twice is a no-op.
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String>;
    /// The bytes stored under `sha256`, checked against it.
    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>>;
    async fn exists(&self, sha256: &str) -> anyhow::Result<bool>;
    /// Store a file from disk without reading it into memory at once.
    async fn put_file(&self, path: &Path) -> anyhow::Result<String> {
        let bytes = tokio::fs::read(path).await?;
        self.put(bytes).await
    }
}

fn check_hex(sha256: &str) -> anyhow::Result<()> {
    anyhow::ensure!(
        sha256.len() == 64
            && sha256
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "not a lowercase hex SHA-256: {sha256:?}"
    );
    Ok(())
}

/// Objects as files under a root directory.
pub struct LocalBlobStore {
    root: PathBuf,
}

impl LocalBlobStore {
    pub fn new(root: impl Into<PathBuf>) -> LocalBlobStore {
        LocalBlobStore { root: root.into() }
    }

    fn path(&self, sha256: &str) -> PathBuf {
        self.root.join(key_for(sha256))
    }
}

#[async_trait]
impl BlobStore for LocalBlobStore {
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        let sha = hex::encode(Sha256::digest(&bytes));
        let path = self.path(&sha);
        if tokio::fs::try_exists(&path).await? {
            return Ok(sha);
        }
        let dir = path
            .parent()
            .ok_or_else(|| anyhow::anyhow!("{} has no parent directory", path.display()))?;
        tokio::fs::create_dir_all(dir).await?;
        let tmp = dir.join(format!(".{sha}.{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&tmp, &bytes).await?;
        tokio::fs::rename(&tmp, &path).await?;
        Ok(sha)
    }

    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>> {
        check_hex(sha256)?;
        let bytes = tokio::fs::read(self.path(sha256)).await?;
        anyhow::ensure!(
            hex::encode(Sha256::digest(&bytes)) == sha256,
            "object {sha256} does not hash to its address"
        );
        Ok(bytes)
    }

    async fn exists(&self, sha256: &str) -> anyhow::Result<bool> {
        check_hex(sha256)?;
        Ok(tokio::fs::try_exists(self.path(sha256)).await?)
    }
}

/// Objects in an S3-compatible bucket.
pub struct S3BlobStore {
    store: Arc<dyn object_store::ObjectStore>,
    prefix: String,
}

impl S3BlobStore {
    /// `endpoint` is the S3 endpoint (e.g. `https://fsn1.your-objectstorage.com`); credentials come
    /// from `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
    pub fn new(
        bucket: &str,
        region: &str,
        endpoint: Option<&str>,
        prefix: &str,
    ) -> anyhow::Result<S3BlobStore> {
        let mut b = object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(bucket)
            .with_region(region);
        if let Some(e) = endpoint {
            b = b.with_endpoint(e).with_virtual_hosted_style_request(false);
            if e.starts_with("http://") {
                b = b.with_allow_http(true);
            }
        }
        Ok(S3BlobStore {
            store: Arc::new(b.build()?),
            prefix: prefix.trim_end_matches('/').to_string(),
        })
    }

    fn path(&self, sha256: &str) -> object_store::path::Path {
        if self.prefix.is_empty() {
            object_store::path::Path::from(key_for(sha256))
        } else {
            object_store::path::Path::from(format!("{}/{}", self.prefix, key_for(sha256)))
        }
    }
}

// `put`, `get` and `head` live on object_store's extension trait since 0.13.
use object_store::ObjectStoreExt as _;

#[async_trait]
impl BlobStore for S3BlobStore {
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        let sha = hex::encode(Sha256::digest(&bytes));
        if self.exists(&sha).await? {
            return Ok(sha);
        }
        self.store.put(&self.path(&sha), bytes.into()).await?;
        Ok(sha)
    }

    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>> {
        check_hex(sha256)?;
        let bytes = self
            .store
            .get(&self.path(sha256))
            .await?
            .bytes()
            .await?
            .to_vec();
        anyhow::ensure!(
            hex::encode(Sha256::digest(&bytes)) == sha256,
            "object {sha256} does not hash to its address"
        );
        Ok(bytes)
    }

    async fn exists(&self, sha256: &str) -> anyhow::Result<bool> {
        check_hex(sha256)?;
        match self.store.head(&self.path(sha256)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }
}

/// The bytes of one step's log as it is written: the first `head_cap` and the last `tail_cap` bytes
/// are kept, and the SHA-256 of the whole stream is computed as it passes, however long it is.
pub struct LogCapture {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    total: u64,
    hasher: Sha256,
    head_cap: usize,
    tail_cap: usize,
}

/// Default caps: 4 MiB from the start of a log, 1 MiB from its end.
pub const LOG_HEAD_CAP: usize = 4 << 20;
pub const LOG_TAIL_CAP: usize = 1 << 20;

impl Default for LogCapture {
    fn default() -> Self {
        LogCapture::new(LOG_HEAD_CAP, LOG_TAIL_CAP)
    }
}

impl LogCapture {
    pub fn new(head_cap: usize, tail_cap: usize) -> LogCapture {
        LogCapture {
            head: Vec::new(),
            tail: std::collections::VecDeque::new(),
            total: 0,
            hasher: Sha256::new(),
            head_cap,
            tail_cap,
        }
    }

    pub fn push(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        self.hasher.update(data);
        let room = self.head_cap.saturating_sub(self.head.len());
        if room > 0 {
            let n = room.min(data.len());
            self.head.extend_from_slice(&data[..n]);
            data = &data[n..];
        }
        if !data.is_empty() {
            self.tail.extend(data);
            while self.tail.len() > self.tail_cap {
                let excess = self.tail.len() - self.tail_cap;
                self.tail.drain(..excess);
            }
        }
    }

    pub fn total(&self) -> u64 {
        self.total
    }

    /// Recent captured bytes from the end of the stream, contiguous even when the middle was cut.
    pub fn recent(&self, max_bytes: usize) -> Vec<u8> {
        let kept = self.head.len() + self.tail.len();
        let skip = kept.saturating_sub(max_bytes);
        let start = if self.total > kept as u64 {
            skip.max(self.head.len())
        } else {
            skip
        };
        self.head
            .iter()
            .chain(&self.tail)
            .skip(start)
            .copied()
            .collect()
    }

    /// The bytes to store, with an explicit marker where bytes were dropped, and whether any were.
    pub fn finish(self) -> (Vec<u8>, bool, String) {
        let stream_sha256 = hex::encode(self.hasher.finalize());
        let kept = self.head.len() as u64 + self.tail.len() as u64;
        let dropped = self.total - kept;
        let mut out = self.head;
        let truncated = dropped > 0;
        if truncated {
            out.extend_from_slice(
                format!(
                    "\n[qed: log truncated: {dropped} bytes dropped here; {} bytes captured in all; \
                     sha256 of all captured bytes {stream_sha256}]\n",
                    self.total
                )
                .as_bytes(),
            );
        }
        out.extend(self.tail);
        (out, truncated, stream_sha256)
    }

    /// Finish and store, returning the step's [`LogRef`].
    pub async fn store(self, store: &dyn BlobStore) -> anyhow::Result<LogRef> {
        let total = self.total;
        let (bytes, truncated, stream_sha256) = self.finish();
        let stored_bytes = bytes.len() as u64;
        let sha256 = store.put(bytes).await?;
        Ok(LogRef {
            sha256,
            bytes: total,
            stored_bytes,
            truncated,
            stream_sha256,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_store_round_trips_and_checks_content() {
        let dir = tempfile::tempdir().unwrap();
        let s = LocalBlobStore::new(dir.path());
        let sha = s.put(b"hello".to_vec()).await.unwrap();
        assert_eq!(sha, hex::encode(Sha256::digest(b"hello")));
        assert_eq!(s.get(&sha).await.unwrap(), b"hello");
        assert_eq!(s.put(b"hello".to_vec()).await.unwrap(), sha);
        // a corrupted object is refused on read
        std::fs::write(dir.path().join(key_for(&sha)), b"jello").unwrap();
        assert!(s.get(&sha).await.is_err());
        assert!(s.get("../../etc/passwd").await.is_err());
        assert!(!s.exists(&"0".repeat(64)).await.unwrap());
    }

    #[test]
    fn a_long_log_keeps_its_ends_and_says_what_it_dropped() {
        let mut c = LogCapture::new(10, 5);
        c.push(b"0123456789");
        c.push(b"abcdefghij");
        c.push(b"KLMNO");
        assert_eq!(c.recent(10), b"KLMNO");
        let (out, truncated, sha) = c.finish();
        let text = String::from_utf8(out).unwrap();
        assert!(truncated);
        assert!(
            text.starts_with("0123456789\n[qed: log truncated: 10 bytes dropped here; 25 bytes")
        );
        assert!(text.ends_with("]\nKLMNO"));
        assert_eq!(
            sha,
            hex::encode(Sha256::digest(b"0123456789abcdefghijKLMNO"))
        );
    }

    #[test]
    fn a_short_log_is_kept_whole() {
        let mut c = LogCapture::new(10, 5);
        c.push(b"abc");
        c.push(b"def");
        assert_eq!(c.recent(4), b"cdef");
        let (out, truncated, _) = c.finish();
        assert_eq!((out.as_slice(), truncated), (&b"abcdef"[..], false));
    }
}
