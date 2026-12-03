//! Theorems: lists, the theorem page, its runs, dependencies, dependents and related statements.

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use sqlx::{Postgres, QueryBuilder};

use super::query::{self, Filters, Strategy};
use super::{LISTED, LISTED_SQL};

/// One row of a theorem list.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremRow {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub title: Option<String>,
    pub status: String,
    pub fields: Vec<String>,
    pub first_verified_at: Option<DateTime<Utc>>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub project_slug: String,
    pub project_name: String,
    pub type_text: Option<String>,
    pub kind: Option<String>,
    pub module: Option<String>,
    pub axioms: Option<Vec<String>>,
    pub kernels: Option<serde_json::Value>,
    pub verification_id: Option<Uuid>,
    /// For a pair: `proof` or `disproof`. A disproof's statement is the negation of the theorem
    /// its name refers to ([`super::is_disproof`]).
    #[sqlx(default)]
    pub polarity: Option<String>,
    /// The name of the declaration Lean checked: for a pair, the solution's theorem.
    #[sqlx(default)]
    pub declaration_name: Option<String>,
    /// When the run behind `status` (`verification_id`) finished.
    #[sqlx(default)]
    pub checked_at: Option<DateTime<Utc>>,
}

pub(crate) const ROW_SELECT: &str = "
    select t.id, t.slug, t.name, t.title, t.status, t.fields, t.first_verified_at, t.last_verified_at,
           p.slug as project_slug, p.name as project_name,
           d.type_text, d.kind, d.module, d.axioms, t.polarity, d.name as declaration_name,
           case when d.kernels is not null and d.kernels <> '{}'::jsonb and d.verification_id = v.id
                then jsonb_build_object('run', v.kernels, 'declaration', d.kernels) else v.kernels end as kernels,
           v.id as verification_id, v.finished_at as checked_at
    from theorems t
    join projects p on p.id = t.project_id and p.visibility = 'public'
    left join declarations d on d.id = t.latest_declaration_id
    left join verifications v on v.id = t.latest_verification_id";

fn listed() -> Vec<String> {
    LISTED.iter().map(|s| s.to_string()).collect()
}

/// Which date a newest-first list sorts by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    /// When QED first verified the theorem: new results first.
    #[default]
    FirstVerified,
    /// When QED last ran the theorem, a re-verification included.
    LastVerified,
}

impl Sort {
    pub fn parse(s: &str) -> Option<Sort> {
        match s {
            "first_verified" => Some(Sort::FirstVerified),
            "last_verified" => Some(Sort::LastVerified),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Sort::FirstVerified => "first_verified",
            Sort::LastVerified => "last_verified",
        }
    }

    fn column(self) -> &'static str {
        match self {
            Sort::FirstVerified => "t.first_verified_at",
            Sort::LastVerified => "t.last_verified_at",
        }
    }
}

/// The sort key of a newest-first list: a page continues after the row with this date and id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecentKey {
    pub at: DateTime<Utc>,
    pub id: Uuid,
}

impl RecentKey {
    /// The key of a row in a list sorted by `sort`, when it has that date. Listed theorems
    /// always have both.
    pub fn of(row: &TheoremRow, sort: Sort) -> Option<RecentKey> {
        let at = match sort {
            Sort::FirstVerified => row.first_verified_at,
            Sort::LastVerified => row.last_verified_at,
        };
        at.map(|at| RecentKey { at, id: row.id })
    }

    /// `<microseconds since 1970>_<uuid>`, for a URL.
    pub fn encode(&self) -> String {
        format!("{}_{}", self.at.timestamp_micros(), self.id)
    }

    pub fn decode(s: &str) -> Option<RecentKey> {
        let (at, id) = s.split_once('_')?;
        Some(RecentKey {
            at: DateTime::from_timestamp_micros(at.parse().ok()?)?,
            id: id.parse().ok()?,
        })
    }
}

/// A page of a list by date, and where to read on when the page ends early.
#[derive(Debug, Clone)]
pub struct DatePage {
    pub rows: Vec<TheoremRow>,
    /// Set when a walk ([`query::Strategy::Walk`]) read its whole stretch and found fewer rows
    /// than asked: the next page starts after this key, the last theorem it read.
    pub resume: Option<RecentKey>,
}

/// Listed theorems newest first by `sort`, narrowed by `filters`, after `after`. Reads the
/// partial indexes of `migrations/0103_web_scale.sql` and `0104_web_first_verified.sql`. With
/// `mentions:` or `axiom:`, as [`query::Strategy`] says: at most [`query::FEW`] matches from the
/// GIN indexes of `3081_statement_constants_fill.sql`, or a walk of at most [`query::WALK_ROWS`]
/// theorems by date that pass the other filters.
pub async fn date_page_of(
    pool: &PgPool,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
) -> Result<DatePage, sqlx::Error> {
    date_page_within(pool, filters, sort, after, limit, query::Bounds::default()).await
}

/// [`date_page_of`] within other [`query::Bounds`].
pub async fn date_page_within(
    pool: &PgPool,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
    bounds: query::Bounds,
) -> Result<DatePage, sqlx::Error> {
    if !filters.reads_declarations() {
        let rows = date_page(pool, filters, sort, after, limit, Strategy::Plain).await?;
        return Ok(DatePage { rows, resume: None });
    }
    if query::few_within(pool, filters, bounds.few).await? {
        let rows = date_page(pool, filters, sort, after, limit, Strategy::Matches).await?;
        return Ok(DatePage { rows, resume: None });
    }
    walk_page(pool, filters, sort, after, limit, bounds.walk).await
}

/// One page of a walk of at most `walk` theorems by date ([`query::Strategy::Walk`]). The walk
/// and, for a short page, where it stopped are read in one snapshot (a repeatable-read, read-only
/// transaction): a run that commits between them cannot move the resume key past rows the walk
/// never read, or back over rows it did.
pub async fn walk_page(
    pool: &PgPool,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
    walk: i64,
) -> Result<DatePage, sqlx::Error> {
    walk_page_then(pool, filters, sort, after, limit, walk, async {}).await
}

/// [`walk_page`], awaiting `between` after the walk and before its end is read. Tests commit
/// changes there.
async fn walk_page_then(
    pool: &PgPool,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
    walk: i64,
    between: impl std::future::Future<Output = ()>,
) -> Result<DatePage, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("set transaction isolation level repeatable read, read only")
        .execute(&mut *tx)
        .await?;
    let rows = date_page(&mut *tx, filters, sort, after, limit, Strategy::Walk(walk)).await?;
    between.await;
    if rows.len() as i64 >= limit {
        tx.commit().await?;
        return Ok(DatePage { rows, resume: None });
    }
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new("");
    filters.push_walk_end(&mut q, sort.column(), after.map(|k| (k.at, k.id)), walk);
    let end: Option<(Option<DateTime<Utc>>, Uuid, i64)> = q
        .build_query_as()
        .persistent(filters.persistent())
        .fetch_optional(&mut *tx)
        .await?;
    tx.commit().await?;
    let resume = match end {
        Some((Some(at), id, walked)) if walked >= walk => Some(RecentKey { at, id }),
        _ => None,
    };
    Ok(DatePage { rows, resume })
}

/// [`date_page_of`] for lists that never filter by `mentions:` or `axiom:` (feeds, fields, the
/// home page): their pages always fill.
pub async fn recent_page(
    pool: &PgPool,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    Ok(date_page_of(pool, filters, sort, after, limit).await?.rows)
}

async fn date_page<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    filters: &Filters,
    sort: Sort,
    after: Option<RecentKey>,
    limit: i64,
    strategy: Strategy,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new("");
    filters.push_date_list(
        &mut q,
        ROW_SELECT,
        sort.column(),
        after.map(|k| (k.at, k.id)),
        limit,
        strategy,
    );
    q.build_query_as()
        .persistent(filters.persistent())
        .fetch_all(exec)
        .await
}

/// The theorems QED verified most recently for the first time.
pub async fn latest(pool: &PgPool, limit: i64) -> Result<Vec<TheoremRow>, sqlx::Error> {
    recent_page(pool, &Filters::default(), Sort::FirstVerified, None, limit).await
}

/// The theorems QED verified most recently for the first time, in one project (by slug) or all
/// (feeds).
pub async fn recent(
    pool: &PgPool,
    project: Option<&str>,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let filters = Filters {
        project: project.map(String::from),
        ..Default::default()
    };
    recent_page(pool, &filters, Sort::FirstVerified, None, limit).await
}

/// What a project's theorem list shows: one namespace or one module, one status, from a name.
#[derive(Debug, Clone, Default)]
pub struct ProjectFilter {
    /// Theorems whose name starts with this namespace and a dot.
    pub namespace: Option<String>,
    /// Theorems whose latest declaration is in exactly this module.
    pub module: Option<String>,
    /// `verified` or `conditional`.
    pub status: Option<String>,
    /// Start at the first name at or after this one ("jump to").
    pub from: Option<String>,
    /// Continue after this name (the last name of the previous page).
    pub after: Option<String>,
}

/// A project's listed theorems by name (byte order), filtered. Reads `web_theorems_project_name`,
/// or `web_declarations_module` for one module.
pub async fn by_project(
    pool: &PgPool,
    project_id: Uuid,
    filter: &ProjectFilter,
    limit: i64,
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "{ROW_SELECT} where t.status in {LISTED_SQL} and t.visibility = 'public' and t.project_id = "
    ));
    q.push_bind(project_id);
    if let Some(s) = &filter.status {
        q.push(" and t.status = ").push_bind(s.clone());
    }
    if let Some(ns) = &filter.namespace {
        q.push(" and t.name collate \"C\" > ")
            .push_bind(format!("{ns}."))
            .push(" and t.name collate \"C\" < ")
            .push_bind(format!("{ns}/"));
    }
    if let Some(m) = &filter.module {
        q.push(" and d.module = ").push_bind(m.clone());
    }
    if let Some(f) = &filter.from {
        q.push(" and t.name collate \"C\" >= ").push_bind(f.clone());
    }
    if let Some(a) = &filter.after {
        q.push(" and t.name collate \"C\" > ").push_bind(a.clone());
    }
    q.push(" order by t.name collate \"C\" limit ")
        .push_bind(limit);
    q.build_query_as().fetch_all(pool).await
}

/// Every listed theorem's slug and date, for sitemaps.
#[derive(Debug, Clone, FromRow)]
pub struct SitemapRow {
    pub id: Uuid,
    pub slug: String,
    pub last_verified_at: Option<DateTime<Utc>>,
}

/// The first id of each sitemap shard of `size` listed theorems, in id order. One index-only
/// scan of `web_theorems_listed_id`; callers cache the result.
pub async fn sitemap_bounds(pool: &PgPool, size: i64) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "select id from (
            select id, row_number() over (order by id) as n from theorems where status in {LISTED_SQL} and visibility = 'public'
         ) x where n % $1 = 1 order by id"
    ))
    .bind(size.max(1))
    .fetch_all(pool)
    .await
}

/// One sitemap shard: listed theorems with ids from `from` up to (not including) `to`, at most
/// `limit` of them. A range scan of `web_theorems_listed_id`.
pub async fn sitemap_shard(
    pool: &PgPool,
    from: Uuid,
    to: Option<Uuid>,
    limit: i64,
) -> Result<Vec<SitemapRow>, sqlx::Error> {
    let mut q: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "select id, slug, last_verified_at from theorems where status in {LISTED_SQL} and visibility = 'public' and id >= "
    ));
    q.push_bind(from);
    if let Some(to) = to {
        q.push(" and id < ").push_bind(to);
    }
    q.push(" order by id limit ").push_bind(limit);
    q.build_query_as().fetch_all(pool).await
}

/// The theorem page: the theorem, its project and source, its latest declaration and run.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremDetail {
    pub id: Uuid,
    pub slug: String,
    pub name: String,
    pub title: Option<String>,
    pub status: String,
    pub fields: Vec<String>,
    pub first_verified_at: Option<DateTime<Utc>>,
    pub last_verified_at: Option<DateTime<Utc>>,
    pub project_id: Uuid,
    pub project_slug: String,
    pub project_name: String,
    pub project_repo_url: Option<String>,
    pub project_homepage: Option<String>,
    pub project_licence: Option<String>,
    pub project_description: Option<String>,
    pub source_id: String,
    pub source_name: String,
    pub source_url: Option<String>,
    pub source_licence: Option<String>,
    pub declaration_id: Option<Uuid>,
    pub kind: Option<String>,
    pub module: Option<String>,
    pub file: Option<String>,
    pub line: Option<i32>,
    pub type_text: Option<String>,
    pub type_sha256: Option<String>,
    pub statement_sha256: Option<String>,
    pub value_sha256: Option<String>,
    pub axioms: Option<Vec<String>>,
    pub docstring: Option<String>,
    pub uses: Option<Vec<String>>,
    pub verification_id: Option<Uuid>,
    pub verification_result: Option<String>,
    pub verification_reason: Option<String>,
    pub verifier_version: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub kernels: Option<serde_json::Value>,
    pub stats: Option<serde_json::Value>,
    pub attestation_sha256: Option<String>,
    pub fixture: Option<bool>,
    pub build_commit: Option<String>,
    pub environment_id: Option<String>,
    pub toolchain: Option<String>,
    pub packages: Option<serde_json::Value>,
    pub image_digest: Option<String>,
    pub log_seq: Option<i64>,
    pub candidate_id: Option<Uuid>,
    pub candidate_kind: Option<String>,
    /// For a pair read from a repository: where it is kept, as [`PAIR_ORIGIN_SQL`] reads it
    /// (`{"repo", "commit", "statement_path", "proof_path"}`).
    pub candidate_upstream: Option<serde_json::Value>,
    /// True when the pair's files were submitted to QED and are served by the API.
    pub candidate_has_files: Option<bool>,
    /// Who the repository credits for the proof, as it records it. Never checked by QED.
    pub candidate_credit: Option<serde_json::Value>,
    #[sqlx(default)]
    pub polarity: Option<String>,
    #[sqlx(default)]
    pub declaration_name: Option<String>,
    /// The Lake package name the project's lakefile declares at the run's commit, as the run's
    /// fetch step read it ([`LAKE_PACKAGE_SQL`]). Untrusted display data; null for a pair, for a
    /// run before QED recorded it, and when the lakefile states no name QED can read.
    #[sqlx(default)]
    pub lake_package: Option<String>,
}

impl TheoremDetail {
    fn upstream(&self, key: &str) -> Option<String> {
        self.candidate_upstream
            .as_ref()
            .and_then(|u| u.get(key))
            .and_then(|v| v.as_str())
            .map(String::from)
    }

    /// The repository the theorem was read from: the project's, or the pair's upstream one.
    pub fn repository(&self) -> Option<String> {
        self.project_repo_url
            .clone()
            .or_else(|| self.upstream("repo"))
    }

    /// The commit QED read: the build's, or the pair's upstream one.
    pub fn commit(&self) -> Option<String> {
        self.build_commit
            .clone()
            .or_else(|| self.upstream("commit"))
    }
}

/// Where a pair's files are kept, as the engine records them: the attestation's `subject.origin`
/// and its `challenge` and `solution` inputs (what QED read), else the candidate's `spec`
/// (`qed_verify::spec::PairSpec`, written at ingest). `{"repo", "commit", "statement_path",
/// "proof_path"}`, or null for a pair with no origin.
pub const PAIR_ORIGIN_SQL: &str = "(select case when o.origin ? 'repo' then jsonb_build_object(
        'repo', o.origin->>'repo', 'commit', o.origin->>'commit',
        'statement_path', o.statement_path, 'proof_path', o.proof_path) end
     from (
        select 0 as ord, v.attestation->'subject'->'origin' as origin,
               (select i->>'path' from jsonb_array_elements(case when jsonb_typeof(v.attestation->'subject'->'inputs') = 'array' then v.attestation->'subject'->'inputs' else '[]'::jsonb end) i
                where i->>'role' = 'challenge' and i->>'module' = v.attestation->'subject'->>'target_module' limit 1) as statement_path,
               (select i->>'path' from jsonb_array_elements(case when jsonb_typeof(v.attestation->'subject'->'inputs') = 'array' then v.attestation->'subject'->'inputs' else '[]'::jsonb end) i
                where i->>'role' = 'solution' limit 1) as proof_path
        where v.attestation->'subject'->>'kind' = 'pair' and v.attestation->'subject'->'origin' ? 'repo'
        union all
        select 1, c.payload->'spec'->'origin',
               (select x->>'path' from jsonb_array_elements(case when jsonb_typeof(c.payload->'spec'->'challenge') = 'array' then c.payload->'spec'->'challenge' else '[]'::jsonb end) x
                where x->>'module' = c.payload->'spec'->>'target_module' limit 1),
               c.payload->'spec'->'solution'->>'path'
        where c.payload->'spec'->>'kind' = 'pair'
     ) o where o.origin ? 'repo' order by o.ord limit 1)";

/// The `lake_package` output of a run's fetch step, from its sealed attestation: `fetch:source` in
/// an engine run (`qed_verify::lakefile`), `fetch` in a development fixture (`qed-web`'s seed).
pub const LAKE_PACKAGE_SQL: &str = "(select s->'outputs'->>'lake_package'
     from jsonb_array_elements(case when jsonb_typeof(v.attestation->'steps') = 'array' then v.attestation->'steps' else '[]'::jsonb end) s
     where (s->>'name' = 'fetch:source' or s->>'key' = 'fetch')
       and jsonb_typeof(s->'outputs'->'lake_package') = 'string'
     limit 1)";

/// Load a theorem by its slug (`project/Lean.Name`), whatever its status.
pub async fn detail(pool: &PgPool, slug: &str) -> Result<Option<TheoremDetail>, sqlx::Error> {
    sqlx::query_as(&format!(
        "{} where t.slug = $1 and t.visibility = 'public'",
        detail_select()
    ))
    .bind(slug)
    .fetch_optional(pool)
    .await
}

/// Load the theorems with these slugs in one query, whatever their status, in no particular
/// order. A slug QED does not have is left out.
pub async fn details(pool: &PgPool, slugs: &[String]) -> Result<Vec<TheoremDetail>, sqlx::Error> {
    if slugs.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_as(&format!(
        "{} where t.slug = any($1) and t.visibility = 'public'",
        detail_select()
    ))
    .bind(slugs)
    .fetch_all(pool)
    .await
}

/// The select of [`detail`] and [`details`], before its `where` clause.
fn detail_select() -> String {
    DETAIL_SQL
        .replace("$PAIR_ORIGIN", PAIR_ORIGIN_SQL)
        .replace("$LAKE_PACKAGE", LAKE_PACKAGE_SQL)
}

const DETAIL_SQL: &str = "select t.id, t.slug, t.name, t.title, t.status, t.fields, t.first_verified_at, t.last_verified_at,
                p.id as project_id, p.slug as project_slug, p.name as project_name, p.repo_url as project_repo_url,
                p.homepage as project_homepage, p.licence as project_licence, p.description as project_description,
                s.id as source_id, s.name as source_name, s.url as source_url, s.licence as source_licence,
                d.id as declaration_id, d.kind, d.module, d.file, d.line, d.type_text, d.type_sha256,
                coalesce(d.statement_sha256, t.statement_sha256) as statement_sha256, d.value_sha256,
                d.axioms, d.docstring, d.uses,
                v.id as verification_id, v.result as verification_result, v.reason as verification_reason,
                v.verifier_version, v.started_at, v.finished_at,
                case when d.kernels is not null and d.kernels <> '{}'::jsonb and d.verification_id = v.id
                then jsonb_build_object('run', v.kernels, 'declaration', d.kernels) else v.kernels end as kernels,
                v.stats, v.attestation_sha256,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture,
                b.commit as build_commit,
                coalesce(v.environment_id, b.environment_id) as environment_id,
                coalesce(e.toolchain, b.toolchain) as toolchain, e.packages, e.image_digest,
                le.seq as log_seq,
                c.id as candidate_id, c.kind as candidate_kind, $PAIR_ORIGIN as candidate_upstream,
                (c.payload ? 'files') as candidate_has_files,
                c.payload->'credit' as candidate_credit, t.polarity, d.name as declaration_name,
                $LAKE_PACKAGE as lake_package
         from theorems t
         join projects p on p.id = t.project_id and p.visibility = 'public'
         join sources s on s.id = p.source_id
         left join declarations d on d.id = t.latest_declaration_id
         left join verifications v on v.id = t.latest_verification_id
         left join builds b on b.id = v.build_id
         left join environments e on e.id = coalesce(v.environment_id, b.environment_id)
         left join log_entries le on le.verification_id = v.id
         left join candidates c on c.id = v.candidate_id";

/// One verification run that produced (or tried to produce) this theorem.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremRun {
    pub verification_id: Uuid,
    pub result: String,
    pub reason: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: DateTime<Utc>,
    pub kernels: serde_json::Value,
    pub verifier_version: String,
    pub environment_id: Option<String>,
    pub toolchain: Option<String>,
    pub commit: Option<String>,
    pub log_seq: Option<i64>,
    pub type_sha256: Option<String>,
    pub fixture: bool,
}

/// The runs of a theorem in this project, newest first: every run with a declaration of its
/// name, every run of the candidate behind its latest run (a run that failed before it declared
/// anything included), and, for a pair (`pair`), every run whose declaration proves or refutes
/// it. Each run's kernels carry the theorem's own verdicts, as the theorem's do.
pub async fn runs(
    pool: &PgPool,
    project_id: Uuid,
    name: &str,
    latest: Option<Uuid>,
    pair: bool,
) -> Result<Vec<TheoremRun>, sqlx::Error> {
    sqlx::query_as(
        "with mine as (
            select d2.verification_id as id from declarations d2 where d2.name = $2
            union
            select d3.verification_id from declarations d3 where $4 and d3.uses @> array[$2]::text[]
            union
            select v4.id from verifications v4
            where v4.candidate_id = (select candidate_id from verifications where id = $3)
         )
         select v.id as verification_id, v.result, v.reason, v.started_at, v.finished_at,
                case when d.kernels is not null and d.kernels <> '{}'::jsonb
                     then jsonb_build_object('run', v.kernels, 'declaration', d.kernels) else v.kernels end as kernels,
                v.verifier_version, coalesce(v.environment_id, b.environment_id) as environment_id,
                coalesce(e.toolchain, b.toolchain) as toolchain, b.commit, le.seq as log_seq,
                d.type_sha256,
                (coalesce(v.attestation->>'fixture', 'false') = 'true') as fixture
         from verifications v
         left join builds b on b.id = v.build_id
         left join environments e on e.id = coalesce(v.environment_id, b.environment_id)
         left join log_entries le on le.verification_id = v.id
         left join lateral (select dd.type_sha256, dd.kernels from declarations dd
                            where dd.verification_id = v.id
                              and (dd.name = $2 or ($4 and dd.uses @> array[$2]::text[]))
                            limit 1) d on true
         where v.visibility = 'public' and (v.id = $3
            or (v.id in (select id from mine)
                and (b.project_id = $1
                     or exists (select 1 from candidates c where c.id = v.candidate_id and c.project_id = $1))))
         order by v.finished_at desc
         limit 50",
    )
    .bind(project_id)
    .bind(name)
    .bind(latest)
    .bind(pair)
    .fetch_all(pool)
    .await
}

/// A theorem another page links to.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct TheoremLink {
    pub slug: String,
    pub name: String,
    pub project_slug: String,
    pub status: String,
    pub type_text: Option<String>,
}

const LINK_SELECT: &str = "select t.slug, t.name, p.slug as project_slug, t.status, d.type_text
    from theorems t join projects p on p.id = t.project_id and p.visibility = 'public'
    left join declarations d on d.id = t.latest_declaration_id";

/// Listed theorems with any of these names, those in `prefer` first. One per name.
pub async fn by_names(
    pool: &PgPool,
    names: &[String],
    prefer: Uuid,
) -> Result<Vec<TheoremLink>, sqlx::Error> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let sql =
        "select distinct on (t.name) t.slug, t.name, p.slug as project_slug, t.status, d.type_text
         from theorems t join projects p on p.id = t.project_id and p.visibility = 'public'
         left join declarations d on d.id = t.latest_declaration_id
         where t.name = any($1) and t.status = any($2) and t.visibility = 'public'
         order by t.name, (t.project_id = $3) desc, t.slug";
    sqlx::query_as(sql)
        .bind(names)
        .bind(listed())
        .bind(prefer)
        .fetch_all(pool)
        .await
}

/// A constant a theorem uses that is not a theorem: a definition, structure or instance, as the
/// same run exported it.
#[derive(Debug, Clone, FromRow, Serialize)]
pub struct Definition {
    pub name: String,
    pub kind: String,
    pub type_text: String,
    pub module: Option<String>,
    pub file: Option<String>,
    pub line: Option<i32>,
}

/// The declarations among `names` that the run `verification_id` exported and that are not
/// theorems, by name. Reads the unique index on `declarations (verification_id, name)`.
pub async fn definitions(
    pool: &PgPool,
    verification_id: Uuid,
    names: &[String],
    limit: i64,
) -> Result<Vec<Definition>, sqlx::Error> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    sqlx::query_as(
        "select name, kind, type_text, module, file, line from declarations
         where verification_id = $1 and name = any($2) and kind not in ('theorem', 'lemma')
         order by name limit $3",
    )
    .bind(verification_id)
    .bind(names)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// How many dependents `dependents` counts before it stops.
pub const DEPENDENTS_CAP: i64 = 1000;

/// Listed theorems whose latest declaration uses `name`: up to `limit` of them by name, and their
/// number up to `DEPENDENTS_CAP` (a constant used everywhere can have hundreds of thousands).
/// The GIN index `web_declarations_uses` finds them.
pub async fn dependents(
    pool: &PgPool,
    name: &str,
    limit: i64,
) -> Result<(Vec<TheoremLink>, i64), sqlx::Error> {
    let found = format!(
        "select t.id from theorems t join declarations d on d.id = t.latest_declaration_id
         where d.uses @> array[$1]::text[] and t.status in {LISTED_SQL} and t.visibility = 'public' and t.name <> $1
         limit {DEPENDENTS_CAP}"
    );
    let rows = sqlx::query_as(&format!(
        "{LINK_SELECT} where t.id in ({found}) order by t.name collate \"C\" limit $2"
    ))
    .bind(name)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    let count: i64 = sqlx::query_scalar(&format!("select count(*) from ({found}) x"))
        .bind(name)
        .fetch_one(pool)
        .await?;
    Ok((rows, count))
}

/// Listed theorems in the same module, closest names first, then the names next to this one in
/// its namespace. Both read btree indexes, so the cost does not grow with the registry.
pub async fn related(
    pool: &PgPool,
    id: Uuid,
    name: &str,
    module: Option<&str>,
    limit: i64,
) -> Result<Vec<TheoremLink>, sqlx::Error> {
    let mut out: Vec<TheoremLink> = Vec::new();
    if let Some(module) = module {
        let sql = format!(
            "{LINK_SELECT} where d.module = $1 and t.id <> $2 and t.status in {LISTED_SQL} and t.visibility = 'public'
             order by similarity(t.name, $3) desc, t.name limit $4"
        );
        out = sqlx::query_as(&sql)
            .bind(module)
            .bind(id)
            .bind(name)
            .bind(limit)
            .fetch_all(pool)
            .await?;
    }
    let namespace = name.rsplit_once('.').map(|(ns, _)| ns.to_string());
    if (out.len() as i64) < limit
        && let Some(ns) = namespace
    {
        let want = limit - out.len() as i64;
        let sql = format!(
            "(select * from ({LINK_SELECT} where t.status in {LISTED_SQL} and t.visibility = 'public' and t.name collate \"C\" > $1
               and t.name collate \"C\" < $2 and t.id <> $3
               and ($5::text is null or d.module is distinct from $5)
             order by t.name collate \"C\" desc limit $4) a)
             union all
             (select * from ({LINK_SELECT} where t.status in {LISTED_SQL} and t.visibility = 'public' and t.name collate \"C\" > $2
               and t.name collate \"C\" < $6 and t.id <> $3
               and ($5::text is null or d.module is distinct from $5)
             order by t.name collate \"C\" limit $4) b)"
        );
        let more: Vec<TheoremLink> = sqlx::query_as(&sql)
            .bind(format!("{ns}."))
            .bind(name)
            .bind(id)
            .bind(want)
            .bind(module)
            .bind(format!("{ns}/"))
            .fetch_all(pool)
            .await?;
        let seen: std::collections::HashSet<String> = out.iter().map(|l| l.slug.clone()).collect();
        out.extend(
            more.into_iter()
                .filter(|l| !seen.contains(&l.slug))
                .take(want as usize),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{RecentKey, Sort};
    use crate::read::query::Filters;
    use uuid::Uuid;

    /// A project `slug` with listed theorems `T1` (oldest) to `Tn`, a minute apart; `T{i}` for
    /// each `i` in `matches` states `C`, the others `Other`.
    async fn theorems(pool: &sqlx::PgPool, slug: &str, n: i32, matches: &[i32]) {
        sqlx::query("insert into sources (id, name, kind) values ($1, $1, 'library')")
            .bind(slug)
            .execute(pool)
            .await
            .unwrap();
        let pid: Uuid = sqlx::query_scalar(
            "insert into projects (slug, source_id, name) values ($1, $1, $1) returning id",
        )
        .bind(slug)
        .fetch_one(pool)
        .await
        .unwrap();
        add(pool, pid, slug, 1, n).await;
        sqlx::query(
            "update theorems set statement_constants = case when substr(name, 2)::int = any($2) then '{C}'::text[] else '{Other}'::text[] end
             where project_id = $1",
        )
        .bind(pid)
        .bind(matches)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Listed theorems `T{from}` to `T{to}` of project `pid`, stating `Other`.
    async fn add(pool: &sqlx::PgPool, pid: Uuid, slug: &str, from: i32, to: i32) {
        sqlx::query(
            "insert into theorems (project_id, name, slug, status, first_verified_at, last_verified_at)
             select $1, 'T' || g, $2 || '/T' || g, 'verified',
                    timestamptz '2026-01-01 00:00Z' + make_interval(mins => g),
                    timestamptz '2026-01-01 00:00Z' + make_interval(mins => g)
             from generate_series($3::int, $4::int) g",
        )
        .bind(pid)
        .bind(slug)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "update theorems set statement_constants = '{Other}' where project_id = $1 and statement_constants is null",
        )
        .bind(pid)
        .execute(pool)
        .await
        .unwrap();
    }

    /// Every page of a walk of 10 in pages of 5, the first with `between` committed between the
    /// walk and its end: the names, in order.
    async fn follow(
        pool: &sqlx::PgPool,
        project: &str,
        between: impl std::future::Future<Output = ()>,
    ) -> Vec<String> {
        let f = Filters {
            project: Some(project.into()),
            mentions: vec!["C".into()],
            ..Default::default()
        };
        let mut p =
            super::walk_page_then(pool, &f, Sort::FirstVerified, None, 5, 10, between).await;
        let mut names = vec![];
        for _ in 0..100 {
            let page = p.unwrap();
            names.extend(page.rows.iter().map(|r| r.name.clone()));
            let after = if page.rows.len() == 5 {
                page.rows
                    .last()
                    .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
            } else {
                page.resume
            };
            let Some(after) = after else {
                return names;
            };
            p = super::walk_page(pool, &f, Sort::FirstVerified, Some(after), 5, 10).await;
        }
        panic!("the walk never ended");
    }

    /// A run that commits between the walk and the read of its end neither skips a match nor
    /// shows one twice (review round 3, R3-3). In two statements, a take-back of T36 to T39 moved
    /// the end of the first stretch from T31 to T27, past T29, which was never read; eight new
    /// theorems moved it from T31 to T39, so the next page showed T38 again.
    #[tokio::test]
    async fn a_commit_during_a_walk_skips_and_repeats_nothing() {
        let Some(pool) = crate::db::testdb::pool().await else {
            eprintln!("DATABASE_URL not set; skipped");
            return;
        };
        theorems(&pool, "back", 40, &[3, 12, 17, 22, 29, 35]).await;
        let other = pool.clone();
        let take_back = async move {
            sqlx::query(
                "update theorems set status = 'failed' where slug in ('back/T36', 'back/T37', 'back/T38', 'back/T39')",
            )
            .execute(&other)
            .await
            .unwrap();
        };
        assert_eq!(
            follow(&pool, "back", take_back).await,
            ["T35", "T29", "T22", "T17", "T12", "T3"]
        );

        theorems(&pool, "new", 40, &[5, 25, 38]).await;
        let pid: Uuid = sqlx::query_scalar("select id from projects where slug = 'new'")
            .fetch_one(&pool)
            .await
            .unwrap();
        let other = pool.clone();
        let arrive = async move { add(&other, pid, "new", 41, 48).await };
        assert_eq!(follow(&pool, "new", arrive).await, ["T38", "T25", "T5"]);
    }

    #[test]
    fn recent_keys_round_trip() {
        let k = RecentKey {
            at: chrono::DateTime::from_timestamp_micros(1_795_000_000_123_456).unwrap(),
            id: uuid::Uuid::nil(),
        };
        assert_eq!(RecentKey::decode(&k.encode()), Some(k));
        assert_eq!(RecentKey::decode("x_y"), None);
    }
}
