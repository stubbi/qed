//! "Has this been proved already?" against statements stored the way the engine stores them
//! (`∀ (a b : Nat), …`), with the inputs the second and third reviews sent. A hash match is exact;
//! a text match is only ever a candidate. Needs `DATABASE_URL`.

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
    // Round 3: AGT3-1's `Agt.k_comb`, SEO3-1's `Neg.no_pred_zero` (about Nat, its `∃` printed
    // without a type), and UX3-1's `Arith.exists_neg` (about Int) with and without its type.
    "∀ (p q : Prop), p → q → p",
    "¬∃ n, n + 1 = 0",
    "∃ (x : Int), x < 0",
    "∃ x, x < 0",
    // UX3-2: the engine's text of theorems Lean prints with field notation, `max`, `min` and `↑`.
    "∀ (l m : List Nat), List.length (l ++ m) = List.length l + List.length m",
    "List.length [1, 2, 3] = 3",
    "∀ (x : Nat) (f : Nat → Nat), Prod.fst (x, f x) = x",
    "∀ (a b : Nat), Max.max a b = Max.max b a",
    "∀ (a b : Nat), Min.min a b ≤ a",
    "∀ (n : Nat), -(↑n : Int) + (↑n : Int) = 0",
    "∀ (n : Nat), 2 * n = n + n",
    // UX3-7.
    "∀ (m n : Nat), m % 2 = 1 → n % 2 = 1 → m * n % 2 = 1",
    "∀ (p q : Prop), p ∧ q → q ∧ p",
];

/// The pair's disproof the seed turns one theorem into.
const DISPROOF: usize = STORED.len();

/// What people and agents sent, and which of `STORED` each must find with the same shape.
const SAME_SHAPE: &[(&str, usize)] = &[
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
    ("theorem t : ∃ n, n > 5", 1),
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
    ("theorem t (p q : Prop) : p → q → p", 6),
    ("theorem t : ∃ x : ℤ, x < 0", 8),
];

/// Inputs where one side leaves a binder type out: a close statement, never the same shape. The
/// last three are AGT3-5's.
const AGREES: &[(&str, usize)] = &[
    ("theorem q : ∃ n : Nat, n > 5", 1),
    ("theorem t : ∃ n : Nat, n > 5", 1),
    ("theorem t : ∀ n, n + 0 = n", 4),
    ("theorem t : ∀ a b, a + b = b + a", 0),
    ("theorem t : ∀ n, n * 1 = n", 3),
];

/// UX3-2: each theorem as Lean 4.36's `#check` or infoview prints it.
const CHECK_FORMS: &[(&str, usize)] = &[
    (
        "∀ (l m : List Nat), (l ++ m).length = l.length + m.length",
        10,
    ),
    ("theorem t : [1, 2, 3].length = 3", 11),
    ("theorem t (x : ℕ) (f : ℕ → ℕ) : (x, f x).fst = x", 12),
    ("∀ (a b : Nat), max a b = max b a", 13),
    ("theorem t (a b : ℕ) : min a b ≤ a", 14),
    ("theorem t (n : ℕ) : -↑n + ↑n = 0", 15),
    ("theorem t (n : ℕ) : -(n : ℤ) + (n : ℤ) = 0", 15),
    ("Arith.two_mul' : ∀ (n : Nat), 2 * n = n + n", 16),
    ("@Arith.two_mul' : ∀ (n : Nat), 2 * n = n + n", 16),
];

/// UX3-7: brackets that change nothing and ASCII connectives, each with the same shape.
const SPELLINGS: &[(&str, usize)] = &[
    ("theorem em (p : Prop) : p ∨ (¬p)", 2),
    (
        "theorem t (m n : ℕ) (hm : m % 2 = 1) (hn : n % 2 = 1) : (m * n) % 2 = 1",
        17,
    ),
    ("theorem t (p q : Prop) : p /\\ q -> q /\\ p", 18),
];

/// SEO3-1, AGT3-1 and UX3-1: inputs that are neither the same statement as, nor the negation of,
/// the stored one they were matched with in round 3.
const NEITHER: &[(&str, usize)] = &[
    ("theorem t (p q : Prop) : (p → q) → p", 6),
    ("theorem t (p q : Prop) (h : p → q) : p", 6),
    ("theorem t : ∃ n : Int, n + 1 = 0", 7),
    ("theorem t : ∃ x : Fin 2, x > 5", 1),
    ("theorem t : ∃ n : Int, n > 5", 1),
    ("theorem t : ∃ n : ℕ, n < 0", 8),
    ("theorem t : ∃ x : ℝ, x < 0", 8),
    ("theorem t : ∃ n : ℕ, n < 0", 9),
    ("theorem t : ∃ x : ℝ, x < 0", 9),
    ("theorem t : ∃ x : ℤ, x < 0", 9),
];

/// Words round 3 found turning a text match into a claim. No answer, list or description says them.
const CLAIMS: &[&str] = &[
    "Probably",
    "same statement",
    "same_statement",
    "disproved",
    "does not hold as written",
    "do not try to prove",
];

fn claims(text: &str) -> Vec<&'static str> {
    CLAIMS
        .iter()
        .copied()
        .filter(|c| text.contains(c))
        .collect()
}

fn matched<'a>(v: &'a Value, list: &str, name: &str) -> Option<&'a Value> {
    v[list]
        .as_array()
        .into_iter()
        .flatten()
        .find(|x| x["name"] == name)
}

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
async fn statements_as_people_write_them_find_candidates_never_claims() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    // Seeded theorems take the engine's text of the reviewers' theorems, and one more becomes a
    // pair's disproof of `∀ (l : List Nat), List.reverse l = l`, as the engine records one.
    let picked: Vec<(String, String)> = sqlx::query_as(
        "select t.slug, t.name from theorems t
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
         order by t.slug limit $1",
    )
    .bind(STORED.len() as i64 + 1)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(picked.len(), STORED.len() + 1);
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
    let disproof = &picked[DISPROOF];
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
    let both = |asked: &'static str| {
        let a = &a;
        async move {
            [
                ("MCP", find_mcp(a, json!({ "statement": asked })).await),
                ("REST", find_rest(a, asked).await),
            ]
        }
    };
    let mut answers: Vec<String> = Vec::new();

    for (asked, k) in SAME_SHAPE {
        let want = &picked[*k].1;
        for (how, v) in both(asked).await {
            assert_eq!(
                matched(&v, "similar", want).map(|x| x["match"].clone()),
                Some(json!("same_shape")),
                "{how} {asked}: expected {want} ({}): {v}",
                STORED[*k]
            );
            assert!(names(&v, "exact").is_empty(), "{how} {asked}: {v}");
            let answer = v["answer"].as_str().unwrap_or_default();
            assert!(
                answer.starts_with("No exact match."),
                "{how} {asked}: {answer}"
            );
            assert!(
                answer.contains("QED compared the text, not the types"),
                "{how} {asked}: {answer}"
            );
            answers.push(answer.to_string());
        }
    }
    for (asked, k) in AGREES {
        let want = &picked[*k].1;
        for (how, v) in both(asked).await {
            let m = matched(&v, "similar", want)
                .unwrap_or_else(|| panic!("{how} {asked}: expected {want} in similar: {v}"));
            assert_eq!(m["match"], "similar_statement", "{how} {asked}: {v}");
            assert!(m["score"].as_f64().is_some_and(|s| s > 0.5), "{v}");
        }
    }
    for (asked, k) in CHECK_FORMS {
        let want = &picked[*k].1;
        for (how, v) in both(asked).await {
            assert!(
                matched(&v, "similar", want).is_some(),
                "{how} {asked}: expected {want} ({}): {v}",
                STORED[*k]
            );
        }
    }
    for (asked, k) in SPELLINGS {
        let want = &picked[*k].1;
        for (how, v) in both(asked).await {
            assert_eq!(
                matched(&v, "similar", want).map(|x| x["match"].clone()),
                Some(json!("same_shape")),
                "{how} {asked}: expected {want} ({}): {v}",
                STORED[*k]
            );
        }
    }
    for (asked, k) in NEITHER {
        let other = &picked[*k].1;
        for (how, v) in both(asked).await {
            assert!(
                matched(&v, "similar", other).is_none_or(|x| x["match"] == "similar_statement"),
                "{how} {asked}: {other} ({}) as the same shape: {v}",
                STORED[*k]
            );
            assert!(
                matched(&v, "negations", other).is_none(),
                "{how} {asked}: {other} ({}) as a negation: {v}",
                STORED[*k]
            );
            assert!(names(&v, "exact").is_empty(), "{v}");
            answers.push(v["answer"].as_str().unwrap_or_default().to_string());
        }
    }
    // Where the stored text writes the type, a statement about another type is not offered at
    // all; where it leaves the type out, it is at most a close statement with a score.
    for asked in ["theorem t : ∃ n : ℕ, n < 0", "theorem t : ∃ x : ℝ, x < 0"] {
        let v = find_rest(&a, asked).await;
        assert!(
            matched(&v, "similar", &picked[8].1).is_none(),
            "{asked}: {v}"
        );
    }

    // A verified disproof is a negation candidate under every spelling of the refuted claim.
    for asked in [
        "theorem t (l : List Nat) : List.reverse l = l",
        "theorem t (l : List Nat) : l.reverse = l",
        "∀ (l : List Nat), List.reverse l = l",
        "∀ l : List ℕ, l.reverse = l",
    ] {
        let v = find_mcp(&a, json!({ "statement": asked })).await;
        assert_eq!(
            names(&v, "negations"),
            vec![disproof.1.clone()],
            "{asked}: {v}"
        );
        assert_eq!(v["negations"][0]["match"], "negated_shape", "{v}");
        assert_eq!(v["negations"][0]["polarity"], "disproof", "{v}");
        let answer = v["answer"].as_str().unwrap_or_default();
        assert!(answer.starts_with("No exact match."), "{asked}: {answer}");
        assert!(answer.contains("see negations"), "{asked}: {answer}");
        assert!(
            !names(&v, "similar").contains(&disproof.1),
            "a negation is not offered as a similar statement: {v}"
        );
        answers.push(answer.to_string());
    }
    // AGT3-6: the negation of a proved statement lists the proof, and the answer and the note say
    // so: not every negation candidate states a `¬`.
    let v = find_rest(&a, "theorem t : ¬ ∀ n : Nat, n + 0 = n").await;
    assert_eq!(
        matched(&v, "negations", &picked[4].1).map(|x| x["match"].clone()),
        Some(json!("negated_shape")),
        "{v}"
    );
    assert!(
        v["answer"]
            .as_str()
            .is_some_and(|x| x.contains("or yours as the negation of theirs")),
        "{v}"
    );
    assert!(
        v["note"]
            .as_str()
            .is_some_and(|x| x.contains("or yours as the negation of it")),
        "{v}"
    );
    // The negation itself, in other spellings, finds the disproof with the same shape.
    for asked in [
        "theorem t : ¬ ∀ l : List Nat, List.reverse l = l",
        "¬(∀ (l : List Nat), List.reverse l = l)",
    ] {
        let v = find_rest(&a, asked).await;
        assert_eq!(
            matched(&v, "similar", &disproof.1).map(|x| x["match"].clone()),
            Some(json!("same_shape")),
            "{asked}: {v}"
        );
    }
    for answer in &answers {
        assert!(claims(answer).is_empty(), "{answer}");
    }

    // The site words the same answer for people and shows each candidate's whole statement.
    let page = a
        .get("/search?mode=statement&statement=theorem+t+%28l+%3A+List+Nat%29+%3A+l.reverse+%3D+l")
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("Verified theorems that read as the negation of your statement"),
        "site list"
    );
    assert!(
        page.body.contains("Disproof of "),
        "the row names the disproof"
    );
    assert!(page.body.contains("They are listed below."), "site answer");
    assert!(
        !page.body.contains("see negations"),
        "an API field in the site's words"
    );
    assert!(claims(&page.body).is_empty(), "{:?}", claims(&page.body));
    for (q, other) in [
        ("∃ n : Int, n + 1 = 0", 7),
        ("∃ x : Fin 2, x > 5", 1),
        ("∃ n : ℕ, n < 0", 8),
    ] {
        for path in [
            format!("/search?mode=statement&statement={}", enc(q)),
            format!("/search?q={}", enc(q)),
        ] {
            let page = a.get(&path).await;
            assert_eq!(page.status, StatusCode::OK);
            assert!(
                claims(&page.body).is_empty(),
                "{path}: {:?}",
                claims(&page.body)
            );
            assert!(!page.body.contains("This statement, "), "{path}");
            if other != 1 {
                assert!(!page.body.contains(&name_html(&picked[other].1)), "{path}");
            }
        }
    }

    // No tool description or schema states a text match as a fact.
    let tools = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string()),
        )
        .await;
    let find = parse(&tools)["result"]["tools"]
        .as_array()
        .and_then(|t| t.iter().find(|t| t["name"] == "find_statement").cloned())
        .expect("find_statement");
    assert!(
        claims(&find.to_string()).is_empty(),
        "{:?}",
        claims(&find.to_string())
    );
    let spec = a.get("/api/openapi.json").await;
    let matches = parse(&spec)["components"]["schemas"]["StatementMatches"].to_string();
    assert!(claims(&matches).is_empty(), "{:?}", claims(&matches));

    // A hash that matches nothing says QED looked up a hash, not text.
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
    if names(&v, "similar").is_empty() && names(&v, "negations").is_empty() {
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
    assert!(names(&v, "similar").contains(&name), "{v}");

    db.drop().await;
}

fn enc(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// A theorem name as list rows print it, with break opportunities after dots and underscores.
fn name_html(name: &str) -> String {
    name.replace('.', ".<wbr>").replace('_', "_<wbr>")
}
