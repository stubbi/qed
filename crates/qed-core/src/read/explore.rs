//! The explore page (`/explore`): search and browsing in one list, the counts beside each filter,
//! orders by date and by use, and the week's popular searches.
//!
//! With a query, the ranked matches of [`search`] (at most `MATCH_CAP` by words, plus the name
//! matches) are read once with their fields, status, date and use, then counted, filtered and
//! ordered here. Without a query, the counts come from the summary view `web_explore_stats` and
//! the list from indexes, so neither grows with the registry.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{DateTime, Duration, Utc};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::query::Parsed;
use super::search::{self, MATCH_CAP};
use super::theorems::{self, ROW_SELECT, RecentFilter, RecentKey, Sort, TheoremRow};
use super::{LISTED_SQL, fields};

/// The ages a list can be limited to, in days since the first verification.
pub const AGES: [i32; 3] = [7, 30, 365];

/// What the list is limited to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// Any of these fields, areas or top-level fields. None means every field.
    pub fields: Vec<String>,
    /// `verified`, `conditional` or `open`. None means verified and conditional: open statements
    /// are listed only when asked for.
    pub status: Option<String>,
    /// First verified within this many days, one of [`AGES`].
    pub since: Option<i32>,
    /// One project. A search and the open statements take it. A list without words ignores it:
    /// a project's results without words are its own page.
    pub project: Option<Uuid>,
}

impl Filters {
    /// How many filters are set.
    pub fn len(&self) -> usize {
        self.fields.len()
            + usize::from(self.status.is_some())
            + usize::from(self.since.is_some())
            + usize::from(self.project.is_some())
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The field ids a theorem may carry to pass: each chosen field and the areas under it.
    fn field_ids(&self) -> Vec<String> {
        let ids: BTreeSet<String> = self
            .fields
            .iter()
            .flat_map(|f| fields::matching_ids(f))
            .collect();
        ids.into_iter().collect()
    }

    fn first_verified_after(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        self.since.map(|d| now - Duration::days(d.into()))
    }
}

/// The order of the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    /// How well a theorem matches the query: only with a query.
    Best,
    /// First verified, newest first.
    #[default]
    New,
    /// Listed theorems that use it, most first.
    Used,
    /// Listed theorems first verified in the last 30 days that use it, most first.
    Rising,
}

impl Order {
    pub fn parse(s: &str) -> Option<Order> {
        match s {
            "best" => Some(Order::Best),
            "new" => Some(Order::New),
            "used" => Some(Order::Used),
            "rising" => Some(Order::Rising),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Order::Best => "best",
            Order::New => "new",
            Order::Used => "used",
            Order::Rising => "rising",
        }
    }
}

/// How many listed theorems use a theorem's name in their latest declaration: all of them, and
/// those first verified in the last 30 days.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub used_by: i64,
    pub used_recently: i64,
}

/// The counts beside the filters. Each group leaves its own filter out, so that it says what
/// choosing another value would give.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facets {
    /// Theorems in each field and area that pass the other filters; `""` counts every field.
    pub fields: HashMap<String, i64>,
    pub verified: i64,
    pub conditional: i64,
    /// Open statements that match the query and the fields: their own proof is `sorry`.
    pub open: i64,
    /// Any time, then within 7, 30 and 365 days.
    pub since: [i64; 4],
}

/// One page of the list, with its counts.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub rows: Vec<(TheoremRow, Usage)>,
    /// Where the next page starts.
    pub next: Option<String>,
    /// Theorems that pass every filter.
    pub verified: i64,
    pub conditional: i64,
    pub facets: Facets,
    /// More theorems matched the words than a search ranks: the counts are lower bounds.
    pub capped: bool,
    /// No theorem matched every word; these match some of them.
    pub partial: bool,
    /// The query searched instead of a misspelt one (`search::correction`).
    pub corrected: Option<String>,
    /// The theorem whose name is exactly the query, which comes first.
    pub exact: Option<Uuid>,
}

impl Page {
    pub fn total(&self) -> i64 {
        self.verified + self.conditional
    }
}

/// One page of the list for `q` (words, a Lean name, or nothing to browse). With `correct`, a
/// query that matches nothing is searched again with its misspelt words corrected.
pub async fn page(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    order: Order,
    after: Option<&str>,
    limit: i64,
    correct: bool,
) -> Result<Page, sqlx::Error> {
    let q = q.trim();
    if filters.status.as_deref() == Some("open") {
        return open_page(pool, q, filters, after, limit).await;
    }
    let mut page = if q.is_empty() {
        browse(pool, filters, order, after, limit).await?
    } else {
        find(pool, q, filters, order, after, limit, correct).await?
    };
    page.facets.open = open_count(pool, q, &filters.field_ids(), filters.project).await?;
    Ok(page)
}

/// The words of `q` as a `to_tsquery` expression, or `None` when it has none.
fn open_words(q: &str) -> Option<String> {
    let parsed = Parsed::parse(q);
    (!parsed.is_empty()).then(|| parsed.all())
}

/// Push the conditions every open statement in a list meets.
fn push_open(
    b: &mut QueryBuilder<'_, Postgres>,
    q: &str,
    field_ids: &[String],
    project: Option<Uuid>,
) {
    b.push(
        " from theorems t join projects p on p.id = t.project_id and p.visibility = 'public'
          where t.status = 'open' and t.visibility = 'public'",
    );
    if let Some(p) = project {
        b.push(" and t.project_id = ").push_bind(p);
    }
    if !field_ids.is_empty() {
        b.push(" and t.fields && ").push_bind(field_ids.to_vec());
    }
    if let Some(tsq) = open_words(q) {
        b.push(" and (t.search @@ to_tsquery('simple', ")
            .push_bind(tsq)
            .push(") or t.name = ")
            .push_bind(q.to_string())
            .push(")");
    }
}

/// How many open statements match `q`, the fields and the project.
async fn open_count(
    pool: &PgPool,
    q: &str,
    field_ids: &[String],
    project: Option<Uuid>,
) -> Result<i64, sqlx::Error> {
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new("select count(*)");
    push_open(&mut b, q, field_ids, project);
    b.build_query_scalar().fetch_one(pool).await
}

/// Open statements, newest run first. Their counts stand in for the verified ones.
async fn open_page(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    after: Option<&str>,
    limit: i64,
) -> Result<Page, sqlx::Error> {
    let ids = filters.field_ids();
    let total = open_count(pool, q, &ids, filters.project).await?;
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "select * from ({ROW_SELECT} where t.status = 'open' and t.visibility = 'public') x where x.id in (select t.id"
    ));
    push_open(&mut b, q, &ids, filters.project);
    b.push(")");
    if let Some(k) = after.and_then(RecentKey::decode) {
        b.push(" and (x.last_verified_at, x.id) < (")
            .push_bind(k.at)
            .push(", ")
            .push_bind(k.id)
            .push(")");
    }
    b.push(" order by x.last_verified_at desc nulls last, x.id desc limit ")
        .push_bind(limit + 1);
    let mut rows: Vec<TheoremRow> = b.build_query_as().fetch_all(pool).await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next = if more {
        rows.last()
            .and_then(|r| RecentKey::of(r, Sort::LastVerified))
            .map(|k| k.encode())
    } else {
        None
    };
    let mut facets = Facets {
        open: total,
        ..Default::default()
    };
    // Each field's count leaves the field filter out, as the other groups do.
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new("select t.fields");
    push_open(&mut b, q, &[], filters.project);
    let by_field: Vec<(Vec<String>,)> = b.build_query_as().fetch_all(pool).await?;
    for (fs,) in &by_field {
        for f in field_keys(fs) {
            *facets.fields.entry(f).or_default() += 1;
        }
    }
    Ok(Page {
        rows: rows.into_iter().map(|r| (r, Usage::default())).collect(),
        next,
        facets,
        ..Default::default()
    })
}

/// A ranked match with what the counts and orders need.
#[derive(Debug, Clone, FromRow)]
struct Hit {
    id: Uuid,
    score: f64,
    name: String,
    fields: Vec<String>,
    status: String,
    first_verified_at: Option<DateTime<Utc>>,
    used_by: i64,
    used_recently: i64,
    words: i64,
}

impl Hit {
    fn within(&self, days: Option<i32>, now: DateTime<Utc>) -> bool {
        days.is_none_or(|d| {
            self.first_verified_at
                .is_some_and(|t| t >= now - Duration::days(d.into()))
        })
    }

    fn in_fields(&self, ids: &[String]) -> bool {
        ids.is_empty() || self.fields.iter().any(|f| ids.contains(f))
    }

    fn has_status(&self, status: Option<&str>) -> bool {
        status.is_none_or(|s| self.status == s)
    }

    fn usage(&self) -> Usage {
        Usage {
            used_by: self.used_by,
            used_recently: self.used_recently,
        }
    }
}

/// Every ranked match of `tsq` that passes `filters`.
async fn hits(
    pool: &PgPool,
    q: &str,
    tsq: &str,
    filters: &search::Filters,
) -> Result<Vec<Hit>, sqlx::Error> {
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new("");
    let none = super::constants::Resolved::default();
    let lexical = search::Structural {
        resolved: &none,
        weight: 0.0,
    };
    search::push_scored(&mut b, q, tsq, filters, &lexical);
    b.push(
        " select s.id, s.score, t.name, t.fields, t.status, t.first_verified_at,
                 coalesce(u.used_by, 0)::int8 as used_by,
                 coalesce(u.used_recently, 0)::int8 as used_recently,
                 (select count(*) from w) as words
          from scored s join theorems t on t.id = s.id
          join projects p on p.id = t.project_id and p.visibility = 'public'
          left join web_usage_stats u on u.name = t.name",
    );
    b.build_query_as().fetch_all(pool).await
}

async fn find(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    order: Order,
    after: Option<&str>,
    limit: i64,
    correct: bool,
) -> Result<Page, sqlx::Error> {
    let now = Utc::now();
    let parsed = Parsed::parse(q);
    let mut tsq = parsed.all();
    // The project bounds every match; the other filters are counted.
    let none = search::Filters {
        project_id: filters.project,
        ..Default::default()
    };
    let mut all = hits(pool, q, &tsq, &none).await?;
    let mut searched = q.to_string();
    let mut corrected = None;
    if all.is_empty()
        && correct
        && let Some(c) = search::correction(pool, q, &parsed).await
    {
        let ctsq = Parsed::parse(&c).all();
        let found = hits(pool, &c, &ctsq, &none).await?;
        if !found.is_empty() {
            all = found;
            tsq = ctsq;
            searched = c.clone();
            corrected = Some(c);
        }
    }
    let mut partial = false;
    if all.is_empty() && parsed.len() > 1 {
        tsq = parsed.any();
        all = hits(pool, q, &tsq, &none).await?;
        partial = !all.is_empty();
    }
    let q = searched.as_str();
    let capped = all.first().is_some_and(|h| h.words >= MATCH_CAP);
    let ids = filters.field_ids();
    let status = filters.status.as_deref();

    let mut facets = Facets::default();
    for h in &all {
        if h.has_status(status) && h.within(filters.since, now) {
            for f in field_keys(&h.fields) {
                *facets.fields.entry(f).or_default() += 1;
            }
        }
        if h.in_fields(&ids) && h.within(filters.since, now) {
            match h.status.as_str() {
                "verified" => facets.verified += 1,
                "conditional" => facets.conditional += 1,
                _ => {}
            }
        }
        if h.in_fields(&ids) && h.has_status(status) {
            facets.since[0] += 1;
            for (i, d) in AGES.iter().enumerate() {
                if h.within(Some(*d), now) {
                    facets.since[i + 1] += 1;
                }
            }
        }
    }

    let mut list: Vec<Hit> = if capped && !filters.is_empty() {
        // More matched the words than were ranked: rank again within the filters, so that the
        // list holds every filtered match the search can rank.
        let within = search::Filters {
            field: (!ids.is_empty()).then(|| ids.clone()),
            status: filters.status.clone(),
            first_verified_after: filters.first_verified_after(now),
            project_id: filters.project,
            ..Default::default()
        };
        hits(pool, q, &tsq, &within).await?
    } else {
        all.into_iter()
            .filter(|h| h.in_fields(&ids) && h.has_status(status) && h.within(filters.since, now))
            .collect()
    };
    let newer = |a: &Hit, b: &Hit| {
        b.first_verified_at
            .cmp(&a.first_verified_at)
            .then(b.id.cmp(&a.id))
    };
    match order {
        Order::Best => list.sort_by(|a, b| b.score.total_cmp(&a.score).then(b.id.cmp(&a.id))),
        Order::New => list.sort_by(newer),
        Order::Used => list.sort_by(|a, b| b.used_by.cmp(&a.used_by).then(newer(a, b))),
        Order::Rising => list.sort_by(|a, b| {
            b.used_recently
                .cmp(&a.used_recently)
                .then(b.used_by.cmp(&a.used_by))
                .then(newer(a, b))
        }),
    }
    let exact = list.iter().position(|h| h.name == q).map(|i| {
        let h = list.remove(i);
        let id = h.id;
        list.insert(0, h);
        id
    });
    let verified = list.iter().filter(|h| h.status == "verified").count() as i64;
    let conditional = list.iter().filter(|h| h.status == "conditional").count() as i64;
    let offset = after
        .and_then(|a| a.strip_prefix('o'))
        .and_then(|n| n.parse::<usize>().ok())
        .unwrap_or(0);
    let limit = limit.max(1) as usize;
    let shown: Vec<&Hit> = list.iter().skip(offset).take(limit).collect();
    let next = (offset + limit < list.len()).then(|| format!("o{}", offset + limit));
    let usage: HashMap<Uuid, Usage> = shown.iter().map(|h| (h.id, h.usage())).collect();
    let page_ids: Vec<Uuid> = shown.iter().map(|h| h.id).collect();
    let rows = search::rows_in_order(pool, &page_ids)
        .await?
        .into_iter()
        .map(|r| {
            let u = usage.get(&r.id).copied().unwrap_or_default();
            (r, u)
        })
        .collect();
    Ok(Page {
        rows,
        next,
        verified,
        conditional,
        facets,
        capped,
        partial,
        corrected,
        exact,
    })
}

/// The field keys a theorem counts under: `""`, each of its areas and each top-level field, once.
fn field_keys(ids: &[String]) -> BTreeSet<String> {
    let mut keys: BTreeSet<String> = BTreeSet::new();
    keys.insert(String::new());
    for id in ids {
        keys.insert(id.clone());
        keys.insert(id.split('/').next().unwrap_or(id).to_string());
    }
    keys
}

/// One row of `web_explore_stats`.
#[derive(FromRow)]
struct Cell {
    field: String,
    status: String,
    age: i32,
    theorems: i64,
}

/// Is a theorem of `age` (a row of `web_explore_stats`) within `since` days?
fn age_within(age: i32, since: Option<i32>) -> bool {
    since.is_none_or(|d| age != 0 && age <= d)
}

async fn browse(
    pool: &PgPool,
    filters: &Filters,
    order: Order,
    after: Option<&str>,
    limit: i64,
) -> Result<Page, sqlx::Error> {
    let now = Utc::now();
    let cells: Vec<Cell> =
        sqlx::query_as("select field, status, age, theorems from web_explore_stats")
            .fetch_all(pool)
            .await?;
    let status = filters.status.as_deref();
    let has_status = |s: &str| status.is_none_or(|x| x == s);
    let mut facets = Facets::default();
    for c in &cells {
        if has_status(&c.status) && age_within(c.age, filters.since) {
            *facets.fields.entry(c.field.clone()).or_default() += c.theorems;
        }
    }
    // Status and age within the chosen fields. One field reads its own rows; several are
    // counted from the theorems, since a theorem in two of them would be counted twice.
    let chosen: Vec<(String, i32, i64)> = match filters.fields.as_slice() {
        [] => pick(&cells, ""),
        [one] => pick(&cells, one),
        _ => {
            sqlx::query_as(&format!(
                "select t.status,
                        case when t.first_verified_at >= now() - interval '7 days' then 7
                             when t.first_verified_at >= now() - interval '30 days' then 30
                             when t.first_verified_at >= now() - interval '365 days' then 365
                             else 0 end as age,
                        count(*) as theorems
                 from theorems t join projects p on p.id = t.project_id
                 where t.status in {LISTED_SQL} and t.visibility = 'public' and p.visibility = 'public'
                   and t.fields && $1
                 group by 1, 2"
            ))
            .bind(filters.field_ids())
            .fetch_all(pool)
            .await?
        }
    };
    let (mut verified, mut conditional) = (0, 0);
    for (s, age, n) in &chosen {
        if age_within(*age, filters.since) {
            match s.as_str() {
                "verified" => facets.verified += n,
                "conditional" => facets.conditional += n,
                _ => {}
            }
        }
        if has_status(s) {
            facets.since[0] += n;
            for (i, d) in AGES.iter().enumerate() {
                if age_within(*age, Some(*d)) {
                    facets.since[i + 1] += n;
                }
            }
            if age_within(*age, filters.since) {
                match s.as_str() {
                    "verified" => verified += n,
                    "conditional" => conditional += n,
                    _ => {}
                }
            }
        }
    }

    let limit = limit.max(1);
    let ids = filters.field_ids();
    let (rows, next) = match order {
        Order::New | Order::Best => {
            let filter = RecentFilter {
                fields: (!ids.is_empty()).then_some(ids),
                status: filters.status.clone(),
                first_verified_after: filters.first_verified_after(now),
                ..Default::default()
            };
            let mut rows = theorems::recent_page(
                pool,
                &filter,
                Sort::FirstVerified,
                after.and_then(RecentKey::decode),
                limit + 1,
            )
            .await?;
            let more = rows.len() as i64 > limit;
            rows.truncate(limit as usize);
            let next = if more {
                rows.last()
                    .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
                    .map(|k| k.encode())
            } else {
                None
            };
            let usage = usage_of(pool, &rows).await?;
            let rows = rows
                .into_iter()
                .map(|r| {
                    let u = usage.get(&r.name).copied().unwrap_or_default();
                    (r, u)
                })
                .collect();
            (rows, next)
        }
        Order::Used | Order::Rising => by_use(pool, filters, order, after, limit, now).await?,
    };
    Ok(Page {
        rows,
        next,
        verified,
        conditional,
        facets,
        capped: false,
        partial: false,
        corrected: None,
        exact: None,
    })
}

/// The status and age cells of one field of `web_explore_stats`.
fn pick(cells: &[Cell], field: &str) -> Vec<(String, i32, i64)> {
    cells
        .iter()
        .filter(|c| c.field == field)
        .map(|c| (c.status.clone(), c.age, c.theorems))
        .collect()
}

/// The use of each row's name.
async fn usage_of(
    pool: &PgPool,
    rows: &[TheoremRow],
) -> Result<HashMap<String, Usage>, sqlx::Error> {
    let names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let found: Vec<(String, i64, i64)> = sqlx::query_as(
        "select name, used_by, used_recently from web_usage_stats where name = any($1)",
    )
    .bind(&names)
    .fetch_all(pool)
    .await?;
    Ok(found
        .into_iter()
        .map(|(n, used_by, used_recently)| {
            (
                n,
                Usage {
                    used_by,
                    used_recently,
                },
            )
        })
        .collect())
}

/// Where a list by use continues: the last row's use and id.
fn decode_use(s: &str) -> Option<(i64, i64, Uuid)> {
    let mut parts = s.split('_');
    let a = parts.next()?.parse().ok()?;
    let b = parts.next()?.parse().ok()?;
    let id = parts.next()?.parse().ok()?;
    parts.next().is_none().then_some((a, b, id))
}

/// Listed theorems by use, most first. Theorems that nothing uses are not in this list; "Rising"
/// also leaves out those without a new use. Reads the indexes of `web_usage_stats`, then each
/// theorem by name.
async fn by_use(
    pool: &PgPool,
    filters: &Filters,
    order: Order,
    after: Option<&str>,
    limit: i64,
    now: DateTime<Utc>,
) -> Result<(Vec<(TheoremRow, Usage)>, Option<String>), sqlx::Error> {
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "{ROW_SELECT} join web_usage_stats u on (u.name collate \"C\") = (t.name collate \"C\")
         where t.status in {LISTED_SQL} and t.visibility = 'public'"
    ));
    let ids = filters.field_ids();
    if !ids.is_empty() {
        b.push(" and t.fields && ").push_bind(ids);
    }
    if let Some(s) = &filters.status {
        b.push(" and t.status = ").push_bind(s.clone());
    }
    if let Some(d) = filters.first_verified_after(now) {
        b.push(" and t.first_verified_at >= ").push_bind(d);
    }
    let rising = order == Order::Rising;
    if rising {
        b.push(" and u.used_recently > 0");
    }
    if let Some((first, second, id)) = after.and_then(decode_use) {
        if rising {
            b.push(" and (u.used_recently, u.used_by, t.id) < (")
                .push_bind(first)
                .push(", ")
                .push_bind(second)
                .push(", ")
                .push_bind(id)
                .push(")");
        } else {
            b.push(" and (u.used_by, t.id) < (")
                .push_bind(first)
                .push(", ")
                .push_bind(id)
                .push(")");
        }
    }
    b.push(if rising {
        " order by u.used_recently desc, u.used_by desc, t.id desc limit "
    } else {
        " order by u.used_by desc, t.id desc limit "
    })
    .push_bind(limit + 1);
    let mut rows: Vec<TheoremRow> = b.build_query_as().fetch_all(pool).await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let usage = usage_of(pool, &rows).await?;
    let next = if more {
        rows.last().map(|r| {
            let u = usage.get(&r.name).copied().unwrap_or_default();
            if rising {
                format!("{}_{}_{}", u.used_recently, u.used_by, r.id)
            } else {
                format!("{}_0_{}", u.used_by, r.id)
            }
        })
    } else {
        None
    };
    let rows = rows
        .into_iter()
        .map(|r| {
            let u = usage.get(&r.name).copied().unwrap_or_default();
            (r, u)
        })
        .collect();
    Ok((rows, next))
}

/// The longest search text that is counted.
const QUERY_MAX: usize = 80;

/// A search as it is counted: whitespace collapsed, and its key in lower case. `None` for text
/// that is too long or has no letter or digit.
pub fn search_key(query: &str) -> Option<(String, String)> {
    let shown = query.split_whitespace().collect::<Vec<_>>().join(" ");
    if shown.is_empty()
        || shown.chars().count() > QUERY_MAX
        || !shown.chars().any(char::is_alphanumeric)
    {
        return None;
    }
    let key = shown.to_lowercase();
    Some((shown, key))
}

/// Count a search by one visitor today. `visitor` is the client's address and user agent; only
/// the first 16 bytes of SHA-256 of it with today's salt are stored. Returns false for text
/// [`search_key`] refuses.
pub async fn record_search(pool: &PgPool, query: &str, visitor: &str) -> Result<bool, sqlx::Error> {
    let Some((shown, key)) = search_key(query) else {
        return Ok(false);
    };
    sqlx::query(
        "with today as (select (now() at time zone 'utc')::date as day),
         made as (
            insert into search_salts (day, salt)
            select day, uuid_send(gen_random_uuid()) || uuid_send(gen_random_uuid()) from today
            on conflict (day) do nothing
            returning salt
         ),
         salt as (
            select salt from made
            union all
            select s.salt from search_salts s join today on s.day = today.day
            limit 1
         )
         insert into search_visits (day, query_key, query, visitor)
         select today.day, $1, $2, substring(sha256(salt.salt || convert_to($3, 'UTF8')) from 1 for 16)
         from today, salt
         on conflict do nothing",
    )
    .bind(&key)
    .bind(&shown)
    .bind(visitor)
    .execute(pool)
    .await?;
    Ok(true)
}

/// The searches most visitors made in the last 7 days (today and the 6 before), each with its
/// number of visitors, counted once per day. A search needs at least `at_least` of them.
pub async fn popular(
    pool: &PgPool,
    at_least: i64,
    limit: i64,
) -> Result<Vec<(String, i64)>, sqlx::Error> {
    sqlx::query_as(
        "select mode() within group (order by query) as query, count(*) as visitors
         from search_visits
         where day > (now() at time zone 'utc')::date - 7
         group by query_key
         having count(*) >= $1
         order by visitors desc, query_key
         limit $2",
    )
    .bind(at_least)
    .bind(limit)
    .fetch_all(pool)
    .await
}

/// Delete counted searches older than 8 days and every salt but today's, so that no stored
/// visitor can be computed again. Returns the rows deleted.
pub async fn forget_old_searches(pool: &PgPool) -> Result<u64, sqlx::Error> {
    let visits =
        sqlx::query("delete from search_visits where day < (now() at time zone 'utc')::date - 7")
            .execute(pool)
            .await?
            .rows_affected();
    let salts =
        sqlx::query("delete from search_salts where day < (now() at time zone 'utc')::date")
            .execute(pool)
            .await?
            .rows_affected();
    Ok(visits + salts)
}

/// The areas of each top-level field with their counts, in taxonomy order. Areas without a
/// result are left out unless chosen.
pub fn field_counts(
    facets: &Facets,
    chosen: &[String],
) -> BTreeMap<&'static str, Vec<(&'static fields::Field, i64)>> {
    let mut out: BTreeMap<&'static str, Vec<(&'static fields::Field, i64)>> = BTreeMap::new();
    for f in fields::FIELDS.iter().filter(|f| !f.is_top()) {
        let n = facets.fields.get(f.id).copied().unwrap_or(0);
        if n == 0 && !chosen.iter().any(|c| c == f.id) {
            continue;
        }
        out.entry(f.top()).or_default().push((f, n));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_keys() {
        assert_eq!(
            search_key("  Fermat's   little theorem "),
            Some((
                "Fermat's little theorem".into(),
                "fermat's little theorem".into()
            ))
        );
        assert_eq!(search_key("   "), None);
        assert_eq!(search_key("≤ → ∀"), None);
        assert_eq!(search_key(&"a".repeat(81)), None);
        assert!(search_key(&"a".repeat(80)).is_some());
    }

    #[test]
    fn orders_and_filters() {
        for o in [Order::Best, Order::New, Order::Used, Order::Rising] {
            assert_eq!(Order::parse(o.as_str()), Some(o));
        }
        assert_eq!(Order::parse("views"), None);
        let f = Filters {
            fields: vec!["physics".into()],
            status: Some("verified".into()),
            since: Some(7),
            project: Some(Uuid::nil()),
        };
        assert_eq!(f.len(), 4);
        assert!(f.field_ids().contains(&"physics/relativity".to_string()));
        assert!(Filters::default().is_empty());
    }

    #[test]
    fn ages_and_field_keys() {
        assert!(age_within(7, Some(30)) && age_within(30, Some(30)) && age_within(0, None));
        assert!(!age_within(365, Some(30)) && !age_within(0, Some(365)));
        let keys = field_keys(&["mathematics/algebra".into(), "mathematics/order".into()]);
        assert_eq!(
            keys.into_iter().collect::<Vec<_>>(),
            vec![
                "",
                "mathematics",
                "mathematics/algebra",
                "mathematics/order"
            ]
        );
        assert_eq!(
            decode_use("12_3_00000000-0000-0000-0000-000000000000").map(|d| d.0),
            Some(12)
        );
        assert_eq!(decode_use("12_x"), None);
    }
}
