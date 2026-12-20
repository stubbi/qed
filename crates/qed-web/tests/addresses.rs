//! Readable addresses: a theorem's page lives at its project's address and its name
//! (`/stubbi/qed-examples/registry/total_swap_shift`), profile tabs at `?tab=`, and the old
//! addresses move there with 308.
mod common;

use axum::http::{StatusCode, header};
use common::*;
use sqlx::PgPool;
use uuid::Uuid;

/// A public project with the given slug, `repo_key` and owner; the database gives its address.
async fn project(pool: &PgPool, slug: &str, repo_key: Option<&str>, owner: Option<Uuid>) -> Uuid {
    sqlx::query_scalar(
        "insert into projects (slug, source_id, name, repo_key, owner_id)
         values ($1, (select source_id from projects where slug = 'mathlib'), $1, $2, $3)
         returning id",
    )
    .bind(slug)
    .bind(repo_key)
    .bind(owner)
    .fetch_one(pool)
    .await
    .expect("insert project")
}

/// A verified theorem `name` in `project`, with the declaration and run of a seeded one.
async fn theorem(pool: &PgPool, project: Uuid, slug: &str, name: &str) {
    sqlx::query(
        "insert into theorems (project_id, name, slug, fields, latest_declaration_id,
                               latest_verification_id, status, first_verified_at, last_verified_at)
         select $1, $2, (select slug from projects where id = $1) || '/' || $2, t.fields,
                t.latest_declaration_id, t.latest_verification_id, t.status, t.first_verified_at,
                t.last_verified_at
         from theorems t where t.slug = $3",
    )
    .bind(project)
    .bind(name)
    .bind(slug)
    .execute(pool)
    .await
    .expect("insert theorem");
}

const TEMPLATE: &str = "mathlib/Nat.Prime.two_le";

/// Projects of every kind of address, each with a theorem. Returns (page path, project slug,
/// name) for each.
async fn seed_addresses(pool: &PgPool) -> Vec<(String, String, String)> {
    let alice: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:alice', 'Alice')
         returning id",
    )
    .fetch_one(pool)
    .await
    .expect("insert identity");
    let repo = project(
        pool,
        "stubbi.qed-examples",
        Some("github.com/stubbi/qed-examples"),
        None,
    )
    .await;
    theorem(pool, repo, TEMPLATE, "Registry.total").await;
    theorem(pool, repo, TEMPLATE, "Nat.le_α'").await;
    let dir = project(
        pool,
        "stubbi.qed-examples.registry",
        Some("github.com/stubbi/qed-examples//registry"),
        None,
    )
    .await;
    theorem(pool, dir, TEMPLATE, "total_swap_shift").await;
    let reserved = project(pool, "explore.x", Some("github.com/explore/x"), None).await;
    theorem(pool, reserved, TEMPLATE, "X.one").await;
    let native = project(pool, "~alice.demo", None, Some(alice)).await;
    // Equal to the directory of `stubbi/qed-examples/registry`, in another project.
    theorem(pool, native, TEMPLATE, "registry").await;
    let fallback: String = sqlx::query_scalar(
        "select t.name from theorems t join projects p on p.id = t.project_id
         where p.slug = 'qed-dev-examples' and t.status = 'verified' and t.name like '%''%' limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a seeded theorem with a quote in its name");
    vec![
        (
            "/stubbi/qed-examples/Registry.total".into(),
            "stubbi.qed-examples".into(),
            "Registry.total".into(),
        ),
        (
            "/stubbi/qed-examples/Nat.le_%CE%B1%27".into(),
            "stubbi.qed-examples".into(),
            "Nat.le_α'".into(),
        ),
        (
            "/stubbi/qed-examples/registry/total_swap_shift".into(),
            "stubbi.qed-examples.registry".into(),
            "total_swap_shift".into(),
        ),
        (
            "/@explore/x/X.one".into(),
            "explore.x".into(),
            "X.one".into(),
        ),
        (
            "/alice/demo/registry".into(),
            "~alice.demo".into(),
            "registry".into(),
        ),
        (
            format!("/p/qed-dev-examples/{}", qed_web::util::seg(&fallback)),
            "qed-dev-examples".into(),
            fallback,
        ),
    ]
}

fn location(r: &Resp) -> &str {
    r.headers
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

#[tokio::test]
async fn theorems_live_at_their_projects_address() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let seeded = seed_addresses(&db.pool).await;

    for (path, slug, name) in &seeded {
        let r = a.get(path).await;
        check_head(path, &r, true);
        assert_eq!(
            attr(&r.body, "<link rel=\"canonical\" href=\""),
            Some(format!("https://qedsquare.com{path}").as_str()),
            "{path}"
        );
        let og = format!("https://qedsquare.com/og{path}.png");
        assert!(
            r.body
                .contains(&format!("<meta property=\"og:image\" content=\"{og}\"")),
            "{path} names its picture {og}"
        );
        let badge = format!("https://qedsquare.com/badge{path}.svg");
        assert!(r.body.contains(&badge), "{path} offers the badge {badge}");

        // The old address moves to the new one, and so does its Markdown.
        let old = format!(
            "/t/{}/{}",
            qed_web::util::seg(slug),
            qed_web::util::seg(name)
        );
        let moved = a.get(&old).await;
        assert_eq!(moved.status, StatusCode::PERMANENT_REDIRECT, "{old}");
        assert_eq!(location(&moved), path.as_str(), "{old}");
        let moved = a.get(&format!("{old}.md")).await;
        assert_eq!(moved.status, StatusCode::PERMANENT_REDIRECT, "{old}.md");
        assert_eq!(location(&moved), format!("{path}.md"), "{old}.md");

        let md = a.get(&format!("{path}.md")).await;
        assert_eq!(md.status, StatusCode::OK, "{path}.md");
        assert!(
            md.headers[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/markdown"),
            "{path}.md"
        );
        assert!(md.body.contains(name.as_str()), "{path}.md names {name}");

        // The badge and the picture, at the new address and the old.
        for badge in [
            format!("/badge{path}.svg"),
            format!(
                "/badge/{}/{}.svg",
                qed_web::util::seg(slug),
                qed_web::util::seg(name)
            ),
        ] {
            let b = a.get(&badge).await;
            assert_eq!(b.status, StatusCode::OK, "{badge}");
            assert!(b.body.contains("verified"), "{badge}: {}", b.body);
        }
        let png = a.get(&format!("/og{path}.png")).await;
        assert_eq!(png.status, StatusCode::OK, "/og{path}.png");
        assert_eq!(png.headers[header::CONTENT_TYPE], "image/png");
    }

    // An unknown theorem in a known project says so, with the names nearest to it.
    let r = a.get("/stubbi/qed-examples/No.such_name").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body.contains("QED has no theorem No.such_name"),
        "{}",
        r.body
    );
    db.drop().await;
}

#[tokio::test]
async fn addresses_have_one_spelling() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    seed_addresses(&db.pool).await;

    // Owner and repository in lower case.
    for (from, to) in [
        (
            "/Stubbi/QED-examples/Registry.total",
            "/stubbi/qed-examples/Registry.total",
        ),
        (
            "/Stubbi/QED-examples/registry/total_swap_shift.md",
            "/stubbi/qed-examples/registry/total_swap_shift.md",
        ),
    ] {
        let r = a.get(from).await;
        assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT, "{from}");
        assert_eq!(location(&r), to, "{from}");
    }

    // A reserved owner is written with `@`; without it the path is one of the site's own.
    let r = a.get("/explore/x/X.one").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Profile tabs moved to `?tab=`.
    let r = a.get("/leanprover-community/projects").await;
    assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(location(&r), "/leanprover-community?tab=projects");
    let r = a.get("/leanprover-community?tab=projects").await;
    check_head("/leanprover-community?tab=projects", &r, true);
    assert_eq!(
        attr(&r.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/leanprover-community?tab=projects")
    );
    assert!(
        r.body
            .contains("href=\"/leanprover-community?tab=projects\" aria-current=\"page\""),
        "the Projects tab is current"
    );

    // Markdown has no tabs: a `.md` address keeps `.md` and drops the tab.
    let r = a.get("/@leanprover-community.md?tab=results").await;
    assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(location(&r), "/leanprover-community.md");
    let r = a.get("/leanprover-community.md?tab=results").await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.starts_with("# "), "{}", r.body);

    // A picture address names a `.png`; anything else under `/og/` is not found.
    for path in [
        "/og/stubbi/qed-examples/Registry.total",
        "/og/stubbi/qed-examples/Registry.total.svg",
    ] {
        assert_eq!(a.get(path).await.status, StatusCode::NOT_FOUND, "{path}");
    }

    // A profile's files and pictures keep their paths.
    let r = a.get("/leanprover-community/cite.bib").await;
    assert_eq!(r.status, StatusCode::OK);
    let r = a
        .get(&format!(
            "/leanprover-community/avatar/{}.png",
            "0".repeat(64)
        ))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(r.body, "There is no such picture.");

    // A path that names no project is the site's 404. An encoded `/` is part of one segment, so
    // it never joins an owner, repository or directory.
    for path in [
        "/nobody/nothing/Foo.bar",
        "/stubbi/qed-examples-x/Registry.total",
        "/stubbi/qed-examples%2Fregistry",
        "/stubbi/qed-examples%2Fregistry/total_swap_shift",
        "/stubbi%2Fqed-examples/x",
        "/stubbi%2Fqed-examples/Registry.total",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        assert!(
            r.body.contains("There is no page at this address"),
            "{path}: {}",
            r.body
        );
    }
    db.drop().await;
}

/// An account with a session, and the cookie that carries it.
async fn signed_in(pool: &PgPool, handle: &str) -> String {
    let id: Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(handle)
    .fetch_one(pool)
    .await
    .expect("insert identity");
    let secret = qed_core::sha256_hex(handle.as_bytes());
    qed_core::db::signin::start_session(
        pool,
        id,
        &qed_core::sha256_hex(handle.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .expect("session");
    format!("__Host-qed-workspace={secret}")
}

/// The tags of `html` whose `href` points to GitHub.
fn github_hrefs(html: &str) -> Vec<String> {
    html.split('<')
        .filter(|tag| {
            tag.contains("href=\"https://github.com") || tag.contains("href=\"http://github.com")
        })
        .map(|tag| tag.split('>').next().unwrap_or(tag).to_string())
        .collect()
}

/// The result cards of a page (`parts/explore_card.html`, one `li` with none inside).
fn cards(html: &str) -> Vec<&str> {
    html.split("<li class=\"xp-card\">")
        .skip(1)
        .map(|c| c.split("</li>").next().unwrap_or(c))
        .collect()
}

#[tokio::test]
async fn every_link_uses_the_new_addresses() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    // The newest verified theorem of Mathlib, so that every list of new results names it.
    let (slug, name): (String, String) = sqlx::query_as(
        "update theorems set first_verified_at = now(), last_verified_at = now()
         where id = (select t.id from theorems t join projects p on p.id = t.project_id
                     where p.slug = 'mathlib' and t.status = 'verified' and t.visibility = 'public'
                       and t.name ~ '^[A-Za-z0-9_.]+$' order by t.name limit 1)
         returning slug, name",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a verified Mathlib theorem");
    let path = format!("/leanprover-community/mathlib4/{name}");
    assert_eq!(theorem_page(&db.pool, &slug).await, path);
    let url = format!("https://qedsquare.com{path}");

    let sitemap = a.get("/sitemap.xml").await;
    let shard = sitemap
        .body
        .split("<loc>https://qedsquare.com")
        .filter_map(|s| s.split("</loc>").next())
        .find(|s| s.starts_with("/sitemaps/theorems-"))
        .map(String::from)
        .expect("a theorem sitemap");
    let home = a
        .req(
            "GET",
            "/",
            &[
                ("accept", "text/html"),
                ("cookie", &signed_in(&db.pool, "reader").await),
            ],
            None,
        )
        .await;
    let mcp = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(
                &serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "resources/list", "params": {}})
                    .to_string(),
            ),
        )
        .await;
    let mut pages = vec![
        (
            "/explore".to_string(),
            a.get("/explore").await,
            path.clone(),
        ),
        ("signed-in /".to_string(), home, path.clone()),
        (
            "/leanprover-community?tab=results".to_string(),
            a.get("/leanprover-community?tab=results").await,
            path.clone(),
        ),
        (path.clone(), a.get(&path).await, path.clone()),
        (
            "/feed.xml".to_string(),
            a.get("/feed.xml").await,
            url.clone(),
        ),
        (
            "/sitemap.xml".to_string(),
            sitemap,
            "/sitemaps/".to_string(),
        ),
        (shard.clone(), a.get(&shard).await, url.clone()),
        (
            "/llms.txt".to_string(),
            a.get("/llms.txt").await,
            "https://qedsquare.com/index.md".to_string(),
        ),
        (
            "/index.md".to_string(),
            a.get("/index.md").await,
            url.clone(),
        ),
        (
            "/data/theorems.jsonl".to_string(),
            a.get("/data/theorems.jsonl").await,
            url.clone(),
        ),
        ("MCP resources/list".to_string(), mcp, url.clone()),
    ];
    for (what, r, want) in pages.drain(..) {
        assert_eq!(r.status, StatusCode::OK, "{what}: {}", r.body);
        assert!(!r.body.contains("/t/"), "{what} links to a /t/ address");
        assert!(r.body.contains(&want), "{what} names {want}");
    }

    // An agent reads the theorem at the address resources/list gave it.
    let read = a
        .req(
            "POST",
            "/mcp",
            &[
                ("content-type", "application/json"),
                ("accept", "application/json, text/event-stream"),
            ],
            Some(
                &serde_json::json!({"jsonrpc": "2.0", "id": 2, "method": "resources/read", "params": {"uri": url}})
                    .to_string(),
            ),
        )
        .await;
    let v: serde_json::Value = serde_json::from_str(&read.body).expect("json");
    assert!(
        v["result"]["contents"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains(name.as_str())),
        "{}",
        read.body
    );

    // Cards and the theorem page link their owner and repository on QED. The one link to the
    // source is the theorem page's own, marked `data-source`.
    for p in ["/explore", "/leanprover-community?tab=results"] {
        let r = a.get(p).await;
        let cards = cards(&r.body);
        assert!(!cards.is_empty(), "{p} shows results");
        for card in cards {
            assert_eq!(github_hrefs(card), Vec::<String>::new(), "{p}: {card}");
        }
        assert!(
            r.body.contains("href=\"/leanprover-community/mathlib4\""),
            "{p} links the repository's page"
        );
    }
    // Besides its source, the theorem page links only the commits it was built from, the
    // provenance every entry shows, and the site's own repository in the footer.
    let r = a.get(&path).await;
    let github = github_hrefs(&r.body);
    let sources: Vec<&String> = github
        .iter()
        .filter(|t| t.contains("data-source"))
        .collect();
    assert_eq!(sources.len(), 1, "{path}: {github:?}");
    assert!(sources[0].contains("/blob/"), "{path}: {github:?}");
    for t in &github {
        assert!(
            t.contains("data-source")
                || t.contains("/commit/")
                || t.contains("href=\"https://github.com/stubbi/qed\""),
            "{path}: {t}"
        );
    }
    // The owner and the repository above the name.
    let place = r
        .body
        .split("<p class=\"th-crumb\">")
        .nth(1)
        .and_then(|p| p.split("</p>").next())
        .expect("the theorem's place");
    assert!(github_hrefs(place).is_empty(), "{path}: {place}");
    assert!(
        r.body.contains("href=\"/leanprover-community/mathlib4\""),
        "{path} links the repository's page"
    );
    db.drop().await;
}

/// A public run of Mathlib with this id, a copy of its newest seeded run that finished just now.
async fn run(pool: &PgPool, id: &str) -> Uuid {
    let id = Uuid::parse_str(id).expect("a run id");
    sqlx::query(
        "insert into verifications (id, build_id, environment_id, verifier_version, started_at,
                                    finished_at, result, reason, kernels, stats, attestation,
                                    attestation_sha256)
         select $1, v.build_id, v.environment_id, v.verifier_version,
                now() - interval '95 seconds', now(), v.result, v.reason, v.kernels, v.stats,
                v.attestation, md5($1::text)
         from verifications v join builds b on b.id = v.build_id
         join projects p on p.id = b.project_id
         where p.slug = 'mathlib' and v.visibility = 'public' and v.result = 'pass'
         order by v.finished_at desc limit 1",
    )
    .bind(id)
    .execute(pool)
    .await
    .expect("insert run");
    id
}

#[tokio::test]
async fn runs_live_at_short_addresses() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let full = "d88c56c2-2f6f-4bf8-a475-a901e8673f15";
    run(&db.pool, full).await;

    // Even an export check mistakenly marked public must not make an older run's short
    // address ambiguous, or appear itself under a run id or a verification id.
    let verified = Uuid::parse_str("d88c56c2-aaaa-4000-8000-000000000001").unwrap();
    let sealed = Uuid::parse_str("d88c56c2-bbbb-4000-8000-000000000001").unwrap();
    let running = Uuid::parse_str("d88c56c2-cccc-4000-8000-000000000001").unwrap();
    sqlx::query(
        "insert into verifications (id, kind, verifier_version, started_at, finished_at, result,
                                    attestation, attestation_sha256)
         values ($1, 'export', 'test', now(), now(), 'pass', '{}', 'export')",
    )
    .bind(verified)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into runs (id, kind, state, verification_id)
         values ($1, 'export', 'finished', $2), ($3, 'export', 'running', null)",
    )
    .bind(sealed)
    .bind(verified)
    .bind(running)
    .execute(&db.pool)
    .await
    .unwrap();
    use qed_core::read::verifications;
    assert!(
        verifications::of_run(&db.pool, sealed)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        verifications::unsealed_run(&db.pool, running)
            .await
            .unwrap()
            .is_none()
    );
    for id in [verified, sealed, running] {
        for path in [format!("/runs/{id}"), format!("/api/v1/verifications/{id}")] {
            assert_eq!(a.get(&path).await.status, StatusCode::NOT_FOUND, "{path}");
        }
    }

    let r = a.get("/runs/d88c56c2").await;
    check_head("/runs/d88c56c2", &r, false);
    assert_eq!(
        attr(&r.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/runs/d88c56c2")
    );
    assert!(
        r.body.contains("href=\"/runs/d88c56c2/attestation.json\""),
        "the run page links its record at its own address"
    );
    assert!(!r.body.contains("/v/"), "the run page links no /v/ address");
    // The full id, with or without hyphens and in any case, names the same run.
    for path in [
        format!("/runs/{full}"),
        "/runs/D88C56C22F6F4BF8A475A901E8673F15".to_string(),
        "/runs/d88c56c2/attestation.json".to_string(),
    ] {
        assert_eq!(a.get(&path).await.status, StatusCode::OK, "{path}");
    }
    // Too short, or not hex: no run.
    for path in ["/runs/d88c56c", "/runs/zzzzzzzz", "/runs/00000000"] {
        assert_eq!(a.get(path).await.status, StatusCode::NOT_FOUND, "{path}");
    }

    // The old addresses move to the new ones, with what follows the id.
    for (from, to) in [
        (format!("/v/{full}"), "/runs/d88c56c2"),
        (
            format!("/v/{full}/steps/1/log.txt"),
            "/runs/d88c56c2/steps/1/log.txt",
        ),
        (
            format!("/v/{full}/attestation.json"),
            "/runs/d88c56c2/attestation.json",
        ),
        (format!("/v/{full}/events"), "/runs/d88c56c2/events"),
    ] {
        let r = a.get(&from).await;
        assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT, "{from}");
        assert_eq!(location(&r), to, "{from}");
    }

    // Two runs that share their first 8 hex digits: the short address lists both, each at the
    // shortest address that tells them apart.
    run(&db.pool, "d88c56c2-0000-4000-8000-000000000001").await;
    let r = a.get("/runs/d88c56c2").await;
    assert_eq!(r.status, StatusCode::MULTIPLE_CHOICES, "{}", r.body);
    assert!(r.body.contains("href=\"/runs/d88c56c22\""), "{}", r.body);
    assert!(r.body.contains("href=\"/runs/d88c56c20\""), "{}", r.body);
    // The list is a page of its own, never indexed: the head passes as on any page, with
    // `noindex` in the markup and the header, and the heading names the choice.
    check_head(
        "/runs/d88c56c2",
        &Resp {
            status: StatusCode::OK,
            headers: r.headers.clone(),
            body: r.body.clone(),
            bytes: r.bytes,
            millis: r.millis,
        },
        false,
    );
    assert!(
        r.body
            .contains("2 runs have an id that starts with d88c56c2"),
        "{}",
        r.body
    );
    // An old address moves to the shortest address that is still its own.
    let r = a.get(&format!("/v/{full}")).await;
    assert_eq!(r.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(location(&r), "/runs/d88c56c22");
    let r = a.get("/runs/d88c56c2/steps/1/log.txt").await;
    assert_eq!(r.status, StatusCode::MULTIPLE_CHOICES);
    assert!(r.body.contains("href=\"/runs/d88c56c22/steps/1/log.txt\""));
    let r = a.get("/runs/d88c56c22").await;
    check_head("/runs/d88c56c22", &r, false);
    assert_eq!(
        attr(&r.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/runs/d88c56c22")
    );

    // Lists link runs at their first 8 hex digits, which here lead to the list of both.
    let path = "/leanprover-community/mathlib4/-/runs";
    let r = a.get(path).await;
    check_head(path, &r, false);
    assert_eq!(
        r.body.matches("href=\"/runs/d88c56c2\"").count(),
        2,
        "{}",
        r.body
    );
    assert!(!r.body.contains("/v/"), "{path} links a /v/ address");
    // Each run is named as on its own page and on a theorem's Runs tab.
    let titled = [
        "First verification",
        "Re-check",
        "New commit",
        "Verification",
    ]
    .iter()
    .any(|t| r.body.contains(&format!("href=\"/runs/d88c56c2\">{t}</a>")));
    assert!(titled, "{path} names no run: {}", r.body);
    db.drop().await;
}

#[tokio::test]
async fn projects_have_pages() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    seed_addresses(&db.pool).await;
    run(&db.pool, "d88c56c2-2f6f-4bf8-a475-a901e8673f15").await;
    let name: String = sqlx::query_scalar(
        "select t.name from theorems t join projects p on p.id = t.project_id
         where p.slug = 'mathlib' and t.status = 'verified' and t.visibility = 'public'
         order by t.first_verified_at desc, t.id desc limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a verified Mathlib theorem");

    let path = "/leanprover-community/mathlib4";
    let r = a.get(path).await;
    check_head(path, &r, true);
    assert_eq!(
        attr(&r.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/leanprover-community/mathlib4")
    );
    assert!(
        r.body
            .contains(&format!("href=\"{path}/{}\"", qed_web::util::seg(&name))),
        "{path} lists {name}"
    );
    assert!(r.body.contains("\"SoftwareSourceCode\""), "{}", r.body);
    assert!(
        r.body
            .contains("\"codeRepository\":\"https://github.com/leanprover-community/mathlib4\""),
        "{}",
        r.body
    );
    assert!(r.body.contains(&format!("href=\"{path}/-/runs\"")));
    assert!(
        r.body.contains("href=\"/runs/d88c56c2\""),
        "the latest run bar links the newest run"
    );
    // As on a theorem's page: one status mark and its word, the newest run with a plain date,
    // no kernel strip, and the tabs.
    assert_eq!(r.body.matches("class=\"th-pill").count(), 1, "{}", r.body);
    assert!(
        r.body
            .contains("<span class=\"th-pill\"><i aria-hidden=\"true\"></i>Verified</span>"),
        "{}",
        r.body
    );
    let day = qed_web::util::day(&chrono::Utc::now());
    assert!(
        r.body.contains("class=\"mono\">run d88c56c2</a> · <time")
            && r.body.contains(&format!("\">{day}</time>")),
        "the run bar names the run and its day: {}",
        r.body
    );
    assert!(!r.body.contains("UTC</time>"), "{}", r.body);
    assert!(!r.body.contains("class=\"strip"), "{}", r.body);
    assert!(
        r.body.contains(&format!(
            "<a href=\"{path}\" aria-current=\"page\">Results <span class=\"th-n\">"
        )),
        "{}",
        r.body
    );
    assert!(
        r.body.contains(&format!(
            "<a href=\"{path}/-/runs\">Runs <span class=\"th-n\">"
        )),
        "{}",
        r.body
    );
    let runs = a.get(&format!("{path}/-/runs")).await;
    assert!(
        runs.body.contains(&format!(
            "<a href=\"{path}/-/runs\" aria-current=\"page\">Runs <span class=\"th-n\">"
        )),
        "{}",
        runs.body
    );
    assert!(
        runs.body
            .contains("<h1 id=\"h-name\">mathlib4 <span class=\"th-pill\">")
    );
    assert!(r.body.contains("href=\"/leanprover-community\""));

    // The one link to the source is the project's repository.
    let sources: Vec<String> = github_hrefs(&r.body)
        .into_iter()
        .filter(|t| !t.contains("href=\"https://github.com/stubbi/qed\""))
        .collect();
    assert_eq!(sources.len(), 1, "{sources:?}");
    assert!(sources[0].contains("data-source"), "{sources:?}");

    // A repository with several Lake projects lists the others.
    let r = a.get("/stubbi/qed-examples").await;
    check_head("/stubbi/qed-examples", &r, true);
    assert!(
        r.body
            .contains("href=\"/stubbi/qed-examples/Registry.total\"")
    );
    assert!(
        r.body.contains(
            "href=\"/stubbi/qed-examples/registry\" title=\"stubbi/qed-examples/registry\" \
             aria-label=\"stubbi/qed-examples/registry\">registry</a>"
        ),
        "the sidebar names a sibling by its directory: {}",
        r.body
    );
    let r = a.get("/stubbi/qed-examples/registry").await;
    check_head("/stubbi/qed-examples/registry", &r, true);
    assert!(r.body.contains("href=\"/stubbi/qed-examples\""));

    // A project with no verified result is not indexed.
    sqlx::query(
        "insert into projects (slug, source_id, name, repo_key)
         values ('stubbi.empty', (select source_id from projects where slug = 'mathlib'),
                 'empty', 'github.com/stubbi/empty')",
    )
    .execute(&db.pool)
    .await
    .expect("insert project");
    let r = a.get("/stubbi/empty").await;
    check_head("/stubbi/empty", &r, false);
    let r = a.get("/stubbi/empty/-/runs").await;
    check_head("/stubbi/empty/-/runs", &r, false);
    db.drop().await;
}

/// A project's page searches inside the project with the one search field: the search runs on
/// explore with the project as a filter, and the suggestions come from the project alone.
#[tokio::test]
async fn a_project_has_its_own_search() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    seed_addresses(&db.pool).await;
    let mathlib = "leanprover-community/mathlib4";
    let (own, own_word): (String, String) = sqlx::query_as(
        "select t.name, split_part(t.name, '.', -1) from theorems t
         join projects p on p.id = t.project_id
         where p.slug = 'mathlib' and t.status = 'verified' and t.visibility = 'public'
         order by t.first_verified_at desc, t.id desc limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a Mathlib theorem");
    let (other, other_address): (String, String) = sqlx::query_as(
        "select t.name, p.address from theorems t join projects p on p.id = t.project_id
         where p.slug <> 'mathlib' and p.visibility = 'public' and t.status = 'verified'
           and t.visibility = 'public'
         order by t.first_verified_at desc, t.id desc limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a theorem of another project");
    let other_href = format!("href=\"/{other_address}/{other}\"");

    // The field on the project's page.
    let r = a.get(&format!("/{mathlib}")).await;
    assert!(
        r.body.contains(">Search this project</label>"),
        "{}",
        r.body
    );
    assert!(
        r.body.contains(&format!(
            "<input type=\"hidden\" name=\"project\" value=\"{mathlib}\">"
        )),
        "{}",
        r.body
    );

    // Explore keeps to the project, says so, and lets the filter go.
    let q = |name: &str| name.replace('.', "%2E");
    let everywhere = a.get(&format!("/explore?q={}", q(&other))).await;
    assert!(everywhere.body.contains(&other_href), "{}", everywhere.body);
    let within = format!("/explore?q={}&project={mathlib}", q(&other));
    let r = a.get(&within).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(!r.body.contains(&other_href), "{within} lists {other}");
    assert!(r.body.contains(&format!("In {mathlib}")), "{}", r.body);
    assert!(
        r.body.contains(&format!(
            "<input type=\"hidden\" name=\"project\" value=\"{mathlib}\">"
        )),
        "the next search stays in the project"
    );
    let r = a
        .get(&format!("/explore?q={}&project={mathlib}", q(&own)))
        .await;
    assert!(
        // The name is encoded as a path segment: a Lean name may hold `'`.
        r.body.contains(&format!(
            "href=\"{}\"",
            qed_core::address::theorem_path(mathlib, &own)
        )),
        "{}",
        r.body
    );
    // Without words, the project's results are its page. An unknown project is no filter.
    let r = a.get(&format!("/explore?project={mathlib}")).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(location(&r), format!("/{mathlib}"));
    let r = a
        .get(&format!("/explore?q={}&project=nobody/nothing", q(&other)))
        .await;
    assert!(
        r.body.contains(&other_href),
        "an unknown project filters nothing"
    );

    // Suggestions from the project only, and searches that stay in it.
    let r = a
        .get(&format!(
            "/api/v1/suggest?q={}&project={mathlib}",
            q(&other)
        ))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    let names: Vec<&str> = v["theorems"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!names.contains(&other.as_str()), "{names:?}");
    let r = a
        .get(&format!("/api/v1/suggest?q={own_word}&project={mathlib}"))
        .await;
    let v: serde_json::Value = serde_json::from_str(&r.body).expect("json");
    for t in v["theorems"].as_array().into_iter().flatten() {
        assert_eq!(t["project"], "mathlib", "{t}");
    }
    for c in v["completions"].as_array().into_iter().flatten() {
        let url = c["url"].as_str().unwrap_or("");
        assert!(
            url.ends_with(&format!("&project={}", mathlib.replace('/', "%2F"))),
            "{url}"
        );
    }
    let r = a
        .get("/api/v1/suggest?q=prime&project=nobody/nothing")
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    db.drop().await;
}

/// The API and MCP find a theorem by the path of its page, as the site does, and every theorem
/// they return carries that path next to its URL.
#[tokio::test]
async fn the_api_finds_theorems_by_their_page_path() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let seeded = seed_addresses(&db.pool).await;
    let json = |r: &Resp| -> serde_json::Value {
        serde_json::from_str(&r.body).unwrap_or_else(|e| panic!("{e}: {}", r.body))
    };

    for (path, slug, name) in &seeded {
        let by_slug = a
            .get(&format!(
                "/api/v1/theorems/{}/{}",
                qed_web::util::seg(slug),
                qed_web::util::seg(name)
            ))
            .await;
        assert_eq!(by_slug.status, StatusCode::OK, "{path}: {}", by_slug.body);
        let by_path = a
            .get(&format!("/api/v1/theorems/by-path/{}", &path[1..]))
            .await;
        assert_eq!(by_path.status, StatusCode::OK, "{path}: {}", by_path.body);
        assert_eq!(by_path.body, by_slug.body, "{path}");
        let v = json(&by_path);
        assert_eq!(v["path"], path.as_str());
        assert_eq!(v["url"], format!("https://qedsquare.com{path}"));
        assert_eq!(v["badge"], format!("https://qedsquare.com/badge{path}.svg"));

        // MCP takes the same path, with or without its leading slash, or the whole URL on any
        // host spelling the site answers on.
        for given in [
            path.clone(),
            path[1..].to_string(),
            format!("https://qedsquare.com{path}"),
            format!("https://www.qedsquare.com{path}"),
            format!("http://qedsquare.com{path}"),
            format!("https://qed.so{path}"),
            format!("qedsquare.com{path}"),
        ] {
            let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": {"name": "get_theorem", "arguments": {"path": given}}});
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
            let out = &json(&r)["result"]["structuredContent"];
            assert_eq!(out["name"], name.as_str(), "{given}: {out}");
            assert_eq!(out["path"], path.as_str(), "{given}");
        }
    }

    // Search results carry the path next to the URL, and the path finds the same theorem.
    let list = json(&a.get("/api/v1/theorems?limit=5").await);
    let items = list["items"].as_array().expect("items");
    assert!(!items.is_empty(), "{list}");
    for item in items {
        let path = item["path"].as_str().expect("path");
        assert_eq!(
            item["url"],
            format!("https://qedsquare.com{path}"),
            "{item}"
        );
        let found = json(&a.get(&format!("/api/v1/theorems/by-path{path}")).await);
        assert_eq!(found["slug"], item["slug"], "{path}");
    }

    // Owner and repository in another case resolve to the same record.
    let r = a
        .get("/api/v1/theorems/by-path/Stubbi/QED-Examples/Registry.total")
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(json(&r)["path"], "/stubbi/qed-examples/Registry.total");

    // A URL on another host is not read as a path on QED.
    let body = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "get_theorem", "arguments": {"path": "https://example.com/stubbi/qed-examples/Registry.total"}}});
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
    let e = &json(&r)["result"]["structuredContent"]["error"];
    assert_eq!(e["code"], "not_found", "{e}");
    assert!(
        e["message"]
            .as_str()
            .is_some_and(|m| m.contains("is not an address on QED")),
        "{e}"
    );

    // A project's page, a missing name and an unknown path each say what went wrong.
    for (path, says) in [
        (
            "stubbi/qed-examples",
            "is the page of the project stubbi/qed-examples",
        ),
        (
            "stubbi/qed-examples/No.such_name",
            "QED has no theorem No.such_name",
        ),
        ("nobody/nothing/X", "QED has no page at /nobody/nothing/X"),
    ] {
        let r = a.get(&format!("/api/v1/theorems/by-path/{path}")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{path}");
        let e = &json(&r)["error"];
        assert_eq!(e["code"], "not_found", "{path}");
        assert!(
            e["message"].as_str().is_some_and(|m| m.contains(says)),
            "{path}: {e}"
        );
        assert!(
            e["next"].as_str().is_some_and(|n| !n.is_empty()),
            "{path}: {e}"
        );
    }
    db.drop().await;
}

#[tokio::test]
async fn address_functions_resolve_names_in_their_own_schema() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let _site = app(&db.pool).await;
    // The worker inserts runs and projects under its own role; the triggers must not read its
    // search_path.
    for function in [
        "project_address",
        "projects_set_address",
        "web_project_runs_add",
    ] {
        let config: Option<Vec<String>> = sqlx::query_scalar(
            "select p.proconfig from pg_proc p
             where p.proname = $1 and p.pronamespace = current_schema()::regnamespace",
        )
        .bind(function)
        .fetch_one(&db.pool)
        .await
        .expect("function");
        assert!(
            config
                .unwrap_or_default()
                .iter()
                .any(|c| c.starts_with("search_path=pg_catalog,")),
            "{function} has no pinned search_path"
        );
    }
    db.drop().await;
}
