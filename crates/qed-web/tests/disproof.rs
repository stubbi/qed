//! A disproof is never shown as a proof of the statement it refutes, on any surface; and kernel
//! counts count only the kernels that decide. Needs `DATABASE_URL`.

mod common;

use axum::http::StatusCode;
use common::*;

async fn mcp_call(a: &App, method: &str, params: serde_json::Value) -> serde_json::Value {
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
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
    serde_json::from_str(&r.body).expect("json")
}

#[tokio::test]
async fn a_disproof_says_so_everywhere_and_advisory_kernels_do_not_count() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    // A listed theorem becomes a pair's disproof, recorded as the engine records one, with the
    // kernels of a v4.33.1 run: two counted, five advisory.
    let (slug, project, name): (String, String, String) = sqlx::query_as(
        "select t.slug, p.slug, t.name from theorems t join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and t.name ~ '^[A-Za-z0-9_.]+$'
         order by t.first_verified_at desc limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update theorems set kind = 'pair', polarity = 'disproof', first_verified_at = now(), last_verified_at = now()
         where slug = $1",
    )
    .bind(&slug)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "update declarations d set name = 'Cat.disproof', type_text = '¬∀ (n : Nat), n = 0', kernels = '{}'::jsonb
         from theorems t where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(&slug)
    .execute(&pool)
    .await
    .unwrap();
    let kernels = serde_json::json!([
        {"name": "kernel:lean-4.33.1", "verdict": "ok", "counts": true},
        {"name": "kernel:lean4lean-4.33.1", "verdict": "ok", "counts": true},
        {"name": "kernel:lean-default-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:lean-paranoid-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:nanoda-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:con-leche-4.36", "verdict": "ok", "counts": false},
        {"name": "kernel:con-ron-4.36", "verdict": "ok", "counts": false}
    ]);
    sqlx::query(
        "update verifications v set kernels = $2 from theorems t where t.slug = $1 and v.id = t.latest_verification_id",
    )
    .bind(&slug)
    .bind(&kernels)
    .execute(&pool)
    .await
    .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let label = format!("Disproof of {name}");
    let tpath = format!("/t/{project}/{}", qed_web::util::seg(&name));

    // The page.
    let page = a.get(&tpath).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("Disproof verified by QED"), "lead");
    assert!(page.body.contains(&format!("<title>{label} · ")), "title");
    assert!(page.body.contains("theorem Cat.disproof"), "statement");
    assert!(page.body.contains("¬∀ (n : Nat), n = 0"), "statement");
    assert!(
        !page.body.contains("<b>Verified by QED</b>"),
        "never verified under the refuted name"
    );
    assert!(
        page.body
            .contains("2 of 2 counted kernels accepted; 5 advisory kernels also ran"),
        "verdict line counts counted kernels, and every advisory kernel that ran"
    );
    assert!(
        page.body.contains("<b>Lean default 4.36</b>"),
        "v4.36's Lean kernel has its own verdict on the page"
    );
    // SEO3-8: the namespace shown is the disproof's own, `Cat`, not the refuted name's.
    assert!(page.body.contains("?ns=Cat\""), "the disproof's namespace");
    if let Some((ns, _)) = name.rsplit_once('.') {
        assert!(
            !page
                .body
                .contains(&format!("namespace <a href=\"/p/{project}?ns={ns}\"")),
            "the refuted name's namespace"
        );
    }
    assert!(page.body.contains("class=\"k acc adv\""), "advisory marks");

    // The API and MCP.
    let api = format!("/api/v1/theorems/{project}/{}", qed_web::util::seg(&name));
    let r = a.req("GET", &api, &[], None).await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(v["polarity"], "disproof", "{v}");
    assert!(
        v["statement"]
            .as_str()
            .is_some_and(|s| s.starts_with("theorem Cat.disproof : ¬")),
        "{v}"
    );
    assert!(v["note"].as_str().is_some_and(|n| n.contains("disproof")));
    assert_eq!(
        (
            &v["kernels_accepted"],
            &v["kernels"],
            &v["kernels_advisory"]
        ),
        (
            &serde_json::json!(2),
            &serde_json::json!(2),
            &serde_json::json!(5)
        ),
        "{v}"
    );
    let names: Vec<&str> = v["kernel_verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["name"].as_str().unwrap())
        .collect();
    assert_eq!(names.len(), 7, "one verdict per kernel that ran: {names:?}");
    assert!(names.contains(&"Lean default 4.36"), "{names:?}");
    let counted: Vec<bool> = v["kernel_verdicts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|k| k["counts"].as_bool().unwrap())
        .collect();
    assert_eq!(counted.iter().filter(|c| **c).count(), 2, "{v}");
    let runs = v["runs"].as_array().unwrap();
    assert!(!runs.is_empty());
    let run_counted = runs[0]["kernels"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|k| k["counts"] == true)
        .count();
    assert_eq!(run_counted, 2, "runs agree with kernel_verdicts");
    let list = a
        .req(
            "GET",
            &format!("/api/v1/theorems?project={project}&limit=100"),
            &[],
            None,
        )
        .await;
    let l: serde_json::Value = serde_json::from_str(&list.body).expect("json");
    let item = l["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["name"] == name.as_str())
        .expect("listed");
    assert_eq!(item["polarity"], "disproof");
    assert_eq!(item["kernels"], 2);
    // SEO2-1, SEO2-3, AGT2-2: every surface says "disproof", with the status and the date.
    let summary = item["summary"].as_str().expect("summary");
    assert!(
        summary.starts_with(&format!("QED verified a disproof of {name} on ")),
        "{summary}"
    );
    assert_eq!(v["summary"], item["summary"], "record and item agree");
    assert!(
        page.body
            .contains("alt=\"Disproof verified by QED\" height=\"20\""),
        "the badge image says what the badge says"
    );
    assert!(
        !page.body.contains("alt=\"QED: verified\""),
        "never verified under the refuted name"
    );
    assert!(
        page.body
            .contains("<dt>Status</dt><dd>Disproof verified</dd>"),
        "rail status"
    );
    let pmd = a.get(&format!("/p/{project}.md")).await;
    let line = pmd
        .body
        .lines()
        .find(|l| l.contains(&format!("/{})", qed_web::util::seg(&name))))
        .unwrap_or_else(|| panic!("{}", pmd.body));
    assert!(line.starts_with(&format!("- [{label}](")), "{line}");
    assert!(line.contains(summary), "{line}");
    let res = mcp_call(&a, "resources/list", serde_json::json!({})).await;
    let resource = res["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == name.as_str())
        .expect("resource");
    assert!(
        resource["description"]
            .as_str()
            .is_some_and(|d| d.starts_with(summary)),
        "{resource}"
    );
    let tools = mcp_call(&a, "tools/list", serde_json::json!({})).await;
    for tool in ["search_theorems", "get_theorem", "find_statement"] {
        let t = tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == tool)
            .expect("tool");
        let d = t["description"].as_str().unwrap();
        assert!(
            d.contains("disproof") || d.contains("disproved"),
            "{tool}: {d}"
        );
    }
    let init = mcp_call(&a, "initialize", serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}})).await;
    assert!(
        init["result"]["instructions"]
            .as_str()
            .is_some_and(|i| i.contains("polarity disproof")),
        "{init}"
    );
    // The guides agents read explain polarity and never report a disproof as verified.
    for (doc, text) in [
        (
            "skill/qed/SKILL.md",
            include_str!("../../../skill/qed/SKILL.md"),
        ),
        ("docs/api.md", include_str!("../../../docs/api.md")),
        ("docs/mcp.md", include_str!("../../../docs/mcp.md")),
    ] {
        assert!(text.contains("`polarity`"), "{doc} explains polarity");
        assert!(
            text.contains("a disproof of"),
            "{doc} says how to report a disproof"
        );
    }
    assert!(
        include_str!("../../../skill/qed/SKILL.md").contains("> QED verified a disproof of"),
        "the skill's report template has a disproof"
    );
    // A conditional theorem's summary names its axioms wherever it is listed.
    let cond = a
        .req(
            "GET",
            "/api/v1/theorems?status=conditional&limit=1",
            &[],
            None,
        )
        .await;
    let c: serde_json::Value = serde_json::from_str(&cond.body).expect("json");
    let ci = &c["items"][0];
    let axioms: Vec<String> = ci["nonstandard_axioms"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x.as_str().unwrap().to_string())
        .collect();
    assert!(
        ci["summary"]
            .as_str()
            .is_some_and(|s| s.contains(&format!("conditional on {}", axioms.join(", ")))),
        "{ci}"
    );
    let cmd = a
        .get(&format!("/p/{}.md", ci["project"].as_str().unwrap()))
        .await;
    assert!(
        cmd.body
            .contains(&format!("conditional on {}", axioms.join(", "))),
        "{}",
        cmd.body
    );

    // Badge, feed, markdown, export.
    let badge = a
        .get(&format!(
            "/badge/{project}/{}.svg",
            qed_web::util::seg(&name)
        ))
        .await;
    assert!(badge.body.contains("QED: disproved"), "{}", badge.body);
    let feed = a.get("/feed.xml").await;
    assert!(
        feed.body.contains(&format!("<title>{label} (")),
        "feed title"
    );
    let md = a.get("/index.md").await;
    assert!(md.body.contains(&format!("[{label}]")), "index.md");
    let export = a.get("/data/theorems.jsonl").await;
    let line = export
        .body
        .lines()
        .find(|l| l.contains(&format!("\"slug\":\"{slug}\"")))
        .expect("exported");
    assert!(line.contains("\"polarity\":\"disproof\""), "{line}");
    let mdpage = a.get(&format!("{tpath}.md")).await;
    assert!(
        mdpage.body.starts_with(&format!("# {label}")),
        "{}",
        mdpage.body
    );
    assert!(
        mdpage
            .body
            .contains("Status: verified disproof. The statement below is the negation"),
        "{}",
        mdpage.body
    );
    db.drop().await;
}

/// SEO3-3: a list of related theorems names a disproof as one, with its status and date, and a
/// pair is not related to every other pair because all solutions share one module.
#[tokio::test]
async fn related_lists_name_a_disproof_with_its_status_and_date() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    // Two listed theorems of one module: the second becomes a pair's disproof.
    let module: String = sqlx::query_scalar(
        "select d.module from theorems t join declarations d on d.id = t.latest_declaration_id
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null and d.module is not null
         group by d.module having count(*) >= 2 order by count(*) desc, d.module limit 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    let pairs: Vec<(String, String, String)> = sqlx::query_as(
        "select t.slug, p.slug, t.name from theorems t join projects p on p.id = t.project_id
         join declarations d on d.id = t.latest_declaration_id
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null and d.module = $1
         order by t.name limit 2",
    )
    .bind(&module)
    .fetch_all(&pool)
    .await
    .unwrap();
    let (a, b) = (&pairs[0], &pairs[1]);
    sqlx::query(
        "update theorems set kind = 'pair', polarity = 'disproof',
                first_verified_at = '2026-12-02T10:00:00Z', last_verified_at = '2026-12-02T10:00:00Z'
         where slug = $1",
    )
    .bind(&b.0)
    .execute(&pool)
    .await
    .unwrap();
    // Two more pairs in different namespaces, whose solutions are compiled as the same module, as
    // every pair's is.
    let others: Vec<(String, String, String)> = sqlx::query_as(
        "select distinct on (split_part(t.name, '.', 1)) t.slug, p.slug, t.name
         from theorems t join projects p on p.id = t.project_id
         join declarations d on d.id = t.latest_declaration_id
         where t.status = 'verified' and t.visibility = 'public' and t.polarity is null
           and d.module is distinct from $1 and t.name ~ '^[A-Za-z0-9_]+[.][A-Za-z0-9_.]+$'
         order by split_part(t.name, '.', 1), t.name limit 2",
    )
    .bind(&module)
    .fetch_all(&pool)
    .await
    .unwrap();
    for (slug, _, _) in &others {
        sqlx::query("update theorems set kind = 'pair', polarity = 'proof' where slug = $1")
            .bind(slug)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "update declarations d set module = 'QedSubmission' from theorems t
             where t.slug = $1 and d.id = t.latest_declaration_id",
        )
        .bind(slug)
        .execute(&pool)
        .await
        .unwrap();
    }
    let app = app_seeded(&pool, |_| {}).await;
    let page = app
        .get(&format!("/t/{}/{}", a.1, qed_web::util::seg(&a.2)))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let related = page
        .body
        .split("aria-labelledby=\"h-related\"")
        .nth(1)
        .and_then(|s| s.split("</section>").next())
        .expect("a related list");
    let b_html = b.2.replace('.', ".<wbr>").replace('_', "_<wbr>");
    let item = related
        .split("<li>")
        .find(|li| li.contains(&b_html))
        .unwrap_or_else(|| panic!("{} is related to {}: {related}", b.2, a.2));
    assert!(item.contains(&format!("Disproof of {b_html}")), "{item}");
    assert!(item.contains("Disproof verified"), "{item}");
    assert!(item.contains("<time datetime=\"2026-12-02"), "{item}");
    for li in related.split("<li>").skip(1) {
        assert!(
            li.contains("<time datetime="),
            "every item has its date: {li}"
        );
        assert!(li.contains("erified"), "every item has its status: {li}");
    }
    let page = app
        .get(&format!(
            "/t/{}/{}",
            others[0].1,
            qed_web::util::seg(&others[0].2)
        ))
        .await;
    assert_eq!(page.status, StatusCode::OK);
    let other_html = others[1].2.replace('.', ".<wbr>").replace('_', "_<wbr>");
    assert!(
        !page.body.contains(&format!(">{other_html}</a>")),
        "a pair is not related to another pair by their shared module"
    );
    db.drop().await;
}
