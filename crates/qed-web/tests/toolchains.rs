//! `/toolchains`: every Lean release QED checks, the kernels that decide each verdict, and the
//! releases people asked for.
mod common;

use common::*;

/// The part of the page from `start` to the next `end`.
fn between<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    let i = html
        .find(start)
        .unwrap_or_else(|| panic!("{start:?} is not on the page"));
    let rest = &html[i..];
    &rest[..rest.find(end).unwrap_or(rest.len())]
}

#[tokio::test]
async fn toolchains_page_lists_served_releases_and_kernels() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let r = a.get("/toolchains").await;
    check_head("/toolchains", &r, true);
    let page = &r.body;
    assert!(page.contains("<title>Lean versions QED checks · QED</title>"));
    assert!(page.contains("<h1>Lean versions</h1>"));
    assert!(page.contains(
        "QED checks a proof with the kernels of the Lean release it pins. Each release has its own kernels. This page lists the releases QED checks and the ones people asked for."
    ));
    assert_eq!(
        attr(page, "<meta name=\"description\" content=\""),
        Some(
            "The Lean 4 releases QED verifies proofs on, the kernels that decide each verdict, and the releases people have asked for."
        )
    );
    assert_eq!(
        attr(page, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/toolchains")
    );
    for (id, name) in [
        ("checked", "Checked"),
        ("wanted", "Wanted"),
        ("asked", "Asked for"),
    ] {
        assert!(page.contains(&format!("<h2 id=\"{id}\">{name}")), "{name}");
        assert!(
            page.contains(&format!("href=\"#{id}\"")),
            "no link to {name}"
        );
    }
    assert!(page.contains("No release is wanted now."));
    assert!(page.contains("No other release has been asked for."));

    // v4.36.0: six kernels decide, each named as text, the newest served release.
    let v436 = between(page, "id=\"v4.36.0\"", "</details>");
    for name in [
        "lean-default",
        "lean-paranoid",
        "nanoda",
        "lean4lean",
        "con-leche",
        "con-ron",
    ] {
        assert!(v436.contains(&format!("<code>{name}</code>")), "{name}");
    }
    assert!(v436.contains("6 kernels decide"), "{v436}");
    assert!(v436.contains("Latest"), "{v436}");
    assert_eq!(v436.matches("class=\"k acc\"").count(), 12, "{v436}");

    assert!(
        page.contains("A release is wanted when 3 accounts at least 7 days old ask for it within 180 days. QED adds wanted releases in the order they were asked for."),
        "the rail names the account age"
    );
    for promise in [
        "is added when",
        "being added",
        "next in line",
        "runs start cold",
    ] {
        assert!(!page.contains(promise), "{promise}");
    }
    assert!(page.contains("Advisory kernels do not decide. Their verdicts are recorded."));
    assert!(
        !page.contains("title=\"")
            || !page.contains("class=\"strip\" role=\"img\" aria-label=\"lean-default")
    );
    assert!(!page.contains("tc-more"));

    // v4.33.1: two decide, five advisory, drawn short.
    let v4331 = between(page, "id=\"v4.33.1\"", "</details>");
    assert!(v4331.contains("2 kernels decide, 5 advisory"), "{v4331}");
    assert!(!v4331.contains("Latest"));
    let row = |name: &str| between(v4331, &format!("<code>{name}</code>"), "</tr>").to_string();
    assert!(row("lean-4.33.1").contains("Decides"), "{v4331}");
    assert!(row("nanoda-4.36").contains("Advisory"), "{v4331}");
    assert!(!row("nanoda-4.36").contains("Decides"), "{v4331}");
    assert_eq!(v4331.matches("class=\"k acc adv\"").count(), 10);

    // Structured data: Lean 4 as the subject, the served releases as a list.
    let ld = between(page, "<script type=\"application/ld+json\">", "</script>");
    for needle in [
        "\"@type\":\"WebPage\"",
        "\"@type\":\"SoftwareApplication\"",
        "\"name\":\"Lean 4\"",
        "\"@type\":\"ItemList\"",
        "v4.36.0",
        "v4.33.1",
    ] {
        assert!(ld.contains(needle), "{needle} not in {ld}");
    }

    // How to ask, and where agents read the same list.
    assert!(
        page.contains("To ask for a release, push a proof that pins it. Each account counts once.")
    );
    assert!(page.contains("href=\"/connect\""));
    assert!(page.contains("href=\"/api/v1/toolchains\""));
    assert!(page.contains("list_toolchains"));

    // Found from every page, the sitemap and llms.txt; the about page points here.
    assert!(page.contains("href=\"/toolchains\" aria-current=\"page\">Lean versions</a>"));
    assert!(a.get("/about").await.body.contains("href=\"/toolchains\""));
    assert!(
        a.get("/sitemaps/pages.xml")
            .await
            .body
            .contains("<loc>https://qedsquare.com/toolchains</loc>")
    );
    assert!(
        a.get("/llms.txt")
            .await
            .body
            .contains("https://qedsquare.com/toolchains")
    );
    assert!(
        !a.get("/about.md").await.body.contains("six kernels"),
        "about.md claims kernels per release"
    );
    db.drop().await;
}

#[tokio::test]
async fn toolchains_page_shows_requested_release_and_accounts_needed() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    // Accounts old enough to count: two ask for v4.30.0, one for v4.38.0-rc1, three for v4.34.1.
    // A young account asks for v4.29.0, which so is not listed. A nightly is not checked.
    for (toolchain, accounts, age) in [
        ("leanprover/lean4:v4.30.0", 2, 30),
        ("leanprover/lean4:v4.38.0-rc1", 1, 30),
        ("leanprover/lean4:v4.34.1", 3, 30),
        ("leanprover/lean4:v4.29.0", 1, 1),
        ("leanprover/lean4:nightly-2026-11-01", 1, 30),
    ] {
        for _ in 0..accounts {
            let id: uuid::Uuid = sqlx::query_scalar(
                "insert into identities (kind, handle, display_name, created_at)
                 values ('person', $1, 'a', now() - make_interval(days => $2)) returning id",
            )
            .bind(format!("asker-{}", uuid::Uuid::new_v4().simple()))
            .bind(age)
            .fetch_one(&db.pool)
            .await
            .expect("identity");
            qed_core::db::toolchains::record_demand(&db.pool, toolchain, Some(id), "native")
                .await
                .expect("demand");
        }
    }
    let a = app_seeded(&db.pool, |_| {}).await;
    let r = a.get("/toolchains").await;
    check_head("/toolchains", &r, true);
    let page = &r.body;

    let asked = between(page, "<h2 id=\"asked\">", "</section>");
    let v430 = between(asked, "v4.30.0", "</li>");
    assert!(
        v430.contains("2 accounts asked. 1 more makes it wanted."),
        "{v430}"
    );
    assert!(!asked.contains("href=\"/workspace\""), "{asked}");
    assert!(asked.contains("href=\"/connect#cli\""), "{asked}");
    let rc = between(asked, "v4.38.0-rc1", "</li>");
    assert!(
        rc.contains("1 account asked. 2 more make it wanted."),
        "{rc}"
    );
    assert!(
        !page.contains("v4.29.0"),
        "a young account alone lists a release"
    );
    assert!(!asked.contains("No other release has been asked for."));
    // The most asked for comes first.
    assert!(asked.find("v4.30.0") < asked.find("v4.38.0-rc1"));

    let wanted = between(page, "<h2 id=\"wanted\">", "</section>");
    assert!(wanted.contains("v4.34.1"), "{wanted}");
    assert!(wanted.contains("3 accounts asked.</span>"), "{wanted}");
    assert!(!page.contains("No release is wanted now."));

    let not = between(page, "<h2 id=\"not\">", "</section>");
    assert!(not.contains("nightly-2026-11-01"), "{not}");
    assert!(not.contains("Nightly toolchains are not"), "{not}");

    // The counts in the page's index match the lists.
    assert!(page.contains("href=\"#asked\">Asked for <span class=\"rc-count\">2</span>"));
    assert!(page.contains("href=\"#wanted\">Wanted <span class=\"rc-count\">1</span>"));
    assert!(page.contains("href=\"#not\">Not checked <span class=\"rc-count\">1</span>"));
    db.drop().await;
}
