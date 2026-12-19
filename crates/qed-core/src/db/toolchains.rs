//! Demand for Lean toolchains (ADR 0052, decision 2): what people asked for, including what QED
//! does not serve, so the toolchains page can show it.

use sqlx::PgExecutor;
use uuid::Uuid;

/// What a requested toolchain string is, judged by its form alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolchainKind {
    /// `leanprover/lean4:vX.Y.Z`
    Release,
    /// `leanprover/lean4:vX.Y.Z-rcN`
    Candidate,
    /// Not a release QED would ever serve, with the reason to show.
    Unsupported(&'static str),
}

/// The trimmed toolchain string and its kind. Whether QED serves it now is a separate question
/// that only the registered environments answer.
pub fn classify(toolchain: &str) -> (String, ToolchainKind) {
    let trimmed = toolchain.trim().to_string();
    let kind = match trimmed.strip_prefix("leanprover/lean4:") {
        Some(tag) if is_release(tag) => ToolchainKind::Release,
        Some(tag)
            if tag
                .split_once("-rc")
                .is_some_and(|(v, n)| is_release(v) && is_number(n)) =>
        {
            ToolchainKind::Candidate
        }
        _ if trimmed.contains("nightly") => {
            ToolchainKind::Unsupported("nightly toolchains are not served")
        }
        _ => ToolchainKind::Unsupported("only leanprover/lean4 releases are served"),
    };
    (trimmed, kind)
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `vX.Y.Z` with decimal parts.
fn is_release(tag: &str) -> bool {
    let Some(v) = tag.strip_prefix('v') else {
        return false;
    };
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| is_number(p))
}

/// The longest string recorded as demand.
pub const MAX_TOOLCHAIN_LEN: usize = 100;
/// The most distinct toolchain strings one account adds within the window of the page
/// (`read::toolchains::WINDOW_DAYS`). Past it, further strings are not recorded.
pub const MAX_STRINGS_PER_ACCOUNT: i64 = 20;

/// Whether a string has the shape of a toolchain: `owner/repo:tag`, or a bare release or
/// release-candidate tag, at most [`MAX_TOOLCHAIN_LEN`] characters. Free text does not, so it
/// never reaches the public page.
pub fn has_toolchain_shape(toolchain: &str) -> bool {
    static SHAPE: std::sync::LazyLock<Option<regex::Regex>> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"^(?:[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+:[A-Za-z0-9_.+-]+|v?[0-9]+\.[0-9]+\.[0-9]+(?:-rc[0-9]+)?)$",
        )
        .ok()
    });
    toolchain.len() <= MAX_TOOLCHAIN_LEN && SHAPE.as_ref().is_some_and(|re| re.is_match(toolchain))
}

/// Count one ask for `toolchain`. The same account asking again through the same entry point
/// moves `at` and adds nothing. `via` is `native`, `batch` or `learn`. The string is stored
/// trimmed. One without a toolchain's shape is not demand and is ignored, as is a new string
/// from an account that already added [`MAX_STRINGS_PER_ACCOUNT`] within the window.
pub async fn record_demand<'e>(
    ex: impl PgExecutor<'e>,
    toolchain: &str,
    account: Option<Uuid>,
    via: &str,
) -> sqlx::Result<()> {
    let toolchain = toolchain.trim();
    if !has_toolchain_shape(toolchain) {
        return Ok(());
    }
    // The cap counts the account's other strings, so asking again for one it has is never
    // refused.
    sqlx::query(
        "insert into toolchain_demand (toolchain, account_id, via)
         select $1, $2, $3
         where (select count(distinct toolchain) from toolchain_demand
                where account_id is not distinct from $2 and toolchain <> $1
                  and at > now() - make_interval(days => $5)) < $4
         on conflict (toolchain, account_id, via) do update set at = clock_timestamp()",
    )
    .bind(toolchain)
    .bind(account)
    .bind(via)
    .bind(MAX_STRINGS_PER_ACCOUNT)
    .bind(crate::read::toolchains::WINDOW_DAYS as i32)
    .execute(ex)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::testdb;

    #[test]
    fn classify_accepts_releases_and_candidates() {
        assert_eq!(
            classify(" leanprover/lean4:v4.21.0\n"),
            ("leanprover/lean4:v4.21.0".into(), ToolchainKind::Release)
        );
        assert_eq!(
            classify("leanprover/lean4:v4.22.0-rc3").1,
            ToolchainKind::Candidate
        );
    }

    #[test]
    fn classify_refuses_nightlies_and_forks() {
        for (s, why) in [
            (
                "leanprover/lean4-nightly:nightly-2026-01-01",
                "nightly toolchains are not served",
            ),
            (
                "leanprover/lean4:nightly-2026-01-01",
                "nightly toolchains are not served",
            ),
            (
                "someone/lean4:v4.21.0",
                "only leanprover/lean4 releases are served",
            ),
            (
                "leanprover/lean4:v4.21",
                "only leanprover/lean4 releases are served",
            ),
            (
                "leanprover/lean4:v4.21.0-rc",
                "only leanprover/lean4 releases are served",
            ),
            (
                "leanprover/lean4:stable",
                "only leanprover/lean4 releases are served",
            ),
            ("", "only leanprover/lean4 releases are served"),
        ] {
            assert_eq!(classify(s).1, ToolchainKind::Unsupported(why), "{s:?}");
        }
    }

    #[test]
    fn only_toolchain_shaped_strings_are_demand() {
        for ok in [
            "leanprover/lean4:v4.21.0",
            "leanprover/lean4-nightly:nightly-2026-01-01",
            "myorg/lean4:custom+1",
            "v4.21.0",
            "4.22.0-rc3",
        ] {
            assert!(has_toolchain_shape(ok), "{ok:?}");
        }
        let long = format!("a/b:{}", "x".repeat(97));
        for bad in [
            "",
            "buy cheap pills at example.com",
            "leanprover/lean4:v4.21.0 <script>",
            "lean4:v4.21.0",
            "a/b/c:v1",
            "v4.21",
            "v4.21.0-beta",
            "a/b:v1\n",
            long.as_str(),
        ] {
            assert!(!has_toolchain_shape(bad), "{bad:?}");
        }
        assert!(has_toolchain_shape(&format!("a/b:{}", "x".repeat(96))));
    }

    async fn asker(pool: &sqlx::PgPool, handle: &str) -> Uuid {
        sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('person', $1, $1) returning id",
        )
        .bind(handle)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn free_text_is_not_recorded() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let account = asker(&pool, "texter").await;
        record_demand(
            &pool,
            "visit example.com for prizes",
            Some(account),
            "native",
        )
        .await
        .unwrap();
        let n: i64 = sqlx::query_scalar("select count(*) from toolchain_demand")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 0);
    }

    #[tokio::test]
    async fn an_account_adds_at_most_twenty_strings() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let account = asker(&pool, "flooder").await;
        for i in 0..25 {
            record_demand(&pool, &format!("o/r:v{i}"), Some(account), "native")
                .await
                .unwrap();
        }
        let count = || async {
            sqlx::query_scalar::<_, i64>(
                "select count(distinct toolchain) from toolchain_demand where account_id = $1",
            )
            .bind(account)
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        assert_eq!(count().await, MAX_STRINGS_PER_ACCOUNT);
        // Asking again for a string it has still moves `at`, and through another entry point too.
        record_demand(&pool, "o/r:v3", Some(account), "batch")
            .await
            .unwrap();
        let rows: i64 = sqlx::query_scalar(
            "select count(*) from toolchain_demand where account_id = $1 and toolchain = 'o/r:v3'",
        )
        .bind(account)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(rows, 2);
        // Strings older than the window do not count toward the cap.
        sqlx::query(
            "update toolchain_demand set at = now() - interval '181 days' where account_id = $1",
        )
        .bind(account)
        .execute(&pool)
        .await
        .unwrap();
        record_demand(&pool, "o/r:v24", Some(account), "native")
            .await
            .unwrap();
        assert_eq!(count().await, MAX_STRINGS_PER_ACCOUNT + 1);
        // Another account is not capped by this one.
        let other = asker(&pool, "other").await;
        record_demand(&pool, "o/r:v99", Some(other), "native")
            .await
            .unwrap();
        let n: i64 =
            sqlx::query_scalar("select count(*) from toolchain_demand where account_id = $1")
                .bind(other)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(n, 1);
    }

    #[tokio::test]
    async fn demand_counts_an_account_once() {
        let Some(pool) = testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        let account: Uuid = sqlx::query_scalar(
            "insert into identities (kind, handle, display_name) values ('person', 'asker', 'asker') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let t = "leanprover/lean4-nightly:nightly-2026-01-01";
        record_demand(&pool, &format!(" {t} "), Some(account), "native")
            .await
            .unwrap();
        let first: chrono::DateTime<chrono::Utc> =
            sqlx::query_scalar("select at from toolchain_demand")
                .fetch_one(&pool)
                .await
                .unwrap();
        record_demand(&pool, t, Some(account), "native")
            .await
            .unwrap();
        let (n, name, second): (i64, String, chrono::DateTime<chrono::Utc>) =
            sqlx::query_as("select count(*), min(toolchain), min(at) from toolchain_demand")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!((n, name.as_str()), (1, t));
        assert!(second > first);
        // Another entry point, and an anonymous ask counted once, are separate rows.
        record_demand(&pool, t, Some(account), "batch")
            .await
            .unwrap();
        record_demand(&pool, t, None, "learn").await.unwrap();
        record_demand(&pool, t, None, "learn").await.unwrap();
        let n: i64 = sqlx::query_scalar("select count(*) from toolchain_demand")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(n, 3);
    }
}
