//! `/{login}`: an owner's page, built from the GitHub accounts that own verified repositories.
mod common;

use axum::http::{StatusCode, header};
use common::*;

#[tokio::test]
async fn owners_have_pages_and_every_result_names_its_owner() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let p = a.get("/leanprover-community").await;
    check_head("/leanprover-community", &p, true);
    assert_eq!(
        attr(&p.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/leanprover-community")
    );
    assert!(p.body.contains("<h1>@leanprover-community</h1>"));
    assert!(p.body.contains("Unclaimed"));
    assert!(
        p.body
            .contains("href=\"https://github.com/leanprover-community/mathlib4\"")
    );
    assert!(
        p.body
            .contains("href=\"https://github.com/leanprover-community\"")
    );
    assert!(p.body.contains("class=\"xp-card\""));
    assert!(p.body.contains("\"@type\":\"ProfilePage\""));
    assert!(
        !p.body.contains("github.com/leanprover/cslib"),
        "cslib belongs to leanprover"
    );
    assert!(
        p.bytes < 60_000,
        "/leanprover-community weighs {} bytes",
        p.bytes
    );

    // The next page of results is reachable and not indexed.
    let next = attr(&p.body, "<p class=\"pf-next\"><a href=\"")
        .expect("a second page")
        .replace("&amp;", "&");
    let p2 = a.get(&next).await;
    check_head(&next, &p2, false);
    assert!(p2.body.contains("class=\"xp-card\""));

    // One address per owner, in lower case.
    let moved = a.get("/LeanProver-Community").await;
    assert_eq!(moved.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(moved.headers[header::LOCATION], "/leanprover-community");

    for missing in ["/nobody-here", "/a--b", "/%3Cscript%3E", "/@a--b", "/@"] {
        let r = a.get(missing).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{missing}");
        assert!(!r.body.contains("<script>"), "{missing}");
    }

    let md = a.get("/lefttosolve2.md").await;
    assert_eq!(md.status, StatusCode::OK);
    assert!(md.body.starts_with("# @lefttosolve2"));
    assert!(md.body.contains("## Newest results"));
    assert!(
        md.body
            .contains("(https://qedsquare.com/t/open-math-agents/")
    );

    // Explore and the theorem page link each result to its owner.
    let explore = a.get("/explore").await;
    assert!(explore.body.contains("href=\"/lefttosolve2\""));
    let theorem = a.get("/t/mathlib/Nat.exists_infinite_primes").await;
    assert!(
        theorem
            .body
            .contains("<a href=\"/leanprover-community\">leanprover-community</a>")
    );

    let sitemap = a.get("/sitemaps/pages.xml").await.body;
    assert!(sitemap.contains("<loc>https://qedsquare.com/leanprover-community</loc>"));
    assert!(sitemap.contains("<loc>https://qedsquare.com/lefttosolve2</loc>"));
    db.drop().await;
}

#[tokio::test]
async fn profiles_live_at_the_root() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let p = a.get("/leanprover-community").await;
    assert_eq!(p.status, StatusCode::OK);
    check_head("/leanprover-community", &p, true);
    assert_eq!(
        attr(&p.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/leanprover-community")
    );
    assert!(
        p.body
            .contains("\"url\":\"https://qedsquare.com/leanprover-community\"")
    );

    let old = a.get("/@leanprover-community").await;
    assert_eq!(old.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(old.headers[header::LOCATION], "/leanprover-community");
    let old_md = a.get("/@leanprover-community.md").await;
    assert_eq!(old_md.headers[header::LOCATION], "/leanprover-community.md");
    let upper = a.get("/LeanProver-Community").await;
    assert_eq!(upper.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(upper.headers[header::LOCATION], "/leanprover-community");
    let md = a.get("/lefttosolve2.md").await;
    assert_eq!(md.status, StatusCode::OK);
    assert!(md.body.starts_with("# @lefttosolve2"));
    for typo in ["/no-such-owner", "/expore", "/wp-admin"] {
        let r = a.get(typo).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{typo}");
        assert!(
            r.body.contains("There is no page at this address"),
            "{typo}"
        );
        assert!(!r.body.contains("no owner called"), "{typo}");
    }
    let at = a.get("/@no-such-owner").await;
    assert_eq!(at.status, StatusCode::PERMANENT_REDIRECT);
    let owner = a.get("/@a--b").await;
    assert!(owner.body.contains("QED has no owner called @a--b"));
    db.drop().await;
}

#[tokio::test]
async fn reserved_logins_keep_the_at_page() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    sqlx::query(
        "update projects set repo_url = 'https://github.com/learn/x', repo_key = 'github.com/learn/x'
         where slug = 'open-math-agents'",
    )
    .execute(&db.pool)
    .await
    .expect("move a project to a reserved owner");

    let p = a.get("/@learn").await;
    assert_eq!(p.status, StatusCode::OK);
    assert_eq!(
        attr(&p.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/@learn")
    );
    // The site's own page keeps the name: the course index redirects to its course.
    let course = a.get("/learn").await;
    assert_eq!(course.status, StatusCode::SEE_OTHER);
    assert!(
        !course.headers[header::LOCATION]
            .to_str()
            .unwrap()
            .contains('@')
    );
    db.drop().await;
}
