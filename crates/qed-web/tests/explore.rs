//! `/explore` against a seeded Postgres: the counts beside each filter agree with the list they
//! lead to, the orders by use follow the use counts, the exact name comes first, the fragment for
//! `site.js` is the page without its frame, and searches are counted once per visitor and day,
//! only when they find a listed theorem, and forgotten after 8 days.
//!
//! They need `DATABASE_URL`; without it they print a note and pass.

mod common;

use axum::http::StatusCode;
use common::*;
use qed_core::read::explore::{self, Filters, Order};

/// The number in bold at the start of the count line.
fn count(body: &str) -> i64 {
    let line = body
        .split("class=\"xp-count\"")
        .nth(1)
        .expect("a count line");
    let num = line
        .split("<b>")
        .nth(1)
        .and_then(|s| s.split("</b>").next())
        .expect("a number");
    num.replace(',', "").parse().unwrap_or(0)
}

/// The count shown beside the filter with this `data-k`.
fn option_count(body: &str, key: &str) -> i64 {
    let at = body
        .find(&format!("data-k=\"{key}\""))
        .unwrap_or_else(|| panic!("no option {key}"));
    let rest = &body[at..];
    let n = rest
        .split("class=\"n\">")
        .nth(1)
        .and_then(|s| s.split('<').next())
        .expect("its count");
    n.replace(',', "").parse().expect("a number")
}

#[tokio::test]
async fn explore_lists_counts_and_orders() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // Browsing: the registry's counts, the newest first, every control a link.
    let r = a.get("/explore").await;
    assert_eq!(r.status, StatusCode::OK);
    let listed: i64 = sqlx::query_scalar(
        "select count(*) from theorems t join projects p on p.id = t.project_id
         where t.status = 'verified' and t.visibility = 'public' and p.visibility = 'public'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("count");
    assert_eq!(
        count(&r.body),
        listed,
        "the count line is the verified count"
    );
    assert!(
        r.body.contains("aria-current=\"true\">New</a>"),
        "newest first by default"
    );
    assert!(
        !r.body.contains(">Best match</a>"),
        "no best match without a query"
    );
    assert!(r.body.contains("class=\"xp-card\""));
    assert!(r.body.contains("href=\"/search?mode=statement\""));
    assert!(
        r.body.contains("<script src=\"/static/site."),
        "the page loads its script"
    );
    assert!(
        r.body.contains("aria-current=\"page\">Explore</a>"),
        "the header marks the page"
    );

    // A field's count is the size of the list it leads to.
    let arithmetic = option_count(&r.body, "f-mathematics/arithmetic");
    let r = a.get("/explore?field=mathematics/arithmetic").await;
    assert_eq!(count(&r.body), arithmetic);
    assert!(
        r.body
            .contains("aria-label=\"Remove the filter Arithmetic\"")
    );

    // With a query: best match first, the counts of the query, the other groups unfiltered.
    let r = a.get("/explore?q=prime").await;
    assert!(r.body.contains("aria-current=\"true\">Best match</a>"));
    assert!(r.body.contains("<mark>"), "the query's words are marked");
    let total = count(&r.body);
    let in_arithmetic = option_count(&r.body, "f-mathematics/arithmetic");
    assert!(in_arithmetic > 0 && in_arithmetic <= total);
    let r = a.get("/explore?q=prime&field=mathematics/arithmetic").await;
    assert_eq!(count(&r.body), in_arithmetic);
    assert_eq!(
        option_count(&r.body, "f-all"),
        total,
        "the fields leave their own filter out"
    );
    let r = a.get("/explore?q=prime&status=conditional").await;
    assert!(
        option_count(&r.body, "s-verified") > 0,
        "a status leaves its own filter out"
    );

    // The exact name comes first, under any order.
    for sort in ["", "&sort=new", "&sort=used"] {
        let r = a.get(&format!("/explore?q=Nat.Prime.two_le{sort}")).await;
        let first = r.body.split("class=\"xp-card\"").nth(1).expect("a card");
        assert!(first.contains("Exact name match"), "{sort}");
        assert!(first.contains("<mark>Nat</mark>.<wbr><mark>Prime</mark>.<wbr><mark>two</mark>_<wbr><mark>le</mark>"), "{first}");
    }

    // Most used follows the use counts, from the theorem the most results use.
    let page = explore::page(
        &db.pool,
        "",
        &Filters::default(),
        Order::Used,
        None,
        10,
        true,
    )
    .await
    .expect("by use");
    assert!(!page.rows.is_empty(), "the fixtures use some theorems");
    let used: Vec<i64> = page.rows.iter().map(|(_, u)| u.used_by).collect();
    assert!(used.windows(2).all(|w| w[0] >= w[1]), "{used:?}");
    let most: i64 = sqlx::query_scalar("select max(used_by) from web_usage_stats u join theorems t on t.name = u.name where t.status in ('verified', 'conditional')")
        .fetch_one(&db.pool)
        .await
        .expect("max");
    assert_eq!(used[0], most);
    let r = a.get("/explore?sort=used").await;
    assert!(r.body.contains(&format!("Used by {most}")));
    // The next page continues where the first stopped.
    let next = explore::page(
        &db.pool,
        "",
        &Filters::default(),
        Order::Used,
        page.next.as_deref(),
        10,
        true,
    )
    .await
    .expect("page two");
    assert!(
        next.rows
            .iter()
            .all(|(r, _)| !page.rows.iter().any(|(p, _)| p.id == r.id))
    );
    let r = a.get("/explore?sort=rising").await;
    assert_eq!(r.status, StatusCode::OK);

    // The fragment for site.js: the body without the page around it, never indexed.
    let r = a.get("/explore?q=prime&partial=1").await;
    assert!(!r.body.contains("<html") && r.body.contains("class=\"xp-count\""));
    assert_eq!(
        r.headers
            .get("x-robots-tag")
            .map(|v| v.to_str().unwrap_or("")),
        Some("noindex")
    );

    // Nothing found: the box says so and offers a way back.
    let r = a.get("/explore?q=zzqqxxnothing&status=conditional").await;
    assert!(
        r.body
            .contains("No result matches “zzqqxxnothing” with these filters")
    );
    assert!(r.body.contains(">Remove the filters</a>"));

    db.drop().await;
}

#[tokio::test]
async fn searches_are_counted_once_per_visitor_and_forgotten() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let browser = "Mozilla/5.0 (X11; Linux x86_64) Gecko/20100101 Firefox/140.0";

    for q in ["prime", "infinitely many primes", "quadratic reciprocity"] {
        for visitor in 0..5 {
            let ip = format!("10.0.0.{visitor}");
            let r = a
                .req(
                    "POST",
                    "/explore/searches",
                    &[
                        ("content-type", "application/x-www-form-urlencoded"),
                        ("user-agent", browser),
                        ("x-forwarded-for", &ip),
                    ],
                    Some(&format!("q={}", q.replace(' ', "+"))),
                )
                .await;
            assert_eq!(r.status, StatusCode::NO_CONTENT);
        }
    }
    // The same visitor again, a search without a result, one that Explore finds only with a
    // corrected spelling, a crawler: none of them counts.
    for (q, ua) in [
        ("prime", browser),
        ("zzqqxxnothing", browser),
        ("quadratc+reciprocity", browser),
        ("Nat.Prime.two_le", "Googlebot/2.1"),
    ] {
        a.req(
            "POST",
            "/explore/searches",
            &[
                ("content-type", "application/x-www-form-urlencoded"),
                ("user-agent", ua),
                ("x-forwarded-for", "10.0.0.1"),
            ],
            Some(&format!("q={q}")),
        )
        .await;
    }
    let rows: Vec<(String, i64)> =
        sqlx::query_as("select query_key, count(*) from search_visits group by 1 order by 1")
            .fetch_all(&db.pool)
            .await
            .expect("visits");
    assert_eq!(
        rows,
        vec![
            ("infinitely many primes".to_string(), 5),
            ("prime".to_string(), 5),
            ("quadratic reciprocity".to_string(), 5)
        ]
    );
    let stored: Vec<Vec<u8>> = sqlx::query_scalar("select visitor from search_visits")
        .fetch_all(&db.pool)
        .await
        .expect("visitors");
    assert!(
        stored.iter().all(|v| v.len() == 16),
        "only a 16-byte hash is stored"
    );

    // Five visitors make a search popular; four do not.
    assert_eq!(
        explore::popular(&db.pool, 5, 10)
            .await
            .expect("popular")
            .len(),
        3
    );
    assert!(
        explore::popular(&db.pool, 6, 10)
            .await
            .expect("popular")
            .is_empty()
    );
    let fresh = app_seeded(&db.pool, |_| {}).await;
    let r = fresh.get("/explore").await;
    assert!(
        r.body.contains("<span>Popular this week</span>"),
        "the page offers them"
    );
    assert!(
        r.body
            .contains("href=\"/explore?q=quadratic%20reciprocity\"")
            || r.body.contains("href=\"/explore?q=quadratic+reciprocity\"")
    );

    // Old counts and salts are deleted.
    sqlx::query(
        "insert into search_visits (day, query_key, query, visitor)
         values ((now() at time zone 'utc')::date - 9, 'old', 'old', '\\x00'::bytea)",
    )
    .execute(&db.pool)
    .await
    .expect("old visit");
    sqlx::query(
        "insert into search_salts (day, salt) values ((now() at time zone 'utc')::date - 1, '\\x00'::bytea)",
    )
    .execute(&db.pool)
    .await
    .expect("old salt");
    assert_eq!(
        explore::forget_old_searches(&db.pool)
            .await
            .expect("forget"),
        2
    );
    let salts: i64 = sqlx::query_scalar("select count(*) from search_salts")
        .fetch_one(&db.pool)
        .await
        .expect("salts");
    assert_eq!(salts, 1, "only today's salt stays");

    db.drop().await;
}

/// A list row shows one status mark and one date: no kernel strip, no self-describing labels,
/// no copy button, no timestamp of the count.
#[tokio::test]
async fn cards_show_one_mark_and_one_date() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let names: Vec<String> = sqlx::query_scalar(
        "select name from theorems where status = 'verified' and visibility = 'public' order by name limit 3",
    )
    .fetch_all(&db.pool)
    .await
    .expect("names");
    let (checked, conditional, open) = (&names[0], &names[1], &names[2]);
    sqlx::query(
        "update theorems set title = 'Two is at least two.',
            first_verified_at = '2026-12-09T10:00:00Z', last_verified_at = '2026-12-15T10:00:00Z'
         where name = $1",
    )
    .bind(checked)
    .execute(&db.pool)
    .await
    .expect("two run days");
    sqlx::query("update theorems set status = 'conditional' where name = $1")
        .bind(conditional)
        .execute(&db.pool)
        .await
        .expect("conditional");
    sqlx::query("update theorems set status = 'open', first_verified_at = null where name = $1")
        .bind(open)
        .execute(&db.pool)
        .await
        .expect("open");

    // The card of one theorem, found by its exact name.
    let card = |body: &str| -> String {
        body.split("<li class=\"xp-card\">")
            .nth(1)
            .and_then(|c| c.split("</li>").next())
            .expect("a card")
            .to_string()
    };

    let r = a.get(&format!("/explore?q={checked}")).await;
    for gone in [
        "author's docstring",
        "checked again",
        "counted <time",
        "Copy name",
        "class=\"strip",
    ] {
        assert!(!r.body.contains(gone), "{gone}");
    }
    let c = card(&r.body);
    assert!(c.contains("class=\"xp-mark\""), "{c}");
    assert!(
        c.contains("title=\"Verified 9 Dec 2026, re-checked 15 Dec 2026\""),
        "{c}"
    );
    // The re-check date is in the text too, for readers who cannot hover.
    assert!(
        c.contains("</time><span class=\"sr-only\">, re-checked 15 Dec 2026</span>"),
        "{c}"
    );
    assert!(
        c.contains("<p class=\"xp-doc\" title=\"From the docstring in the source\"><span class=\"sr-only\">Docstring: </span>"),
        "{c}"
    );
    let r = a
        .get(&format!("/explore?q={conditional}&status=conditional"))
        .await;
    assert!(card(&r.body).contains("class=\"xp-mark\""));
    let r = a.get(&format!("/explore?q={open}&status=open")).await;
    let o = card(&r.body);
    assert!(
        o.contains("Open statement") && !o.contains("xp-mark"),
        "{o}"
    );

    // The count line carries no timestamp.
    let browse = a.get("/explore").await;
    assert!(!browse.body.contains("counted <time"));

    db.drop().await;
}
