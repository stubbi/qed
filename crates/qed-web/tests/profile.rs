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
    assert!(
        p.body
            .contains("<h1 class=\"pf-name\">leanprover-community</h1>")
    );
    assert!(p.body.contains("Not claimed yet"));
    assert!(
        p.body.contains("href=\"/leanprover-community/mathlib4\""),
        "a project links its page on QED"
    );
    assert!(
        p.body
            .contains("href=\"https://github.com/leanprover-community\"")
    );
    assert!(p.body.contains("class=\"xp-card\""));
    assert!(
        p.body
            .contains("<a href=\"/api/v1/accounts/leanprover-community\">JSON</a>")
    );
    assert!(p.body.contains("\"@type\":\"ProfilePage\""));
    assert!(
        !p.body.contains("github.com/leanprover/cslib"),
        "cslib belongs to leanprover"
    );
    assert!(
        p.bytes < 49_152,
        "/leanprover-community weighs {} bytes",
        p.bytes
    );

    // The next page of results is reachable and not indexed.
    let results = a.get("/leanprover-community?tab=results").await;
    let next = attr(&results.body, "<p class=\"pf-next\"><a href=\"")
        .map(unescape)
        .expect("a second page");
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
            .contains("(https://qedsquare.com/lefttosolve2/open-math-agents/")
    );

    // Explore and the theorem page link each result to its owner.
    let explore = a.get("/explore").await;
    assert!(explore.body.contains("href=\"/lefttosolve2\""));
    let theorem = a
        .get("/leanprover-community/mathlib4/Nat.exists_infinite_primes")
        .await;
    assert!(
        theorem
            .body
            .contains("<a href=\"/leanprover-community\">leanprover-community</a>")
    );

    let sitemap = sitemap_profiles(&a).await;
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
    // The reserved name is nobody's profile at the root, the owner's included.
    let root = a.get("/learn").await;
    assert_eq!(root.status, StatusCode::NOT_FOUND);
    assert!(!root.body.contains("pf-name"));
    db.drop().await;
}

// ---------------------------------------------------------------------------------------------
// The profile of an account: the side column, the overview, the tabs and the citation.

const SESSION: &str = "__Host-qed-workspace";

/// An account `handle` called `name`, with a session; returns its id and the session cookie.
async fn account(pool: &sqlx::PgPool, handle: &str, name: &str) -> (uuid::Uuid, String) {
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(name)
    .fetch_one(pool)
    .await
    .unwrap();
    let secret = format!("{id}{id}").replace('-', "");
    qed_core::db::signin::start_session(
        pool,
        id,
        &qed_core::sha256_hex(handle.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    (id, format!("{SESSION}={secret}"))
}

/// Ada: a full profile with a picture, two claimed GitHub owners, two followers and one follow.
async fn ada(pool: &sqlx::PgPool) -> (uuid::Uuid, String, String) {
    let (id, cookie) = account(pool, "ada-l", "Ada Lovelace").await;
    qed_core::db::profiles::save(
        pool,
        id,
        &qed_core::db::profiles::Fields {
            biography: "Writes Lean proofs about lists & sums.".into(),
            affiliation: "Analytical Engines Ltd".into(),
            location: "London".into(),
            website: Some("https://ada.example.org/notes".into()),
            orcid: Some("0000-0002-1825-0097".into()),
            pinned: vec![],
        },
    )
    .await
    .unwrap();
    for login in ["leanprover-community", "lefttosolve2"] {
        sqlx::query(
            "insert into owner_claims (login, identity_id, github_id) values ($1, $2, '9')",
        )
        .bind(login)
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    }
    let square = std::fs::read(format!(
        "{}/tests/fixtures/avatars/square.png",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let pic = qed_web::avatar::normalise(&square).unwrap();
    qed_core::db::avatars::put(
        pool,
        &qed_core::db::avatars::AvatarOwner::Identity(id),
        qed_core::db::avatars::Source::Upload,
        &pic,
    )
    .await
    .unwrap();
    for (h, n) in [("noor", "Noor"), ("emmy", "Emmy Noether")] {
        let (f, _) = account(pool, h, n).await;
        assert!(
            qed_core::db::follows::follow(pool, f, "ada-l")
                .await
                .unwrap()
        );
    }
    assert!(
        qed_core::db::follows::follow(pool, id, "physlib-owner")
            .await
            .unwrap()
    );
    (id, cookie, format!("/ada-l/avatar/{}.png", pic.sha256))
}

fn between<'a>(html: &'a str, start: &str, end: &str) -> &'a str {
    html.split(start)
        .nth(1)
        .and_then(|s| s.split(end).next())
        .unwrap_or("")
}

#[tokio::test]
async fn an_account_profile_shows_who_it_is_and_what_qed_verified() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me, avatar) = ada(&db.pool).await;

    let p = a.get("/ada-l").await;
    check_head("/ada-l", &p, true);
    let b = &p.body;
    assert!(b.contains("<h1 class=\"pf-name\">Ada Lovelace</h1>"), "{b}");
    // The side column shows the entry `cite.bib` serves, note and all.
    let bib = a.get("/ada-l/cite.bib").await.body;
    assert!(bib.contains("note = {Accessed "), "{bib}");
    assert!(
        b.contains(&format!("<pre>{}</pre>", bib.replace('&', "&amp;"))),
        "{bib}\n{b}"
    );
    assert!(b.contains("<p class=\"pf-handle\">ada-l</p>"));
    assert!(b.contains("<p class=\"pf-bio\">Writes Lean proofs about lists &"));
    for fact in [
        "Analytical Engines Ltd",
        "London",
        "href=\"https://ada.example.org/notes\" rel=\"me ugc nofollow\"",
        "href=\"https://orcid.org/0000-0002-1825-0097\"",
        "Joined",
    ] {
        assert!(b.contains(fact), "{fact}");
    }
    // The picture beside the name, served by QED; no image from another host.
    assert!(
        b.contains(&format!(
            "<img class=\"pf-avatar\" src=\"{avatar}\" alt=\"\""
        )),
        "{b}"
    );
    assert!(!b.contains("src=\"http"));
    // Follower and following counts equal the database and link to their lists.
    let followers = qed_core::db::follows::followers_of(&db.pool, Some(id), "ada-l")
        .await
        .unwrap();
    let following = qed_core::db::follows::following_count(&db.pool, id)
        .await
        .unwrap();
    assert_eq!((followers, following), (2, 1));
    assert!(b.contains("<a href=\"/ada-l?tab=followers\"><b>2</b> followers</a>"));
    assert!(b.contains("<a href=\"/ada-l?tab=following\"><b>1</b> following</a>"));
    // Others see the follow form; the owner's own view says Edit profile.
    assert!(b.contains("data-follow=\"ada-l\""));
    assert!(!b.contains(">Edit profile<"));
    let own = a
        .req(
            "GET",
            "/ada-l",
            &[("accept", "text/html"), ("cookie", &me)],
            None,
        )
        .await;
    assert!(
        own.body
            .contains("<a class=\"pf-edit\" href=\"/settings#profile\">Edit profile</a>")
    );
    assert_eq!(own.headers[header::CACHE_CONTROL], "private, no-store");

    // The four numbers come from the summary.
    let logins = vec![
        "leanprover-community".to_string(),
        "lefttosolve2".to_string(),
    ];
    let s = qed_core::read::owners::summary(&db.pool, &logins, Some(id))
        .await
        .unwrap();
    assert!(s.verified > 0 && s.uses > 0, "{s:?}");
    let stats = between(b, "<dl class=\"pf-stats\">", "</dl>");
    let numbers: Vec<i64> = stats
        .split("data-n=\"")
        .skip(1)
        .filter_map(|x| x.split('"').next()?.parse().ok())
        .collect();
    assert_eq!(numbers, vec![s.verified, s.conditional, s.uses]);
    // The description counts what the first number counts.
    assert!(s.verified < 1000, "{s:?}");
    assert!(
        b.contains(&format!(". {} verified Lean result", s.verified)),
        "{b}"
    );
    let last = s
        .last_checked
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert!(stats.contains(&format!("datetime=\"{last}\"")), "{stats}");

    // The activity grid: one round cell per day since the first result, at most a year.
    let first: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "select min(t.first_verified_at) from theorems t join projects p on p.id = t.project_id
         where split_part(p.repo_key, '/', 2) in ('leanprover-community', 'lefttosolve2')
           and t.status in ('verified', 'conditional') and t.visibility = 'public'",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let days = (chrono::Utc::now().date_naive() - first.date_naive()).num_days() + 1;
    let grid = between(b, "<div class=\"pf-grid\"", "</div>");
    assert!(grid.contains("role=\"img\""));
    assert_eq!(grid.matches("<i").count() as i64, days.min(365), "{grid}");
    assert!(b.contains("results first verified on"));

    // Pinned: none chosen, so the most used, labelled as such.
    assert!(b.contains("<h2 id=\"pf-pins\">Most used</h2>"));
    let shown: Vec<&str> = between(b, "<ol class=\"xp-list pf-pins\">", "</ol>")
        .split("<li class=\"xp-card\">")
        .skip(1)
        .collect();
    assert!(!shown.is_empty() && shown.len() <= 6);
    // Once pinned, the pins.
    let pin: uuid::Uuid = sqlx::query_scalar(
        "select t.id from theorems t join projects p on p.id = t.project_id
         where p.repo_key like 'github.com/lefttosolve2/%' and t.status = 'verified' limit 1",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    qed_core::db::profiles::set_pins(&db.pool, id, &[pin])
        .await
        .unwrap();
    let pinned = a.get("/ada-l").await.body;
    assert!(pinned.contains("<h2 id=\"pf-pins\">Pinned</h2>"));
    // The API says what the page says of each pin: its status and the dates of its runs.
    let api: serde_json::Value =
        serde_json::from_str(&a.get("/api/v1/accounts/ada-l").await.body).unwrap();
    let pins = api["pinned"].as_array().expect("pinned");
    assert_eq!(pins.len(), 1, "{api}");
    assert_eq!(pins[0]["status"], "verified");
    assert!(pins[0]["last_verified_at"].is_string(), "{api}");
    assert!(pins[0]["first_verified_at"].is_string(), "{api}");
    // So do the newest results of a feed event.
    let feed: serde_json::Value =
        serde_json::from_str(&a.get("/api/v1/feed?tab=all").await.body).unwrap();
    let first = feed["events"][0]["first"].as_array().expect("first");
    assert!(!first.is_empty(), "{feed}");
    for t in first {
        assert!(t["status"].is_string(), "{t}");
        assert!(t["last_verified_at"].is_string(), "{t}");
    }
    // A result of a project that is not public cannot be pinned.
    let hide = |v: &'static str| {
        sqlx::query(
            "update projects set visibility = $1
             where id = (select project_id from theorems where id = $2)",
        )
        .bind(v)
        .bind(pin)
    };
    hide("private").execute(&db.pool).await.unwrap();
    assert!(
        qed_core::db::profiles::eligible_among(&db.pool, id, &[pin])
            .await
            .unwrap()
            .is_empty()
    );
    let (choices, _) = qed_core::db::profiles::pinnable(&db.pool, id, 1000, 0)
        .await
        .unwrap();
    assert!(choices.iter().all(|c| c.id != pin));
    hide("public").execute(&db.pool).await.unwrap();

    // Tabs are links, the current one marked.
    assert!(b.contains("<a href=\"/ada-l\" aria-current=\"page\">Overview</a>"));
    let results = a.get("/ada-l?tab=results").await;
    check_head("/ada-l?tab=results", &results, true);
    assert_eq!(
        attr(&results.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/ada-l?tab=results")
    );
    assert!(
        results
            .body
            .contains("href=\"/ada-l?tab=results\" aria-current=\"page\">Results")
    );
    assert_eq!(results.body.matches("<li class=\"xp-card\">").count(), 20);
    let next = attr(&results.body, "<p class=\"pf-next\"><a href=\"")
        .map(unescape)
        .expect("a second page");
    assert!(next.starts_with("/ada-l?tab=results&after="), "{next}");
    let page2 = a.get(&next).await;
    check_head(&next, &page2, false);
    assert!(page2.body.contains("<li class=\"xp-card\">"));
    let projects = a.get("/ada-l?tab=projects").await;
    check_head("/ada-l?tab=projects", &projects, true);
    assert!(projects.body.contains("open-math-agents"));
    let list = a.get("/ada-l?tab=followers").await;
    check_head("/ada-l?tab=followers", &list, false);
    assert!(list.body.contains("Emmy Noether") && list.body.contains("href=\"/noor\""));
    let follows = a.get("/ada-l?tab=following").await;
    assert!(follows.body.contains("href=\"/physlib-owner\""));

    // Old addresses of later pages go to the Results tab.
    let old = a.get("/ada-l?after=abc").await;
    assert_eq!(old.status, StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        old.headers[header::LOCATION],
        "/ada-l?tab=results&after=abc"
    );
    // The old addresses of the tabs move to `?tab=`, with their cursor.
    for (from, to) in [
        ("/ada-l/results?after=abc", "/ada-l?tab=results&after=abc"),
        ("/ada-l/followers", "/ada-l?tab=followers"),
        ("/@ada-l/following", "/ada-l?tab=following"),
    ] {
        let old = a.get(from).await;
        assert_eq!(old.status, StatusCode::PERMANENT_REDIRECT, "{from}");
        assert_eq!(old.headers[header::LOCATION], to, "{from}");
    }

    // Structured data names the person and where else they are.
    let ld = between(b, "<script type=\"application/ld+json\">", "</script>");
    let ld: serde_json::Value = serde_json::from_str(ld).unwrap();
    let page = ld["@graph"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["@type"] == "ProfilePage")
        .expect("a ProfilePage");
    assert_eq!(page["mainEntity"]["@type"], "Person");
    assert_eq!(page["mainEntity"]["name"], "Ada Lovelace");
    assert_eq!(
        page["mainEntity"]["image"],
        format!("https://qedsquare.com{avatar}")
    );
    let same = page["mainEntity"]["sameAs"].to_string();
    assert!(same.contains("https://orcid.org/0000-0002-1825-0097"));
    // The website is the owner's word; sameAs names only accounts QED can point to.
    assert!(!same.contains("https://ada.example.org/notes"));

    assert!(p.bytes < 49_152, "/ada-l weighs {} bytes", p.bytes);
    db.drop().await;
}

#[tokio::test]
async fn profiles_can_be_cited_and_followed_in_a_feed_reader() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    ada(&db.pool).await;

    let bib = a.get("/ada-l/cite.bib").await;
    assert_eq!(bib.status, StatusCode::OK);
    assert!(
        bib.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("application/x-bibtex")
    );
    let t = bib.body.trim();
    assert!(t.starts_with("@misc{qed-ada-l,"), "{t}");
    assert_eq!(t.matches('@').count(), 1, "one entry: {t}");
    assert_eq!(t.matches('{').count(), t.matches('}').count(), "{t}");
    assert!(t.ends_with('}'));
    for field in [
        "author = {{Ada Lovelace}}",
        "title = {Verified Lean results of Ada Lovelace}",
        "publisher = {QED}",
        "url = {https://qedsquare.com/ada-l}",
        "note = {Accessed ",
    ] {
        assert!(t.contains(field), "{field} in {t}");
    }

    let csl = a.get("/ada-l/cite.json").await;
    assert_eq!(csl.status, StatusCode::OK);
    let v: serde_json::Value = serde_json::from_str(&csl.body).unwrap();
    assert_eq!(v[0]["type"], "dataset");
    assert_eq!(v[0]["title"], "Verified Lean results of Ada Lovelace");
    assert_eq!(v[0]["URL"], "https://qedsquare.com/ada-l");

    let feed = a.get("/ada-l/feed.xml").await;
    assert_eq!(feed.status, StatusCode::OK);
    assert!(
        feed.body
            .contains("<feed xmlns=\"http://www.w3.org/2005/Atom\"")
    );
    assert!(feed.body.contains("<entry>"));

    let page = a.get("/ada-l").await.body;
    assert!(page.contains("href=\"/ada-l/cite.bib\""));
    assert!(page.contains("href=\"/ada-l/feed.xml\""));

    // A tab QED does not have is the overview, as on GitHub.
    let unknown = a.get("/ada-l?tab=certificates").await;
    assert_eq!(unknown.status, StatusCode::OK);
    assert_eq!(
        attr(&unknown.body, "<link rel=\"canonical\" href=\""),
        Some("https://qedsquare.com/ada-l")
    );
    for missing in ["/ada-l/nothing", "/nobody-here?tab=results"] {
        assert_eq!(
            a.get(missing).await.status,
            StatusCode::NOT_FOUND,
            "{missing}"
        );
    }
    // Pages of the site keep their addresses under the profile routes.
    let pages = a.get("/sitemaps/pages.xml").await;
    assert_eq!(pages.status, StatusCode::OK);
    assert!(!pages.body.contains("pf-name"));
    db.drop().await;
}

#[tokio::test]
async fn unclaimed_owners_and_empty_accounts() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    let p = a.get("/lefttosolve2").await;
    check_head("/lefttosolve2", &p, true);
    assert!(p.body.contains("Not claimed yet"));
    assert!(
        p.body
            .contains("<a href=\"/auth\">Sign in with GitHub to claim it</a>")
    );
    assert!(!p.body.contains("Edit profile"));
    assert!(!p.body.contains("pf-bio"));
    assert!(!p.body.contains("Recent activity"));
    // No stored picture yet: initials on a colour of the login.
    assert!(p.body.contains("class=\"pf-avatar pf-initials pf-h"));
    assert!(!p.body.contains("src=\"http"));

    // QED does not know whether an owner nobody claimed is a person or an organisation.
    let ld = between(
        &p.body,
        "<script type=\"application/ld+json\">",
        "</script>",
    );
    let ld: serde_json::Value = serde_json::from_str(ld).unwrap();
    let page = ld["@graph"]
        .as_array()
        .unwrap()
        .iter()
        .find(|n| n["@type"] == "ProfilePage")
        .expect("a ProfilePage");
    assert_eq!(page["mainEntity"]["name"], "lefttosolve2");
    assert!(page["mainEntity"].get("@type").is_none(), "{page}");

    let (_, _) = account(&db.pool, "new-here", "New Here").await;
    let empty = a.get("/new-here").await;
    check_head("/new-here", &empty, false);
    assert!(empty.body.contains("New Here"));
    db.drop().await;
}

#[tokio::test]
async fn a_failed_check_moves_the_date_of_the_last_check() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, _, _) = ada(&db.pool).await;
    let logins = vec![
        "leanprover-community".to_string(),
        "lefttosolve2".to_string(),
    ];
    let before = qed_core::read::owners::summary(&db.pool, &logins, Some(id))
        .await
        .unwrap();
    let verified_before: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select max(last_verified_at) from web_project_stats")
            .fetch_one(&db.pool)
            .await
            .unwrap();

    // QED checks Mathlib again a day after anything else, and the run fails.
    let failed: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
             started_at, finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select candidate_id, build_id, environment_id, verifier_version,
                m.at + interval '1 day', m.at + interval '1 day 1 hour', 'fail', kernels,
                attestation, md5(random()::text), 'qed', kind
         from verifications v, (select max(finished_at) as at from verifications) m
         where v.build_id = (select b.id from builds b join projects p on p.id = b.project_id
                             where p.slug = 'mathlib' and b.toolchain = 'leanprover/lean4:v4.36.0')
         returning date_trunc('second', finished_at)",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    qed_core::read::stats::refresh(&db.pool).await.unwrap();

    let after = qed_core::read::owners::summary(&db.pool, &logins, Some(id))
        .await
        .unwrap();
    let last = after.last_checked.expect("a last check");
    assert!(
        before.last_checked.is_some_and(|b| b < last),
        "{before:?} {after:?}"
    );
    assert_eq!(chrono::SubsecRound::trunc_subsecs(last, 0), failed);
    // The run verified nothing new, so the verified numbers stay as they were.
    assert_eq!(
        (after.verified, after.conditional),
        (before.verified, before.conditional)
    );
    let verified_after: Option<chrono::DateTime<chrono::Utc>> =
        sqlx::query_scalar("select max(last_verified_at) from web_project_stats")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(verified_after, verified_before);

    let p = a.get("/ada-l").await;
    let stamp = failed.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    assert!(p.body.contains(&format!("datetime=\"{stamp}\"")), "{stamp}");
    db.drop().await;
}

#[tokio::test]
async fn people_lists_name_each_person_once_across_pages() {
    use qed_core::db::follows::{followers_page, following_page};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let pool = &db.pool;
    seed(pool).await;
    let (ada, _, _) = ada(pool).await;
    let (grace, _) = account(pool, "grace", "Grace Hopper").await;
    let noor: uuid::Uuid =
        sqlx::query_scalar("select id from identities where handle = 'qed:noor'")
            .fetch_one(pool)
            .await
            .unwrap();
    // Follows made under an old handle still name the same person.
    assert!(
        qed_core::db::follows::follow(pool, ada, "grace")
            .await
            .unwrap()
    );
    for (follower, old, who) in [
        (ada, "grace-old", grace),
        (noor, "ada-old", ada),
        (grace, "ada-l", ada),
    ] {
        sqlx::query(
            "insert into follows (follower_id, handle, identity_id, created_at)
             values ($1, $2, $3, now() - interval '1 day')
             on conflict do nothing",
        )
        .bind(follower)
        .bind(old)
        .bind(who)
        .execute(pool)
        .await
        .unwrap();
    }

    let all: Vec<String> = following_page(pool, ada, None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.handle)
        .collect();
    assert_eq!(all, vec!["grace", "physlib-owner"]);
    let mut paged = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = following_page(pool, ada, after.as_deref(), 1)
            .await
            .unwrap();
        let Some(p) = page.into_iter().next() else {
            break;
        };
        after = Some(p.handle.clone());
        paged.push(p.handle);
    }
    assert_eq!(paged, all);

    let all: Vec<String> = followers_page(pool, Some(ada), "ada-l", None, 50)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.handle)
        .collect();
    let mut sorted = all.clone();
    sorted.sort();
    assert_eq!(sorted, vec!["emmy", "grace", "noor"], "{all:?}");
    let mut paged = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = followers_page(pool, Some(ada), "ada-l", after.as_deref(), 1)
            .await
            .unwrap();
        let Some(p) = page.into_iter().next() else {
            break;
        };
        after = Some(p.handle.clone());
        paged.push(p.handle);
    }
    assert_eq!(paged, all);

    // The page shows each follower once, newest follow first.
    let a = app_seeded(pool, |_| {}).await;
    let list = a.get("/ada-l?tab=followers").await;
    assert_eq!(
        list.body.matches("href=\"/noor\"").count(),
        1,
        "{}",
        list.body
    );
    db.drop().await;
}
