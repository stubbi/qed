//! "Has this been proved already?" against statements stored the way the engine stores them
//! (`∀ (a b : Nat), …`), with the inputs the second review sent. Needs `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

fn parse(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

async fn find_mcp(a: &App, args: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "find_statement", "arguments": args}});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(&body.to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    parse(&r)["result"]["structuredContent"].clone()
}

async fn find_rest(a: &App, statement: &str) -> Value {
    let r = a
        .req(
            "POST",
            "/api/v1/statements/find",
            &[("content-type", "application/json")],
            Some(&json!({ "statement": statement }).to_string()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    parse(&r)
}

fn names(v: &Value, list: &str) -> Vec<String> {
    v[list]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x["name"].as_str().map(String::from))
        .collect()
}

/// The engine's printed text of the theorems the reviewers looked for.
const STORED: &[&str] = &[
    "∀ (a b : Nat), a + b = b + a",
    "∃ n, n > 5",
    "∀ (p : Prop), p ∨ ¬p",
    "∀ (n : Nat), n * 1 = n",
    "∀ (n : Nat), n + 0 = n",
    "∀ (l : List Nat), List.reverse (List.reverse l) = l",
];

/// What people and agents sent, and which of `STORED` each must find.
const ASKED: &[(&str, usize)] = &[
    ("theorem t (a b : Nat) : a + b = b + a", 0),
    (
        "theorem Demo.add_comm' (a b : Nat) : a + b = b + a := Nat.add_comm a b",
        0,
    ),
    ("(a b : Nat) : a + b = b + a", 0),
    ("theorem t (a b : ℕ) : a + b = b + a", 0),
    ("∀ a b : Nat, a + b = b + a", 0),
    ("theorem x (a b : ℕ) : a + b = b + a", 0),
    ("∀ (a b : ℕ), a + b = b + a", 0),
    ("theorem q : ∃ n : Nat, n > 5", 1),
    ("theorem t : ∃ n : Nat, n > 5", 1),
    ("theorem e (p : Prop) : p ∨ ¬p", 2),
    ("theorem x (p : Prop) : p ∨ ¬p", 2),
    ("theorem t (n : Nat) : n * 1 = n", 3),
    ("theorem t : ∀ n : Nat, n * 1 = n", 3),
    ("theorem t : ∀ n : Nat, n + 0 = n", 4),
    ("(n : ℕ) : n + 0 = n", 4),
    ("theorem t (n : ℕ) : n + 0 = n", 4),
    ("∀ n : Nat, n + 0 = n", 4),
    ("theorem t (l : List Nat) : l.reverse.reverse = l", 5),
    (
        "theorem x (l : List Nat) : List.reverse (List.reverse l) = l",
        5,
    ),
];

/// SEC3-03: one request with a statement nested thousands of levels deep stopped qed-web. Now it is
/// refused with a reason, on every surface, and the server answers the next request.
#[tokio::test]
async fn deeply_nested_statements_are_refused() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let a = app_seeded(&pool, |_| {}).await;
    let parens = format!("{}True{}", "(".repeat(9_990), ")".repeat(9_990));
    let nots = format!("theorem t : {}True", "¬".repeat(3_500));
    for text in [&parens, &nots] {
        for v in [
            find_rest(&a, text).await,
            find_mcp(&a, json!({ "statement": text })).await,
        ] {
            assert_eq!(v["parsed"], false, "{}", v["answer"]);
            assert!(
                v["answer"]
                    .as_str()
                    .is_some_and(|x| x.contains("400 levels")),
                "{}",
                v["answer"]
            );
        }
    }
    let page = a
        .get(&format!(
            "/search?mode=statement&statement={}",
            "%C2%AC".repeat(3_500) + "True"
        ))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("400 levels"), "site answer");
    let v = find_rest(&a, "theorem t (n : ℕ) : n + 0 = n").await;
    assert_eq!(v["parsed"], true, "{v}");
    db.drop().await;
}

#[tokio::test]
async fn statements_as_people_write_them_find_what_the_engine_stored() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    // Seeded theorems take the engine's text of the reviewers' theorems, and one becomes a pair's
    // disproof of `∀ (l : List Nat), List.reverse l = l`, as the engine records one.
    let picked: Vec<(String, String)> = sqlx::query_as(
        "select t.slug, t.name from theorems t
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
         order by t.slug limit 7",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(picked.len(), 7);
    for (k, text) in STORED.iter().enumerate() {
        sqlx::query(
            "update declarations d set type_text = $2 from theorems t
             where t.slug = $1 and d.id = t.latest_declaration_id",
        )
        .bind(&picked[k].0)
        .bind(text)
        .execute(&pool)
        .await
        .unwrap();
    }
    let disproof = &picked[6];
    sqlx::query("update theorems set kind = 'pair', polarity = 'disproof' where slug = $1")
        .bind(&disproof.0)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "update declarations d set type_text = '¬∀ (l : List Nat), List.reverse l = l' from theorems t
         where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&disproof.0)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update statement_shapes set pending = true")
        .execute(&pool)
        .await
        .unwrap();
    let a = app_seeded(&pool, |_| {}).await;

    for (asked, k) in ASKED {
        let want = &picked[*k].1;
        for (how, v) in [
            ("MCP", find_mcp(&a, json!({ "statement": asked })).await),
            ("REST", find_rest(&a, asked).await),
        ] {
            assert!(
                names(&v, "exact").contains(want),
                "{how} {asked}: expected {want} ({}): {v}",
                STORED[*k]
            );
            assert!(
                v["answer"]
                    .as_str()
                    .is_some_and(|x| x.starts_with("Probably.")),
                "{how} {asked}: {v}"
            );
            assert!(
                v["exact"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .all(|x| x["match"] == "same_statement"),
                "{v}"
            );
        }
    }

    // AGT2-6: a verified disproof is its own result, under every spelling of the refuted claim.
    for asked in [
        "theorem t (l : List Nat) : List.reverse l = l",
        "theorem t (l : List Nat) : l.reverse = l",
        "∀ (l : List Nat), List.reverse l = l",
        "∀ l : List ℕ, l.reverse = l",
    ] {
        let v = find_mcp(&a, json!({ "statement": asked })).await;
        assert_eq!(
            names(&v, "disproved"),
            vec![disproof.1.clone()],
            "{asked}: {v}"
        );
        assert_eq!(v["disproved"][0]["match"], "negation", "{v}");
        assert_eq!(v["disproved"][0]["polarity"], "disproof", "{v}");
        assert!(
            v["answer"]
                .as_str()
                .is_some_and(|x| x.starts_with("Probably disproved.")),
            "{asked}: {v}"
        );
        assert!(
            !names(&v, "similar").contains(&disproof.1),
            "a disproof is not offered as a similar statement: {v}"
        );
    }
    // The negation itself, in other spellings, finds the disproof as the same statement.
    for asked in [
        "theorem t : ¬ ∀ l : List Nat, List.reverse l = l",
        "¬(∀ (l : List Nat), List.reverse l = l)",
    ] {
        let v = find_rest(&a, asked).await;
        assert!(names(&v, "exact").contains(&disproof.1), "{asked}: {v}");
    }
    let page = a
        .get("/search?mode=statement&statement=theorem+t+%28l+%3A+List+Nat%29+%3A+l.reverse+%3D+l")
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Probably disproved."), "site answer");
    assert!(
        page.body.contains("Disproofs of this statement"),
        "site list"
    );
    assert!(
        page.body.contains("Disproof of "),
        "the row names the disproof"
    );

    // AGT2-9: a hash that matches nothing says QED looked up a hash, not text.
    let v = find_mcp(&a, json!({ "statement_sha256": "0".repeat(64) })).await;
    assert_eq!(
        v["answer"],
        "No match. QED lists no verified theorem with this hash."
    );
    let v = find_mcp(&a, json!({ "type_sha256": "1".repeat(64) })).await;
    assert_eq!(
        v["answer"],
        "No match. QED lists no verified theorem with this hash."
    );
    let v = find_mcp(
        &a,
        json!({ "statement": "theorem t (n : ℕ) : n * 7 = 7 * n + 0 * n" }),
    )
    .await;
    if names(&v, "exact").is_empty() && names(&v, "disproved").is_empty() {
        assert_eq!(
            v["answer"],
            "No match. QED compared the statement as text, so this does not mean it is unproved."
        );
    }

    // A theorem the engine lists after the site started is found by its shape at once.
    let (slug, name): (String, String) = sqlx::query_as(
        "select t.slug, t.name from theorems t
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
         order by t.slug desc limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let (vid, did): (uuid::Uuid, uuid::Uuid) = sqlx::query_as(
        "select d.verification_id, d.id from theorems t join declarations d on d.id = t.latest_declaration_id where t.slug = $1",
    )
    .bind(&slug)
    .fetch_one(&pool)
    .await
    .unwrap();
    let new_decl: uuid::Uuid = sqlx::query_scalar(
        "insert into declarations (verification_id, name, kind, type_text, type_sha256, value_sha256, axioms, uses)
         select $1, name || '_again', kind, '∀ (x y z : Nat), x * (y + z) = x * y + x * z', type_sha256, value_sha256, axioms, uses
         from declarations where id = $2 returning id",
    )
    .bind(vid)
    .bind(did)
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query("update theorems set latest_declaration_id = $2 where slug = $1")
        .bind(&slug)
        .bind(new_decl)
        .execute(&pool)
        .await
        .unwrap();
    let v = find_rest(
        &a,
        "theorem mul_add' (a b c : ℕ) : a * (b + c) = a * b + a * c",
    )
    .await;
    assert!(names(&v, "exact").contains(&name), "{v}");

    db.drop().await;
}
