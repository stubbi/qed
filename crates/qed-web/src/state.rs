//! Shared state of the server.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qed_core::blob::BlobStore;
use qed_core::read::registry::Counts;
use qed_core::read::search;
use sqlx::PgPool;

use crate::assets::Assets;
use crate::config::Config;
use crate::metrics::Metrics;
use crate::og::OgCache;
use crate::ratelimit::RateLimiter;

/// The first page of a sitemap shard of QED's own releases: a project address and an ordinal, 0
/// for the release page.
pub type ReleaseBound = (String, i64);

/// Everything a handler needs.
pub struct AppState {
    pub db: PgPool,
    pub cfg: Config,
    pub assets: Assets,
    pub limiter: RateLimiter,
    /// The account each credential seen lately belongs to, for its limits.
    pub callers: crate::account_limits::Callers,
    pub og: OgCache,
    pub metrics: Metrics,
    /// Where finished step logs are (the artifacts bucket); `None` shows only what the database
    /// and the attestation hold.
    pub blobs: Option<Arc<dyn BlobStore>>,
    /// The separately pinned, public exact-version package reader.
    pub registry_packages: Option<crate::packages::RegistryServing>,
    /// The compiled-module downloads under way, and their bounds.
    pub downloads: Arc<crate::downloads::Downloads>,
    /// One verified, bounded private dependency report at a time, including its response bytes.
    pub(crate) dependency_report_slot: Arc<tokio::sync::Semaphore>,
    /// The course on `/learn`.
    pub course: Arc<crate::course::Course>,
    /// How often a page that follows a live run asks for its steps.
    pub live_poll: Duration,
    /// The checks and drafts the database announced as changed, for the streams that follow them
    /// (`crate::live`).
    pub changes: Arc<crate::live::Changes>,
    /// Sign-in with GitHub, when the App's credentials are configured.
    pub github: Option<Arc<dyn crate::identity::GitHub>>,
    /// Sign-in with an email code, when a mail service is configured.
    pub mailer: Option<Arc<dyn crate::identity::Mailer>>,
    /// GitHub's pull requests, for the course's pull-request tasks. Without the App's
    /// credentials it asks GitHub unauthenticated.
    pub pulls: Arc<dyn crate::pulls::PullRequests>,
    /// The log signing keys the worker published in `signing_keys`.
    published_keys: Mutex<Vec<(String, [u8; 32])>>,
    counts: Mutex<Option<(Instant, Counts)>>,
    sitemap_bounds: Mutex<Option<(Instant, Arc<Vec<uuid::Uuid>>)>>,
    profile_bounds: Mutex<Option<(Instant, Arc<Vec<String>>)>>,
    project_bounds: Mutex<Option<(Instant, Arc<Vec<String>>)>>,
    release_bounds: Mutex<Option<(Instant, Arc<Vec<ReleaseBound>>)>>,
    fixtures: AtomicBool,
    popular: Cached<Vec<String>>,
    field_sizes: Cached<Arc<HashMap<String, i64>>>,
    /// When QED last asked GitHub about a login's unclaimed work, by login.
    claim_checks: Mutex<HashMap<String, Instant>>,
    /// When QED may next fetch an owner's picture from GitHub, by owner.
    avatar_fetches: Mutex<HashMap<crate::avatar::AvatarOwner, Instant>>,
    /// Pictures decoded at once: a few at a time bound the memory an upload or a fetch needs.
    pub avatar_decodes: Arc<tokio::sync::Semaphore>,
    /// How many pictures the process fetches from GitHub, an hour and at once.
    pub avatar_budget: crate::avatar::budget::FetchBudget,
    /// When QED last asked GitHub again about a course finding that waits, by finding.
    finding_retries: Mutex<HashMap<uuid::Uuid, Instant>>,
    /// Checks of submitted exports (ADR 0056): off unless `QED_EXPORT_CHECKS` names an
    /// environment and the run kind is there.
    pub checks: crate::checks::Checks,
}

/// Pictures QED decodes at the same time.
pub const AVATAR_DECODES: usize = 2;

/// The key of an owner in the fetch map: a GitHub login is in lower case, as in the database.
fn fetch_key(owner: &crate::avatar::AvatarOwner) -> crate::avatar::AvatarOwner {
    match owner {
        crate::avatar::AvatarOwner::GitHub(login) => {
            crate::avatar::AvatarOwner::GitHub(login.to_ascii_lowercase())
        }
        other => other.clone(),
    }
}

const AVATAR_RETRY: Duration = Duration::from_secs(3600);
const AVATAR_WEEK: Duration = Duration::from_secs(7 * 24 * 3600);

/// A value and when it was read.
type Cached<T> = Mutex<Option<(Instant, T)>>;

pub type Shared = Arc<AppState>;

impl AppState {
    pub fn new(db: PgPool, cfg: Config) -> AppState {
        let github = cfg.github_app.clone().map(|(id, secret)| {
            Arc::new(crate::identity::GitHubApp::new(id, secret))
                as Arc<dyn crate::identity::GitHub>
        });
        let mailer = cfg.resend_key.clone().map(|key| {
            Arc::new(crate::identity::Resend::new(key, cfg.mail_from.clone()))
                as Arc<dyn crate::identity::Mailer>
        });
        // Start-up: a site that cannot build an HTTP client with a timeout must not start.
        let pulls = Arc::new(
            crate::pulls::GitHubPulls::new(cfg.github_app.clone())
                .expect("an HTTP client for GitHub with a timeout"),
        ) as Arc<dyn crate::pulls::PullRequests>;
        AppState {
            github,
            pulls,
            mailer,
            db,
            cfg,
            assets: Assets::load(),
            limiter: RateLimiter::default(),
            callers: Default::default(),
            og: OgCache::default(),
            metrics: Metrics::default(),
            blobs: None,
            registry_packages: None,
            downloads: Arc::default(),
            dependency_report_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            course: Arc::new(crate::course::Course::for_site()),
            live_poll: Duration::from_secs(5),
            changes: Arc::default(),
            published_keys: Mutex::new(Vec::new()),
            counts: Mutex::new(None),
            sitemap_bounds: Mutex::new(None),
            profile_bounds: Mutex::new(None),
            project_bounds: Mutex::new(None),
            release_bounds: Mutex::new(None),
            fixtures: AtomicBool::new(false),
            popular: Mutex::new(None),
            field_sizes: Mutex::new(None),
            claim_checks: Mutex::new(HashMap::new()),
            avatar_fetches: Mutex::new(HashMap::new()),
            avatar_decodes: Arc::new(tokio::sync::Semaphore::new(AVATAR_DECODES)),
            avatar_budget: crate::avatar::budget::FetchBudget::default(),
            finding_retries: Mutex::new(HashMap::new()),
            checks: crate::checks::Checks::off(),
        }
    }

    /// Whether to ask GitHub again about a waiting finding now: at most once a minute each, so
    /// that an outage does not slow every progress read.
    pub fn finding_retry_due(&self, finding: uuid::Uuid) -> bool {
        const MINUTE: Duration = Duration::from_secs(60);
        let mut m = self
            .finding_retries
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, t| now.duration_since(*t) < MINUTE);
        }
        if m.get(&finding)
            .is_some_and(|t| now.duration_since(*t) < MINUTE)
        {
            return false;
        }
        m.insert(finding, now);
        true
    }

    /// Whether to ask GitHub about `login`'s unclaimed work now: at most once an hour per login.
    pub fn claim_check_due(&self, login: &str) -> bool {
        const HOUR: Duration = Duration::from_secs(3600);
        let mut m = self.claim_checks.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, t| now.duration_since(*t) < HOUR);
        }
        let key = login.to_ascii_lowercase();
        if m.get(&key).is_some_and(|t| now.duration_since(*t) < HOUR) {
            return false;
        }
        m.insert(key, now);
        true
    }

    /// Whether to fetch `owner`'s picture from GitHub now. A fetch that is due holds the owner for
    /// an hour, so that pages read meanwhile start no second one; [`AppState::avatar_fetched`]
    /// then holds it for a week.
    pub fn avatar_fetch_due(&self, owner: &crate::avatar::AvatarOwner) -> bool {
        let mut m = self
            .avatar_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if m.len() > 10_000 {
            m.retain(|_, next| *next > now);
        }
        let key = fetch_key(owner);
        if m.get(&key).is_some_and(|next| *next > now) {
            return false;
        }
        m.insert(key, now + AVATAR_RETRY);
        true
    }

    /// A fetch of `owner`'s picture ended: the next is due in a week, or after an hour when this
    /// one failed.
    pub fn avatar_fetched(&self, owner: &crate::avatar::AvatarOwner, ok: bool) {
        let mut m = self
            .avatar_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let wait = if ok { AVATAR_WEEK } else { AVATAR_RETRY };
        m.insert(fetch_key(owner), Instant::now() + wait);
    }

    /// A fetch of `owner`'s picture was skipped by a limit: the next page read may try again.
    pub fn avatar_fetch_skipped(&self, owner: &crate::avatar::AvatarOwner) {
        self.avatar_fetches
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&fetch_key(owner));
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

    /// The searches `/explore` offers as popular this week, cached for ten minutes: at most four
    /// that at least five visitors made and that still find a verified theorem by their words as
    /// typed, as Explore searches them (without the structural lane). Empty when the database does
    /// not answer, so the page falls back to its examples.
    pub async fn popular_searches(&self) -> Vec<String> {
        if let Ok(guard) = self.popular.lock()
            && let Some((at, p)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return p.clone();
        }
        let mut found = Vec::new();
        match qed_core::read::explore::popular(&self.db, 5, 12).await {
            Ok(candidates) => {
                for (q, _) in candidates {
                    let none = search::Filters::default();
                    let lexical = search::Lanes::LEXICAL;
                    match search::search_lanes(&self.db, &q, &none, None, 1, false, lexical).await {
                        Ok(r) if !r.partial && r.rows.iter().any(|t| t.status == "verified") => {
                            found.push(q)
                        }
                        Ok(_) => {}
                        Err(e) => tracing::warn!(error = %e, "checking a popular search failed"),
                    }
                    if found.len() == 4 {
                        break;
                    }
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "reading popular searches failed");
                return Vec::new();
            }
        }
        if let Ok(mut guard) = self.popular.lock() {
            *guard = Some((Instant::now(), found.clone()));
        }
        found
    }

    /// Listed theorems per field across the registry, cached for ten minutes. `/explore` orders a
    /// field's areas by it, so that the order does not change while the reader types.
    pub async fn field_sizes(&self) -> Arc<HashMap<String, i64>> {
        if let Ok(guard) = self.field_sizes.lock()
            && let Some((at, s)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return s.clone();
        }
        let sizes = match qed_core::read::stats::fields(&self.db).await {
            Ok(rows) => Arc::new(rows.into_iter().collect::<HashMap<_, _>>()),
            Err(e) => {
                tracing::warn!(error = %e, "reading field sizes failed");
                return Arc::new(HashMap::new());
            }
        };
        if let Ok(mut guard) = self.field_sizes.lock() {
            *guard = Some((Instant::now(), sizes.clone()));
        }
        sizes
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

    /// The first handle of each profile sitemap shard, cached like [`AppState::sitemap_bounds`].
    pub async fn profile_bounds(&self, size: i64) -> Result<Arc<Vec<String>>, sqlx::Error> {
        if let Ok(guard) = self.profile_bounds.lock()
            && let Some((at, b)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return Ok(b.clone());
        }
        let b = Arc::new(qed_core::read::owners::indexed_bounds(&self.db, size).await?);
        if let Ok(mut guard) = self.profile_bounds.lock() {
            *guard = Some((Instant::now(), b.clone()));
        }
        Ok(b)
    }

    /// The first address of each project sitemap shard, read again at most every ten minutes.
    pub async fn project_bounds(&self, size: i64) -> Result<Arc<Vec<String>>, sqlx::Error> {
        if let Ok(guard) = self.project_bounds.lock()
            && let Some((at, b)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return Ok(b.clone());
        }
        let b = Arc::new(qed_core::read::registry::indexed_address_bounds(&self.db, size).await?);
        if let Ok(mut guard) = self.project_bounds.lock() {
            *guard = Some((Instant::now(), b.clone()));
        }
        Ok(b)
    }

    /// The first page of each sitemap shard of QED's own releases, cached like
    /// [`Self::project_bounds`].
    pub async fn release_bounds(&self, size: i64) -> Result<Arc<Vec<ReleaseBound>>, sqlx::Error> {
        if let Ok(guard) = self.release_bounds.lock()
            && let Some((at, b)) = guard.as_ref()
            && at.elapsed() < Duration::from_secs(600)
        {
            return Ok(b.clone());
        }
        let b = Arc::new(qed_core::db::native::sitemap_bounds(&self.db, size).await?);
        if let Ok(mut guard) = self.release_bounds.lock() {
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
