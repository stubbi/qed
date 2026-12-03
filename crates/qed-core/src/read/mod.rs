//! Read-only queries for the site, the REST API and the MCP server.
//!
//! Nothing in this module writes registry data. Every function takes a pool and returns view
//! models shaped for display; the write side (ingest, verification, the log) belongs to the worker.
//! The one exception is `stats::refresh`, which recomputes the summary views derived from it.
//!
//! Lists page by keyset (the last row's sort key), never by `OFFSET`, so a page deep in a list of
//! millions costs the same as the first. A test reads this module and fails on `offset`.
//!
//! Some tables are still being designed by the engine (steps, logs, witness runs, Rekor entries).
//! Queries against them read rows as `jsonb` (`to_jsonb(t.*)`) and pick the fields they know, so a
//! column added later does not break the site, and a missing table reads as "none yet".

pub mod fields;
pub mod kernels;
pub mod log;
pub mod registry;
pub mod runs;
pub mod search;
pub mod shapes;
pub mod statement;
pub mod stats;
pub mod submissions;
pub mod theorems;
pub mod trust;
pub mod verifications;

use sqlx::PgPool;

/// Statuses that may be listed, linked from lists and indexed by search engines.
pub const LISTED: &[&str] = &["verified", "conditional"];

/// `LISTED` as SQL, written literally so the planner can use the partial indexes of
/// `migrations/0103_web_scale.sql` in generic plans as well.
pub const LISTED_SQL: &str = "('verified', 'conditional')";

/// The declarations a sealed run `v` lists, as SQL: the count its attestation states, which the
/// worker writes into `verifications.stats` with the declarations themselves, or the rows recorded
/// for a run whose stats lack it. Reading the stats takes constant time; counting the rows of a
/// Mathlib run reads hundreds of thousands.
pub const DECLARATIONS: &str = "coalesce(case when jsonb_typeof(v.stats->'declarations') = 'number'
                                     then (v.stats->>'declarations')::bigint end,
                                (select count(*) from declarations d where d.verification_id = v.id))";

/// The axioms QED counts as proved. Any other axiom makes a theorem conditional.
pub const STANDARD_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

/// True when `axiom` is one of the three standard axioms.
pub fn is_standard_axiom(axiom: &str) -> bool {
    STANDARD_AXIOMS.contains(&axiom)
}

#[cfg(test)]
mod axiom_tests {
    use super::*;

    #[test]
    fn native_decide_axioms_are_explained_on_both_toolchains() {
        for a in [
            "Lean.ofReduceBool",
            "Edge.native._native.native_decide.ax_1_1",
        ] {
            assert!(axiom_meaning(a).unwrap().contains("native_decide"), "{a}");
        }
        assert!(axiom_meaning("Demo.big").is_none());
        assert!(axiom_meaning("propext").is_none());
    }
}

/// What an axiom outside the standard three means, in one sentence, when QED knows: the axioms
/// `native_decide` adds (`Lean.ofReduceBool` before Lean 4.36, one `…native_decide.ax_…` per use
/// from 4.36) and `Lean.trustCompiler`.
pub fn axiom_meaning(axiom: &str) -> Option<&'static str> {
    let native = axiom == "Lean.ofReduceBool"
        || axiom.contains("._native.native_decide.ax_")
        || axiom.contains(".native_decide.ax_");
    if native {
        Some(
            "The proof uses native_decide: Lean's compiler compiled a decision procedure and ran \
             it, and this axiom states the result. It trusts the compiler and the code it ran, \
             which no kernel checked.",
        )
    } else if axiom == "Lean.trustCompiler" {
        Some("This axiom states that Lean's compiler is correct. No kernel checks that.")
    } else {
        None
    }
}

/// Escape `%`, `_` and `\` for a `LIKE` pattern.
pub fn like_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Whether a table exists in the current schema. Used for tables the engine adds later.
pub async fn table_exists(pool: &PgPool, name: &str) -> Result<bool, sqlx::Error> {
    let found: Option<String> = sqlx::query_scalar("select to_regclass($1)::text")
        .bind(name)
        .fetch_one(pool)
        .await?;
    Ok(found.is_some())
}

/// The names of the columns of a table, for tables whose shape is still moving.
pub async fn table_columns(pool: &PgPool, name: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "select column_name::text from information_schema.columns
         where table_schema = current_schema() and table_name = $1 order by ordinal_position",
    )
    .bind(name)
    .fetch_all(pool)
    .await
}

/// A JSON string field, or `None`.
pub(crate) fn jstr(v: &serde_json::Value, key: &str) -> Option<String> {
    match v.get(key) {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(serde_json::Value::Number(n)) => Some(n.to_string()),
        _ => None,
    }
}

/// A JSON number field as `f64`, or `None`.
pub(crate) fn jf64(v: &serde_json::Value, key: &str) -> Option<f64> {
    v.get(key).and_then(|x| x.as_f64())
}

/// A JSON integer field, or `None`.
pub(crate) fn ji64(v: &serde_json::Value, key: &str) -> Option<i64> {
    v.get(key).and_then(|x| x.as_i64())
}

/// Whether a theorem record is a disproof: a pair whose solution proves the negation of the
/// statement the record is named after.
pub fn is_disproof(polarity: Option<&str>) -> bool {
    polarity == Some("disproof")
}

#[cfg(test)]
mod tests {
    #[test]
    fn like_escape_escapes_wildcards() {
        assert_eq!(super::like_escape("two_le%"), "two\\_le\\%");
    }

    /// Lists page by keyset. An `OFFSET` makes page n cost n pages, which at millions of
    /// theorems is a page that never loads.
    #[test]
    fn no_query_pages_by_offset() {
        let sources = [
            ("fields.rs", include_str!("fields.rs")),
            ("kernels.rs", include_str!("kernels.rs")),
            ("log.rs", include_str!("log.rs")),
            ("registry.rs", include_str!("registry.rs")),
            ("runs.rs", include_str!("runs.rs")),
            ("search.rs", include_str!("search.rs")),
            ("statement.rs", include_str!("statement.rs")),
            ("stats.rs", include_str!("stats.rs")),
            ("submissions.rs", include_str!("submissions.rs")),
            ("theorems.rs", include_str!("theorems.rs")),
            ("trust.rs", include_str!("trust.rs")),
            ("verifications.rs", include_str!("verifications.rs")),
        ];
        for (file, text) in sources {
            let lower = text.to_lowercase();
            for (i, _) in lower.match_indices("offset") {
                let rest = lower[i + 6..].trim_start();
                let next = rest.chars().next().unwrap_or(' ');
                assert!(
                    !(next == '$' || next == '{' || next.is_ascii_digit()),
                    "{file} pages by OFFSET near byte {i}"
                );
            }
        }
    }
}
