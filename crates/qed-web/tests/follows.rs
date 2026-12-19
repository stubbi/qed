//! Following owners and accounts, and Home.
mod common;

use axum::http::{StatusCode, header};
use common::*;

async fn post(a: &App, path: &str, body: &str, cookie: &str) -> Resp {
    a.req(
        "POST",
        path,
        &[
            ("content-type", "application/x-www-form-urlencoded"),
            ("origin", "https://qedsquare.com"),
            ("cookie", cookie),
        ],
        Some(body),
    )
    .await
}

async fn get(a: &App, path: &str, cookie: &str) -> Resp {
    a.req(
        "GET",
        path,
        &[("accept", "text/html"), ("cookie", cookie)],
        None,
    )
    .await
}

/// An account with a session, and the cookie that carries it.
async fn signed_in(db: &Db, handle: &str, token: &str) -> (uuid::Uuid, String) {
    let id = account(db, handle).await;
    let secret = qed_core::sha256_hex(token.as_bytes());
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(token.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    (id, format!("__Host-qed-workspace={secret}"))
}

/// The three columns of the signed-in home, and its size.
fn assert_home(r: &Resp) {
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-store");
    assert!(r.headers[header::VARY].to_str().unwrap().contains("Cookie"));
    // The sideways row is a tab stop only where it scrolls, which the script decides; as sent it
    // is plain lists, so a wide screen has no stop on a block that does not scroll.
    assert!(r.body.contains("<div class=\"hm-row\">"));
    assert!(
        r.body
            .contains("<aside class=\"hm-work\" aria-label=\"Your work\">")
    );
    assert!(r.body.contains("<main id=\"main\""));
    assert!(
        r.body
            .contains("<aside class=\"hm-reg\" aria-label=\"Registry\">")
    );
    assert!(r.body.contains("<meta name=\"robots\" content=\"noindex"));
    assert!(r.bytes < 49_152, "home HTML: {} bytes", r.bytes);
    assert!(
        !r.body.contains("counted <time"),
        "no timestamp on the count"
    );
    assert!(
        !r.body.contains("class=\"strip"),
        "no kernel strip in the rows"
    );
}

fn current_tab(body: &str) -> &str {
    let i = body.find("aria-current=\"page\">").expect("a current tab") + 20;
    &body[i..i + body[i..].find('<').expect("label end")]
}

#[tokio::test]
async fn following_fills_home_and_the_mark_leads_there() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = signed_in(&db, "reader", "token").await;

    // Home moved to `/`.
    for cookie in ["", me.as_str()] {
        let old = get(&a, "/home", cookie).await;
        assert_eq!(old.status, StatusCode::PERMANENT_REDIRECT);
        assert_eq!(old.headers[header::LOCATION], "/");
    }
    let home = get(&a, "/", &me).await;
    assert_home(&home);
    // Someone new follows nobody: New across QED opens, and it has results.
    assert_eq!(current_tab(&home.body), "New across QED");
    assert!(home.body.contains("class=\"xp-card\""));
    assert!(home.body.contains("No projects yet."));
    assert!(home.body.contains("href=\"/workspace\">New proof</a>"));
    // People to follow are there while the feed has events.
    assert!(home.body.contains("People to follow"));
    assert!(
        home.body
            .contains("name=\"handle\" value=\"leanprover-community\"><input type=\"hidden\" name=\"follow\" value=\"1\"><input type=\"hidden\" name=\"back\" value=\"/\">"),
        "owners are suggested"
    );
    assert!(home.body.contains("verified Lean results"));
    assert!(
        home.body
            .contains("href=\"/explore?field=mathematics\">Mathematics</a>")
    );
    // A stored picture shows at 96 pixels in suggestions and feed rows; others keep initials.
    let sha = "a".repeat(64);
    sqlx::query(
        "insert into avatars (github_id, source, large, small, sha256)
         values ('leanprover-community', 'github', '\\x00', '\\x00', $1)",
    )
    .bind(&sha)
    .execute(&db.pool)
    .await
    .unwrap();
    let pictured = get(&a, "/", &me).await;
    let src = format!("<img class=\"hm-av\" src=\"/leanprover-community/avatar/{sha}-96.png\"");
    assert!(
        pictured.body.matches(&src).count() >= 2,
        "{}",
        pictured.body
    );
    assert!(pictured.body.contains("class=\"hm-av pf-initials"));
    // Signed out, `/` is the registry.
    let landing = get(&a, "/", "").await;
    assert_eq!(landing.status, StatusCode::OK);
    assert!(landing.body.contains("<h1>The proof registry</h1>"));
    assert!(!landing.body.contains("hm-work"));
    // No address of the home page is an error: repeated, unknown or broken parameters fall back.
    for odd in [
        "/?feed=you&feed=all",
        "/?feed=nonsense",
        "/?before=not-a-cursor",
        "/?%zz&feed",
        "/?utm_source=x&utm_source=y",
    ] {
        let out = get(&a, odd, "").await;
        assert_eq!(out.status, StatusCode::OK, "{odd} signed out");
        assert!(out.body.contains("<h1>The proof registry</h1>"), "{odd}");
        let r = get(&a, odd, &me).await;
        assert_home(&r);
    }
    assert_eq!(
        current_tab(&get(&a, "/?feed=you&feed=all", &me).await.body),
        "Your activity",
        "the first value counts"
    );
    assert_eq!(
        current_tab(&get(&a, "/?feed=nonsense", &me).await.body),
        "New across QED"
    );

    // An account cannot follow itself, by its handle or by an owner it claimed.
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('readers-org', $1, '77')",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    for me_too in ["reader", "Readers-Org"] {
        post(&a, "/follows", &format!("handle={me_too}&follow=1"), &me).await;
    }
    let mine: i64 = sqlx::query_scalar("select count(*) from follows where follower_id = $1")
        .bind(id)
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(mine, 0);

    let followed = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=1&back=%2F",
        &me,
    )
    .await;
    assert_eq!(followed.status, StatusCode::SEE_OTHER);
    assert_eq!(followed.headers[header::LOCATION], "/");
    let home = get(&a, "/", &me).await;
    assert_home(&home);
    assert_eq!(current_tab(&home.body), "Following");
    assert!(home.body.contains("new results verified in"));
    assert!(home.body.contains("leanprover-community/mathlib4"));
    assert!(home.body.contains("class=\"xp-card\""));
    assert!(
        !home
            .body
            .contains("name=\"handle\" value=\"leanprover-community\""),
        "an owner you follow is not suggested"
    );
    for (tab, label) in [("all", "New across QED"), ("you", "Your activity")] {
        let r = get(&a, &format!("/?feed={tab}"), &me).await;
        assert_home(&r);
        assert_eq!(current_tab(&r.body), label);
    }

    let who = get(&a, "/auth/me", &me).await;
    assert!(
        who.body.contains("\"follows\":[\"leanprover-community\"]"),
        "{}",
        who.body
    );
    let page = get(&a, "/leanprover-community", "").await;
    assert!(page.body.contains("<b>1</b> follower"));
    assert!(page.body.contains("data-follow=\"leanprover-community\""));

    // A return address on another host is never followed.
    let away = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2F%2Fevil.example",
        &me,
    )
    .await;
    assert_eq!(away.headers[header::LOCATION], "/leanprover-community");
    // Form decoding must not turn a return path into a browser-normalized host.
    for back in [
        "%2F%09%2Fevil.example",
        "%2F%0D%2Fevil.example",
        "%2F%0A%2Fevil.example",
        "%2F%5Cevil.example",
        "%2Fhome%00",
        "%2Fhome%20next",
    ] {
        let response = post(
            &a,
            "/follows",
            &format!("handle=leanprover-community&follow=0&back={back}"),
            &me,
        )
        .await;
        assert_eq!(response.status, StatusCode::SEE_OTHER, "{back}");
        assert_eq!(response.headers[header::LOCATION], "/leanprover-community");
    }
    let local = post(
        &a,
        "/follows",
        "handle=leanprover-community&follow=0&back=%2Fexplore%3Fq%3DLean%2520proof%23results",
        &me,
    )
    .await;
    assert_eq!(
        local.headers[header::LOCATION],
        "/explore?q=Lean%20proof#results"
    );
    assert_eq!(current_tab(&get(&a, "/", &me).await.body), "New across QED");

    // Without a session, following asks to sign in.
    assert_eq!(
        post(&a, "/follows", "handle=x&follow=1", "").await.headers[header::LOCATION],
        "/auth"
    );
    db.drop().await;
}

/// The left column: the projects of the owners an account claimed and of its own, their runs in
/// words with their kernel strips; and Your activity for a project published on QED.
#[tokio::test]
async fn home_shows_your_projects_and_their_runs() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = signed_in(&db, "maintainer", "token-m").await;
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('leanprover-community', $1, '88')",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    // A later run of Mathlib that one kernel rejected.
    sqlx::query(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
             started_at, finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select candidate_id, build_id, environment_id, verifier_version,
                now() - interval '1 hour', now(), 'fail',
                (select jsonb_agg(case when k->>'name' = 'nanoda'
                                       then jsonb_set(k, '{verdict}', '\"rejected\"') else k end)
                 from jsonb_array_elements(kernels) k),
                attestation, md5(random()::text), 'qed', kind
         from verifications v
         where v.build_id = (select b.id from builds b join projects p on p.id = b.project_id
                             where p.slug = 'mathlib' and b.toolchain = 'leanprover/lean4:v4.36.0')
         limit 1",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    // A project waiting for its first run.
    sqlx::query(
        "insert into candidates (source_id, external_id, kind, project_id, state)
         select source_id, 'waiting-1', 'build', id, 'queued' from projects where slug = 'mathlib'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let home = get(&a, "/", &me).await;
    assert_home(&home);
    assert!(!home.body.contains("No projects yet."));
    assert!(home.body.contains("leanprover-community/mathlib4"));
    assert!(home.body.contains("Recent runs"));
    assert!(
        home.body.contains("Rejected by one kernel"),
        "{}",
        home.body
    );
    assert!(home.body.contains("Passed"));
    assert!(home.body.contains(" · checked <time"));
    assert!(home.body.contains("<span class=\"hm-wait\">Queued</span>"));

    // A candidate in a run QED has no run record of is shown, never linked as a run.
    let stray: uuid::Uuid = sqlx::query_scalar(
        "insert into candidates (source_id, external_id, kind, project_id, state)
         select source_id, 'running-1', 'build', id, 'running' from projects where slug = 'mathlib'
         returning id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let home = get(&a, "/", &me).await;
    assert!(home.body.contains("<span class=\"hm-wait\">Running</span>"));
    assert!(!home.body.contains(&qed_core::address::run_path(stray)));

    // An account whose own QED project has a passing run sees it in Your activity.
    let (author, cookie) = signed_in(&db, "author", "token-a").await;
    sqlx::query("update projects set owner_id = $1 where slug = 'qed-dev-examples'")
        .bind(author)
        .execute(&db.pool)
        .await
        .unwrap();
    let you = get(&a, "/?feed=you", &cookie).await;
    assert_home(&you);
    assert_eq!(current_tab(&you.body), "Your activity");
    assert!(you.body.contains("new results verified in"), "{}", you.body);
    assert!(you.body.contains("qed-dev-examples"));
    // Its results beyond the two cards are on the account's results page.
    assert!(
        you.body
            .contains("<a href=\"/author?tab=results\">All results of author"),
        "{}",
        you.body
    );
    db.drop().await;
}

/// Each of your projects shows its own latest run, however busy your other projects are.
#[tokio::test]
async fn a_busy_project_does_not_hide_another_ones_latest_run() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let (id, me) = signed_in(&db, "busy", "token-b").await;
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('leanprover-community', $1, '89')",
    )
    .bind(id)
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query("update projects set owner_id = $1 where slug = 'qed-dev-examples'")
        .bind(id)
        .execute(&db.pool)
        .await
        .unwrap();
    let quiet = "<li><a href=\"/busy/qed-dev-examples\">QED development examples</a><span class=\"hm-sub\"><span class=\"hm-ok\"><i class=\"xp-mark\" aria-hidden=\"true\"></i>Passed</span> · ";
    assert!(get(&a, "/", &me).await.body.contains(quiet));
    // The owner's projects are checked 75 times after the examples' latest run: Mathlib and two
    // more repositories, five new builds each, five runs per build.
    sqlx::query(
        "insert into projects (source_id, slug, name, repo_url, repo_key)
         select source_id, 'busy-' || n, 'busy-' || n,
                'https://github.com/leanprover-community/busy-' || n,
                'github.com/leanprover-community/busy-' || n
         from projects, generate_series(1, 2) n where slug = 'mathlib'",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into builds (project_id, commit, environment_id, toolchain, created_at)
         select p.id, md5(p.slug || n) || substr(md5(p.slug || n), 1, 8), b.environment_id,
                b.toolchain, now() + make_interval(mins => n)
         from projects p
         cross join generate_series(1, 5) n
         cross join lateral (select b.* from builds b join projects m on m.id = b.project_id
                             where m.slug = 'mathlib' limit 1) b
         where p.slug in ('mathlib', 'busy-1', 'busy-2')",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    sqlx::query(
        "insert into verifications (build_id, environment_id, verifier_version, started_at,
             finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select nb.id, v.environment_id, v.verifier_version, now(),
                now() + make_interval(mins => k), 'pass', v.kernels, v.attestation,
                md5(nb.id::text || k), 'qed', v.kind
         from builds nb
         cross join generate_series(1, 5) k
         cross join lateral (
             select v.* from verifications v join builds b on b.id = v.build_id
             join projects p on p.id = b.project_id where p.slug = 'mathlib' limit 1) v
         where nb.created_at > now()",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let n: i64 = sqlx::query_scalar(
        "select count(*) from verifications v join builds b on b.id = v.build_id
         where b.created_at > now()",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    assert_eq!(n, 75);
    let home = get(&a, "/", &me).await;
    assert_home(&home);
    assert!(home.body.contains(quiet), "{}", home.body);
    // A failed newest run is named in words too, not left to look like an idle project.
    sqlx::query(
        "insert into verifications (build_id, environment_id, verifier_version, started_at,
             finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select v.build_id, v.environment_id, v.verifier_version, now(),
                now() + interval '1 day', 'fail', v.kernels, v.attestation, md5('failed'),
                'qed', v.kind
         from verifications v join builds b on b.id = v.build_id
         join projects p on p.id = b.project_id where p.slug = 'qed-dev-examples' limit 1",
    )
    .execute(&db.pool)
    .await
    .unwrap();
    let failed = "<li><a href=\"/busy/qed-dev-examples\">QED development examples</a><span class=\"hm-sub\"><span class=\"hm-bad\">Did not pass</span> · ";
    let home = get(&a, "/", &me).await;
    assert!(home.body.contains(failed), "{}", home.body);
    db.drop().await;
}

async fn account(db: &Db, handle: &str) -> uuid::Uuid {
    sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', $1, $2) returning id",
    )
    .bind(format!("qed:{handle}"))
    .bind(handle)
    .fetch_one(&db.pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn a_follow_follows_the_person() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let _a = app(&db.pool).await;
    let reader = account(&db, "reader").await;
    let alice = account(&db, "alice").await;
    assert!(
        qed_core::db::follows::follow(&db.pool, reader, "alice")
            .await
            .unwrap()
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        1
    );

    // Alice changes her handle, and someone else takes the old one.
    sqlx::query("update identities set handle = 'qed:alice2' where id = $1")
        .bind(alice)
        .execute(&db.pool)
        .await
        .unwrap();
    let newcomer = account(&db, "alice").await;

    assert_eq!(
        qed_core::db::follows::following(&db.pool, reader)
            .await
            .unwrap(),
        vec!["alice2".to_string()]
    );
    assert_eq!(
        qed_core::db::follows::followers(&db.pool, "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(newcomer), "alice")
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        qed_core::db::follows::following_count(&db.pool, reader)
            .await
            .unwrap(),
        1
    );

    // A follow of an owner nobody has claimed lands on the account that claims it later.
    qed_core::db::follows::follow(&db.pool, reader, "some-org")
        .await
        .unwrap();
    qed_core::db::signin::claim(&db.pool, alice, "some-org", "99")
        .await
        .unwrap();
    assert_eq!(
        qed_core::db::follows::followers_of(&db.pool, Some(alice), "alice2")
            .await
            .unwrap(),
        1,
        "one follower, counted once"
    );
    let stored: Option<uuid::Uuid> =
        sqlx::query_scalar("select identity_id from follows where handle = 'some-org'")
            .fetch_one(&db.pool)
            .await
            .unwrap();
    assert_eq!(stored, Some(alice));
    db.drop().await;
}

/// What the feed shows: results verified per project and day, runs that checked a project again,
/// and follows, newest first and paged by an opaque cursor.
#[tokio::test]
async fn feed_events_by_scope_and_page() {
    use qed_core::read::feed::{Cursor, Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let reader = account(&db, "reader").await;
    let b = account(&db, "b").await;
    for owner in ["leanprover-community", "lefttosolve2"] {
        assert!(
            qed_core::db::follows::follow(pool, reader, owner)
                .await
                .unwrap()
        );
    }

    // A sweep checks Mathlib again, and does not pass.
    let sweep: uuid::Uuid = sqlx::query_scalar(
        "insert into verifications (candidate_id, build_id, environment_id, verifier_version,
             started_at, finished_at, result, kernels, attestation, attestation_sha256, runner, kind)
         select candidate_id, build_id, environment_id, verifier_version,
                now() - interval '1 hour', now(), 'fail', kernels, attestation, md5(random()::text), 'qed', kind
         from verifications v
         where v.build_id = (select b.id from builds b join projects p on p.id = b.project_id
                             where p.slug = 'mathlib' and b.toolchain = 'leanprover/lean4:v4.36.0')
         returning id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    // A hidden result of a followed project never shows.
    sqlx::query(
        "update theorems set visibility = 'private'
         where id = (select t.id from theorems t join projects p on p.id = t.project_id
                     where p.slug = 'open-math-agents' order by t.first_verified_at desc limit 1)",
    )
    .execute(pool)
    .await
    .unwrap();

    let (all, next) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(next.is_none(), "one page holds everything");
    assert!(
        all.windows(2).all(|w| w[0].at() >= w[1].at()),
        "newest first: {all:#?}"
    );
    let mut owners = std::collections::BTreeSet::new();
    for e in &all {
        if let Event::Verified {
            owner,
            project,
            run_day,
            count,
            more_than,
            first,
            ..
        } = e
        {
            owners.insert(owner.clone());
            let n: i64 = sqlx::query_scalar(
                "select count(*) from theorems t join projects p on p.id = t.project_id
                 where p.slug = $1 and t.status in ('verified', 'conditional')
                   and t.visibility = 'public'
                   and (t.first_verified_at at time zone 'UTC')::date = $2",
            )
            .bind(project)
            .bind(run_day)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(*count, n, "{project} on {run_day}");
            assert!(!more_than);
            assert!(!first.is_empty() && first.len() <= 2);
            for t in first {
                assert_eq!(&t.project_slug, project);
                assert_eq!(t.first_verified_at.unwrap().date_naive(), *run_day);
            }
        }
    }
    assert_eq!(
        owners.into_iter().collect::<Vec<_>>(),
        ["leanprover-community", "lefttosolve2"]
    );
    let checked: Vec<_> = all
        .iter()
        .filter_map(|e| match e {
            Event::CheckedAgain {
                project,
                run_id,
                passed,
                toolchain,
                ..
            } => Some((project.as_str(), *run_id, *passed, toolchain.clone())),
            _ => None,
        })
        .collect();
    let v436 = Some("leanprover/lean4:v4.36.0".to_string());
    let earlier: uuid::Uuid = sqlx::query_scalar(
        "select v.id from verifications v join builds b on b.id = v.build_id
         where b.toolchain = 'leanprover/lean4:v4.36.0' and v.id <> $1
           and b.project_id = (select id from projects where slug = 'mathlib')",
    )
    .bind(sweep)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        checked,
        [
            ("mathlib", sweep, false, v436.clone()),
            ("mathlib", earlier, true, v436)
        ],
        "each run once, newest first; Mathlib's first run is not a check again"
    );
    assert!(
        !all.iter().any(|e| matches!(e, Event::Followed { .. })),
        "nobody followed the reader"
    );

    // B follows the reader: the reader's own activity says so; the Following tab only once the
    // reader follows B.
    assert!(
        qed_core::db::follows::follow(pool, b, "reader")
            .await
            .unwrap()
    );
    let followed = |es: &[Event]| {
        es.iter()
            .filter_map(|e| match e {
                Event::Followed { by, .. } => Some(by.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let (you, _) = events(pool, Scope::You(reader), None, 50).await.unwrap();
    assert_eq!(followed(&you), ["b"]);
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(followed(&theirs).is_empty());
    qed_core::db::follows::follow(pool, reader, "b")
        .await
        .unwrap();
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert_eq!(followed(&theirs), ["b"]);

    // New across QED shows verified results only, from every project, with the same groups as
    // the scoped walk.
    let (across, _) = events(pool, Scope::All, None, 50).await.unwrap();
    assert!(across.iter().all(|e| matches!(e, Event::Verified { .. })));
    for e in all.iter().filter(|e| matches!(e, Event::Verified { .. })) {
        assert!(
            across.iter().any(|a| a.cursor() == e.cursor()),
            "{:?} is in New across QED",
            e.cursor()
        );
    }
    let hidden: Vec<String> =
        sqlx::query_scalar("select slug from theorems where visibility = 'private'")
            .fetch_all(pool)
            .await
            .unwrap();
    for e in all.iter().chain(&across) {
        if let Event::Verified { first, .. } = e {
            assert!(first.iter().all(|t| !hidden.contains(&t.slug)));
        }
    }
    assert!(
        across.len()
            > all
                .iter()
                .filter(|e| matches!(e, Event::Verified { .. }))
                .count()
    );

    // Pages of two are disjoint, and together they are the whole list.
    for scope in [Scope::Following(reader), Scope::All, Scope::You(reader)] {
        let (whole, _) = events(pool, scope, None, 50).await.unwrap();
        let mut paged = Vec::new();
        let mut after: Option<Cursor> = None;
        loop {
            let (page, next) = events(pool, scope, after.as_ref(), 2).await.unwrap();
            assert!(page.len() <= 2);
            paged.extend(page.iter().map(Event::cursor));
            match next {
                Some(c) => {
                    let text = c.to_string();
                    assert_eq!(Cursor::parse(&text), Some(c.clone()));
                    after = Some(c);
                }
                None => break,
            }
        }
        assert_eq!(
            paged,
            whole.iter().map(Event::cursor).collect::<Vec<_>>(),
            "{scope:?}"
        );
    }
    assert_eq!(Cursor::parse("not a cursor"), None);

    // A count stops at 10,000 and says so.
    sqlx::query(
        "insert into theorems (project_id, name, slug, status, first_verified_at, last_verified_at)
         select p.id, 'Many.n' || i, 'qed-dev-examples/Many.n' || i, 'verified',
                date_trunc('day', now(), 'UTC') + interval '1 minute', now()
         from projects p, generate_series(1, 10001) i where p.slug = 'qed-dev-examples'",
    )
    .execute(pool)
    .await
    .unwrap();
    let (across, _) = events(pool, Scope::All, None, 1).await.unwrap();
    match &across[..] {
        [
            Event::Verified {
                project,
                count,
                more_than,
                ..
            },
        ] => {
            assert_eq!(project, "qed-dev-examples");
            assert_eq!((*count, *more_than), (10_000, true));
        }
        other => panic!("{other:#?}"),
    }
    db.drop().await;
}

/// Your activity covers the projects an account published on QED itself, as its profile counts
/// them, and not only those of the GitHub owners it is.
#[tokio::test]
async fn your_activity_includes_native_projects() {
    use qed_core::read::feed::{Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let author = account(&db, "author").await;
    let (you, _) = events(pool, Scope::You(author), None, 50).await.unwrap();
    assert!(you.is_empty(), "{you:#?}");
    // A project the account published: no GitHub repository, owned by the account, with results
    // of a passing run.
    sqlx::query(
        "update projects set owner_id = $1, repo_url = null, repo_key = null
         where slug = 'qed-dev-examples'",
    )
    .bind(author)
    .execute(pool)
    .await
    .unwrap();
    let (you, _) = events(pool, Scope::You(author), None, 50).await.unwrap();
    assert!(
        you.iter().any(|e| matches!(
            e,
            Event::Verified { project, count, .. } if project == "qed-dev-examples" && *count > 0
        )),
        "{you:#?}"
    );
    db.drop().await;
}

/// The login an account signs in with is not a claim: until GitHub confirms the account still
/// holds it, that owner's repositories are not the account's activity (ADR 0013).
#[tokio::test]
async fn your_activity_follows_claims_not_the_sign_in_login() {
    use qed_core::read::feed::{Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let me = account(&db, "renamed").await;
    sqlx::query(
        "insert into account_logins (provider, subject, identity_id, login)
         values ('github', '4242', $1, 'leanprover-community')",
    )
    .bind(me)
    .execute(pool)
    .await
    .unwrap();
    let owners = |es: &[Event]| {
        es.iter()
            .filter_map(|e| match e {
                Event::Verified { owner, .. } | Event::CheckedAgain { owner, .. } => {
                    Some(owner.clone())
                }
                Event::Followed { .. } => None,
            })
            .collect::<Vec<_>>()
    };
    let (you, _) = events(pool, Scope::You(me), None, 50).await.unwrap();
    assert!(owners(&you).is_empty(), "{you:#?}");
    // Once the account claims the owner, its work is the account's.
    qed_core::db::signin::claim(pool, me, "leanprover-community", "4242")
        .await
        .unwrap();
    let (you, _) = events(pool, Scope::You(me), None, 50).await.unwrap();
    assert!(
        owners(&you).iter().any(|o| o == "leanprover-community"),
        "{you:#?}"
    );
    db.drop().await;
}

/// Following shows the projects that followed accounts published on QED themselves.
#[tokio::test]
async fn following_includes_native_projects_of_followed_accounts() {
    use qed_core::read::feed::{Event, Scope, events};
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let reader = account(&db, "reader").await;
    let author = account(&db, "author").await;
    sqlx::query(
        "update projects set owner_id = $1, repo_url = null, repo_key = null
         where slug = 'qed-dev-examples'",
    )
    .bind(author)
    .execute(pool)
    .await
    .unwrap();
    let native = |es: &[Event]| {
        es.iter().any(|e| {
            matches!(e, Event::Verified { project, owner, .. }
                     if project == "qed-dev-examples" && owner == "author")
        })
    };
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(!native(&theirs), "{theirs:#?}");
    assert!(
        qed_core::db::follows::follow(pool, reader, "author")
            .await
            .unwrap()
    );
    let (theirs, _) = events(pool, Scope::Following(reader), None, 50)
        .await
        .unwrap();
    assert!(native(&theirs), "{theirs:#?}");
    db.drop().await;
}

/// A follower suggested back counts each of its projects once, even one it both claimed and
/// published.
#[tokio::test]
async fn a_suggested_follower_counts_each_project_once() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let pool = &db.pool;
    let reader = account(&db, "reader").await;
    let fan = account(&db, "fan").await;
    sqlx::query(
        "insert into owner_claims (login, identity_id, github_id) values ('lefttosolve2', $1, '90')",
    )
    .bind(fan)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("update projects set owner_id = $1 where slug = 'open-math-agents'")
        .bind(fan)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        qed_core::db::follows::follow(pool, fan, "reader")
            .await
            .unwrap()
    );
    let expected: i64 = sqlx::query_scalar(
        "select s.verified from web_project_stats s join projects p on p.id = s.project_id
         where p.slug = 'open-math-agents'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let got = qed_core::db::follows::suggestions(pool, reader, 3)
        .await
        .unwrap();
    let first = &got[0];
    assert_eq!(
        (first.handle.as_str(), first.follows_you, first.verified),
        ("fan", true, expected),
        "{got:#?}"
    );
    db.drop().await;
}
