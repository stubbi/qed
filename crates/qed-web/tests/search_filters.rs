//! Search by the constants a statement mentions, and the qualifiers of the search box, on the
//! site, REST and MCP (issue 8). The expected answers come from the fixture: for each Mathlib
//! theorem, `type_uses` is what Lean reports for its type alone, `uses` for its type and proof.
//! Needs `DATABASE_URL`.

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

const FIXTURE: &str = include_str!("../fixtures/mathlib-theorems.json");

fn parse(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

fn names(v: &Value) -> BTreeSet<String> {
    v["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {v}"))
        .iter()
        .map(|i| i["name"].as_str().unwrap_or("").to_string())
        .collect()
}

/// Mathlib fixture theorems whose statement mentions every one of `constants`.
fn stating(constants: &[&str]) -> BTreeSet<String> {
    let items: Vec<Value> = serde_json::from_str(FIXTURE).expect("fixture");
    items
        .iter()
        .filter(|x| {
            let tu: Vec<&str> = x["type_uses"]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            constants.iter().all(|c| tu.contains(c))
        })
        .map(|x| x["name"].as_str().unwrap_or("").to_string())
        .collect()
}

async fn rest(a: &App, query: &str) -> Value {
    let r = a.get(&format!("/api/v1/theorems?{query}")).await;
    assert_eq!(r.status, StatusCode::OK, "{query}: {}", r.body);
    parse(&r)
}

async fn rest_error(a: &App, query: &str, status: StatusCode) -> Value {
    let r = a.get(&format!("/api/v1/theorems?{query}")).await;
    assert_eq!(r.status, status, "{query}: {}", r.body);
    parse(&r)["error"].clone()
}

async fn mcp(a: &App, args: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "search_theorems", "arguments": args}});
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
    parse(&r)["result"].clone()
}

#[tokio::test]
async fn search_by_the_constants_a_statement_mentions() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // Every listed constant must be in the statement: exactly the fixture's answer.
    let want = stating(&["Real.sin", "Real.pi"]);
    assert_eq!(
        want,
        BTreeSet::from(["hasSum_L_function_mod_four_eval_three".to_string()])
    );
    let v = rest(&a, "mentions=Real.sin,Real.pi&limit=100").await;
    assert_eq!(names(&v), want, "{v}");
    let item = &v["items"][0];
    assert_eq!(
        item["matched_by"]["mentions"],
        json!(["Real.sin", "Real.pi"])
    );
    assert_eq!(item["status"], "verified");
    assert!(item["last_verified_at"].is_string());
    // The same as qualifiers in q, and over MCP with a list.
    let v2 = rest(&a, "q=mentions:Real.sin+mentions:Real.pi&limit=100").await;
    assert_eq!(names(&v2), want);
    let m = mcp(
        &a,
        json!({"mentions": ["Real.sin", "Real.pi"], "limit": 50}),
    )
    .await;
    assert_ne!(m["isError"], true, "{m}");
    assert_eq!(names(&m["structuredContent"]), want);

    // One constant: every Mathlib theorem whose statement mentions it, and nothing else.
    let v = rest(&a, "mentions=Real.pi&project=mathlib&limit=100").await;
    assert_eq!(names(&v), stating(&["Real.pi"]));
    assert_eq!(v["mentions_unsearched"], 0, "all of Mathlib's are recorded");

    // A constant of the proof alone does not count: Euclid's proof uses Nat.factorial, its
    // statement does not.
    let v = rest(&a, "mentions=Nat.factorial&limit=100").await;
    let got = names(&v);
    assert!(!got.contains("Nat.exists_infinite_primes"), "{got:?}");
    assert_eq!(got, stating(&["Nat.factorial"]));

    // Words match names and docstrings too; mentions reads the statement alone.
    let words = names(&rest(&a, "q=sin&limit=100").await);
    let constant = stating(&["Real.sin"]);
    assert!(
        words.iter().any(|n| !constant.contains(n)),
        "the word search finds theorems whose statement does not mention Real.sin"
    );
    let v = rest(&a, "mentions=Real.sin&limit=100").await;
    assert_eq!(names(&v), constant);

    // Words and constants together, with what each result matched.
    let v = rest(&a, "q=hasSum+mentions:Real.pi").await;
    let got = names(&v);
    assert!(got.contains("hasSum_zeta_two"), "{got:?}");
    assert!(got.is_subset(&stating(&["Real.pi"])), "{got:?}");
    for i in v["items"].as_array().unwrap() {
        let m = &i["matched_by"];
        assert_eq!(m["mentions"], json!(["Real.pi"]), "{i}");
        // `hasSum` is the words `has` and `sum`, as the name's words are indexed.
        let w = &m["words"][0];
        assert_eq!(w["word"], "has", "{i}");
        assert!(w["in"].as_array().unwrap().contains(&json!("name")), "{i}");
        assert_eq!(m["words"][1]["word"], "sum", "{i}");
    }

    // Theorems recorded before QED kept statement constants are never listed, and counted.
    let unrecorded: i64 = sqlx::query_scalar(
        "select count(*) from theorems t join declarations d on d.id = t.latest_declaration_id
         join projects p on p.id = t.project_id
         where t.status in ('verified', 'conditional') and t.visibility = 'public'
           and p.visibility = 'public' and d.statement_constants is null",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert!(
        unrecorded > 0,
        "the seed has theorems without statement constants"
    );
    let examples: Vec<String> = sqlx::query_scalar(
        "select t.name from theorems t join projects p on p.id = t.project_id
         join declarations d on d.id = t.latest_declaration_id
         where p.slug = 'qed-dev-examples' and d.statement_constants is null
           and t.status in ('verified', 'conditional')",
    )
    .fetch_all(&db.pool)
    .await
    .unwrap();
    assert!(!examples.is_empty());
    let v = rest(&a, "mentions=Nat&limit=100").await;
    assert_eq!(v["mentions_unsearched"], unrecorded, "{v}");
    let got = names(&v);
    for n in &examples {
        assert!(!got.contains(n), "{n} has no statement constants recorded");
    }
    // Without mentions there is no such count.
    assert!(
        rest(&a, "q=prime")
            .await
            .get("mentions_unsearched")
            .is_none()
    );

    // axiom: theorems that rest on every axiom named.
    let (axiom, holders): (String, i64) = sqlx::query_as(
        "select a, count(*) from theorems t join declarations d on d.id = t.latest_declaration_id,
                unnest(d.axioms) a
         where t.status in ('verified', 'conditional') and t.visibility = 'public'
           and a not in ('propext', 'Classical.choice', 'Quot.sound')
         group by a order by count(*) desc limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let v = rest(&a, &format!("axiom={axiom}&limit=100")).await;
    let items = v["items"].as_array().unwrap();
    assert_eq!(items.len() as i64, holders, "{v}");
    for i in items {
        assert_eq!(i["status"], "conditional", "{i}");
        assert!(
            i["nonstandard_axioms"]
                .as_array()
                .unwrap()
                .contains(&json!(axiom))
        );
        assert_eq!(i["matched_by"]["axioms"], json!([axiom]));
    }

    // Errors say where they failed and what is valid.
    let e = rest_error(&a, "q=prime+mention:Real.sin", StatusCode::BAD_REQUEST).await;
    assert_eq!(e["code"], "bad_request");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("mention: (character 7)"),
        "{e}"
    );
    assert_eq!(e["did_you_mean"], json!(["mentions:"]));
    assert_eq!(e["at"], 7, "{e}");
    let e = rest_error(&a, "q=mentions:Real..sin", StatusCode::BAD_REQUEST).await;
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("Real..sin (character 10) is not a Lean name"),
        "{e}"
    );
    let e = rest_error(&a, "mentions=Real.sin,,", StatusCode::BAD_REQUEST).await;
    assert!(e["message"].as_str().unwrap().contains("empty name"), "{e}");
    // A constant no recorded statement mentions, while some listed theorems have none recorded:
    // QED cannot say it is unknown, so the answer is empty and says how many it could not search.
    let v = rest(&a, "q=two+mentions:Real.sinn").await;
    assert_eq!(names(&v), BTreeSet::new());
    assert_eq!(v["mentions_unsearched"], unrecorded);
    // An axiom no listed theorem rests on is unknown: axioms are recorded for every theorem.
    let e = rest_error(&a, "axiom=No.such", StatusCode::NOT_FOUND).await;
    assert!(e["message"].as_str().unwrap().contains("No.such"), "{e}");
    let e = rest_error(&a, "q=prime+axiom:No.such", StatusCode::NOT_FOUND).await;
    assert_eq!(e["at"], 13, "{e}");
    let e = rest_error(&a, "q=project:mathlibb", StatusCode::NOT_FOUND).await;
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("no project mathlibb (character 9)"),
        "{e}"
    );
    assert_eq!(e["at"], 9, "{e}");
    assert_eq!(e["did_you_mean"][0], "mathlib", "{e}");
    let e = rest_error(
        &a,
        "q=project:qed-dev-examples&project=mathlib",
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("project parameter says mathlib"),
        "{e}"
    );
    let e = rest_error(&a, "q=status:proved", StatusCode::BAD_REQUEST).await;
    assert!(
        e["next"].as_str().unwrap().contains("status:verified"),
        "{e}"
    );
    let m = mcp(&a, json!({"mentions": ["Real..sin"]})).await;
    assert_eq!(m["isError"], true, "{m}");
    assert_eq!(m["structuredContent"]["error"]["code"], "bad_request");
    // Each item of MCP's list is one name: never split at a comma.
    let m = mcp(&a, json!({"mentions": ["Real.sin,Real.pi"]})).await;
    assert_eq!(m["isError"], true, "{m}");
    // Names that cannot be Lean names, and a NUL even inside «…», are refused, never sent to the
    // database.
    for bad in [
        "mentions=%22Real.sin%22",
        "mentions=(Real.sin)",
        "q=mentions:Real.sin:",
        "mentions=%C2%ABa%00b%C2%BB",
    ] {
        let e = rest_error(&a, bad, StatusCode::BAD_REQUEST).await;
        assert!(
            e["message"]
                .as_str()
                .unwrap()
                .contains("is not a Lean name"),
            "{bad}: {e}"
        );
    }
    let r = a.get("/search?q=&mentions=%C2%ABa%00b%C2%BB").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("is not a Lean name"));
    // A repeated parameter is named, with how to give a list.
    let e = rest_error(
        &a,
        "mentions=Real.sin&mentions=Real.pi",
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .starts_with("mentions is given more than once"),
        "{e}"
    );
    assert!(
        e["next"]
            .as_str()
            .unwrap()
            .contains("mentions=Real.sin,Real.pi"),
        "{e}"
    );
    // Over MCP an unknown axiom points at get_theorem, and a refused item is not told to use
    // commas.
    let m = mcp(&a, json!({"axiom": ["No.such"]})).await;
    let next = m["structuredContent"]["error"]["next"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(next.contains("get_theorem"), "{m}");
    let m = mcp(&a, json!({"mentions": ["a b"]})).await;
    let next = m["structuredContent"]["error"]["next"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!next.contains("separated by commas"), "{m}");
    // q is at most 300 characters, as the OpenAPI document says.
    let long = "a".repeat(301);
    let e = rest_error(&a, &format!("q={long}"), StatusCode::BAD_REQUEST).await;
    assert!(
        e["message"].as_str().unwrap().contains("301 characters"),
        "{e}"
    );
    let many: Vec<String> = (0..21).map(|i| format!("C{i}")).collect();
    let m = mcp(&a, json!({ "mentions": many })).await;
    assert_eq!(m["isError"], true, "{m}");

    // With every listed theorem's constants recorded, an unknown constant is an error that says
    // where it is.
    sqlx::query("update theorems set statement_constants = '{}' where statement_constants is null")
        .execute(&db.pool)
        .await
        .unwrap();
    qed_core::read::stats::refresh(&db.pool).await.unwrap();
    let e = rest_error(&a, "q=two+mentions:Real.sinn", StatusCode::NOT_FOUND).await;
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("No statement QED lists mentions Real.sinn (character 14)."),
        "{e}"
    );
    assert_eq!(e["at"], 14, "{e}");

    // The URL parameters that existed keep working, alone and with qualifiers.
    let v = rest(
        &a,
        "q=prime&project=MATHLIB&status=verified&field=mathematics",
    )
    .await;
    assert!(!names(&v).is_empty());
    let v = rest(&a, "q=prime+status:verified+project:mathlib").await;
    assert!(names(&v).contains("Nat.Prime.two_le"));

    db.drop().await;
}

#[tokio::test]
async fn the_search_page_shows_qualifiers_as_filters() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // Qualifiers typed in the box move to the address.
    let r = a.get("/search?q=mentions:Real.sin+mentions:Real.pi").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let to = r.headers["location"].to_str().unwrap().to_string();
    assert_eq!(to, "/search?q=&mentions=Real.sin%2CReal.pi");
    let r = a.get(&to).await;
    assert_eq!(r.status, StatusCode::OK);
    let html = &r.body;
    assert!(html.contains("noindex"), "a search is not indexed");
    // Each filter is shown, with a link that removes it.
    assert!(
        html.contains("<span>Statement mentions Real.sin</span>"),
        "{html}"
    );
    assert!(html.contains(r#"href="/search?q=&#38;mentions=Real.pi" aria-label="Remove filter: Statement mentions Real.sin""#), "{html}");
    assert!(html.contains(r#"<input type="hidden" name="mentions" value="Real.sin,Real.pi">"#));
    // Each result says what it matched.
    assert!(html.contains("hasSum_<wbr>L_<wbr>function"), "{html}");
    assert!(
        html.contains("Matched: statement mentions Real.sin, Real.pi."),
        "{html}"
    );

    // Words and qualifiers, old parameters too: a project from the list, a qualifier typed.
    let r = a
        .get("/search?q=prime+status:verified&project=mathlib")
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(
        r.headers["location"],
        "/search?q=prime&project=mathlib&status=verified"
    );
    let r = a
        .get("/search?q=prime&project=mathlib&status=verified")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("<span>Project: mathlib</span>"));
    assert!(r.body.contains("<span>Status: verified</span>"));
    assert!(r.body.contains(r#"href="/search?q=prime&#38;status=verified" aria-label="Remove filter: Project: mathlib""#), "{}", r.body);
    assert!(r.body.contains("Matched: "), "results say what matched");

    // A qualifier that does not parse: an error next to the box, the text kept to fix.
    let r = a.get("/search?q=prime+mention:Real.sin").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("mention: (character 7) is not a qualifier."),
        "{}",
        r.body
    );
    assert!(r.body.contains("Did you mean mentions:?"));
    assert!(
        r.body
            .contains(r#"aria-invalid="true" aria-describedby="query-error""#)
    );
    assert!(r.body.contains(r#"value="prime mention:Real.sin""#));
    // A refused filter of the address is explained, and the box, whose text is fine, is not
    // marked invalid.
    let r = a.get("/search?q=prime&mentions=Real..sin").await;
    assert!(
        r.body.contains("Real..sin is not a Lean name."),
        "{}",
        r.body
    );
    assert!(!r.body.contains("aria-invalid"), "{}", r.body);
    let r = a.get("/search?q=project:nosuch").await;
    assert!(
        r.body.contains("QED has no project nosuch (character 9)."),
        "{}",
        r.body
    );

    // Typing in the box asks for the results alone: no redirect, the same filters.
    let r = a
        .get("/search?q=mentions:Real.sin+mentions:Real.pi&partial=1")
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.body
            .contains("Matched: statement mentions Real.sin, Real.pi.")
    );
    assert!(r.body.contains("<span>Statement mentions Real.pi</span>"));
    assert!(!r.body.contains("<html"));

    // Not-recorded theorems are counted where mentions: is used.
    let r = a.get("/search?q=&mentions=Nat").await;
    assert!(
        r.body
            .contains("recorded before QED kept the constants of statements"),
        "{}",
        r.body
    );

    db.drop().await;
}

/// The three ways a list by date can read `mentions:` and `axiom:` give the same pages: one query
/// with every filter, a bounded walk of the date index, and the newest matches from the GIN index.
#[tokio::test]
async fn every_list_strategy_gives_the_same_pages() {
    use qed_core::read::query::{Filters, Strategy, few};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let page =
        |f: Filters, s: Strategy, after: Option<(chrono::DateTime<chrono::Utc>, uuid::Uuid)>| {
            let pool = db.pool.clone();
            async move {
                let mut b = sqlx::QueryBuilder::<sqlx::Postgres>::new("");
                f.push_date_list(
                    &mut b,
                    "select t.id, t.first_verified_at from theorems t",
                    "t.first_verified_at",
                    after,
                    10,
                    s,
                );
                let rows: Vec<(uuid::Uuid, Option<chrono::DateTime<chrono::Utc>>)> =
                    b.build_query_as().fetch_all(&pool).await.unwrap();
                rows
            }
        };
    for f in [
        Filters {
            mentions: vec!["Nat".into()],
            ..Default::default()
        },
        Filters {
            mentions: vec!["Real".into(), "LE.le".into()],
            ..Default::default()
        },
        Filters {
            axioms: vec!["Classical.choice".into()],
            status: Some("verified".into()),
            ..Default::default()
        },
        Filters {
            mentions: vec!["Nat.Prime".into()],
            project: Some("mathlib".into()),
            ..Default::default()
        },
    ] {
        assert!(
            few(&db.pool, &f).await.unwrap(),
            "the seed is under the cap"
        );
        let mut after = None;
        let mut pages = 0;
        loop {
            let want = page(f.clone(), Strategy::Plain, after).await;
            for s in [
                Strategy::Walk(qed_core::read::query::WALK_ROWS),
                Strategy::Matches,
            ] {
                assert_eq!(
                    page(f.clone(), s, after).await,
                    want,
                    "{f:?} {s:?} after {after:?}"
                );
            }
            let Some((id, Some(at))) = want.last().copied() else {
                break;
            };
            after = Some((at, id));
            pages += 1;
        }
        assert!(pages >= 1, "{f:?} lists something");
    }
    db.drop().await;
}

/// No page reads more than its bound: a walk of 50 theorems by date, in pages of 5, returns
/// short pages with a cursor where it stopped, and following them gives exactly the full list.
/// With more than 5,000 matches a list walks; it never reads every match.
#[tokio::test]
async fn a_walk_reads_at_most_its_bound_and_reads_on() {
    use qed_core::read::query::{FEW, Filters, Strategy, few};
    use qed_core::read::theorems::{self, RecentKey, Sort};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let all = |f: Filters| {
        let pool = db.pool.clone();
        async move {
            let mut b = sqlx::QueryBuilder::<sqlx::Postgres>::new("");
            f.push_date_list(
                &mut b,
                "select t.id from theorems t",
                "t.first_verified_at",
                None,
                100_000,
                Strategy::Plain,
            );
            let ids: Vec<uuid::Uuid> = b.build_query_scalar().fetch_all(&pool).await.unwrap();
            ids
        }
    };
    let walk_all = |f: Filters, limit: i64, bound: i64| {
        let pool = db.pool.clone();
        async move {
            let (mut after, mut got, mut short) = (None::<RecentKey>, Vec::new(), 0);
            for _ in 0..1000 {
                let p = theorems::walk_page(&pool, &f, Sort::FirstVerified, after, limit, bound)
                    .await
                    .unwrap();
                let full = p.rows.len() as i64 == limit;
                short += usize::from(!full && p.resume.is_some());
                got.extend(p.rows.iter().map(|r| r.id));
                after = if full {
                    p.rows
                        .last()
                        .and_then(|r| RecentKey::of(r, Sort::FirstVerified))
                } else {
                    p.resume
                };
                if after.is_none() {
                    return (got, short);
                }
            }
            panic!("the walk never ended");
        }
    };
    let pi = Filters {
        mentions: vec!["Real.pi".into()],
        ..Default::default()
    };
    let (got, short) = walk_all(pi.clone(), 5, 50).await;
    assert_eq!(got, all(pi).await);
    assert!(short > 0, "some stretch of 50 held fewer than 5 matches");

    // 5,100 old theorems state Many.c: more than FEW, so a list walks instead of reading them all.
    sqlx::query(
        "insert into theorems (project_id, name, slug, fields, latest_declaration_id, latest_verification_id,
                               status, first_verified_at, last_verified_at, search)
         select t.project_id, 'Many.c_' || g, 'mathlib/Many.c_' || g, t.fields, t.latest_declaration_id,
                t.latest_verification_id, t.status, timestamp '2020-01-01' - make_interval(mins => g),
                t.last_verified_at, t.search
         from theorems t, generate_series(1, 5100) g where t.slug = 'mathlib/Nat.Prime.two_le'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "update theorems set statement_constants = '{Many.c}' where name like 'Many.c\\_%'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let many = Filters {
        mentions: vec!["Many.c".into()],
        ..Default::default()
    };
    assert!(!few(&db.pool, &many).await.unwrap(), "more than {FEW}");
    let p = theorems::date_page_of(&db.pool, &many, Sort::FirstVerified, None, 26)
        .await
        .unwrap();
    let want: Vec<uuid::Uuid> = all(many.clone()).await.into_iter().take(26).collect();
    assert_eq!(p.rows.iter().map(|r| r.id).collect::<Vec<_>>(), want);
    // A walk shorter than the newer theorems stops before them, and says where.
    let p = theorems::walk_page(&db.pool, &many, Sort::FirstVerified, None, 26, 100)
        .await
        .unwrap();
    assert!(
        p.rows.is_empty() && p.resume.is_some(),
        "{} rows",
        p.rows.len()
    );
    db.drop().await;
}
