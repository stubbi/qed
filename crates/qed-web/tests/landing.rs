//! The landing page stays usable without the decorative renderer.
mod common;

use axum::http::{StatusCode, header};
use common::*;

#[tokio::test]
async fn registry_home_uses_database_counts_and_self_hosted_assets() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let home = a.get("/").await;
    check_head("/", &home, true);
    // `/` is the home of whoever is signed in: no cache may answer it from another visit.
    assert_eq!(home.headers[header::CACHE_CONTROL], "no-cache");
    assert!(
        home.headers[header::VARY]
            .to_str()
            .expect("vary")
            .contains("Cookie")
    );
    let md = a
        .req("GET", "/", &[("accept", "text/markdown")], None)
        .await;
    assert_eq!(md.headers[header::CACHE_CONTROL], "no-cache");
    assert!(
        md.headers[header::VARY]
            .to_str()
            .expect("vary")
            .contains("Cookie")
    );
    assert!(
        home.body
            .contains("<title>The registry of verified Lean proofs · QED</title>")
    );
    assert!(home.body.contains("<h1>The proof registry</h1>"));
    assert!(home.body.contains("initial-scale=1, viewport-fit=cover"));
    let about = a.get("/about").await;
    assert!(!about.body.contains("viewport-fit=cover"));
    assert!(!about.body.contains("milky-way"));

    for (href, label) in [
        ("/explore", "Explore"),
        ("/connect", "Connect your agent"),
        ("/auth", "Sign in"),
        ("/about", "About"),
    ] {
        assert!(home.body.contains(&format!("href=\"{href}\">{label}</a>")));
    }
    assert!(home.body.contains(">GitHub</a>"));
    assert!(home.body.contains("action=\"/explore\" method=\"get\""));
    assert!(home.body.contains("name=\"q\" type=\"search\""));
    assert!(home.body.contains(">Search theorems</label>"));
    // The hero's field has the suggestions of every other search field, from the one script.
    assert_eq!(home.body.matches(" data-suggest").count(), 1);
    assert!(
        home.body
            .contains("id=\"qs-registry-input\" name=\"q\" type=\"search\"")
    );
    let script = attr(&home.body, "<script src=\"").expect("the site script");
    assert!(script.starts_with("/static/site."), "{script}");
    assert_eq!(home.body.matches(script).count(), 1);
    assert!(
        home.body
            .contains(&format!("<script src=\"{script}\" defer></script>"))
    );
    assert!(home.body.contains("aria-label=\"Pause animations\""));
    assert!(home.body.contains("aria-label=\"Pause animations\" hidden"));
    let counts = qed_core::read::registry::counts(&db.pool)
        .await
        .expect("counts");
    assert!(
        counts.conditional > 0,
        "the fixture must distinguish conditional entries"
    );
    assert!(home.body.contains("data-verified-count=\"0\""));
    assert!(home.body.contains("0 verified Lean results"));
    assert!(
        home.body.contains("Development data."),
        "fixture verdicts stay labelled"
    );
    assert!(!home.body.contains("srcdoc="));
    assert!(!home.body.contains("style="));
    assert!(!home.body.contains("copy-preview-controls"));
    assert!(home.bytes < 16_384, "home HTML: {} bytes", home.bytes);
    let policy = home.headers["content-security-policy"]
        .to_str()
        .expect("CSP");
    assert!(!policy.contains("unsafe-inline") && !policy.contains("unsafe-eval"));
    assert!(policy.contains("script-src 'self'"));
    let css = attr(&home.body, "<link rel=\"stylesheet\" href=\"").expect("stylesheet");
    let css = a.get(css).await;
    // 80,000 until the course pages (design.md, Learn) added 10 kB, 2.3 kB gzipped; 88,000 until
    // the signed-in home added 2.5 kB. 91,000 until the course redesign: the course page, the
    // episode page with side by side and the corner player, the task page and the certificate
    // with its final project and record. Served 99,477 bytes after it (the file 90,065 bytes
    // before and 99,422 after; 17,486 to 19,570 bytes with gzip -9). No rule was left unused.
    // 99,977 until the Lean versions page (/toolchains) added its rules, 1,061 bytes of the file.
    // Served 100,974 bytes after it (20,102 bytes with gzip -9).
    // 101,125 until the theorem page and the run page were laid out like a repository's (design.md,
    // Theorem page, Run page): tabs, menus, the About sidebar, grouped run steps. The file was
    // 99,892 bytes before and 107,448 after, with the replaced theorem and step rules deleted
    // (19,904 to 21,588 bytes with gzip -9). Spaced like the rest of the file and with the Copy
    // menu's rows, 107,873 (21,334 with gzip -9). With the Lean versions rules beside them, served
    // 108,949 bytes (21,513 with gzip -9). 109,100 until the course pages were removed with
    // their rules: the file was 108,766 bytes before and 87,894 after (21,500 to 17,018 bytes with
    // gzip -9), served 87,949; the budget is that and about 150.
    assert!(css.bytes < 88_100, "stylesheet: {} bytes", css.bytes);
    // The site script loads, deferred, since the hero field has the suggestions of every other
    // search field. Served 33,765 bytes then, most of it for other pages. 34,000 until search
    // inside a project (readable addresses) sent the project with suggestions and kept it in the
    // explore form: 33,998 bytes before, 34,102 after (10,013 to 10,061 with gzip -9). 34,250
    // until the theorem page's menus, copy rows and live run labels: 34,279 after, with comments
    // shortened to make room (10,053 to 9,953 with gzip -9); the budget is that and about 150.
    let site = a.get(script).await;
    assert!(site.bytes < 34_450, "site script: {} bytes", site.bytes);
    let controller = attr(&home.body, "<script type=\"module\" src=\"").expect("controller");
    let controller = a.get(controller).await;
    assert!(
        controller.bytes < 14_000,
        "controller: {} bytes",
        controller.bytes
    );
    assert!(
        home.body
            .contains("class=\"qs-poster\" aria-hidden=\"true\"")
    );
    let posters: Vec<_> = home
        .body
        .lines()
        .filter(|line| {
            line.contains("rel=\"preload\" as=\"image\" imagesrcset=\"/static/milky-way-")
        })
        .collect();
    assert_eq!(posters.len(), 19, "all geometry combinations");
    let mut seen = std::collections::BTreeSet::new();
    for line in posters {
        let sources = attr(line, "imagesrcset=\"").expect("poster sources");
        let media = attr(line, "media=\"").expect("poster media predicate");
        assert!(line.contains("fetchpriority=\"high\""));
        assert!(
            home.body
                .contains(&format!("<source media=\"{media}\" srcset=\"{sources}\">")),
            "the preload and picture use the same media predicate and source list"
        );
        let choices: Vec<_> = sources.split(", ").collect();
        assert_eq!(choices.len(), 3);
        for (choice, expected_density) in choices.into_iter().zip(["1x", "1.5x", "2x"]) {
            let (poster, density) = choice.split_once(' ').expect("poster density descriptor");
            assert_eq!(density, expected_density);
            assert!(seen.insert(poster), "each still is preloaded once");
            assert!(poster.ends_with(".webp"));
            let limit = if poster.contains("-mobile") {
                140_000
            } else if density == "1x" {
                260_000
            } else {
                600_000
            };
            let response = a.get(poster).await;
            assert_eq!(response.status, StatusCode::OK);
            assert_eq!(response.headers[header::CONTENT_TYPE], "image/webp");
            assert!(
                response.headers[header::CACHE_CONTROL]
                    .to_str()
                    .expect("cache policy")
                    .contains("immutable")
            );
            assert!(response.bytes < limit, "poster: {} bytes", response.bytes);
        }
    }
    assert_eq!(seen.len(), 57);
    let background = attr(&home.body, "data-background-src=\"").expect("renderer");
    assert!(
        home.body
            .contains(&format!("rel=\"modulepreload\" href=\"{background}\""))
    );

    assert!(background.starts_with("/static/milky-way."));
    let background = a
        .req("GET", background, &[("accept-encoding", "gzip")], None)
        .await;
    assert_eq!(background.status, StatusCode::OK);
    assert_eq!(background.headers[header::CONTENT_ENCODING], "gzip");
    assert!(
        background.bytes < 450_000,
        "compressed renderer: {} bytes",
        background.bytes
    );

    // Simulate a mixed database in this isolated test. Only nonfixture evidence counts.
    let run: uuid::Uuid = sqlx::query_scalar(
        "select t.latest_verification_id from theorems t join projects p on p.id = t.project_id
         join verifications v on v.id = t.latest_verification_id
         where t.status = 'verified' and t.visibility = 'public' and p.visibility = 'public'
           and v.visibility = 'public' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a fixture run");
    sqlx::query("update verifications set attestation = attestation - 'fixture' where id = $1")
        .bind(run)
        .execute(&db.pool)
        .await
        .expect("simulate a nonfixture run in the test database");
    let expected: i64 = sqlx::query_scalar(
        "select count(*) from theorems t join projects p on p.id = t.project_id
         where t.latest_verification_id = $1 and t.status = 'verified'
           and t.visibility = 'public' and p.visibility = 'public'",
    )
    .bind(run)
    .fetch_one(&db.pool)
    .await
    .expect("nonfixture result count");
    assert!(expected > 0 && expected < counts.verified);
    let mixed = a.get("/").await;
    assert!(
        mixed
            .body
            .contains(&format!("data-verified-count=\"{expected}\""))
    );
    let label = if expected == 1 { "result" } else { "results" };
    assert!(mixed.body.contains(&format!(
        "{} verified Lean {label}",
        qed_web::util::n(expected)
    )));
    db.drop().await;
}
