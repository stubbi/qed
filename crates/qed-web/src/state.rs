//! Shared state of the server.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qed_core::read::registry::Counts;
use sqlx::PgPool;

use crate::assets::Assets;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::og::OgCache;
use crate::pisa::Pisa;
use crate::ratelimit::RateLimiter;

/// Everything a handler needs.
pub struct AppState {
    pub db: PgPool,
    pub cfg: Config,
    pub assets: Assets,
    pub pisa: Arc<dyn Pisa>,
    pub limiter: RateLimiter,
    pub og: OgCache,
    pub metrics: Metrics,
    counts: Mutex<Option<(Instant, Counts)>>,
    fixtures: AtomicBool,
}

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: PgPool, cfg: Config, pisa: Arc<dyn Pisa>) -> AppState {
        AppState {
            db,
            cfg,
            assets: Assets::load(),
            pisa,
            limiter: RateLimiter::default(),
            og: OgCache::default(),
            metrics: Metrics::default(),
            counts: Mutex::new(None),
            fixtures: AtomicBool::new(false),
        }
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
        self.fixtures
            .store(c.fixture_verifications > 0, Ordering::Relaxed);
        if let Ok(mut guard) = self.counts.lock() {
            *guard = Some((Instant::now(), c.clone()));
        }
        Ok(c)
    }

    /// Whether the database holds development fixtures. Pages show a banner when it does.
    pub fn has_fixtures(&self) -> bool {
        self.fixtures.load(Ordering::Relaxed)
    }

    pub fn set_fixtures(&self, v: bool) {
        self.fixtures.store(v, Ordering::Relaxed);
    }
}
