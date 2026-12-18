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

/// Count one ask for `toolchain`. The same account asking again through the same entry point
/// moves `at` and adds nothing. `via` is `native`, `batch` or `learn`. The string is stored
/// trimmed; an empty or oversized one is not demand and is ignored.
pub async fn record_demand<'e>(
    ex: impl PgExecutor<'e>,
    toolchain: &str,
    account: Option<Uuid>,
    via: &str,
) -> sqlx::Result<()> {
    let toolchain = toolchain.trim();
    if toolchain.is_empty() || toolchain.len() > 200 {
        return Ok(());
    }
    sqlx::query(
        "insert into toolchain_demand (toolchain, account_id, via) values ($1, $2, $3)
         on conflict (toolchain, account_id, via) do update set at = clock_timestamp()",
    )
    .bind(toolchain)
    .bind(account)
    .bind(via)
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
