//! Hosted benchmark adapter for the exact collector library. The measured run uses no network.
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use qed_verify::collect::{self, Http};

struct Files {
    read: PathBuf,
    write: PathBuf,
}

fn object(root: &Path, url: &str, prefix: &str) -> anyhow::Result<PathBuf> {
    let name = url
        .strip_prefix(prefix)
        .ok_or_else(|| anyhow::anyhow!("wrong mock object method"))?;
    anyhow::ensure!(
        !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
        "not a mock object name"
    );
    Ok(root.join(name))
}

#[async_trait]
impl Http for Files {
    async fn get(&self, url: &str, to: &mut std::fs::File, max: u64) -> anyhow::Result<u64> {
        let path = object(&self.read, url, "mock://GET/")?;
        let source = std::fs::File::open(path)?;
        anyhow::ensure!(source.metadata()?.len() <= max, "object exceeds plan bound");
        let n = std::io::copy(&mut source.take(max.saturating_add(1)), to)?;
        anyhow::ensure!(n <= max, "object exceeds plan bound");
        to.rewind()?;
        Ok(n)
    }

    async fn put(&self, url: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let path = object(&self.write, url, "mock://PUT/")?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        // ReqwestHttp clones the chunk before sending it. Model that one Vec allocation
        // while writing the mock object, not HTTP/TLS buffers or network timing.
        let request_body = body.clone();
        file.write_all(&request_body)?;
        std::hint::black_box(&body);
        Ok(())
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let [plan, sha, root, scratch, read, write] = args.as_slice() else {
        anyhow::bail!("expected plan URL, plan SHA-256, root, scratch, read and write directories");
    };
    let root = Path::new(root);
    let scratch = Path::new(scratch);
    std::fs::create_dir_all(root)?;
    std::fs::create_dir_all(write)?;
    let http = Files {
        read: read.into(),
        write: write.into(),
    };
    let done = collect::run(&http, plan, sha, root, scratch).await?;
    println!("{done}");
    Ok(())
}
