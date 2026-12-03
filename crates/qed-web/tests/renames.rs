//! Theorem links through renames and deprecations (issue 6), on the seed's `qed-dev-renames`
//! fixture: a renamed address answers 301 on every surface, the new name and the old record link
//! each other, an earlier statement keeps its version address, sitemaps and lists hold current
//! addresses only, DOIs follow the same addresses, and a deprecated alias ranks below its
//! replacement. Needs `DATABASE_URL`.

mod common;

use axum::http::{StatusCode, header};
use common::*;
use serde_json::{Value, json};

const P: &str = "qed-dev-renames";

fn location(r: &Resp) -> Option<&str> {
    r.headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
}

async fn api(a: &App, uri: &str) -> (StatusCode, Value) {
    let r = a
        .req("GET", uri, &[("accept", "application/json")], None)
        .await;
    (
        r.status,
        serde_json::from_str(&r.body).unwrap_or(Value::Null),
    )
}

async fn mcp_tool(a: &App, name: &str, arguments: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": name, "arguments": arguments}});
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
    assert_eq!(r.status, StatusCode::OK, "{name}: {}", r.body);
    let v: Value = serde_json::from_str(&r.body).expect("json");
    v["result"]["structuredContent"].clone()
}

fn names(v: &Value) -> Vec<String> {
    v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| i["name"].as_str().map(String::from))
        .collect()
}

#[tokio::test]
async fn links_survive_renames_and_deprecations() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // A renamed address answers 301 to the new name, as a page, as markdown and over the API,
    // for a bounded time: a later commit may declare the old name again.
    let r = a.get(&format!("/t/{P}/Renames.add_zero%27")).await;
    assert_eq!(r.status, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(location(&r), Some("/t/qed-dev-renames/Renames.add_zero"));
    assert_eq!(
        r.headers
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("public, max-age=3600")
    );
    let r = a.get(&format!("/t/{P}/Renames.zero_add_old.md")).await;
    assert_eq!(location(&r), Some("/t/qed-dev-renames/Renames.zero_add.md"));
    let r = a
        .req(
            "GET",
            &format!("/api/v1/theorems/{P}/Renames.zero_add_old"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::MOVED_PERMANENTLY);
    assert_eq!(
        location(&r),
        Some("https://qed.so/api/v1/theorems/qed-dev-renames/Renames.zero_add")
    );
    let moved: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        (
            moved["reason"].as_str(),
            moved["to"]["name"].as_str(),
            moved["to_status"].as_str(),
            moved["to_last_verified_at"].as_str()
        ),
        (
            Some("renamed"),
            Some("Renames.zero_add"),
            Some("verified"),
            Some("2026-11-28T10:00:00Z")
        )
    );
    let r = a.get(&format!("/badge/{P}/Renames.add_zero%27.svg")).await;
    assert!(
        r.body.contains("QED: verified"),
        "a badge follows the rename"
    );

    // The new name says what it was called; the old name is in no list, search or sitemap.
    let page = a.get(&format!("/t/{P}/Renames.add_zero")).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body
            .contains("Formerly <code>Renames.add_zero&#39;</code> in QED renames example"),
        "{}",
        page.body
    );
    assert!(page.body.contains("The old address leads here."));
    let (_, list) = api(&a, &format!("/api/v1/theorems?project={P}&limit=100")).await;
    let listed = names(&list);
    assert!(
        listed.contains(&"Renames.add_zero".to_string()),
        "{listed:?}"
    );
    assert!(
        !listed
            .iter()
            .any(|n| n == "Renames.add_zero'" || n == "Renames.zero_add_old"),
        "{listed:?}"
    );
    let (_, found) = api(&a, "/api/v1/theorems?q=zero_add_old").await;
    assert!(!names(&found).contains(&"Renames.zero_add_old".to_string()));
    let index = a.get("/sitemap.xml").await;
    let mut shards = String::new();
    for loc in index.body.split("<loc>").skip(1) {
        let url = loc.split("</loc>").next().unwrap_or_default();
        if let Some(path) = url
            .split("qed.so")
            .nth(1)
            .filter(|p| p.contains("theorems"))
        {
            shards.push_str(&a.get(path).await.body);
        }
    }
    assert!(
        shards.contains("/t/qed-dev-renames/Renames.add_zero<"),
        "current addresses are in the sitemap"
    );
    assert!(
        !shards.contains("Renames.add_zero%27"),
        "a renamed address is not"
    );
    assert!(!shards.contains("statement="), "nor is a version address");

    // A deprecated alias: the page says so in the project's words and links the replacement;
    // items and records carry it.
    let page = a.get(&format!("/t/{P}/Renames.mul_one%27")).await;
    assert!(page.body.contains("<b>Deprecated</b> in QED renames example since <code>2026-11-25</code>. The project names <a href=\"/t/qed-dev-renames/Renames.mul_one\"><code>Renames.mul_one</code></a> instead. <span"), "{}", page.body);
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one%27")).await;
    assert_eq!(
        rec["deprecated"],
        json!({"since": "2026-11-25", "replacement": "Renames.mul_one",
               "replacement_url": "https://qed.so/t/qed-dev-renames/Renames.mul_one",
               "same_type": true})
    );
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one")).await;
    assert_eq!(rec["deprecated"], Value::Null);

    // A deprecated alias ranks below its replacement: in search, even when its own name is asked
    // for, and in statement lookups.
    for q in ["Renames.mul_one'", "mul_one"] {
        let (_, v) = api(
            &a,
            &format!("/api/v1/theorems?project={P}&q={}", qed_web::util::q(q)),
        )
        .await;
        let got = names(&v);
        let rep = got.iter().position(|n| n == "Renames.mul_one");
        let alias = got.iter().position(|n| n == "Renames.mul_one'");
        assert!(rep.is_some() && rep < alias, "{q}: {got:?}");
        let item = &v["items"][alias.unwrap()];
        assert_eq!(item["deprecated"]["replacement"], "Renames.mul_one");
    }
    let statement = qed_core::sha256_hex("statement\n∀ (n : Nat), n * 1 = n".as_bytes());
    let (_, m) = api(
        &a,
        &format!("/api/v1/statements/find?statement_sha256={statement}"),
    )
    .await;
    let exact: Vec<&str> = m["exact"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["name"].as_str())
        .collect();
    assert_eq!(exact, ["Renames.mul_one", "Renames.mul_one'"]);

    // An earlier statement keeps its version address, and the two pages link each other.
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.two_eq")).await;
    let earlier = &rec["earlier_statements"][0];
    let h = earlier["statement_sha256"].as_str().unwrap().to_string();
    assert_eq!(earlier["statement"], "theorem Renames.two_eq : 2 = 1 + 1");
    assert_eq!(rec["version"], Value::Null);
    let version = format!("/t/{P}/Renames.two_eq?statement={h}");
    let current = a.get(&format!("/t/{P}/Renames.two_eq")).await;
    assert!(current.body.contains(&format!("href=\"{version}\"")));
    let old = a.get(&version).await;
    assert_eq!(old.status, StatusCode::OK);
    check_head(&version, &old, false);
    assert!(
        old.body
            .contains("This is an earlier statement of <code>Renames.two_eq</code> in QED renames example, verified by QED on")
    );
    assert!(
        old.body
            .contains("<a href=\"/t/qed-dev-renames/Renames.two_eq\">The current record")
    );
    assert!(old.body.contains("2 = 1 + 1") && !old.body.contains("2 = 0 + 2"));
    assert_eq!(
        attr(&old.body, "<link rel=\"canonical\" href=\""),
        Some(format!("https://qed.so{version}").as_str())
    );
    let (s, v) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.two_eq?statement={h}"),
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(
        (
            v["statement"].as_str(),
            v["listed"].as_bool(),
            v["version"]["current"]["name"].as_str()
        ),
        (
            Some("theorem Renames.two_eq : 2 = 1 + 1"),
            Some(false),
            Some("Renames.two_eq")
        )
    );
    // The current statement's version address is the theorem's own address.
    let now = rec["statement_sha256"].as_str().unwrap();
    let r = a
        .get(&format!("/t/{P}/Renames.two_eq?statement={now}"))
        .await;
    assert_eq!(
        (r.status, location(&r)),
        (StatusCode::FOUND, Some("/t/qed-dev-renames/Renames.two_eq"))
    );
    let r = a
        .get(&format!(
            "/t/{P}/Renames.two_eq?statement={}",
            "ab".repeat(32)
        ))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = a.get(&format!("/t/{P}/Renames.two_eq?statement=xyz")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let (s, e) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.two_eq?statement=xyz"),
    )
    .await;
    assert_eq!(
        (s, e["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );
    let (s, e) = api(
        &a,
        &format!(
            "/api/v1/theorems/{P}/Renames.two_eq?statement={}",
            "ab".repeat(32)
        ),
    )
    .await;
    assert_eq!(
        (s, e["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("not_found"))
    );
    assert!(
        e["error"]["next"]
            .as_str()
            .unwrap()
            .contains("earlier_statements")
    );

    // The markdown form fences the project's text as code.
    let md = a.get(&format!("/t/{P}/Renames.mul_one%27.md")).await;
    assert!(
        md.body.contains(
            "Deprecated in QED renames example since `2026-11-25`. The project names `Renames.mul_one`"
        ),
        "{}",
        md.body
    );

    // MCP has no redirect: a renamed name gives the new record and says which name was asked for,
    // and a renamed resource reads as the new name's page.
    let rec = mcp_tool(
        &a,
        "get_theorem",
        json!({"project": P, "name": "Renames.add_zero'"}),
    )
    .await;
    assert_eq!(rec["name"], "Renames.add_zero");
    assert_eq!(rec["redirected_from"]["name"], "Renames.add_zero'");
    assert_eq!(rec["former_names"][0]["name"], "Renames.add_zero'");
    let body = json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read",
                      "params": {"uri": format!("https://qed.so/t/{P}/Renames.zero_add_old")}});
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
    let v: Value = serde_json::from_str(&r.body).expect("json");
    let text = v["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.starts_with("# Renames.zero_add\n"), "{}", r.body);
    let rec = mcp_tool(
        &a,
        "get_theorem",
        json!({"project": P, "name": "Renames.two_eq", "statement": h}),
    )
    .await;
    assert_eq!(rec["version"]["statement_sha256"], h.as_str());

    // The renames list, page by page in log order, over REST and MCP, and as a file. No page
    // counts the whole table.
    let (_, first) = api(&a, &format!("/api/v1/renames?project={P}&limit=1")).await;
    assert_eq!(first.get("total"), None);
    assert_eq!(first["items"][0]["redirects"], true);
    assert_eq!(first["items"][0]["taken_back"], false);
    assert!(first["items"][0]["log_seq"].as_i64().unwrap() > 0);
    let cursor = first["next_cursor"].as_str().unwrap();
    let (_, second) = api(
        &a,
        &format!("/api/v1/renames?project={P}&limit=1&cursor={cursor}"),
    )
    .await;
    assert_eq!(second["next_cursor"], Value::Null);
    // One run's renames share their time; the cursor goes on by id.
    let mut both = vec![
        (
            first["items"][0]["from"].clone(),
            first["items"][0]["to"].clone(),
        ),
        (
            second["items"][0]["from"].clone(),
            second["items"][0]["to"].clone(),
        ),
    ];
    both.sort_by_key(|p| p.0.to_string());
    assert_eq!(
        both,
        [
            (json!("Renames.add_zero'"), json!("Renames.add_zero")),
            (json!("Renames.zero_add_old"), json!("Renames.zero_add")),
        ]
    );
    let (s, _) = api(&a, "/api/v1/renames?since=2026-01-01").await;
    assert_eq!(
        s,
        StatusCode::BAD_REQUEST,
        "an unknown parameter is refused"
    );
    let m = mcp_tool(&a, "list_renames", json!({"project": P})).await;
    assert_eq!(m["items"].as_array().map(Vec::len), Some(2));
    let file = a.get("/data/renames.jsonl").await;
    let lines: Vec<Value> = file
        .body
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert!(
        lines
            .iter()
            .any(|l| l["from"] == "Renames.zero_add_old" && l["to"] == "Renames.zero_add")
    );
    let export = a.get("/data/theorems.jsonl").await;
    let alias: Value = export
        .body
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap())
        .find(|v| v["name"] == "Renames.mul_one'")
        .unwrap();
    assert_eq!(alias["deprecated"]["replacement"], "Renames.mul_one");

    // DOIs follow the same addresses: a renamed theorem's DOI leads to the new name while it
    // states the same; an earlier statement's DOI leads to its version address.
    for (doi, name, subject) in [
        (
            "10.82995/qed.2612.ren01",
            "Renames.add_zero'",
            "∀ (n : Nat), n + 0 = n",
        ),
        ("10.82995/qed.2612.ren02", "Renames.two_eq", "2 = 1 + 1"),
    ] {
        sqlx::query(
            "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                               registered_at, updated_at)
             select gen_random_uuid(), $1, 'theorem', t.id, $3, 'registered', now(), now(), now(), now()
             from theorems t join projects p on p.id = t.project_id where p.slug = $4 and t.name = $2",
        )
        .bind(doi)
        .bind(name)
        .bind(qed_core::sha256_hex(format!("statement\n{subject}").as_bytes()))
        .bind(P)
        .execute(&db.pool)
        .await
        .unwrap();
    }
    let r = a.get("/doi/10.82995/qed.2612.ren01").await;
    assert_eq!(location(&r), Some("/t/qed-dev-renames/Renames.add_zero"));
    let r = a.get("/doi/10.82995/qed.2612.ren02").await;
    assert_eq!(location(&r), Some(version.as_str()));
    // R3-9: the agents' entry page names the renames.
    let llms = a.get("/llms.txt").await;
    assert!(
        llms.body.contains("/data/renames.jsonl") && llms.body.contains("list_renames"),
        "{}",
        llms.body
    );
    db.drop().await;
}

/// The first review of issue 6: what a page and a record say about a replacement, an earlier
/// statement and a former name follows the current state and the listing rule.
#[tokio::test]
async fn history_follows_the_listing_rule_and_the_current_state() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let sql = |q: &'static str| {
        let pool = db.pool.clone();
        async move { sqlx::query(q).execute(&pool).await.unwrap() }
    };

    // R1-4 (B): a replacement QED does not list has no link and no URL, and one that states
    // something else says so.
    sql(
        "update declarations set deprecated_replacement = 'Renames.nothing'
         where name = 'Renames.mul_one''' and deprecated",
    )
    .await;
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one%27")).await;
    assert_eq!(
        (
            &rec["deprecated"]["replacement_url"],
            &rec["deprecated"]["same_type"]
        ),
        (&Value::Null, &Value::Null)
    );
    let page = a.get(&format!("/t/{P}/Renames.mul_one%27")).await;
    assert!(
        page.body.contains(
            "The project names <code>Renames.nothing</code> instead. QED lists no theorem of that name in QED renames example."
        ),
        "{}",
        page.body
    );
    // A replacement QED has a record of but does not list (here a renamed name) has no URL either.
    sql(
        "update declarations set deprecated_replacement = 'Renames.zero_add_old'
         where name = 'Renames.mul_one''' and deprecated",
    )
    .await;
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one%27")).await;
    assert_eq!(rec["deprecated"]["replacement_url"], Value::Null);
    sql(
        "update declarations set deprecated_replacement = 'Renames.two_eq'
         where name = 'Renames.mul_one''' and deprecated",
    )
    .await;
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one%27")).await;
    assert_eq!(rec["deprecated"]["same_type"], false);
    let page = a.get(&format!("/t/{P}/Renames.mul_one%27")).await;
    assert!(
        page.body
            .contains("It states something else; read its statement before you use it.")
    );

    // R1-5 (A): an earlier statement shows the listing rule's judgement of it, and R1-8: its
    // record and page describe that statement.
    sql(
        "update declarations set listing = 'conditional', axioms = '{Lean.ofReduceBool}'
         where name = 'Renames.two_eq' and type_text = '2 = 1 + 1'",
    )
    .await;
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.two_eq")).await;
    let e = &rec["earlier_statements"][0];
    assert_eq!(e["status"], "conditional");
    assert_eq!(rec["earlier_statements_truncated"], false);
    let h = e["statement_sha256"].as_str().unwrap().to_string();
    let page = a.get(&format!("/t/{P}/Renames.two_eq")).await;
    assert!(
        page.body.contains("verified, conditional <time"),
        "{}",
        page.body
    );
    let version = format!("/t/{P}/Renames.two_eq?statement={h}");
    let old = a.get(&version).await;
    assert!(old.body.contains("verified, conditional, by QED on"));
    assert!(old.body.contains(&format!(
        "href=\"/api/v1/theorems/{P}/Renames.two_eq?statement={h}\">JSON from the REST API"
    )));
    assert!(
        !old.body
            .contains("/og/t/qed-dev-renames/Renames.two_eq.png")
    );
    assert!(old.body.contains("this record</span>"));
    // Review 2 (A R2-6): its description and note name the axiom too.
    assert!(
        attr(&old.body, "<meta name=\"description\" content=\"")
            .is_some_and(|d| d.contains("Conditional on Lean.ofReduceBool.")),
        "{}",
        old.body
    );
    let (_, v) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.two_eq?statement={h}"),
    )
    .await;
    assert!(
        v["version"]["note"]
            .as_str()
            .unwrap()
            .contains("verified, conditional on Lean.ofReduceBool, by QED on"),
        "{v}"
    );
    assert_eq!(v["status"], "conditional");
    // Its use lines, as its page shows them, are for its own run's commit.
    assert!(v["use"].is_object(), "{v}");
    assert!(
        v["summary"]
            .as_str()
            .unwrap()
            .contains("That was an earlier statement of Renames.two_eq"),
        "{v}"
    );
    let md = a
        .get(&format!("/t/{P}/Renames.two_eq.md?statement={h}"))
        .await;
    assert!(
        md.body
            .contains("This is an earlier statement of `Renames.two_eq`"),
        "{}",
        md.body
    );

    // R1-2 (A): a declaration the listing rule did not list has no version record.
    sql("update declarations set listing = 'unchecked'
         where name = 'Renames.two_eq' and type_text = '2 = 1 + 1'")
    .await;
    assert_eq!(a.get(&version).await.status, StatusCode::NOT_FOUND);
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.two_eq")).await;
    assert_eq!(rec["earlier_statements"], json!([]));

    // R1-7 (A): a former name that QED lists again, with the statement it had, has no old
    // record to point to, and the notice says what its address shows now.
    sql("update theorems set status = 'verified' where name = 'Renames.zero_add_old'").await;
    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.zero_add")).await;
    assert_eq!(
        (
            &rec["former_names"][0]["old_address"],
            &rec["former_names"][0]["old_record_url"]
        ),
        (&json!("listed"), &Value::Null)
    );
    let page = a.get(&format!("/t/{P}/Renames.zero_add")).await;
    assert!(
        page.body
            .contains("QED lists <code>Renames.zero_add_old</code> again.</p>"),
        "{}",
        page.body
    );
    db.drop().await;
}

/// A run and its log entry, copied from the run `like` rests on and logged after every run so far:
/// what `db::record` writes for a later commit, without its rows.
async fn later_run(pool: &sqlx::PgPool, like: &str) -> (uuid::Uuid, i64) {
    let run: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
                                    started_at, finished_at, result, reason, kernels, stats,
                                    attestation, attestation_sha256, visibility)
         select v.candidate_id, v.build_id, v.environment_id, v.verifier_version,
                v.started_at + interval '1 day', v.finished_at + interval '1 day', v.result, v.reason,
                v.kernels, v.stats, v.attestation, md5(random()::text), v.visibility
         from theorems t join verifications v on v.id = t.latest_verification_id
         where t.name = $1 returning id",
    )
    .bind(like)
    .fetch_one(pool)
    .await
    .unwrap();
    let seq: i64 = sqlx::query_scalar(
        "insert into log_entries (seq, prev, verification_id, attestation_sha256, entry_sha256, created_at)
         select max(seq) + 1, repeat('0', 64), $1, md5(random()::text), md5(random()::text), now()
         from log_entries returning seq",
    )
    .bind(run)
    .fetch_one(pool)
    .await
    .unwrap();
    (run, seq)
}

/// A cursor from the first page of the renames list.
async fn first_cursor(a: &App) -> String {
    let (_, page) = api(a, "/api/v1/renames?limit=1").await;
    page["next_cursor"].as_str().unwrap_or_default().to_string()
}

/// Review 2 (A R2-1, R2-3, R2-4, R2-5, R2-7): an old address redirects only while a listed theorem
/// has the old name's type, through later renames and past a reused name; otherwise it shows its
/// old record, and the page, REST, MCP, badge and DOI agree. The list resumes after a log position,
/// `redirects` marks the rename an address follows, and former names appear once each.
#[tokio::test]
async fn a_redirect_follows_the_type_and_never_leads_to_another_statement() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = db.pool.clone();
    let exec = |q: String| {
        let pool = pool.clone();
        async move { sqlx::query(&q).execute(&pool).await.unwrap() }
    };
    let old_h: String = sqlx::query_scalar(
        "select statement_sha256 from theorems where name = 'Renames.zero_add_old'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         select gen_random_uuid(), '10.82995/qed.2612.ren03', 'theorem', t.id, $1, 'registered',
                now(), now(), now(), now()
         from theorems t where t.name = 'Renames.zero_add_old'",
    )
    .bind(&old_h)
    .execute(&pool)
    .await
    .unwrap();
    let (v3, s3) = later_run(&pool, "Renames.zero_add").await;
    let (v4, s4) = later_run(&pool, "Renames.zero_add").await;

    // 1. A later commit gives Renames.zero_add another statement: the type zero_add_old had is
    // listed under no name, so its address shows its old record everywhere.
    exec(format!(
        "with d as (
           insert into declarations (verification_id, name, kind, module, file, line, type_text,
                                     type_sha256, statement_sha256, value_sha256, axioms, uses, listing)
           select '{v4}', name, kind, module, file, line, '∀ (n : Nat), n + 0 = 0 + n',
                  repeat('c', 64), repeat('d', 64), value_sha256, axioms, uses, 'verified'
           from declarations where id = (select latest_declaration_id from theorems
                                         where name = 'Renames.zero_add')
           returning id)
         update theorems set latest_declaration_id = (select id from d), latest_verification_id = '{v4}',
                             statement_sha256 = repeat('d', 64)
         where name = 'Renames.zero_add'"
    ))
    .await;
    let version = format!("/t/{P}/Renames.zero_add_old?statement={old_h}");
    let r = a.get(&format!("/t/{P}/Renames.zero_add_old")).await;
    assert_eq!(
        (r.status, location(&r)),
        (StatusCode::FOUND, Some(version.as_str()))
    );
    let old = a.get(&version).await;
    assert!(
        old.body.contains(
            "<code>Renames.zero_add_old</code> was renamed to <code>Renames.zero_add</code> at commit <code>a83d1f07c2e9</code>, and no later rename carries its type to a listed theorem."
        ),
        "{}",
        old.body
    );
    let (s, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.zero_add_old")).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(rec["name"], "Renames.zero_add_old");
    assert_eq!(rec["version"]["statement_sha256"], old_h.as_str());
    let m = mcp_tool(
        &a,
        "get_theorem",
        json!({"project": P, "name": "Renames.zero_add_old"}),
    )
    .await;
    assert_eq!(
        (&m["name"], &m["redirected_from"], &m["statement_sha256"]),
        (&json!("Renames.zero_add_old"), &Value::Null, &json!(old_h))
    );
    // R3-6: the MCP resource of the old address is the old record's page, as the address shows.
    let body = json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read",
                      "params": {"uri": format!("https://qed.so/t/{P}/Renames.zero_add_old")}});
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
    let v: Value = serde_json::from_str(&r.body).expect("json");
    let text = v["result"]["contents"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(
        text.contains("This is an earlier statement of `Renames.zero_add_old`"),
        "{}",
        r.body
    );
    // R3-2: the concise answers say so too: get_theorems by default, get_theorem concise, and a
    // REST batch that names one field.
    let asked = json!([{"project": P, "name": "Renames.zero_add_old"}]);
    let m = mcp_tool(&a, "get_theorems", json!({"theorems": asked})).await;
    assert_eq!(
        m["items"][0]["version"]["statement_sha256"],
        old_h.as_str(),
        "{m}"
    );
    let m = mcp_tool(
        &a,
        "get_theorem",
        json!({"project": P, "name": "Renames.zero_add_old", "detail": "concise"}),
    )
    .await;
    assert_eq!(m["version"]["statement_sha256"], old_h.as_str(), "{m}");
    let r = a
        .req(
            "POST",
            "/api/v1/theorems/batch",
            &[("content-type", "application/json")],
            Some(&json!({"theorems": asked, "fields": ["status"]}).to_string()),
        )
        .await;
    let batch: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(
        batch["items"][0]["version"]["statement_sha256"],
        old_h.as_str(),
        "{batch}"
    );
    let badge = a.get(&format!("/badge/{P}/Renames.zero_add_old.svg")).await;
    assert!(badge.body.contains("QED: verified"), "{}", badge.body);
    let r = a.get("/doi/10.82995/qed.2612.ren03").await;
    assert_eq!(location(&r), Some(version.as_str()));
    let (_, b) = api(&a, &format!("/api/v1/theorems/{P}/Renames.zero_add")).await;
    assert_eq!(b["former_names"][0]["old_address"], "old_record");
    assert!(
        b["former_names"][0]["old_record_url"]
            .as_str()
            .is_some_and(|u| u.ends_with(&version)),
        "{b}"
    );

    // 2. An earlier run renamed zero_add to zero_add2 with that type: the old address follows the
    // type there, past the reused name, on every surface.
    exec(format!(
        "with d as (
           insert into declarations (verification_id, name, kind, module, file, line, type_text,
                                     type_sha256, statement_sha256, value_sha256, axioms, uses, listing)
           select '{v3}', 'Renames.zero_add2', kind, module, file, line, type_text, type_sha256,
                  statement_sha256, value_sha256, axioms, uses, 'verified'
           from declarations
           where id = (select from_declaration_id from theorem_renames
                       where from_name = 'Renames.zero_add_old')
           returning id, type_sha256, statement_sha256),
         t as (
           insert into theorems (project_id, name, slug, status, latest_declaration_id,
                                 latest_verification_id, statement_sha256, first_verified_at, last_verified_at)
           select project_id, 'Renames.zero_add2', 'qed-dev-renames/Renames.zero_add2', 'verified',
                  (select id from d), '{v3}', (select statement_sha256 from d), now(), now()
           from theorems where name = 'Renames.zero_add'
           returning project_id)
         insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select (select project_id from t), 'Renames.zero_add', 'Renames.zero_add2',
                (select type_sha256 from d), r.to_declaration_id, (select id from d), '{v3}', {s3}
         from theorem_renames r where r.from_name = 'Renames.zero_add_old'"
    ))
    .await;
    let r = a.get(&format!("/t/{P}/Renames.zero_add_old")).await;
    assert_eq!(
        (r.status, location(&r)),
        (
            StatusCode::MOVED_PERMANENTLY,
            Some("/t/qed-dev-renames/Renames.zero_add2")
        )
    );
    let r = a
        .req(
            "GET",
            &format!("/api/v1/theorems/{P}/Renames.zero_add_old"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::MOVED_PERMANENTLY);
    let moved: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(moved["to"]["name"], "Renames.zero_add2");
    assert!(
        moved["note"]
            .as_str()
            .unwrap()
            .contains("That type continues as Renames.zero_add2 now."),
        "{moved}"
    );
    let m = mcp_tool(
        &a,
        "get_theorem",
        json!({"project": P, "name": "Renames.zero_add_old"}),
    )
    .await;
    assert_eq!(
        (&m["name"], &m["redirected_from"]["name"]),
        (&json!("Renames.zero_add2"), &json!("Renames.zero_add_old"))
    );
    let m = mcp_tool(&a, "get_theorems", json!({"theorems": asked})).await;
    assert_eq!(
        (
            &m["items"][0]["name"],
            &m["items"][0]["redirected_from"]["name"]
        ),
        (&json!("Renames.zero_add2"), &json!("Renames.zero_add_old")),
        "{m}"
    );
    // R3-5: a 301 keeps the fields asked for.
    let r = a
        .req(
            "GET",
            &format!("/api/v1/theorems/{P}/Renames.zero_add_old?fields=status"),
            &[],
            None,
        )
        .await;
    assert_eq!(
        location(&r),
        Some("https://qed.so/api/v1/theorems/qed-dev-renames/Renames.zero_add2?fields=status")
    );
    let r = a.get("/doi/10.82995/qed.2612.ren03").await;
    assert_eq!(location(&r), Some("/t/qed-dev-renames/Renames.zero_add2"));
    let (_, b) = api(&a, &format!("/api/v1/theorems/{P}/Renames.zero_add")).await;
    assert_eq!(b["former_names"][0]["old_address"], "redirects_elsewhere");

    // R2-4: a second rename of add_zero' into add_zero, from a run that is not the one it rests
    // on: add_zero shows the old name once, and only the rename the address follows redirects.
    exec(format!(
        "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select project_id, from_name, to_name, type_sha256, from_declaration_id, to_declaration_id,
                '{v4}', {s4}
         from theorem_renames where from_name = 'Renames.add_zero'''"
    ))
    .await;
    let (_, b) = api(&a, &format!("/api/v1/theorems/{P}/Renames.add_zero")).await;
    assert_eq!(b["former_names"].as_array().map(Vec::len), Some(1), "{b}");
    let (_, list) = api(&a, &format!("/api/v1/renames?project={P}&limit=100")).await;
    let flags: Vec<(i64, bool)> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["from"] == "Renames.add_zero'")
        .map(|i| {
            (
                i["log_seq"].as_i64().unwrap(),
                i["redirects"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(flags, [(3, true), (s4, false)]);

    // R2-3, R3-1: a mirror pages with next_cursor and resumes with resume_cursor, which names one
    // rename, so a run whose renames span pages is never cut. The fixture's first run renamed two
    // theorems at one log position.
    let mut read = Vec::new();
    let mut cursor: Option<String> = None;
    let resume = loop {
        let path = match &cursor {
            Some(c) => format!("/api/v1/renames?project={P}&limit=1&cursor={c}"),
            None => format!("/api/v1/renames?project={P}&limit=1"),
        };
        let (_, page) = api(&a, &path).await;
        for i in page["items"].as_array().unwrap() {
            read.push((i["log_seq"].as_i64().unwrap(), i["from"].clone()));
        }
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break page["resume_cursor"].clone(),
        }
    };
    assert_eq!(read.len(), 4, "{read:?}");
    assert_eq!(read[0].0, 3);
    assert_eq!(read[1].0, 3, "the second rename of the first run");
    // Polling later from resume_cursor: nothing new, and the same place to resume from.
    let r = resume.as_str().unwrap().to_string();
    let (_, later) = api(&a, &format!("/api/v1/renames?project={P}&cursor={r}")).await;
    assert_eq!(later["items"], json!([]));
    assert_eq!(later["resume_cursor"], resume);
    // A page that ends inside a run resumes inside it.
    let (_, first) = api(&a, &format!("/api/v1/renames?project={P}&limit=1")).await;
    let r1 = first["resume_cursor"].as_str().unwrap().to_string();
    let (_, rest) = api(&a, &format!("/api/v1/renames?project={P}&cursor={r1}")).await;
    assert_eq!(rest["items"][0]["log_seq"], 3, "{rest}");
    assert_eq!(rest["items"].as_array().map(Vec::len), Some(3));
    // after starts after whole runs.
    let (_, newer) = api(&a, &format!("/api/v1/renames?project={P}&after=3")).await;
    assert_eq!(
        newer["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["log_seq"].as_i64().unwrap())
            .collect::<Vec<_>>(),
        [s3, s4]
    );
    let (_, none) = api(&a, &format!("/api/v1/renames?project={P}&after={s4}")).await;
    assert_eq!(none["items"], json!([]));
    assert!(none["resume_cursor"].is_string(), "{none}");
    let cursor = first_cursor(&a).await;
    let (s, e) = api(&a, &format!("/api/v1/renames?after=0&cursor={cursor}")).await;
    assert_eq!(
        (s, e["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("bad_request"))
    );

    // R2-5: a declaration that is not a theorem has no version record.
    exec(
        "update declarations set kind = 'def' where name = 'Renames.two_eq' and type_text = '2 = 1 + 1'"
            .into(),
    )
    .await;
    let (_, two) = api(&a, &format!("/api/v1/theorems/{P}/Renames.two_eq")).await;
    assert_eq!(two["earlier_statements"], json!([]));

    // R2-7: a repeated or unknown parameter still gets a page, never a bare 400.
    let r = a
        .get(&format!(
            "/t/{P}/Renames.two_eq?utm_source=x&statement=a&statement=b"
        ))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("is not a statement hash"), "{}", r.body);
    let r = a.get(&format!("/t/{P}/Renames.two_eq?utm_source=x")).await;
    assert_eq!(r.status, StatusCode::OK);
    db.drop().await;
}

/// Review 3 (A R3-3): a name renamed and later used again for another statement still leads, from
/// the statement it had, to the theorem a rename carried that type to: the DOI of that statement
/// and its version page and record.
#[tokio::test]
async fn a_reused_name_still_leads_from_its_old_statement() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = db.pool.clone();
    let exec = |q: String| {
        let pool = pool.clone();
        async move { sqlx::query(&q).execute(&pool).await.unwrap() }
    };
    let (v3, s3) = later_run(&pool, "Renames.add_zero").await;
    let (v4, _) = later_run(&pool, "Renames.add_zero").await;
    let (v5, _) = later_run(&pool, "Renames.add_zero").await;
    // add_zero is renamed to add_zero2 with the same type and statement.
    exec(format!(
        "with d as (
           insert into declarations (verification_id, name, kind, module, file, line, type_text,
                                     type_sha256, statement_sha256, value_sha256, axioms, uses, listing)
           select '{v3}', 'Renames.add_zero2', kind, module, file, line, type_text, type_sha256,
                  statement_sha256, value_sha256, axioms, uses, 'verified'
           from declarations where id = (select latest_declaration_id from theorems
                                         where name = 'Renames.add_zero')
           returning id, type_sha256, statement_sha256),
         t as (
           insert into theorems (project_id, name, slug, status, latest_declaration_id,
                                 latest_verification_id, statement_sha256, first_verified_at, last_verified_at)
           select project_id, 'Renames.add_zero2', 'qed-dev-renames/Renames.add_zero2', 'verified',
                  (select id from d), '{v3}', (select statement_sha256 from d), now(), now()
           from theorems where name = 'Renames.add_zero'
           returning project_id)
         insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select (select project_id from t), 'Renames.add_zero', 'Renames.add_zero2',
                (select type_sha256 from d), th.latest_declaration_id, (select id from d), '{v3}', {s3}
         from theorems th where th.name = 'Renames.add_zero'"
    ))
    .await;
    // add_zero is used again at v4, and add_zero' at v5, each for another statement.
    for (run, name, ty) in [
        (v4, "Renames.add_zero", "∀ (n : Nat), n + 0 = n + 0"),
        (v5, "Renames.add_zero'", "∀ (n : Nat), n + 1 = Nat.succ n"),
    ] {
        let tag = qed_core::sha256_hex(ty.as_bytes());
        exec(format!(
            "with d as (
               insert into declarations (verification_id, name, kind, module, file, line, type_text,
                                         type_sha256, statement_sha256, value_sha256, axioms, uses, listing)
               select '{run}', name, kind, module, file, line, '{ty}', '{tag}', '{tag}', value_sha256,
                      axioms, uses, 'verified'
               from declarations where id = (select latest_declaration_id from theorems
                                             where name = '{}')
               returning id)
             update theorems set status = 'verified', latest_declaration_id = (select id from d),
                                 latest_verification_id = '{run}', statement_sha256 = '{tag}'
             where name = '{}'",
            name.replace('\'', "''"),
            name.replace('\'', "''"),
        ))
        .await;
    }
    let old_h = qed_core::sha256_hex("statement\n∀ (n : Nat), n + 0 = n".as_bytes());
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         select gen_random_uuid(), '10.82995/qed.2612.ren04', 'theorem', t.id, $1, 'registered',
                now(), now(), now(), now()
         from theorems t where t.name = 'Renames.add_zero'''",
    )
    .bind(&old_h)
    .execute(&pool)
    .await
    .unwrap();
    let r = a.get("/doi/10.82995/qed.2612.ren04").await;
    assert_eq!(location(&r), Some("/t/qed-dev-renames/Renames.add_zero2"));
    let version = format!("/t/{P}/Renames.add_zero%27?statement={old_h}");
    let page = a.get(&version).await;
    assert!(
        page.body.contains(
            "<code>Renames.add_zero&#39;</code> was renamed to <code>Renames.add_zero</code> at commit <code>a83d1f07c2e9</code>; its type continues as <code>Renames.add_zero2</code> now."
        ),
        "{}",
        page.body
    );
    assert!(
        page.body
            .contains("href=\"/t/qed-dev-renames/Renames.add_zero2\"")
    );
    let (_, rec) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.add_zero%27?statement={old_h}"),
    )
    .await;
    assert_eq!(rec["version"]["current"]["name"], "Renames.add_zero2");
    assert!(
        rec["version"]["note"]
            .as_str()
            .unwrap()
            .contains("its type continues as Renames.add_zero2 now"),
        "{rec}"
    );
    db.drop().await;
}

/// Review 3 (B R3-2): a private run of a public project, which declares a public theorem's name
/// with another statement, and a rename from a private run, reach no public read: no earlier
/// statement, no version address, no DOI target, no badge change, no rename in the list, the file,
/// the former names or a redirect.
#[tokio::test]
async fn private_runs_reach_no_version_or_rename_read() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = db.pool.clone();
    let exec = |q: String| {
        let pool = pool.clone();
        async move { sqlx::query(&q).execute(&pool).await.unwrap() }
    };
    let (secret_run, secret_seq) = later_run(&pool, "Renames.two_eq").await;
    exec(format!(
        "update verifications set visibility = 'private' where id = '{secret_run}'"
    ))
    .await;
    let secret_h = "e".repeat(64);
    exec(format!(
        "insert into declarations (verification_id, name, kind, module, file, line, type_text, type_sha256,
                                   statement_sha256, value_sha256, axioms, uses, listing)
         select '{secret_run}', name, kind, module, file, line, 'SECRET_PRIVATE_STATEMENT', '{secret_h}',
                '{secret_h}', value_sha256, axioms, uses, 'verified'
         from declarations where id = (select latest_declaration_id from theorems
                                       where name = 'Renames.two_eq')"
    ))
    .await;
    // Renames from the private run: into a public theorem, out of one (which then rests on the
    // private run, as P-1 allows), and onward from a public theorem that was renamed in public and
    // then stated something else, to a theorem with the type the public rename carried.
    let (relisted, _) = later_run(&pool, "Renames.zero_add").await;
    exec(format!(
        "with d as (
           insert into declarations (verification_id, name, kind, module, file, line, type_text,
                                     type_sha256, statement_sha256, value_sha256, axioms, uses, listing)
           select '{relisted}', name, kind, module, file, line, '∀ (n : Nat), n + 0 = 0 + n',
                  repeat('c', 64), repeat('d', 64), value_sha256, axioms, uses, 'verified'
           from declarations where id = (select latest_declaration_id from theorems
                                         where name = 'Renames.zero_add')
           returning id)
         update theorems set latest_declaration_id = (select id from d),
                             latest_verification_id = '{relisted}', statement_sha256 = repeat('d', 64)
         where name = 'Renames.zero_add'"
    ))
    .await;
    exec(format!(
        "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select t.project_id, x.from_name, x.to_name, d.type_sha256, d.id, d.id, '{secret_run}',
                {secret_seq}
         from (values ('Renames.secret_old', 'Renames.add_zero', 'Renames.add_zero'),
                      ('Renames.mul_one', 'Renames.secret_new', 'Renames.mul_one')) as x(from_name, to_name, of)
         join theorems t on t.name = x.of
         join declarations d on d.id = t.latest_declaration_id"
    ))
    .await;
    exec(format!(
        "with r as (select * from theorem_renames where from_name = 'Renames.zero_add_old')
         insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select project_id, 'Renames.zero_add', 'Renames.secret_next', type_sha256, from_declaration_id,
                from_declaration_id, '{secret_run}', {secret_seq}
         from r"
    ))
    .await;
    exec(format!(
        "insert into theorems (project_id, name, slug, status, latest_declaration_id,
                               latest_verification_id, statement_sha256)
         select project_id, 'Renames.secret_next', 'qed-dev-renames/Renames.secret_next', 'verified',
                from_declaration_id, '{secret_run}', repeat('f', 64)
         from theorem_renames where from_name = 'Renames.zero_add_old'"
    ))
    .await;
    exec(format!(
        "update theorems set status = 'renamed', latest_verification_id = '{secret_run}'
         where name = 'Renames.mul_one'"
    ))
    .await;
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at, reserved_at,
                           registered_at, updated_at)
         select gen_random_uuid(), '10.82995/qed.2612.ren05', 'theorem', t.id, $1, 'registered',
                now(), now(), now(), now()
         from theorems t where t.name = 'Renames.two_eq'",
    )
    .bind(&secret_h)
    .execute(&pool)
    .await
    .unwrap();

    let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/Renames.two_eq")).await;
    assert!(!rec.to_string().contains("SECRET"), "{rec}");
    assert!(
        rec["earlier_statements"]
            .as_array()
            .unwrap()
            .iter()
            .all(|e| e["statement_sha256"] != secret_h.as_str())
    );
    for path in [
        format!("/t/{P}/Renames.two_eq"),
        format!("/t/{P}/Renames.two_eq.md"),
    ] {
        assert!(!a.get(&path).await.body.contains("SECRET"), "{path}");
    }
    let r = a
        .get(&format!("/t/{P}/Renames.two_eq?statement={secret_h}"))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let (s, _) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.two_eq?statement={secret_h}"),
    )
    .await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": "get_theorem",
                                 "arguments": {"project": P, "name": "Renames.two_eq", "statement": secret_h}}});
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
    assert!(!r.body.contains("SECRET"), "{}", r.body);
    assert!(r.body.contains("isError"), "{}", r.body);
    assert_eq!(
        a.get("/doi/10.82995/qed.2612.ren05").await.status,
        StatusCode::NOT_FOUND
    );
    let badge = a.get(&format!("/badge/{P}/Renames.two_eq.svg")).await;
    assert!(badge.body.contains("QED: verified"), "{}", badge.body);
    // A public run's rename whose old declaration is the private one (what P-1 could leave): its
    // statement and commit reach no list.
    let (public_run, public_seq) = later_run(&pool, "Renames.add_zero").await;
    exec(format!(
        "insert into theorem_renames (project_id, from_name, to_name, type_sha256, from_declaration_id,
                                      to_declaration_id, verification_id, log_seq)
         select t.project_id, 'Renames.two_eq_gone', 'Renames.add_zero', d.type_sha256, d.id,
                t.latest_declaration_id, '{public_run}', {public_seq}
         from declarations d, theorems t
         where d.verification_id = '{secret_run}' and t.name = 'Renames.add_zero'"
    ))
    .await;
    let (_, list) = api(&a, "/api/v1/renames?limit=100").await;
    assert!(!list.to_string().contains(&secret_h), "{list}");
    // The private renames: in no list or file, no former name, no redirect.
    let (_, list) = api(&a, "/api/v1/renames?limit=100").await;
    assert!(!list.to_string().contains("secret"), "{list}");
    assert!(!a.get("/data/renames.jsonl").await.body.contains("secret"));
    let (_, add_zero) = api(&a, &format!("/api/v1/theorems/{P}/Renames.add_zero")).await;
    assert!(!add_zero["former_names"].to_string().contains("secret"));
    // The version address of mul_one's statement names no private rename either.
    let mul_h: String =
        sqlx::query_scalar("select statement_sha256 from theorems where name = 'Renames.mul_one'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let page = a
        .get(&format!("/t/{P}/Renames.mul_one?statement={mul_h}"))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        !page.body.contains("renamed to <code>Renames.secret")
            && !page
                .body
                .contains("The current record of <code>Renames.secret"),
        "{}",
        page.body
    );
    let (_, rec) = api(
        &a,
        &format!("/api/v1/theorems/{P}/Renames.mul_one?statement={mul_h}"),
    )
    .await;
    assert!(!rec["version"].to_string().contains("secret"), "{rec}");
    // `Renames.secret_next` is a listed theorem of the project, so it may appear in lists; it must
    // not be where an old address or its notice leads.
    for old in ["Renames.mul_one", "Renames.zero_add_old"] {
        let r = a.get(&format!("/t/{P}/{old}")).await;
        let to = location(&r).unwrap_or_default().to_string();
        assert!(!to.contains("secret"), "{old}: {to}");
        if !to.is_empty() {
            let body = a.get(&to).await.body;
            assert!(
                !body.contains("renamed to <code>Renames.secret")
                    && !body.contains("continues as <code>Renames.secret")
                    && !body.contains("The current record of <code>Renames.secret"),
                "{old} → {to}"
            );
        }
        let (_, rec) = api(&a, &format!("/api/v1/theorems/{P}/{old}")).await;
        for f in ["name", "version", "redirected_from", "former_names"] {
            assert!(!rec[f].to_string().contains("secret"), "{old}: {f}: {rec}");
        }
    }
    // R3-7: a renamed theorem with nowhere to lead and no old record says so, and promises nothing.
    exec("update declarations set listing = null where name = 'Renames.mul_one'".into()).await;
    let (_, mul) = api(&a, &format!("/api/v1/theorems/{P}/Renames.mul_one")).await;
    assert_eq!(mul["status"], "renamed");
    assert!(
        mul["note"]
            .as_str()
            .unwrap()
            .contains("No later rename carries its type to a listed theorem"),
        "{mul}"
    );
    // R3-8: a 404 for a long statement parameter does not repeat it.
    let long = "x".repeat(30_000);
    let r = a
        .get(&format!("/t/{P}/Renames.two_eq?statement={long}"))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.len() < 30_000, "{} bytes", r.body.len());
    db.drop().await;
}
