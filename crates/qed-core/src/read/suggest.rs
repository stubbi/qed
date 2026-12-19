//! Suggestions while someone types a search: whole searches that complete the words typed, and
//! theorems whose Lean names match. They are meant for every key press, so each part reads a
//! bounded number of rows from an index whatever the size of the registry.
//!
//! A word is completed from the registry's vocabulary (`web_search_words`). After other words, it
//! is completed from the words of the theorems that match those words (at most
//! [`COMPLETING_FROM`] of them), so `quadratic re` offers `quadratic reciprocity` and `quadratic
//! residue`, completions that find something.

use sqlx::{FromRow, PgPool, Postgres, QueryBuilder};
use uuid::Uuid;

use super::query::{self, Parsed};
use super::{LISTED_SQL, like_escape};

/// Searches offered at most.
pub const COMPLETIONS: usize = 4;
/// Theorems offered at most.
pub const THEOREMS: usize = 4;
/// The most-used names a name suggestion looks through for words anywhere in a name.
const MOST_USED: i64 = 20_000;
/// The theorems matching the words before the last whose words complete it.
const COMPLETING_FROM: i64 = 500;
/// Candidates read from each index before the best are chosen.
const CANDIDATES: i64 = 300;
/// Words never offered as a completion, besides `query::FILLER`: they complete nothing anyone
/// searches for.
const NOT_OFFERED: &[&str] = &[
    "and", "or", "not", "if", "than", "from", "when", "where", "into", "onto", "over", "only",
    "also", "but", "so", "all", "can", "may", "must", "will", "was", "were", "here", "see", "use",
    "uses", "used", "given", "let", "version",
];

/// What to offer under the search field.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Suggestions {
    /// Whole searches that complete what was typed, best first.
    pub completions: Vec<String>,
    /// Theorems whose Lean name matches: an exact name first, then names that start with what was
    /// typed, then the most used.
    pub theorems: Vec<NameMatch>,
}

/// A theorem a suggestion leads to.
#[derive(Debug, Clone, PartialEq, Eq, FromRow)]
pub struct NameMatch {
    pub project: String,
    /// The project's address, which the theorem's page is built from ([`crate::address`]).
    pub project_address: String,
    /// The project's stored name; the web crate names it from `repo_url` as cards do.
    pub project_name: String,
    pub repo_url: Option<String>,
    pub name: String,
    pub status: String,
    pub used_by: i64,
}

/// What was typed, split into the words before the last one and the word being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Typed<'a> {
    /// Everything before the last word, trimmed: kept as typed in a completion.
    head: &'a str,
    /// The last word, lower case; empty after a space.
    tail: String,
}

fn split(typed: &str) -> Option<Typed<'_>> {
    let trimmed = typed.trim();
    if typed.ends_with(char::is_whitespace) {
        return Some(Typed {
            head: trimmed,
            tail: String::new(),
        });
    }
    let (head, last) = match trimmed.rfind(char::is_whitespace) {
        Some(i) => (trimmed[..i].trim_end(), trimmed[i..].trim_start()),
        None => ("", trimmed),
    };
    // Only a word of letters and digits is completed; a Lean name or a symbol is not.
    if !last.chars().all(char::is_alphanumeric) {
        return None;
    }
    Some(Typed {
        head,
        tail: last.to_lowercase(),
    })
}

/// True for a query that reads as a Lean name: one token with a dot or an underscore.
fn name_like(q: &str) -> bool {
    !q.contains(char::is_whitespace) && q.contains(['.', '_'])
}

/// Suggestions for `typed`, the text of the search field as it is. `popular` are the week's
/// popular searches; those that complete `typed` come first. With `project`, every suggestion
/// comes from that project's results, and the registry's popular searches are left out.
pub async fn suggest(
    pool: &PgPool,
    typed: &str,
    popular: &[String],
    project: Option<Uuid>,
) -> Result<Suggestions, sqlx::Error> {
    let typed: String = typed.trim_start().chars().take(120).collect();
    let trimmed = typed.trim_end();
    if trimmed.chars().count() < 2 {
        return Ok(Suggestions::default());
    }
    let mut completions: Vec<String> = Vec::new();
    let lower = trimmed.to_lowercase();
    for p in popular.iter().filter(|_| project.is_none()) {
        let pl = p.to_lowercase();
        if pl.starts_with(&lower) && pl != lower && completions.len() < 2 {
            completions.push(p.clone());
        }
    }
    if !name_like(trimmed)
        && let Some(t) = split(&typed)
    {
        let words = completing_words(pool, &t, project).await?;
        for w in words {
            let c = if t.head.is_empty() {
                w
            } else {
                format!("{} {w}", t.head)
            };
            if !completions.iter().any(|x| x.eq_ignore_ascii_case(&c))
                && !c.eq_ignore_ascii_case(trimmed)
            {
                completions.push(c);
            }
            if completions.len() >= COMPLETIONS {
                break;
            }
        }
    }
    let theorems = if trimmed.chars().count() >= 3 {
        names(pool, trimmed, project).await?
    } else {
        vec![]
    };
    Ok(Suggestions {
        completions,
        theorems,
    })
}

/// Words that complete the last word typed. Alone, the vocabulary's most common words that
/// start with it; after other words, the most common words among the theorems that match them.
/// Within a project, the words come from its theorems that match what was typed before them, or
/// that contain the word when it is the first.
async fn completing_words(
    pool: &PgPool,
    t: &Typed<'_>,
    project: Option<Uuid>,
) -> Result<Vec<String>, sqlx::Error> {
    let head = Parsed::parse(t.head);
    let mut skip: Vec<String> = head.typed().to_vec();
    skip.extend(
        query::FILLER
            .iter()
            .chain(NOT_OFFERED)
            .map(|w| w.to_string()),
    );
    let alone = t.head.is_empty() || head.is_empty();
    if alone && t.tail.chars().count() < 2 {
        return Ok(vec![]);
    }
    if alone && project.is_none() {
        return sqlx::query_scalar(
            "select word from (
                select word, n from web_search_words
                where word collate \"C\" >= $1 collate \"C\"
                  and word collate \"C\" < ($1 || chr(1114111)) collate \"C\"
                  and word <> $1 and not (word = any($2)) and length(word) >= 3
                limit 5000) w
             order by n desc, word limit $3",
        )
        .bind(&t.tail)
        .bind(&skip)
        .bind(COMPLETIONS as i64)
        .fetch_all(pool)
        .await;
    }
    skip.push(t.tail.clone());
    // Alone in a project, the theorems are those with a word that starts with it.
    let matching = if alone {
        let word: String = t.tail.chars().filter(|c| c.is_alphanumeric()).collect();
        if word.is_empty() {
            return Ok(vec![]);
        }
        format!("{word}:*")
    } else {
        head.all()
    };
    // A uuid carries no quote, so it is safe inside the text.
    let scope = project
        .map(|p| format!("and t.project_id = '{p}'"))
        .unwrap_or_default();
    let sql = format!(
        "with m as (
            select t.search from theorems t
            join projects p on p.id = t.project_id and p.visibility = 'public'
            where t.status in {LISTED_SQL} and t.visibility = 'public'
              and t.search @@ to_tsquery('simple', $1)
              {scope}
            limit $2)
         select x.lexeme from m cross join lateral unnest(ts_filter(m.search, '{{a,b,c}}')) x
         where x.lexeme collate \"C\" >= $3 collate \"C\"
           and x.lexeme collate \"C\" < ($3 || chr(1114111)) collate \"C\"
           and x.lexeme ~ '^[a-z][a-z0-9]+$' and length(x.lexeme) >= 3
           and not (x.lexeme = any($4))
         group by x.lexeme having count(*) >= 2
         order by sum(case when 'A' = any(x.weights) then 3 when 'B' = any(x.weights) then 2
                           else 1 end) desc, x.lexeme
         limit $5"
    );
    sqlx::query_scalar(&sql)
        .bind(matching)
        .bind(COMPLETING_FROM)
        .bind(&t.tail)
        .bind(&skip)
        .bind(COMPLETIONS as i64)
        .fetch_all(pool)
        .await
}

/// Theorems whose names match `q`: names that start with it, the most used names that contain
/// every word typed, and names whose words match every term. At most [`CANDIDATES`] from each,
/// then the best [`THEOREMS`]: an exact name, a name that starts with `q`, then by use in steps of
/// a factor of e, so that one use more does not put a long name before a short one.
///
/// A name's last part is found by its words (`two_le` finds `Nat.Prime.two_le`), never by a
/// pattern with a leading wildcard, which no index bounds.
async fn names(
    pool: &PgPool,
    q: &str,
    project: Option<Uuid>,
) -> Result<Vec<NameMatch>, sqlx::Error> {
    let parsed = Parsed::parse(q);
    let words: Vec<String> = parsed
        .typed()
        .iter()
        .filter(|w| !query::FILLER.contains(&w.as_str()))
        .map(|w| format!("%{}%", like_escape(w)))
        .collect();
    let tsq = parsed.all_weighted(Some('A'));
    let prefix = format!("{}%", like_escape(q));
    let one_token = !q.contains(char::is_whitespace);
    let mut listed = format!("t.status in {LISTED_SQL} and t.visibility = 'public'");
    if let Some(p) = project {
        // A uuid carries no quote, so it is safe inside the text.
        listed.push_str(&format!(" and t.project_id = '{p}'"));
    }

    let mut b: QueryBuilder<Postgres> = QueryBuilder::new("with c as (");
    let mut parts = 0;
    if one_token {
        b.push(format!(
            "(select t.id from theorems t where {listed} and lower(t.name) like "
        ))
        .push_bind(format!("{}%", like_escape(&q.to_lowercase())))
        .push(" limit ")
        .push_bind(CANDIDATES)
        .push(")");
        parts += 1;
    }
    if !words.is_empty() {
        if parts > 0 {
            b.push(" union ");
        }
        // The C collation lets the join use the listed-name index.
        b.push("(select t.id from (select name from web_usage_stats order by used_by desc limit ")
            .push_bind(MOST_USED)
            .push(format!(
                ") u join theorems t on t.name collate \"C\" = u.name collate \"C\"
                 where {listed} and u.name ilike all("
            ))
            .push_bind(words)
            .push(") limit ")
            .push_bind(CANDIDATES)
            .push(")");
        parts += 1;
    }
    if !tsq.is_empty() {
        if parts > 0 {
            b.push(" union ");
        }
        b.push(format!(
            "(select t.id from theorems t where {listed} and t.search @@ to_tsquery('simple', "
        ))
        .push_bind(tsq)
        .push(") limit ")
        .push_bind(CANDIDATES)
        .push(")");
        parts += 1;
    }
    if parts == 0 {
        return Ok(vec![]);
    }
    b.push(
        ") select t.name, p.slug as project, p.address as project_address, p.name as project_name, p.repo_url, t.status, coalesce(u.used_by, 0)::int8 as used_by
         from c join theorems t on t.id = c.id
         join projects p on p.id = t.project_id and p.visibility = 'public'
         left join web_usage_stats u on u.name = t.name
         order by lower(t.name) = lower(",
    )
    .push_bind(q.to_string())
    .push(") desc, t.name ilike ")
    .push_bind(if one_token { prefix } else { String::new() })
    .push(" desc, floor(ln(1 + coalesce(u.used_by, 0))) desc, length(t.name), t.name limit ")
    .push_bind(THEOREMS as i64);
    b.build_query_as().fetch_all(pool).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_what_was_typed() {
        assert_eq!(
            split("quadratic rec"),
            Some(Typed {
                head: "quadratic",
                tail: "rec".into()
            })
        );
        assert_eq!(
            split("quadratic "),
            Some(Typed {
                head: "quadratic",
                tail: String::new()
            })
        );
        assert_eq!(
            split("Quadr"),
            Some(Typed {
                head: "",
                tail: "quadr".into()
            })
        );
        assert_eq!(split("a ≤"), None);
        assert!(name_like("Nat.Prime.tw"));
        assert!(!name_like("prime two"));
    }
}
