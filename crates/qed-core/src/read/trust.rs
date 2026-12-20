//! The DOI of a record and model reviews of its statement, for display. Neither is part of a
//! verdict: a review is an opinion shown beside the status (ADR 0001), and a DOI names the record
//! (ADR 0002). The worker's trust services write these tables; nothing here writes.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

/// The registered DOI of a theorem at its current statement.
pub async fn theorem_doi(
    pool: &PgPool,
    theorem: Uuid,
    statement_sha256: &str,
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select doi from dois where entry_kind = 'theorem' and entry_id = $1 and subject = $2
           and state = 'registered'",
    )
    .bind(theorem)
    .bind(statement_sha256)
    .fetch_optional(pool)
    .await
}

/// A passing QED run of a public build that a project-version DOI can rest on, as a condition on
/// a `verifications` row named `v`: its counted kernels meet the listing rule, so a declaration
/// with only the standard axioms would list from it as verified
/// (`verifications.kernels_meet_listing_rule`, set when the worker records the run). A run
/// recorded before that column existed has null there and qualifies for nothing: a DOI is
/// permanent, so its version waits for a new run. The condition is the predicate of the index
/// `verifications_listing_build_runs`, which the DOI sweep reads.
pub const LISTING_VERSION_RUN_SQL: &str =
    "(v.result = 'pass' and v.runner = 'qed' and v.visibility = 'public'
      and v.build_id is not null and v.kernels_meet_listing_rule)";

/// The DOI sweep's query of project versions: up to `$1` public project versions, as project and
/// commit, with a run that qualifies ([`LISTING_VERSION_RUN_SQL`]) and no project-version DOI yet.
/// It reads only qualifying runs, along `verifications_listing_build_runs`, so builds whose runs
/// list nothing add no work to it.
pub fn versions_due_doi_sql() -> String {
    format!(
        "select distinct b.project_id, b.commit
         from verifications v
         join builds b on b.id = v.build_id and b.visibility = 'public'
         join projects p on p.id = b.project_id and p.visibility = 'public'
         where {}
           and not exists (select 1 from dois d where d.entry_kind = 'project_version'
                                                    and d.entry_id = b.project_id and d.subject = b.commit)
         limit $1",
        LISTING_VERSION_RUN_SQL
    )
}

/// [`versions_due_doi_sql`] for up to `limit` versions.
pub async fn versions_due_doi(
    pool: &PgPool,
    limit: i64,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    sqlx::query_as(&versions_due_doi_sql())
        .bind(limit)
        .fetch_all(pool)
        .await
}

/// One model's review of a statement: the newest valid answer of each provider, model and
/// prompt version.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct ModelReview {
    pub id: Uuid,
    pub provider: String,
    pub model: String,
    pub model_version: String,
    pub prompt_version: String,
    /// `yes`, `no` or `unclear`: whether the model says the statement appears to match the prose.
    pub faithful: String,
    pub output: serde_json::Value,
    pub completed_at: DateTime<Utc>,
}

impl ModelReview {
    /// The model's one-paragraph summary.
    pub fn summary(&self) -> String {
        self.output
            .get("summary")
            .and_then(|s| s.as_str())
            .unwrap_or_default()
            .to_string()
    }

    /// The words a page uses, never "verified", "checked" or "confirmed" (docs/reviews.md).
    pub fn says(&self) -> &'static str {
        match self.faithful.as_str() {
            "yes" => "the statement appears to match the authors' description",
            "no" => "the statement does not appear to match the authors' description",
            _ => "it cannot tell whether the statement matches the authors' description",
        }
    }
}

/// Valid model reviews of a theorem at its current statement, newest first.
pub async fn model_reviews(
    pool: &PgPool,
    theorem: Uuid,
    statement_sha256: &str,
) -> Result<Vec<ModelReview>, sqlx::Error> {
    sqlx::query_as(
        "select distinct on (provider, model, prompt_version)
                id, provider, model, model_version, prompt_version, faithful, output, completed_at
         from reviews
         where theorem_id = $1 and statement_sha256 = $2 and outcome = 'valid'
         order by provider, model, prompt_version, completed_at desc",
    )
    .bind(theorem)
    .bind(statement_sha256)
    .fetch_all(pool)
    .await
    .map(|mut v: Vec<ModelReview>| {
        v.sort_by_key(|r| std::cmp::Reverse(r.completed_at));
        v
    })
}

/// Whether the reviews agree: `None` with fewer than two providers.
pub fn agree(reviews: &[ModelReview]) -> Option<bool> {
    let providers: std::collections::BTreeSet<&str> =
        reviews.iter().map(|r| r.provider.as_str()).collect();
    if providers.len() < 2 {
        return None;
    }
    Some(reviews.windows(2).all(|w| w[0].faithful == w[1].faithful))
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    /// Builds whose passing runs list nothing cost the DOI sweep no work: it reads neither
    /// `verifications` nor `builds` whole, and its blocks do not grow with them.
    #[tokio::test]
    async fn the_version_sweep_does_not_grow_with_builds_that_list_nothing() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        sqlx::query("insert into sources (id, name, kind) values ('s', 's', 'library')")
            .execute(&pool)
            .await
            .unwrap();
        let project: uuid::Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ('demo', 's', 'demo') returning id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        // `n` builds from `from`, each with one passing run that meets the listing rule or not.
        let seed = |from: i32, n: i32, meets: bool| {
            let pool = pool.clone();
            async move {
                sqlx::query(
                    "with b as (
                         insert into builds (project_id, commit, toolchain)
                         select $1, md5(i::text), 't' from generate_series($2, $2 + $3 - 1) i
                         returning id, commit)
                     insert into verifications (build_id, verifier_version, started_at, finished_at,
                                                result, attestation, attestation_sha256,
                                                kernels_meet_listing_rule)
                     select id, 'v', now(), now(), 'pass', '{}', commit, $4 from b",
                )
                .bind(project)
                .bind(from)
                .bind(n)
                .bind(meets)
                .execute(&pool)
                .await
                .unwrap();
                sqlx::query("analyze builds").execute(&pool).await.unwrap();
                sqlx::query("analyze verifications")
                    .execute(&pool)
                    .await
                    .unwrap();
            }
        };
        let blocks = |pool: sqlx::PgPool| async move {
            let plan: Value = sqlx::query_scalar(&format!(
                "explain (analyze, buffers, format json) {}",
                super::versions_due_doi_sql()
            ))
            .bind(1000_i64)
            .fetch_one(&pool)
            .await
            .unwrap();
            let text = plan.to_string();
            for relation in ["verifications", "builds"] {
                assert!(
                    !text.contains(&format!(
                        r#""Node Type":"Seq Scan","Parallel Aware":false,"Relation Name":"{relation}""#
                    )) && text.contains("verifications_listing_build_runs"),
                    "{plan}"
                );
            }
            let root = &plan[0]["Plan"];
            root["Shared Hit Blocks"].as_u64().unwrap()
                + root["Shared Read Blocks"].as_u64().unwrap()
        };
        seed(0, 1, true).await;
        seed(1, 3000, false).await;
        let before = blocks(pool.clone()).await;
        seed(3001, 3000, false).await;
        let after = blocks(pool.clone()).await;
        eprintln!(
            "version sweep: {before} blocks with 3,000 builds that list nothing, {after} with 6,000"
        );
        assert!(before < 50 && after <= before + 2, "{before} then {after}");
        assert_eq!(
            super::versions_due_doi(&pool, 1000).await.unwrap(),
            [(project, "cfcd208495d565ef66e7dff9f98764da".to_string())]
        );
    }
}
