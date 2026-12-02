//! Registry search over listed theorems: full text on `theorems.search`, and trigram similarity
//! on the Lean name, so that `two_le`, `Nat.Prime` and `prime two le` all find
//! `Nat.Prime.two_le`.

use sqlx::{FromRow, PgPool};
use uuid::Uuid;

use super::theorems::{ROW_SELECT, TheoremRow};
use super::{LISTED, like_escape};

/// Filters for a search.
#[derive(Debug, Clone, Default)]
pub struct Filters {
    pub project: Option<String>,
    pub field: Option<Vec<String>>,
    pub status: Option<String>,
}

/// A page of search results.
#[derive(Debug, Clone)]
pub struct Results {
    pub rows: Vec<TheoremRow>,
    pub total: i64,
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

/// The text the engine (and the seed tool) should index in `theorems.search`, by weight:
/// A the name's words and the name, B the title, C the docstring, D the statement.
pub const SEARCH_VECTOR_SQL: &str = "setweight(to_tsvector('simple', $1), 'A') || \
     setweight(to_tsvector('simple', coalesce($2, '')), 'B') || \
     setweight(to_tsvector('simple', coalesce($3, '')), 'C') || \
     setweight(to_tsvector('simple', coalesce($4, '')), 'D')";

#[derive(FromRow)]
struct Scored {
    id: Uuid,
}

/// Search listed theorems. `q` may be words, a Lean name or part of one.
pub async fn search(
    pool: &PgPool,
    q: &str,
    filters: &Filters,
    limit: i64,
    offset: i64,
) -> Result<Results, sqlx::Error> {
    let q = q.trim();
    let statuses: Vec<String> = match &filters.status {
        Some(s) if LISTED.contains(&s.as_str()) => vec![s.clone()],
        _ => LISTED.iter().map(|s| s.to_string()).collect(),
    };
    let fields: Option<Vec<String>> = filters.field.clone();
    let tsq = words(q);
    let like = format!("%{}%", like_escape(q));
    let base = "
        from theorems t
        join projects p on p.id = t.project_id
        where t.status = any($1)
          and ($2::text is null or p.slug = $2)
          and ($3::text[] is null or t.fields && $3)
          and ($4 = '' or t.search @@ plainto_tsquery('simple', $4) or t.name ilike $5 or t.name % $6)";
    let total: i64 = sqlx::query_scalar(&format!("select count(*) {base}"))
        .bind(&statuses)
        .bind(&filters.project)
        .bind(&fields)
        .bind(&tsq)
        .bind(&like)
        .bind(q)
        .fetch_one(pool)
        .await?;
    let ids: Vec<Scored> = sqlx::query_as(&format!(
        "select t.id {base}
         order by (case when lower(t.name) = lower($6) then 10 else 0 end)
                + (case when $4 = '' then 0 else ts_rank(t.search, plainto_tsquery('simple', $4)) * 4 end)
                + similarity(t.name, $6) * 2
                + (case when t.name ilike $5 then 1 else 0 end) desc,
                  t.last_verified_at desc nulls last, t.id
         limit $7 offset $8"
    ))
    .bind(&statuses)
    .bind(&filters.project)
    .bind(&fields)
    .bind(&tsq)
    .bind(&like)
    .bind(q)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await?;
    let ids: Vec<Uuid> = ids.into_iter().map(|s| s.id).collect();
    let rows = rows_in_order(pool, &ids).await?;
    Ok(Results { rows, total })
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

/// Listed theorems with exactly these names, any project, in the order given.
pub async fn by_exact_names(
    pool: &PgPool,
    names: &[String],
) -> Result<Vec<TheoremRow>, sqlx::Error> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let sql = format!("{ROW_SELECT} where t.name = any($1) and t.status = any($2)");
    let listed: Vec<String> = LISTED.iter().map(|s| s.to_string()).collect();
    let mut rows: Vec<TheoremRow> = sqlx::query_as(&sql)
        .bind(names)
        .bind(listed)
        .fetch_all(pool)
        .await?;
    rows.sort_by_key(|r| {
        names
            .iter()
            .position(|n| *n == r.name)
            .unwrap_or(usize::MAX)
    });
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::words;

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
    /// Listed theorems whose exported type has exactly this SHA-256.
    pub by_hash: Vec<TheoremRow>,
    /// Listed theorems whose statement text is the same once whitespace and the name are removed.
    pub by_text: Vec<TheoremRow>,
    /// The closest listed statements by text similarity, best first.
    pub similar: Vec<TheoremRow>,
}

/// The statement part of a Lean declaration, without `theorem Name` and with whitespace collapsed:
/// `theorem foo (n : ℕ) : n = n := by simp` gives `(n : ℕ) : n = n`.
pub fn statement_key(text: &str) -> String {
    let mut t = text.trim();
    for kw in ["theorem ", "lemma ", "example "] {
        if let Some(rest) = t.strip_prefix(kw) {
            t = rest.trim_start();
            if kw != "example " {
                // Drop the name, up to the first space or binder.
                let end = t
                    .find(|c: char| {
                        c.is_whitespace() || c == '(' || c == '{' || c == '[' || c == ':'
                    })
                    .unwrap_or(t.len());
                t = t[end..].trim_start();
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

/// Is this a SHA-256 in hex?
pub fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// "Has this been proved already?": exact matches by type hash, then by statement text, then
/// the closest statements.
pub async fn find_statement(
    pool: &PgPool,
    statement: Option<&str>,
    type_sha256: Option<&str>,
    limit: i64,
) -> Result<StatementMatches, sqlx::Error> {
    let listed: Vec<String> = LISTED.iter().map(|s| s.to_string()).collect();
    let mut m = StatementMatches::default();
    if let Some(h) = type_sha256.filter(|h| is_sha256(h)) {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "select t.id from theorems t join declarations d on d.id = t.latest_declaration_id
             where d.type_sha256 = $1 and t.status = any($2) order by t.last_verified_at desc limit 50",
        )
        .bind(h.to_ascii_lowercase())
        .bind(&listed)
        .fetch_all(pool)
        .await?;
        m.by_hash = rows_in_order(pool, &ids).await?;
    }
    let Some(text) = statement.map(statement_key).filter(|t| !t.is_empty()) else {
        return Ok(m);
    };
    let bare = text.trim_start_matches(':').trim().to_string();
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select t.id from theorems t join declarations d on d.id = t.latest_declaration_id
         where t.status = any($1)
           and (regexp_replace(trim(d.type_text), '\\s+', ' ', 'g') = $2
                or regexp_replace(trim(leading ': ' from trim(d.type_text)), '\\s+', ' ', 'g') = $3)
         limit 50",
    )
    .bind(&listed)
    .bind(&text)
    .bind(&bare)
    .fetch_all(pool)
    .await?;
    let known: Vec<Uuid> = m.by_hash.iter().map(|r| r.id).collect();
    m.by_text = rows_in_order(
        pool,
        &ids.into_iter()
            .filter(|i| !known.contains(i))
            .collect::<Vec<_>>(),
    )
    .await?;
    let mut exclude: Vec<Uuid> = known;
    exclude.extend(m.by_text.iter().map(|r| r.id));
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "select t.id from theorems t join declarations d on d.id = t.latest_declaration_id
         where t.status = any($1) and d.type_text % $2 and not (t.id = any($3))
         order by similarity(d.type_text, $2) desc limit $4",
    )
    .bind(&listed)
    .bind(&bare)
    .bind(&exclude)
    .bind(limit)
    .fetch_all(pool)
    .await?;
    m.similar = rows_in_order(pool, &ids).await?;
    Ok(m)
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
        assert!(!is_sha256("abc"));
    }
}
