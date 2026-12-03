//! The search language and the filters every theorem list and search shares.
//!
//! A query is words and qualifiers: `prime mentions:Real.sin mentions:Real.pi project:mathlib
//! status:verified axiom:Classical.choice field:mathematics/number-theory`. [`parse`] splits the
//! text; [`Filters::combine`] adds the qualifiers to the filters a caller passed as parameters;
//! [`Filters::push_sql`] narrows `theorems t` by them; [`few_within`] and [`Strategy`] decide how a list
//! reads them; [`explain`] says, for each result, what it matched. The site's search box,
//! `GET /api/v1/theorems` and the MCP tool `search_theorems` all go through this module, so a
//! qualifier means the same everywhere.
//!
//! `mentions:` and `axiom:` read `theorems.statement_constants` and `theorems.axioms`, copies of
//! the theorem's latest declaration (`migrations/3080_statement_constants.sql`). The constants are
//! those the run read from the exported type. A theorem whose constants are not recorded is never
//! shown as matching; [`unsearched`] counts such theorems so that a search can say how many it
//! could not look at.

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

    /// What one value of the qualifier is, for messages.
    fn what(self) -> &'static str {
        match self {
            Key::Mentions => "constants",
            Key::Axiom => "axioms",
            _ => "values",
        }
    }

    /// Whether `v` reads as a value of this qualifier: with a misspelt key, only then is the
    /// word taken for a qualifier.
    fn takes(self, v: &str) -> bool {
        match self {
            Key::Mentions | Key::Axiom => is_lean_name(v),
            Key::Status => LISTED.contains(&v.to_ascii_lowercase().as_str()),
            Key::Field => fields::field(&v.to_ascii_lowercase()).is_some(),
            Key::Project => {
                !v.is_empty()
                    && v.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            }
        }
    }
}

/// The qualifiers as a sentence, for the next step of an error.
const QUALIFIERS: &str = "The qualifiers are mentions:, project:, status:, axiom: and field:.";

/// At most this many constants in `mentions` and axioms in `axiom`.
pub const MAX_NAMES: usize = 20;

/// The longest name a qualifier takes, in bytes.
pub const MAX_NAME_BYTES: usize = 1024;

/// One qualifier as written: its key, one value, and where the value starts (a character
/// position counted from 1).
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
    /// Where in the text it failed: a character position counted from 1. None for a parameter.
    pub at: Option<usize>,
    pub message: String,
    pub next: String,
    /// The next step over MCP, when it differs (a tool to call instead of a page to open).
    pub next_mcp: Option<String>,
    /// The filter a status or field error is about, so that the search page can name its own
    /// next step (a page to open instead of an endpoint).
    pub key: Option<Key>,
    pub did_you_mean: Vec<String>,
    /// True when the query is well formed and names something QED does not have (a field, a
    /// constant, an axiom): REST and MCP answer `not_found`, as for a project.
    pub unknown: bool,
}

impl QueryError {
    fn new(at: Option<usize>, message: String, next: String) -> QueryError {
        QueryError {
            at,
            message,
            next,
            next_mcp: None,
            key: None,
            did_you_mean: Vec::new(),
            unknown: false,
        }
    }

    /// ` (character 17)` when the value is in the text, nothing for a parameter.
    pub fn place(at: Option<usize>) -> String {
        at.map(|at| format!(" (character {at})"))
            .unwrap_or_default()
    }

    /// `name` is a well formed value that no listed theorem has: no listed statement mentions the
    /// constant, no listed theorem rests on the axiom. Asked only when QED can tell, so never for
    /// a constant while some listed theorems have no statement constants recorded.
    pub fn unknown_name(key: Key, name: &str, parsed: Option<&Parsed>) -> QueryError {
        let at = parsed.and_then(|p| p.position(key, name));
        let place = QueryError::place(at);
        let (message, next) = match key {
            Key::Axiom => (
                format!("No theorem QED lists rests on the axiom {name}{place}."),
                "Give the axiom's full Lean name, such as axiom:Classical.choice or axiom:Lean.ofReduceBool. A theorem page lists the axioms it rests on.".to_string(),
            ),
            _ => (
                format!("No statement QED lists mentions {name}{place}."),
                "Give the constant's full Lean name as the statement has it, such as mentions:Real.sin or mentions:Nat.Prime.".to_string(),
            ),
        };
        let mut e = QueryError::new(at, message, next);
        e.unknown = true;
        if key == Key::Axiom {
            e.next_mcp = Some("Give the axiom's full Lean name, such as Classical.choice or Lean.ofReduceBool. get_theorem lists the axioms a theorem rests on.".into());
        }
        e
    }

    /// `mentions:` in the text names the qualifier; a parameter or an argument is `mentions`.
    fn too_many(key: Key, n: usize, at: Option<usize>) -> QueryError {
        QueryError::new(
            at,
            format!(
                "{}{} lists {n} {}{}; the most is {MAX_NAMES}.",
                key.name(),
                if at.is_some() { ":" } else { "" },
                key.what(),
                QueryError::place(at)
            ),
            format!("Give at most {MAX_NAMES} {}.", key.what()),
        )
    }
}

/// A piece of the text between spaces, and where it starts.
struct Token {
    text: String,
    at: usize,
}

/// Split on whitespace, keeping a `«…»` part of a Lean name whole even when it has spaces. A `«`
/// that is never closed is refused where it opens.
fn tokens(q: &str) -> Result<Vec<Token>, QueryError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut at = 0;
    let mut opened: Option<usize> = None;
    for (i, c) in q.chars().enumerate() {
        if c.is_whitespace() && opened.is_none() {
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
            '«' => opened = Some(i + 1),
            '»' => opened = None,
            _ => {}
        }
        cur.push(c);
    }
    if let Some(o) = opened {
        return Err(QueryError::new(
            Some(o),
            format!("The « at character {o} is never closed."),
            "Close a quoted part of a Lean name with », as in mentions:Stmt.«my theorem».".into(),
        ));
    }
    if !cur.is_empty() {
        out.push(Token { text: cur, at });
    }
    Ok(out)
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
/// closed. Outside `«…»` a part holds no space and no punctuation an identifier cannot hold (Lean
/// allows `_`, `'`, `!` and `?`); nowhere a control character, which no recorded name holds.
pub fn is_lean_name(s: &str) -> bool {
    name_problem(s).is_none()
}

/// Why `s` is not a name a qualifier takes, as the end of a sentence about it.
fn name_problem(s: &str) -> Option<String> {
    if s.len() > MAX_NAME_BYTES {
        return Some(format!(
            "is {} bytes long; QED takes names of at most 1,024 bytes",
            s.len()
        ));
    }
    let not = || Some("is not a Lean name".to_string());
    if s.is_empty() {
        return not();
    }
    let mut quoted = false;
    for c in s.chars() {
        match c {
            c if c.is_control() => return not(),
            '«' if quoted => return not(),
            '«' => quoted = true,
            '»' if !quoted => return not(),
            '»' => quoted = false,
            c if !quoted
                && (c.is_whitespace()
                    || (c.is_ascii_punctuation()
                        && !matches!(c, '_' | '\'' | '!' | '?' | '.'))) =>
            {
                return not();
            }
            _ => {}
        }
    }
    if quoted
        || !split_outside_quotes(s, '.')
            .iter()
            .all(|p| !p.is_empty() && *p != "«»")
    {
        return not();
    }
    None
}

/// A name as the export writes it: Lean's `_root_.` prefix names the same constant without it.
fn exported_name(s: &str) -> &str {
    s.strip_prefix("_root_.").unwrap_or(s)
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

/// The qualifier someone probably meant by `key:value`: a key one letter off a qualifier, or the
/// start of one, followed by a value that qualifier takes. Anything else with a colon (`n:ℕ`,
/// `https:`, `stats:x`, `yield:x`) stays words.
fn near_key(key: &str, value: &str) -> Option<Key> {
    let n = key.chars().count();
    Key::ALL.into_iter().find(|k| {
        let name = k.name();
        ((n >= 3 && name.starts_with(key)) || (n >= 4 && distance(key, name) == 1))
            && k.takes(value)
    })
}

/// Whether `q` reads as a Lean statement and also holds a token that would be a qualifier, such as
/// `mentions:Real.pi`: [`parse`] reads it as words, and the search page says so.
pub fn qualifiers_read_as_words(q: &str) -> bool {
    looks_like_lean(q)
        && q.split_whitespace().any(|t| {
            t.split_once(':').is_some_and(|(k, v)| {
                !v.is_empty() && Key::parse(&k.to_ascii_lowercase()).is_some()
            })
        })
}

/// Text that reads as a Lean statement: binders, arrows, relations. Pasted statements are words,
/// so that a binder such as `∀ field:ℕ, …` is never read as a qualifier.
fn looks_like_lean(q: &str) -> bool {
    q.contains(" : ")
        || q.contains(":=")
        || q.contains("=>")
        || q.contains("->")
        || q.chars().any(|c| {
            matches!(
                c,
                '∀' | '∃'
                    | 'λ'
                    | '↦'
                    | '→'
                    | '↔'
                    | '⊢'
                    | '≤'
                    | '≥'
                    | '≠'
                    | '∈'
                    | '∉'
                    | '∧'
                    | '∨'
                    | '¬'
            )
        })
}

/// Split a query into words and qualifiers. A qualifier is `name:value` with a name from
/// [`Key::ALL`] in any letter case; `mentions:` and `axiom:` take a comma-separated list. A word
/// that looks like a misspelt qualifier with a value it takes (`mention:Real.sin`) is refused with
/// the right spelling; any other text with a colon is words, and so is text that reads as a Lean
/// statement. Values are checked for form here; whether QED has the project, constant or axiom is
/// the caller's to ask.
pub fn parse(q: &str) -> Result<Parsed, QueryError> {
    // No name or word holds a control character, and Postgres stores no NUL: refuse it here,
    // where the place is known, before any query.
    if let Some((i, c)) = q
        .chars()
        .enumerate()
        .find(|(_, c)| c.is_control() && !c.is_whitespace())
    {
        let at = i + 1;
        return Err(QueryError::new(
            Some(at),
            format!(
                "The query holds a control character, U+{:04X}, at character {at}.",
                c as u32
            ),
            "Remove it: no Lean name or word holds one.".to_string(),
        ));
    }
    if looks_like_lean(q) {
        return Ok(Parsed {
            words: q.trim().to_string(),
            qualifiers: Vec::new(),
        });
    }
    let mut words: Vec<String> = Vec::new();
    let mut qualifiers: Vec<Qualifier> = Vec::new();
    let mut names = 0;
    for t in tokens(q)? {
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
            if let Some(k) = near_key(&lower, value) {
                let mut e = QueryError::new(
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
            let value = match key {
                Key::Mentions | Key::Axiom => exported_name(v).to_string(),
                Key::Status | Key::Field => v.to_ascii_lowercase(),
                Key::Project => v.to_string(),
            };
            if key.is_list() {
                names += 1;
                if names > MAX_NAMES {
                    return Err(QueryError::too_many(key, names, Some(at)));
                }
            }
            qualifiers.push(Qualifier { key, value, at });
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
            Some(at),
            if v.is_empty() {
                format!(
                    "{}: has an empty name next to the comma at character {at}. Write the names without a space after the comma.",
                    key.name()
                )
            } else {
                format!("{place} {}.", name_problem(v).unwrap_or_default())
            },
            format!(
                "Give a full Lean name, such as {}; separate several with commas or repeat the qualifier. Write a part with spaces or commas as «…», as Lean does.",
                key.example()
            ),
        )),
        Key::Project if v.contains(',') => Err(QueryError::new(
            Some(at),
            format!("project:{place} names more than one project."),
            "A theorem belongs to one project: give one slug, such as project:mathlib.".into(),
        )),
        Key::Status if !LISTED.contains(&v.to_ascii_lowercase().as_str()) => {
            Err(status_error(v, Some(at)))
        }
        Key::Field if fields::field(&v.to_ascii_lowercase()).is_none() => {
            Err(field_error(v, Some(at)))
        }
        _ => Ok(()),
    }
}

/// `at` is the place in `q`; `None` for a parameter.
fn status_error(v: &str, at: Option<usize>) -> QueryError {
    let unlisted = "Theorems that are pending, failed, incomplete or unchecked are not listed";
    let mut e = QueryError::new(
        at,
        format!("{v}{} is not a status QED lists.", QueryError::place(at)),
        match at {
            Some(_) => format!("Use status:verified or status:conditional. {unlisted}."),
            None => format!(
                "Use verified or conditional. {unlisted}; a submission's status is at GET /api/v1/submissions/{{id}}."
            ),
        },
    );
    if at.is_none() {
        e.next_mcp = Some(format!(
            "Use verified or conditional. {unlisted}; get_submission gives a submission's status."
        ));
    }
    e.key = Some(Key::Status);
    e
}

/// A field id QED does not have: `not_found`, with the ids it may have meant, as a parameter
/// and as a qualifier.
fn field_error(v: &str, at: Option<usize>) -> QueryError {
    let mut e = QueryError::new(
        at,
        format!("There is no field {v}{}.", QueryError::place(at)),
        "Field ids look like mathematics/number-theory. /f and GET /api/v1/fields list them."
            .into(),
    );
    e.next_mcp =
        Some("Field ids look like mathematics/number-theory. Call list_fields for them.".into());
    e.key = Some(Key::Field);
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
}

/// When `mentions` and `axiom` select at most this many listed theorems, a list by date reads
/// them from the GIN indexes ([`Strategy::Matches`]).
pub const FEW: i64 = 5000;

/// With more matches than [`FEW`], a page of a list by date reads at most this many listed
/// theorems in date order for them ([`Strategy::Walk`]); a page that does not fill in that stretch
/// ends there, with a cursor that reads on.
pub const WALK_ROWS: i64 = 20_000;

/// What one page of a list by date may read: at most `few` matches through the GIN indexes, or a
/// walk of at most `walk` theorems by date. [`FEW`] and [`WALK_ROWS`] in production; tests make
/// them small to reach the walk on a small registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bounds {
    pub few: i64,
    pub walk: i64,
}

impl Default for Bounds {
    fn default() -> Bounds {
        Bounds {
            few: FEW,
            walk: WALK_ROWS,
        }
    }
}

/// One filter in force, as the search page shows it with a link that removes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Active {
    pub key: Key,
    pub value: String,
}

impl Filters {
    /// Read a comma-separated list parameter (`mentions=Real.sin,Real.pi`), checking each name.
    pub fn list_param(key: Key, raw: &str) -> Result<Vec<String>, QueryError> {
        Filters::list_values(key, split_outside_quotes(raw.trim(), ',').into_iter())
    }

    /// Check a list given item by item (MCP's arrays): each item is one name.
    pub fn list_values<'a>(
        key: Key,
        items: impl Iterator<Item = &'a str>,
    ) -> Result<Vec<String>, QueryError> {
        let mut out: Vec<String> = Vec::new();
        for v in items {
            let v = v.trim();
            if let Some(problem) = name_problem(v) {
                let shown: String = v.chars().take(80).collect();
                return Err(QueryError::new(
                    None,
                    if v.is_empty() {
                        format!("{} has an empty name.", key.name())
                    } else {
                        format!("{} {shown} {problem}.", key.name())
                    },
                    format!(
                        "Give full Lean names, such as {}. Write a part with spaces or other punctuation as «…», as Lean does.",
                        key.example().split_once(':').map(|x| x.1).unwrap_or("")
                    ),
                ));
            }
            push_unique(&mut out, exported_name(v));
            if out.len() > MAX_NAMES {
                return Err(QueryError::too_many(key, out.len(), None));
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
    /// `conflict` decides. Lists are joined. Project slugs compare in any letter case.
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
                && !first.value.eq_ignore_ascii_case(&q.value)
            {
                return Err(QueryError::new(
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
        for (key, list, before) in [
            (Key::Mentions, &self.mentions, given.mentions.len()),
            (Key::Axiom, &self.axioms, given.axioms.len()),
        ] {
            if list.len() > MAX_NAMES {
                let mut e = QueryError::too_many(key, list.len(), None);
                if before > 0 && before < list.len() {
                    e.message = format!(
                        "{} and the query's {}: together they list {} {}; the most is {MAX_NAMES}.",
                        key.name(),
                        key.name(),
                        list.len(),
                        key.what()
                    );
                }
                return Err(e);
            }
        }
        Ok(self)
    }

    /// Whether `mentions` or `axiom` is in force: results then say what they matched, and lists
    /// choose how to read them ([`few_within`], [`Strategy`]).
    pub fn reads_declarations(&self) -> bool {
        !self.mentions.is_empty() || !self.axioms.is_empty()
    }

    /// Whether a query with these filters may run as a cached prepared statement. Not with
    /// `mentions` or `axiom`: a constant or axiom selects anything from one theorem to most of
    /// the registry, and a generic plan cannot tell which, so such a query is planned for its own
    /// values every time.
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

    /// The filters as SQL on `theorems t`: listed and public first, then each filter, all on the
    /// one table, so that the planner can combine their indexes (`migrations/0101`–`0104`,
    /// `3081`). A theorem whose statement constants are not recorded has them null, which no
    /// `@>` matches: it is never shown as matching `mentions:`.
    pub fn push_sql(&self, b: &mut QueryBuilder<'_, Postgres>) {
        self.push_base_sql(b);
        self.push_declaration_sql(b, "t");
    }

    /// [`Self::push_sql`] without the `mentions` and `axiom` predicates.
    fn push_base_sql(&self, b: &mut QueryBuilder<'_, Postgres>) {
        // The project's visibility too, before any limit: a page chosen first and filtered after
        // would come back short and end the list.
        b.push(format!(
            " t.status in {LISTED_SQL} and t.visibility = 'public' and exists (select 1 from projects pv where pv.id = t.project_id and pv.visibility = 'public')"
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
    }

    /// The `mentions` and `axiom` predicates on the theorem row `alias`.
    fn push_declaration_sql(&self, b: &mut QueryBuilder<'_, Postgres>, alias: &str) {
        if !self.mentions.is_empty() {
            b.push(format!(" and {alias}.statement_constants @> "))
                .push_bind(self.mentions.clone())
                .push("::text[]");
        }
        if !self.axioms.is_empty() {
            b.push(format!(" and {alias}.axioms @> "))
                .push_bind(self.axioms.clone())
                .push("::text[]");
        }
    }
}

fn push_unique(v: &mut Vec<String>, s: &str) {
    if !v.iter().any(|x| x == s) {
        v.push(s.to_string());
    }
}

/// Whether `mentions` and `axiom`, with the other filters, select at most `cap` listed theorems
/// ([`FEW`] in production): one lookup through the GIN indexes on `theorems`, bounded by the cap.
pub async fn few_within(pool: &PgPool, filters: &Filters, cap: i64) -> Result<bool, sqlx::Error> {
    let mut b: QueryBuilder<Postgres> =
        QueryBuilder::new("select count(*) from (select 1 from theorems t where");
    filters.push_sql(&mut b);
    b.push(" limit ").push_bind(cap + 1).push(") x");
    let n: i64 = b
        .build_query_scalar()
        .persistent(false)
        .fetch_one(pool)
        .await?;
    Ok(n <= cap)
}

/// How a list by date reads its filters. The planner cannot see how a constant's theorems spread
/// over the date order: for a constant whose theorems are all old, its own plan walks the date
/// index through nearly every listed theorem, and reading every match instead grows with the
/// matches. So no page reads more than [`FEW`] matches or [`WALK_ROWS`] theorems.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    /// No `mentions` or `axiom`: one query in date order.
    Plain,
    /// At most this many listed theorems the other filters select, in date order, streamed: it
    /// stops at the first `limit` that match. What it returns is exact: the first matches in date
    /// order are the newest. When it returns fewer than `limit`, [`Filters::push_walk_end`] says
    /// where it stopped.
    Walk(i64),
    /// Every match through the GIN indexes, the newest `limit` of them by a sort on `theorems`
    /// alone, then their rows. Only when [`few_within`] says there are at most [`FEW`].
    Matches,
}

impl Filters {
    /// The SQL of a list in date order (`col` desc, then id desc) of these filters, after `after`,
    /// at most `limit` rows, read the way `strategy` says. `select` is the row's select list
    /// ending in `from theorems t …`, with `t` the theorem.
    pub fn push_date_list(
        &self,
        b: &mut QueryBuilder<'_, Postgres>,
        select: &str,
        col: &str,
        after: Option<(DateTime<Utc>, Uuid)>,
        limit: i64,
        strategy: Strategy,
    ) {
        match strategy {
            Strategy::Plain => {
                b.push(format!("{select} where"));
                self.push_sql(b);
                push_keyset(b, col, after);
            }
            Strategy::Walk(rows) => {
                // The outer order is the inner one, stated: SQL keeps no order through a
                // subquery, and the planner reuses the inner sort, so the walk still streams.
                b.push(format!(
                    "with w as (select x.id from (select t.id, {col} as at, t.statement_constants, t.axioms from theorems t where"
                ));
                self.push_base_sql(b);
                push_keyset(b, col, after);
                b.push(format!(" order by {col} desc nulls last, t.id desc limit "))
                    .push_bind(rows)
                    .push(") x where true");
                self.push_declaration_sql(b, "x");
                b.push(" order by x.at desc nulls last, x.id desc limit ")
                    .push_bind(limit)
                    .push(format!(") {select} where t.id in (select id from w)"));
            }
            Strategy::Matches => {
                b.push(format!(
                    "with m as materialized (select t.id, {col} as at from theorems t where"
                ));
                self.push_sql(b);
                push_keyset(b, col, after);
                b.push("), top as (select id from m order by at desc nulls last, id desc limit ")
                    .push_bind(limit)
                    .push(format!(") {select} where t.id in (select id from top)"));
            }
        }
        b.push(format!(" order by {col} desc nulls last, t.id desc limit "))
            .push_bind(limit);
    }

    /// The SQL of where a walk of `rows` theorems after `after` stops: the date and id of its last
    /// row, and how many rows it read (fewer than `rows` at the end of the list). It reads the
    /// date index and the rows behind it, for their visibility and project, as the walk did; run
    /// it in the walk's snapshot ([`crate::read::theorems::walk_page`]).
    pub fn push_walk_end(
        &self,
        b: &mut QueryBuilder<'_, Postgres>,
        col: &str,
        after: Option<(DateTime<Utc>, Uuid)>,
        rows: i64,
    ) {
        b.push(format!(
            "select x.at, x.id, count(*) over () as walked from (select {col} as at, t.id from theorems t where"
        ));
        self.push_base_sql(b);
        push_keyset(b, col, after);
        b.push(format!(" order by {col} desc nulls last, t.id desc limit "))
            .push_bind(rows)
            .push(") x order by x.at asc nulls first, x.id asc limit 1");
    }
}

/// Rows after `after` in the order `col` desc, id desc.
fn push_keyset(
    b: &mut QueryBuilder<'_, Postgres>,
    col: &str,
    after: Option<(DateTime<Utc>, Uuid)>,
) {
    if let Some((at, id)) = after {
        b.push(format!(" and ({col}, t.id) < ("))
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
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
/// of `terms`, and which constants and axioms of `filters` it has. A term is `(word, start)`: the
/// word of the query and the word start the search looked for, letters and digits only
/// (`search::query_terms`). One query over the page's rows.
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
    let rows: Vec<MatchedRow> = sqlx::query_as(&explain_sql(filters))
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

/// The SQL of [`explain`]. The copies of migrations 3080 and 3081 are read only for a filter that
/// needs them: an empty list is its own answer. So a search with words alone runs on a schema
/// that has not applied them yet, as while a release's site starts before its worker migrated.
fn explain_sql(filters: &Filters) -> String {
    let mentions = if filters.mentions.is_empty() {
        "$3::text[]"
    } else {
        "array(select c from unnest($3::text[]) c where c = any(t.statement_constants))"
    };
    let axioms = if filters.axioms.is_empty() {
        "$4::text[]"
    } else {
        "array(select a from unnest($4::text[]) a where a = any(t.axioms))"
    };
    format!(
        "select t.id,
                array(select p from unnest($2::text[]) p
                      where t.search @@ to_tsquery('simple',
                          '''' || split_part(p, ':', 1) || ''':*' || split_part(p, ':', 2))) as words,
                {mentions} as mentions,
                {axioms} as axioms
         from theorems t
         where t.id = any($1)"
    )
}

/// Whether the database has the statement filters' columns, copies and indexes: migration 3081,
/// whose last statement makes `web_statement_constants_stats`, has committed. Until then a
/// release's site that started before its worker migrated answers `mentions` and `axiom` as not
/// ready yet, and everything else as before.
pub async fn statement_filters_ready(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("select to_regclass('web_statement_constants_stats') is not null")
        .fetch_one(pool)
        .await
}

/// The first constant of `mentions` or axiom of `axiom` that no listed theorem of a public project
/// has: why a search with these filters found nothing. Constants are asked only when every listed
/// theorem has its statement constants recorded (`unsearched` is 0); otherwise QED cannot tell.
/// Only listed theorems of public projects count, so the answer says nothing about private runs.
pub async fn unknown_name(
    pool: &PgPool,
    filters: &Filters,
    unsearched: i64,
) -> Result<Option<(Key, String)>, sqlx::Error> {
    let constants = if unsearched == 0 {
        &filters.mentions[..]
    } else {
        &[]
    };
    for (key, column, names) in [
        (Key::Mentions, "statement_constants", constants),
        (Key::Axiom, "axioms", &filters.axioms[..]),
    ] {
        for name in names {
            let found: bool = sqlx::query_scalar(&format!(
                "select exists (select 1 from theorems t
                                where t.{column} @> array[$1]::text[] and t.status in {LISTED_SQL}
                                  and t.visibility = 'public'
                                  and exists (select 1 from projects p
                                              where p.id = t.project_id and p.visibility = 'public'))"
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

/// Listed theorems, in one project or all, whose statement constants are not recorded:
/// `mentions:` cannot search them. From the summary view `web_statement_constants_stats`,
/// refreshed with the others.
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

/// Whether any listed theorem of a public project has no statement constants recorded, read now
/// from `web_theorems_constants_missing`: QED can say that no listed statement mentions a constant
/// only when this is false. The summary view may be minutes old, as after a run of an older worker
/// that recorded none.
pub async fn any_unsearched(pool: &PgPool) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(&format!(
        "select exists (select 1 from theorems t
                        where t.statement_constants is null and t.status in {LISTED_SQL}
                          and t.visibility = 'public'
                          and exists (select 1 from projects p where p.id = t.project_id and p.visibility = 'public'))"
    ))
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
        for bad in [
            "",
            ".a",
            "a.",
            "a..b",
            "a b",
            "«a",
            "a»",
            "a,b",
            "a.«»",
            "\"Real.sin\"",
            "(Real.sin)",
            "Real.sin:",
            "Real;sin",
            "«a\u{0}b»",
            "a\u{7}b",
        ] {
            assert!(!is_lean_name(bad), "{bad:?}");
        }
        for good in [
            "List.get!",
            "Option.get?",
            "Nat.succ_le'",
            "«a, b».c",
            "x₁",
            "ℕ.foo",
        ] {
            assert!(is_lean_name(good), "{good:?}");
        }
        // Too long is said as too long.
        let long = "A".repeat(3000);
        assert_eq!(
            name_problem(&long).unwrap(),
            "is 3000 bytes long; QED takes names of at most 1,024 bytes"
        );
        assert_eq!(MAX_NAME_BYTES, 1024, "the message above names the limit");
        let e = err(&format!("mentions:{long}"));
        assert!(e.message.contains("at most 1,024 bytes"), "{}", e.message);
    }

    #[test]
    fn errors_say_where_and_what_is_valid() {
        let e = err("prime mention:Real.sin");
        assert_eq!(e.at, Some(7));
        assert!(e.message.starts_with("mention: (character 7)"), "{e:?}");
        assert_eq!(e.did_you_mean, vec!["mentions:"]);
        assert!(e.next.contains("mentions:Real.sin"), "{e:?}");

        let e = err("mentions: prime");
        assert_eq!(e.at, Some(1));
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
            "FIELDS:mathematics",
            "mention:Real.sin",
        ] {
            assert!(!err(typo).did_you_mean.is_empty(), "{typo}");
        }
        // Ordinary words with a colon, and values the near qualifier does not take, stay words.
        for words in [
            "state:foo",
            "axis:x",
            "stats:x",
            "yield:x",
            "projection:onto",
            "mentioned:",
        ] {
            let p = q(words);
            assert!(p.qualifiers.is_empty(), "{words}: {p:?}");
            assert_eq!(p.words, words);
        }
        // So does text that reads as a Lean statement, with its binders.
        for stmt in [
            "∀ field:ℕ, field = field",
            "fun status:Bool => status",
            "x : field:F",
        ] {
            assert!(q(stmt).qualifiers.is_empty(), "{stmt}");
        }
        // A « that is never closed is refused where it opens.
        let e = err("«x mentions:Real.sin");
        assert_eq!(e.at, Some(1));
        assert!(e.message.contains("never closed"), "{e:?}");
        // Status and field in any letter case, and Lean's _root_ prefix.
        let p = q("status:Verified field:Mathematics mentions:_root_.Nat");
        assert_eq!(p.qualifiers[0].value, "verified");
        assert_eq!(p.qualifiers[1].value, "mathematics");
        assert_eq!(p.qualifiers[2].value, "Nat");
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

        // Too many names stop the parse at the first one over the cap, with its position.
        let many = (0..60_000)
            .map(|i| format!("mentions:C{i}"))
            .collect::<Vec<_>>()
            .join(" ");
        let e = err(&many);
        assert!(
            e.message.starts_with("mentions: lists 21 constants"),
            "{e:?}"
        );
        assert!(e.at.is_some());
        let params: Vec<String> = (0..60_000).map(|i| format!("C{i}")).collect();
        let e = Filters::list_param(Key::Mentions, &params.join(",")).unwrap_err();
        assert_eq!(
            e.message, "mentions lists 21 constants; the most is 20.",
            "a parameter is named without the qualifier's colon"
        );
        // A list split between the parameter and the query says that both count (review round
        // 5, a R5-5).
        let given = Filters {
            mentions: (0..20).map(|i| format!("C{i}")).collect(),
            ..Default::default()
        };
        let e = given
            .combine(&parse("mentions:D").unwrap(), Conflict::Refuse)
            .unwrap_err();
        assert_eq!(
            e.message,
            "mentions and the query's mentions: together they list 21 constants; the most is 20."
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
        // In the box, a space after the comma ends the qualifier: the message says so.
        let e = parse("mentions:Real.pi, Real.sin").unwrap_err();
        assert!(
            e.message
                .ends_with("Write the names without a space after the comma."),
            "{e:?}"
        );
        assert!(Filters::check_param(Key::Status, "failed").is_err());
        assert!(Filters::check_param(Key::Field, "mathematics").is_ok());
        // MCP's arrays: each item is one name, never split at a comma.
        assert_eq!(
            Filters::list_values(Key::Mentions, ["Real.sin", "_root_.Real.pi"].into_iter())
                .unwrap(),
            vec!["Real.sin", "Real.pi"]
        );
        assert!(Filters::list_values(Key::Mentions, ["Real.sin,Real.pi"].into_iter()).is_err());
        assert!(Filters::list_values(Key::Mentions, ["«Real", "sin»"].into_iter()).is_err());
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

    /// Every filter is on `theorems`; a list by date walks a bounded, streamed stretch of the
    /// date index, or takes the newest matches from the GIN index before it reads their rows.
    #[test]
    fn declaration_filters_walk_or_read_the_matches() {
        let f = Filters {
            mentions: vec!["Real.pi".into()],
            axioms: vec!["Classical.choice".into()],
            ..Default::default()
        };
        assert!(!f.persistent());
        let mut b = QueryBuilder::<Postgres>::new("select t.id from theorems t where");
        f.push_sql(&mut b);
        assert!(
            b.sql()
                .ends_with("and t.statement_constants @> $1::text[] and t.axioms @> $2::text[]"),
            "{}",
            b.sql()
        );
        assert!(!b.sql().contains("declarations"), "{}", b.sql());
        let date = |f: &Filters, s: Strategy| {
            let mut b = QueryBuilder::<Postgres>::new("");
            f.push_date_list(
                &mut b,
                "select t.id from theorems t",
                "t.first_verified_at",
                None,
                26,
                s,
            );
            b.sql().to_string()
        };
        let walk = date(&f, Strategy::Walk(WALK_ROWS));
        assert!(
            walk.starts_with("with w as (select x.id from (select t.id, t.first_verified_at as at, t.statement_constants, t.axioms from theorems t where"),
            "{walk}"
        );
        let inner = &walk[..walk.find(") x where").unwrap()];
        assert!(
            !inner.contains("@>"),
            "the walk reads the date index alone: {walk}"
        );
        assert!(
            inner.ends_with("order by t.first_verified_at desc nulls last, t.id desc limit $1"),
            "{walk}"
        );
        assert!(
            walk.contains(") x where true and x.statement_constants @> $2::text[] and x.axioms @> $3::text[] order by x.at desc nulls last, x.id desc limit $4)"),
            "the walk stops at the first page of matches, newest first by its own order: {walk}"
        );
        let matches = date(&f, Strategy::Matches);
        assert!(
            matches.starts_with("with m as materialized (select t.id, t.first_verified_at as at from theorems t where"),
            "{matches}"
        );
        assert!(
            matches.contains(
                "top as (select id from m order by at desc nulls last, id desc limit $3)"
            ),
            "the newest matches are chosen before their rows are read: {matches}"
        );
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

    /// A control character anywhere in the text is refused where it is, words included; tabs and
    /// newlines are spaces (review round 3, b R3-2).
    #[test]
    fn control_characters_are_refused_where_they_are() {
        let e = parse("prime x\u{0}y").unwrap_err();
        assert_eq!(e.at, Some(8));
        assert!(
            e.message.contains("U+0000, at character 8"),
            "{}",
            e.message
        );
        assert_eq!(parse("\u{1}").unwrap_err().at, Some(1));
        assert!(parse("prime\tnumbers\nmentions:Nat").is_ok());
    }

    /// A qualifier beside a Lean symbol is read as words, and the page can say so (review round 5,
    /// a R5-4).
    #[test]
    fn qualifiers_in_lean_text_are_words() {
        assert!(qualifiers_read_as_words("∀ x mentions:Real.pi"));
        assert!(!qualifiers_read_as_words("prime mentions:Real.pi"));
        assert!(!qualifiers_read_as_words("∀ x : ℕ, x = x"));
        assert!(parse("∀ x mentions:Real.pi").unwrap().qualifiers.is_empty());
    }
}
