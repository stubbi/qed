//! Shared state of the server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qed_core::blob::BlobStore;
use qed_core::read::registry::Counts;
use sqlx::PgPool;

use crate::assets::Assets;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::og::OgCache;
use crate::pisa::Pisa;
use crate::ratelimit::RateLimiter;
use crate::toolchain::{HttpRepoFiles, RepoFiles};

/// Everything a handler needs.
pub struct AppState {
    pub db: PgPool,
    pub cfg: Config,
    pub assets: Assets,
    pub pisa: Arc<dyn Pisa>,
    /// Reads a submitted repository's `lean-toolchain` at its commit.
    pub repo_files: Arc<dyn RepoFiles>,
    pub limiter: RateLimiter,
    pub og: OgCache,
    pub metrics: Metrics,
    /// Where finished step logs are (the artifacts bucket); `None` shows only what the database
    /// and the attestation hold.
    pub blobs: Option<Arc<dyn BlobStore>>,
    /// How often a page that follows a live run asks for its steps.
    pub live_poll: Duration,
    /// The log signing keys the worker published in `signing_keys`.
    published_keys: Mutex<Vec<(String, [u8; 32])>>,
    counts: Mutex<Option<(Instant, Counts)>>,
    sitemap_bounds: Mutex<Option<(Instant, Arc<Vec<uuid::Uuid>>)>>,
    fixtures: AtomicBool,
    /// Set once the database has the statement filters (migration 3081): it stays set.
    statement_filters: AtomicBool,
    /// When the database was last found without them.
    statement_filters_checked: Mutex<Option<Instant>>,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: PgPool, cfg: Config, pisa: Arc<dyn Pisa>) -> AppState {
        AppState {
            db,
            cfg,
            assets: Assets::load(),
            pisa,
            repo_files: Arc::new(HttpRepoFiles::default()),
            limiter: RateLimiter::default(),
            og: OgCache::default(),
            metrics: Metrics::default(),
            blobs: None,
            live_poll: Duration::from_secs(5),
            published_keys: Mutex::new(Vec::new()),
            counts: Mutex::new(None),
            sitemap_bounds: Mutex::new(None),
            fixtures: AtomicBool::new(false),
            statement_filters: AtomicBool::new(false),
            statement_filters_checked: Mutex::new(None),
        }
    }

    /// Whether `mentions` and `axiom` can be served: the worker has applied migrations 3080 and
    /// 3081. A site that starts first answers them as not ready, and asks the database again at
    /// most every 10 seconds; once they are there, it never asks again.
    pub async fn statement_filters_ready(&self) -> Result<bool, sqlx::Error> {
        if self.statement_filters.load(Ordering::Relaxed) {
            return Ok(true);
        }
        if let Ok(guard) = self.statement_filters_checked.lock()
            && let Some(at) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(10)
        {
            return Ok(false);
        }
        let ready = qed_core::read::query::statement_filters_ready(&self.db).await?;
        if ready {
            self.statement_filters.store(true, Ordering::Relaxed);
        } else if let Ok(mut guard) = self.statement_filters_checked.lock() {
            *guard = Some(Instant::now());
        }
        Ok(ready)
    }

    /// Home and status counts, cached for 60 seconds.
    pub async fn counts(&self) -> Result<Counts, sqlx::Error> {
        if let Ok(guard) = self.counts.lock()
            && let Some((at, c)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(60)
        {
            return Ok(c.clone());
        }
        let c = qed_core::read::registry::counts(&self.db).await?;
        self.fixtures.store(c.has_fixtures, Ordering::Relaxed);
        if let Ok(mut guard) = self.counts.lock() {
            *guard = Some((Instant::now(), c.clone()));
        }
        Ok(c)
    }

    /// The first id of each sitemap shard, cached for ten minutes so that the index and its
    /// shards agree between crawls.
    pub async fn sitemap_bounds(&self, size: i64) -> Result<Arc<Vec<uuid::Uuid>>, sqlx::Error> {
        if let Ok(guard) = self.sitemap_bounds.lock()
            && let Some((at, b)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return Ok(b.clone());
        }
        let b = Arc::new(qed_core::read::theorems::sitemap_bounds(&self.db, size).await?);
        if let Ok(mut guard) = self.sitemap_bounds.lock() {
            *guard = Some((Instant::now(), b.clone()));
        }
        Ok(b)
    }

    pub fn with_blobs(mut self, blobs: Arc<dyn BlobStore>) -> AppState {
        self.blobs = Some(blobs);
        self
    }

    /// Every key that may sign a head: the worker's published keys (`signing_keys`, retired ones
    /// included, so old heads stay checkable) and those configured with `QED_LOG_KEYS`.
    pub fn log_keys(&self) -> Vec<(String, [u8; 32])> {
        let mut keys = self.cfg.log_keys.clone();
        if let Ok(published) = self.published_keys.lock() {
            for k in published.iter() {
                if !keys.iter().any(|(id, _)| id == &k.0) {
                    keys.push(k.clone());
                }
            }
        }
        keys
    }

    /// Read the published keys again. Called at start and with every summary refresh.
    pub async fn refresh_log_keys(&self) -> Result<(), sqlx::Error> {
        use base64::Engine;
        let rows: Vec<(String, String)> =
            sqlx::query_as("select key_id, public_key from signing_keys order by created_at")
                .fetch_all(&self.db)
                .await?;
        let keys: Vec<(String, [u8; 32])> = rows
            .into_iter()
            .filter_map(|(id, b64)| {
                let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
                Some((id, bytes.try_into().ok()?))
            })
            .collect();
        if let Ok(mut guard) = self.published_keys.lock() {
            *guard = keys;
        }
        Ok(())
    }

    /// Whether the database holds development fixtures. Pages show a banner when it does.
    pub fn has_fixtures(&self) -> bool {
        self.fixtures.load(Ordering::Relaxed)
    }

    pub fn set_fixtures(&self, v: bool) {
        self.fixtures.store(v, Ordering::Relaxed);
    }
}
