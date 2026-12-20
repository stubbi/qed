//! Certificates of the course: claiming one (`/learn/{course}/certificate`), its page
//! (`/certificates/{id}`), its image, and the badges on a profile.
//!
//! A certificate is issued only to an account, only when every task of its part was solved
//! through a QED check, and it records those checks with their log entries. The holder's
//! statement about AI tools is theirs, shown as theirs.

use std::collections::HashMap;

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use chrono::Datelike;
use qed_core::db::learn::{self, Certificate};
use serde::Deserialize;
use serde_json::json;

use super::learn::{learner, with_guest};
use super::{Chrome, Meta, PageError, html, html_status};
use crate::api::ApiError;
use crate::course::{Course, Kind, Part, TaskKind};
use crate::filters;
use crate::state::{AppState, Shared};
use crate::util;
use crate::workspace::verify_origin;

/// The ID as people read it: `C7K3M9P2` gives `C7K3-M9P2`.
pub fn display_id(id: &str) -> String {
    if id.len() == 8 {
        format!("{}-{}", &id[..4], &id[4..])
    } else {
        id.to_string()
    }
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

/// What a part covers, in a line: the certificate's scope.
pub fn scope(course: &Course, part: &str) -> String {
    if part == "course" {
        let last = course
            .modules
            .iter()
            .filter(|m| m.kind == Kind::Core)
            .map(|m| m.id.as_str())
            .next_back()
            .unwrap_or("5");
        format!(
            "Modules 0 to {last} and the final project · {}",
            course.season
        )
    } else {
        match course.module(part) {
            Some(m) => format!("{}, an optional module · {}", m.name, course.season),
            None => course.season.clone(),
        }
    }
}

/// The squares of a badge: one per module the part covers.
fn strip(course: &Course, part: &str) -> usize {
    if part == "course" {
        course
            .modules
            .iter()
            .filter(|m| m.kind != Kind::Optional)
            .count()
    } else {
        1
    }
}

fn ai_statement(ai_use: Option<&str>) -> Option<&'static str> {
    match ai_use {
        Some("none") => Some("I wrote these proofs without AI tools."),
        Some("some") => Some("I used AI tools for some of these proofs."),
        _ => None,
    }
}

// ---------------------------------------------------------------------------------------------
// Claiming.

pub struct PartView {
    pub id: String,
    pub name: String,
    pub scope: String,
    pub solved: usize,
    pub tasks: usize,
    pub quizzes_left: Vec<String>,
    /// Up to five unsolved tasks, as (task, href).
    pub missing: Vec<(String, String)>,
    pub complete: bool,
    pub issued: Option<String>,
}

#[derive(Template)]
#[template(path = "learn_claim.html")]
pub struct ClaimPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub base: String,
    pub title: String,
    pub open: bool,
    pub signed_in: bool,
    pub handle: String,
    pub holder: String,
    pub parts: Vec<PartView>,
    pub error: Option<String>,
}

async fn claim_page(st: &AppState, headers: &HeaderMap, error: Option<String>) -> Response {
    let c = &st.course;
    let base = format!("/learn/{}", c.slug);
    let l = match learner(st, headers, None).await {
        Ok(l) => l,
        Err(e) => return PageError::Db(e).render(st, &format!("{base}/certificate")),
    };
    let progress = match &l {
        Some(l) => {
            match learn::progress(&st.db, st.blobs.as_deref(), l.id, &c.slug, c.statements()).await
            {
                Ok(p) => p,
                Err(e) => return PageError::Db(e).render(st, &format!("{base}/certificate")),
            }
        }
        None => Default::default(),
    };
    let account = l.as_ref().and_then(|l| l.account.as_ref());
    let issued = match account {
        Some(a) => learn::certificates(&st.db, a.id, true)
            .await
            .unwrap_or_default(),
        None => vec![],
    };
    let holder = match account {
        Some(a) => sqlx::query_scalar::<_, Option<String>>(
            "select display_name from identities where id = $1",
        )
        .bind(a.id)
        .fetch_optional(&st.db)
        .await
        .ok()
        .flatten()
        .flatten()
        .unwrap_or_default(),
        None => String::new(),
    };
    let parts = c
        .parts()
        .into_iter()
        .filter(|p| !p.tasks.is_empty())
        .map(|p: Part| {
            let solved = p.tasks.iter().filter(|t| progress.done(t)).count();
            let quizzes_left: Vec<String> = p
                .quizzes
                .iter()
                .filter(|q| !progress.quizzes.contains(q))
                .cloned()
                .collect();
            let missing = p
                .tasks
                .iter()
                .filter(|t| !progress.done(t))
                .take(5)
                .map(|t| {
                    let (ep, n) = t.rsplit_once('.').unwrap_or((t, "1"));
                    (t.clone(), format!("{base}/{}/{n}", util::seg(ep)))
                })
                .collect();
            PartView {
                scope: scope(c, &p.id),
                complete: !p.tasks.is_empty() && solved == p.tasks.len() && quizzes_left.is_empty(),
                issued: issued
                    .iter()
                    .find(|x| x.course == c.slug && x.part == p.id)
                    .map(|x| format!("/certificates/{}", display_id(&x.id))),
                id: p.id,
                name: p.name,
                solved,
                tasks: p.tasks.len(),
                quizzes_left,
                missing,
            }
        })
        .collect();
    let page = ClaimPage {
        meta: Meta::new(
            st,
            &format!("{base}/certificate"),
            "Claim your certificate",
            "",
        )
        .noindex(),
        chrome: Chrome::new(st, "learn"),
        base,
        title: c.title.clone(),
        open: c.certificate.open,
        signed_in: account.is_some(),
        handle: account.map(|a| a.name.clone()).unwrap_or_default(),
        holder,
        parts,
        error: error.clone(),
    };
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let r = html_status(&page, Some("noindex"), status);
    match &l {
        Some(l) => with_guest(st, r, l),
        None => private(r),
    }
}

/// `GET /learn/{course}/certificate`: what is left to do, and the claim form.
pub async fn claim_get(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    if slug != st.course.slug {
        return PageError::not_found("QED has no such course", "Open /learn.")
            .render(&st, &format!("/learn/{slug}/certificate"));
    }
    claim_page(&st, &headers, None).await
}

#[derive(Deserialize)]
pub struct ClaimForm {
    part: String,
    holder: String,
    #[serde(default)]
    ai_use: String,
    #[serde(default)]
    shown: String,
}

/// `POST /learn/{course}/certificate`: issue the certificate of a finished part.
pub async fn claim_post(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(f): Form<ClaimForm>,
) -> Response {
    let path = format!("/learn/{slug}/certificate");
    if verify_origin(&st, &headers).is_err() {
        return PageError::BadRequest(format!("This form did not come from {}.", st.cfg.host))
            .render(&st, &path);
    }
    let c = &st.course;
    if slug != c.slug {
        return PageError::not_found("QED has no such course", "Open /learn.").render(&st, &path);
    }
    if !c.certificate.open {
        return claim_page(
            &st,
            &headers,
            Some("Certificates open when every episode is out.".into()),
        )
        .await;
    }
    let Some(part) = c.part(&f.part) else {
        return claim_page(&st, &headers, Some("Choose what to claim.".into())).await;
    };
    let holder = f.holder.split_whitespace().collect::<Vec<_>>().join(" ");
    if holder.is_empty() || holder.chars().count() > 120 {
        return claim_page(
            &st,
            &headers,
            Some("Enter the name to print, up to 120 characters.".into()),
        )
        .await;
    }
    let ai_use = match f.ai_use.as_str() {
        "none" => "none",
        "some" => "some",
        _ => {
            return claim_page(
                &st,
                &headers,
                Some("Say whether you used AI tools. The certificate shows your answer.".into()),
            )
            .await;
        }
    };
    let l = match learner(&st, &headers, None).await {
        Ok(Some(l)) if l.account.is_some() => l,
        Ok(_) => return Redirect::to(&format!("/auth?next={path}")).into_response(),
        Err(e) => return PageError::Db(e).render(&st, &path),
    };
    let Some(account) = l.account.as_ref() else {
        return Redirect::to(&format!("/auth?next={path}")).into_response();
    };
    let progress =
        match learn::progress(&st.db, st.blobs.as_deref(), l.id, &c.slug, c.statements()).await {
            Ok(p) => p,
            Err(e) => return PageError::Db(e).render(&st, &path),
        };
    let complete = part.tasks.iter().all(|t| progress.done(t))
        && part.quizzes.iter().all(|q| progress.quizzes.contains(q))
        && !part.tasks.is_empty();
    if !complete {
        return claim_page(
            &st,
            &headers,
            Some(format!(
                "{} is not finished yet. The list shows what is left.",
                part.name
            )),
        )
        .await;
    }
    let solved = match learn::solved(&st.db, l.id, &c.slug, c.statements()).await {
        Ok(s) => s,
        Err(e) => return PageError::Db(e).render(&st, &path),
    };
    let tasks: Vec<learn::Solved> = solved
        .into_iter()
        .filter(|s| part.tasks.contains(&s.task))
        .collect();
    let lean: Vec<String> = part
        .tasks
        .iter()
        .filter(|t| c.task(t).is_some_and(|(_, _, x)| x.kind == TaskKind::Lean))
        .cloned()
        .collect();
    let project = c.final_project().filter(|(t, _)| part.tasks.contains(t));
    let path_tasks = learn::PathTasks {
        tasks: &part.tasks,
        lean: &lean,
        project: project.as_ref().map(|(t, p)| (t.as_str(), p.as_str())),
    };
    let record =
        match learn::record(&st.db, l.id, &c.slug, c.statements(), &path_tasks, &tasks).await {
            Ok(r) => r,
            Err(e) => return PageError::Db(e).render(&st, &path),
        };
    let issue = learn::Issue {
        course: &c.slug,
        toolchain: &c.toolchain,
        part: &part.id,
        holder: &holder,
        total: part.tasks.len() as i32,
        ai_use: Some(ai_use),
        shown: f.shown == "1",
        tasks: &tasks,
        record: record.as_ref(),
    };
    match learn::issue(&st.db, account.id, &issue).await {
        Ok(id) => with_guest(
            &st,
            Redirect::to(&format!("/certificates/{}", display_id(&id))).into_response(),
            &l,
        ),
        Err(e) => PageError::Db(e).render(&st, &path),
    }
}

// ---------------------------------------------------------------------------------------------
// The certificate's page.

/// One task on a certificate, worded by its kind: only a Lean task was a proof QED checked.
pub struct TaskLine {
    pub task: String,
    pub title: String,
    pub href: String,
    pub day: String,
    /// `lean`, `questions`, `registry`, `pull_request`, or `unknown` for a task the course no
    /// longer has.
    pub kind: &'static str,
    /// The log entry: of the learner's check for a Lean task, of the entry's own verification
    /// for a registry trace. Not shown for other kinds.
    pub log: Option<i64>,
    /// What a registry trace or a pull request named, as a label and a link. A traced entry
    /// that QED no longer lists publicly keeps its name and has no link.
    pub subject: Option<(String, Option<String>)>,
    /// For a pull request: what the task accepted, `opened`, `reviewed` or `opened or reviewed`.
    pub roles: String,
}

/// The kinds of task a certificate lists, for the sentences that say what each kind means.
#[derive(Default)]
pub struct Kinds {
    pub lean: bool,
    pub questions: bool,
    pub registry: bool,
    pub pull_request: bool,
}

impl Kinds {
    fn of(lines: &[TaskLine]) -> Kinds {
        let has = |k: &str| lines.iter().any(|l| l.kind == k);
        Kinds {
            lean: has("lean"),
            questions: has("questions"),
            registry: has("registry"),
            pull_request: has("pull_request"),
        }
    }
}

/// The page paths of the entries a certificate's registry tasks traced, by slug. An entry QED no
/// longer lists publicly has none.
async fn subject_paths(
    st: &Shared,
    tasks: &[learn::Solved],
) -> Result<HashMap<String, String>, sqlx::Error> {
    let slugs: Vec<String> = tasks.iter().filter_map(|s| s.subject.clone()).collect();
    if slugs.is_empty() {
        return Ok(HashMap::new());
    }
    Ok(qed_core::read::theorems::addresses_of_slugs(&st.db, &slugs)
        .await?
        .into_iter()
        .map(|(slug, address, name)| (slug, qed_core::address::theorem_path(&address, &name)))
        .collect())
}

/// How a certificate words one solved task, from its kind in the course as it is now. `paths`
/// holds the pages of traced entries ([`subject_paths`]).
pub fn task_line(c: &Course, s: &learn::Solved, paths: &HashMap<String, String>) -> TaskLine {
    let task = c.task(&s.task);
    let (title, href) = match task {
        Some((e, n, t)) => (
            t.title.clone(),
            format!("/learn/{}/{}/{n}", c.slug, util::seg(&e.code)),
        ),
        None => (s.task.clone(), format!("/learn/{}", c.slug)),
    };
    let kind = match task.map(|(_, _, t)| t.kind) {
        Some(TaskKind::Lean) => "lean",
        Some(TaskKind::Questions) => "questions",
        Some(TaskKind::Registry) => "registry",
        Some(TaskKind::PullRequest) => "pull_request",
        None => "unknown",
    };
    let subject = s.subject.as_deref().and_then(|x| match kind {
        "registry" => {
            let name = x.split_once('/').map_or(x, |(_, n)| n);
            Some((name.to_string(), paths.get(x).cloned()))
        }
        "pull_request" => crate::pulls::parse_url(x).map(|(owner, repo, n)| {
            (
                format!("{owner}/{repo}#{n}"),
                Some(format!("https://github.com/{owner}/{repo}/pull/{n}")),
            )
        }),
        _ => None,
    });
    let roles = task
        .map(|(_, _, t)| t.pull_request.roles.join(" or "))
        .unwrap_or_default();
    TaskLine {
        task: s.task.clone(),
        title,
        href,
        day: util::day(&s.solved_at),
        kind,
        log: s.log_seq.filter(|_| matches!(kind, "lean" | "registry")),
        subject,
        roles,
    }
}

/// The final project as a certificate shows it: the check that submitted it.
pub struct ProjectView {
    pub task: String,
    pub title: String,
    /// Each theorem's statement as Lean.
    pub statements: Vec<(String, String)>,
    pub checked: String,
    pub checked_iso: String,
    pub marks: Vec<super::learn::KernelMark>,
    pub kernels_text: String,
    pub axioms: Vec<String>,
    pub axioms_text: String,
    pub log: Option<i64>,
}

/// The record's three facts, in words.
pub struct RecordView {
    pub worked: String,
    pub checks: String,
    /// Absent when the path has no Lean task.
    pub first_check: Option<String>,
}

/// The project a certificate's record names, if the check that submitted it solved the task.
async fn project_view(
    st: &AppState,
    c: &Course,
    r: &learn::ProjectRef,
) -> Result<Option<ProjectView>, sqlx::Error> {
    let Some(p) = learn::project(&st.db, r.check).await? else {
        return Ok(None);
    };
    if p.outcome.as_deref() != Some("solved") {
        return Ok(None);
    }
    let title = r
        .title
        .clone()
        .or_else(|| p.theorems.first().map(|t| t.1.clone()))
        .or_else(|| c.task(&r.task).map(|(_, _, t)| t.title.clone()))
        .unwrap_or_else(|| r.task.clone());
    let marks = super::learn::kernel_marks_of(&p.kernels);
    Ok(Some(ProjectView {
        task: r.task.clone(),
        title,
        statements: p
            .theorems
            .iter()
            .map(|(kind, name, ty)| (name.clone(), crate::render::lean_statement(kind, name, ty)))
            .collect(),
        checked: util::day(&p.checked_at),
        checked_iso: util::rfc3339(&p.checked_at),
        kernels_text: if marks.is_empty() {
            String::new()
        } else {
            super::learn::kernels_text(&marks)
        },
        marks,
        axioms_text: super::learn::axioms_text(&p.axioms),
        axioms: p.axioms,
        log: p.log_seq,
    }))
}

fn plural(n: i64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

fn record_view(r: &learn::Record) -> RecordView {
    let (from, to) = (util::day(&r.worked_from), util::day(&r.worked_to));
    RecordView {
        worked: if from == to {
            format!("Worked on {from}")
        } else {
            format!("Worked from {from} to {to}")
        },
        checks: format!("{} run", plural(r.checks, "check", "checks")),
        first_check: (r.lean_tasks > 0).then(|| {
            format!(
                "{} of {} passed on the first check",
                r.first_check,
                plural(r.lean_tasks, "Lean task", "Lean tasks")
            )
        }),
    }
}

#[derive(Template)]
#[template(path = "certificate.html")]
pub struct CertificatePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub id: String,
    pub raw_id: String,
    pub url: String,
    pub holder: String,
    pub handle: String,
    pub course: String,
    pub course_href: String,
    pub scope: String,
    pub solved: i32,
    pub total: i32,
    pub lean: String,
    pub issued: String,
    pub issued_iso: String,
    pub revoked: Option<String>,
    pub statement: Option<&'static str>,
    pub tasks: Vec<TaskLine>,
    pub kinds: Kinds,
    pub project: Option<ProjectView>,
    pub record: Option<RecordView>,
    pub owner: bool,
    pub shown: bool,
    pub linkedin_add: String,
    pub linkedin_share: String,
    pub learn_js: String,
}

fn linkedin_add(c: &Certificate, name: &str, url: &str) -> String {
    format!(
        "https://www.linkedin.com/profile/add?startTask=CERTIFICATION_NAME&name={}&organizationName=QED&issueYear={}&issueMonth={}&certUrl={}&certId={}",
        util::q(name),
        c.issued_at.year(),
        c.issued_at.month(),
        util::q(url),
        util::q(&display_id(&c.id)),
    )
}

/// `GET /certificates/{id}` and `/certificates/{id}.png`.
pub async fn page(
    State(st): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(stem) = id.strip_suffix(".png") {
        return image(st, stem).await;
    }
    if let Some(stem) = id.strip_suffix(".json") {
        return as_json(st, stem).await;
    }
    let path = format!("/certificates/{id}");
    let cert = match learn::certificate(&st.db, &id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return PageError::not_found(
                format!("QED has no certificate {id}"),
                "Certificate IDs have eight letters and digits, like C7K3-M9P2. Check the ID on the printed copy.",
            )
            .render(&st, &path);
        }
        Err(e) => return PageError::Db(e).render(&st, &path),
    };
    let canonical = format!("/certificates/{}", display_id(&cert.id));
    if id != display_id(&cert.id) {
        return Redirect::permanent(&canonical).into_response();
    }
    let c = &st.course;
    let owner = crate::auth::current(&st, &headers)
        .await
        .is_some_and(|a| a.id == cert.account_id);
    let course_name = course_name(c, &cert);
    let url = st.cfg.url(&canonical);
    let paths = match subject_paths(&st, &cert.tasks.0).await {
        Ok(p) => p,
        Err(e) => return PageError::Db(e).render(&st, &path),
    };
    let tasks: Vec<TaskLine> = cert
        .tasks
        .0
        .iter()
        .map(|s| task_line(c, s, &paths))
        .collect();
    let kinds = Kinds::of(&tasks);
    let record = cert.record.as_ref().map(|r| &r.0);
    let project = match record.and_then(|r| r.project.as_ref()) {
        Some(p) => match project_view(&st, c, p).await {
            Ok(v) => v,
            Err(e) => return PageError::Db(e).render(&st, &path),
        },
        None => None,
    };
    let description = format!(
        "{} completed {}, solving {} of {} tasks. Every proof was checked by QED. Certificate {}.",
        cert.holder,
        course_name,
        cert.solved,
        cert.total,
        display_id(&cert.id)
    );
    let mut meta = Meta::new(
        &st,
        &canonical,
        &format!("{}, {}", cert.holder, course_name),
        &description,
    )
    .noindex()
    .ld(json!({
        "@type": "EducationalOccupationalCredential",
        "name": format!("{course_name} certificate"),
        "identifier": display_id(&cert.id),
        "url": url,
        "credentialCategory": "certificate",
        "dateCreated": util::rfc3339(&cert.issued_at),
        "recognizedBy": {"@id": st.cfg.url("/#org")},
        "about": {"@type": "Course", "name": c.title, "url": st.cfg.url(&format!("/learn/{}", c.slug))},
    }));
    meta.og_image = st.cfg.url(&format!("{canonical}.png"));
    meta.og_image_alt = format!(
        "Certificate {}: {} completed {}",
        display_id(&cert.id),
        cert.holder,
        course_name
    );
    let page = CertificatePage {
        meta,
        chrome: Chrome::new(&st, "learn"),
        id: display_id(&cert.id),
        raw_id: cert.id.clone(),
        url: url.clone(),
        holder: cert.holder.clone(),
        handle: cert.handle.clone(),
        course: course_name.clone(),
        course_href: format!("/learn/{}", c.slug),
        scope: scope(c, &cert.part),
        solved: cert.solved,
        total: cert.total,
        lean: util::lean_version(&cert.toolchain),
        issued: util::day(&cert.issued_at),
        issued_iso: util::rfc3339(&cert.issued_at),
        revoked: cert.revoked_at.as_ref().map(util::day),
        statement: ai_statement(cert.ai_use.as_deref()),
        tasks,
        kinds,
        project,
        record: record.map(record_view),
        owner,
        shown: cert.shown,
        linkedin_add: linkedin_add(&cert, &format!("{course_name} certificate"), &url),
        linkedin_share: format!(
            "https://www.linkedin.com/sharing/share-offsite/?url={}",
            util::q(&url)
        ),
        learn_js: st.assets.url("learn.js"),
    };
    let r = html(&page, Some("noindex"));
    if owner { private(r) } else { r }
}

fn course_name(c: &Course, cert: &Certificate) -> String {
    if cert.part == "course" {
        c.title.clone()
    } else {
        c.module(&cert.part)
            .map(|m| format!("{}, {}", c.title, m.name))
            .unwrap_or_else(|| c.title.clone())
    }
}

fn log_json(seq: Option<i64>) -> serde_json::Value {
    seq.map_or(
        serde_json::Value::Null,
        |s| json!({"seq": s, "url": format!("/api/v1/log/entries/{s}")}),
    )
}

/// `GET /certificates/{id}.json`: what the page shows, for programs. Certificates issued before
/// the record have `record` and `project` null.
async fn as_json(st: Shared, id: &str) -> Response {
    let cert = match learn::certificate(&st.db, id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return ApiError::not_found(
                format!("QED has no certificate {id}."),
                "Certificate IDs have eight letters and digits, like C7K3-M9P2. Check the ID on the printed copy.",
            )
            .into_response();
        }
        Err(e) => return ApiError::from(e).into_response(),
    };
    let c = &st.course;
    let record = cert.record.as_ref().map(|r| &r.0);
    let project = match record.and_then(|r| r.project.as_ref()) {
        Some(p) => match project_view(&st, c, p).await {
            Ok(v) => v,
            Err(e) => return ApiError::from(e).into_response(),
        },
        None => None,
    };
    let canonical = format!("/certificates/{}", display_id(&cert.id));
    let paths = match subject_paths(&st, &cert.tasks.0).await {
        Ok(p) => p,
        Err(e) => return ApiError::from(e).into_response(),
    };
    let tasks: Vec<serde_json::Value> = cert
        .tasks
        .0
        .iter()
        .map(|s| {
            let t = task_line(c, s, &paths);
            json!({
                "task": t.task, "title": t.title, "kind": t.kind,
                "solved_at": util::rfc3339(&s.solved_at),
                "log": log_json(t.log),
                "subject": t.subject.map(|x| json!({"label": x.0, "url": x.1})),
            })
        })
        .collect();
    let body = json!({
        "id": display_id(&cert.id),
        "url": st.cfg.url(&canonical),
        "holder": cert.holder,
        "handle": cert.handle,
        "course": course_name(c, &cert),
        "part": cert.part,
        "scope": scope(c, &cert.part),
        "solved": cert.solved,
        "total": cert.total,
        "toolchain": cert.toolchain,
        "issued_at": util::rfc3339(&cert.issued_at),
        "revoked_at": cert.revoked_at.as_ref().map(util::rfc3339),
        "ai_use": cert.ai_use,
        "project": project.map(|p| json!({
            "task": p.task,
            "title": p.title,
            "status": "solved",
            "checked_at": p.checked_iso,
            "theorems": p.statements.iter().map(|(n, s)| json!({"name": n, "statement": s})).collect::<Vec<_>>(),
            "kernels": p.marks.iter().map(|k| json!({"name": k.name, "verdict": k.verdict, "advisory": k.advisory})).collect::<Vec<_>>(),
            "axioms": p.axioms,
            "log": log_json(p.log),
        })),
        "record": record.map(|r| json!({
            "worked_from": util::rfc3339(&r.worked_from),
            "worked_to": util::rfc3339(&r.worked_to),
            "checks": r.checks,
            "first_check": r.first_check,
            "lean_tasks": r.lean_tasks,
        })),
        "tasks": tasks,
    });
    let mut r = axum::Json(body).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    r.headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    r
}

#[derive(Deserialize)]
pub struct OwnerForm {
    #[serde(default)]
    shown: Option<String>,
    #[serde(default)]
    holder: Option<String>,
}

/// `POST /certificates/{id}`: the holder shows it on their profile or not, or corrects the name.
pub async fn update(
    State(st): State<Shared>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Form(f): Form<OwnerForm>,
) -> Response {
    let path = format!("/certificates/{id}");
    if verify_origin(&st, &headers).is_err() {
        return PageError::BadRequest(format!("This form did not come from {}.", st.cfg.host))
            .render(&st, &path);
    }
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return Redirect::to(&format!("/auth?next={path}")).into_response();
    };
    let cert = match learn::certificate(&st.db, &id).await {
        Ok(Some(c)) if c.account_id == account.id => c,
        Ok(_) => {
            return PageError::not_found(
                format!("You have no certificate {id}"),
                "Only the holder can change a certificate.",
            )
            .render(&st, &path);
        }
        Err(e) => return PageError::Db(e).render(&st, &path),
    };
    let r = if let Some(shown) = f.shown {
        learn::set_shown(&st.db, account.id, &cert.id, shown == "1").await
    } else if let Some(holder) = f.holder {
        let holder = holder.split_whitespace().collect::<Vec<_>>().join(" ");
        if holder.is_empty() || holder.chars().count() > 120 {
            return PageError::BadRequest("Enter a name of up to 120 characters.".into())
                .render(&st, &path);
        }
        learn::rename(&st.db, account.id, &cert.id, &holder).await
    } else {
        Ok(false)
    };
    match r {
        Ok(_) => private(
            Redirect::to(&format!("/certificates/{}", display_id(&cert.id))).into_response(),
        ),
        Err(e) => PageError::Db(e).render(&st, &path),
    }
}

async fn image(st: Shared, id: &str) -> Response {
    let Ok(Some(cert)) = learn::certificate(&st.db, id).await else {
        return crate::og::site(State(st)).await;
    };
    let c = &st.course;
    let course_name = course_name(c, &cert);
    let key = format!(
        "cert:{}:{}:{}",
        cert.id,
        cert.holder,
        cert.revoked_at.is_some()
    );
    let svg = crate::og::certificate_svg(&crate::og::CertCard {
        holder: &cert.holder,
        course: &course_name,
        scope: &scope(c, &cert.part),
        solved: &format!("{} of {}", cert.solved, cert.total),
        lean: &util::lean_version(&cert.toolchain),
        issued: &util::day(&cert.issued_at),
        id: &display_id(&cert.id),
        revoked: cert.revoked_at.is_some(),
    });
    crate::og::cached_png(&st, &key, &svg, 3600)
}

// ---------------------------------------------------------------------------------------------
// Badges on a profile.

pub struct Badge {
    pub href: String,
    pub name: String,
    pub detail: String,
    pub squares: usize,
    pub label: String,
}

/// The certificates an account shows on its profile.
pub async fn badges(st: &AppState, account: uuid::Uuid) -> Vec<Badge> {
    let c = &st.course;
    learn::certificates(&st.db, account, false)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|cert| {
            let name = if cert.part == "course" {
                c.title.clone()
            } else {
                c.module(&cert.part)
                    .map(|m| m.name.clone())
                    .unwrap_or_else(|| cert.part.clone())
            };
            let month = cert.issued_at.format("%B %Y").to_string();
            Badge {
                href: format!("/certificates/{}", display_id(&cert.id)),
                label: format!("{name} certificate, issued {month}"),
                detail: format!("{} of {} tasks · {month}", cert.solved, cert.total),
                squares: strip(c, &cert.part),
                name,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(first_check: i64, lean_tasks: i64) -> learn::Record {
        let at = chrono::DateTime::parse_from_rfc3339("2026-12-10T10:00:00Z")
            .map(|t| t.with_timezone(&chrono::Utc))
            .unwrap_or_default();
        learn::Record {
            worked_from: at,
            worked_to: at + chrono::Duration::days(2),
            checks: 1,
            first_check,
            lean_tasks,
            project: None,
        }
    }

    #[test]
    fn the_record_reads_as_three_facts() {
        let r = record_view(&record(1, 1));
        assert_eq!(r.worked, "Worked from 10 Dec 2026 to 12 Dec 2026");
        assert_eq!(r.checks, "1 check run");
        assert_eq!(
            r.first_check.as_deref(),
            Some("1 of 1 Lean task passed on the first check")
        );
    }

    /// A traced entry keeps its name on the certificate. It links only while QED lists it.
    #[test]
    fn a_traced_entry_links_only_while_it_is_listed() {
        let c = crate::course::Course::builtin();
        let task = c
            .episodes
            .iter()
            .find_map(|e| {
                e.tasks
                    .iter()
                    .position(|t| t.kind == TaskKind::Registry)
                    .map(|i| format!("{}.{}", e.code, i + 1))
            })
            .expect("the course has a registry task");
        let solved = learn::Solved {
            task,
            solved_at: chrono::Utc::now(),
            log_seq: Some(7),
            subject: Some("mathlib/Nat.Prime.two_le".into()),
        };
        let listed: HashMap<String, String> = [(
            "mathlib/Nat.Prime.two_le".to_string(),
            "/leanprover-community/mathlib4/Nat.Prime.two_le".to_string(),
        )]
        .into();
        assert_eq!(
            task_line(&c, &solved, &listed).subject,
            Some((
                "Nat.Prime.two_le".into(),
                Some("/leanprover-community/mathlib4/Nat.Prime.two_le".into())
            ))
        );
        assert_eq!(
            task_line(&c, &solved, &HashMap::new()).subject,
            Some(("Nat.Prime.two_le".into(), None))
        );
    }

    #[test]
    fn a_path_without_lean_tasks_has_no_first_check_line() {
        assert_eq!(record_view(&record(0, 0)).first_check, None);
    }
}
