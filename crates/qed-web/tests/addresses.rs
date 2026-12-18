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
        .split("<p class=\"qa-label rc-where\">")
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
