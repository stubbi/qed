//! Ranked search over the frozen theorem results in public, current native releases.

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Row};
use uuid::Uuid;

use super::query::Parsed;
use super::search::{MATCH_CAP, SearchKey};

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
    /// The address of the release's project (`crate::address`).
    pub address: String,
    pub verified_at: DateTime<Utc>,
}

pub struct Page {
    pub proofs: Vec<Proof>,
    pub next: Option<SearchKey>,
    pub capped: bool,
}

pub async fn search(
    pool: &PgPool,
    query: &str,
    status: Option<&str>,
    after: Option<SearchKey>,
    limit: i64,
) -> Result<Page, sqlx::Error> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Page {
            proofs: Vec::new(),
            next: None,
            capped: false,
        });
    }
    let parsed = Parsed::parse(&query.replace('-', " "));
    // Use the same eligibility query for both lanes. The name index finds exact matches even
    // for symbolic names or when the word search reaches its cap. Read details from the
    // frozen release only after selecting the page.
    let rows = sqlx::query(
        "with terms as (select to_tsquery('simple', nullif($1, '')) as query),
         eligible as not materialized (
           select i.id, i.release_id, i.ordinal, i.name, i.status, i.document
           from native_proof_search i
           join native_public_releases r on r.id = i.release_id
           where not r.withdrawn and ($3::text is null or i.status = $3)
         ), exact as materialized (
           select id, release_id, ordinal, name, status, 1::double precision as score
           from eligible where md5(name) = md5($2) and name = $2 order by id limit ($4::bigint + 1)
         ), by_words as materialized (
           select e.id from eligible e cross join terms t
           where e.document @@ t.query and e.name <> $2 order by e.id limit ($4 + 1)
         ), matches as (
           (select * from exact order by id limit $4)
           union all
           select w.id, w.release_id, w.ordinal, w.name, w.status,
                  ts_rank(w.document, t.query, 32)::double precision
           from (select id from by_words order by id limit $4) b
           join native_proof_search w on w.id = b.id cross join terms t
         ), page as (
           select * from matches
           where $5::double precision is null or score < $5 or (score = $5 and id > $6)
           order by score desc, id limit $7
         ), summary as (
           select (select count(*) > $4 from exact) or (select count(*) > $4 from by_words) as capped
         )
         select summary.capped, p.id, p.score, p.release_id, p.name, p.status,
                r.account, r.project, pr.address, r.verified_at,
                r.results -> ((p.ordinal - 1)::integer) ->> 'statement' as statement
         from summary left join page p on true
         left join native_public_releases r on r.id = p.release_id
         left join native_releases l on l.id = p.release_id
         left join candidates c on c.id = l.candidate_id
         left join projects pr on pr.id = c.project_id
         order by p.score desc, p.id",
    )
    .bind(parsed.all())
    .bind(query)
    .bind(status)
    .bind(MATCH_CAP)
    .bind(after.map(|key| key.score))
    .bind(after.map(|key| key.id))
    .bind(limit + 1)
    .fetch_all(pool)
    .await?;
    let capped = rows
        .first()
        .map(|row| row.try_get("capped"))
        .transpose()?
        .unwrap_or(false);
    let mut proofs = Vec::with_capacity(rows.len());
    for row in &rows {
        if row.try_get::<Option<Uuid>, _>("id")?.is_some() {
            proofs.push(Proof::from_row(row)?);
        }
    }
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
    Ok(Page {
        proofs,
        next,
        capped,
    })
}
