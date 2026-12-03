//! Checks for what the first review of the site found: search at scale, "has this been proved
//! already?", what agents get over REST and MCP, and the pages people follow a run or a project on.

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::*;
use serde_json::Value;

fn json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

async fn mcp(a: &App, id: u32, method: &str, params: Value) -> Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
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
    assert_eq!(r.status, StatusCode::OK, "{method}: {}", r.body);
    json(&r)
}

async fn tool(a: &App, name: &str, args: Value) -> Value {
    let v = mcp(
        a,
        9,
        "tools/call",
        serde_json::json!({"name": name, "arguments": args}),
    )
    .await;
    v["result"].clone()
}

fn keys(v: &Value) -> BTreeSet<String> {
    v.as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default()
}

#[tokio::test]
async fn what_the_first_review_found() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // UX-1: an exact name is found first even when thousands of theorems share its words.
    sqlx::query(
        "insert into theorems (project_id, name, slug, fields, latest_declaration_id, latest_verification_id,
                               status, first_verified_at, last_verified_at, search)
         select t.project_id, 'Zeta.prime_two_le_' || g, 'mathlib/Zeta.prime_two_le_' || g, t.fields,
                t.latest_declaration_id, t.latest_verification_id, t.status, t.first_verified_at,
                t.last_verified_at, t.search
         from theorems t, generate_series(1, 2500) g
         where t.slug = 'mathlib/Nat.Prime.two_le'",
    )
    .execute(&db.pool)
    .await
    .expect("insert look-alikes");
    qed_core::read::stats::refresh(&db.pool)
        .await
        .expect("refresh");
    let v = json(&a.get("/api/v1/theorems?q=Nat.Prime.two_le&limit=5").await);
    assert_eq!(
        v["items"][0]["name"], "Nat.Prime.two_le",
        "exact name not first: {v}"
    );
    let v = json(&a.get("/api/v1/theorems?q=two_le&limit=10").await);
    let names: Vec<&str> = v["items"]
        .as_array()
        .expect("items")
        .iter()
        .filter_map(|i| i["name"].as_str())
        .collect();
    assert!(
        names.contains(&"Nat.Prime.two_le"),
        "a name's last part should find it: {names:?}"
    );
    let r = a.get("/search?q=Nat.Prime.two_le").await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "one exact hit redirects");
    assert_eq!(
        r.headers["location"], "/t/mathlib/Nat.Prime.two_le",
        "redirect target"
    );
    let v = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "Nat.Prime.two_le", "limit": 3}),
    )
    .await;
    assert_eq!(
        v["structuredContent"]["items"][0]["name"], "Nat.Prime.two_le",
        "MCP: {v}"
    );
    sqlx::query("delete from theorems where name like 'Zeta.prime_two_le_%'")
        .execute(&db.pool)
        .await
        .expect("delete look-alikes");
    qed_core::read::stats::refresh(&db.pool)
        .await
        .expect("refresh");

    // UX-2: new results apart from re-runs, date filters, unknown parameters refused.
    let v = json(&a.get("/api/v1/theorems?limit=50").await);
    assert_eq!(v["order"], "first_verified");
    let firsts: Vec<String> = v["items"]
        .as_array()
        .expect("items")
        .iter()
        .map(|i| {
            i["first_verified_at"]
                .as_str()
                .expect("first_verified_at")
                .to_string()
        })
        .collect();
    let mut sorted = firsts.clone();
    sorted.sort_by(|a, b| b.cmp(a));
    assert_eq!(firsts, sorted, "lists without q come by first verification");
    assert!(v["items"][0]["last_verified_at"].is_string());
    let since: String = sqlx::query_scalar(
        "select to_char(max(t.first_verified_at) at time zone 'UTC', 'YYYY-MM-DD') from theorems t
         join projects p on p.id = t.project_id
         where t.status in ('verified', 'conditional') and p.slug = 'mathlib'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("latest day");
    let v = json(
        &a.get(&format!(
            "/api/v1/theorems?project=mathlib&first_verified_after={since}&limit=100"
        ))
        .await,
    );
    let items = v["items"].as_array().expect("items");
    assert!(!items.is_empty(), "something was first verified on {since}");
    assert!(items.iter().all(|i| {
        i["first_verified_at"]
            .as_str()
            .is_some_and(|d| d >= since.as_str())
    }));
    let r = a.get("/api/v1/theorems?since=2026-01-01").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert!(
        r.body.contains("first_verified_after"),
        "names the allowed parameters: {}",
        r.body
    );
    let r = a
        .get("/api/v1/theorems?first_verified_after=yesterday")
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = a.get("/api/v1/theorems?limit=abc").await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert!(
        json(&r)["error"]["next"].is_string(),
        "JSON error for a bad query string"
    );

    // AX-5: project ids in any case; a near miss is named.
    let v = json(&a.get("/api/v1/theorems?project=Mathlib&limit=1").await);
    assert_eq!(v["items"][0]["project"], "mathlib");
    let r = a.get("/api/v1/theorems?project=mathlb").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("Did you mean mathlib?"), "{}", r.body);
    assert_eq!(json(&r)["error"]["did_you_mean"][0], "mathlib");
    let v = tool(
        &a,
        "get_theorem",
        serde_json::json!({"project": "Mathlib", "name": "Nat.Prime.two_le"}),
    )
    .await;
    assert_eq!(v["structuredContent"]["name"], "Nat.Prime.two_le", "{v}");

    // AX-6: MCP errors name the tool to call next and nearby names.
    let v = tool(
        &a,
        "get_theorem",
        serde_json::json!({"project": "mathlib", "name": "Nat.Prime.two_lee"}),
    )
    .await;
    assert_eq!(v["isError"], true);
    let e = &v["structuredContent"]["error"];
    assert!(
        e["next"]
            .as_str()
            .is_some_and(|n| n.contains("search_theorems")),
        "{e}"
    );
    assert!(
        !e["next"].as_str().unwrap_or("").contains("GET /api"),
        "MCP next step points at REST: {e}"
    );
    assert!(
        e["did_you_mean"]
            .as_array()
            .is_some_and(|d| d.iter().any(|x| x["name"] == "Nat.Prime.two_le")),
        "{e}"
    );
    let v = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "prime", "since": "2026-01-01"}),
    )
    .await;
    assert_eq!(v["isError"], true, "unknown arguments are refused: {v}");

    // AX-7: one item shape everywhere; references carry project and name. MCP lists are concise
    // unless asked for detail full, and concise is the same item with fewer fields (issue #7).
    let rest = json(&a.get("/api/v1/theorems?q=prime&limit=1").await);
    let over_mcp = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "prime", "limit": 1, "detail": "full"}),
    )
    .await;
    let concise = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "prime", "limit": 1}),
    )
    .await;
    let concise = &concise["structuredContent"]["items"][0];
    let names: Vec<String> = keys(concise).into_iter().collect();
    let rest_concise = json(
        &a.get(&format!(
            "/api/v1/theorems?q=prime&limit=1&fields={}",
            names.join(",")
        ))
        .await,
    );
    assert_eq!(
        &rest_concise["items"][0], concise,
        "REST fields= and MCP concise differ"
    );
    let found = json(&a.get("/api/v1/statements/find?statement=theorem%20t%20(n%20%3A%20%E2%84%95)%20%3A%20%E2%88%83%20p%2C%20n%20%E2%89%A4%20p%20%E2%88%A7%20Nat.Prime%20p").await);
    let base = keys(&rest["items"][0]);
    assert_eq!(
        base,
        keys(&over_mcp["structuredContent"]["items"][0]),
        "REST and MCP items differ"
    );
    let exact = keys(&found["exact"][0]);
    assert!(
        base.is_subset(&exact),
        "find_statement items lack {:?}",
        base.difference(&exact).collect::<Vec<_>>()
    );
    let t = json(
        &a.get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes")
            .await,
    );
    // `matched_by` says how a search found the theorem, as `match` does for find_statement; a
    // record is no search result. Everything a search item says about the theorem is in it.
    let mut base = base;
    assert!(
        base.remove("matched_by"),
        "search items say what they matched"
    );
    assert!(
        base.is_subset(&keys(&t)),
        "get_theorem lacks {:?}",
        base.difference(&keys(&t)).collect::<Vec<_>>()
    );
    assert!(
        t["statement"]
            .as_str()
            .is_some_and(|s| s.starts_with("theorem Nat.exists_infinite_primes"))
    );
    assert!(
        t["verification"]["id"].is_string() && rest["items"][0]["verification"]["id"].is_string()
    );
    for r in t["uses_listed"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(t["used_by"]["items"].as_array().into_iter().flatten())
    {
        assert!(r["project"].is_string() && r["name"].is_string(), "{r}");
    }
    let list = mcp(&a, 1, "tools/list", serde_json::json!({})).await;
    let tools = list["result"]["tools"].as_array().expect("tools");
    for t in tools {
        assert!(
            t["outputSchema"]["type"] == "object",
            "{} has no outputSchema",
            t["name"]
        );
    }
    let names: BTreeSet<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
    for want in ["get_submission", "list_project_theorems", "get_step_log"] {
        assert!(names.contains(want), "no {want} tool");
    }

    // AX-8: a theorem that failed does not say QED checked it.
    let failed: String =
        sqlx::query_scalar("select slug from theorems where status = 'failed' limit 1")
            .fetch_one(&db.pool)
            .await
            .expect("a failed theorem");
    let (p, n) = failed.split_once('/').expect("slug");
    let v = json(
        &a.get(&format!("/api/v1/theorems/{p}/{}", qed_web::util::seg(n)))
            .await,
    );
    assert!(
        !v["note"]
            .as_str()
            .unwrap_or("")
            .contains("QED checked this"),
        "{}",
        v["note"]
    );

    // AX-2: an agent follows its submission and reads a step's log over MCP.
    let sub = tool(
        &a,
        "get_submission",
        serde_json::json!({"id": "00000000-0000-4000-8000-000000000001"}),
    )
    .await;
    let sc = &sub["structuredContent"];
    assert!(
        sc["state"].is_string() && sc["finished"].is_boolean(),
        "{sub}"
    );
    assert!(
        sc["listed"].as_array().is_some_and(|l| l
            .iter()
            .all(|x| x["status"] == "verified" || x["status"] == "conditional")),
        "AX-10: {sc}"
    );
    let vid = rest["items"][0]["verification"]["id"]
        .as_str()
        .expect("verification id")
        .to_string();
    let steps = tool(&a, "get_verification", serde_json::json!({"id": vid})).await;
    let with_log = steps["structuredContent"]["steps"]
        .as_array()
        .and_then(|s| {
            s.iter()
                .find(|x| x["log_bytes"].as_i64().unwrap_or(0) > 0 || x["has_log"] == true)
        })
        .and_then(|x| x["index"].as_u64());
    if let Some(n) = with_log {
        let log = tool(
            &a,
            "get_step_log",
            serde_json::json!({"id": vid, "step": n, "max_lines": 5}),
        )
        .await;
        assert!(log["structuredContent"]["text"].is_string(), "{log}");
        assert!(
            log["structuredContent"]["lines"]
                .as_u64()
                .is_some_and(|l| l <= 5)
        );
    }
    let pl = tool(
        &a,
        "list_project_theorems",
        serde_json::json!({"project": "mathlib", "first_verified_after": since}),
    )
    .await;
    assert!(
        pl["structuredContent"]["items"]
            .as_array()
            .is_some_and(|i| !i.is_empty()),
        "{pl}"
    );

    // AX-4: results by meaning keep the filters.
    let v = tool(
        &a,
        "search_theorems",
        serde_json::json!({"query": "prime numbers", "project": "qed-dev-examples"}),
    )
    .await;
    for i in v["structuredContent"]["similar_in_meaning"]
        .as_array()
        .into_iter()
        .flatten()
    {
        assert_eq!(i["project"], "qed-dev-examples", "{i}");
    }

    // UX-12: no email is asked for until QED sends email.
    assert!(!a.get("/submit").await.body.contains("type=\"email\""));
    let sr = tools
        .iter()
        .find(|t| t["name"] == "submit_repository")
        .expect("submit_repository");
    assert!(sr["inputSchema"]["properties"].get("contact").is_none());

    // AX-1: the same theorem written another way is found; nonsense is named; no match is honest.
    for text in [
        "theorem foo (m : ℕ) : ∃ q, m ≤ q ∧ Nat.Prime q",
        "theorem t (n : Nat) : ∃ p, n ≤ p ∧ Nat.Prime p",
        "∀ n : ℕ, ∃ p, n ≤ p ∧ Nat.Prime p",
    ] {
        let v = tool(&a, "find_statement", serde_json::json!({"statement": text})).await;
        let sc = &v["structuredContent"];
        assert!(
            sc["exact"]
                .as_array()
                .is_some_and(|e| e.iter().any(|x| x["name"] == "Nat.exists_infinite_primes")),
            "{text}: {sc}"
        );
        assert!(
            sc["answer"]
                .as_str()
                .is_some_and(|x| x.starts_with("Probably")),
            "{sc}"
        );
    }
    let v = tool(
        &a,
        "find_statement",
        serde_json::json!({"statement": "hello world"}),
    )
    .await;
    let sc = &v["structuredContent"];
    assert_eq!(sc["parsed"], false, "{sc}");
    assert!(
        sc["similar"].as_array().is_some_and(|s| s.is_empty()),
        "{sc}"
    );
    let v = tool(
        &a,
        "find_statement",
        serde_json::json!({"statement": "theorem t (n : ℕ) : n * 7 = 7 * n + 0 * n"}),
    )
    .await;
    let sc = &v["structuredContent"];
    if sc["exact"].as_array().is_some_and(|e| e.is_empty()) {
        assert_eq!(
            sc["answer"],
            "No match. QED compared the statement as text, so this does not mean it is unproved."
        );
    }
    let v = tool(&a, "find_statement", serde_json::json!({"statement": "theorem t (n : ℕ) : ∃ p, n < p ∧ Nat.Prime p", "limit": 3})).await;
    for x in v["structuredContent"]["similar"]
        .as_array()
        .into_iter()
        .flatten()
    {
        let s = x["score"].as_f64().expect("score");
        assert!((0.5..=1.0).contains(&s), "{x}");
    }
    assert!(
        v["structuredContent"]["similar"]
            .as_array()
            .is_some_and(|s| s.len() <= 3),
        "AX-9: limit caps similar"
    );
    let r = a.get("/search?mode=statement&statement=theorem+foo+%28m+%3A+%E2%84%95%29+%3A+%E2%88%83+q%2C+m+%E2%89%A4+q+%E2%88%A7+Nat.Prime+q").await;
    assert!(
        r.body.contains("Nat.exists_infinite_primes"),
        "the site finds it too"
    );
    assert!(
        !a.get("/search?mode=statement")
            .await
            .body
            .contains("the same type first")
    );

    // UX-9, UX-10, UX-11: a run in progress is followed without a timed refresh; log lines are
    // not tab stops; search as you type announces only a count.
    let run = a.get(&format!("/v/{vid}")).await;
    assert!(!run.body.contains("http-equiv=\"refresh\""));
    assert!(
        !run.body.contains("<a href=\"#step-")
            || run.body.contains("tabindex=\"-1\" aria-label=\"Line")
    );
    let s = a.get("/search?q=prime").await;
    assert!(s.body.contains("id=\"results-status\" role=\"status\""));
    assert!(!s.body.contains("id=\"results\" aria-live"));

    // UX-3: a pair links its statement and proof files at the commit.
    let pair: String = sqlx::query_scalar(
        "select t.slug from theorems t join projects p on p.id = t.project_id
         where p.slug = 'open-math-agents' and t.status in ('verified', 'conditional') limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a listed pair");
    let page = a.get(&qed_web::util::slug_path(&pair)).await;
    assert!(
        page.body.contains("Statement file") && page.body.contains("Proof file"),
        "{pair}"
    );
    assert!(
        page.body.contains("/blob/"),
        "the files link to the repository at the commit"
    );
    assert!(
        !page.body.contains("&lt;proof file&gt;"),
        "the check commands name the proof file"
    );
    let (pp, pn) = pair.split_once('/').expect("slug");
    let v = json(
        &a.get(&format!("/api/v1/theorems/{pp}/{}", qed_web::util::seg(pn)))
            .await,
    );
    assert!(
        v["pair_files"]["statement"]["url"].is_string(),
        "{}",
        v["pair_files"]
    );

    // UX-4, UX-5: a conditional theorem names declined kernels, its date, and carries
    // "conditional" into the citation and the badge.
    let c = a.get("/t/qed-dev-native/QedNative.fib_thirty").await;
    assert!(
        c.body.contains("declined an axiom"),
        "declined kernels are named"
    );
    assert!(
        !c.body
            .contains("QED lists a theorem only when every kernel accepted it.")
    );
    assert!(c.body.contains("Verified by QED, conditional</b> on <time"));
    assert!(
        c.body
            .contains("Verified by QED on 2 Dec 2026, conditional on "),
        "citation"
    );
    assert!(
        c.body
            .contains("alt=&quot;Verified by QED, conditional&quot;")
            || c.body.contains("Verified by QED, conditional]("),
        "badge"
    );

    // UX-7, UX-8: project lists land on the list; unknown namespaces and modules are 404s with
    // suggestions; empty lists name their filters.
    let p = a.get("/p/mathlib").await;
    assert!(p.body.contains("action=\"/p/mathlib#theorems\""));
    assert!(
        p.body.contains("#theorems\" rel=\"next\""),
        "the pager lands on the list"
    );
    let r = a.get("/p/mathlib?ns=Nta").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body.contains("?ns=Nat"),
        "suggests Nat: {}",
        &r.body[..r.body.len().min(400)]
    );
    let r = a.get("/p/mathlib?module=Mathlib.NoSuchThing").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = a.get("/p/mathlib?ns=Nat&status=conditional").await;
    if links(&r.body, "/t/").is_empty() {
        assert!(
            r.body.contains("with status conditional")
                && r.body.contains("Show every theorem of Mathlib")
        );
    }
    let r = a.get("/t/mathlib/Nat.Prime.two_lee").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body.contains("/t/mathlib/Nat.Prime.two_le"),
        "UX-18: the theorem 404 names near names"
    );

    // AX-3: the statement lookup, a pair's files and one log entry are documented for agents.
    let llms = a.get("/llms.txt").await.body;
    assert!(
        llms.find("Has this been proved already?")
            .is_some_and(|i| i < llms.find("## Use").unwrap_or(usize::MAX))
    );
    let api = a.get("/api").await.body;
    for want in [
        "/api/v1/statements/find",
        "/api/v1/verifications/{id}/files/{name}",
        "/api/v1/log/entries/{seq}",
    ] {
        assert!(api.contains(want), "/api lacks {want}");
    }
    let mcp_doc = a.get("/mcp").await.body;
    for t in tools {
        let n = t["name"].as_str().unwrap_or("");
        assert!(
            mcp_doc.contains(&format!("<code>{n}</code>")),
            "/mcp lacks {n}"
        );
    }

    // UX-13: the published log check reads the whole log in one pass.
    let log = a.get("/log").await.body;
    assert!(log.contains("/data/log.jsonl") && !log.contains("limit=1000"));

    // UX-14, UX-23: the unlisted heading is not small text; theorem pages link their module.
    let unlisted = a.get("/t/qed-dev-broken/QedBroken.lt_double").await;
    assert!(unlisted.body.contains("<h1 class=\"mono\">"));
    let t = a.get("/t/mathlib/Nat.Prime.two_le").await;
    assert!(t.body.contains("/p/mathlib?ns=Nat.Prime"), "namespace link");

    db.drop().await;
}
