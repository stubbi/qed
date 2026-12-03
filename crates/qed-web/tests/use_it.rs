//! "Use it" on a theorem page and `use` in its record: the `require` entry for lakefile.toml and
//! lakefile.lean, pinned to the verified commit, the import, the `#check` and the `lean-toolchain`
//! line, the same on the page, in its markdown copy, over REST and over MCP. The package name is
//! untrusted text the run recorded: a record without one, or with one QED does not accept, gets no
//! `require` entry. Needs `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};

const SLUG: &str = "mathlib/Nat.exists_infinite_primes";

/// The text of the `<pre>` with this id, as a reader copies it.
fn block(html: &str, id: &str) -> Option<String> {
    let open = format!("id=\"{id}\">");
    let start = html.find(&open)? + open.len();
    let end = html[start..].find("</pre>")? + start;
    Some(unescape(&html[start..end]))
}

async fn record(a: &App, slug: &str) -> Value {
    let r = a.get(&format!("/api/v1/theorems/{slug}")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    serde_json::from_str(&r.body).expect("json")
}

async fn mcp_record(a: &App, project: &str, name: &str) -> Value {
    let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "get_theorem", "arguments": {"project": project, "name": name}}});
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
    let v: Value = serde_json::from_str(&r.body).expect("json-rpc");
    v["result"]["structuredContent"].clone()
}

/// Set the package name the theorem's run recorded, or remove it with `None`.
async fn set_package(db: &Db, slug: &str, package: Option<Value>) {
    let outputs = match package {
        Some(_) => {
            "(v.attestation->'steps'->0->'outputs') || jsonb_build_object('lake_package', $2::jsonb)"
        }
        None => "(v.attestation->'steps'->0->'outputs') - 'lake_package'",
    };
    let sql = format!(
        "update verifications v set attestation = jsonb_set(v.attestation, '{{steps,0,outputs}}', {outputs})
         from theorems t where t.slug = $1 and v.id = t.latest_verification_id"
    );
    let mut q = sqlx::query(&sql).bind(slug);
    if let Some(p) = package {
        q = q.bind(p);
    }
    q.execute(&db.pool)
        .await
        .expect("update the run's fetch step");
}

#[tokio::test]
async fn a_listed_theorem_shows_how_to_use_it_everywhere() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (commit, module, toolchain): (String, String, String) = sqlx::query_as(
        "select b.commit, d.module, b.toolchain from theorems t
         join verifications v on v.id = t.latest_verification_id join builds b on b.id = v.build_id
         join declarations d on d.id = t.latest_declaration_id where t.slug = $1",
    )
    .bind(SLUG)
    .fetch_one(&db.pool)
    .await
    .expect("the seeded theorem");
    let toml = format!(
        "[[require]]\nname = \"mathlib\"\ngit = \"https://github.com/leanprover-community/mathlib4\"\nrev = \"{commit}\""
    );
    let lean = format!(
        "require mathlib from git\n  \"https://github.com/leanprover-community/mathlib4\" @ \"{commit}\""
    );
    let import = format!("import {module}");
    let check = "#check @Nat.exists_infinite_primes".to_string();

    let page = a.get(&format!("/t/{SLUG}")).await;
    assert_eq!(page.status, StatusCode::OK);
    let html = &page.body;
    for (id, want) in [
        ("use-toml", &toml),
        ("use-lean", &lean),
        ("use-import", &import),
        ("use-check", &check),
        ("use-toolchain", &toolchain),
    ] {
        assert_eq!(block(html, id).as_ref(), Some(want), "{id}");
        assert!(
            html.contains(&format!("data-copy=\"{id}\"")),
            "{id} has a copy button"
        );
        assert!(
            html.contains(&format!("tabindex=\"0\" id=\"{id}\"")),
            "{id} takes keyboard focus"
        );
    }
    assert!(html.contains("<code>lake update mathlib</code> fetches it."));
    let use_at = html.find("id=\"h-use\"").expect("a Use it section");
    assert!(use_at < html.find("id=\"h-check\"").expect("Check it yourself"));

    let u = &record(&a, SLUG).await["use"];
    assert_eq!(u["package"], "mathlib");
    assert_eq!(u["require_toml"], toml.as_str());
    assert_eq!(u["require_lean"], lean.as_str());
    assert_eq!(u["import"], import.as_str());
    assert_eq!(u["check"], check.as_str());
    assert_eq!(u["lean_toolchain"], toolchain.as_str());
    assert_eq!(u["library"], true);
    assert!(
        u["note"]
            .as_str()
            .unwrap_or("")
            .contains("`lake update mathlib`"),
        "{u}"
    );
    let (project, name) = SLUG.split_once('/').expect("slug");
    assert_eq!(
        &mcp_record(&a, project, name).await["use"],
        u,
        "MCP and REST agree"
    );

    let md = a.get(&format!("/t/{SLUG}.md")).await.body;
    for want in [
        "\n## Use it\n".to_string(),
        format!("```toml\n{toml}\n```"),
        format!("```lean\n{lean}\n```"),
        format!("```lean\n{import}\n{check}\n```"),
        format!("needs `{toolchain}`"),
    ] {
        assert!(md.contains(&want), "the markdown copy lacks {want:?}");
    }
    db.drop().await;
}

#[tokio::test]
async fn without_a_name_qed_accepts_there_is_no_require_entry() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // A run made before QED recorded package names.
    set_package(&db, SLUG, None).await;
    let html = a.get(&format!("/t/{SLUG}")).await.body;
    assert_eq!(block(&html, "use-toml"), None);
    assert_eq!(block(&html, "use-lean"), None);
    assert!(html.contains("has no package name for Mathlib"), "says why");
    assert!(html.contains("QED does not guess it"));
    for id in ["use-import", "use-check", "use-toolchain"] {
        assert!(block(&html, id).is_some(), "{id} is still shown");
    }
    let u = &record(&a, SLUG).await["use"];
    assert_eq!(
        (&u["package"], &u["require_toml"], &u["require_lean"]),
        (&Value::Null, &Value::Null, &Value::Null)
    );
    assert!(u["note"].as_str().unwrap_or("").contains("does not guess"));
    assert!(u["import"].is_string() && u["lean_toolchain"].is_string());
    let md = a.get(&format!("/t/{SLUG}.md")).await.body;
    assert!(md.contains("has no package name for Mathlib") && !md.contains("```toml"));

    // Names the run could not have recorded, written into the record: none reaches the page or
    // the API.
    for hostile in [
        json!("x\"><script>alert(1)</script>"),
        json!("a.b"),
        json!("x\"\nrev = \"main"),
        json!("ma thlib"),
        json!(""),
        json!(123),
    ] {
        set_package(&db, SLUG, Some(hostile.clone())).await;
        let html = a.get(&format!("/t/{SLUG}")).await.body;
        assert_eq!(block(&html, "use-toml"), None, "{hostile}");
        assert!(!html.contains("<script>alert"), "{hostile}");
        let u = &record(&a, SLUG).await["use"];
        assert_eq!(u["package"], Value::Null, "{hostile}");
        assert_eq!(u["require_toml"], Value::Null, "{hostile}");
    }

    // A name Lean reads only in «»: quoted in lakefile.lean, plain in lakefile.toml.
    set_package(&db, SLUG, Some(json!("lean4-example"))).await;
    let html = a.get(&format!("/t/{SLUG}")).await.body;
    let lean = block(&html, "use-lean").expect("a lakefile.lean entry");
    assert!(
        lean.starts_with("require «lean4-example» from git\n"),
        "{lean}"
    );
    let toml = block(&html, "use-toml").expect("a lakefile.toml entry");
    assert!(toml.contains("\nname = \"lean4-example\"\n"), "{toml}");
    assert!(
        unescape(&html).contains("<code>lake update '«lean4-example»'</code>"),
        "the update command is quoted for the shell"
    );
    db.drop().await;
}

#[tokio::test]
async fn pairs_projects_without_a_repository_and_unlisted_theorems() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // A project with no repository address: no require entry, and the page says why.
    let html = a
        .get("/t/qed-dev-examples/QedExamples.add_comm'")
        .await
        .body;
    assert!(html.contains("QED has no repository address for QED development examples"));
    assert_eq!(block(&html, "use-toml"), None);
    assert!(block(&html, "use-import").is_some());
    let u = &record(&a, "qed-dev-examples/QedExamples.add_comm'").await["use"];
    assert_eq!(u["require_toml"], Value::Null);
    assert!(
        u["note"]
            .as_str()
            .unwrap_or("")
            .contains("no repository address")
    );

    // A pair: its files are not a library; the block says so and links them.
    let pair: String = sqlx::query_scalar(
        "select t.slug from theorems t join verifications v on v.id = t.latest_verification_id
         where t.kind = 'pair' and t.status = 'verified' and v.candidate_id is not null
         order by t.slug limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a listed pair");
    let html = a.get(&format!("/t/{pair}")).await.body;
    let section = &html[html.find("id=\"h-use\"").expect("Use it")
        ..html.find("id=\"h-check\"").expect("Check it yourself")];
    assert!(section.contains("not a Lean library"), "{section}");
    assert!(
        section.contains("<a href="),
        "the files are linked: {section}"
    );
    assert!(!section.contains("[[require]]") && !section.contains("id=\"use-"));
    let u = &record(&a, &pair).await["use"];
    assert_eq!(u["library"], false);
    assert_eq!(
        (&u["require_toml"], &u["import"], &u["lean_toolchain"]),
        (&Value::Null, &Value::Null, &Value::Null)
    );

    // An unlisted theorem offers nothing to depend on.
    let unlisted: String = sqlx::query_scalar(
        "select slug from theorems where status not in ('verified', 'conditional') order by slug limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("an unlisted theorem");
    assert_eq!(record(&a, &unlisted).await["use"], Value::Null);
    db.drop().await;
}
