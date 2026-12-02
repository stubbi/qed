//! DOIs (ADR 0002, docs/dois.md) and model reviews (ADR 0001, docs/reviews.md). Each is off until
//! its switch is set (`QED_DOI_ENABLED`, `QED_REVIEWS_ENABLED`). Neither touches a verdict: both
//! read the registry through the ports below and write only their own tables.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use qed_doi::{
    DataCite, DoiError, DoiService, DoiSettings, EntryKind, EntryRecord, EntryRef, EntrySource,
    EntryStatus, PgDoiStore, Work,
};
use qed_review::{
    Definition, InputSource, PgReviewStore, Prose, ProseKind, ReviewError, ReviewInputs,
    ReviewService, ReviewSettings, Subject,
};
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// The axioms that count as proved; any other makes an entry conditional.
const STANDARD_AXIOMS: [&str; 3] = ["propext", "Classical.choice", "Quot.sound"];

/// How many entries one sweep reserves DOIs for.
const RESERVE_BATCH: i64 = 1000;

/// The trust services this worker runs, as configured.
pub struct Trust {
    pub dois: Option<DoiService>,
    pub reviews: Option<ReviewService>,
}

impl Trust {
    /// Both services from the environment; each is `None` while its switch is off.
    pub fn from_env(pool: &PgPool) -> anyhow::Result<Trust> {
        let lookup = |k: &str| std::env::var(k).ok();
        let dois = match DoiSettings::from_lookup(lookup).map_err(|e| anyhow::anyhow!("{e}"))? {
            Some(s) => Some(DoiService::new(
                Arc::new(PgDoiStore::new(pool.clone())),
                Arc::new(DataCite::new(s.datacite).map_err(|e| anyhow::anyhow!("{e}"))?),
                s.service,
            )),
            None => None,
        };
        let reviews =
            match ReviewSettings::from_lookup(lookup).map_err(|e| anyhow::anyhow!("{e}"))? {
                Some(s) => Some(
                    ReviewService::new(
                        Arc::new(PgReviewStore::new(pool.clone())),
                        s.providers().map_err(|e| anyhow::anyhow!("{e}"))?,
                        s.prices.clone(),
                        s.service.clone(),
                    )
                    .map_err(|e| anyhow::anyhow!("{e}"))?,
                ),
                None => None,
            };
        Ok(Trust { dois, reviews })
    }

    pub fn any(&self) -> bool {
        self.dois.is_some() || self.reviews.is_some()
    }
}

/// Reserve DOIs every minute for verified entries that have none, then register what is due;
/// run due reviews every five minutes.
pub async fn trust_loop(pool: PgPool, trust: Arc<Trust>, stop: tokio::sync::watch::Receiver<bool>) {
    let registry = Registry { pool: pool.clone() };
    let mut last_reviews: Option<std::time::Instant> = None;
    loop {
        if *stop.borrow() {
            break;
        }
        let now = Utc::now();
        if let Some(dois) = &trust.dois {
            match reserve_due(&pool, dois, now).await {
                Ok(0) => {}
                Ok(n) => tracing::info!(reserved = n, "dois reserved"),
                Err(e) => tracing::warn!(error = %format!("{e:#}"), "reserving dois failed"),
            }
            match dois.register_due(&registry, now).await {
                Ok(r) if r.claimed > 0 => tracing::info!(
                    claimed = r.claimed,
                    registered = r.registered.len(),
                    retrying = r.retrying.len(),
                    failed = r.failed.len(),
                    "doi batch"
                ),
                Ok(_) => {}
                Err(e) => tracing::error!(code = e.code(), error = %e, "doi batch stopped"),
            }
        }
        if let Some(reviews) = &trust.reviews
            && last_reviews.is_none_or(|t| t.elapsed() >= Duration::from_secs(300))
        {
            last_reviews = Some(std::time::Instant::now());
            match reviews.run_due(&registry, now).await {
                Ok(r) if r.claimed > 0 => tracing::info!(
                    claimed = r.claimed,
                    reviewed = r.reviewed.len(),
                    waiting_budget = r.waiting_budget.len(),
                    failed = r.failed.len(),
                    spent_micro_usd = r.spent_micro_usd,
                    "review batch"
                ),
                Ok(_) => {}
                Err(e) => tracing::error!(code = e.code(), error = %e, "review batch stopped"),
            }
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

/// Reserve a DOI for up to [`RESERVE_BATCH`] public verified or conditional theorems, and as many
/// project versions with a passing run, that have none yet. `reserve` is idempotent, so this also
/// covers entries verified while DOIs were off and a worker that stopped in between.
pub async fn reserve_due(
    pool: &PgPool,
    dois: &DoiService,
    now: DateTime<Utc>,
) -> anyhow::Result<usize> {
    let theorems = sqlx::query(
        "select t.id, t.status, t.statement_sha256 from theorems t
         join projects p on p.id = t.project_id and p.visibility = 'public'
         where t.status in ('verified', 'conditional') and t.visibility = 'public'
           and t.statement_sha256 is not null
           and not exists (select 1 from dois d where d.entry_kind = 'theorem' and d.entry_id = t.id
                                                    and d.subject = t.statement_sha256)
         limit $1",
    )
    .bind(RESERVE_BATCH)
    .fetch_all(pool)
    .await?;
    let versions = sqlx::query(
        "select distinct b.project_id, b.commit from builds b
         join projects p on p.id = b.project_id and p.visibility = 'public'
         join verifications v on v.build_id = b.id and v.result = 'pass' and v.runner = 'qed'
                             and v.visibility = 'public'
         where b.visibility = 'public'
           and not exists (select 1 from dois d where d.entry_kind = 'project_version'
                                                    and d.entry_id = b.project_id and d.subject = b.commit)
         limit $1",
    )
    .bind(RESERVE_BATCH)
    .fetch_all(pool)
    .await?;
    let mut n = 0;
    for r in theorems {
        let status: String = r.try_get("status")?;
        let entry = EntryRef {
            kind: EntryKind::Theorem,
            id: r.try_get("id")?,
            subject: r.try_get("statement_sha256")?,
        };
        let status = EntryStatus::parse(&status).unwrap_or(EntryStatus::Pending);
        dois.reserve(&entry, status, now)
            .await
            .map_err(|e| anyhow::anyhow!("{entry}: {e}"))?;
        n += 1;
    }
    for r in versions {
        let entry = EntryRef {
            kind: EntryKind::ProjectVersion,
            id: r.try_get("project_id")?,
            subject: r.try_get("commit")?,
        };
        dois.reserve(&entry, EntryStatus::Verified, now)
            .await
            .map_err(|e| anyhow::anyhow!("{entry}: {e}"))?;
        n += 1;
    }
    Ok(n)
}

/// Queue model reviews of one theorem with every configured provider. Which theorems are
/// reviewed is policy (ADR 0001): the main results of a project, never Mathlib's own.
pub async fn request_review(
    pool: &PgPool,
    reviews: &ReviewService,
    project: &str,
    name: &str,
) -> anyhow::Result<usize> {
    let row = sqlx::query(
        "select t.id, t.statement_sha256 from theorems t join projects p on p.id = t.project_id
         where p.slug = $1 and t.name = $2 and t.status in ('verified', 'conditional')
           and t.visibility = 'public' and t.statement_sha256 is not null",
    )
    .bind(project)
    .bind(name)
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| anyhow::anyhow!("no listed theorem {name} in {project}"))?;
    let subject = Subject {
        theorem_id: row.try_get("id")?,
        statement_sha256: row.try_get("statement_sha256")?,
    };
    let rows = reviews
        .request(&subject, Utc::now())
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(rows.len())
}

/// The registry as the trust services read it.
pub struct Registry {
    pub pool: PgPool,
}

fn url_at_commit(repo: &str, commit: &str) -> String {
    format!(
        "{}/tree/{commit}",
        repo.trim_end_matches('/').trim_end_matches(".git")
    )
}

fn store_err(e: sqlx::Error) -> DoiError {
    DoiError::Store(e.to_string())
}

#[async_trait]
impl EntrySource for Registry {
    async fn describe(&self, entry: &EntryRef) -> Result<Option<EntryRecord>, DoiError> {
        match entry.kind {
            EntryKind::Theorem => {
                let Some(r) = sqlx::query(
                    "select t.status, t.name, t.fields, t.first_verified_at, p.name as project,
                            coalesce(p.repo_url, c.payload->'upstream'->>'repo', c.payload->>'repo') as repo,
                            coalesce(b.commit, c.payload->'upstream'->>'commit', c.payload->>'commit') as commit,
                            d.type_text, d.axioms
                     from theorems t
                     join projects p on p.id = t.project_id and p.visibility = 'public'
                     left join declarations d on d.id = t.latest_declaration_id
                     left join verifications v on v.id = t.latest_verification_id
                     left join builds b on b.id = v.build_id
                     left join candidates c on c.id = v.candidate_id
                     where t.id = $1 and t.statement_sha256 = $2 and t.visibility = 'public'",
                )
                .bind(entry.id)
                .bind(&entry.subject)
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?
                else {
                    return Ok(None);
                };
                let get = |c: &str| -> Result<Option<String>, DoiError> {
                    r.try_get::<Option<String>, _>(c).map_err(store_err)
                };
                let status: String = r.try_get("status").map_err(store_err)?;
                let name: String = r.try_get("name").map_err(store_err)?;
                let first: Option<DateTime<Utc>> =
                    r.try_get("first_verified_at").map_err(store_err)?;
                let axioms: Option<Vec<String>> = r.try_get("axioms").map_err(store_err)?;
                let commit = get("commit")?.unwrap_or_default();
                let repo = get("repo")?.unwrap_or_default();
                let part_of: Option<String> = sqlx::query_scalar(
                    "select d.doi from dois d join theorems t on t.project_id = d.entry_id
                     where t.id = $1 and d.entry_kind = 'project_version' and d.subject = $2
                       and d.state = 'registered'",
                )
                .bind(entry.id)
                .bind(&commit)
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?;
                Ok(Some(EntryRecord {
                    status: EntryStatus::parse(&status).unwrap_or(EntryStatus::Pending),
                    statement: get("type_text")?.map(|t| format!("theorem {name} : {t}")),
                    extra_axioms: axioms
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|a| !STANDARD_AXIOMS.contains(&a.as_str()))
                        .collect(),
                    work: Work {
                        name: get("project")?.unwrap_or_default(),
                        url_at_commit: url_at_commit(&repo, &commit),
                        commit,
                        authors: vec![],
                    },
                    first_verified: first.unwrap_or_else(Utc::now).date_naive(),
                    fields: r.try_get("fields").map_err(store_err)?,
                    papers: vec![],
                    references: vec![],
                    part_of,
                    formalized_by: None,
                    name,
                }))
            }
            EntryKind::ProjectVersion => {
                let Some(r) = sqlx::query(
                    "select p.name, p.repo_url, p.fields, min(v.finished_at) as first
                     from projects p
                     join builds b on b.project_id = p.id and b.commit = $2 and b.visibility = 'public'
                     join verifications v on v.build_id = b.id and v.result = 'pass' and v.runner = 'qed'
                                         and v.visibility = 'public'
                     where p.id = $1 and p.visibility = 'public'
                     group by p.id",
                )
                .bind(entry.id)
                .bind(&entry.subject)
                .fetch_optional(&self.pool)
                .await
                .map_err(store_err)?
                else {
                    return Ok(None);
                };
                let name: String = r.try_get("name").map_err(store_err)?;
                let repo: Option<String> = r.try_get("repo_url").map_err(store_err)?;
                let first: Option<DateTime<Utc>> = r.try_get("first").map_err(store_err)?;
                Ok(Some(EntryRecord {
                    status: EntryStatus::Verified,
                    statement: None,
                    extra_axioms: vec![],
                    work: Work {
                        name: name.clone(),
                        url_at_commit: url_at_commit(&repo.unwrap_or_default(), &entry.subject),
                        commit: entry.subject.clone(),
                        authors: vec![],
                    },
                    first_verified: first.unwrap_or_else(Utc::now).date_naive(),
                    fields: r.try_get("fields").map_err(store_err)?,
                    papers: vec![],
                    references: vec![],
                    part_of: None,
                    formalized_by: None,
                    name,
                }))
            }
        }
    }
}

fn review_store_err(e: sqlx::Error) -> ReviewError {
    ReviewError::Store(e.to_string())
}

#[async_trait]
impl InputSource for Registry {
    /// The statement QED checked, the definitions of the same run it uses (the project's own,
    /// outside Mathlib) with their types, and the docstring as the authors' prose. Definition
    /// bodies, notation, READMEs and papers are not recorded yet, so a review sees less than ADR
    /// 0001 asks for.
    async fn inputs(&self, subject: &Subject) -> Result<Option<ReviewInputs>, ReviewError> {
        let Some(r) = sqlx::query(
            "select t.name, d.type_text, d.docstring, d.uses, d.verification_id
             from theorems t
             join projects p on p.id = t.project_id and p.visibility = 'public'
             join declarations d on d.id = t.latest_declaration_id
             where t.id = $1 and t.statement_sha256 = $2 and t.visibility = 'public'",
        )
        .bind(subject.theorem_id)
        .bind(&subject.statement_sha256)
        .fetch_optional(&self.pool)
        .await
        .map_err(review_store_err)?
        else {
            return Ok(None);
        };
        let name: String = r.try_get("name").map_err(review_store_err)?;
        let type_text: String = r.try_get("type_text").map_err(review_store_err)?;
        let docstring: Option<String> = r.try_get("docstring").map_err(review_store_err)?;
        let uses: Vec<String> = r.try_get("uses").map_err(review_store_err)?;
        let verification: Uuid = r.try_get("verification_id").map_err(review_store_err)?;
        let definitions = sqlx::query(
            "select name, kind, type_text from declarations
             where verification_id = $1 and name = any($2) and kind not in ('theorem', 'lemma')
             order by name",
        )
        .bind(verification)
        .bind(&uses)
        .fetch_all(&self.pool)
        .await
        .map_err(review_store_err)?
        .iter()
        .map(|d| {
            let n: String = d.try_get("name").map_err(review_store_err)?;
            let k: String = d.try_get("kind").map_err(review_store_err)?;
            let t: String = d.try_get("type_text").map_err(review_store_err)?;
            Ok(Definition {
                source: format!("{k} {n} : {t}"),
                name: n,
            })
        })
        .collect::<Result<Vec<_>, ReviewError>>()?;
        let prose = docstring
            .filter(|d| !d.trim().is_empty())
            .map(|text| Prose {
                kind: ProseKind::Docstring,
                locator: name.clone(),
                text,
            })
            .into_iter()
            .collect();
        Ok(Some(ReviewInputs {
            statement: format!("theorem {name} : {type_text}"),
            definitions,
            notation: vec![],
            prose,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_services_are_off_by_default() {
        assert!(
            DoiSettings::from_lookup(|_| None)
                .map_err(|e| e.to_string())
                .unwrap()
                .is_none()
        );
        assert!(
            ReviewSettings::from_lookup(|_| None)
                .map_err(|e| e.to_string())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn links_the_source_at_the_commit() {
        assert_eq!(
            url_at_commit("https://github.com/o/r.git", "abc"),
            "https://github.com/o/r/tree/abc"
        );
    }
}
