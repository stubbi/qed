//! Archive the canonical attestation of one committed native release using dedicated credentials.

use std::time::Duration;

use anyhow::{Context, ensure};
use chrono::{DateTime, Days, Utc};
use object_store::aws::{AmazonS3, AmazonS3Builder, Checksum};
use object_store::list::{PaginatedListOptions, PaginatedListStore};
use object_store::path::Path;
use object_store::signer::{Method, SignedUrlOptions, Signer};
use object_store::{ClientOptions, ObjectStoreExt as _, RetryConfig};
use qed_core::db::native;
use reqwest::header::{HeaderMap, LAST_MODIFIED};
use sqlx::PgPool;
use uuid::Uuid;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
const VERSION: &str = "x-amz-version-id";
const MODE: &str = "x-amz-object-lock-mode";
const UNTIL: &str = "x-amz-object-lock-retain-until-date";

#[derive(serde::Serialize, sqlx::FromRow)]
struct Receipt {
    release_id: Uuid,
    verification_id: Uuid,
    attestation_sha256: String,
    stored_sha256: String,
    bucket: String,
    bucket_key: String,
    version_id: String,
    retention_mode: String,
    retain_until: DateTime<Utc>,
}

#[derive(serde::Serialize)]
pub(crate) struct ArchiveReadback {
    #[serde(flatten)]
    receipt: Receipt,
    observed_retain_until: DateTime<Utc>,
}

struct Publisher {
    pool: PgPool,
    bucket: String,
    store: AmazonS3,
}

#[derive(Clone, Copy)]
enum RequiredRetention {
    Until(DateTime<Utc>),
    ForPublishedRelease {
        published_at: DateTime<Utc>,
        days: Days,
    },
}

impl RequiredRetention {
    fn expiry(self, headers: &HeaderMap) -> anyhow::Result<DateTime<Utc>> {
        match self {
            Self::Until(expiry) => Ok(expiry),
            Self::ForPublishedRelease { published_at, days } => {
                let modified = headers
                    .get(LAST_MODIFIED)
                    .context("the archived version did not report its Last-Modified date")?;
                let modified =
                    DateTime::parse_from_rfc2822(modified.to_str()?)?.with_timezone(&Utc);
                published_at
                    .max(modified)
                    .checked_add_days(days)
                    .context("the scheduled archive expiry is outside the supported date range")
            }
        }
    }
}

pub(crate) async fn promote(
    release_id: Uuid,
    minimum: DateTime<Utc>,
) -> anyhow::Result<ArchiveReadback> {
    ensure!(
        minimum > Utc::now(),
        "the minimum retention expiry must be in the future"
    );
    promote_release(
        &publisher().await?,
        release_id,
        RequiredRetention::Until(minimum),
    )
    .await
}

pub(crate) async fn promote_pending(limit: i64) -> anyhow::Result<()> {
    let days: u64 = required("QED_ARCHIVE_RETENTION_DAYS")?
        .parse()
        .context("QED_ARCHIVE_RETENTION_DAYS must be a positive number of UTC days")?;
    ensure!(
        days > 0 && Utc::now().checked_add_days(Days::new(days)).is_some(),
        "QED_ARCHIVE_RETENTION_DAYS must be positive and fit in the supported date range"
    );
    let days = Days::new(days);
    let publisher = publisher().await?;
    let pending = native::pending_archive_releases(&publisher.pool, limit).await?;
    let selected = pending.len();
    let mut failed = 0;
    for (release_id, published_at) in pending {
        let retention = RequiredRetention::ForPublishedRelease { published_at, days };
        match promote_release(&publisher, release_id, retention).await {
            Ok(readback) => tracing::info!(
                %release_id,
                retain_until = %readback.observed_retain_until,
                "archived native release"
            ),
            Err(error) => {
                failed += 1;
                tracing::error!(%release_id, error = %error, "native release archive failed");
            }
        }
    }
    tracing::info!(
        selected,
        archived = selected - failed,
        failed,
        "native archive batch finished"
    );
    ensure!(
        failed == 0,
        "archiving failed for {failed} of {selected} selected releases"
    );
    Ok(())
}

async fn publisher() -> anyhow::Result<Publisher> {
    let database_url = required("QED_ARCHIVE_DATABASE_URL")?;
    let bucket = required("QED_ARCHIVE_BUCKET")?;
    let store = archive_store(&bucket)?;
    let pool = qed_core::db::connect(&database_url, 1, 10_000).await?;
    Ok(Publisher {
        pool,
        bucket,
        store,
    })
}

async fn promote_release(
    publisher: &Publisher,
    release_id: Uuid,
    retention: RequiredRetention,
) -> anyhow::Result<ArchiveReadback> {
    let Publisher {
        pool,
        bucket,
        store,
    } = publisher;
    let mut tx = pool.begin().await?;
    let evidence = native::public_release_evidence(&mut tx, release_id)
        .await?
        .context("QED found no published native release with that id")?;
    let stored_sha256 = qed_core::sha256_hex(&evidence.bytes);
    let bucket_key = qed_core::blob::key_for(&stored_sha256);
    let path = Path::from(bucket_key.as_str());

    // Hetzner doesn't support conditional PUT on a versioned bucket. This lock serializes
    // publisher transactions. A PUT that times out may still complete after the lock is released.
    sqlx::query("select pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("qed-native-evidence:{release_id}"))
        .execute(&mut *tx)
        .await?;
    let recorded: Option<Receipt> = sqlx::query_as(
        "select release_id, verification_id, attestation_sha256, stored_sha256, bucket, bucket_key,
                version_id, retention_mode, retain_until
         from native_evidence_archive_receipts where release_id = $1",
    )
    .bind(release_id)
    .fetch_optional(&mut *tx)
    .await?;

    if let Some(receipt) = recorded {
        ensure!(
            receipt.verification_id == evidence.verification_id
                && receipt.attestation_sha256 == evidence.attestation_sha256
                && receipt.stored_sha256 == stored_sha256
                && receipt.bucket == *bucket
                && receipt.bucket_key == bucket_key,
            "archive receipt does not match the selected release or archive bucket"
        );
        let observed_retain_until = verify_version(
            store,
            &path,
            &receipt.version_id,
            &evidence.bytes,
            retention,
        )
        .await?;
        ensure_retention_floor(receipt.retain_until, observed_retain_until)?;
        tx.commit().await?;
        return Ok(ArchiveReadback {
            receipt,
            observed_retain_until,
        });
    }

    let version_id = if already_present(store, &path).await? {
        store.head(&path).await?.version
    } else {
        store
            .put(&path, evidence.bytes.clone().into())
            .await
            .context(
                "archive PUT did not confirm a version; check the key's versions before retrying",
            )?
            .version
    };
    let version_id = version_id
        .filter(|id| !id.is_empty() && id != "null")
        .context("archive storage did not return an object version")?;
    let retain_until =
        verify_version(store, &path, &version_id, &evidence.bytes, retention).await?;

    let receipt = sqlx::query_as(
        "insert into native_evidence_archive_receipts
         (release_id, verification_id, attestation_sha256, stored_sha256, bucket, bucket_key,
          version_id, retention_mode, retain_until)
         values ($1, $2, $3, $4, $5, $6, $7, 'COMPLIANCE', $8)
         returning release_id, verification_id, attestation_sha256, stored_sha256, bucket, bucket_key,
                   version_id, retention_mode, retain_until",
    )
    .bind(release_id)
    .bind(evidence.verification_id)
    .bind(evidence.attestation_sha256)
    .bind(stored_sha256)
    .bind(bucket)
    .bind(bucket_key)
    .bind(version_id)
    .bind(retain_until)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(ArchiveReadback {
        receipt,
        observed_retain_until: retain_until,
    })
}

fn ensure_retention_floor(recorded: DateTime<Utc>, observed: DateTime<Utc>) -> anyhow::Result<()> {
    ensure!(
        observed >= recorded,
        "exact archived version expires earlier than its recorded retention"
    );
    Ok(())
}

fn required(name: &str) -> anyhow::Result<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .with_context(|| format!("{name} is required to archive native evidence"))
}

fn archive_store(bucket: &str) -> anyhow::Result<AmazonS3> {
    let endpoint = reqwest::Url::parse(&required("QED_ARCHIVE_ENDPOINT")?)?;
    ensure!(
        endpoint.scheme() == "https"
            && endpoint.host().is_some()
            && endpoint.username().is_empty()
            && endpoint.password().is_none()
            && endpoint.path() == "/"
            && endpoint.query().is_none()
            && endpoint.fragment().is_none(),
        "QED_ARCHIVE_ENDPOINT must be an HTTPS origin"
    );
    Ok(AmazonS3Builder::new()
        .with_bucket_name(bucket)
        .with_endpoint(endpoint.as_str().trim_end_matches('/'))
        .with_virtual_hosted_style_request(false)
        .with_region(required("QED_ARCHIVE_REGION")?)
        .with_access_key_id(required("QED_ARCHIVE_ACCESS_KEY_ID")?)
        .with_secret_access_key(required("QED_ARCHIVE_SECRET_ACCESS_KEY")?)
        .with_checksum_algorithm(Checksum::SHA256)
        .with_client_options(ClientOptions::new().with_timeout(REQUEST_TIMEOUT))
        .with_retry(RetryConfig {
            max_retries: 0,
            ..Default::default()
        })
        .build()?)
}

async fn already_present(store: &AmazonS3, path: &Path) -> anyhow::Result<bool> {
    // HEAD may report 403 for an absent object when ListBucket is scoped to a prefix.
    let options = PaginatedListOptions {
        max_keys: Some(2),
        ..Default::default()
    };
    let page = store.list_paginated(Some(path.as_ref()), options).await?;
    match (page.result.objects.as_slice(), page.page_token) {
        ([], None) => Ok(false),
        ([object], None) if object.location == *path => Ok(true),
        _ => anyhow::bail!("archive listing did not identify exactly one versioned key or absence"),
    }
}

async fn verify_version(
    store: &AmazonS3,
    path: &Path,
    version: &str,
    bytes: &[u8],
    retention: RequiredRetention,
) -> anyhow::Result<DateTime<Utc>> {
    let options = SignedUrlOptions::new().with_query([("versionId", version)]);
    let url = store
        .signed_url_opts(Method::GET, path, REQUEST_TIMEOUT, &options)
        .await?;
    let client = reqwest::Client::builder()
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(REQUEST_TIMEOUT)
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.status() == reqwest::StatusCode::OK,
        "archive version read returned HTTP {}",
        response.status()
    );
    let retain_until = check_retention(response.headers(), version, retention, Utc::now())?;
    let mut consumed = 0;
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes[consumed..].starts_with(&chunk),
            "archived version bytes do not match the sealed attestation"
        );
        consumed += chunk.len();
    }
    ensure!(
        consumed == bytes.len(),
        "archived version read was incomplete"
    );
    Ok(retain_until)
}

fn check_retention(
    headers: &HeaderMap,
    version: &str,
    retention: RequiredRetention,
    now: DateTime<Utc>,
) -> anyhow::Result<DateTime<Utc>> {
    ensure!(
        headers.get(VERSION).and_then(|v| v.to_str().ok()) == Some(version),
        "archive read returned a different version"
    );
    ensure!(
        headers.get(MODE).is_some_and(|mode| mode == "COMPLIANCE"),
        "archive version does not have COMPLIANCE retention"
    );
    let until: DateTime<Utc> = headers
        .get(UNTIL)
        .context("archive version did not report its retention expiry")?
        .to_str()?
        .parse()?;
    ensure!(
        until > now && until >= retention.expiry(headers)?,
        "archive version expires before the required retention"
    );
    Ok(until)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_version_retention_can_extend_beyond_the_original_receipt() -> anyhow::Result<()> {
        let recorded = "2027-12-04T00:00:00Z".parse()?;
        let extended = "2028-12-04T00:00:00Z".parse()?;
        let earlier = "2027-12-03T00:00:00Z".parse()?;
        ensure_retention_floor(recorded, recorded)?;
        ensure_retention_floor(recorded, extended)?;
        assert!(ensure_retention_floor(recorded, earlier).is_err());
        Ok(())
    }

    #[test]
    fn retention_requires_exact_version_mode_and_expiry() -> anyhow::Result<()> {
        let now = "2026-12-04T00:00:00Z".parse()?;
        let minimum = "2027-12-04T00:00:00Z".parse()?;
        let retention = RequiredRetention::Until(minimum);
        let mut headers = HeaderMap::new();
        headers.insert(VERSION, "v1".parse()?);
        headers.insert(MODE, "COMPLIANCE".parse()?);
        headers.insert(UNTIL, "2027-12-04T00:00:00Z".parse()?);
        assert_eq!(check_retention(&headers, "v1", retention, now)?, minimum);
        assert!(check_retention(&headers, "v2", retention, now).is_err());
        assert!(check_retention(&headers, "v1", retention, minimum).is_err());
        headers.insert(UNTIL, "2027-12-03T00:00:00Z".parse()?);
        assert!(check_retention(&headers, "v1", retention, now).is_err());
        headers.insert(UNTIL, "2027-12-04T00:00:00Z".parse()?);
        headers.insert(MODE, "GOVERNANCE".parse()?);
        assert!(check_retention(&headers, "v1", retention, now).is_err());
        Ok(())
    }

    #[test]
    fn scheduled_retention_uses_publication_and_version_dates_across_retries() -> anyhow::Result<()>
    {
        let retention = RequiredRetention::ForPublishedRelease {
            published_at: "2026-12-04T00:00:00Z".parse()?,
            days: Days::new(30),
        };
        let mut headers = HeaderMap::new();
        headers.insert(VERSION, "v1".parse()?);
        headers.insert(MODE, "COMPLIANCE".parse()?);
        headers.insert(LAST_MODIFIED, "Thu, 03 Dec 2026 00:00:00 GMT".parse()?);
        let published_floor = "2027-01-03T00:00:00Z".parse::<DateTime<Utc>>()?;
        assert_eq!(retention.expiry(&headers)?, published_floor);

        headers.insert(LAST_MODIFIED, "Fri, 01 Jan 2027 00:00:00 GMT".parse()?);
        headers.insert(UNTIL, "2027-01-03T00:00:00Z".parse()?);
        let first_try = "2027-01-01T01:00:00Z".parse()?;
        assert!(check_retention(&headers, "v1", retention, first_try).is_err());
        headers.insert(UNTIL, "2027-01-31T00:00:00Z".parse()?);
        let first_expiry = check_retention(&headers, "v1", retention, first_try)?;
        let retry = "2027-01-09T00:00:00Z".parse()?;
        assert_eq!(
            check_retention(&headers, "v1", retention, retry)?,
            first_expiry
        );
        assert!(check_retention(&headers, "v1", retention, first_expiry).is_err());
        headers.remove(LAST_MODIFIED);
        assert!(check_retention(&headers, "v1", retention, first_try).is_err());
        Ok(())
    }
}
