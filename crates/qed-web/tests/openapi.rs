//! The OpenAPI document and the MCP output schemas describe what QED sends. Every operation is
//! called on a seeded server and its answer is checked against the schema the document generates
//! for it, strictly: a field the API sends without describing it fails. The docs agents read name
//! every route and tool, and the examples in docs/api.md run and print what they say. Needs
//! `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;

use axum::http::StatusCode;
use common::*;
use qed_web::responses as r;
use qed_web::schema_check::{Mode, check};
use qed_web::select::{Selectable, Shape};
use serde_json::{Value, json};

/// The operation of the document that answers `method path`, and the path template.
fn operation<'a>(doc: &'a Value, method: &str, path: &str) -> Option<(&'a Value, String)> {
    let path = path.split('?').next().unwrap_or(path);
    let got: Vec<&str> = path.split('/').collect();
    for (template, ops) in doc["paths"].as_object()? {
        let want: Vec<&str> = template.split('/').collect();
        let fits = want.len() == got.len()
            && want
                .iter()
                .zip(&got)
                .all(|(w, g)| w.starts_with('{') || w == g);
        // `{name}` takes the rest of a theorem path, dots and slashes included.
        let rest = template.ends_with("{name}")
            && template.starts_with("/api/v1/theorems/")
            && got.len() >= want.len()
            && got[..want.len() - 1]
                .iter()
                .zip(&want)
                .all(|(g, w)| w.starts_with('{') || w == g);
        if (fits || rest)
            && let Some(op) = ops.get(method)
        {
            return Some((op, template.clone()));
        }
    }
    None
}

fn violations(doc: &Value, method: &str, path: &str, status: u16, body: &str) -> Vec<String> {
    let Some((op, template)) = operation(doc, method, path) else {
        return vec![format!("{method} {path}: not in the document")];
    };
    let Some(resp) = op["responses"].get(status.to_string()) else {
        return vec![format!(
            "{method} {template}: status {status} is not documented"
        )];
    };
    let Some(schema) = resp["content"]["application/json"].get("schema") else {
        return vec![];
    };
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return vec![format!(
            "{method} {path}: the body is not JSON: {body:.200}"
        )];
    };
    check(&v, schema, doc, Mode::Strict)
        .into_iter()
        .map(|x| format!("{method} {path} ({status}): {}", x.message))
        .collect()
}

#[tokio::test]
async fn answers_match_the_generated_schemas() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let doc: Value =
        serde_json::from_str(&a.get("/api/openapi.json").await.body).expect("openapi json");
    assert_eq!(doc["openapi"], "3.1.0");

    let vid: String = sqlx::query_scalar(
        "select v.id::text from verifications v join log_entries l on l.verification_id = v.id
         where v.visibility = 'public' order by l.seq limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a logged verification");
    let pair_vid: Option<String> = sqlx::query_scalar(
        "select v.id::text from verifications v join candidates c on c.id = v.candidate_id
         where v.visibility = 'public' and c.payload ? 'files' limit 1",
    )
    .fetch_optional(&db.pool)
    .await
    .expect("query");
    let submission: String = sqlx::query_scalar("select id::text from submissions limit 1")
        .fetch_one(&db.pool)
        .await
        .expect("a submission");
    let theorem: String = sqlx::query_scalar(
        "select slug from theorems where status = 'conditional' and visibility = 'public' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a conditional theorem");
    let unlisted: String = sqlx::query_scalar(
        "select slug from theorems where status not in ('verified', 'conditional') limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("an unlisted theorem");
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let (tp, tn) = theorem.split_once('/').expect("slug");
    let refs = json!([
        {"project": tp, "name": tn},
        {"project": "mathlib", "name": "Nat.exists_infinite_primes"},
        {"project": "mathlib", "name": "Nat.no_such"},
        {"project": "nope", "name": "x"}
    ]);
    let statements = json!([
        {"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p"},
        {"statement": "hello"},
        {}
    ]);

    let get = |p: &str| ("GET", p.to_string(), None::<String>);
    let post = |p: &str, b: Value| ("POST", p.to_string(), Some(b.to_string()));
    let mut calls = vec![
        get("/api/v1/theorems"),
        get("/api/v1/theorems?q=prime"),
        get("/api/v1/theorems?q=Nat.Prime&limit=3"),
        get("/api/v1/theorems?project=mathlib&sort=last_verified"),
        get("/api/v1/theorems?limit=500"),
        get("/api/v1/theorems?nope=1"),
        get("/api/v1/theorems?q=prime&fields=name,verification"),
        get("/api/v1/theorems?fields=nope"),
        post("/api/v1/theorems/batch", json!({"theorems": refs})),
        post(
            "/api/v1/theorems/batch",
            json!({"theorems": refs, "fields": "name,runs"}),
        ),
        post(
            "/api/v1/theorems/batch",
            json!({"theorems": refs, "fields": ["name", "doi"]}),
        ),
        post("/api/v1/theorems/batch", json!({"theorems": []})),
        get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes?fields=used_by,doi"),
        get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes"),
        get(&format!("/api/v1/theorems/{theorem}")),
        get(&format!("/api/v1/theorems/{unlisted}")),
        get("/api/v1/theorems/mathlib/Nat.no_such"),
        get(&format!("/api/v1/verifications/{vid}")),
        get(&format!("/api/v1/verifications/{vid}?fields=steps")),
        get("/api/v1/verifications/not-a-uuid"),
        get(&format!("/api/v1/verifications/{vid}/files/no-such")),
        get("/api/v1/log/head"),
        get("/api/v1/log/entries"),
        get("/api/v1/log/entries?after=1&limit=2"),
        get("/api/v1/log/entries?limit=5000"),
        get("/api/v1/log/entries/1"),
        get("/api/v1/log/entries?fields=seq,prev"),
        get("/api/v1/log/entries/1?fields=entry_sha256"),
        get("/api/v1/log/entries/999999"),
        get("/api/v1/sources"),
        get("/api/v1/sources/mathlib"),
        get("/api/v1/sources?fields=id"),
        get("/api/v1/sources/mathlib?fields=candidates"),
        get("/api/v1/sources/nope"),
        get("/api/v1/projects"),
        get("/api/v1/projects/mathlib"),
        get("/api/v1/projects?fields=slug,repository"),
        get("/api/v1/projects/mathlib?fields=latest_commit"),
        get("/api/v1/projects/nope"),
        get("/api/v1/projects/mathlib/builds/fc4f59e577feb1a4956671bc04ac18aaaf8cd842"),
        get("/api/v1/projects/mathlib/builds/0df444a3?limit=2&fields=name,statement"),
        get("/api/v1/projects/qed-dev-native/builds/52de24d4?limit=1"),
        get("/api/v1/projects/mathlib/builds/0123456789abcdef"),
        get("/api/v1/projects/mathlib/builds/main"),
        get("/api/v1/fields"),
        get("/api/v1/fields?fields=id,parent"),
        get(&format!("/api/v1/submissions/{submission}")),
        get(&format!(
            "/api/v1/submissions/{submission}?fields=state,listed"
        )),
        get("/api/v1/submissions/00000000-0000-4000-8000-00000000ffff"),
        get("/api/v1/statements/find?statement=theorem+t+(n+:+%E2%84%95)+:+n+%2B+0+%3D+n"),
        get("/api/v1/statements/find?statement=hello"),
        get("/api/v1/statements/find?statement=theorem+t+:+True&limit=500"),
        post(
            "/api/v1/statements/find",
            json!({"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p"}),
        ),
        post("/api/v1/statements/find", json!({})),
        post(
            "/api/v1/statements/find",
            json!({"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p", "fields": "name"}),
        ),
        get("/api/v1/statements/find?statement=theorem+t+:+True&fields=name,summary"),
        post(
            "/api/v1/statements/find/batch",
            json!({"statements": statements}),
        ),
        post(
            "/api/v1/statements/find/batch",
            json!({"statements": statements, "limit": 1, "fields": "name"}),
        ),
        post("/api/v1/statements/find/batch", json!({"statements": []})),
        post(
            "/api/v1/submissions",
            json!({"kind": "repository", "repository": "https://github.com/example/proofs", "commit": commit}),
        ),
        post(
            "/api/v1/submissions",
            json!({"kind": "repository", "repository": "http://example.org/x", "commit": "main"}),
        ),
        post(
            "/api/v1/submissions",
            json!({"kind": "pair", "challenge": "theorem t : True := sorry", "solution": "theorem t : True := trivial"}),
        ),
        post(
            "/api/v1/check",
            json!({"code": "theorem t : 1 + 1 = 2 := by sorry"}),
        ),
        post("/api/v1/check", json!({"code": ""})),
        post("/api/v1/witness-runs", json!({"nonsense": true})),
        get("/api/v1/status"),
        get("/api/v1/version"),
    ];
    if let Some(p) = &pair_vid {
        calls.push(get(&format!("/api/v1/verifications/{p}")));
    }
    let mut problems = Vec::new();
    let mut answered: BTreeSet<(String, String)> = BTreeSet::new();
    for (method, path, body) in &calls {
        let headers: Vec<(&str, &str)> = vec![("content-type", "application/json")];
        let r = a.req(method, path, &headers, body.as_deref()).await;
        let status = r.status.as_u16();
        assert!(status != 500, "{method} {path} answered 500: {}", r.body);
        problems.extend(violations(
            &doc,
            &method.to_lowercase(),
            path,
            status,
            &r.body,
        ));
        if r.status.is_success()
            && let Some((_, t)) = operation(&doc, &method.to_lowercase(), path)
        {
            answered.insert((method.to_lowercase(), t));
        }
    }
    assert!(
        problems.is_empty(),
        "answers that do not fit the document:\n{}",
        problems.join("\n")
    );

    // The marks that say which fields a record always sends are stated as `required`, and no
    // published schema carries them. Each read's `fields` parameter names its record's fields.
    let text = doc.to_string();
    assert!(!text.contains("x-detail") && !text.contains("x-record"));
    assert_eq!(
        doc["components"]["schemas"]["TheoremRecord"]["required"],
        json!(["status", "checked_at", "polarity"])
    );
    let fields_of = |path: &str| -> Value {
        doc["paths"][path]["get"]["parameters"]
            .as_array()
            .and_then(|ps| ps.iter().find(|p| p["name"] == "fields"))
            .map(|p| p["schema"]["items"]["enum"].clone())
            .unwrap_or(Value::Null)
    };
    assert_eq!(
        fields_of("/api/v1/theorems/{project}/{name}"),
        json!(r::TheoremRecord::shape().fields)
    );
    assert_eq!(
        fields_of("/api/v1/theorems"),
        json!(r::TheoremItem::shape().fields)
    );
    assert_eq!(
        fields_of("/api/v1/verifications/{id}"),
        json!(r::VerificationRecord::shape().fields)
    );
    assert_eq!(fields_of("/api/v1/log/head"), Value::Null);
    // A query's empty fields= sends every field, and a JSON body's empty array only what every
    // answer keeps, so the parameter asks for at least one name and says why (review round 4,
    // R4-3).
    let mut params = 0;
    for ops in doc["paths"].as_object().expect("paths").values() {
        for op in ops.as_object().expect("operations").values() {
            for p in op["parameters"].as_array().into_iter().flatten() {
                if p["name"] == "fields" {
                    params += 1;
                    assert_eq!(p["schema"]["minItems"], 1, "{p}");
                    assert!(
                        p["description"]
                            .as_str()
                            .unwrap_or("")
                            .contains("an empty value sends every field"),
                        "{p}"
                    );
                }
            }
        }
    }
    assert!(params >= 10, "{params} fields parameters");
    // A batch body's fields take a string or an array of the record's field names.
    assert_eq!(
        doc["components"]["schemas"]["TheoremBatchBody"]["properties"]["fields"]["anyOf"][0]["anyOf"]
            [1]["items"]["enum"],
        json!(r::TheoremRecord::shape().fields)
    );
    assert_eq!(
        doc["components"]["schemas"]["Submission"]["required"],
        json!(["state", "finished"])
    );

    // Every documented operation was answered successfully at least once above, except those
    // that need data the fixtures do not have.
    let needs_data: BTreeSet<(String, String)> = [
        ("get", "/api/v1/verifications/{id}/steps/{n}/log"),
        ("get", "/api/v1/verifications/{id}/files/{name}"),
        ("post", "/api/v1/witness-runs"),
    ]
    .iter()
    .map(|(m, p)| (m.to_string(), p.to_string()))
    .collect();
    for (m, p) in qed_web::openapi::PATHS {
        let k = (m.to_string(), p.to_string());
        assert!(
            answered.contains(&k) || needs_data.contains(&k),
            "{m} {p} is documented but no call in this test answered it"
        );
    }

    // Project slugs are found in any letter case, and a near miss is named (AGT-14).
    let r = a.get("/api/v1/projects/MATHLIB").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("\"slug\":\"mathlib\""));
    let r = a.get("/api/v1/projects/mathlb").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.body.contains("did_you_mean"), "{}", r.body);

    // A run's files: what a witness needs, as JSON.
    let r = a.get(&format!("/api/v1/verifications/{vid}")).await;
    let v: Value = serde_json::from_str(&r.body).expect("json");
    for f in v["files"].as_array().expect("files") {
        let url = f["url"]
            .as_str()
            .expect("url")
            .replace("https://qed.so", "");
        let r = a.get(&url).await;
        assert_eq!(r.status, StatusCode::OK, "{url}");
        if url.ends_with(".json") {
            let _: Value = serde_json::from_str(&r.body).expect("a run file in JSON");
        }
    }

    // MCP: every tool's answer fits its outputSchema, strictly.
    let mcp = |body: String| {
        let a = &a;
        async move {
            a.req(
                "POST",
                "/mcp",
                &[
                    ("content-type", "application/json"),
                    ("accept", "application/json, text/event-stream"),
                    ("mcp-protocol-version", "2025-06-18"),
                ],
                Some(&body),
            )
            .await
        }
    };
    let list: Value = serde_json::from_str(
        &mcp(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#.into())
            .await
            .body,
    )
    .expect("tools/list");
    let tools = list["result"]["tools"].as_array().expect("tools").clone();
    assert!(!list.to_string().contains("x-detail") && !list.to_string().contains("x-record"));
    let (project, name) = theorem.split_once('/').expect("slug");
    let mut calls: Vec<(&str, Value)> = vec![
        ("search_theorems", json!({"query": "prime", "limit": 3})),
        (
            "find_statement",
            json!({"statement": "theorem t (p : ℕ) (hp : p.Prime) : 2 ≤ p"}),
        ),
        ("find_statements", json!({"statements": statements})),
        ("get_theorem", json!({"project": project, "name": name})),
        ("get_theorems", json!({"theorems": refs})),
        (
            "list_project_theorems",
            json!({"project": "mathlib", "limit": 2}),
        ),
        ("list_projects", json!({})),
        ("get_project", json!({"project": "MATHLIB"})),
        (
            "get_build",
            json!({"project": "mathlib", "commit": "fc4f59e5", "limit": 3}),
        ),
        ("list_fields", json!({})),
        ("get_verification", json!({"id": vid})),
        (
            "get_step_log",
            json!({"id": vid, "step": 1, "max_lines": 5}),
        ),
        ("get_run_file", json!({"id": vid, "name": "spec.json"})),
        ("get_log_head", json!({})),
        ("get_log_entries", json!({"after": 0, "limit": 3})),
        ("list_sources", json!({})),
        ("get_status", json!({})),
        (
            "submit_repository",
            json!({"repository": "https://github.com/example/other", "commit": commit}),
        ),
        ("submit_pair", json!({"challenge": "x", "solution": "y"})),
        ("get_submission", json!({"id": submission})),
        ("check_lean", json!({"code": "theorem t : True := trivial"})),
    ];
    let called: BTreeSet<&str> = calls.iter().map(|(n, _)| *n).collect();
    for t in &tools {
        let n = t["name"].as_str().unwrap_or("");
        assert!(called.contains(n), "tool {n} is not called by this test");
    }
    // A tool that takes detail answers both ways, and each answer fits the one output schema.
    let detailed: Vec<(&str, Value)> = calls
        .iter()
        .filter(|(n, _)| {
            tools
                .iter()
                .any(|t| t["name"] == *n && t["inputSchema"]["properties"]["detail"].is_object())
        })
        .cloned()
        .collect();
    assert_eq!(
        detailed.iter().map(|(n, _)| *n).collect::<Vec<_>>(),
        [
            "search_theorems",
            "find_statement",
            "find_statements",
            "get_theorem",
            "get_theorems",
            "list_project_theorems",
            "list_projects",
            "get_project",
            "get_build",
            "get_verification",
            "get_submission"
        ]
    );
    for (n, args) in detailed {
        for d in ["concise", "full"] {
            let mut args = args.clone();
            args["detail"] = json!(d);
            calls.push((n, args));
        }
    }
    for (i, (tool, args)) in calls.iter().enumerate() {
        let body = json!({"jsonrpc": "2.0", "id": 10 + i, "method": "tools/call",
            "params": {"name": tool, "arguments": args}});
        let r: Value = serde_json::from_str(&mcp(body.to_string()).await.body).expect("json-rpc");
        let res = &r["result"];
        let out = &res["structuredContent"];
        let schema = tools
            .iter()
            .find(|t| t["name"] == *tool)
            .map(|t| t["outputSchema"].clone())
            .expect("outputSchema");
        let found = check(out, &schema, &schema, Mode::Strict);
        assert!(
            found.is_empty(),
            "{tool} {args}: the answer does not fit its outputSchema: {found:?}\n{out}"
        );
        exact_detail(tool, args, out);
        let refused = matches!(*tool, "submit_pair" | "get_run_file") && res["isError"] == true;
        if *tool == "submit_pair" {
            assert_eq!(out["error"]["code"], "not_supported", "{out}");
        } else if !refused {
            assert_ne!(res["isError"], true, "{tool} failed: {out}");
        }
    }

    // MCP refuses arguments that do not fit the input schema, and says what fits.
    for (tool, args, says) in [
        (
            "search_theorems",
            json!({"project": 123}),
            "project must be a string or null; it was a number (123).",
        ),
        (
            "search_theorems",
            json!({"limit": 0}),
            "limit must be from 1 to 50; it was 0.",
        ),
        (
            "search_theorems",
            json!({"limit": 500}),
            "limit must be from 1 to 50; it was 500.",
        ),
        (
            "find_statement",
            json!({"statement": "theorem t : True", "limit": 500}),
            "limit must be from 1 to 50; it was 500.",
        ),
        (
            "list_project_theorems",
            json!({"project": "mathlib", "limit": "5"}),
            "limit must be an integer or null; it was a string (\"5\").",
        ),
        (
            "get_step_log",
            json!({"id": vid, "step": "4"}),
            "step must be an integer; it was a string (\"4\").",
        ),
        (
            "get_theorem",
            json!({"project": ["x"], "name": "y"}),
            "project must be a string; it was an array.",
        ),
        ("get_theorem", json!({"name": "y"}), "project is required."),
        (
            "search_theorems",
            json!({"status": "maybe"}),
            "status must be one of verified, conditional",
        ),
        (
            "list_fields",
            json!({"x": 1}),
            "x is not an argument of this tool.",
        ),
    ] {
        let body = json!({"jsonrpc": "2.0", "id": 99, "method": "tools/call",
            "params": {"name": tool, "arguments": args}});
        let r: Value = serde_json::from_str(&mcp(body.to_string()).await.body).expect("json-rpc");
        let e = &r["result"]["structuredContent"]["error"];
        assert_eq!(r["result"]["isError"], true, "{tool} {args}: {r}");
        assert_eq!(e["code"], "bad_request", "{tool} {args}: {e}");
        assert!(
            e["message"].as_str().unwrap_or("").contains(says),
            "{tool} {args}: {e}"
        );
        assert!(
            e["next"]
                .as_str()
                .unwrap_or("")
                .starts_with(&format!("{tool} takes")),
            "{tool} {args}: {e}"
        );
    }
    db.drop().await;
}

/// The records of a tool's answer, with the type each is.
fn records<'a>(tool: &str, out: &'a Value) -> Vec<(&'a Value, &'static Shape)> {
    let each = |v: &'a Value, shape: &'static Shape| -> Vec<(&'a Value, &'static Shape)> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter(|x| x.get("error").is_none())
                    .map(|x| (x, shape))
                    .collect()
            })
            .unwrap_or_default()
    };
    let matches = |m: &'a Value| -> Vec<(&'a Value, &'static Shape)> {
        let mut v = vec![(m, r::StatementMatches::shape())];
        for k in ["exact", "similar", "disproved"] {
            v.extend(each(&m[k], r::MatchedItem::shape()));
        }
        v
    };
    match tool {
        "search_theorems" | "list_project_theorems" => each(&out["items"], r::TheoremItem::shape()),
        "find_statement" => matches(out),
        "find_statements" => out["items"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter(|x| x.get("error").is_none())
                    .flat_map(matches)
                    .collect()
            })
            .unwrap_or_default(),
        "get_theorem" => vec![(out, r::TheoremRecord::shape())],
        "get_theorems" => each(&out["items"], r::TheoremRecord::shape()),
        "list_projects" => each(&out["items"], r::Project::shape()),
        "get_project" => vec![(out, r::Project::shape())],
        "get_build" => {
            let mut v = vec![(out, r::Build::shape())];
            v.extend(each(&out["theorems"]["items"], r::TheoremItem::shape()));
            v
        }
        "get_verification" => vec![(out, r::VerificationRecord::shape())],
        "get_submission" => vec![(out, r::Submission::shape())],
        _ => vec![],
    }
}

/// With `detail: concise` each record carries exactly its concise fields; with `full`, every
/// field. A field left out when it has no value (a score) may be missing either way.
fn exact_detail(tool: &str, args: &Value, out: &Value) {
    let Some(detail) = args["detail"].as_str() else {
        return;
    };
    let found = records(tool, out);
    assert!(!found.is_empty(), "{tool}: no records in {out}");
    for (rec, shape) in found {
        let want: BTreeSet<String> = match detail {
            "concise" if shape.marked() => shape
                .concise_fields()
                .iter()
                .map(|s| s.to_string())
                .collect(),
            _ => shape.fields.iter().cloned().collect(),
        };
        let got: BTreeSet<String> = rec
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        let missing: Vec<&String> = want.difference(&got).filter(|k| *k != "score").collect();
        let extra: Vec<&String> = got.difference(&want).collect();
        assert!(
            missing.is_empty() && extra.is_empty(),
            "{tool} detail {detail}: missing {missing:?}, extra {extra:?} in {rec}"
        );
    }
}

/// The shape of a JSON value: its object keys at every level, the first element of an array.
fn shape(v: &Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(o.iter().map(|(k, x)| (k.clone(), shape(x))).collect()),
        Value::Array(a) => match a.first() {
            Some(x) => Value::Array(vec![shape(x)]),
            None => Value::Array(vec![]),
        },
        _ => Value::Null,
    }
}

/// Keys the documented output has that the real one lacks, or the other way round.
fn shape_differs(doc: &Value, real: &Value, path: &str, out: &mut Vec<String>) {
    match (doc, real) {
        (Value::Object(a), Value::Object(b)) => {
            for k in a.keys().chain(b.keys()).collect::<BTreeSet<_>>() {
                match (a.get(k), b.get(k)) {
                    (Some(x), Some(y)) => shape_differs(x, y, &format!("{path}.{k}"), out),
                    (Some(_), None) => out.push(format!("{path}.{k} is documented but not sent")),
                    (None, Some(_)) => out.push(format!("{path}.{k} is sent but not documented")),
                    (None, None) => {}
                }
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            if let (Some(x), Some(y)) = (a.first(), b.first()) {
                shape_differs(x, y, &format!("{path}[]"), out);
            }
        }
        _ => {}
    }
}

#[tokio::test]
async fn the_docs_agents_read_match_the_code() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let api_md = include_str!("../../../docs/api.md");
    let mcp_md = include_str!("../../../docs/mcp.md");
    let skill = include_str!("../../../skill/qed/SKILL.md");
    let site_api = a.get("/api").await.body;
    let site_api_md = a.get("/api.md").await.body;
    let site_mcp = a.get("/mcp").await.body;
    let site_mcp_md = a.get("/mcp.md").await.body;
    let submit_md = a.get("/submit.md").await.body;
    let llms = a.get("/llms.txt").await.body;
    for (_, path) in qed_web::openapi::PATHS {
        for (doc, text) in [
            ("docs/api.md", api_md),
            ("/api", site_api.as_str()),
            ("/api.md", site_api_md.as_str()),
        ] {
            assert!(text.contains(path), "{doc} does not name {path}");
        }
    }
    for t in qed_web::mcp::tools() {
        for (doc, text) in [
            ("docs/mcp.md", mcp_md),
            ("skill/qed/SKILL.md", skill),
            ("/mcp", site_mcp.as_str()),
            ("/mcp.md", site_mcp_md.as_str()),
        ] {
            assert!(
                text.contains(t.name.as_ref()),
                "{doc} does not name the tool {}",
                t.name
            );
        }
    }
    // Nothing the agents read offers a pair pasted as text, or claims six kernels for every run.
    for (doc, text) in [
        ("llms.txt", llms.as_str()),
        ("/submit.md", submit_md.as_str()),
        ("/api.md", site_api_md.as_str()),
        ("/api", site_api.as_str()),
        ("docs/api.md", api_md),
    ] {
        assert!(
            !text.contains("challenge and a solution")
                || text.contains("not_supported")
                || text.contains("refuse"),
            "{doc} offers a challenge and a solution"
        );
        assert!(!text.contains("six kernels"), "{doc} claims six kernels");
    }

    // The examples in docs/api.md run against this server and print what the doc shows.
    if std::process::Command::new("jq")
        .arg("--version")
        .output()
        .is_err()
    {
        panic!("jq is not installed; the docs/api.md examples need it");
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = a.router.clone();
    tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });
    let base = format!("http://{addr}");
    let mut blocks = Vec::new();
    let mut rest = api_md;
    while let Some(i) = rest.find("```console\n") {
        let after = &rest[i + 11..];
        let end = after.find("\n```").expect("a closed block");
        blocks.push(&after[..end]);
        rest = &after[end..];
    }
    assert!(
        blocks.len() >= 5,
        "docs/api.md has {} console blocks",
        blocks.len()
    );
    let mut failures = Vec::new();
    for block in blocks {
        // Commands start with "$ curl" and go on while a line ends with "\"; the lines after a
        // command up to the next one are its documented output.
        let mut cmds: Vec<(String, String)> = Vec::new();
        let mut cont = false;
        for line in block.lines() {
            // A step's log may itself print "$ …"; the examples are curl calls.
            if let Some(c) = line
                .strip_prefix("$ ")
                .filter(|c| c.starts_with("curl ") || c.contains("=$(curl "))
            {
                cmds.push((c.to_string(), String::new()));
                cont = c.ends_with('\\');
            } else if cont {
                let last = cmds.last_mut().expect("a command");
                last.0.push('\n');
                last.0.push_str(line);
                cont = line.ends_with('\\');
            } else if let Some(last) = cmds.last_mut() {
                last.1.push_str(line);
                last.1.push('\n');
            }
        }
        let mut script = String::from("set -u\n");
        for (c, _) in &cmds {
            let c = c.replace("http://127.0.0.1:8791", &base);
            script.push_str(&format!(
                "{{\n{c}\n}} 2>&1; printf '\\n@@QED-EXIT %s@@\\n' $?\n"
            ));
        }
        let out = tokio::task::spawn_blocking(move || {
            std::process::Command::new("sh")
                .arg("-c")
                .arg(script)
                .output()
                .expect("sh runs")
        })
        .await
        .expect("join");
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        let parts: Vec<&str> = text.split("@@QED-EXIT ").collect();
        for (i, (cmd, documented)) in cmds.iter().enumerate() {
            let real = parts[i]
                .rsplit_once("@@\n")
                .map(|(_, r)| r)
                .unwrap_or(parts[i]);
            let code = parts
                .get(i + 1)
                .and_then(|p| p.split("@@").next())
                .unwrap_or("?");
            let first = cmd.lines().next().unwrap_or("");
            if code != "0" || real.contains("jq: error") {
                failures.push(format!("`{first}` exited {code}:\n{real}"));
                continue;
            }
            if let (Ok(d), Ok(r)) = (
                serde_json::from_str::<Value>(documented.trim()),
                serde_json::from_str::<Value>(real.trim()),
            ) {
                let mut diff = Vec::new();
                shape_differs(&shape(&d), &shape(&r), "", &mut diff);
                if !diff.is_empty() {
                    failures.push(format!("`{first}`: {}", diff.join("; ")));
                }
            } else if let (Ok(_), Err(_)) = (
                serde_json::from_str::<Value>(documented.trim()),
                serde_json::from_str::<Value>(real.trim()),
            ) {
                failures.push(format!("`{first}` documents JSON and printed:\n{real}"));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "docs/api.md examples:\n{}",
        failures.join("\n\n")
    );
    db.drop().await;
}
