//! Search as people write it, against a seeded Postgres: symbols and words that Lean names spell
//! another way, quoted phrases and left-out words, misspelt words corrected (and searched as
//! typed when asked), and the suggestions under the search fields.
//!
//! They need `DATABASE_URL`; without it they print a note and pass.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

async fn json(a: &App, uri: &str) -> Value {
    let r = a.req("GET", uri, &[], None).await;
    assert_eq!(r.status, StatusCode::OK, "{uri}: {}", r.body);
    serde_json::from_str(&r.body).expect("json")
}

fn names(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| i["name"].as_str().unwrap_or_default().to_string())
        .collect()
}

#[tokio::test]
async fn queries_match_the_way_lean_names_are_written() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // A symbol and a word find the token Lean names use for them.
    let v = json(&a, "/api/v1/theorems?q=a%20%E2%88%A3%20b&limit=50").await;
    let found = names(&v);
    assert!(!found.is_empty());
    assert!(found.iter().all(|n| n.contains("dvd")), "{found:?}");
    let v = json(&a, "/api/v1/theorems?q=divides&limit=50").await;
    assert_eq!(v["matched"], "every word");
    assert!(names(&v).contains(&"Nat.Prime.eq_one_or_self_of_dvd".to_string()));
    // A short token matches a whole word of a name: `≤` finds `le`, never `legendre`.
    let v = json(&a, "/api/v1/theorems?q=%E2%89%A4&limit=100").await;
    assert!(names(&v).contains(&"Nat.Prime.two_le".to_string()));
    assert!(!names(&v).contains(&"legendreSym.at_two".to_string()));
    // Filler words are not required, and a phrase finds the token for it.
    let v = json(
        &a,
        "/api/v1/theorems?q=the%20square%20root%20of%20two%20is%20irrational",
    )
    .await;
    assert_eq!(
        names(&v).first().map(String::as_str),
        Some("irrational_sqrt_two")
    );
    let v = json(&a, "/api/v1/theorems?q=infinitely%20many%20primes").await;
    assert_eq!(v["matched"], "every word");
    assert!(names(&v).contains(&"Nat.exists_infinite_primes".to_string()));
    // Quoted words stand together; -word leaves a word out.
    let v = json(&a, "/api/v1/theorems?q=%22quadratic%20reciprocity%22").await;
    assert!(
        names(&v)
            .iter()
            .all(|n| n.contains("quadratic_reciprocity"))
    );
    assert!(!names(&v).is_empty());
    let v = json(&a, "/api/v1/theorems?q=prime%20-dvd&limit=100").await;
    assert!(!names(&v).is_empty());
    assert!(names(&v).iter().all(|n| !n.contains("dvd")));
}

#[tokio::test]
async fn misspelt_words_are_corrected_unless_asked_not_to() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let v = json(&a, "/api/v1/theorems?q=quadratc%20reciprocity").await;
    assert_eq!(v["corrected_query"], "quadratic reciprocity");
    assert_eq!(v["matched"], "every word");
    assert!(names(&v).contains(&"legendreSym.quadratic_reciprocity".to_string()));
    // A Lean name keeps its letter case.
    let v = json(&a, "/api/v1/theorems?q=Nat.Prme.two_le").await;
    assert_eq!(v["corrected_query"], "Nat.Prime.two_le");
    assert_eq!(
        names(&v).first().map(String::as_str),
        Some("Nat.Prime.two_le")
    );
    // As typed: no correction, and the words that do match.
    let v = json(
        &a,
        "/api/v1/theorems?q=quadratc%20reciprocity&as_typed=true",
    )
    .await;
    assert_eq!(v["corrected_query"], Value::Null);
    assert_eq!(v["matched"], "some words");
    let r = a
        .req("GET", "/api/v1/theorems?q=prime&as_typed=maybe", &[], None)
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(r.body.contains("as_typed"));
    // A query that matches as typed is never corrected, and neither is a word being typed.
    let v = json(&a, "/api/v1/theorems?q=quadr").await;
    assert_eq!(v["corrected_query"], Value::Null);

    // The page says what it searched and links the search as typed.
    // A corrected search is not counted towards the popular ones.
    let browser = [
        ("accept", "text/html"),
        (
            "user-agent",
            "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/140.0",
        ),
        ("x-forwarded-for", "10.0.1.1"),
    ];
    let r = a
        .req("GET", "/explore?q=quadratc+reciprocity", &browser, None)
        .await;
    assert!(r.body.contains("Showing results for"), "{}", r.body);
    assert!(
        r.body
            .contains("href=\"/explore?q=quadratc%20reciprocity&#38;verbatim=1\"")
    );
    assert!(r.body.contains("legendreSym"));
    let counted: i64 = sqlx::query_scalar("select count(*) from search_visits")
        .fetch_one(&db.pool)
        .await
        .expect("count");
    assert_eq!(counted, 0);
    let r = a.get("/explore?q=quadratc+reciprocity&verbatim=1").await;
    assert!(!r.body.contains("Showing results for"));
}

#[tokio::test]
async fn suggestions_complete_searches_and_names() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let qs = |v: &Value| -> Vec<String> {
        v["completions"]
            .as_array()
            .expect("completions")
            .iter()
            .map(|c| c["q"].as_str().unwrap_or_default().to_string())
            .collect()
    };
    let theorems = |v: &Value| -> Vec<String> {
        v["theorems"]
            .as_array()
            .expect("theorems")
            .iter()
            .map(|c| c["name"].as_str().unwrap_or_default().to_string())
            .collect()
    };

    // A word is completed from the registry's words.
    let v = json(&a, "/api/v1/suggest?q=quadr").await;
    assert!(qs(&v).contains(&"quadratic".to_string()), "{v}");
    // After a word, the next one comes from the theorems that match it.
    let v = json(&a, "/api/v1/suggest?q=quadratic%20re").await;
    assert_eq!(
        qs(&v).first().map(String::as_str),
        Some("quadratic reciprocity"),
        "{v}"
    );
    assert!(theorems(&v).contains(&"legendreSym.quadratic_reciprocity".to_string()));
    // The start of a Lean name, or of its last part, finds the theorem.
    let v = json(&a, "/api/v1/suggest?q=Nat.Prime.tw").await;
    assert_eq!(
        theorems(&v).first().map(String::as_str),
        Some("Nat.Prime.two_le")
    );
    assert!(qs(&v).is_empty(), "a Lean name is not completed as words");
    let v = json(&a, "/api/v1/suggest?q=two_le").await;
    assert!(theorems(&v).contains(&"Nat.Prime.two_le".to_string()));
    assert!(
        v["theorems"][0]["url"]
            .as_str()
            .unwrap_or_default()
            .starts_with("https://qedsquare.com/leanprover-community/mathlib4/"),
        "{v}"
    );
    // Fields by name, and statement search for a statement.
    let v = json(&a, "/api/v1/suggest?q=number%20th").await;
    assert_eq!(v["fields"][0]["id"], "mathematics/number-theory");
    let v = json(
        &a,
        "/api/v1/suggest?q=theorem%20t%20%3A%201%20%2B%201%20%3D%202",
    )
    .await;
    // The link asks the statement search for the statement typed, under the name its form sends.
    let link = v["statement_search"].as_str().unwrap_or_default();
    let path = link
        .find("/search?")
        .map(|at| &link[at..])
        .unwrap_or_default();
    assert!(
        path.starts_with("/search?mode=statement&statement=theorem"),
        "{link}"
    );
    let r = a.get(path).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("theorem t : 1 + 1 = 2"), "{}", r.body);
    // Too little to go on, and unknown parameters.
    let v = json(&a, "/api/v1/suggest?q=q").await;
    assert!(qs(&v).is_empty() && theorems(&v).is_empty());
    let r = a.req("GET", "/api/v1/suggest?query=prime", &[], None).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    // Suggestions are cached briefly, like every read.
    let r = a.req("GET", "/api/v1/suggest?q=prime", &[], None).await;
    assert_eq!(
        r.headers.get("cache-control").and_then(|v| v.to_str().ok()),
        Some("public, max-age=30")
    );
}

/// Two projects with a theorem of one name: each suggestion says which project it is in, by the
/// name the pages show.
#[tokio::test]
async fn theorem_suggestions_name_their_project() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    sqlx::query(
        "do $$
         declare pid uuid;
         declare n text;
         begin
           -- A registered project keeps the operator's name; suggestions name its repository.
           foreach n in array array['stubbi/qed-examples', 'stubbi/qed-examples/registry-client',
                                    'leanprover-community/registered4'] loop
             insert into projects (slug, source_id, name, fields, repo_key, repo_url)
             select replace(n, '/', '-'), source_id,
                    case when n like 'leanprover%' then 'Registered' else n end, fields,
                    'github.com/' || n, 'https://github.com/' || n
             from projects where slug = 'mathlib' returning id into pid;
             insert into theorems (project_id, name, slug, title, fields, latest_declaration_id,
                                   latest_verification_id, status, first_verified_at,
                                   last_verified_at, search, visibility)
             select pid, 'total_swap', replace(n, '/', '-') || '/total_swap', title, fields,
                    latest_declaration_id, latest_verification_id, status, first_verified_at,
                    last_verified_at, to_tsvector('simple', 'total swap'), visibility
             from theorems where name = 'Nat.Prime.two_le' limit 1;
           end loop;
         end $$",
    )
    .execute(&db.pool)
    .await
    .expect("three projects with one theorem name");
    let a = app_seeded(&db.pool, |_| {}).await;
    let v = json(&a, "/api/v1/suggest?q=total_sw").await;
    let mut names: Vec<&str> = v["theorems"]
        .as_array()
        .expect("theorems")
        .iter()
        .filter(|t| t["name"] == "total_swap")
        .map(|t| t["project_name"].as_str().unwrap_or_default())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "leanprover-community/registered4",
            "stubbi/qed-examples",
            "stubbi/qed-examples/registry-client"
        ],
        "{v}"
    );
}
