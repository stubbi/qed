//! The Lean toolchains page, as one query (ADR 0052): every toolchain QED serves or was asked
//! for, its state, the kernels that check it and what people want.
//!
//! The site, the API and the MCP server read this and nothing else, so they cannot disagree about
//! what "wanted" means.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use std::collections::HashMap;

use crate::db::toolchains::{ToolchainKind, classify};

/// Distinct accounts that make a toolchain wanted.
pub const WANTED_AT_ACCOUNTS: i64 = 3;
/// How far back a run or an ask counts.
pub const WINDOW_DAYS: i64 = 180;
/// An identity must be this old for its ask to count, so that accounts made for the purpose
/// do not move the queue.
pub const MIN_ACCOUNT_AGE_DAYS: i64 = 7;

/// Requested rows shown, most asked for first.
pub const MAX_REQUESTED: usize = 50;
/// Unsupported rows shown, most asked for first.
pub const MAX_UNSUPPORTED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// An environment serves it and it ran or was asked for within the window.
    Serving,
    /// Served, with no run and no ask within the window.
    Dormant,
    /// Not served and wanted: enough accounts asked for it. QED adds wanted releases in the order
    /// they were asked for; nothing in this module adds one.
    Onboarding,
    /// Not served; at least one and fewer than [`WANTED_AT_ACCOUNTS`] accounts asked.
    Requested,
    /// Asked for, and not a release QED would serve.
    Unsupported,
}

/// A kernel of a toolchain's profile. The command line and paths of the verifier stay out.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Kernel {
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub family: Option<String>,
    #[serde(default)]
    pub counts: bool,
    #[serde(default)]
    pub own: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Toolchain {
    /// `leanprover/lean4:v4.36.0`
    pub toolchain: String,
    /// `v4.36.0`
    pub version: String,
    pub state: State,
    /// Why QED does not serve it, for [`State::Unsupported`].
    pub reason: Option<String>,
    pub kernel_profile: Option<String>,
    pub kernels: Vec<Kernel>,
    /// Distinct accounts (identities old enough) that asked within the window.
    pub accounts_asking: i64,
    /// For [`State::Requested`]: how many more accounts make it wanted.
    pub accounts_needed: i64,
    /// Public theorems with status verified or conditional, checked in this toolchain.
    pub listed: i64,
    /// The newest finished QED verification in an environment of this toolchain.
    pub last_run: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct EnvRow {
    toolchain: String,
    kernel_profile: Option<String>,
    kernels: serde_json::Value,
}

#[derive(FromRow)]
struct DemandRow {
    toolchain: String,
    accounts: i64,
    recent_asks: i64,
    last_ask: DateTime<Utc>,
}

/// Every served toolchain, then the toolchains people asked for in the window, in display order:
/// wanted, requested (at most [`MAX_REQUESTED`]), unsupported (at most [`MAX_UNSUPPORTED`]).
/// `listed`, `last_run` and so Dormant lag the refresh of `web_toolchain_stats`.
pub async fn list(pool: &PgPool) -> sqlx::Result<Vec<Toolchain>> {
    // One row per toolchain: the core environment (no packages) if there is one, else the newest.
    // Library environments share the toolchain and carry the same kernels.
    let envs: Vec<EnvRow> = sqlx::query_as(
        "select distinct on (toolchain) toolchain, kernel_profile, kernels
         from environments
         order by toolchain, (packages = '{}'::jsonb) desc, created_at desc",
    )
    .fetch_all(pool)
    .await?;
    // A toolchain's row is recent when any of its environments is.
    let recent_env: Vec<(String,)> = sqlx::query_as(
        "select distinct toolchain from environments
         where created_at > now() - make_interval(days => $1::int)",
    )
    .bind(WINDOW_DAYS as i32)
    .fetch_all(pool)
    .await?;

    // Counted by the worker's refresh (`web_toolchain_stats`), not per request: a count over every
    // listed theorem grows with the registry.
    let stats: Vec<(String, i64, Option<DateTime<Utc>>)> =
        sqlx::query_as("select toolchain, listed, last_run from web_toolchain_stats")
            .fetch_all(pool)
            .await?;
    let demand: Vec<DemandRow> = sqlx::query_as(
        "select d.toolchain,
                count(distinct d.account_id) filter (
                    where i.created_at <= now() - make_interval(days => $2::int)
                ) as accounts,
                count(*) as recent_asks,
                max(d.at) as last_ask
         from toolchain_demand d
         left join identities i on i.id = d.account_id
         where d.at > now() - make_interval(days => $1::int)
         group by d.toolchain",
    )
    .bind(WINDOW_DAYS as i32)
    .bind(MIN_ACCOUNT_AGE_DAYS as i32)
    .fetch_all(pool)
    .await?;
    let listed: HashMap<_, _> = stats.iter().map(|(t, n, _)| (t.clone(), *n)).collect();
    let runs: HashMap<_, _> = stats
        .into_iter()
        .filter_map(|(t, _, r)| r.map(|r| (t, r)))
        .collect();
    let demand: HashMap<_, _> = demand
        .into_iter()
        .map(|d| (d.toolchain.clone(), d))
        .collect();
    let now = Utc::now();
    let window = chrono::Duration::days(WINDOW_DAYS);

    let mut out = Vec::new();
    let mut served = std::collections::HashSet::new();
    for env in envs {
        served.insert(env.toolchain.clone());
        let last_run = runs.get(&env.toolchain).copied();
        let d = demand.get(&env.toolchain);
        let active = last_run.is_some_and(|t| now - t <= window)
            || d.is_some_and(|d| d.recent_asks > 0)
            || recent_env.iter().any(|(t,)| *t == env.toolchain);
        out.push(Toolchain {
            version: version_of(&env.toolchain),
            state: if active {
                State::Serving
            } else {
                State::Dormant
            },
            reason: None,
            kernel_profile: env.kernel_profile,
            kernels: kernels_of(&env.kernels),
            accounts_asking: d.map_or(0, |d| d.accounts),
            accounts_needed: 0,
            listed: listed.get(&env.toolchain).copied().unwrap_or(0),
            last_run,
            toolchain: env.toolchain,
        });
    }
    out.sort_by(|a, b| order(a).cmp(&order(b)));
    // Asks outside the window are gone from the page, refused strings included.
    let (mut wanted, mut requested, mut unsupported) = (Vec::new(), Vec::new(), Vec::new());
    for (asked, d) in &demand {
        if served.contains(asked) {
            continue;
        }
        let (name, kind) = classify(asked);
        let accounts = d.accounts;
        // Only asks from accounts old enough show a string, refused ones included: a new
        // account alone cannot put text on the page.
        if accounts == 0 {
            continue;
        }
        let (state, reason) = match kind {
            ToolchainKind::Unsupported(why) => (State::Unsupported, Some(why.to_string())),
            _ if accounts >= WANTED_AT_ACCOUNTS => (State::Onboarding, None),
            _ => (State::Requested, None),
        };
        let row = Toolchain {
            version: version_of(&name),
            state,
            reason,
            kernel_profile: None,
            kernels: Vec::new(),
            accounts_asking: accounts,
            accounts_needed: if state == State::Requested {
                WANTED_AT_ACCOUNTS - accounts
            } else {
                0
            },
            listed: 0,
            last_run: None,
            toolchain: name,
        };
        match state {
            State::Onboarding => wanted.push((d.last_ask, row)),
            State::Requested => requested.push((d.last_ask, row)),
            _ => unsupported.push((d.last_ask, row)),
        }
    }
    // Requested and unsupported strings come from anyone, so the page shows the most asked for.
    for (rows, cap) in [
        (wanted, usize::MAX),
        (requested, MAX_REQUESTED),
        (unsupported, MAX_UNSUPPORTED),
    ] {
        out.extend(by_demand(rows).take(cap));
    }
    Ok(out)
}

/// The part after `leanprover/lean4:`, else the whole trimmed string.
fn version_of(toolchain: &str) -> String {
    let t = toolchain.trim();
    t.strip_prefix("leanprover/lean4:").unwrap_or(t).to_string()
}

/// Kernels with only what a reader needs. A row that does not parse yields no kernels rather than
/// failing the page.
fn kernels_of(json: &serde_json::Value) -> Vec<Kernel> {
    json.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|k| serde_json::from_value::<Kernel>(k.clone()).ok())
                .collect()
        })
        .unwrap_or_default()
}

/// `vX.Y.Z` or `vX.Y.Z-rcN` as numbers. A release sorts after its candidates.
fn version_key(version: &str) -> Option<(u64, u64, u64, u64)> {
    let v = version.strip_prefix('v')?;
    let (core, rc) = match v.split_once("-rc") {
        Some((c, n)) => (c, n.parse::<u64>().ok()?),
        None => (v, u64::MAX),
    };
    let mut parts = core.split('.').map(|p| p.parse::<u64>());
    let key = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        rc,
    );
    parts.next().is_none().then_some(key)
}

/// Rows asked for, most accounts first, then the latest ask, then by name.
fn by_demand(mut rows: Vec<(DateTime<Utc>, Toolchain)>) -> impl Iterator<Item = Toolchain> {
    rows.sort_by(|(at_a, a), (at_b, b)| {
        (b.accounts_asking, at_b, &a.toolchain).cmp(&(a.accounts_asking, at_a, &b.toolchain))
    });
    rows.into_iter().map(|(_, r)| r)
}

/// Served toolchains: serving before dormant, newest version first. Versions go in the numeric
/// order described above and unparseable text last.
fn order(t: &Toolchain) -> impl Ord {
    (
        t.state == State::Dormant,
        std::cmp::Reverse(version_key(&t.version)),
        t.toolchain.clone(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testdb;
    use crate::db::toolchains::record_demand;
    use sqlx::PgPool;
    use uuid::Uuid;

    const KERNELS: &str = r#"[
      {"name":"lean-4.33.1","input":"fresh","argv":["/opt/qed-export/v4.33.1/bin/qed-leanchecker","--fresh","{root}"],
       "from":"x","version":"4.33.1","counts":true,"note":"n","toolchain_dir":"/opt/lean/v4.33.1","family":"lean","own":true},
      {"name":"lean4lean-4.33.1","input":"fresh","argv":["/opt/lean4lean/bin/qed-lean4lean"],
       "from":"x","version":"61ff34d","counts":true,"note":"n","toolchain_dir":"/opt/lean/v4.33.1","family":"lean4lean","own":false},
      {"name":"lean-default-4.36","input":"export","argv":["/opt/lean/v4.36.0/bin/leanchecker"],
       "from":"x","version":"4.36.0","counts":false,"note":"advisory","family":"lean","own":false}
    ]"#;

    async fn env(pool: &PgPool, toolchain: &str, packages: &str, kernels: &str, age_days: i32) {
        sqlx::query(
            "insert into environments (id, toolchain, packages, kernels, kernel_profile, created_at)
             values ($1, $2, $3::jsonb, $4::jsonb, 'p', now() - make_interval(days => $5))",
        )
        .bind(format!("{toolchain}-{packages}-{age_days}"))
        .bind(toolchain)
        .bind(packages)
        .bind(kernels)
        .bind(age_days)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn account(pool: &PgPool, age_days: i32) -> Uuid {
        sqlx::query_scalar(
            "insert into identities (kind, handle, display_name, created_at)
             values ('person', $1, 'a', now() - make_interval(days => $2)) returning id",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(age_days)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    async fn ask(pool: &PgPool, toolchain: &str, accounts: usize, age_days: i32) {
        for _ in 0..accounts {
            let a = account(pool, age_days).await;
            record_demand(pool, toolchain, Some(a), "native")
                .await
                .unwrap();
        }
    }

    fn find<'a>(l: &'a [Toolchain], v: &str) -> &'a Toolchain {
        l.iter()
            .find(|t| t.version == v)
            .unwrap_or_else(|| panic!("{v} missing"))
    }

    #[tokio::test]
    async fn served_toolchain_lists_counted_and_advisory_kernels() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        env(&pool, "leanprover/lean4:v4.33.1", "{}", KERNELS, 1).await;
        let l = list(&pool).await.unwrap();
        let t = find(&l, "v4.33.1");
        assert_eq!(t.state, State::Serving);
        assert_eq!(t.kernels.len(), 3);
        assert_eq!(t.kernels.iter().filter(|k| k.counts).count(), 2);
        assert!(
            t.kernels
                .iter()
                .find(|k| k.name == "lean-4.33.1")
                .unwrap()
                .own
        );
        let json = serde_json::to_string(&l).unwrap();
        assert!(!json.contains("argv") && !json.contains("/opt/"), "{json}");
    }

    #[tokio::test]
    async fn library_environment_does_not_replace_the_core_kernels() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        env(&pool, "leanprover/lean4:v4.33.1", "{}", KERNELS, 5).await;
        env(
            &pool,
            "leanprover/lean4:v4.33.1",
            r#"{"mathlib":"abc"}"#,
            "[]",
            1,
        )
        .await;
        let l = list(&pool).await.unwrap();
        assert_eq!(find(&l, "v4.33.1").kernels.len(), 3);
    }

    #[tokio::test]
    async fn three_accounts_make_a_toolchain_wanted() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4:v4.99.0", 3, 30).await;
        let t = find(&list(&pool).await.unwrap(), "v4.99.0").clone();
        assert_eq!(
            (t.state, t.accounts_asking, t.accounts_needed),
            (State::Onboarding, 3, 0)
        );
    }

    #[tokio::test]
    async fn two_accounts_need_one_more() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4:v4.99.0", 2, 30).await;
        let t = find(&list(&pool).await.unwrap(), "v4.99.0").clone();
        assert_eq!(
            (t.state, t.accounts_asking, t.accounts_needed),
            (State::Requested, 2, 1)
        );
    }

    #[tokio::test]
    async fn an_account_younger_than_seven_days_does_not_count() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4:v4.99.0", 2, 30).await;
        ask(&pool, "leanprover/lean4:v4.99.0", 1, 2).await;
        let t = find(&list(&pool).await.unwrap(), "v4.99.0").clone();
        assert_eq!((t.state, t.accounts_asking), (State::Requested, 2));
    }

    #[tokio::test]
    async fn a_release_asked_for_only_by_young_or_anonymous_accounts_is_not_listed() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4:v4.99.0", 3, 2).await;
        record_demand(&pool, "leanprover/lean4:v4.98.0", None, "native")
            .await
            .unwrap();
        ask(&pool, "leanprover/lean4:v4.97.0", 1, 30).await;
        let l = list(&pool).await.unwrap();
        let versions: Vec<_> = l.iter().map(|t| t.version.as_str()).collect();
        assert_eq!(versions, ["v4.97.0"]);
        assert_eq!((l[0].state, l[0].accounts_needed), (State::Requested, 2));
    }

    #[tokio::test]
    async fn requested_rows_are_capped_by_accounts_then_latest_ask() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        for i in 0..MAX_REQUESTED + 3 {
            ask(&pool, &format!("leanprover/lean4:v4.{}.0", 100 + i), 1, 30).await;
        }
        ask(&pool, "leanprover/lean4:v5.0.0", 2, 30).await;
        // The oldest one-account row gets the newest ask.
        sqlx::query(
            "update toolchain_demand set at = now() + interval '1 minute'
             where toolchain = 'leanprover/lean4:v4.100.0'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let l = list(&pool).await.unwrap();
        assert_eq!(l.len(), MAX_REQUESTED);
        assert!(l.iter().all(|t| t.state == State::Requested));
        assert_eq!(l[0].version, "v5.0.0");
        assert_eq!(l[1].version, "v4.100.0");
    }

    #[tokio::test]
    async fn listed_and_last_run_come_from_the_refreshed_view() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        env(&pool, "leanprover/lean4:v4.33.1", "{}", "[]", 1).await;
        let source = "s".to_string();
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'repository')")
            .execute(&pool)
            .await
            .unwrap();
        let project: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ('p', $1, 'p') returning id",
        )
        .bind(&source)
        .fetch_one(&pool)
        .await
        .unwrap();
        let env_id = "leanprover/lean4:v4.33.1-{}-1";
        let build: Uuid = sqlx::query_scalar(
            "insert into builds (project_id, commit, environment_id, toolchain)
             values ($1, 'c', $2, 't') returning id",
        )
        .bind(project)
        .bind(env_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        let v: Uuid = sqlx::query_scalar(
            "insert into verifications (build_id, environment_id, verifier_version, started_at,
                                        finished_at, result, attestation, attestation_sha256)
             values ($1, $2, 'v', now(), now(), 'pass', '{}', 'x') returning id",
        )
        .bind(build)
        .bind(None::<String>) // the build names the environment
        .fetch_one(&pool)
        .await
        .unwrap();
        for (i, status) in ["verified", "conditional", "failed"].iter().enumerate() {
            sqlx::query(
                "insert into theorems (project_id, name, slug, status, latest_verification_id)
                 values ($1, $2, $2, $3, $4)",
            )
            .bind(project)
            .bind(format!("n{i}"))
            .bind(status)
            .bind(v)
            .execute(&pool)
            .await
            .unwrap();
        }
        assert_eq!(find(&list(&pool).await.unwrap(), "v4.33.1").listed, 0);
        crate::read::stats::refresh(&pool).await.unwrap();
        let t = find(&list(&pool).await.unwrap(), "v4.33.1").clone();
        assert_eq!(t.listed, 2);
        assert!(t.last_run.is_some());
    }

    #[tokio::test]
    async fn a_nightly_is_unsupported_with_its_reason() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4-nightly:nightly-2026-01-01", 4, 30).await;
        let l = list(&pool).await.unwrap();
        let t = l.iter().find(|t| t.state == State::Unsupported).unwrap();
        assert_eq!(
            t.reason.as_deref(),
            Some("nightly toolchains are not served")
        );
    }

    #[tokio::test]
    async fn a_fresh_accounts_nightly_is_not_listed() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4-nightly:nightly-2026-02-02", 3, 1).await;
        record_demand(&pool, "someone/lean4:anything", None, "native")
            .await
            .unwrap();
        assert!(list(&pool).await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn an_unsupported_ask_older_than_the_window_is_not_listed() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        ask(&pool, "leanprover/lean4:nightly-2020-01-01", 1, 400).await;
        sqlx::query("update toolchain_demand set at = now() - interval '181 days'")
            .execute(&pool)
            .await
            .unwrap();
        ask(&pool, "leanprover/lean4:nightly-2026-01-01", 1, 30).await;
        let l = list(&pool).await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].toolchain, "leanprover/lean4:nightly-2026-01-01");
    }

    #[tokio::test]
    async fn unsupported_rows_are_capped_by_accounts() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        for i in 0..25 {
            ask(&pool, &format!("someone/lean4:junk-{i:02}"), 1, 30).await;
        }
        ask(&pool, "someone/lean4:junk-popular", 2, 30).await;
        let l = list(&pool).await.unwrap();
        assert_eq!(l.len(), MAX_UNSUPPORTED);
        assert_eq!(l[0].toolchain, "someone/lean4:junk-popular");
    }

    #[tokio::test]
    async fn a_served_toolchain_without_runs_or_asks_is_dormant() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        env(&pool, "leanprover/lean4:v4.10.0", "{}", "[]", 400).await;
        env(&pool, "leanprover/lean4:v4.11.0", "{}", "[]", 10).await;
        let l = list(&pool).await.unwrap();
        assert_eq!(find(&l, "v4.10.0").state, State::Dormant);
        assert_eq!(find(&l, "v4.11.0").state, State::Serving);
    }

    #[tokio::test]
    async fn sorts_by_version_not_text() {
        let Some(pool) = testdb::pool().await else {
            return;
        };
        for v in ["v4.10.0", "v4.9.0", "v4.37.0-rc1", "v4.37.0"] {
            env(&pool, &format!("leanprover/lean4:{v}"), "{}", "[]", 1).await;
        }
        let order: Vec<_> = list(&pool)
            .await
            .unwrap()
            .into_iter()
            .map(|t| t.version)
            .collect();
        assert_eq!(order, ["v4.37.0", "v4.37.0-rc1", "v4.10.0", "v4.9.0"]);
    }
}
