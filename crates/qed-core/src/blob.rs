//! Content-addressed storage for step logs and export files.
//!
//! Every object is stored under `sha256/<first two hex>/<hex>` of its own bytes, so an address
//! says what the object is and a reader checks what it fetched. The local filesystem backs
//! development and tests; an S3-compatible bucket (Hetzner object storage, MinIO) backs
//! production.

use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use futures::{Stream, StreamExt};
use sha2::{Digest, Sha256};

use crate::run::LogRef;

pub fn key_for(sha256: &str) -> String {
    format!("sha256/{}/{}", &sha256[..2], sha256)
}

/// An object's bytes as they arrive, a chunk at a time.
pub type BlobStream = Pin<Box<dyn Stream<Item = anyhow::Result<Vec<u8>>> + Send>>;

/// The most bytes one chunk of a [`BlobStream`] holds.
const CHUNK: usize = 256 << 10;

#[async_trait]
pub trait BlobStore: Send + Sync {
    /// Store `bytes` and return their SHA-256. Storing the same bytes twice is a no-op.
    async fn put(&self, bytes: Vec<u8>) -> anyhow::Result<String>;
    /// The bytes stored under `sha256`, checked against it.
    async fn get(&self, sha256: &str) -> anyhow::Result<Vec<u8>>;
    async fn exists(&self, sha256: &str) -> anyhow::Result<bool>;
    /// The bytes stored under `sha256` as a stream, so that a reader never holds the object whole.
    /// Nothing is checked: wrap it in [`checked`]. The default reads the object whole.
    async fn stream(&self, sha256: &str) -> anyhow::Result<BlobStream> {
        let bytes = self.get(sha256).await?;
        Ok(Box::pin(futures::stream::once(async move { Ok(bytes) })))
    }
    /// The bytes `from..to` of the object `sha256`, as a stream; `to` past the end stops at the
    /// end. Nothing is checked, and a part cannot be checked against the object's SHA-256: its
    /// reader checks the whole. The default reads the object whole.
    async fn stream_range(&self, sha256: &str, from: u64, to: u64) -> anyhow::Result<BlobStream> {
        let bytes = self.get(sha256).await?;
        let len = bytes.len() as u64;
        let part = bytes[from.min(len) as usize..to.clamp(from.min(len), len) as usize].to_vec();
        Ok(Box::pin(futures::stream::once(async move { Ok(part) })))
    }
    /// Store a file from disk without reading it into memory at once.
    async fn put_file(&self, path: &Path) -> anyhow::Result<String> {
        let bytes = tokio::fs::read(path).await?;
        self.put(bytes).await
    }
    /// Store `bytes` whether or not the store holds them already, and return their SHA-256. A
    /// caller that answers someone else's upload uses it: [`BlobStore::put`] skips the write for
    /// bytes already stored, so how long it took would tell the sender whether anyone stored
    /// them. The same bytes again change nothing. The default is [`BlobStore::put`].
    async fn put_always(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        self.put(bytes).await
    }
    /// [`BlobStore::put_always`] of a file from disk.
    async fn put_file_always(&self, path: &Path) -> anyhow::Result<String> {
        let bytes = tokio::fs::read(path).await?;
        self.put_always(bytes).await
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
        if tokio::fs::try_exists(&self.path(&sha)).await? {
            return Ok(sha);
        }
        self.put_always(bytes).await
    }

    async fn put_always(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        let sha = hex::encode(Sha256::digest(&bytes));
        let path = self.path(&sha);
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

    async fn stream(&self, sha256: &str) -> anyhow::Result<BlobStream> {
        self.stream_range(sha256, 0, u64::MAX).await
    }

    async fn stream_range(&self, sha256: &str, from: u64, to: u64) -> anyhow::Result<BlobStream> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        check_hex(sha256)?;
        let mut file = tokio::fs::File::open(self.path(sha256)).await?;
        file.seek(std::io::SeekFrom::Start(from)).await?;
        let left = to.saturating_sub(from);
        Ok(Box::pin(futures::stream::unfold(
            Some((file, left)),
            |state| async move {
                let (mut file, left) = state?;
                let mut buf = vec![0u8; left.min(CHUNK as u64) as usize];
                match file.read(&mut buf).await {
                    Ok(0) => None,
                    Ok(n) => {
                        buf.truncate(n);
                        Some((Ok(buf), Some((file, left - n as u64))))
                    }
                    Err(e) => Some((Err(e.into()), None)),
                }
            },
        )))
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

    #[cfg(test)]
    fn on(store: Arc<dyn object_store::ObjectStore>, prefix: &str) -> S3BlobStore {
        S3BlobStore {
            store,
            prefix: prefix.into(),
        }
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

    async fn put_always(&self, bytes: Vec<u8>) -> anyhow::Result<String> {
        let sha = hex::encode(Sha256::digest(&bytes));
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

    async fn stream(&self, sha256: &str) -> anyhow::Result<BlobStream> {
        self.stream_range(sha256, 0, u64::MAX).await
    }

    /// One ranged read of at most [`CHUNK`] bytes per chunk, made only when the reader asks for
    /// the chunk. A slow reader holds no request open, so the store's request timeout never
    /// depends on how fast the reader reads.
    async fn stream_range(&self, sha256: &str, from: u64, to: u64) -> anyhow::Result<BlobStream> {
        check_hex(sha256)?;
        let path = self.path(sha256);
        let size = self.store.head(&path).await?.size.min(to);
        let store = self.store.clone();
        Ok(Box::pin(futures::stream::unfold(from, move |at| {
            let store = store.clone();
            let path = path.clone();
            async move {
                if at >= size {
                    return None;
                }
                let end = (at + CHUNK as u64).min(size);
                match store.get_range(&path, at..end).await {
                    Ok(b) => Some((Ok(b.to_vec()), end)),
                    // Ends the stream: the reader sees the error once.
                    Err(e) => Some((Err(e.into()), size)),
                }
            }
        })))
    }
}

/// The error [`checked`] ends a stream with when its bytes are not the object it names, as
/// opposed to a store that could not be read.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct WrongBytes(String);

/// `inner`, checked as it passes: it must hold exactly `bytes` bytes that hash to `sha256`. One
/// chunk is held back until the next arrives, and the last one until the whole has been checked,
/// so a reader of a wrong object gets an error in place of its last chunk, never the whole of it.
pub fn checked(inner: BlobStream, sha256: String, bytes: u64) -> BlobStream {
    struct State {
        inner: BlobStream,
        hasher: Sha256,
        held: Option<Vec<u8>>,
        total: u64,
        sha256: String,
        bytes: u64,
        done: bool,
    }
    let state = State {
        inner,
        hasher: Sha256::new(),
        held: None,
        total: 0,
        sha256,
        bytes,
        done: false,
    };
    Box::pin(futures::stream::unfold(state, |mut st| async move {
        if st.done {
            return None;
        }
        loop {
            match st.inner.next().await {
                Some(Ok(chunk)) => {
                    st.total += chunk.len() as u64;
                    if st.total > st.bytes {
                        st.done = true;
                        let e = WrongBytes(format!(
                            "object {} holds more than {} bytes",
                            st.sha256, st.bytes
                        ));
                        return Some((Err(e.into()), st));
                    }
                    st.hasher.update(&chunk);
                    if chunk.is_empty() {
                        continue;
                    }
                    if let Some(previous) = st.held.replace(chunk) {
                        return Some((Ok(previous), st));
                    }
                }
                Some(Err(e)) => {
                    st.done = true;
                    return Some((Err(e), st));
                }
                None => {
                    st.done = true;
                    let got = hex::encode(std::mem::take(&mut st.hasher).finalize());
                    if st.total != st.bytes || got != st.sha256 {
                        let e = WrongBytes(format!(
                            "object {} is {} bytes hashing to {got}, not the {} bytes recorded",
                            st.sha256, st.total, st.bytes
                        ));
                        return Some((Err(e.into()), st));
                    }
                    return st.held.take().map(|last| (Ok(last), st));
                }
            }
        }
    }))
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

    /// `put_always` writes even when the object is there, so its time tells nothing about what
    /// others stored: over a wrong object, `put` leaves it and `put_always` writes the bytes.
    #[tokio::test]
    async fn put_always_writes_whether_or_not_the_object_is_there() {
        let dir = tempfile::tempdir().unwrap();
        let local = LocalBlobStore::new(dir.path());
        let memory = Arc::new(object_store::memory::InMemory::new());
        let bucket = S3BlobStore::on(memory.clone(), "b");
        let sha = hex::encode(Sha256::digest(b"hello"));
        std::fs::create_dir_all(local.path(&sha).parent().unwrap()).unwrap();
        std::fs::write(local.path(&sha), b"jello").unwrap();
        memory
            .put(&bucket.path(&sha), b"jello".to_vec().into())
            .await
            .unwrap();
        let stores: [&dyn BlobStore; 2] = [&local, &bucket];
        for s in stores {
            assert_eq!(s.put(b"hello".to_vec()).await.unwrap(), sha);
            assert!(s.get(&sha).await.is_err(), "put skips bytes it holds");
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), b"hello").unwrap();
            assert_eq!(s.put_file_always(file.path()).await.unwrap(), sha);
            assert_eq!(s.get(&sha).await.unwrap(), b"hello");
            assert_eq!(s.put_always(b"hello".to_vec()).await.unwrap(), sha);
        }
    }

    async fn collect(s: BlobStream) -> (Vec<Vec<u8>>, Option<String>) {
        let mut chunks = Vec::new();
        let mut s = s;
        while let Some(c) = s.next().await {
            match c {
                Ok(c) => chunks.push(c),
                Err(e) => return (chunks, Some(e.to_string())),
            }
        }
        (chunks, None)
    }

    /// A local object streams in chunks of at most 256 KiB, and the check passes it whole.
    #[tokio::test]
    async fn a_local_object_streams_in_chunks_and_checks_out() {
        let dir = tempfile::tempdir().unwrap();
        let s = LocalBlobStore::new(dir.path());
        let bytes: Vec<u8> = (0..(CHUNK * 3 + 17)).map(|i| (i % 251) as u8).collect();
        let sha = s.put(bytes.clone()).await.unwrap();
        let (chunks, err) = collect(checked(
            s.stream(&sha).await.unwrap(),
            sha.clone(),
            bytes.len() as u64,
        ))
        .await;
        assert_eq!(err, None);
        assert_eq!(chunks.len(), 4);
        assert!(chunks.iter().all(|c| c.len() <= CHUNK));
        assert_eq!(chunks.concat(), bytes);
        assert!(s.stream(&"0".repeat(64)).await.is_err());
    }

    /// A range streams exactly its bytes, across chunk boundaries and up to the end, from a local
    /// object, a bucket object and the default of the trait.
    #[tokio::test]
    async fn a_range_streams_exactly_its_bytes() {
        struct Whole(Vec<u8>);
        #[async_trait]
        impl BlobStore for Whole {
            async fn put(&self, _: Vec<u8>) -> anyhow::Result<String> {
                anyhow::bail!("read only")
            }
            async fn get(&self, _: &str) -> anyhow::Result<Vec<u8>> {
                Ok(self.0.clone())
            }
            async fn exists(&self, _: &str) -> anyhow::Result<bool> {
                Ok(true)
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let bytes: Vec<u8> = (0..(CHUNK * 2 + 9)).map(|i| (i % 249) as u8).collect();
        let len = bytes.len() as u64;
        let local = LocalBlobStore::new(dir.path());
        let bucket = S3BlobStore::on(Arc::new(object_store::memory::InMemory::new()), "b");
        let sha = local.put(bytes.clone()).await.unwrap();
        bucket.put(bytes.clone()).await.unwrap();
        let whole = Whole(bytes.clone());
        // The default reads the object whole, so only the others stream in chunks.
        let stores: [(&dyn BlobStore, bool); 3] =
            [(&local, true), (&bucket, true), (&whole, false)];
        for (s, chunked) in stores {
            for (from, to) in [
                (0, 1),
                (CHUNK as u64 - 3, CHUNK as u64 + 4),
                (5, len),
                (len - 2, u64::MAX),
                (len, len + 10),
            ] {
                let (chunks, err) = collect(s.stream_range(&sha, from, to).await.unwrap()).await;
                assert_eq!(err, None);
                assert!(!chunked || chunks.iter().all(|c| c.len() <= CHUNK));
                let want = &bytes[from.min(len) as usize..to.min(len) as usize];
                assert_eq!(chunks.concat(), want, "bytes {from}..{to}");
            }
        }
    }

    /// An object in a bucket streams as ranged reads of at most 256 KiB, each made when the
    /// reader asks for its chunk.
    #[tokio::test]
    async fn a_bucket_object_streams_as_ranged_reads() {
        let s = S3BlobStore::on(Arc::new(object_store::memory::InMemory::new()), "blobs");
        let bytes: Vec<u8> = (0..(CHUNK * 2 + 5)).map(|i| (i % 253) as u8).collect();
        let sha = s.put(bytes.clone()).await.unwrap();
        let (chunks, err) = collect(checked(
            s.stream(&sha).await.unwrap(),
            sha.clone(),
            bytes.len() as u64,
        ))
        .await;
        assert_eq!(err, None);
        assert_eq!(
            chunks.iter().map(Vec::len).collect::<Vec<_>>(),
            [CHUNK, CHUNK, 5]
        );
        assert_eq!(chunks.concat(), bytes);
        assert!(s.stream(&"0".repeat(64)).await.is_err(), "a missing object");
    }

    /// Wrong bytes end in an error in place of the last chunk, so the whole is never passed on;
    /// so do more or fewer bytes than recorded.
    #[tokio::test]
    async fn a_wrong_object_never_passes_whole() {
        let chunks = |parts: &[&[u8]]| -> BlobStream {
            let v: Vec<anyhow::Result<Vec<u8>>> = parts.iter().map(|p| Ok(p.to_vec())).collect();
            Box::pin(futures::stream::iter(v))
        };
        let good = hex::encode(Sha256::digest(b"abcdef"));
        let (out, err) = collect(checked(chunks(&[b"abc", b"def"]), good.clone(), 6)).await;
        assert_eq!((out.concat(), err), (b"abcdef".to_vec(), None));
        for (parts, bytes) in [
            (&[&b"abc"[..], &b"dex"[..]][..], 6),
            (&[&b"abc"[..], &b"defg"[..]][..], 6),
            (&[&b"abc"[..], &b"de"[..]][..], 6),
            (&[&b"abcdef"[..]][..], 6),
        ] {
            let wrong = !(parts.concat() == b"abcdef");
            let (out, err) = collect(checked(chunks(parts), good.clone(), bytes)).await;
            if wrong {
                assert!(err.is_some(), "{parts:?}");
                assert!(out.concat().len() < parts.concat().len(), "{parts:?}");
            } else {
                assert_eq!(err, None);
            }
        }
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
