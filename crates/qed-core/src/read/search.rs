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
