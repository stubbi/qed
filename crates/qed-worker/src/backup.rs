//! Export a private artifact manifest from a read-only snapshot.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, ensure};
use qed_core::db::backup;
use qed_core::{log, rekor};
use uuid::Uuid;

#[derive(clap::Args)]
pub(crate) struct Options {
    #[arg(long)]
    snapshot_id: Uuid,
    #[arg(long)]
    expected_seq: u64,
    #[arg(long)]
    expected_head: String,
    /// A file containing the base64 QED Ed25519 public key, obtained independently.
    #[arg(long)]
    public_key_file: PathBuf,
    /// The new private file that receives the manifest.
    #[arg(long)]
    out: PathBuf,
    #[arg(long, default_value_t = 1_000_000)]
    max_objects: usize,
}

#[derive(serde::Serialize)]
struct Snapshot {
    schema: &'static str,
    snapshot_id: Uuid,
    log_seq: u64,
    log_head: String,
    objects: BTreeSet<String>,
}

pub(crate) async fn write_manifest(options: &Options) -> anyhow::Result<()> {
    ensure!(
        options.expected_seq > 0 && backup::is_digest(&options.expected_head),
        "a positive expected sequence and lowercase log head digest are required"
    );
    ensure!(options.max_objects > 0, "max-objects must be positive");
    let database_url =
        std::env::var("QED_BACKUP_DATABASE_URL").context("QED_BACKUP_DATABASE_URL is required")?;
    let public_key = log::parse_public_key(&std::fs::read_to_string(&options.public_key_file)?)?;
    let pool = qed_core::db::connect(&database_url, 1, 60_000).await?;
    let mut tx = pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *tx)
        .await?;
    let (head, anchor) = backup::checkpoint(&mut tx, options.expected_seq).await?;
    ensure!(
        head.head == options.expected_head && log::verify_head(&public_key, &head),
        "the signed head does not match the expected digest and public key"
    );
    ensure!(
        anchor.url == rekor::PUBLIC_GOOD
            && anchor.integrated_time > 0
            && backup::is_digest(&anchor.log_id),
        "the stored checkpoint is not from public Rekor"
    );
    rekor::check_head_entry(&public_key, &head, &anchor)?;
    let public = fetch_public_anchor(&anchor.uuid).await?;
    ensure!(
        public.uuid == anchor.uuid
            && public.body == anchor.body
            && public.log_id == anchor.log_id
            && public.log_index == anchor.log_index
            && public.integrated_time == anchor.integrated_time,
        "public Rekor returned a different anchor from the snapshot"
    );
    rekor::check_head_entry(&public_key, &head, &public)?;
    let objects = backup::blob_hashes(&mut tx, &head, options.max_objects).await?;
    tx.commit().await?;

    let manifest = Snapshot {
        schema: "qed-artifact-required/v1",
        snapshot_id: options.snapshot_id,
        log_seq: head.seq,
        log_head: head.head,
        objects,
    };
    let parent = options
        .out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut file, &manifest)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&options.out).map_err(|e| e.error)?;
    println!(
        "{} objects through signed sequence {}",
        manifest.objects.len(),
        manifest.log_seq
    );
    Ok(())
}

async fn fetch_public_anchor(uuid: &str) -> anyhow::Result<rekor::AnchoredEntry> {
    ensure!(
        matches!(uuid.len(), 64 | 80)
            && uuid.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
        "invalid public Rekor entry UUID"
    );
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?;
    let url = format!("{}/api/v1/log/entries/{uuid}", rekor::PUBLIC_GOOD);
    let mut response = client.get(url).send().await?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "public Rekor returned HTTP {}",
        response.status()
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 1 << 20,
            "public Rekor response exceeded 1 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    rekor::parse_entry_response(rekor::PUBLIC_GOOD, &serde_json::from_slice(&bytes)?)
}
