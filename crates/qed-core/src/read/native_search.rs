//! Ranked search over the frozen theorem results in public, current native releases.

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::search::{MATCH_CAP, SearchKey, all_words, query_terms};

#[derive(FromRow)]
pub struct Proof {
    id: Uuid,
    score: f64,
    pub release_id: Uuid,
    pub name: String,
    pub statement: String,
    pub status: String,
    pub account: String,
    pub project: String,
    pub verified_at: DateTime<Utc>,
}

pub struct Page {
    pub proofs: Vec<Proof>,
    pub next: Option<SearchKey>,
}

pub async fn search(
    pool: &PgPool,
    query: &str,
    status: Option<&str>,
    after: Option<SearchKey>,
    limit: i64,
) -> Result<Page, sqlx::Error> {
    let terms = query_terms(&query.replace('-', " "));
    if terms.is_empty() {
        return Ok(Page {
            proofs: Vec::new(),
            next: None,
        });
    }
    // Exclude withdrawn results before finding the bounded set to rank. Read the displayed
    // statement from the exact frozen release, and fetch details only for the requested page.
    let mut proofs: Vec<Proof> = sqlx::query_as(
        "with terms as (select to_tsquery('simple', $1) as query),
         matches as materialized (
           select i.id, i.release_id, i.ordinal, i.name, i.status,
                  ts_rank(i.document, t.query)::double precision +
                  case when i.name = $2 then 1.0 else 0.0 end as score
           from native_proof_search i
           join native_public_releases r on r.id = i.release_id cross join terms t
           where i.document @@ t.query and not r.withdrawn
             and ($3::text is null or i.status = $3)
           limit $4
         ), page as (
           select * from matches
           where $5::double precision is null or score < $5 or (score = $5 and id > $6)
           order by score desc, id limit $7
         )
         select p.id, p.score, p.release_id, p.name, p.status, r.account, r.project, r.verified_at,
                r.results -> ((p.ordinal - 1)::integer) ->> 'statement' as statement
         from page p join native_public_releases r on r.id = p.release_id
         order by p.score desc, p.id",
    )
    .bind(all_words(&terms))
    .bind(query.trim())
    .bind(status)
    .bind(MATCH_CAP)
    .bind(after.map(|key| key.score))
    .bind(after.map(|key| key.id))
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;
    let more = proofs.len() as i64 > limit;
    proofs.truncate(limit as usize);
    let next = if more {
        proofs.last().map(|proof| SearchKey {
            score: proof.score,
            id: proof.id,
        })
    } else {
        None
    };
    Ok(Page { proofs, next })
}
