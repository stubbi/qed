//! Registry search over listed theorems: full text on `theorems.search` and name prefixes, so
//! that `two_le`, `Nat.Prime` and `prime two le` all find `Nat.Prime.two_le`.
//!
//! The cost is bounded at any registry size. The GIN index `theorems_search` and the btree index
//! `web_theorems_name_c` find at most `MATCH_CAP` matching theorems; only those are ranked, and a
//! page continues after the last (score, id), never by `OFFSET`.

use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::constants::{self, Resolved};
use super::query::{self, Parsed};
use super::statement::MAX_STATEMENT_BYTES;
use super::theorems::{ROW_SELECT, TheoremRow};
use super::{LISTED, LISTED_SQL, like_escape};

/// How many matching theorems a search ranks. A query that matches more says so and asks for
/// another word or a filter.
pub const MATCH_CAP: i64 = 2000;

/// The longest query search takes, in characters, as the API documents it for `q`. Full text
/// reads every word of a query, so a longer one holds a connection for seconds.
pub const QUERY_CHARS: usize = 300;

/// How much the structural lane counts in a score: a theorem whose statement names every constant
/// a query mentions gains this much, about as much as a strong word match. Tuned on the dev split
/// of `crates/qed-search-eval` (docs/research/search-evaluation.md).
pub const STRUCTURAL_WEIGHT: f64 = 4.0;

/// The most theorems the structural lane adds to a search by their constants.
pub const STRUCTURAL_CAP: i64 = 1000;

/// Which lanes a search uses besides full text: `structural` is the weight of the constants a
/// query mentions ([`super::constants`]), 0 to leave them out.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lanes {
    pub structural: f64,
}

impl Lanes {
    /// Full text only, as search was before the structural lane.
    pub const LEXICAL: Lanes = Lanes { structural: 0.0 };
}

impl Default for Lanes {
    fn default() -> Lanes {
        Lanes {
            structural: STRUCTURAL_WEIGHT,
        }
    }
}

/// The structural lane of one search: the query's resolved constants and their weight.
pub(super) struct Structural<'a> {
    pub resolved: &'a Resolved,
    pub weight: f64,
}

impl Structural<'_> {
    fn on(&self) -> bool {
        self.weight > 0.0 && !self.resolved.is_empty()
    }
}

/// The most theorems a statement lookup compares by their constants, those that name the most of
/// the statement's rare constants first.
const STATEMENT_CANDIDATES: i64 = 250;

/// [`MAX_STATEMENT_BYTES`] as statement lookups bind it. Each query that reads stored statements
/// to compare them reads only those up to this length, so that statements listed at any length
/// cannot make one lookup read more than this per candidate.
const MAX_BYTES: i64 = MAX_STATEMENT_BYTES as i64;

/// Filters for a search.
#[derive(Debug, Clone, Default)]
pub struct Filters {
    /// A project by its slug.
    pub project: Option<String>,
    /// A project by its id.
    pub project_id: Option<uuid::Uuid>,
    pub field: Option<Vec<String>>,
    pub status: Option<String>,
    /// First verified at or after this time.
    pub first_verified_after: Option<chrono::DateTime<chrono::Utc>>,
    /// Last run at or after this time.
    pub verified_after: Option<chrono::DateTime<chrono::Utc>>,
}

/// A page of search results.
#[derive(Debug, Clone)]
pub struct Results {
    pub rows: Vec<TheoremRow>,
    /// Matches ranked, at most `MATCH_CAP`.
    pub total: i64,
    /// True when more theorems match than were ranked.
    pub capped: bool,
    /// True when no theorem matched every word, and these match some of them.
    pub partial: bool,
    /// The query searched instead, when nothing matched the query as typed and a spelling the
    /// registry's words know did match.
    pub corrected: Option<String>,
    /// Where the next page starts, when there is one.
    pub next: Option<SearchKey>,
}

/// The sort key of a search result: a page continues after this score and id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchKey {
    pub score: f64,
    pub id: Uuid,
}

impl SearchKey {
    /// `0.8351_<uuid>`, for a URL.
    pub fn encode(&self) -> String {
        format!("{}_{}", self.score, self.id)
    }

    pub fn decode(s: &str) -> Option<SearchKey> {
        let (score, id) = s.split_once('_')?;
        Some(SearchKey {
            score: score.parse().ok().filter(|f: &f64| f.is_finite())?,
            id: id.parse().ok()?,
        })
    }
}

/// Split a Lean name or a query into words: `Nat.Prime.two_le` gives `Nat Prime two le`.
pub fn words(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_lower = false;
    for c in s.chars() {
        if c == '.' || c == '_' || c == '\'' {
            out.push(' ');
            prev_lower = false;
        } else {
            if c.is_uppercase() && prev_lower {
                out.push(' ');
            }
            prev_lower = c.is_lowercase();
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// What `theorems.search` indexes, by weight: A the name's words and the name, B the title, C the
/// docstring, D the statement, all with the `simple` configuration that queries use
/// (the terms of queries are not stemmed). The engine (`db::record`) and the seed tool write it.
pub const SEARCH_VECTOR_SQL: &str = "setweight(to_tsvector('simple', $1), 'A') || \
     setweight(to_tsvector('simple', coalesce($2, '')), 'B') || \
     setweight(to_tsvector('simple', coalesce($3, '')), 'C') || \
     setweight(to_tsvector('simple', coalesce($4, '')), 'D')";

/// [`SEARCH_VECTOR_SQL`] with its four parameters numbered from `first`.
pub fn search_vector_sql(first: usize) -> String {
    SEARCH_VECTOR_SQL
        .replace("$4", &format!("${}", first + 3))
        .replace("$3", &format!("${}", first + 2))
        .replace("$2", &format!("${}", first + 1))
        .replace("$1", &format!("${first}"))
}

/// The name text of a search vector: the name's words, then the name.
pub fn name_text(name: &str) -> String {
    format!("{} {name}", words(name))
}

/// A theorem's title: its docstring's first paragraph, shown as the author's words.
pub fn title_of(docstring: Option<&str>) -> Option<&str> {
    docstring
        .map(str::trim)
        .and_then(|d| d.split("\n\n").next())
        .map(str::trim)
        .filter(|t| !t.is_empty())
}

#[derive(FromRow)]
struct Scored {
    id: Option<Uuid>,
    score: Option<f64>,
    total: i64,
    words: i64,
    lexical: i64,
}

/// True when `q` reads as (part of) a Lean name rather than words: one token, no spaces.
fn name_like(q: &str) -> bool {
    !q.is_empty() && !q.contains(char::is_whitespace)
}

/// The filters of a search as SQL on `theorems t`.
fn push_filters(b: &mut QueryBuilder<'_, Postgres>, filters: &Filters) {
    b.push(format!(
        " t.status in {LISTED_SQL} and t.visibility = 'public'"
    ));
    if let Some(s) = filters
        .status
        .as_ref()
        .filter(|s| LISTED.contains(&s.as_str()))
    {
        b.push(" and t.status = ").push_bind(s.clone());
    }
    if let Some(p) = &filters.project {
        b.push(
            " and t.project_id = (select id from projects where visibility = 'public' and slug = ",
        )
        .push_bind(p.clone())
        .push(")");
    }
    if let Some(p) = filters.project_id {
        b.push(" and t.project_id = ").push_bind(p);
    }
    if let Some(f) = &filters.field {
        b.push(" and t.fields && ").push_bind(f.clone());
    }
    if let Some(d) = filters.first_verified_after {
        b.push(" and t.first_verified_at >= ").push_bind(d);
    }
    if let Some(d) = filters.verified_after {
        b.push(" and t.last_verified_at >= ").push_bind(d);
    }
}

/// How much use counts in a match's score: `ln(1 + uses)` times this, so a lemma 1,000 theorems
/// use gains about 1, as much as a word match in its docstring. Name matches score 30 to 90.
const USE_WEIGHT: f64 = 0.15;

/// How a search found a theorem, from the most to the least specific.
const PIN_EXACT: i32 = 3;
const PIN_PREFIX: i32 = 2;
const PIN_LAST_PART: i32 = 1;

/// One ranked page for a `to_tsquery` expression: the theorems found, how many were found (at
/// most `MATCH_CAP` by words plus the name matches and the structural matches), whether the words
/// matched more, and how many were found by name or words.
///
/// For a name-like query the exact name, up to 50 names that start with it and up to 50 whose last
/// part is it are found first through name indexes, so no number of theorems sharing its words
/// can push them out.
async fn ranked(
    pool: &PgPool,
    q: &str,
    tsq: &str,
    filters: &Filters,
    structural: &Structural<'_>,
    after: Option<SearchKey>,
    limit: i64,
) -> Result<Ranked, sqlx::Error> {
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new("");
    push_scored(&mut b, q, tsq, filters, structural);
    b.push(
        " select s.id, s.score, c.total, c.words, c.lexical
         from (select (select count(*) from m) as total, (select count(*) from w) as words,
                      (select count(*) from m where m.lex) as lexical) c
         left join lateral (select id, score from scored",
    );
    if let Some(k) = after {
        b.push(" where (score, id) < (")
            .push_bind(k.score)
            .push(", ")
            .push_bind(k.id)
            .push(")");
    }
    b.push(" order by score desc, id desc limit ")
        .push_bind(limit + 1)
        .push(") s on true");
    let rows: Vec<Scored> = b.build_query_as().fetch_all(pool).await?;
    let first = rows.first();
    Ok(Ranked {
        total: first.map(|r| r.total).unwrap_or(0),
        capped: first.is_some_and(|r| r.words >= MATCH_CAP),
        lexical: first.map(|r| r.lexical).unwrap_or(0),
        hits: rows
            .into_iter()
            .filter_map(|r| Some((r.id?, r.score?)))
            .collect(),
    })
}

/// What [`ranked`] found.
struct Ranked {
    hits: Vec<(Uuid, f64)>,
    total: i64,
    capped: bool,
    /// Found by name or words, not only by constants.
    lexical: i64,
}

/// The common table expressions of a ranked search for `tsq`: `p` the name matches, `w` at most
/// `MATCH_CAP` word matches, `s` at most `STRUCTURAL_CAP` theorems that name the query's rarest
/// constants, `m` all of them once each (`lex` when found by name or words), and `scored` every
/// theorem of `m` with its score. The caller pushes the select that reads them.
pub(super) fn push_scored(
    b: &mut QueryBuilder<'_, Postgres>,
    q: &str,
    tsq: &str,
    filters: &Filters,
    structural: &Structural<'_>,
) {
    const COLUMNS: &str = "t.id, t.name, t.search, t.latest_declaration_id as decl";
    b.push("with p as materialized (");
    if name_like(q) {
        b.push(format!(
            "(select {COLUMNS}, {PIN_EXACT} as pin, true as lex from theorems t where"
        ));
        push_filters(b, filters);
        b.push(" and t.name collate \"C\" = ")
            .push_bind(q.to_string())
            .push(" limit 10) union all ");
        b.push(format!(
            "(select {COLUMNS}, {PIN_PREFIX}, true from theorems t where"
        ));
        push_filters(b, filters);
        b.push(" and t.name collate \"C\" > ")
            .push_bind(q.to_string())
            .push(" and t.name collate \"C\" < ")
            .push_bind(format!("{q}\u{10FFFF}"))
            .push(" order by t.name collate \"C\" limit 50)");
        if q.chars().count() >= 3 {
            b.push(format!(
                " union all (select {COLUMNS}, {PIN_LAST_PART}, true from theorems t where"
            ));
            push_filters(b, filters);
            b.push(" and t.name like ")
                .push_bind(format!("%.{}", like_escape(q)))
                .push(" limit 50)");
        }
    } else {
        b.push(
            "select null::uuid as id, null::text as name, null::tsvector as search, \
             null::uuid as decl, 0 as pin, true as lex where false",
        );
    }
    b.push(format!(
        "), w as materialized (select {COLUMNS}, 0 as pin, true as lex from theorems t where"
    ));
    push_filters(b, filters);
    if tsq.is_empty() {
        b.push(" and false");
    } else {
        b.push(" and t.search @@ to_tsquery('simple', ")
            .push_bind(tsq.to_string())
            .push(")");
    }
    b.push(" limit ").push_bind(MATCH_CAP);
    b.push(format!(
        "), s as materialized (select {COLUMNS}, 0 as pin, false as lex"
    ));
    let rare = structural
        .on()
        .then(|| structural.resolved.rare(STRUCTURAL_CAP))
        .flatten();
    if let Some(rare) = rare {
        b.push(
            " from statement_shapes sh join theorems t on t.latest_declaration_id = sh.declaration_id
             where",
        );
        push_filters(b, filters);
        b.push(" and sh.constants && ")
            .push_bind(rare)
            .push("::text[] limit ")
            .push_bind(STRUCTURAL_CAP);
    } else {
        b.push(" from theorems t where false");
    }
    b.push(
        "), m as (
            select distinct on (id) id, name, search, decl, pin, lex
            from (select * from p union all select * from w union all select * from s) x
            where id is not null order by id, pin desc, lex desc
         ), scored as (
            select m.id, (m.pin * 30 + (case when lower(m.name) = lower(",
    );
    b.push_bind(q.to_string()).push(") then 10 else 0 end)");
    if !tsq.is_empty() {
        b.push(" + ts_rank(m.search, to_tsquery('simple', ")
            .push_bind(tsq.to_string())
            .push(")) * 4");
    }
    b.push(" + public.similarity(m.name, ")
        .push_bind(q.to_string())
        .push(") * 2 + (case when m.name ilike ")
        .push_bind(format!("%{}%", like_escape(q)))
        .push(format!(
            " then 1 else 0 end) + ln(1 + coalesce(u.used_by, 0)) * {USE_WEIGHT}"
        ));
    if structural.on() {
        // The weight of the query's mentions the statement names, as a share of all of them.
        b.push(" + ");
        push_constant_weight(b, structural.resolved);
        b.push(" * ")
            .push_bind(structural.weight / structural.resolved.total().max(f64::MIN_POSITIVE));
    }
    b.push(
        ")::float8 as score
            from m left join web_usage_stats u on u.name = m.name",
    );
    if structural.on() {
        b.push(" left join statement_shapes sh on sh.declaration_id = m.decl");
    }
    b.push(")");
}

/// The summed weight of the groups of `resolved` that `sh.constants` names: one array overlap
/// per group, which the planner evaluates without unnesting anything.
fn push_constant_weight(b: &mut QueryBuilder<'_, Postgres>, resolved: &Resolved) {
    b.push("(0");
    for (names, weight, _) in &resolved.groups {
        b.push(" + (case when sh.constants && ")
            .push_bind(names.clone())
            .push("::text[] then ")
            .push_bind(*weight)
            .push("::float8 else 0 end)");
    }
    b.push(")");
}

/// Search listed theorems. `q` may be words, symbols, a Lean name or the start of one
/// (`query::Parsed`). Theorems that match every word come first. When none does, the query is
/// searched with a misspelt word corrected, and when that finds nothing either, theorems that
/// match some of the words.
pub async fn search(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    after: Option<SearchKey>,
    limit: i64,
) -> Result<Results, sqlx::Error> {
    search_as(pool, q, filters, after, limit, true).await
}

/// [`search`], with `correct` false searching the query only as typed.
pub async fn search_as(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    after: Option<SearchKey>,
    limit: i64,
    correct: bool,
) -> Result<Results, sqlx::Error> {
    search_lanes(pool, q, filters, after, limit, correct, Lanes::default()).await
}

/// [`search_as`] with the lanes given. Theorems that name the constants the query mentions are
/// found besides the word matches and rank higher the more of its rare constants they name; the
/// stages (every word, a corrected spelling, some words) follow the word matches only.
pub async fn search_lanes(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    after: Option<SearchKey>,
    limit: i64,
    correct: bool,
    lanes: Lanes,
) -> Result<Results, sqlx::Error> {
    let q = q.trim();
    let parsed = Parsed::parse(q);
    let resolved = if lanes.structural > 0.0 {
        constants::resolve(pool, &constants::mentions(q)).await
    } else {
        Resolved::default()
    };
    let structural = Structural {
        resolved: &resolved,
        weight: lanes.structural,
    };
    let mut r = ranked(pool, q, &parsed.all(), filters, &structural, after, limit).await?;
    let mut partial = false;
    let mut corrected = None;
    if r.lexical == 0
        && correct
        && let Some(c) = correction(pool, q, &parsed).await
    {
        let rc = ranked(
            pool,
            &c,
            &Parsed::parse(&c).all(),
            filters,
            &structural,
            after,
            limit,
        )
        .await?;
        if rc.lexical > 0 {
            r = rc;
            corrected = Some(c);
        }
    }
    if r.lexical == 0 && parsed.len() > 1 {
        r = ranked(pool, q, &parsed.any(), filters, &structural, after, limit).await?;
        partial = true;
    }
    let Ranked {
        mut hits,
        total,
        capped,
        ..
    } = r;
    let more = hits.len() as i64 > limit;
    hits.truncate(limit as usize);
    let next = if more {
        hits.last().map(|(id, score)| SearchKey {
            score: *score,
            id: *id,
        })
    } else {
        None
    };
    let ids: Vec<Uuid> = hits.iter().map(|(id, _)| *id).collect();
    let rows = rows_in_order(pool, &ids).await?;
    Ok(Results {
        rows,
        total,
        capped,
        partial,
        corrected,
        next,
    })
}

/// Words of the vocabulary (`web_search_words`) near each word of a query that starts none of
/// them. A word starts a vocabulary word when it is one or is the start of one, so a word being
/// typed is never corrected.
const CORRECT_SQL: &str = "select t.term, (
        select w.word from web_search_words w
        where w.word operator(public.%) t.term
        order by w.word operator(public.<->) t.term, w.n desc, w.word limit 1) as near
    from unnest($1::text[]) t(term)
    where not exists (
        select 1 from web_search_words v
        where v.word collate \"C\" >= t.term collate \"C\"
          and v.word collate \"C\" < (t.term || chr(1114111)) collate \"C\")";

/// The query with each misspelt word replaced by the nearest word the registry's names,
/// titles and docstrings use, or `None` when no word needs it. Words shorter than four letters
/// are left as typed. A failure here leaves the query as typed: it never fails a search.
pub async fn correction(pool: &PgPool, q: &str, parsed: &Parsed) -> Option<String> {
    let words: Vec<String> = parsed
        .typed()
        .iter()
        .filter(|w| w.len() >= 4 && w.chars().all(|c| c.is_ascii_lowercase()))
        .cloned()
        .collect();
    if words.is_empty() {
        return None;
    }
    let rows: Vec<(String, Option<String>)> = match sqlx::query_as(CORRECT_SQL)
        .bind(&words)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "looking up a spelling failed");
            return None;
        }
    };
    let mut out = q.to_string();
    for (word, near) in rows {
        if let Some(near) = near {
            out = query::replace_word(&out, &word, &near);
        }
    }
    (out != q).then_some(out)
}

/// Load theorem rows for ids, keeping the order of `ids`.
pub async fn rows_in_order(pool: &PgPool, ids: &[Uuid]) -> Result<Vec<TheoremRow>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(vec![]);
    }
    let sql = format!("{ROW_SELECT} where t.id = any($1)");
    let mut rows: Vec<TheoremRow> = sqlx::query_as(&sql).bind(ids).fetch_all(pool).await?;
    rows.sort_by_key(|r| ids.iter().position(|i| *i == r.id).unwrap_or(usize::MAX));
    Ok(rows)
}

#[cfg(test)]
mod tests {

    #[test]
    fn the_search_vector_numbers_its_parameters() {
        assert_eq!(super::search_vector_sql(1), super::SEARCH_VECTOR_SQL);
        let v = super::search_vector_sql(5);
        for k in 5..=8 {
            assert!(v.contains(&format!("${k}")), "{v}");
        }
        assert!(!v.contains("$1,") && !v.contains("$4)"), "{v}");
    }

    use super::words;

    #[test]
    fn a_title_is_the_first_paragraph() {
        assert_eq!(
            super::title_of(Some("  Euclid's theorem.\nIn this form.\n\nMore.")),
            Some("Euclid's theorem.\nIn this form.")
        );
        assert_eq!(super::title_of(Some(" \n ")), None);
        assert_eq!(super::title_of(None), None);
    }

    #[test]
    fn search_keys_round_trip() {
        let k = super::SearchKey {
            score: 1.234_567_890_123_456_7,
            id: uuid::Uuid::nil(),
        };
        assert_eq!(super::SearchKey::decode(&k.encode()), Some(k));
        assert_eq!(
            super::SearchKey::decode("nan_00000000-0000-0000-0000-000000000000"),
            None
        );
        assert_eq!(super::SearchKey::decode("1.0"), None);
    }

    #[test]
    fn splits_lean_names() {
        assert_eq!(words("Nat.Prime.two_le"), "Nat Prime two le");
        assert_eq!(
            words("ZMod.pow_card_sub_one_eq_one"),
            "ZMod pow card sub one eq one"
        );
        assert_eq!(words("isCompact"), "is Compact");
        assert_eq!(words("  prime   two "), "prime two");
    }
}

/// What `find_statement` found for a statement.
#[derive(Debug, Clone, Default)]
pub struct StatementMatches {
    /// Why the text does not read as a Lean statement; nothing was compared then.
    pub problem: Option<String>,
    /// Listed theorems whose statement has exactly this SHA-256: the same type about the same
    /// definitions (`theorems.statement_sha256`, docs/verification.md, "Hashes").
    pub by_statement: Vec<TheoremRow>,
    /// Listed theorems whose exported type has exactly this SHA-256.
    pub by_hash: Vec<TheoremRow>,
    /// Candidates: listed theorems whose statement has the same shape, binder types included
    /// (`statement::shape`): the same text once the name, bound variable names and notation are
    /// set aside. The text can leave out types Lean infers, so this is never the same statement.
    pub by_shape: Vec<TheoremRow>,
    /// Candidates: close listed statements with their similarity from 0 to 1, best first. They
    /// include statements whose shape agrees once a binder type one side leaves out is set aside.
    pub similar: Vec<(TheoremRow, f64)>,
    /// Candidates: listed theorems whose statement reads as the negation of this one, or whose
    /// statement this one reads as negating, by shape (`statement::Relation::Negation`).
    pub negations: Vec<TheoremRow>,
}

/// The least similarity a close statement needs to be shown.
pub const SIMILAR_AT_LEAST: f64 = 0.5;

/// The statement part of a Lean declaration, without its doc comment, attributes, modifiers,
/// `theorem Name` and proof, and with whitespace collapsed: `@[simp] theorem foo (n : ℕ) : n = n :=
/// by simp` gives `(n : ℕ) : n = n`.
pub fn statement_key(text: &str) -> String {
    let mut t = text.trim();
    loop {
        if let Some(rest) = t.strip_prefix("/--").or_else(|| t.strip_prefix("/-!")) {
            match rest.find("-/") {
                Some(e) => t = rest[e + 2..].trim_start(),
                None => break,
            }
        } else if let Some(rest) = t.strip_prefix("@[") {
            match rest.find(']') {
                Some(e) => t = rest[e + 1..].trim_start(),
                None => break,
            }
        } else if let Some(rest) = [
            "private",
            "protected",
            "noncomputable",
            "nonrec",
            "unsafe",
            "partial",
        ]
        .iter()
        .find_map(|m| keyword(t, m))
        {
            t = rest;
        } else {
            break;
        }
    }
    for kw in ["theorem", "lemma", "example"] {
        if let Some(rest) = keyword(t, kw) {
            t = rest;
            if kw != "example" {
                t = t[name_end(t)..].trim_start();
            }
            break;
        }
    }
    if let Some(i) = t.find(":=") {
        t = &t[..i];
    }
    let t = t.trim().trim_end_matches(" where").trim();
    let collapsed = t.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim_start_matches(": ").to_string()
}

/// `t` after the word `kw` and the whitespace that must follow it.
fn keyword<'a>(t: &'a str, kw: &str) -> Option<&'a str> {
    let rest = t.strip_prefix(kw)?;
    rest.starts_with(char::is_whitespace)
        .then(|| rest.trim_start())
}

/// Where a declaration name at the start of `t` ends: at whitespace, a binder or a colon outside
/// `«»`, so that `«my theorem» (n : ℕ)` loses all of its name.
fn name_end(t: &str) -> usize {
    let mut quoted = false;
    for (i, c) in t.char_indices() {
        match c {
            '«' => quoted = true,
            '»' => quoted = false,
            c if !quoted && (c.is_whitespace() || matches!(c, '(' | '{' | '[' | ':' | '⦃')) => {
                return i;
            }
            _ => {}
        }
    }
    t.len()
}

/// Is this a SHA-256 in hex?
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// "Has this been proved already?": exact matches by hash, then candidates from the text:
/// theorems whose statement has the same shape, close statements with a score, and statements
/// that read as its negation. At most `limit` of each.
///
/// Candidates come from three indexes: `web_declarations_statement_key` for the same text,
/// `statement_shapes` for the same shape and for negations, with binder types and without them,
/// and the GIN index on `theorems.search` for close statements that share the statement's words
/// (at most `MATCH_CAP`; shapes are computed for those candidates only).
///
/// The structural lane adds the theorems that name the statement's rare constants
/// ([`super::constants`]), those naming the most of them first, compared like the others.
///
/// The text lanes read only stored statements up to [`MAX_STATEMENT_BYTES`]. A theorem with a
/// longer statement is found by its hashes only.
pub async fn find_statement(
    pool: &PgPool,
    statement: Option<&str>,
    type_sha256: Option<&str>,
    statement_sha256: Option<&str>,
    limit: i64,
) -> Result<StatementMatches, sqlx::Error> {
    find_statement_lanes(
        pool,
        statement,
        type_sha256,
        statement_sha256,
        limit,
        Lanes::default(),
    )
    .await
}

/// [`find_statement`] with the lanes given.
pub async fn find_statement_lanes(
    pool: &PgPool,
    statement: Option<&str>,
    type_sha256: Option<&str>,
    statement_sha256: Option<&str>,
    limit: i64,
    lanes: Lanes,
) -> Result<StatementMatches, sqlx::Error> {
    use super::statement::{Relation, compare, shapes, similarity};
    let mut m = StatementMatches::default();
    if let Some(h) = statement_sha256.filter(|h| is_sha256(h)) {
        let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
            "select t.id from theorems t
             where t.statement_sha256 = $1 and t.status in {LISTED_SQL} and t.visibility = 'public'
             order by t.first_verified_at desc limit $2"
        ))
        .bind(h.to_ascii_lowercase())
        .bind(limit)
        .fetch_all(pool)
        .await?;
        m.by_statement = rows_in_order(pool, &ids).await?;
    }
    if let Some(h) = type_sha256.filter(|h| is_sha256(h)) {
        let ids: Vec<Uuid> = sqlx::query_scalar(&format!(
            "select t.id from theorems t join declarations d on d.id = t.latest_declaration_id
             where d.type_sha256 = $1 and t.status in {LISTED_SQL} and t.visibility = 'public'
             order by t.first_verified_at desc limit $2"
        ))
        .bind(h.to_ascii_lowercase())
        .bind(limit)
        .fetch_all(pool)
        .await?;
        let known: Vec<Uuid> = m.by_statement.iter().map(|r| r.id).collect();
        m.by_hash = rows_in_order(pool, &ids)
            .await?
            .into_iter()
            .filter(|r| !known.contains(&r.id))
            .collect();
    }
    let Some(raw) = statement else {
        return Ok(m);
    };
    if let Some(p) = super::statement::problem(raw) {
        m.problem = Some(p);
        return Ok(m);
    }
    let text = statement_key(raw);
    let bare = text.trim_start_matches(':').trim().to_string();
    let wanted = shapes(raw);
    let known: Vec<Uuid> = m
        .by_statement
        .iter()
        .chain(&m.by_hash)
        .map(|r| r.id)
        .collect();
    let mut found = Found {
        known,
        ..Found::default()
    };
    let same_text: Vec<Uuid> = sqlx::query_scalar(&format!(
        "select t.id from declarations d join theorems t on t.latest_declaration_id = d.id
         where md5(regexp_replace(trim(leading ': ' from trim(d.type_text)), '\\s+', ' ', 'g')) = md5($1)
           and octet_length(d.type_text) <= $3
           and t.status in {LISTED_SQL} and t.visibility = 'public'
         limit $2"
    ))
    .bind(&bare)
    .bind(limit)
    .bind(MAX_BYTES)
    .fetch_all(pool)
    .await?;
    for id in same_text {
        found.file(id, Some(Relation::Same), 1.0);
    }
    if let Some(w) = &wanted {
        super::shapes::index_pending(pool, PENDING_PER_LOOKUP).await?;
        // The same shape, then shapes without binder types, compared with them in Rust.
        let wide = (limit * 5).min(250);
        let inner = w.negated();
        let mut lookups = vec![
            ("shape_md5", w.strict.clone(), limit),
            ("negates_md5", w.strict.clone(), limit),
            ("loose_md5", w.loose.clone(), wide),
            ("negates_loose_md5", w.loose.clone(), wide),
        ];
        if let Some(inner) = &inner {
            lookups.push(("shape_md5", inner.strict.clone(), limit));
            lookups.push(("loose_md5", inner.loose.clone(), wide));
        }
        for (column, shape, n) in lookups {
            for (id, ty) in by_shape(pool, column, &shape, n).await? {
                if let Some(theirs) = shapes(&ty) {
                    found.file(
                        id,
                        compare(w, &theirs),
                        similarity(&w.strict, &theirs.strict),
                    );
                }
            }
        }
    }
    if lanes.structural > 0.0
        && let Some(w) = &wanted
    {
        let resolved = constants::resolve(pool, &constants::mentions(&bare)).await;
        if let Some(rare) = resolved.rare(STRUCTURAL_CAP) {
            let mut b: QueryBuilder<Postgres> = QueryBuilder::new(
                "select t.id, coalesce(d.type_text, '') from statement_shapes sh
                 join theorems t on t.latest_declaration_id = sh.declaration_id
                 join declarations d on d.id = sh.declaration_id
                 where octet_length(d.type_text) <= ",
            );
            b.push_bind(MAX_BYTES).push(" and sh.constants && ");
            b.push_bind(rare).push(format!(
                "::text[] and t.status in {LISTED_SQL} and t.visibility = 'public' order by "
            ));
            push_constant_weight(&mut b, &resolved);
            b.push(" desc, t.id limit ").push_bind(STATEMENT_CANDIDATES);
            let rows: Vec<(Uuid, String)> = b.build_query_as().fetch_all(pool).await?;
            for (id, ty) in rows {
                if let Some(b) = shapes(&ty) {
                    let s = similarity(&w.strict, &b.strict);
                    match compare(w, &b) {
                        None if s >= SIMILAR_AT_LEAST => found.file(id, Some(Relation::Agrees), s),
                        r => found.file(id, r, s),
                    }
                }
            }
        }
    }
    let words = match &wanted {
        Some(w) => super::statement::words(&w.strict),
        None => statement_tokens(&bare),
    };
    for joiner in [" & ", " | "] {
        if words.is_empty() || found.same.len() as i64 >= limit && found.close.len() as i64 >= limit
        {
            break;
        }
        let tsq = words
            .iter()
            .map(|t| format!("'{t}'"))
            .collect::<Vec<_>>()
            .join(joiner);
        let rows: Vec<(Uuid, String)> = sqlx::query_as(&format!(
            "select t.id, coalesce(d.type_text, '') from theorems t
             join declarations d on d.id = t.latest_declaration_id
             where t.status in {LISTED_SQL} and t.visibility = 'public' and t.search @@ to_tsquery('simple', $1)
               and octet_length(d.type_text) <= $2
             limit {MATCH_CAP}"
        ))
        .bind(&tsq)
        .bind(MAX_BYTES)
        .fetch_all(pool)
        .await?;
        for (id, ty) in rows {
            if let (Some(a), Some(b)) = (&wanted, shapes(&ty)) {
                let s = similarity(&a.strict, &b.strict);
                match compare(a, &b) {
                    None if s >= SIMILAR_AT_LEAST => found.file(id, Some(Relation::Agrees), s),
                    r => found.file(id, r, s),
                }
            }
        }
    }
    let Found {
        mut same,
        mut close,
        mut negations,
        ..
    } = found;
    same.truncate(limit as usize);
    negations.truncate(limit as usize);
    m.by_shape = rows_in_order(pool, &same).await?;
    m.negations = rows_in_order(pool, &negations).await?;
    close.sort_by(|a, b| b.1.total_cmp(&a.1));
    close.truncate(limit as usize);
    let ids: Vec<Uuid> = close.iter().map(|(i, _)| *i).collect();
    let rows = rows_in_order(pool, &ids).await?;
    m.similar = rows
        .into_iter()
        .filter_map(|r| {
            let s = close.iter().find(|(i, _)| *i == r.id)?.1;
            Some((r, s))
        })
        .collect();
    Ok(m)
}

/// The candidates a statement lookup has found so far, each in one list only.
#[derive(Default)]
struct Found {
    /// Hash matches, which no list repeats.
    known: Vec<Uuid>,
    same: Vec<Uuid>,
    close: Vec<(Uuid, f64)>,
    negations: Vec<Uuid>,
}

impl Found {
    /// File `id` by how its shape relates to the statement asked about, `Agrees` standing for any
    /// close statement; `score` is its similarity.
    fn file(&mut self, id: Uuid, relation: Option<super::statement::Relation>, score: f64) {
        use super::statement::Relation;
        if self.known.contains(&id)
            || self.same.contains(&id)
            || self.negations.contains(&id)
            || self.close.iter().any(|(c, _)| *c == id)
        {
            return;
        }
        match relation {
            Some(Relation::Same) => self.same.push(id),
            Some(Relation::Negation) => self.negations.push(id),
            Some(Relation::Agrees) => self.close.push((id, score)),
            None => {}
        }
    }
}

/// Queued shapes a lookup computes first, so that a theorem recorded a moment ago is found.
const PENDING_PER_LOOKUP: i64 = 500;

/// Listed theorems whose stored shape (`column` of `statement_shapes`) is `shape`, newest first,
/// with their statement text.
async fn by_shape(
    pool: &PgPool,
    column: &str,
    shape: &str,
    limit: i64,
) -> Result<Vec<(Uuid, String)>, sqlx::Error> {
    let column = match column {
        "negates_md5" => "negates_md5",
        "loose_md5" => "loose_md5",
        "negates_loose_md5" => "negates_loose_md5",
        _ => "shape_md5",
    };
    sqlx::query_as(&format!(
        "select t.id, coalesce(d.type_text, '') from statement_shapes s
         join theorems t on t.latest_declaration_id = s.declaration_id
         join declarations d on d.id = s.declaration_id
         where s.{column} = md5($1) and octet_length(d.type_text) <= $3
           and t.status in {LISTED_SQL} and t.visibility = 'public'
         order by t.first_verified_at desc nulls last, t.id limit $2"
    ))
    .bind(shape)
    .bind(limit)
    .bind(MAX_BYTES)
    .fetch_all(pool)
    .await
}

/// The words of a statement that say what it is about: names and words of three or more letters
/// or digits, at most eight, longest first. Bound variables and symbols are left out.
pub fn statement_tokens(statement: &str) -> Vec<String> {
    const COMMON: &[&str] = &[
        "fun", "Type", "Prop", "Sort", "then", "else", "have", "show", "from",
    ];
    let mut out: Vec<String> = Vec::new();
    for w in words(statement).split_whitespace() {
        let t: String = w.chars().filter(|c| c.is_alphanumeric()).collect();
        if t.chars().count() >= 3
            && t.chars().any(char::is_alphabetic)
            && !COMMON.contains(&t.as_str())
            && !out.iter().any(|o| o.eq_ignore_ascii_case(&t))
        {
            out.push(t);
        }
    }
    out.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
    out.truncate(8);
    out.into_iter().map(|t| t.to_lowercase()).collect()
}

#[cfg(test)]
mod statement_tests {
    use super::*;

    #[test]
    fn statement_keys() {
        assert_eq!(
            statement_key("theorem foo (n : ℕ) :\n    n = n := by simp"),
            "(n : ℕ) : n = n"
        );
        assert_eq!(
            statement_key("theorem bar : 2 ^ 10 = 1024 := by decide"),
            "2 ^ 10 = 1024"
        );
        assert_eq!(
            statement_key("  ∀ n : ℕ,  n + 0 = n "),
            "∀ n : ℕ, n + 0 = n"
        );
        assert!(is_sha256(&"a".repeat(64)));
        assert_eq!(
            statement_tokens("(p : ℕ) (hp : p.Prime) : 2 ≤ p"),
            vec!["prime".to_string()]
        );
        assert!(statement_tokens("∀ n : ℕ, n + 0 = n").is_empty());
        assert!(!is_sha256("abc"));
    }
}
