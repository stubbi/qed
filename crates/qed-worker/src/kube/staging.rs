//! Where archives and plans wait between the worker and a `collect` Job: the artifacts bucket under
//! `tmp/runs/`, which expires on its own after seven days (stubbi/cloud's bucket lifecycle). The
//! worker reads and writes with its own key; a Job gets pre-signed URLs, each for one object and
//! one method, valid for minutes.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use object_store::path::Path as Key;
use object_store::signer::{Method, Signer};
use object_store::{ObjectStore, ObjectStoreExt as _, WriteMultipart};
use tokio::io::AsyncWriteExt;

pub const PREFIX: &str = "tmp/runs";

#[async_trait]
pub trait Staging: Send + Sync {
    async fn put_file(&self, key: &str, file: &Path) -> anyhow::Result<()>;
    async fn put_bytes(&self, key: &str, bytes: Vec<u8>) -> anyhow::Result<()>;
    /// The object at `key` written to `to`; at most `max` bytes.
    async fn get_to_file(&self, key: &str, to: &Path, max: u64) -> anyhow::Result<u64>;
    async fn get_bytes(&self, key: &str, max: u64) -> anyhow::Result<Vec<u8>>;
    /// A pre-signed URL for `method` on `key`, valid for `ttl`.
    async fn url(&self, method: Method, key: &str, ttl: Duration) -> anyhow::Result<String>;
    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()>;
}

pub struct S3Staging {
    store: Arc<object_store::aws::AmazonS3>,
}

impl S3Staging {
    /// The artifacts bucket, as `QED_ARTIFACTS_*` names it; credentials from `AWS_ACCESS_KEY_ID`
    /// and `AWS_SECRET_ACCESS_KEY`.
    pub fn new(bucket: &str, region: &str, endpoint: Option<&str>) -> anyhow::Result<S3Staging> {
        let mut b = object_store::aws::AmazonS3Builder::from_env()
            .with_bucket_name(bucket)
            .with_region(region);
        if let Some(e) = endpoint {
            b = b.with_endpoint(e).with_virtual_hosted_style_request(false);
        }
        Ok(S3Staging {
            store: Arc::new(b.build()?),
        })
    }
}

fn key(k: &str) -> Key {
    Key::from(format!("{PREFIX}/{k}"))
}

#[async_trait]
impl Staging for S3Staging {
    async fn put_file(&self, k: &str, file: &Path) -> anyhow::Result<()> {
        let upload = self.store.put_multipart(&key(k)).await?;
        let mut w = WriteMultipart::new_with_chunk_size(upload, 16 << 20);
        let mut f = tokio::fs::File::open(file).await?;
        let mut buf = vec![0u8; 8 << 20];
        loop {
            let n = tokio::io::AsyncReadExt::read(&mut f, &mut buf).await?;
            if n == 0 {
                break;
            }
            w.wait_for_capacity(4).await?;
            w.write(&buf[..n]);
        }
        w.finish().await?;
        Ok(())
    }

    async fn put_bytes(&self, k: &str, bytes: Vec<u8>) -> anyhow::Result<()> {
        self.store.put(&key(k), bytes.into()).await?;
        Ok(())
    }

    async fn get_to_file(&self, k: &str, to: &Path, max: u64) -> anyhow::Result<u64> {
        let r = self.store.get(&key(k)).await?;
        anyhow::ensure!(
            r.meta.size <= max,
            "{k} is {} bytes, over {max}",
            r.meta.size
        );
        let mut stream = r.into_stream();
        let mut f = tokio::fs::File::create(to).await?;
        let mut n = 0u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk?;
            n += chunk.len() as u64;
            anyhow::ensure!(n <= max, "{k} is over {max} bytes");
            f.write_all(&chunk).await?;
        }
        f.flush().await?;
        Ok(n)
    }

    async fn get_bytes(&self, k: &str, max: u64) -> anyhow::Result<Vec<u8>> {
        let r = self.store.get(&key(k)).await?;
        anyhow::ensure!(
            r.meta.size <= max,
            "{k} is {} bytes, over {max}",
            r.meta.size
        );
        Ok(r.bytes().await?.to_vec())
    }

    async fn url(&self, method: Method, k: &str, ttl: Duration) -> anyhow::Result<String> {
        Ok(self
            .store
            .signed_url(method, &key(k), ttl)
            .await?
            .to_string())
    }

    async fn delete_prefix(&self, prefix: &str) -> anyhow::Result<()> {
        let p = key(prefix);
        let listed = self
            .store
            .list(Some(&p))
            .map(|m| m.map(|m| m.location))
            .boxed();
        let mut deleted = self.store.delete_stream(listed);
        while let Some(r) = deleted.next().await {
            r?;
        }
        Ok(())
    }
}
