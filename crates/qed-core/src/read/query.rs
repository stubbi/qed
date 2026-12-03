//! The search language and the filters every theorem list and search shares.
//!
//! A query is words and qualifiers: `prime mentions:Real.sin mentions:Real.pi project:mathlib
//! status:verified axiom:Classical.choice field:mathematics/number-theory`. [`parse`] splits the
//! text; [`Filters::combine`] adds the qualifiers to the filters a caller passed as parameters;
//! [`Filters::push_sql`] narrows `theorems t` by them; [`explain`] says, for each result, what it
//! matched. The site's search box, `GET /api/v1/theorems` and the MCP tool `search_theorems` all go
//! through this module, so a qualifier means the same everywhere.
//!
//! `mentions:` reads `declarations.statement_constants`: the constants the statement mentions, as
//! the run read them from the exported type (`migrations/3080_statement_constants.sql`). A theorem
//! whose latest declaration has none recorded is never shown as matching; [`unsearched`] counts
//! such theorems so that a search can say how many it could not look at.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::{LISTED, LISTED_SQL, fields};

/// A qualifier's name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Key {
    /// A constant the statement mentions. Repeated or comma-separated: every one must appear.
    Mentions,
    /// A project slug.
    Project,
    /// `verified` or `conditional`.
    Status,
    /// An axiom the theorem rests on. Repeated or comma-separated: it rests on every one.
    Axiom,
    /// A field or area id.
    Field,
}

impl Key {
    /// Every qualifier, in the order filters are written and shown.
    pub const ALL: [Key; 5] = [
        Key::Project,
        Key::Field,
        Key::Status,
        Key::Mentions,
        Key::Axiom,
    ];

    /// The name as written before the colon, and as the URL parameter.
    pub fn name(self) -> &'static str {
        match self {
            Key::Mentions => "mentions",
            Key::Project => "project",
            Key::Status => "status",
            Key::Axiom => "axiom",
            Key::Field => "field",
        }
    }

    fn parse(s: &str) -> Option<Key> {
        Key::ALL.into_iter().find(|k| k.name() == s)
    }

    /// One example of the qualifier, for the next step of an error.
    fn example(self) -> &'static str {
        match self {
            Key::Mentions => "mentions:Real.sin",
            Key::Project => "project:mathlib",
            Key::Status => "status:verified",
            Key::Axiom => "axiom:Classical.choice",
            Key::Field => "field:mathematics/number-theory",
        }
    }

    /// Whether the qualifier takes several values.
    fn is_list(self) -> bool {
        matches!(self, Key::Mentions | Key::Axiom)
    }
}

/// The qualifiers as a sentence, for the next step of an error.
const QUALIFIERS: &str = "The qualifiers are mentions:, project:, status:, axiom: and field:.";

/// At most this many constants in `mentions` and axioms in `axiom`.
pub const MAX_NAMES: usize = 20;

/// The longest name a qualifier takes, in bytes.
const MAX_NAME_BYTES: usize = 1024;

/// One qualifier as written: its key, one value, and where it starts (a character position
/// counted from 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Qualifier {
    pub key: Key,
    pub value: String,
    pub at: usize,
}

/// A query as written: its words, and its qualifiers in order, one per value.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Parsed {
    /// The text without its qualifiers. Without qualifiers, the trimmed text as given.
    pub words: String,
    pub qualifiers: Vec<Qualifier>,
}

impl Parsed {
    /// Where the qualifier `key:value` starts, when the text has it.
    pub fn position(&self, key: Key, value: &str) -> Option<usize> {
        self.qualifiers
            .iter()
            .find(|q| q.key == key && q.value == value)
            .map(|q| q.at)
    }
}

/// Why a query or a filter was refused: what, where, and what to write instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryError {
    /// The qualifier or parameter that failed.
    pub key: Option<Key>,
    /// Where in the text it failed: a character position counted from 1. None for a parameter.
    pub at: Option<usize>,
    pub message: String,
    pub next: String,
    pub did_you_mean: Vec<String>,
    /// True when the query names something QED does not have (a project, a constant, an axiom),
    /// rather than something written wrongly.
    pub unknown: bool,
}

impl QueryError {
    fn new(key: Option<Key>, at: Option<usize>, message: String, next: String) -> QueryError {
        QueryError {
            key,
            at,
            message,
            next,
            did_you_mean: Vec::new(),
            unknown: false,
        }
    }

    /// ` (character 17)` when the value is in the text, nothing for a parameter.
    fn place(at: Option<usize>) -> String {
        at.map(|at| format!(" (character {at})"))
            .unwrap_or_default()
    }

    /// `name` is a well formed value that QED has nothing for: no listed theorem's statement
    /// mentions the constant, no listed theorem rests on the axiom. `unsearched` listed theorems
    /// have no statement constants recorded, so for them QED cannot say.
    pub fn unknown_name(
        key: Key,
        name: &str,
        parsed: Option<&Parsed>,
        unsearched: i64,
    ) -> QueryError {
        let at = parsed.and_then(|p| p.position(key, name));
        let place = QueryError::place(at);
        let (message, next) = match key {
            Key::Axiom => (
                format!("No theorem QED lists rests on the axiom {name}{place}."),
                "Give the axiom's full Lean name, such as axiom:Classical.choice or axiom:Lean.ofReduceBool. A theorem page lists the axioms it rests on.".to_string(),
            ),
            _ if unsearched > 0 => (
                format!(
                    "No statement whose constants QED has recorded mentions {name}{place}."
                ),
                format!(
                    "Give the constant's full Lean name as the statement has it, such as mentions:Real.sin or mentions:Nat.Prime. {} listed theorems were recorded before QED kept the constants of statements, and mentions: does not search them until they are recorded again.",
                    thousands(unsearched)
                ),
            ),
            _ => (
                format!("No statement QED lists mentions {name}{place}."),
                "Give the constant's full Lean name as the statement has it, such as mentions:Real.sin or mentions:Nat.Prime.".to_string(),
            ),
        };
        let mut e = QueryError::new(Some(key), at, message, next);
        e.unknown = true;
        e
    }
}

/// `12,345`, as the site writes counts.
fn thousands(v: i64) -> String {
    let s = v.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && c.is_ascii_digit() && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// A piece of the text between spaces, and where it starts.
struct Token {
    text: String,
    at: usize,
}

/// Split on whitespace, keeping a `«…»` part of a Lean name whole even when it has spaces.
fn tokens(q: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut at = 0;
    let mut quoted = false;
    for (i, c) in q.chars().enumerate() {
        if c.is_whitespace() && !quoted {
            if !cur.is_empty() {
                out.push(Token {
                    text: std::mem::take(&mut cur),
                    at,
                });
            }
            continue;
        }
        if cur.is_empty() {
            at = i + 1;
        }
        match c {
            '«' => quoted = true,
            '»' => quoted = false,
            _ => {}
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(Token { text: cur, at });
    }
    out
}

/// Split `s` at `sep` outside `«…»`.
fn split_outside_quotes(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '«' => quoted = true,
            '»' => quoted = false,
            c if c == sep && !quoted => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// A full Lean name as the export writes it: parts separated by dots, none empty, a `«…»` part
/// closed, no space outside one.
pub fn is_lean_name(s: &str) -> bool {
    if s.is_empty() || s.len() > MAX_NAME_BYTES {
        return false;
    }
    let mut quoted = false;
    for c in s.chars() {
        match c {
            '«' if quoted => return false,
            '«' => quoted = true,
            '»' if !quoted => return false,
            '»' => quoted = false,
            c if !quoted && (c.is_whitespace() || c.is_control() || c == ',') => return false,
            _ => {}
        }
    }
    !quoted
        && split_outside_quotes(s, '.')
            .iter()
            .all(|p| !p.is_empty() && *p != "«»")
}

/// Edit distance, for "did you mean" on qualifier names (a handful of ASCII letters).
fn distance(a: &str, b: &str) -> usize {
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.chars().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != *cb);
            cur.push(sub.min(prev[j + 1] + 1).min(cur[j] + 1));
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The qualifier someone probably meant by `key:`, when it is close to one. Anything else with a
/// colon (`n:ℕ`, `https:`) stays words.
fn near_key(key: &str) -> Option<Key> {
    let n = key.chars().count();
    Key::ALL.into_iter().find(|k| {
        let name = k.name();
        (n >= 3 && name.starts_with(key))
            || (n >= 4 && (key.starts_with(name) || distance(key, name) <= 2))
    })
}

/// Split a query into words and qualifiers. A qualifier is `name:value` with a name from
/// [`Key::ALL`] in any letter case; `mentions:` and `axiom:` take a comma-separated list. A word
/// that looks like a misspelt qualifier (`mention:Real.sin`) is refused with the right spelling;
/// any other text with a colon is words. Values are checked for form here; whether QED has the
/// project, field, constant or axiom is the caller's to ask.
pub fn parse(q: &str) -> Result<Parsed, QueryError> {
    let mut words: Vec<String> = Vec::new();
    let mut qualifiers: Vec<Qualifier> = Vec::new();
    for t in tokens(q) {
        let Some((raw_key, value)) = t.text.split_once(':') else {
            words.push(t.text);
            continue;
        };
        if raw_key.is_empty() || !raw_key.chars().all(|c| c.is_ascii_alphabetic()) {
            words.push(t.text);
            continue;
        }
        let lower = raw_key.to_ascii_lowercase();
        let Some(key) = Key::parse(&lower) else {
            if let Some(k) = near_key(&lower) {
                let mut e = QueryError::new(
                    None,
                    Some(t.at),
                    format!("{raw_key}: (character {}) is not a qualifier.", t.at),
                    format!("Write {}. {QUALIFIERS}", k.example()),
                );
                e.did_you_mean = vec![format!("{}:", k.name())];
                return Err(e);
            }
            words.push(t.text);
            continue;
        };
        if value.is_empty() {
            return Err(QueryError::new(
                Some(key),
                Some(t.at),
                format!("{}: (character {}) has no value.", key.name(), t.at),
                format!(
                    "Write the value right after the colon, without a space: {}.",
                    key.example()
                ),
            ));
        }
        // Where each value starts: after the key, the colon and the values before it.
        let mut at = t.at + raw_key.chars().count() + 1;
        let values = if key.is_list() {
            split_outside_quotes(value, ',')
        } else {
            vec![value]
        };
        for (i, v) in values.into_iter().enumerate() {
            // An empty value is a comma with nothing on one side: point at that comma.
            let check_at = if v.is_empty() && i > 0 { at - 1 } else { at };
            check_value(key, v, check_at)?;
            qualifiers.push(Qualifier {
                key,
                value: v.to_string(),
                at,
            });
            at += v.chars().count() + 1;
        }
    }
    let words = if qualifiers.is_empty() {
        q.trim().to_string()
    } else {
        words.join(" ")
    };
    Ok(Parsed { words, qualifiers })
}

/// Check one value's form. `at` is where the value starts.
fn check_value(key: Key, v: &str, at: usize) -> Result<(), QueryError> {
    let place = format!("{v} (character {at})");
    match key {
        Key::Mentions | Key::Axiom if !is_lean_name(v) => Err(QueryError::new(
            Some(key),
            Some(at),
            if v.is_empty() {
                format!(
                    "{}: has an empty name next to the comma at character {at}.",
                    key.name()
                )
            } else {
                format!("{place} is not a Lean name.")
            },
            format!(
                "Give a full Lean name, such as {}; separate several with commas or repeat the qualifier. Write a part with spaces or commas as «…», as Lean does.",
                key.example()
            ),
        )),
        Key::Project if v.contains(',') => Err(QueryError::new(
            Some(key),
            Some(at),
            format!("project:{place} names more than one project."),
            "A theorem belongs to one project: give one slug, such as project:mathlib.".into(),
        )),
        Key::Status if !LISTED.contains(&v) => Err(status_error(v, Some(at))),
        Key::Field if fields::field(v).is_none() => Err(field_error(v, Some(at))),
        _ => Ok(()),
    }
}

fn status_error(v: &str, at: Option<usize>) -> QueryError {
    QueryError::new(
        Some(Key::Status),
        at,
        format!("{v}{} is not a status QED lists.", QueryError::place(at)),
        "Use status:verified or status:conditional. Theorems that are pending, failed, incomplete or unchecked are not listed.".into(),
    )
}

fn field_error(v: &str, at: Option<usize>) -> QueryError {
    let mut e = QueryError::new(
        Some(Key::Field),
        at,
        format!("There is no field {v}{}.", QueryError::place(at)),
        "Field ids look like mathematics/number-theory. /f and GET /api/v1/fields list them."
            .into(),
    );
    e.did_you_mean = fields::FIELDS
        .iter()
        .filter(|f| f.id.contains(v) || distance(f.id.rsplit('/').next().unwrap_or(f.id), v) <= 2)
        .take(3)
        .map(|f| f.id.to_string())
        .collect();
    e.unknown = true;
    e
}

/// What happens when a parameter and a qualifier of `q` set the same single-valued filter to
/// different values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// Refuse the query (the API: a caller sent both and should say which).
    Refuse,
    /// The qualifier wins (the search page: the form's lists show the filters in force, and what
    /// someone just typed in the box is the newer wish).
    QualifierWins,
}

/// What every theorem list and search can be narrowed by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    /// A project slug as the project has it (callers resolve the letter case first).
    pub project: Option<String>,
    /// A field or area id; an area's top-level field includes it.
    pub field: Option<String>,
    /// `verified` or `conditional`; both when unset.
    pub status: Option<String>,
    /// Constants every one of which the statement mentions.
    pub mentions: Vec<String>,
    /// Axioms every one of which the theorem rests on.
    pub axioms: Vec<String>,
    /// First verified at or after this time.
    pub first_verified_after: Option<DateTime<Utc>>,
    /// Last run at or after this time.
    pub verified_after: Option<DateTime<Utc>>,
    /// The listed theorems `mentions` and `axiom` select, when they are few: set by [`narrow`],
    /// never by callers.
    pub candidates: Option<Vec<Uuid>>,
}

/// When `mentions` and `axiom` select at most this many listed theorems, lists and searches read
/// them by id ([`narrow`]).
pub const NARROW_CAP: i64 = 5000;

/// One filter in force, as the search page shows it with a link that removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub key: Key,
    pub value: String,
}

impl Filters {
    /// Read a comma-separated list parameter (`mentions=Real.sin,Real.pi`), checking each name.
    pub fn list_param(key: Key, raw: &str) -> Result<Vec<String>, QueryError> {
        let mut out: Vec<String> = Vec::new();
        for v in split_outside_quotes(raw.trim(), ',') {
            let v = v.trim();
            if !is_lean_name(v) {
                return Err(QueryError::new(
                    Some(key),
                    None,
                    if v.is_empty() {
                        format!("{} has an empty name.", key.name())
                    } else {
                        format!("{} {v} is not a Lean name.", key.name())
                    },
                    format!(
                        "Give full Lean names separated by commas, such as {}={}.",
                        key.name(),
                        key.example().split_once(':').map(|x| x.1).unwrap_or("")
                    ),
                ));
            }
            if !out.iter().any(|o| o == v) {
                out.push(v.to_string());
            }
        }
        Ok(out)
    }

    /// Check a status or field given as a parameter.
    pub fn check_param(key: Key, v: &str) -> Result<(), QueryError> {
        match key {
            Key::Status if !LISTED.contains(&v) => Err(status_error(v, None)),
            Key::Field if fields::field(v).is_none() => Err(field_error(v, None)),
            _ => Ok(()),
        }
    }

    /// These filters with the qualifiers of `parsed` added. A single-valued filter given twice
    /// in the text with different values is refused; between a parameter and a qualifier,
    /// `conflict` decides. Lists are joined.
    pub fn combine(mut self, parsed: &Parsed, conflict: Conflict) -> Result<Filters, QueryError> {
        let given = self.clone();
        let mut seen: HashMap<Key, &Qualifier> = HashMap::new();
        for q in &parsed.qualifiers {
            let (slot, param) = match q.key {
                Key::Mentions => {
                    push_unique(&mut self.mentions, &q.value);
                    continue;
                }
                Key::Axiom => {
                    push_unique(&mut self.axioms, &q.value);
                    continue;
                }
                Key::Project => (&mut self.project, &given.project),
                Key::Status => (&mut self.status, &given.status),
                Key::Field => (&mut self.field, &given.field),
            };
            if let Some(first) = seen.get(&q.key)
                && first.value != q.value
            {
                return Err(QueryError::new(
                    Some(q.key),
                    Some(q.at),
                    format!(
                        "{}: is given twice: {} (character {}) and {} (character {}).",
                        q.key.name(),
                        first.value,
                        first.at,
                        q.value,
                        q.at
                    ),
                    format!("Keep one {}: qualifier.", q.key.name()),
                ));
            }
            seen.insert(q.key, q);
            if let Some(p) = param
                && !p.eq_ignore_ascii_case(&q.value)
                && conflict == Conflict::Refuse
            {
                return Err(QueryError::new(
                    Some(q.key),
                    Some(q.at),
                    format!(
                        "The query says {}:{} (character {}) and the {} parameter says {p}.",
                        q.key.name(),
                        q.value,
                        q.at,
                        q.key.name()
                    ),
                    format!(
                        "Give {} once: as a parameter or as a qualifier in the query.",
                        q.key.name()
                    ),
                ));
            }
            *slot = Some(q.value.clone());
        }
        for (key, list) in [(Key::Mentions, &self.mentions), (Key::Axiom, &self.axioms)] {
            if list.len() > MAX_NAMES {
                return Err(QueryError::new(
                    Some(key),
                    None,
                    format!("{} names {} constants or axioms.", key.name(), list.len()),
                    format!("Give at most {MAX_NAMES}."),
                ));
            }
        }
        Ok(self)
    }

    /// Whether any filter that `mentions:` or `axiom:` adds is in force: results then say what
    /// they matched.
    pub fn reads_declarations(&self) -> bool {
        !self.mentions.is_empty() || !self.axioms.is_empty()
    }

    /// Whether a query with these filters may run as a cached prepared statement. Not with
    /// `mentions` or `axiom`: a constant or axiom selects anything from one theorem to most of
    /// the registry, and a generic plan cannot tell which, so such a query is planned for its own
    /// values every time (measured in docs/web.md, "At millions of theorems").
    pub fn persistent(&self) -> bool {
        !self.reads_declarations()
    }

    /// Whether anything narrows the list at all.
    pub fn any(&self) -> bool {
        self.project.is_some()
            || self.field.is_some()
            || self.status.is_some()
            || self.reads_declarations()
            || self.first_verified_after.is_some()
            || self.verified_after.is_some()
    }

    /// The filters in force, one per value, in the order of [`Key::ALL`].
    pub fn active(&self) -> Vec<Active> {
        let mut out = Vec::new();
        for key in Key::ALL {
            let values: Vec<&String> = match key {
                Key::Project => self.project.iter().collect(),
                Key::Field => self.field.iter().collect(),
                Key::Status => self.status.iter().collect(),
                Key::Mentions => self.mentions.iter().collect(),
                Key::Axiom => self.axioms.iter().collect(),
            };
            out.extend(values.into_iter().map(|v| Active {
                key,
                value: v.clone(),
            }));
        }
        out
    }

    /// These filters without `a`.
    pub fn without(&self, a: &Active) -> Filters {
        let mut f = self.clone();
        match a.key {
            Key::Project => f.project = None,
            Key::Field => f.field = None,
            Key::Status => f.status = None,
            Key::Mentions => f.mentions.retain(|m| *m != a.value),
            Key::Axiom => f.axioms.retain(|m| *m != a.value),
        }
        f
    }

    /// The URL parameters of the five qualifier filters, in the order of [`Key::ALL`]: lists are
    /// joined with commas.
    pub fn params(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        for key in Key::ALL {
            let v = match key {
                Key::Project => self.project.clone(),
                Key::Field => self.field.clone(),
                Key::Status => self.status.clone(),
                Key::Mentions => Some(self.mentions.join(",")).filter(|s| !s.is_empty()),
                Key::Axiom => Some(self.axioms.join(",")).filter(|s| !s.is_empty()),
            };
            if let Some(v) = v {
                out.push((key.name(), v));
            }
        }
        out
    }

    /// The filters as SQL on `theorems t`: listed and public first, then each filter. Every
    /// predicate is one the indexes of `migrations/0101`–`0104` and `3080` serve.
    pub fn push_sql(&self, b: &mut QueryBuilder<'_, Postgres>) {
        b.push(format!(
            " t.status in {LISTED_SQL} and t.visibility = 'public'"
        ));
        if let Some(s) = self
            .status
            .as_ref()
            .filter(|s| LISTED.contains(&s.as_str()))
        {
            b.push(" and t.status = ").push_bind(s.clone());
        }
        if let Some(p) = &self.project {
            b.push(
                " and t.project_id = (select id from projects where visibility = 'public' and slug = ",
            )
            .push_bind(p.clone())
            .push(")");
        }
        if let Some(f) = &self.field {
            b.push(" and t.fields && ")
                .push_bind(fields::matching_ids(f));
        }
        if let Some(d) = self.first_verified_after {
            b.push(" and t.first_verified_at >= ").push_bind(d);
        }
        if let Some(d) = self.verified_after {
            b.push(" and t.last_verified_at >= ").push_bind(d);
        }
        if let Some(ids) = &self.candidates {
            b.push(" and t.id = any(").push_bind(ids.clone()).push(")");
        } else if self.reads_declarations() {
            b.push(
                " and exists (select 1 from declarations d where d.id = t.latest_declaration_id",
            );
            self.push_declaration_sql(b);
            b.push(")");
        }
    }

    /// The `mentions` and `axiom` predicates on `declarations d`. A declaration without recorded
    /// constants has `statement_constants` null, which no `@>` matches: its theorem is never
    /// shown as matching `mentions:`.
    fn push_declaration_sql(&self, b: &mut QueryBuilder<'_, Postgres>) {
        if !self.mentions.is_empty() {
            b.push(" and d.statement_constants @> ")
                .push_bind(self.mentions.clone())
                .push("::text[]");
        }
        if !self.axioms.is_empty() {
            b.push(" and d.axioms @> ")
                .push_bind(self.axioms.clone())
                .push("::text[]");
        }
    }
}

/// These filters, ready to run. With `mentions` or `axiom`, the listed theorems they select are
/// looked up first through the GIN indexes of `migrations/3080`, at most [`NARROW_CAP`] + 1 of
/// them. When there are no more than the cap, the list or search reads them by id. When there are
/// more, the filter is common and a list ordered by date meets its matches early. Without this,
/// the planner walks a date index hoping to meet a rare constant's theorems soon, and at 600,000
/// theorems a rare axiom took 3 s (docs/web.md, "At millions of theorems").
pub async fn narrow(pool: &PgPool, filters: &Filters) -> Result<Filters, sqlx::Error> {
    let mut f = filters.clone();
    if !f.reads_declarations() || f.candidates.is_some() {
        return Ok(f);
    }
    let mut b: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "select t.id from declarations d join theorems t on t.latest_declaration_id = d.id
         where t.status in {LISTED_SQL} and t.visibility = 'public'"
    ));
    f.push_declaration_sql(&mut b);
    b.push(" limit ").push_bind(NARROW_CAP + 1);
    let ids: Vec<Uuid> = b
        .build_query_scalar()
        .persistent(false)
        .fetch_all(pool)
        .await?;
    if ids.len() as i64 <= NARROW_CAP {
        f.candidates = Some(ids);
    }
    Ok(f)
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// How a search found a theorem by its name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameMatch {
    Exact,
    Prefix,
    LastPart,
}

impl NameMatch {
    pub fn as_str(self) -> &'static str {
        match self {
            NameMatch::Exact => "exact",
            NameMatch::Prefix => "prefix",
            NameMatch::LastPart => "last_part",
        }
    }
}

/// One word of the query and where a theorem has it: `name`, `title`, `docstring`, `statement`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordMatch {
    pub word: String,
    pub r#in: Vec<&'static str>,
}

/// What one result matched, read from what QED stored for it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Matched {
    pub name: Option<NameMatch>,
    pub words: Vec<WordMatch>,
    /// The constants of `mentions` its statement has: all of them, for a result.
    pub mentions: Vec<String>,
    /// The axioms of `axiom` it rests on: all of them, for a result.
    pub axioms: Vec<String>,
}

#[derive(FromRow)]
struct MatchedRow {
    id: Uuid,
    words: Vec<String>,
    mentions: Vec<String>,
    axioms: Vec<String>,
}

/// The weights `theorems.search` gives each part (`search::SEARCH_VECTOR_SQL`).
const PARTS: [(&str, &str); 4] = [
    ("A", "name"),
    ("B", "title"),
    ("C", "docstring"),
    ("D", "statement"),
];

/// For each of `ids`, what it matched: where its name, title, docstring and statement have each
/// of `terms`, and which constants and axioms of `filters` its latest declaration has. A term is
/// `(word, start)`: the word of the query and the word start the search looked for, letters and
/// digits only (`search::query_terms`). One query over the page's rows.
pub async fn explain(
    pool: &PgPool,
    ids: &[Uuid],
    terms: &[(String, String)],
    filters: &Filters,
) -> Result<HashMap<Uuid, Matched>, sqlx::Error> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    // Each start and part as `start:part`, kept when the part has a word with that start.
    let probes: Vec<String> = terms
        .iter()
        .flat_map(|(_, t)| PARTS.iter().map(move |(w, _)| format!("{t}:{w}")))
        .collect();
    let rows: Vec<MatchedRow> = sqlx::query_as(
        "select t.id,
                array(select p from unnest($2::text[]) p
                      where t.search @@ to_tsquery('simple',
                          '''' || split_part(p, ':', 1) || ''':*' || split_part(p, ':', 2))) as words,
                array(select c from unnest($3::text[]) c where c = any(d.statement_constants)) as mentions,
                array(select a from unnest($4::text[]) a where a = any(d.axioms)) as axioms
         from theorems t left join declarations d on d.id = t.latest_declaration_id
         where t.id = any($1)",
    )
    .bind(ids)
    .bind(&probes)
    .bind(&filters.mentions)
    .bind(&filters.axioms)
    .fetch_all(pool)
    .await?;
    let mut out = HashMap::new();
    for r in rows {
        let mut words: Vec<WordMatch> = Vec::new();
        for (word, t) in terms {
            let found: Vec<&'static str> = PARTS
                .iter()
                .filter(|(w, _)| r.words.iter().any(|p| *p == format!("{t}:{w}")))
                .map(|(_, part)| *part)
                .collect();
            if !found.is_empty() {
                words.push(WordMatch {
                    word: word.clone(),
                    r#in: found,
                });
            }
        }
        out.insert(
            r.id,
            Matched {
                name: None,
                words,
                mentions: r.mentions,
                axioms: r.axioms,
            },
        );
    }
    Ok(out)
}

/// The first constant of `mentions` or axiom of `axiom` that no listed theorem has: why a search
/// with these filters can find nothing. Asked only when a search found nothing, so that a
/// misspelt name gets an error rather than an empty page. Only listed, public theorems count, so
/// the answer says nothing about private runs.
pub async fn unknown_name(
    pool: &PgPool,
    filters: &Filters,
) -> Result<Option<(Key, String)>, sqlx::Error> {
    for (key, column, names) in [
        (Key::Mentions, "statement_constants", &filters.mentions),
        (Key::Axiom, "axioms", &filters.axioms),
    ] {
        for name in names {
            let found: bool = sqlx::query_scalar(&format!(
                "select exists (select 1 from declarations d join theorems t on t.latest_declaration_id = d.id
                                where d.{column} @> array[$1]::text[] and t.status in {LISTED_SQL}
                                  and t.visibility = 'public')"
            ))
            .bind(name)
            .persistent(false)
            .fetch_one(pool)
            .await?;
            if !found {
                return Ok(Some((key, name.clone())));
            }
        }
    }
    Ok(None)
}

/// Listed theorems, in one project or all, whose latest declaration has no statement constants
/// recorded: `mentions:` cannot search them. From the summary view
/// `web_statement_constants_stats`, refreshed with the others.
pub async fn unsearched(pool: &PgPool, project: Option<&str>) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        "select coalesce(sum(s.missing), 0)::bigint from web_statement_constants_stats s
         where $1::text is null
            or s.project_id = (select id from projects where visibility = 'public' and slug = $1)",
    )
    .bind(project)
    .fetch_one(pool)
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(s: &str) -> Parsed {
        parse(s).unwrap_or_else(|e| panic!("{s}: {e:?}"))
    }

    fn err(s: &str) -> QueryError {
        parse(s).expect_err(s)
    }

    #[test]
    fn qualifiers_and_words() {
        let p = q("prime  mentions:Real.sin mentions:Real.pi Project:mathlib two");
        assert_eq!(p.words, "prime two");
        let got: Vec<(Key, &str, usize)> = p
            .qualifiers
            .iter()
            .map(|x| (x.key, x.value.as_str(), x.at))
            .collect();
        assert_eq!(
            got,
            vec![
                (Key::Mentions, "Real.sin", 17),
                (Key::Mentions, "Real.pi", 35),
                (Key::Project, "mathlib", 51),
            ]
        );
        // Comma lists: each value starts where it is written.
        let p = q("mentions:Real.sin,Real.pi axiom:propext");
        assert_eq!(p.words, "");
        assert_eq!(p.qualifiers[1].value, "Real.pi");
        assert_eq!(p.qualifiers[1].at, 19);
        assert_eq!(p.qualifiers[2].key, Key::Axiom);
    }

    #[test]
    fn text_without_qualifiers_is_kept_as_given() {
        for s in [
            "theorem t (n : ℕ) : n + 0 = n",
            "  infinitely many primes ",
            "∀ n:ℕ, n = n",
            "https://qed.so/t/mathlib/Nat.Prime.two_le",
            "Nat.Prime.two_le:",
            "a : b",
        ] {
            assert_eq!(q(s).words, s.trim(), "{s}");
            assert!(q(s).qualifiers.is_empty(), "{s}");
        }
    }

    #[test]
    fn lean_names_with_quoted_parts() {
        let p = q("mentions:Stmt.«théorème de l'addition»,«a,b».c two");
        assert_eq!(p.words, "two");
        assert_eq!(p.qualifiers[0].value, "Stmt.«théorème de l'addition»");
        assert_eq!(p.qualifiers[1].value, "«a,b».c");
        assert!(is_lean_name("Nat.succ_le'"));
        assert!(is_lean_name("x₁.«a.b»"));
        for bad in ["", ".a", "a.", "a..b", "a b", "«a", "a»", "a,b", "a.«»"] {
            assert!(!is_lean_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn errors_say_where_and_what_is_valid() {
        let e = err("prime mention:Real.sin");
        assert_eq!(e.at, Some(7));
        assert!(e.message.starts_with("mention: (character 7)"), "{e:?}");
        assert_eq!(e.did_you_mean, vec!["mentions:"]);
        assert!(e.next.contains("mentions:Real.sin"), "{e:?}");

        let e = err("mentions: prime");
        assert_eq!((e.key, e.at), (Some(Key::Mentions), Some(1)));
        assert!(e.message.contains("has no value"), "{e:?}");

        let e = err("x mentions:Real..sin");
        assert_eq!(e.at, Some(12));
        assert!(e.message.contains("is not a Lean name"), "{e:?}");

        let e = err("mentions:Real.sin,,Real.pi");
        assert_eq!(e.at, Some(18));
        let e = err("mentions:Real.sin,");
        assert_eq!(e.at, Some(18), "{e:?}");
        assert!(e.message.contains("next to the comma"), "{e:?}");

        let e = err("status:proved");
        assert_eq!(e.at, Some(8));
        assert!(e.next.contains("status:verified"), "{e:?}");

        let e = err("field:maths/number-theory");
        assert!(e.unknown && e.next.contains("/api/v1/fields"), "{e:?}");

        let e = err("project:a,b");
        assert!(e.message.contains("more than one project"), "{e:?}");

        for typo in [
            "axioms:propext",
            "proj:mathlib",
            "statu:verified",
            "FIELDS:x",
        ] {
            assert!(!err(typo).did_you_mean.is_empty(), "{typo}");
        }
    }

    #[test]
    fn combining_parameters_and_qualifiers() {
        let params = Filters {
            project: Some("mathlib".into()),
            mentions: vec!["Real.pi".into()],
            ..Default::default()
        };
        let p = q("mentions:Real.sin mentions:Real.pi project:Mathlib");
        let f = params.clone().combine(&p, Conflict::Refuse).unwrap();
        assert_eq!(f.mentions, vec!["Real.pi", "Real.sin"]);
        assert_eq!(f.project.as_deref(), Some("Mathlib"));

        let p = q("project:physlib");
        let e = params.clone().combine(&p, Conflict::Refuse).unwrap_err();
        assert!(
            e.message.contains("project parameter says mathlib"),
            "{e:?}"
        );
        let f = params.clone().combine(&p, Conflict::QualifierWins).unwrap();
        assert_eq!(f.project.as_deref(), Some("physlib"));

        let e = Filters::default()
            .combine(
                &q("status:verified status:conditional"),
                Conflict::QualifierWins,
            )
            .unwrap_err();
        assert!(
            e.message
                .contains("given twice: verified (character 8) and conditional (character 24)"),
            "{e:?}"
        );
        assert!(
            Filters::default()
                .combine(&q("status:verified status:verified"), Conflict::Refuse)
                .is_ok()
        );

        let many = (0..=MAX_NAMES)
            .map(|i| format!("mentions:C{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            Filters::default()
                .combine(&q(&many), Conflict::Refuse)
                .is_err()
        );
    }

    #[test]
    fn list_parameters() {
        assert_eq!(
            Filters::list_param(Key::Mentions, "Real.sin, Real.pi,Real.sin").unwrap(),
            vec!["Real.sin", "Real.pi"]
        );
        let e = Filters::list_param(Key::Mentions, "Real.sin,,").unwrap_err();
        assert_eq!(e.at, None);
        assert!(e.message.contains("empty name"), "{e:?}");
        assert!(Filters::check_param(Key::Status, "failed").is_err());
        assert!(Filters::check_param(Key::Field, "mathematics").is_ok());
    }

    #[test]
    fn active_filters_round_trip_through_the_address() {
        let f = Filters {
            project: Some("mathlib".into()),
            status: Some("verified".into()),
            mentions: vec!["Real.sin".into(), "Real.pi".into()],
            axioms: vec!["Classical.choice".into()],
            ..Default::default()
        };
        let params = f.params();
        assert_eq!(
            params,
            vec![
                ("project", "mathlib".to_string()),
                ("status", "verified".to_string()),
                ("mentions", "Real.sin,Real.pi".to_string()),
                ("axiom", "Classical.choice".to_string()),
            ]
        );
        let active = f.active();
        assert_eq!(active.len(), 5);
        let less = f.without(&active[2]);
        assert_eq!(less.mentions, vec!["Real.pi"]);
        assert_eq!(less.project, f.project);
        // The parameters read back as the same filters.
        let back = Filters {
            project: Some("mathlib".into()),
            status: Some("verified".into()),
            mentions: Filters::list_param(Key::Mentions, &params[2].1).unwrap(),
            axioms: Filters::list_param(Key::Axiom, &params[3].1).unwrap(),
            ..Default::default()
        };
        assert_eq!(back, f);
    }

    /// Few matches are read by id; above [`NARROW_CAP`] the filter is a semi-join that a list
    /// ordered by date can stop early on. Both plan for their own values.
    #[test]
    fn declaration_filters_read_by_id_or_by_exists() {
        let mut f = Filters {
            mentions: vec!["Real.pi".into()],
            axioms: vec!["Classical.choice".into()],
            ..Default::default()
        };
        assert!(!f.persistent());
        let mut b = QueryBuilder::<Postgres>::new("select t.id from theorems t where");
        f.push_sql(&mut b);
        assert!(
            b.sql().contains(
                "exists (select 1 from declarations d where d.id = t.latest_declaration_id and d.statement_constants @> $1::text[] and d.axioms @> $2::text[])"
            ),
            "{}",
            b.sql()
        );
        f.candidates = Some(vec![]);
        let mut b = QueryBuilder::<Postgres>::new("select t.id from theorems t where");
        f.push_sql(&mut b);
        assert!(b.sql().contains("t.id = any($1)"), "{}", b.sql());
        assert!(!b.sql().contains("exists"), "{}", b.sql());
        assert!(Filters::default().persistent());
    }

    /// A small deterministic generator, so that the property tests need no dependency.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn pick<'a>(&mut self, xs: &[&'a str]) -> &'a str {
            xs[(self.next() % xs.len() as u64) as usize]
        }
    }

    /// Any text parses or is refused with a position inside it; never a panic. A query written
    /// from filters parses back to the same filters, and its words survive.
    #[test]
    fn property_parse_is_total_and_round_trips() {
        let pieces = [
            "mentions:",
            "project:",
            "status:",
            "axiom:",
            "field:",
            "Real.sin",
            "«a b»",
            ",",
            ":",
            " ",
            "  ",
            "ℕ",
            "n:ℕ",
            "prime",
            "«",
            "»",
            ".",
            "mention:",
            "x",
            "verified",
            "é",
            "\t",
            "mathematics",
        ];
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        for _ in 0..5000 {
            let n = (rng.next() % 8) as usize;
            let s: String = (0..n).map(|_| rng.pick(&pieces)).collect();
            match parse(&s) {
                Ok(p) => {
                    for x in &p.qualifiers {
                        assert!(x.at >= 1 && x.at <= s.chars().count(), "{s:?}: {x:?}");
                    }
                }
                Err(e) => {
                    let at = e.at.unwrap_or(1);
                    assert!(at >= 1 && at <= s.chars().count().max(1), "{s:?}: {e:?}");
                    assert!(!e.message.is_empty() && !e.next.is_empty(), "{s:?}");
                }
            }
        }
        let names = [
            "Real.sin",
            "Real.pi",
            "Nat.Prime",
            "Stmt.«a b»",
            "x₁",
            "«c,d».e",
        ];
        let words = ["", "prime", "two le", "infinitely many primes"];
        for _ in 0..2000 {
            let f = Filters {
                project: rng.next().is_multiple_of(2).then(|| "mathlib".to_string()),
                status: rng
                    .next()
                    .is_multiple_of(3)
                    .then(|| "conditional".to_string()),
                mentions: (0..rng.next() % 3)
                    .map(|_| rng.pick(&names).to_string())
                    .fold(Vec::new(), |mut v, n| {
                        push_unique(&mut v, &n);
                        v
                    }),
                axioms: (0..rng.next() % 2)
                    .map(|_| "Classical.choice".to_string())
                    .collect(),
                ..Default::default()
            };
            let w = rng.pick(&words);
            let text: Vec<String> = std::iter::once(w.to_string())
                .chain(f.params().into_iter().map(|(k, v)| format!("{k}:{v}")))
                .filter(|s| !s.is_empty())
                .collect();
            let text = text.join(" ");
            let p = parse(&text).unwrap_or_else(|e| panic!("{text:?}: {e:?}"));
            assert_eq!(p.words, w, "{text:?}");
            let back = Filters::default().combine(&p, Conflict::Refuse).unwrap();
            assert_eq!(back, f, "{text:?}");
        }
    }
}
