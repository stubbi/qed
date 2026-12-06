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

pub mod explore;
pub mod fields;
pub mod kernels;
pub mod log;
pub mod native_search;
pub mod owners;
pub mod query;
pub mod registry;
pub mod runs;
pub mod search;
pub mod shapes;
pub mod statement;
pub mod stats;
pub mod submissions;
pub mod suggest;
pub mod theorems;
pub mod trust;
pub mod verifications;

use sqlx::PgPool;

/// Statuses that may be listed, linked from lists and indexed by search engines.
pub const LISTED: &[&str] = &["verified", "conditional"];

/// `LISTED` as SQL, written literally so the planner can use the partial indexes of
/// `migrations/0103_web_scale.sql` in generic plans as well.
pub const LISTED_SQL: &str = "('verified', 'conditional')";

/// The axioms QED counts as proved. Any other axiom makes a theorem conditional.
pub const STANDARD_AXIOMS: &[&str] = &["propext", "Classical.choice", "Quot.sound"];

/// True when `axiom` is one of the three standard axioms.
pub fn is_standard_axiom(axiom: &str) -> bool {
    STANDARD_AXIOMS.contains(&axiom)
}

#[cfg(test)]
mod axiom_tests {
    use super::*;

    const BIG: &str = "Nd.big._native.native_decide.ax_1_1";
    const DECIDE: &str = "Decidable.decide (2 ^ 64 % 7 = 2) = Bool.true";

    fn source(statement: &str, line: i32, parent_line: i32, used: bool) -> AxiomSource<'_> {
        AxiomSource {
            statement,
            line: Some(line),
            parent: Some((Some(parent_line), used)),
        }
    }

    /// As Lean 4.36 exports `theorem Nd.big : 2 ^ 64 % 7 = 2 := by` on line 4 with `native_decide`
    /// on line 5.
    #[test]
    fn native_decide_axioms_are_explained_on_both_toolchains() {
        let nd = |a, d| axiom_meaning(a, d).is_some_and(|m| m.contains("native_decide"));
        assert!(nd("Lean.ofReduceBool", None));
        assert!(nd(BIG, Some(source(DECIDE, 5, 4, true))));
        assert!(nd(BIG, Some(source(DECIDE, 4, 4, true))));
        assert!(axiom_meaning("Demo.big", None).is_none());
        assert!(axiom_meaning("propext", None).is_none());
    }

    /// UX3-3: a source can write an axiom of that name. Lean 4.36 accepts each of these.
    #[test]
    fn an_axiom_the_source_wrote_is_the_sources() {
        let own = Some(DECLARED);
        let unparented = AxiomSource {
            statement: DECIDE,
            line: Some(2),
            parent: None,
        };
        let no_line = AxiomSource {
            statement: DECIDE,
            line: None,
            parent: Some((Some(1), true)),
        };
        for (why, d) in [
            ("another statement", source("2 + 2 = 5", 5, 4, true)),
            (
                "before the theorem that uses it",
                source(DECIDE, 2, 3, true),
            ),
            (
                "after a declaration that does not use it",
                source(DECIDE, 2, 1, false),
            ),
            ("no declaration of that name", unparented),
            ("no source line", no_line),
        ] {
            assert_eq!(axiom_meaning(BIG, Some(d)), own, "{why}");
        }
        let demo = source("False", 3, 1, true);
        assert_eq!(axiom_meaning("Demo.big", Some(demo)), own);
        assert!(axiom_meaning(BIG, None).is_none());
        assert_eq!(native_decide_parent(BIG), Some("Nd.big"));
        assert_eq!(native_decide_parent("Nd.big"), None);
    }
}

const NATIVE_DECIDE: &str = "The proof uses native_decide: Lean's compiler compiled a decision \
     procedure and ran it, and this axiom states the result. It trusts the compiler and the code \
     it ran, which no kernel checked.";

const DECLARED: &str = "The run's source declares this axiom.";

/// What the run exported about an axiom it declares, for `axiom_meaning`.
#[derive(Debug, Clone, Copy)]
pub struct AxiomSource<'a> {
    pub statement: &'a str,
    pub line: Option<i32>,
    /// The declaration the name places it in (`T` for `T._native.native_decide.ax_1_1`), when the
    /// run exported one: its source line, and whether it uses the axiom.
    pub parent: Option<(Option<i32>, bool)>,
}

/// `T` for an axiom named as `native_decide` names its axioms from Lean 4.36,
/// `T._native.native_decide.ax_1_1`.
pub fn native_decide_parent(axiom: &str) -> Option<&str> {
    let (head, _) = axiom.split_once(".native_decide.ax_")?;
    Some(head.strip_suffix("._native").unwrap_or(head))
}

/// What an axiom outside the standard three means, in one sentence, when QED knows. `declared` is
/// what the run exported about it, when the run declares it.
///
/// `Lean.ofReduceBool` (what `native_decide` adds before Lean 4.36) and `Lean.trustCompiler` are
/// known by name: a run's constant of that name must equal `Init`'s (the core check). From 4.36
/// `native_decide` adds one axiom per use, `T._native.native_decide.ax_1_1`, while it elaborates
/// `T`. A source can write that name too. The compiler's axiom states
/// `Decidable.decide p = Bool.true`, `T` uses it, and its line is the tactic's, inside `T`. A
/// source's own axiom that `T` uses comes before `T`, and an earlier `T` cannot use a later axiom.
/// What is left is a tactic of the source's own that adds such an axiom while `T` elaborates; that
/// axiom still states that a decision procedure returns `true`.
pub fn axiom_meaning(axiom: &str, declared: Option<AxiomSource<'_>>) -> Option<&'static str> {
    match axiom {
        "Lean.ofReduceBool" => return Some(NATIVE_DECIDE),
        "Lean.trustCompiler" => {
            return Some(
                "This axiom states that Lean's compiler is correct. No kernel checks that.",
            );
        }
        _ => {}
    }
    let d = declared?;
    let inside = match (d.parent, d.line) {
        (Some((Some(start), true)), Some(line)) => line >= start,
        _ => false,
    };
    let generated = inside
        && native_decide_parent(axiom).is_some()
        && d.statement.starts_with("Decidable.decide ")
        && d.statement.ends_with(" = Bool.true");
    Some(if generated { NATIVE_DECIDE } else { DECLARED })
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
            ("explore.rs", include_str!("explore.rs")),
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
