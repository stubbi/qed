//! The theorem page laid out like a repository page: tabs, the latest run on the statement, the
//! About sidebar, the Copy, Cite and Reproduce menus and the badge (design.md, Theorem page).

mod common;

use axum::http::StatusCode;
use common::*;

const DOC: &str =
    "**Alias** of the infinitude of primes.\n\n### Heading\nMore words about `Nat.Prime`.";

/// The page of `slug`, after its docstring is set to `doc` (or removed).
async fn with_doc(pool: &sqlx::PgPool, slug: &str, doc: Option<&str>) -> String {
    sqlx::query(
        "update declarations d set docstring = $2 from theorems t
         where t.slug = $1 and d.id = t.latest_declaration_id",
    )
    .bind(slug)
    .bind(doc)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("update theorems set title = $2 where slug = $1")
        .bind(slug)
        .bind(doc.and_then(|d| d.split("\n\n").next()))
        .execute(pool)
        .await
        .unwrap();
    theorem_page(pool, slug).await
}

/// The part of `body` between `from` and the next `to`.
fn between<'a>(body: &'a str, from: &str, to: &str) -> &'a str {
    body.split(from)
        .nth(1)
        .and_then(|s| s.split(to).next())
        .unwrap_or_else(|| panic!("no {from} in the page"))
}

#[tokio::test]
async fn the_theorem_page_reads_like_a_repository() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let slug = "mathlib/Nat.exists_infinite_primes";
    sqlx::query("update theorems set fields = array['mathematics'] where slug = $1")
        .bind(slug)
        .execute(&pool)
        .await
        .unwrap();
    let path = with_doc(&pool, slug, Some(DOC)).await;
    let a = app_seeded(&pool, |_| {}).await;
    let page = a.get(&path).await;
    assert_eq!(page.status, StatusCode::OK);
    check_head(&path, &page, true);
    let body = &page.body;

    // Tabs are links; the current one is marked.
    for (tab, label) in [
        ("", "Statement"),
        ("?tab=runs", "Runs"),
        ("?tab=uses", "Uses"),
        ("?tab=used-by", "Used by"),
        ("?tab=discussion", "Discussion"),
    ] {
        assert!(
            body.contains(&format!("<a href=\"{path}{tab}\"")),
            "tab {label}"
        );
    }
    assert!(body.contains(&format!(
        "<a href=\"{path}\" aria-current=\"page\">Statement</a>"
    )));
    let runs = a.get(&format!("{path}?tab=runs")).await;
    assert_eq!(runs.status, StatusCode::OK);
    check_head(&path, &runs, true);
    assert!(
        runs.body.contains(&format!(
            "<a href=\"{path}?tab=runs\" aria-current=\"page\">Runs"
        )),
        "the Runs tab is current"
    );
    assert!(!runs.body.contains("aria-current=\"page\">Statement"));
    // The Runs tab names each run by what it was.
    let rows = between(&runs.body, "<ol class=\"th-runs\">", "</ol>");
    assert!(rows.contains("First verification"), "{rows}");
    assert!(rows.matches("<li>").count() >= 2, "two runs: {rows}");

    // The latest run sits on the statement.
    let bar = between(body, "<p class=\"th-run\">", "</p>");
    assert!(bar.contains(" kernels accepted"), "{bar}");
    assert!(bar.contains("href=\"/runs/"), "{bar}");

    // The docstring is Markdown, rendered without its markers.
    assert!(body.contains("<strong>Alias</strong> of the infinitude of primes."));
    assert!(body.contains("<p><strong>Heading</strong></p>"));
    assert!(!body.contains("**Alias**") && !body.contains("### Heading"));
    let about = between(body, "<aside class=\"th-side\"", "</aside>");
    assert!(
        about.contains("Alias of the infinitude of primes."),
        "{about}"
    );

    // The About sidebar.
    assert!(about.contains("Verified <time"), "{about}");
    assert!(about.contains("Lean 4."), "{about}");
    assert!(about.contains("/explore?field=mathematics"), "{about}");
    assert!(about.contains("<h2 id=\"h-badge\">Badge</h2>"));
    assert!(about.contains("href=\"/connect#mcp\""));
    let main = between(body, "<main", "</main>");
    assert_eq!(
        main.matches("href=\"https://github.com").count(),
        1,
        "one external link"
    );
    assert!(body.contains("data-source>Source on GitHub</a>"));
    // No DOI is registered in the fixtures: the page shows none.
    assert!(!body.contains("h-doi") && !body.contains("doi.org"));

    // What moved off the page.
    for gone in [
        "Check it yourself",
        "<h2 id=\"h-kernels\">",
        "author's docstring",
        "class=\"rc-kernels\"",
        "<dt>",
    ] {
        assert!(!body.contains(gone), "{gone}");
    }
    assert!(!body.contains("<li></li>") && !body.contains("<dd></dd>"));

    // The menus.
    assert_eq!(body.matches("<details class=\"menu\">").count(), 3);
    for label in [
        "<summary>Copy</summary>",
        "<summary>Cite</summary>",
        ">Reproduce</summary>",
    ] {
        assert!(body.contains(label), "{label}");
    }
    assert!(
        body.contains("data-copy-text=\"import Mathlib"),
        "import line"
    );
    let bib = unescape(between(body, "id=\"cite-bib\" tabindex=\"0\">", "</pre>"));
    assert!(
        bib.starts_with("@misc{") && bib.contains("url          = {"),
        "{bib}"
    );
    assert!(!bib.contains("doi = {"), "{bib}");
    let ris = unescape(between(body, "id=\"cite-ris\" tabindex=\"0\">", "</pre>"));
    assert!(ris.starts_with("TY  -"), "{ris}");
    let csl = unescape(between(body, "id=\"cite-csl\" tabindex=\"0\">", "</pre>"));
    let csl: serde_json::Value = serde_json::from_str(&csl).expect("CSL-JSON parses");
    assert_eq!(csl["type"], "software");
    let repro = between(body, ">Reproduce</summary>", "</details>\n        </div>");
    assert!(repro.contains("lake env leanchecker"), "{repro}");
    assert!(repro.contains("sha256sum"), "{repro}");
    let badge = between(body, "<h2 id=\"h-badge\">", "</section>");
    assert_eq!(badge.matches("type=\"radio\"").count(), 3, "{badge}");

    // Tabs share one canonical.
    let uses = a.get(&format!("{path}?tab=uses")).await;
    check_head(&path, &uses, true);
    let used = a.get(&format!("{path}?tab=used-by")).await;
    assert!(used.body.contains("<h2 id=\"h-dependents\">Used by"));
    let talk = a.get(&format!("{path}?tab=discussion")).await;
    assert!(talk.body.contains("action=\"/d\""));
    let odd = a.get(&format!("{path}?tab=nonsense")).await;
    assert!(odd.body.contains("aria-current=\"page\">Statement"));

    // A theorem without a docstring or a licence leaves those rows out.
    let bare = "mathlib/Nat.Prime.two_le";
    let bare_path = with_doc(&pool, bare, None).await;
    sqlx::query(
        "update projects set licence = null where id = (select project_id from theorems where slug = $1)",
    )
    .bind(bare)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("update sources set licence = null")
        .execute(&pool)
        .await
        .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let bare = a.get(&bare_path).await;
    assert_eq!(bare.status, StatusCode::OK);
    assert!(!bare.body.contains("th-desc"), "no description line");
    assert!(!bare.body.contains(" licence</"), "no licence row");
    assert!(!bare.body.contains("<li></li>") && !bare.body.contains("<p></p>"));

    db.drop().await;
}

#[tokio::test]
async fn a_conditional_theorem_says_so_and_keeps_its_axioms() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let path = theorem_page(&db.pool, "qed-dev-native/QedNative.fib_thirty").await;
    let page = a.get(&path).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains(
            "<span class=\"th-pill cond\"><i aria-hidden=\"true\"></i>Conditional</span>"
        )
    );
    assert!(
        page.body.contains("<code class=\"cond\">"),
        "the extra axiom"
    );
    assert!(
        page.body.contains("<div class=\"rc-axiom\">"),
        "its meaning"
    );
    assert!(!page.body.contains("Standard. No extra axioms"));
    db.drop().await;
}

/// Without JavaScript the Copy menu shows each value whole, as text to select or a link, and no
/// button that cannot work. The Runs tab draws a square for every kernel of a run.
#[tokio::test]
async fn the_copy_menu_works_without_javascript_and_runs_show_every_kernel() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = db.pool.clone();
    seed(&pool).await;
    let slug = "mathlib/Nat.exists_infinite_primes";
    let path = theorem_page(&pool, slug).await;
    let a = app_seeded(&pool, |_| {}).await;
    let page = a.get(&path).await;
    assert_eq!(page.status, StatusCode::OK);
    let menu = between(&page.body, "<ul class=\"mn-list\">", "</ul>");
    for b in menu.split("<button").skip(1) {
        assert!(
            b.split('>').next().unwrap_or("").contains(" hidden"),
            "a visible button: {b}"
        );
    }
    assert!(
        menu.contains("<code>Nat.exists_infinite_primes</code>"),
        "{menu}"
    );
    assert!(menu.contains("data-copy-url="), "the Markdown link");
    // Every kernel the run records gets a square, the ones that did not run outlined.
    let kernels: serde_json::Value = sqlx::query_scalar(
        "select v.kernels from theorems t join verifications v on v.id = t.latest_verification_id
         where t.slug = $1",
    )
    .bind(slug)
    .fetch_one(&pool)
    .await
    .unwrap();
    let mut with_gap = kernels;
    let last = with_gap
        .as_array_mut()
        .and_then(|a| a.last_mut())
        .expect("a kernel");
    last["verdict"] = serde_json::json!("not_run");
    sqlx::query(
        "update verifications set kernels = $2 where id =
            (select latest_verification_id from theorems where slug = $1)",
    )
    .bind(slug)
    .bind(&with_gap)
    .execute(&pool)
    .await
    .unwrap();
    let a = app_seeded(&pool, |_| {}).await;
    let runs = a.get(&format!("{path}?tab=runs")).await;
    let list = between(&runs.body, "<ol class=\"th-runs\">", "</ol>");
    assert!(list.contains("<i class=\"k nr\"></i>"), "{list}");
    db.drop().await;
}
