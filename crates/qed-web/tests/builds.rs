//! A project build over REST and MCP (issue #32): `GET /api/v1/projects/{slug}/builds/{commit}`
//! and MCP `get_build`, and MCP `get_status`. Needs `DATABASE_URL`; without it each test prints a
//! note and passes.

mod common;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use common::*;
use qed_web::responses as r;
use qed_web::select::Selectable;
use serde_json::{Value, json};

/// The seed's Mathlib builds: the newest, whose run lists every Mathlib theorem, and the older one
/// on Lean 4.33.1, whose theorems a newer run checked since.
const NEWEST: &str = "fc4f59e577feb1a4956671bc04ac18aaaf8cd842";
const OLDER: &str = "0df444a360eaa60ab8c11dca51a86af692955474";
/// The newest build's toolchain as a query value.
const V436: &str = "leanprover%2Flean4%3Av4.36.0";

fn json(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", r.body))
}

async fn get(a: &App, path: &str) -> Resp {
    a.req("GET", path, &[], None).await
}

/// The `result` of an MCP tool call.
async fn tool(a: &App, name: &str, args: Value) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": args}});
    let r = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
                ("mcp-protocol-version", "2025-06-18"),
            ],
            Some(&body.to_string()),
        )
        .await;
    json(&r)["result"].clone()
}

/// The names of the listed, public theorems whose run belongs to the build at `commit`.
async fn listed_in(db: &Db, commit: &str) -> Vec<String> {
    sqlx::query_scalar(
        "select t.name from theorems t
         join verifications v on v.id = t.latest_verification_id and v.visibility = 'public'
         join builds b on b.id = v.build_id
         where b.commit = $1 and t.status in ('verified', 'conditional') and t.visibility = 'public'
         order by t.name collate \"C\"",
    )
    .bind(commit)
    .fetch_all(&db.pool)
    .await
    .expect("names")
}

/// Every page of a build's theorems, `limit` at a time, by REST.
async fn every_page(a: &App, base: &str, limit: i64) -> (Vec<String>, usize) {
    let mut names = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &cursor {
            Some(c) => format!("{base}?limit={limit}&cursor={c}"),
            None => format!("{base}?limit={limit}"),
        };
        let r = get(a, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        let v = json(&r);
        let items = v["theorems"]["items"].as_array().expect("items");
        assert!(items.len() as i64 <= limit);
        // The first page counts the build; a page reached with a cursor does not.
        assert_eq!(v["theorems"]["total"].is_null(), cursor.is_some(), "{path}");
        for run in v["runs"]["items"].as_array().expect("runs") {
            assert!(run["declarations"].is_i64(), "{path}");
        }
        names.extend(
            items
                .iter()
                .map(|i| i["name"].as_str().expect("name").to_string()),
        );
        pages += 1;
        match v["theorems"]["next_cursor"].as_str() {
            Some(c) => {
                assert_eq!(items.len() as i64, limit, "a page before the last is full");
                cursor = Some(c.to_string());
            }
            None => break,
        }
        assert!(pages < 1_000, "the pages do not end");
    }
    (names, pages)
}

#[tokio::test]
async fn a_build_answers_its_runs_and_its_theorems_a_page_at_a_time() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let want = listed_in(&db, NEWEST).await;
    assert!(want.len() > 300, "the seed lists Mathlib's theorems");

    // The project in any letter case, the commit by its first digits in any letter case.
    let r = get(&a, "/api/v1/projects/MATHLIB/builds/FC4F59E5").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let b = json(&r);
    assert_eq!(b["project"], "mathlib");
    assert_eq!(b["commit"], NEWEST);
    // Both addresses name the toolchain, which names this build for good.
    assert_eq!(
        b["url"],
        format!("https://qed.so/p/mathlib/b/{NEWEST}?toolchain={V436}")
    );
    assert_eq!(
        b["api_url"],
        format!("https://qed.so/api/v1/projects/mathlib/builds/{NEWEST}?toolchain={V436}")
    );
    assert_eq!(b["toolchain"], "leanprover/lean4:v4.36.0");
    assert_eq!(b["environment"]["toolchain"], b["toolchain"]);
    assert_eq!(
        b["commit_url"],
        format!("https://github.com/leanprover-community/mathlib4/commit/{NEWEST}")
    );
    assert_eq!(b["latest_commit"], NEWEST);
    // The build's status is its newest run's result, with that run's date.
    let runs = b["runs"]["items"].as_array().expect("runs");
    assert_eq!(
        runs.len() as i64,
        b["runs"]["total"].as_i64().expect("total")
    );
    assert!(b["runs"]["next_cursor"].is_null());
    assert_eq!(runs[0]["environment"], b["environment"]["id"]);
    assert!(runs[0]["verifier"].is_string());
    assert_eq!(b["result"], runs[0]["result"]);
    assert_eq!(b["checked_at"], runs[0]["finished_at"]);
    assert_eq!(b["result"], "pass");
    let run = runs[0]["verification"]["id"].as_str().expect("run id");
    assert!(runs[0]["declarations"].as_i64().expect("declarations") >= want.len() as i64);
    assert!(runs[0]["log_seq"].is_i64());
    // The first page: 20 theorems by name, each with its status and the date of its run.
    let page = &b["theorems"];
    assert_eq!(page["total"], want.len());
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 20);
    for (item, name) in items.iter().zip(&want) {
        assert_eq!(item["name"], *name);
        assert!(item["status"] == "verified" || item["status"] == "conditional");
        assert_eq!(item["checked_at"], runs[0]["finished_at"]);
        assert_eq!(item["verification"]["id"], run);
    }
    assert!(page["next_cursor"].is_string());

    // Every page in turn gives every theorem once, in byte order, and the last says so.
    let base = format!("/api/v1/projects/mathlib/builds/{NEWEST}");
    let (names, pages) = every_page(&a, &base, 100).await;
    assert_eq!(names, want);
    assert_eq!(pages, want.len().div_ceil(100));
    let (names, _) = every_page(&a, &base, 7).await;
    assert_eq!(names, want);

    // An older build lists the theorems whose status still comes from its runs: none here, since
    // the newer build's run checked them all. latest_commit says where they are.
    let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{OLDER}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let old = json(&r);
    assert_eq!(old["toolchain"], "leanprover/lean4:v4.33.1");
    assert_eq!(
        old["theorems"],
        json!({"items": [], "total": 0, "next_cursor": null})
    );
    assert_eq!(old["latest_commit"], NEWEST);
    assert!(
        old["runs"]["items"][0]["declarations"]
            .as_i64()
            .expect("declarations")
            > 0
    );

    // A build whose newest run passed after one with no verdict: both runs, newest first.
    let r = get(&a, "/api/v1/projects/qed-dev-native/builds/52de24d4").await;
    let native = json(&r);
    assert_eq!(native["runs"]["total"], 2);
    let results: Vec<&str> = native["runs"]["items"]
        .as_array()
        .expect("runs")
        .iter()
        .map(|x| x["result"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(results, ["pass", "fault"]);
    assert_eq!(native["result"], "pass");
    assert_eq!(native["theorems"]["items"][0]["status"], "conditional");
    db.drop().await;
}

#[tokio::test]
async fn a_cursor_stays_valid_as_theorems_are_added() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let base = format!("/api/v1/projects/mathlib/builds/{NEWEST}");
    let first = json(&get(&a, &format!("{base}?limit=5")).await);
    let cursor = first["theorems"]["next_cursor"]
        .as_str()
        .expect("cursor")
        .to_string();
    let last = first["theorems"]["items"][4]["name"]
        .as_str()
        .expect("name")
        .to_string();
    let second = json(&get(&a, &format!("{base}?limit=5&cursor={cursor}")).await);
    // A theorem listed from the same run, with a name before the cursor and one after it.
    for name in ["AAA.before_every_name", "zzzz.after_every_name"] {
        sqlx::query(
            "insert into theorems (project_id, name, slug, fields, latest_declaration_id,
                                   latest_verification_id, status, first_verified_at, last_verified_at)
             select t.project_id, $1, 'mathlib/' || $1, t.fields, t.latest_declaration_id,
                    t.latest_verification_id, 'verified', now(), now()
             from theorems t where t.slug = 'mathlib/' || $2",
        )
        .bind(name)
        .bind(&last)
        .execute(&db.pool)
        .await
        .expect("insert");
    }
    let again = json(&get(&a, &format!("{base}?limit=5&cursor={cursor}")).await);
    assert_eq!(again["theorems"]["items"], second["theorems"]["items"]);
    let recount = json(&get(&a, &format!("{base}?limit=5")).await);
    assert_eq!(
        recount["theorems"]["total"],
        first["theorems"]["total"].as_i64().expect("total") + 2
    );
    assert_eq!(
        recount["theorems"]["items"][0]["name"],
        "AAA.before_every_name"
    );
    let want = listed_in(&db, NEWEST).await;
    let (names, _) = every_page(&a, &base, 100).await;
    assert_eq!(names, want);
    assert_eq!(
        names.first().map(String::as_str),
        Some("AAA.before_every_name")
    );
    assert_eq!(
        names.last().map(String::as_str),
        Some("zzzz.after_every_name")
    );
    db.drop().await;
}

#[tokio::test]
async fn fields_trim_each_theorem_and_wrong_inputs_say_what_works() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let base = format!("/api/v1/projects/mathlib/builds/{NEWEST}");
    // fields selects the fields of each theorem; the build around them stays whole.
    let r = get(&a, &format!("{base}?limit=3&fields=name,statement")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = json(&r);
    for item in v["theorems"]["items"].as_array().expect("items") {
        let keys: BTreeSet<&str> = item
            .as_object()
            .expect("item")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            BTreeSet::from(["checked_at", "name", "polarity", "statement", "status"])
        );
    }
    let whole: BTreeSet<String> = r::Build::shape().fields.iter().cloned().collect();
    let got: BTreeSet<String> = v.as_object().expect("build").keys().cloned().collect();
    assert_eq!(got, whole);
    assert!(v["theorems"]["next_cursor"].is_string());

    // Each wrong input is refused with a code, a message and what to do next.
    let other_cursor = json(&get(&a, "/api/v1/theorems?limit=1").await)["next_cursor"]
        .as_str()
        .expect("a list cursor")
        .to_string();
    for (path, status, says) in [
        (
            format!("{base}?fields=nme"),
            StatusCode::BAD_REQUEST,
            "There is no field nme in a theorem.",
        ),
        (
            format!("{base}?limit=0"),
            StatusCode::BAD_REQUEST,
            "limit 0 is out of range.",
        ),
        (
            format!("{base}?limit=101"),
            StatusCode::BAD_REQUEST,
            "limit 101 is out of range.",
        ),
        (
            format!("{base}?cursor=nonsense"),
            StatusCode::BAD_REQUEST,
            "The cursor is not one QED gave out",
        ),
        (
            format!("{base}?cursor={other_cursor}"),
            StatusCode::BAD_REQUEST,
            "The cursor is not one QED gave out",
        ),
        (
            format!("{base}?after=Nat"),
            StatusCode::BAD_REQUEST,
            "Unknown parameter after.",
        ),
        (
            "/api/v1/projects/mathlib/builds/fc4f59".into(),
            StatusCode::BAD_REQUEST,
            "fc4f59 is not a commit: QED reads 7 to 64 hexadecimal digits.",
        ),
        (
            "/api/v1/projects/mathlib/builds/main".into(),
            StatusCode::BAD_REQUEST,
            "main is not a commit",
        ),
        // A LIKE wildcard is never one: seven % signs match no build.
        (
            "/api/v1/projects/mathlib/builds/%25%25%25%25%25%25%25".into(),
            StatusCode::BAD_REQUEST,
            "%%%%%%% is not a commit",
        ),
        (
            "/api/v1/projects/mathlib/builds/0123456789abcdef".into(),
            StatusCode::NOT_FOUND,
            "QED has not built mathlib at 0123456789abcdef.",
        ),
        (
            format!("/api/v1/projects/mathlb/builds/{NEWEST}"),
            StatusCode::NOT_FOUND,
            "QED has no project mathlb.",
        ),
    ] {
        let r = get(&a, &path).await;
        assert_eq!(r.status, status, "{path}: {}", r.body);
        let e = &json(&r)["error"];
        assert!(
            e["message"].as_str().unwrap_or("").contains(says),
            "{path}: {e}"
        );
        assert!(!e["next"].as_str().unwrap_or("").is_empty(), "{path}: {e}");
    }
    // A commit QED has not built names the newest builds, and where to start.
    let e =
        json(&get(&a, "/api/v1/projects/mathlib/builds/0123456789abcdef").await)["error"].clone();
    assert_eq!(e["did_you_mean"], json!([NEWEST, OLDER]));
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .contains(&format!("/api/v1/projects/mathlib/builds/{NEWEST}")),
        "{e}"
    );
    // The site's build page does not take a wildcard either.
    let r = a.get("/p/mathlib/b/%25%25%25%25%25%25%25").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    db.drop().await;
}

#[tokio::test]
async fn private_builds_runs_and_theorems_answer_as_absent_ones() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let absent = "0123456789abcdef0123456789abcdef01234567";
    let missing = json(&get(&a, &format!("/api/v1/projects/mathlib/builds/{absent}")).await);
    assert_eq!(missing["error"]["did_you_mean"], json!([NEWEST, OLDER]));

    // A private run of the newest build, newer than its public one, and a theorem listed from it.
    let private_run: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (build_id, verifier_version, started_at, finished_at, result,
                                    reason, attestation, attestation_sha256, kind, visibility)
         select b.id, 'qed-verify test', now(), now(), 'fail', 'a private failure', '{}',
                repeat('b', 64), 'project', 'private'
         from builds b where b.commit = $1 returning id",
    )
    .bind(NEWEST)
    .fetch_one(&db.pool)
    .await
    .expect("private run");
    let moved: String = sqlx::query_scalar(
        "update theorems set latest_verification_id = $1
         where id = (select id from theorems where slug like 'mathlib/Nat.%' order by name limit 1)
         returning name",
    )
    .bind(private_run)
    .fetch_one(&db.pool)
    .await
    .expect("theorem moved to the private run");
    // A private theorem listed from the public run.
    let hidden: String = sqlx::query_scalar(
        "update theorems set visibility = 'private'
         where id = (select id from theorems where slug like 'mathlib/Real.%' order by name limit 1)
         returning name",
    )
    .fetch_one(&db.pool)
    .await
    .expect("private theorem");
    let b = json(
        &get(
            &a,
            &format!("/api/v1/projects/mathlib/builds/{NEWEST}?limit=100"),
        )
        .await,
    );
    assert_eq!(b["runs"]["total"], 1, "{}", b["runs"]);
    assert_eq!(b["result"], "pass");
    assert!(!b.to_string().contains(&private_run.to_string()));
    assert!(!b.to_string().contains("a private failure"));
    let want = listed_in(&db, NEWEST).await;
    assert!(!want.contains(&moved) && !want.contains(&hidden));
    assert_eq!(b["theorems"]["total"], want.len());
    let (names, _) = every_page(
        &a,
        &format!("/api/v1/projects/mathlib/builds/{NEWEST}"),
        100,
    )
    .await;
    assert_eq!(names, want);

    // A private build answers as a commit QED never built, and is named nowhere.
    sqlx::query("update builds set visibility = 'private' where commit = $1")
        .bind(OLDER)
        .execute(&db.pool)
        .await
        .expect("private build");
    let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{OLDER}")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let private = json(&r)["error"].clone();
    let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{absent}")).await;
    let missing = json(&r)["error"].clone();
    assert_eq!(
        private["message"],
        format!("QED has not built mathlib at {OLDER}.")
    );
    assert_eq!(
        private["message"]
            .as_str()
            .map(|m| m.replace(OLDER, absent)),
        missing["message"].as_str().map(String::from)
    );
    assert_eq!(private["next"], missing["next"]);
    assert_eq!(private["did_you_mean"], json!([NEWEST]));
    assert_eq!(private["did_you_mean"], missing["did_you_mean"]);
    let r = get(
        &a,
        &format!("/api/v1/projects/mathlib/builds/{}", &OLDER[..7]),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // A private project answers as one QED does not have.
    sqlx::query("update projects set visibility = 'private' where slug = 'qed-dev-native'")
        .execute(&db.pool)
        .await
        .expect("private project");
    let r = get(&a, "/api/v1/projects/qed-dev-native/builds/52de24d4").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let e = &json(&r)["error"];
    assert_eq!(e["message"], "QED has no project qed-dev-native.");
    assert!(!e.to_string().contains("52de24d4"), "{e}");
    let mcp = tool(
        &a,
        "get_build",
        json!({"project": "qed-dev-native", "commit": "52de24d4"}),
    )
    .await;
    assert_eq!(mcp["isError"], true);
    assert_eq!(
        mcp["structuredContent"]["error"]["message"],
        "QED has no project qed-dev-native."
    );
    db.drop().await;
}

#[tokio::test]
async fn mcp_reads_a_build_as_rest_does() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // get_build is full by default: the REST answer, field for field.
    let rest = json(
        &get(
            &a,
            &format!("/api/v1/projects/mathlib/builds/{NEWEST}?limit=4"),
        )
        .await,
    );
    let full = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": NEWEST, "limit": 4}),
    )
    .await;
    assert_ne!(full["isError"], true, "{full}");
    assert_eq!(full["structuredContent"], rest);
    // Concise: the build's concise fields and a concise item for each theorem.
    let concise = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": &NEWEST[..7], "limit": 4, "detail": "concise"}),
    )
    .await["structuredContent"]
        .clone();
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let want: BTreeSet<String> = r::Build::shape()
        .concise_fields()
        .iter()
        .map(|s| s.to_string())
        .collect();
    assert_eq!(keys(&concise), want);
    let item: BTreeSet<String> = r::TheoremItem::shape()
        .concise_fields()
        .iter()
        .map(|s| s.to_string())
        .collect();
    for i in concise["theorems"]["items"].as_array().expect("items") {
        assert_eq!(keys(i), item);
    }
    // The cursor of one serves the other.
    let cursor = concise["theorems"]["next_cursor"].as_str().expect("cursor");
    let next = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": NEWEST, "limit": 4, "cursor": cursor}),
    )
    .await["structuredContent"]
        .clone();
    let rest_next = json(
        &get(
            &a,
            &format!("/api/v1/projects/mathlib/builds/{NEWEST}?limit=4&cursor={cursor}"),
        )
        .await,
    );
    assert_eq!(next["theorems"], rest_next["theorems"]);
    assert_ne!(next["theorems"]["items"][0], rest["theorems"]["items"][0]);
    // Errors name the next call.
    let missing = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": "0123456789abcdef"}),
    )
    .await;
    assert_eq!(missing["isError"], true);
    let e = &missing["structuredContent"]["error"];
    assert_eq!(e["code"], "not_found");
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .contains("call get_build with that commit"),
        "{e}"
    );
    let short = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": "fc4f"}),
    )
    .await;
    assert_eq!(short["isError"], true);
    let e = &short["structuredContent"]["error"];
    assert_eq!(e["code"], "bad_request");
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .starts_with("get_build takes"),
        "{e}"
    );
    let bad = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": "zzzzzzz"}),
    )
    .await;
    assert!(
        bad["structuredContent"]["error"]["next"]
            .as_str()
            .unwrap_or("")
            .contains("get_project"),
        "{bad}"
    );
    db.drop().await;
}

#[tokio::test]
async fn mcp_get_status_answers_as_rest_does() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let keys = |v: &Value| -> BTreeSet<String> {
        v.as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default()
    };
    let status = tool(&a, "get_status", json!({})).await;
    assert_ne!(status["isError"], true, "{status}");
    let rest = json(&get(&a, "/api/v1/status").await);
    let s = &status["structuredContent"];
    assert_eq!(keys(s), keys(&rest));
    assert_eq!(s["database"], "ok");
    assert_eq!(s["counts"], rest["counts"]);
    assert_eq!(s["log_head"]["seq"], rest["log_head"]["seq"]);
    assert_eq!(s["pisa"]["status"], rest["pisa"]["status"]);
    let refused = tool(&a, "get_status", json!({"verbose": true})).await;
    assert_eq!(refused["isError"], true);
    db.drop().await;
}

/// A build's cursor for the theorems after `name`, as QED encodes it.
fn name_cursor(name: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("b:{name}"))
}

/// Every run of a build can be read, 20 at a time, over REST and MCP, as the page shows them all
/// (review round 1, R1-1).
#[tokio::test]
async fn every_run_of_a_build_is_read_a_page_at_a_time() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // 45 older public runs, three at each time so that the id decides their order, and a newer
    // private one.
    sqlx::query(
        "insert into verifications (build_id, environment_id, verifier_version, started_at, finished_at,
                                    result, attestation, attestation_sha256, kind, visibility)
         select b.id, b.environment_id, 'qed-verify test', t, t, 'pass', '{}',
                md5('run' || g) || md5('sha' || g), 'project', 'public'
         from builds b, generate_series(1, 45) g,
              lateral (select timestamptz '2026-11-01' + (g / 3) * interval '1 hour' as t) x
         where b.commit like '52de24d4%'",
    )
    .execute(&db.pool)
    .await
    .expect("runs");
    sqlx::query(
        "insert into verifications (build_id, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256, kind, visibility)
         select b.id, 'qed-verify test', now(), now(), 'fail', '{}', repeat('c', 64), 'project', 'private'
         from builds b where b.commit like '52de24d4%'",
    )
    .execute(&db.pool)
    .await
    .expect("private run");
    let want: Vec<String> = sqlx::query_scalar(
        "select v.id::text from verifications v join builds b on b.id = v.build_id
         where b.commit like '52de24d4%' and v.visibility = 'public'
         order by v.finished_at desc, v.id desc",
    )
    .fetch_all(&db.pool)
    .await
    .expect("run ids");
    assert_eq!(want.len(), 47);
    let base = "/api/v1/projects/qed-dev-native/builds/52de24d4";
    let first = json(&get(&a, base).await);
    let mut got = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    loop {
        let path = match &cursor {
            Some(c) => format!("{base}?runs_cursor={c}"),
            None => base.to_string(),
        };
        let r = get(&a, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        let v = json(&r);
        // Every page keeps the newest run's status and the count of every run.
        assert_eq!(v["result"], first["result"]);
        assert_eq!(v["checked_at"], first["checked_at"]);
        assert_eq!(v["runs"]["total"], 47);
        let items = v["runs"]["items"].as_array().expect("runs");
        got.extend(
            items
                .iter()
                .map(|x| x["verification"]["id"].as_str().unwrap_or("").to_string()),
        );
        pages += 1;
        match v["runs"]["next_cursor"].as_str() {
            Some(c) => {
                assert_eq!(items.len(), 20);
                cursor = Some(c.to_string());
            }
            None => break,
        }
    }
    assert_eq!(pages, 3);
    assert_eq!(got, want);
    // MCP pages the same way.
    let next = first["runs"]["next_cursor"].as_str().expect("cursor");
    let mcp = tool(
        &a,
        "get_build",
        json!({"project": "qed-dev-native", "commit": "52de24d4", "runs_cursor": next}),
    )
    .await;
    assert_ne!(mcp["isError"], true, "{mcp}");
    let rest = json(&get(&a, &format!("{base}?runs_cursor={next}")).await);
    assert_eq!(mcp["structuredContent"]["runs"], rest["runs"]);
    // A cursor of the theorems does not page the runs.
    let wrong = first["theorems"]["next_cursor"]
        .as_str()
        .map(String::from)
        .unwrap_or_else(|| name_cursor("A"));
    let r = get(&a, &format!("{base}?runs_cursor={wrong}")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    db.drop().await;
}

/// Digits that fit several commits, or a commit built with several toolchains, name no build: the
/// answer lists the choices and never picks the newest (review round 1, R1-2).
#[tokio::test]
async fn several_builds_are_named_never_chosen() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let twin = format!("fc4f59e5{}", "f".repeat(32));
    sqlx::query(
        "insert into builds (project_id, commit, toolchain, visibility)
         select id, $1, 'leanprover/lean4:v4.36.0', 'public' from projects where slug = 'mathlib'",
    )
    .bind(&twin)
    .execute(&db.pool)
    .await
    .expect("a second build whose commit starts the same");
    for prefix in ["fc4f59e", "fc4f59e5", "FC4F59E5"] {
        let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{prefix}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{prefix}: {}", r.body);
        let e = &json(&r)["error"];
        assert_eq!(
            e["message"],
            format!(
                "{} fits 2 commits of mathlib; QED does not choose one.",
                prefix.to_lowercase()
            )
        );
        assert_eq!(e["did_you_mean"], json!([twin, NEWEST]));
        assert!(
            e["next"]
                .as_str()
                .unwrap_or("")
                .starts_with("Give more digits"),
            "{e}"
        );
    }
    let mcp = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": "fc4f59e"}),
    )
    .await;
    assert_eq!(mcp["isError"], true);
    assert!(
        mcp["structuredContent"]["error"]["next"]
            .as_str()
            .unwrap_or("")
            .starts_with("Call get_build with more digits"),
        "{mcp}"
    );
    // More digits, or the full commit, name one build.
    let r = get(&a, "/api/v1/projects/mathlib/builds/fc4f59e57").await;
    assert_eq!(json(&r)["commit"], NEWEST);
    let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{NEWEST}")).await;
    assert_eq!(json(&r)["theorems"]["total"], 385);
    // The page lets the reader choose, and says what tells the builds apart (review round 2,
    // R2-4): its toolchain, the day QED recorded it and its newest run, before the general links.
    let r = a.get("/p/mathlib/b/fc4f59e").await;
    assert_eq!(r.status, StatusCode::MULTIPLE_CHOICES);
    assert!(
        r.body.contains("fc4f59e fits 2 commits of Mathlib"),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains(&format!("href=\"/p/mathlib/b/{twin}?toolchain={V436}\"")),
        "{}",
        r.body
    );
    let newest = format!("href=\"/p/mathlib/b/{NEWEST}?toolchain={V436}\"");
    assert!(r.body.contains(&newest));
    // Each link names its toolchain, so that two builds of one commit never read alike (review
    // round 3, R3-3).
    assert!(
        r.body
            .contains(&format!("Mathlib at {NEWEST} with Lean 4.36.0</a>")),
        "{}",
        r.body
    );
    assert!(r.body.contains("Recorded "), "{}", r.body);
    assert!(
        r.body.contains("its newest run: passed on 1 Dec 2026"),
        "{}",
        r.body
    );
    assert!(r.body.contains("no public run yet"), "{}", r.body);
    let elsewhere = r.body.find("Elsewhere on QED").expect("general links");
    assert!(r.body.find(&newest).is_some_and(|i| i < elsewhere));

    // One commit built with two toolchains: two builds, and QED does not choose either.
    sqlx::query(
        "insert into builds (project_id, commit, toolchain, visibility)
         select id, $1, 'leanprover/lean4:v4.99.0', 'public' from projects where slug = 'mathlib'",
    )
    .bind(NEWEST)
    .execute(&db.pool)
    .await
    .expect("a second toolchain");
    let r = get(&a, &format!("/api/v1/projects/mathlib/builds/{NEWEST}")).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    let e = &json(&r)["error"];
    // Each build with its newest run, and an example that is not the newest build by default but
    // the one whose newest run passed (review round 3, R3-1).
    assert_eq!(
        e["message"],
        format!(
            "QED built mathlib at {NEWEST} with 2 toolchains: leanprover/lean4:v4.99.0 (no public run) and leanprover/lean4:v4.36.0 (newest run: pass on 2026-12-01). QED does not choose one."
        )
    );
    assert_eq!(
        e["next"],
        format!(
            "Name one with toolchain. The build whose newest run passed is GET /api/v1/projects/mathlib/builds/{NEWEST}?toolchain={V436}."
        )
    );
    let mcp = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": NEWEST}),
    )
    .await;
    assert_eq!(
        mcp["structuredContent"]["error"]["next"],
        "Call get_build with toolchain. The build whose newest run passed is toolchain \"leanprover/lean4:v4.36.0\"."
    );
    // The page's 404 for a toolchain no build of the digits has says whose builds it lists
    // (R3-4): here the digits fit two commits.
    let r = a.get("/p/mathlib/b/fc4f59e?toolchain=v9").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body
            .contains("These are the builds of the commits that start with it."),
        "{}",
        r.body
    );
    let r = a.get(&format!("/p/mathlib/b/{NEWEST}?toolchain=v9")).await;
    assert!(
        r.body.contains("These are the builds of that commit."),
        "{}",
        r.body
    );
    assert_eq!(
        e["did_you_mean"],
        json!(["leanprover/lean4:v4.99.0", "leanprover/lean4:v4.36.0"])
    );
    for toolchain in ["leanprover/lean4:v4.36.0", "v4.36.0"] {
        let path = format!(
            "/api/v1/projects/mathlib/builds/fc4f59e57?toolchain={}",
            toolchain.replace('/', "%2F").replace(':', "%3A")
        );
        let r = get(&a, &path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        let b = json(&r);
        assert_eq!(b["toolchain"], "leanprover/lean4:v4.36.0");
        assert_eq!(b["theorems"]["total"], 385);
        // Its addresses name the toolchain, so that they name this build.
        assert!(
            b["api_url"]
                .as_str()
                .unwrap_or("")
                .ends_with("?toolchain=leanprover%2Flean4%3Av4.36.0"),
            "{}",
            b["api_url"]
        );
        let next = b["theorems"]["next_cursor"].as_str().expect("cursor");
        let r = get(&a, &format!("{path}&cursor={next}")).await;
        assert_eq!(r.status, StatusCode::OK);
    }
    let r = get(
        &a,
        &format!("/api/v1/projects/mathlib/builds/{NEWEST}?toolchain=v9"),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    let e = &json(&r)["error"];
    assert_eq!(
        e["message"],
        format!("QED has not built mathlib at {NEWEST} with the toolchain v9.")
    );
    assert_eq!(
        e["did_you_mean"],
        json!(["leanprover/lean4:v4.99.0", "leanprover/lean4:v4.36.0"])
    );
    let mcp = tool(
        &a,
        "get_build",
        json!({"project": "mathlib", "commit": NEWEST, "toolchain": "v4.36.0", "limit": 1}),
    )
    .await;
    assert_eq!(mcp["structuredContent"]["theorems"]["total"], 385, "{mcp}");
    let r = a.get(&format!("/p/mathlib/b/{NEWEST}")).await;
    assert_eq!(r.status, StatusCode::MULTIPLE_CHOICES);
    assert!(
        r.body.contains("?toolchain=leanprover%2Flean4%3Av4.36.0"),
        "{}",
        r.body
    );
    let r = a
        .get(&format!("/p/mathlib/b/{NEWEST}?toolchain=v4.36.0"))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // A commit QED has not built names the newest builds, each commit once.
    let r = get(&a, "/api/v1/projects/mathlib/builds/0123456").await;
    let suggested = json(&r)["error"]["did_you_mean"].clone();
    let commits: Vec<&str> = suggested
        .as_array()
        .expect("did_you_mean")
        .iter()
        .filter_map(|c| c.as_str())
        .collect();
    let distinct: BTreeSet<&str> = commits.iter().copied().collect();
    assert_eq!(commits.len(), distinct.len(), "{suggested}");
    assert_eq!(commits.len(), 3, "{suggested}");
    db.drop().await;
}

/// Each run names the environment it used; the build's own is its first run's (review round 1,
/// R1-4). The declarations come from the count the run's attestation states (R1-6).
#[tokio::test]
async fn each_run_names_its_environment_and_its_declarations() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let first: String = sqlx::query_scalar("select environment_id from builds where commit = $1")
        .bind(NEWEST)
        .fetch_one(&db.pool)
        .await
        .expect("environment");
    sqlx::query(
        "insert into environments (id, toolchain, packages, image_digest, kernels)
         select 'v4.36.0-later', toolchain, packages, 'sha256:' || repeat('e', 64), kernels
         from environments where id = $1",
    )
    .bind(&first)
    .execute(&db.pool)
    .await
    .expect("a later environment");
    sqlx::query(
        "insert into verifications (build_id, environment_id, verifier_version, started_at, finished_at,
                                    result, kernels, stats, attestation, attestation_sha256, kind, visibility)
         select b.id, 'v4.36.0-later', 'qed-verify later', now(), now(), 'pass', '[]',
                '{\"declarations\": 999}', '{}', repeat('d', 64), 'project', 'public'
         from builds b where b.commit = $1",
    )
    .bind(NEWEST)
    .execute(&db.pool)
    .await
    .expect("a re-verification in the later environment");
    let b = json(&get(&a, &format!("/api/v1/projects/mathlib/builds/{NEWEST}")).await);
    let runs = b["runs"]["items"].as_array().expect("runs");
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0]["environment"], "v4.36.0-later");
    assert_eq!(runs[0]["verifier"], "qed-verify later");
    assert_eq!(runs[1]["environment"], first);
    assert_eq!(b["environment"]["id"], first);
    assert_eq!(b["checked_at"], runs[0]["finished_at"]);
    // The count the attestation states, the same over the build and the run.
    assert_eq!(runs[0]["declarations"], 999);
    let id = runs[0]["verification"]["id"].as_str().expect("id");
    let v = json(
        &get(
            &a,
            &format!("/api/v1/verifications/{id}?fields=declarations"),
        )
        .await,
    );
    assert_eq!(v["declarations"], 999);
    // The seeded run states as many as it recorded.
    assert_eq!(runs[1]["declarations"], 385);
    // The docs say what the build's environment is.
    let api = include_str!("../../../docs/api.md");
    assert!(api.contains("environment QED recorded with the build's first run"));
    db.drop().await;
}

/// A cursor QED gave out is taken back, whatever the length of the name it ends at (review
/// round 1, R1-5); the MCP commit schema states the pattern REST publishes, and a REST refusal names
/// the project it was asked about (R1-7).
#[tokio::test]
async fn long_names_and_commit_inputs_answer_what_works() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // Postgres compresses a long name before it indexes it, so a name of 9,000 bytes is listed,
    // and the cursor after it works (review round 2, R2-2).
    let long = "M".repeat(9_000);
    sqlx::query(
        "insert into theorems (project_id, name, slug, fields, latest_declaration_id,
                               latest_verification_id, status, first_verified_at, last_verified_at)
         select t.project_id, $1, 'mathlib/' || $1, t.fields, t.latest_declaration_id,
                t.latest_verification_id, 'verified', now(), now()
         from theorems t where t.slug = 'mathlib/Nat.exists_infinite_primes'",
    )
    .bind(&long)
    .execute(&db.pool)
    .await
    .expect("a long name");
    let base = format!("/api/v1/projects/mathlib/builds/{NEWEST}?limit=1&fields=name");
    let r = get(&a, &format!("{base}&cursor={}", name_cursor("L~"))).await;
    let v = json(&r);
    assert_eq!(v["theorems"]["items"][0]["name"], long);
    let next = v["theorems"]["next_cursor"].as_str().expect("cursor");
    let r = get(&a, &format!("{base}&cursor={next}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(
        json(&r)["theorems"]["items"][0]["name"]
            .as_str()
            .unwrap_or("")
            > long.as_str()
    );
    // A cursor holding a NUL names nothing QED gave out.
    let r = get(&a, &format!("{base}&cursor={}", name_cursor("A\0"))).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    let r = get(&a, "/api/v1/projects/MATHLIB/builds/main").await;
    let e = &json(&r)["error"];
    assert!(
        e["next"]
            .as_str()
            .unwrap_or("")
            .contains("GET /api/v1/projects/mathlib names the newest build"),
        "{e}"
    );
    let tools = qed_web::mcp::tools();
    let schema = tools
        .iter()
        .find(|t| t.name == "get_build")
        .map(|t| Value::Object((*t.input_schema).clone()))
        .expect("get_build");
    assert_eq!(
        schema["properties"]["commit"]["pattern"],
        "^[0-9a-fA-F]{7,64}$"
    );
    db.drop().await;
}

/// Every link QED makes to a build names its toolchain, so none lands on the choice page when a
/// commit is built with a second toolchain: the project page's rows, a run's subject, a
/// project-version DOI and the addresses in an answer (review round 2, R2-1). A DOI keeps the build
/// it was reserved for (ADR 0002). The page's 404 for a toolchain the commit was not built with
/// names the builds it has (R2-3), and a NUL in a page input is no server error (R2-6).
#[tokio::test]
async fn every_link_qed_makes_to_a_build_names_its_toolchain() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // An address given out while the commit has one build.
    let before = json(&get(&a, "/api/v1/projects/mathlib/builds/fc4f59e5").await);
    let page_before = before["url"]
        .as_str()
        .expect("url")
        .replace("https://qed.so", "");
    let api_before = before["api_url"]
        .as_str()
        .expect("api_url")
        .replace("https://qed.so", "");
    let run_436: String = sqlx::query_scalar(
        "select v.id::text from verifications v join builds b on b.id = v.build_id where b.commit = $1",
    )
    .bind(NEWEST)
    .fetch_one(&db.pool)
    .await
    .expect("the run");
    let doi = "10.82995/qed.2612.b01d5";
    sqlx::query(
        "insert into dois (id, doi, entry_kind, entry_id, subject, state, next_attempt_at,
                           reserved_at, registered_at, updated_at)
         select gen_random_uuid(), $1, 'project_version', id, $2, 'registered', now(), now(), now(), now()
         from projects where slug = 'mathlib'",
    )
    .bind(doi)
    .bind(NEWEST)
    .execute(&db.pool)
    .await
    .expect("a project-version DOI");
    // A second build of the same commit with Lean 4.99.0, newer, with a passing run of its own.
    let run_499: String = sqlx::query_scalar(
        "with b as (insert into builds (project_id, commit, toolchain, visibility)
                    select id, $1, 'leanprover/lean4:v4.99.0', 'public' from projects where slug = 'mathlib'
                    returning id)
         insert into verifications (build_id, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256, kind, runner, visibility)
         select b.id, 'qed-verify test', now(), now(), 'pass', '{}', repeat('9', 64), 'project', 'qed', 'public'
         from b returning id::text",
    )
    .bind(NEWEST)
    .fetch_one(&db.pool)
    .await
    .expect("a second toolchain");
    let v499 = "leanprover%2Flean4%3Av4.99.0";
    // The commit alone is a choice now.
    let r = a.get(&format!("/p/mathlib/b/{NEWEST}")).await;
    assert_eq!(r.status, StatusCode::MULTIPLE_CHOICES);

    // The project page's rows: one per build, each to that build's page.
    let project = a.get("/p/mathlib").await.body;
    let rows: Vec<String> = links(&project, "/p/mathlib/b/").into_iter().collect();
    assert_eq!(
        rows,
        [
            format!("/p/mathlib/b/{OLDER}?toolchain=leanprover%2Flean4%3Av4.33.1"),
            format!("/p/mathlib/b/{NEWEST}?toolchain={V436}"),
            format!("/p/mathlib/b/{NEWEST}?toolchain={v499}"),
        ]
    );
    for row in &rows {
        let r = a.get(row).await;
        assert_eq!(r.status, StatusCode::OK, "{row}");
    }
    // The project page's link text names the toolchain for a screen reader (R3-3).
    assert!(project.contains("<span class=\"sr-only\"> with Lean 4.99.0</span>"));
    // A run's subject: its own build, on the page and in the run's record, which names the
    // toolchain so that an agent reads the build directly (R3-2). Each build page's title and
    // heading name its toolchain (R3-3).
    for (run, toolchain, version) in [(&run_436, V436, "v4.36.0"), (&run_499, v499, "v4.99.0")] {
        let page = a.get(&format!("/v/{run}")).await.body;
        let subject = format!("/p/mathlib/b/{NEWEST}?toolchain={toolchain}");
        assert!(page.contains(&format!("href=\"{subject}\"")), "{run}");
        let r = a.get(&subject).await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.body.contains(&format!("leanprover/lean4:{version}")));
        let lean = format!("Lean {}", &version[1..]);
        assert!(
            r.body
                .contains(&format!("<title>Mathlib at fc4f59e577fe with {lean}")),
            "{}",
            r.body
        );
        assert!(
            r.body.contains(&format!("{NEWEST} with {lean}</h1>")),
            "{}",
            r.body
        );
        let record = json(&get(&a, &format!("/api/v1/verifications/{run}?fields=subject")).await);
        let subject = &record["subject"];
        assert_eq!(subject["toolchain"], format!("leanprover/lean4:{version}"));
        let b = tool(
            &a,
            "get_build",
            json!({"project": subject["project"], "commit": subject["commit"],
                   "toolchain": subject["toolchain"], "limit": 1}),
        )
        .await;
        assert_ne!(b["isError"], true, "{b}");
        assert_eq!(
            b["structuredContent"]["runs"]["items"][0]["verification"]["id"],
            json!(run)
        );
    }
    // The DOI keeps the build it was reserved for: the first with a passing run, not the newest.
    let r = a.get(&format!("/doi/{doi}")).await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(
        r.headers.get("location").and_then(|l| l.to_str().ok()),
        Some(format!("/p/mathlib/b/{NEWEST}?toolchain={V436}").as_str())
    );
    // The addresses given out before still name the same build.
    let r = a.get(&page_before).await;
    assert_eq!(r.status, StatusCode::OK, "{page_before}");
    let after = json(&get(&a, &api_before).await);
    assert_eq!(after["toolchain"], "leanprover/lean4:v4.36.0");
    assert_eq!(after["url"], before["url"]);
    assert_eq!(after["theorems"]["total"], 385);

    // A toolchain the commit was not built with: the page says so and names the builds it has.
    let r = a.get(&format!("/p/mathlib/b/{NEWEST}?toolchain=v9")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body.contains(&format!(
            "QED has not built Mathlib at {NEWEST} with the toolchain v9"
        )),
        "{}",
        r.body
    );
    assert!(
        r.body
            .contains(&format!("href=\"/p/mathlib/b/{NEWEST}?toolchain={V436}\""))
    );
    assert!(
        r.body
            .contains(&format!("href=\"/p/mathlib/b/{NEWEST}?toolchain={v499}\""))
    );

    // A NUL in a page input is read as nothing QED holds, never as a server error.
    for (path, status) in [
        (
            format!("/p/mathlib/b/{OLDER}?toolchain=%00"),
            StatusCode::OK,
        ),
        ("/p/mathlib/b/%00".to_string(), StatusCode::NOT_FOUND),
        ("/p/mathlib/b/0df444a%00".to_string(), StatusCode::NOT_FOUND),
        ("/p/mathlib?ns=%00".to_string(), StatusCode::OK),
    ] {
        let r = a.get(&path).await;
        assert_eq!(r.status, status, "{path}");
    }
    // docs/web.md names the address and what it answers.
    let web = include_str!("../../../docs/web.md");
    assert!(web.contains("`?toolchain=`"));
    db.drop().await;
}
