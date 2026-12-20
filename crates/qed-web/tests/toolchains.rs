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
        page.contains(
            "A release is wanted when 3 accounts at least 7 days old ask for it within 180 days."
        ),
        "the rail names the account age"
    );
    for promise in [
        "is added when",
        "being added",
        "next in line",
        "runs start cold",
        "in the order they were asked for",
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

/// The demand rows, as (toolchain, via).
async fn demand(pool: &sqlx::PgPool) -> Vec<(String, String)> {
    sqlx::query_as("select toolchain, via from toolchain_demand order by toolchain, via")
        .fetch_all(pool)
        .await
        .expect("demand")
}

/// A revision of `toolchain`. One QED would never serve does not validate, so it is written as
/// JSON from a valid one.
fn revision_json(toolchain: &str) -> serde_json::Value {
    let revision = qed_source::Revision::new(
        TOOLCHAIN.into(),
        "theorem proof : True := trivial".into(),
        None,
    )
    .expect("revision");
    let mut v = serde_json::to_value(&revision).expect("json");
    v["source"]["toolchain"] = toolchain.into();
    v
}

#[tokio::test]
async fn a_refused_nightly_is_recorded_and_refused_as_before() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let token = format!("qed_{}", "d".repeat(64));
    qed_core::db::native::issue_token(&db.pool, "dana", &qed_core::sha256_hex(token.as_bytes()))
        .await
        .expect("token");
    let auth = format!("Bearer {token}");
    let headers = [
        ("authorization", auth.as_str()),
        ("content-type", "application/json"),
    ];
    let push = |toolchain: &str| {
        let body = revision_json(toolchain).to_string();
        let a = &a;
        async move {
            a.req(
                "POST",
                "/api/v1/native/projects/research/drafts",
                &headers,
                Some(&body),
            )
            .await
        }
    };
    let nightly = push("leanprover/lean4:nightly-2026-11-01").await;
    // A malformed release is refused in the same words, and recorded the same way.
    let typo = push("leanprover/lean4:v4.99").await;
    for r in [&nightly, &typo] {
        assert_eq!(
            r.status,
            axum::http::StatusCode::UNPROCESSABLE_ENTITY,
            "{}",
            r.body
        );
        let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
        assert_eq!(v["error"]["code"], "invalid_body", "{}", r.body);
        assert!(
            v["error"]["message"]
                .as_str()
                .is_some_and(|m| m.contains("pin a Lean release")),
            "{}",
            r.body
        );
    }
    assert_eq!(
        demand(&db.pool).await,
        [
            (
                "leanprover/lean4:nightly-2026-11-01".into(),
                "native".into()
            ),
            ("leanprover/lean4:v4.99".into(), "native".into()),
        ]
    );
    db.drop().await;
}

#[tokio::test]
async fn a_batch_of_an_unserved_release_is_told_what_a_push_is_told() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let env: String =
        sqlx::query_scalar("select id from environments where toolchain = $1 limit 1")
            .bind(TOOLCHAIN)
            .fetch_one(&db.pool)
            .await
            .expect("an environment of the fixtures");
    let owner: uuid::Uuid = sqlx::query_scalar(
        "insert into identities(kind,handle,display_name) values ('agent','qed:batcher','b') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .expect("identity");
    let token = format!("qedv_{}", "e".repeat(64));
    qed_core::db::verification_batches::issue(
        &db.pool,
        qed_core::db::verification_batches::Grant {
            owner,
            environments: std::slice::from_ref(&env),
            items_per_hour: Some(10),
            in_flight: Some(10),
            bytes_per_hour: Some(1_000_000),
            by: "test",
        },
        &qed_core::sha256_hex(token.as_bytes()),
    )
    .await
    .expect("client");
    let auth = format!("Bearer {token}");
    let headers = [
        ("authorization", auth.as_str()),
        ("content-type", "application/json"),
    ];
    let batch = |revision: serde_json::Value| {
        serde_json::json!({"schema":"qed.verification-batch/v1",
            "request_id":"2e5b7247-030f-435a-8b56-3641e59461b0","items":[{
            "key":"k","environment":env,"input":{"kind":"source","revision":revision},
            "origin":{"kind":"github_pull_request","repository":"owner/repo","number":1,"head":"a".repeat(40),"path":"A.lean"},
            "contributors":[{"provider":"github","handle":"alice"}]}]})
        .to_string()
    };
    let release = qed_source::Revision::new(
        "leanprover/lean4:v4.99.0".into(),
        "theorem proof : True := trivial".into(),
        None,
    )
    .expect("revision");
    let r = a
        .req(
            "POST",
            "/api/v1/verification-batches",
            &headers,
            Some(&batch(serde_json::to_value(&release).expect("json"))),
        )
        .await;
    assert_eq!(r.status, axum::http::StatusCode::BAD_REQUEST, "{}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    assert_eq!(
        v["error"]["message"],
        "QED does not check Lean 4.99.0 yet. QED recorded your request."
    );
    assert_eq!(
        v["error"]["next"],
        "See https://qedsquare.com/toolchains for the releases QED checks. A release is wanted when 3 accounts at least 7 days old ask for it within 180 days."
    );

    let r = a
        .req(
            "POST",
            "/api/v1/verification-batches",
            &headers,
            Some(&batch(revision_json("leanprover/lean4:nightly-2026-11-01"))),
        )
        .await;
    assert_eq!(
        r.status,
        axum::http::StatusCode::UNPROCESSABLE_ENTITY,
        "{}",
        r.body
    );
    assert_eq!(
        demand(&db.pool).await,
        [
            ("leanprover/lean4:nightly-2026-11-01".into(), "batch".into()),
            ("leanprover/lean4:v4.99.0".into(), "batch".into()),
        ]
    );
    db.drop().await;
}

/// The sign that says a release opens is drawn, and not read as part of the release's name.
#[test]
fn the_open_and_close_signs_are_not_read_aloud() {
    let css = include_str!("../../../web/static/site.css");
    assert!(css.contains(r#".tc-list summary::after{content:"+" / "";"#));
    assert!(css.contains(r#".tc-list [open]>summary::after{content:"−" / ""}"#));
}

/// A link to `#v4.36.0` opens that release's kernels where the script runs.
#[test]
fn a_fragment_opens_the_release_it_names() {
    let js = include_str!("../../../web/static/site.js");
    assert!(js.contains(r#"addEventListener("hashchange", openHash)"#));
}
