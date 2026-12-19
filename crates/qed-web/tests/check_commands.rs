//! The commands a reader copies from a theorem page run exactly what they say, whatever the record
//! holds. Hostile Lean names, modules and repository URLs are written into a seeded record; the
//! page's commands then run in `sh` with stand-ins for git, lake and curl that log their
//! arguments. Needs `DATABASE_URL`; without it the test prints a note and passes.

mod common;

use axum::http::StatusCode;
use common::*;

/// HTML text back to plain text: named entities and numeric ones such as `&#38;`.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let entity = &tail[1..end];
        let ch = match entity {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            e if e.starts_with("#x") => u32::from_str_radix(&e[2..], 16)
                .ok()
                .and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn check_block(html: &str) -> String {
    let start = html
        .find("id=\"check\">")
        .map(|i| i + "id=\"check\">".len())
        .expect("the page has a check block");
    let end = html[start..].find("</pre>").expect("the block ends") + start;
    unescape(&html[start..end])
}

/// Runs the commands with stand-ins and returns the calls they made, Check.lean if written, and
/// whether a command the page did not show ran.
fn run(script: &str) -> (Vec<Vec<String>>, Option<String>, bool) {
    let dir = std::env::temp_dir().join(format!("qed-check-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join("canary"), "x").expect("canary");
    let stubs = r#"
log() { for a in "$@"; do printf '%s\037' "$a"; done >> "$QED_CALLS"; printf '\036' >> "$QED_CALLS"; }
git() { log git "$@"; }
lake() { log lake "$@"; }
curl() { log curl "$@"; }
jq() { cat > /dev/null; }
sha256sum() { cat > /dev/null; }
cd() { log cd "$@"; }
"#;
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{stubs}\n{script}"))
        .current_dir(&dir)
        .env("HOME", &dir)
        .env("QED_CALLS", dir.join("calls"))
        .output()
        .expect("sh runs");
    assert!(
        out.status.success(),
        "the commands fail in sh: {}\n{script}",
        String::from_utf8_lossy(&out.stderr)
    );
    let calls = std::fs::read_to_string(dir.join("calls"))
        .unwrap_or_default()
        .split('\u{1e}')
        .filter(|c| !c.is_empty())
        .map(|c| {
            c.split('\u{1f}')
                .filter(|a| !a.is_empty())
                .map(String::from)
                .collect()
        })
        .collect();
    let check = std::fs::read_to_string(dir.join("Check.lean")).ok();
    let injected = dir.join("pwned").exists() || !dir.join("canary").exists();
    let _ = std::fs::remove_dir_all(&dir);
    (calls, check, injected)
}

#[tokio::test]
async fn copied_commands_are_safe_for_any_name() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let (theorem, project, declaration): (uuid::Uuid, String, uuid::Uuid) = sqlx::query_as(
        "select t.id, p.slug, t.latest_declaration_id from theorems t join projects p on p.id = t.project_id
         join declarations d on d.id = t.latest_declaration_id
         where t.status = 'verified' and t.kind <> 'pair' and p.repo_url is not null and d.module is not null
         order by t.slug limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a listed theorem from a repository");
    let repo = "https://github.com/a/b'; touch pwned; echo '";
    let module = "Mod.«$(touch pwned)»";
    sqlx::query("update projects set repo_url = $2 where slug = $1")
        .bind(&project)
        .bind(repo)
        .execute(pool)
        .await
        .expect("repo");
    sqlx::query("update declarations set module = $2 where id = $1")
        .bind(declaration)
        .bind(module)
        .execute(pool)
        .await
        .expect("module");

    let names = [
        ("Demo.add_comm'", Some("Demo.add_comm'")),
        ("X.«$(touch pwned)»", Some("X.«$(touch pwned)»")),
        ("X.«`touch pwned`»", Some("X.«`touch pwned`»")),
        (
            "X.«'; touch pwned; echo '»",
            Some("X.«'; touch pwned; echo '»"),
        ),
        (
            "Edge.«théorème de l'addition»",
            Some("Edge.«théorème de l'addition»"),
        ),
        ("X.«a\nEOF\ntouch pwned\n»", None),
    ];
    for (name, lean) in names {
        sqlx::query("update theorems set name = $2, slug = $3 where id = $1")
            .bind(theorem)
            .bind(name)
            .bind(format!("{project}/{name}"))
            .execute(pool)
            .await
            .expect("rename");
        let path = theorem_page(pool, &format!("{project}/{name}")).await;
        let page = a.get(&path).await;
        assert_eq!(page.status, StatusCode::OK, "{path}");
        let script = check_block(&page.body);
        let (calls, check, injected) = run(&script);
        assert!(
            !injected,
            "{name:?}: the commands ran something else:\n{script}"
        );
        assert!(
            calls.contains(&vec!["git".into(), "clone".into(), repo.to_string()]),
            "{name:?}: git clone got {calls:?}"
        );
        assert!(
            calls.contains(&vec!["lake".into(), "build".into(), module.to_string()]),
            "{name:?}: lake build got {calls:?}"
        );
        match lean {
            Some(l) => assert_eq!(
                check.as_deref(),
                Some(
                    format!("import Mod.«$(touch pwned)»\n#check @{l}\n#print axioms {l}\n")
                        .as_str()
                ),
                "{name:?}"
            ),
            None => {
                assert_eq!(check, None, "{name:?}");
                assert!(script.contains("Lean source cannot spell"), "{script}");
            }
        }
    }
    db.drop().await;
}

/// A theorem of a Lake project in a directory of its repository: the commands change into that
/// directory before they build, quoted like everything else, and the source link and the API's
/// file name the file from the repository's root.
#[tokio::test]
async fn commands_build_a_project_in_its_directory() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let pool = &db.pool;
    let (slug, verification, file): (String, uuid::Uuid, String) = sqlx::query_as(
        "select t.slug, t.latest_verification_id,
                coalesce(d.file, replace(d.module, '.', '/') || '.lean') from theorems t
         join projects p on p.id = t.project_id
         join declarations d on d.id = t.latest_declaration_id
         join verifications v on v.id = t.latest_verification_id
         where t.status = 'verified' and t.kind <> 'pair' and p.repo_url like 'https://github.com/%'
           and d.module is not null and jsonb_typeof(v.attestation->'subject') = 'object'
         order by t.slug limit 1",
    )
    .fetch_one(pool)
    .await
    .expect("a listed theorem of a project from GitHub with an attestation");
    // Recorded as the pipeline records it; the hostile part checks the quoting only, since
    // `qed_core::project::project_directory` never lets such a directory reach a run.
    let dir = "-projects/eth'; touch pwned; echo '";
    sqlx::query(
        "update verifications set attestation = jsonb_set(attestation, '{subject,path}', to_jsonb($2::text)) where id = $1",
    )
    .bind(verification)
    .bind(dir)
    .execute(pool)
    .await
    .expect("path");
    let (project, name) = slug.split_once('/').expect("project/name");
    let page = a.get(&theorem_page(pool, &slug).await).await;
    assert_eq!(page.status, StatusCode::OK);
    let script = check_block(&page.body);
    let (calls, _, injected) = run(&script);
    assert!(!injected, "the commands ran something else:\n{script}");
    let cd = calls
        .iter()
        .position(|c| c == &vec!["cd".to_string(), format!("./{dir}")])
        .unwrap_or_else(|| panic!("no cd into the directory: {calls:?}"));
    let build = calls
        .iter()
        .position(|c| {
            c.first().map(String::as_str) == Some("lake")
                && c.get(1).map(String::as_str) == Some("build")
        })
        .expect("lake build");
    assert!(cd < build, "{calls:?}");
    let api = a
        .req(
            "GET",
            &format!(
                "/api/v1/theorems/{}/{}",
                qed_web::util::seg(project),
                qed_web::util::seg(name)
            ),
            &[("accept", "application/json")],
            None,
        )
        .await;
    let v: serde_json::Value = serde_json::from_str(&api.body).expect("json");
    assert_eq!(v["file"], format!("{dir}/{file}"), "{}", api.body);
    assert!(
        v["source_url"]
            .as_str()
            .is_some_and(|u| u.contains(&format!("/{dir}/{file}"))),
        "{}",
        api.body
    );
    db.drop().await;
}
