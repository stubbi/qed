//! A review is an opinion and never a verdict (ADR 0001). This test holds that in the schema:
//! the review migration creates no trigger, rule or function, writes no table but its own, and
//! has foreign keys only between review tables; the crate's SQL names only review tables. With
//! `DATABASE_URL`, `tests/pg.rs` checks the same in a live database and runs a review beside a
//! verified theorem.

use std::collections::BTreeSet;
use std::path::PathBuf;

const OWNED: &[&str] = &[
    "review_requests",
    "reviews",
    "review_agreements",
    "review_budget_months",
];

fn read(relative: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(relative);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// Lower-case words of `sql` with `--` comments removed.
fn words(sql: &str) -> Vec<String> {
    sql.lines()
        .map(|l| l.split("--").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.' || c == '$'))
        .filter(|w| !w.is_empty())
        .map(String::from)
        .collect()
}

/// The table named after each occurrence of `keyword` (one or two words), skipping `if`, `not`,
/// `exists` and `only`. `for update` (a row lock) and `do update` (an upsert) name no table.
fn targets(words: &[String], keyword: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    for i in 0..words.len() {
        if words[i..].len() > keyword.len()
            && keyword.iter().zip(&words[i..]).all(|(k, w)| k == w)
            && !(i > 0 && matches!(words[i - 1].as_str(), "for" | "do"))
            && let Some(name) = words[i + keyword.len()..]
                .iter()
                .find(|w| !matches!(w.as_str(), "if" | "not" | "exists" | "only"))
        {
            out.push(name.rsplit('.').next().unwrap_or(name).to_string());
        }
    }
    out
}

/// The text of every string literal in a Rust source file.
fn string_literals(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '/' && chars.peek() == Some(&'/') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
        } else if c == '"' {
            let mut s = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '\\' => {
                        chars.next();
                        s.push(' ');
                    }
                    '"' => break,
                    c => s.push(c),
                }
            }
            out.push(s);
        }
    }
    out
}

#[test]
fn the_migration_touches_only_review_tables() {
    let w = words(&read("../../migrations/0202_trust_reviews.sql"));
    let created: BTreeSet<String> = targets(&w, &["create", "table"]).into_iter().collect();
    assert_eq!(created, OWNED.iter().map(|s| s.to_string()).collect());
    for referenced in targets(&w, &["references"]) {
        assert!(
            OWNED.contains(&referenced.as_str()),
            "foreign key to {referenced}"
        );
    }
    for forbidden in [
        &["trigger"][..],
        &["rule"],
        &["function"],
        &["procedure"],
        &["do"],
        &["policy"],
        &["view"],
    ] {
        assert!(targets(&w, forbidden).is_empty(), "{forbidden:?}");
    }
    for keyword in [
        &["alter", "table"][..],
        &["insert", "into"],
        &["update"],
        &["delete", "from"],
        &["truncate"],
        &["drop", "table"],
        &["on"],
    ] {
        for t in targets(&w, keyword) {
            assert!(OWNED.contains(&t.as_str()), "{keyword:?} {t}");
        }
    }
}

#[test]
fn the_postgres_store_names_only_review_tables() {
    let sql: Vec<String> = string_literals(&read("src/pg.rs"))
        .into_iter()
        .filter(|s| {
            let l = s.to_lowercase();
            ["select ", "insert ", "update ", "delete "]
                .iter()
                .any(|k| l.contains(k))
        })
        .collect();
    assert!(sql.len() >= 15, "found {} statements", sql.len());
    let mut named = BTreeSet::new();
    for statement in &sql {
        let w = words(statement);
        for keyword in [&["from"][..], &["into"], &["update"], &["join"], &["table"]] {
            named.extend(targets(&w, keyword));
        }
    }
    let owned: BTreeSet<String> = OWNED.iter().map(|s| s.to_string()).collect();
    assert!(named.is_subset(&owned), "{named:?}");
    assert!(named.contains("reviews") && named.contains("review_budget_months"));
}

#[test]
fn no_other_source_file_holds_sql() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|n| n == "pg.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        for needle in [
            "sqlx::query",
            "insert into",
            "update theorems",
            "delete from",
        ] {
            assert!(
                !text.contains(needle),
                "{} contains {needle:?}",
                path.display()
            );
        }
    }
}
