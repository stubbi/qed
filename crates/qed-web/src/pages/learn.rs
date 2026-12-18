//! `/learn`: the course, its episodes, checks of learners' proofs, quizzes and certificates
//! (docs/learn.md).
//!
//! Pages are the same for everyone and cached; a learner's progress comes from
//! `/learn/{course}/progress` through `learn.js`. Someone who has not signed in is a guest: a random
//! secret in an HttpOnly cookie, made the first time they record anything, names their progress.
//! Signing in moves it to the account (`auth::signed_in`).

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::learn::{self, Check, Progress};
use qed_core::db::native::Account;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::{Chrome, Meta, PageError, html, html_status};
use crate::course::{self, Episode, Kind, TaskKind};
use crate::net::{Peer, client_ip};
use crate::ratelimit;
use crate::state::{AppState, Shared};
use crate::util;
use crate::workspace::verify_origin;

const GUEST: (&str, &str) = ("__Host-qed-learner", "qed-dev-learner");
/// How long a browser keeps a guest's cookie: the longest browsers allow.
const GUEST_DAYS: i64 = 400;
/// Checks a guest address or a learner may start per hour.
const CHECKS: ratelimit::Limit = ratelimit::Limit {
    name: "learn",
    limit: 60,
    window: 3600,
};

fn guest_cookie(st: &AppState) -> &'static str {
    if st.cfg.origin.starts_with("https://") {
        GUEST.0
    } else {
        GUEST.1
    }
}

fn guest_secret(st: &AppState, headers: &HeaderMap) -> Option<String> {
    let name = guest_cookie(st);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(n, v)| *n == name && v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .map(|(_, v)| v.to_string())
}

/// The digest that names a guest's progress, from their cookie.
pub(crate) fn guest_digest(st: &AppState, headers: &HeaderMap) -> Option<String> {
    guest_secret(st, headers).map(|s| qed_core::sha256_hex(s.as_bytes()))
}

/// A header that sets (or, with an empty value, clears) the guest cookie.
pub(crate) fn guest_cookie_header(st: &AppState, secret: &str) -> Option<HeaderValue> {
    let secure = if st.cfg.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let age = if secret.is_empty() {
        0
    } else {
        GUEST_DAYS * 86_400
    };
    HeaderValue::from_str(&format!(
        "{}={secret}; Path=/; Max-Age={age}; HttpOnly; SameSite=Lax{secure}",
        guest_cookie(st)
    ))
    .ok()
}

fn random_hex() -> Option<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).ok()?;
    Some(hex::encode(b))
}

/// Who is learning: an account's learner, or a guest's.
pub(crate) struct Learner {
    pub id: Uuid,
    pub account: Option<Account>,
    /// A new guest secret to set in the response.
    new_secret: Option<String>,
    /// What moved from this browser to the account in this request; the guest cookie goes.
    pub merged: Option<learn::Merged>,
}

/// The learner of this request. Someone who signed in with progress in this browser has it
/// moved to their account here, whichever way they signed in. With `create`, the address of the
/// request, a browser without a known guest becomes one, within [`GUESTS`] for that address;
/// `None` then means the limit was reached.
pub(crate) async fn learner(
    st: &AppState,
    headers: &HeaderMap,
    create: Option<&str>,
) -> Result<Option<Learner>, sqlx::Error> {
    if let Some(a) = crate::auth::current(st, headers).await {
        let merged = match guest_digest(st, headers) {
            Some(digest) => Some(learn::merge(&st.db, &digest, a.id).await?),
            None => None,
        };
        let id = learn::for_account(&st.db, a.id).await?;
        return Ok(Some(Learner {
            id,
            account: Some(a),
            new_secret: None,
            merged,
        }));
    }
    if let Some(digest) = guest_digest(st, headers)
        && let Some(id) = learn::for_guest(&st.db, &digest, false).await?
    {
        return Ok(Some(Learner {
            id,
            account: None,
            new_secret: None,
            merged: None,
        }));
    }
    // A cookie QED does not know is replaced, never taken as a new guest's name.
    let Some(ip) = create else {
        return Ok(None);
    };
    if !st
        .limiter
        .hit(GUESTS, &format!("learn-guests:{ip}"))
        .allowed
    {
        return Ok(None);
    }
    let Some(secret) = random_hex() else {
        return Ok(None);
    };
    let digest = qed_core::sha256_hex(secret.as_bytes());
    Ok(learn::for_guest(&st.db, &digest, true)
        .await?
        .map(|id| Learner {
            id,
            account: None,
            new_secret: Some(secret),
            merged: None,
        }))
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

pub(crate) fn with_guest(st: &AppState, mut r: Response, l: &Learner) -> Response {
    let cookie = match (&l.new_secret, l.merged) {
        (Some(secret), _) => guest_cookie_header(st, secret),
        (None, Some(_)) => guest_cookie_header(st, ""),
        (None, None) => None,
    };
    if let Some(v) = cookie {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
    private(r)
}

fn wants_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::ACCEPT)
        .and_then(|a| a.to_str().ok())
        .is_some_and(|a| a.contains("application/json"))
}

#[derive(Template)]
#[template(path = "learn_message.html")]
pub struct MessagePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub title: String,
    pub message: String,
    pub back: (String, String),
    /// For a quiz: each question, whether the answer was right, and why when it was.
    pub items: Vec<(String, bool, String)>,
}

fn message_page(
    st: &AppState,
    status: StatusCode,
    title: &str,
    message: &str,
    items: Vec<(String, bool, String)>,
) -> Response {
    let page = MessagePage {
        meta: Meta::new(st, &base(st), title, message).noindex(),
        chrome: Chrome::new(st, "learn"),
        title: title.to_string(),
        message: message.to_string(),
        back: (base(st), st.course.title.clone()),
        items,
    };
    private(html_status(&page, Some("noindex"), status))
}

/// An error as the caller wants it: JSON with a code, a message and what to do next for the
/// script, a page saying the same for a form sent without it.
fn fail(
    st: &AppState,
    headers: &HeaderMap,
    status: StatusCode,
    code: &str,
    message: &str,
    next: &str,
) -> Response {
    if wants_json(headers) {
        return private(
            (
                status,
                axum::Json(json!({"error": code, "message": message, "next": next})),
            )
                .into_response(),
        );
    }
    message_page(st, status, message, next, vec![])
}

/// Guests made from one address in an hour.
const GUESTS: ratelimit::Limit = ratelimit::Limit {
    name: "learn-guests",
    limit: 20,
    window: 3600,
};

fn too_many_guests(st: &AppState, headers: &HeaderMap) -> Response {
    fail(
        st,
        headers,
        StatusCode::TOO_MANY_REQUESTS,
        "rate_limited",
        "Too many new visitors from this address in the past hour.",
        "Try again later, or sign in.",
    )
}

fn course_or_404(st: &AppState, slug: &str) -> Result<(), PageError> {
    if slug == st.course.slug {
        Ok(())
    } else {
        Err(PageError::not_found(
            format!("QED has no course called {slug}"),
            "The course is Lean 4 from Scratch, at /learn/lean-4-from-scratch.",
        ))
    }
}

fn base(st: &AppState) -> String {
    format!("/learn/{}", st.course.slug)
}

fn episode_href(st: &AppState, code: &str) -> String {
    format!("{}/{}", base(st), util::seg(code))
}

/// `GET /learn`: the course.
pub async fn index(State(st): State<Shared>) -> Response {
    Redirect::to(&base(&st)).into_response()
}

// ---------------------------------------------------------------------------------------------
// The course page.

pub struct EpRow {
    pub code: String,
    pub tasks: usize,
    pub title: String,
    pub outcome: String,
    pub href: Option<String>,
    pub status: String,
}

pub struct ModuleView {
    pub id: String,
    pub label: String,
    pub name: String,
    pub meta: String,
    pub episodes: Vec<EpRow>,
}

#[derive(Template)]
#[template(path = "learn_course.html")]
pub struct CoursePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub slug: String,
    pub title: String,
    pub summary: String,
    pub episodes: usize,
    pub path: usize,
    pub start: Option<(String, String)>,
    pub core: Vec<ModuleView>,
    pub optional: Vec<ModuleView>,
    pub cert_open: bool,
    pub lean: String,
    pub learn_js: String,
}

fn module_label(m: &course::Module) -> String {
    match m.kind {
        Kind::Core => format!("Module {}", m.id),
        Kind::Project => "Final project".into(),
        Kind::Optional => "Optional module".into(),
    }
}

fn module_view(st: &AppState, m: &course::Module) -> ModuleView {
    let c = &st.course;
    let episodes: Vec<EpRow> = c
        .episodes_of(&m.id)
        .map(|e| EpRow {
            code: e.code.clone(),
            tasks: e.tasks.len(),
            title: e.title.clone(),
            outcome: e.outcome.clone(),
            href: e.open().then(|| episode_href(st, &e.code)),
            status: match (e.released(), e.minutes) {
                (true, Some(min)) => format!("{min} min"),
                (true, None) => "Video".into(),
                (false, _) if !e.tasks.is_empty() => "Video soon".into(),
                _ => "Not out yet".into(),
            },
        })
        .collect();
    let n = episodes.len();
    let meta = if m.quiz.is_empty() {
        util::plural(n as i64, "episode", "episodes")
    } else {
        format!(
            "{} and a quiz",
            util::plural(n as i64, "episode", "episodes")
        )
    };
    ModuleView {
        id: m.id.clone(),
        label: module_label(m),
        name: m.name.clone(),
        meta,
        episodes,
    }
}

pub async fn course(State(st): State<Shared>, Path(slug): Path<String>) -> Response {
    // `/learn/1.2`: the short address the videos show.
    if st.course.episode(&slug).is_some() {
        return Redirect::to(&episode_href(&st, &slug)).into_response();
    }
    if let Err(e) = course_or_404(&st, &slug) {
        return e.render(&st, &format!("/learn/{slug}"));
    }
    let c = &st.course;
    let path = base(&st);
    let description = "A free video course on Lean 4 with exercises QED checks. Write your first \
                       proof, then learn to read a proof someone else or an AI wrote.";
    let meta = Meta::new(&st, &path, &format!("{}, a free Lean course", c.title), description)
        .ld(json!({
            "@type": "Course",
            "name": c.title,
            "description": c.summary,
            "url": st.cfg.url(&path),
            "inLanguage": "en",
            "isAccessibleForFree": true,
            "provider": {"@id": st.cfg.url("/#org")},
            "offers": [{"@type": "Offer", "category": "Free", "price": 0, "priceCurrency": "USD"}],
            "hasCourseInstance": [{"@type": "CourseInstance", "courseMode": "Online", "courseWorkload": "PT3H"}],
            "teaches": ["Lean 4", "Interactive theorem proving", "Checking formal proofs"],
        }));
    let page = CoursePage {
        meta,
        chrome: Chrome::new(&st, "learn"),
        slug: c.slug.clone(),
        title: c.title.clone(),
        summary: c.summary.clone(),
        episodes: c.episodes.len(),
        path: c.path().count(),
        start: c
            .path()
            .find(|e| e.open())
            .map(|e| (e.code.clone(), episode_href(&st, &e.code))),
        core: c
            .modules
            .iter()
            .filter(|m| m.kind != Kind::Optional)
            .map(|m| module_view(&st, m))
            .collect(),
        optional: c
            .modules
            .iter()
            .filter(|m| m.kind == Kind::Optional)
            .map(|m| module_view(&st, m))
            .collect(),
        cert_open: c.certificate.open,
        lean: util::lean_version(&c.toolchain),
        learn_js: st.assets.url("learn.js"),
    };
    html(&page, None)
}

// ---------------------------------------------------------------------------------------------
// An episode.

pub struct TaskView {
    pub id: String,
    pub n: usize,
    pub title: String,
    pub stars: String,
    pub stars_label: String,
    pub minutes: &'static str,
    pub statement: String,
    pub starter: String,
    pub rows: usize,
    pub hint: String,
    pub theorem: String,
    pub playground: String,
    /// The file's lines before the proof, for the script's playground links.
    pub header: String,
}

pub struct QuestionView {
    pub n: usize,
    pub prompt: String,
    pub code: String,
    pub options: Vec<(usize, String)>,
}

pub struct RailModule {
    pub id: String,
    pub name: String,
    /// Code, title, link when it is open, whether it is this page, and how many tasks it has.
    pub episodes: Vec<(String, String, Option<String>, bool, usize)>,
}

#[derive(Template)]
#[template(path = "learn_episode.html")]
pub struct EpisodePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub slug: String,
    pub course_title: String,
    pub base: String,
    pub code: String,
    pub title: String,
    pub outcome: String,
    pub module_label: String,
    pub module_name: String,
    pub youtube: Option<String>,
    pub minutes: Option<u32>,
    pub poster: String,
    pub chapters: Vec<(String, u32, String)>,
    pub tasks: Vec<TaskView>,
    pub quiz: Vec<QuestionView>,
    pub quiz_module: String,
    pub next: Option<(String, String, String)>,
    pub previous: Option<(String, String, String)>,
    pub rail: Vec<RailModule>,
    pub lean: String,
    pub learn_js: String,
}

fn seconds(t: &str) -> u32 {
    t.split(':').fold(0u32, |acc, p| {
        acc * 60 + p.trim().parse::<u32>().unwrap_or(0)
    })
}

fn nav(st: &AppState, e: Option<&Episode>) -> Option<(String, String, String)> {
    e.filter(|e| e.open())
        .map(|e| (e.code.clone(), e.title.clone(), episode_href(st, &e.code)))
}

pub async fn episode(
    State(st): State<Shared>,
    Path((slug, code)): Path<(String, String)>,
) -> Response {
    let path = format!("/learn/{slug}/{code}");
    if let Err(e) = course_or_404(&st, &slug) {
        return e.render(&st, &path);
    }
    let c = &st.course;
    let Some(e) = c.episode(&code) else {
        return PageError::not_found(
            format!("{} has no episode {code}", c.title),
            "Episodes are numbered like 1.2; the course page lists them all.",
        )
        .render(&st, &path);
    };
    let Some(m) = c.module(&e.module) else {
        return PageError::not_found("This episode has no module.", "Open the course page.")
            .render(&st, &path);
    };
    // Only Lean tasks have a form here yet; the other kinds keep their numbers.
    let tasks = e
        .tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.kind == TaskKind::Lean)
        .map(|(i, t)| TaskView {
            id: format!("{}.{}", e.code, i + 1),
            n: i + 1,
            title: t.title.clone(),
            stars: "★".repeat(t.stars as usize),
            stars_label: util::plural(t.stars as i64, "star", "stars"),
            minutes: t.minutes(),
            statement: t.given.clone(),
            starter: t.starter.clone(),
            rows: (t.starter.lines().count() + 2).clamp(3, 12),
            hint: t.hint.clone(),
            theorem: t.proof_theorem().unwrap_or_default().to_string(),
            playground: c.playground(e, i + 1, t, &t.starter),
            header: c.before_region(e, i + 1, t),
        })
        .collect();
    let last_of_module = c.episodes_of(&e.module).last().map(|l| l.code == e.code);
    let quiz = if last_of_module == Some(true) {
        m.quiz
            .iter()
            .enumerate()
            .map(|(i, q)| QuestionView {
                n: i + 1,
                prompt: q.prompt.clone(),
                code: q.code.clone(),
                options: q.options.iter().cloned().enumerate().collect(),
            })
            .collect()
    } else {
        vec![]
    };
    let rail = c
        .modules
        .iter()
        .map(|m| RailModule {
            id: m.id.clone(),
            name: m.name.clone(),
            episodes: c
                .episodes_of(&m.id)
                .map(|x| {
                    (
                        x.code.clone(),
                        x.title.clone(),
                        x.open().then(|| episode_href(&st, &x.code)),
                        x.code == e.code,
                        x.tasks.len(),
                    )
                })
                .collect(),
        })
        .collect();
    let canonical = episode_href(&st, &e.code);
    let description = format!(
        "Episode {} of {}: {}. By the end you can {}. Exercises are checked by QED.",
        e.code,
        c.title,
        e.title,
        lower_first(&e.outcome)
    );
    let mut meta = Meta::new(
        &st,
        &canonical,
        &format!("{} {} · {}", e.code, e.title, c.title),
        &description,
    );
    meta.og_image = st.cfg.url(&format!("/og/learn/{}.png", util::seg(&e.code)));
    meta.og_image_alt = format!("Lean 4 from Scratch, episode {}: {}", e.code, e.title);
    let meta = match &e.youtube {
        Some(id) => meta.ld(json!({
            "@type": "VideoObject",
            "name": format!("{} {}", e.code, e.title),
            "description": description,
            "thumbnailUrl": st.cfg.url(&format!("/og/learn/{}.png", util::seg(&e.code))),
            "uploadDate": e.published,
            "embedUrl": format!("https://www.youtube-nocookie.com/embed/{id}"),
            "isPartOf": {"@type": "Course", "name": c.title, "url": st.cfg.url(&base(&st))},
        })),
        // A placeholder page until the video is out.
        None => meta.noindex(),
    };
    let robots = meta.robots;
    let page = EpisodePage {
        meta,
        chrome: Chrome::new(&st, "learn"),
        slug: c.slug.clone(),
        course_title: c.title.clone(),
        base: base(&st),
        code: e.code.clone(),
        title: e.title.clone(),
        outcome: lower_first(&e.outcome),
        module_label: module_label(m),
        module_name: m.name.clone(),
        youtube: e.youtube.clone(),
        minutes: e.minutes,
        poster: format!("/og/learn/{}.png", util::seg(&e.code)),
        chapters: e
            .chapters
            .iter()
            .map(|(t, n)| (t.clone(), seconds(t), n.clone()))
            .collect(),
        tasks,
        quiz,
        quiz_module: m.id.clone(),
        next: nav(&st, c.next(&e.code)),
        previous: nav(&st, c.previous(&e.code)),
        rail,
        lean: util::lean_version(&c.toolchain),
        learn_js: st.assets.url("learn.js"),
    };
    html(&page, robots)
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

/// `/learn/{course}/{episode}/{n}`: task `n` in the Lean playground, and
/// `/learn/{course}/{episode}/assignment.lean`: the episode's tasks as one file.
pub async fn task_link(
    State(st): State<Shared>,
    Path((slug, code, rest)): Path<(String, String, String)>,
) -> Response {
    let path = format!("/learn/{slug}/{code}/{rest}");
    if let Err(e) = course_or_404(&st, &slug) {
        return e.render(&st, &path);
    }
    let c = &st.course;
    let Some(e) = c.episode(&code).filter(|e| !e.tasks.is_empty()) else {
        return PageError::not_found(
            format!("Episode {code} has no tasks yet"),
            "Tasks appear on the episode's page when it is out.",
        )
        .render(&st, &path);
    };
    if rest == "assignment.lean" {
        let name = format!("lean-4-from-scratch-{}.lean", e.code.replace('.', "-"));
        return (
            [
                (
                    header::CONTENT_TYPE,
                    "text/plain; charset=utf-8".to_string(),
                ),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
                (header::CACHE_CONTROL, "public, max-age=300".to_string()),
            ],
            c.assignment_file(e),
        )
            .into_response();
    }
    match rest
        .parse::<usize>()
        .ok()
        .and_then(|n| e.tasks.get(n.checked_sub(1)?).map(|t| (n, t)))
        .filter(|(_, t)| t.kind == TaskKind::Lean)
    {
        Some((n, t)) => Redirect::to(&c.playground(e, n, t, &t.starter)).into_response(),
        None => PageError::not_found(
            format!("Episode {code} has no task {rest}"),
            "Open the episode's page to see its tasks.",
        )
        .render(&st, &path),
    }
}

// ---------------------------------------------------------------------------------------------
// Progress, watching, checks and quizzes: what `learn.js` calls.

fn progress_json(st: &AppState, p: &Progress, l: Option<&Learner>) -> serde_json::Value {
    let c = &st.course;
    let solved: Vec<&String> = p.solved.keys().collect();
    let parts: Vec<serde_json::Value> = c
        .parts()
        .iter()
        .map(|part| {
            let done = part
                .tasks
                .iter()
                .filter(|t| p.solved.contains_key(*t))
                .count();
            let quizzes = part
                .quizzes
                .iter()
                .filter(|q| p.quizzes.contains(q))
                .count();
            json!({
                "id": part.id, "name": part.name,
                "tasks": part.tasks.len(), "solved": done,
                "quizzes": part.quizzes.len(), "passed": quizzes,
            })
        })
        .collect();
    json!({
        "signed_in": l.is_some_and(|l| l.account.is_some()),
        "handle": l.and_then(|l| l.account.as_ref()).map(|a| a.name.clone()),
        "watched": p.watched,
        "solved": solved,
        "open": p.open.iter().map(|(id, task)| json!({"id": id, "task": task})).collect::<Vec<_>>(),
        "quizzes": p.quizzes,
        "parts": parts,
        "certificate_open": c.certificate.open,
        "merged": l.and_then(|l| l.merged).filter(|m| m.episodes + m.solved + m.checks > 0),
    })
}

/// `GET /learn/{course}/progress`: what this browser or account has done.
pub async fn progress(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Response {
    if slug != st.course.slug {
        return fail(
            &st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "No such course.",
            "Use /learn/lean-4-from-scratch.",
        );
    }
    let l = match learner(&st, &headers, None).await {
        Ok(l) => l,
        Err(e) => return db_error(&st, &headers, e),
    };
    let p = match &l {
        Some(l) => {
            match learn::progress(
                &st.db,
                st.blobs.as_deref(),
                l.id,
                &st.course.slug,
                st.course.statements(),
            )
            .await
            {
                Ok(p) => p,
                Err(e) => return db_error(&st, &headers, e),
            }
        }
        None => Progress::default(),
    };
    let r = axum::Json(progress_json(&st, &p, l.as_ref())).into_response();
    match &l {
        Some(l) => with_guest(&st, r, l),
        None => private(r),
    }
}

fn db_error(st: &AppState, headers: &HeaderMap, e: sqlx::Error) -> Response {
    tracing::warn!(error = %e, "learn: database error");
    fail(
        st,
        headers,
        StatusCode::SERVICE_UNAVAILABLE,
        "unavailable",
        "QED could not reach its database.",
        "Try again in a minute.",
    )
}

#[derive(Deserialize)]
pub struct WatchedForm {
    episode: String,
    #[serde(default)]
    watched: String,
}

/// `POST /learn/{course}/watched`: mark an episode watched, or not.
pub async fn watched(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(f): Form<WatchedForm>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return fail(
            &st,
            &headers,
            StatusCode::FORBIDDEN,
            "invalid_origin",
            "This form did not come from qedsquare.com.",
            "Open the episode's page and try again.",
        );
    }
    if slug != st.course.slug || st.course.episode(&f.episode).is_none() {
        return fail(
            &st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "No such episode.",
            "Open the course page.",
        );
    }
    let on = f.watched != "0";
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let l = match learner(&st, &headers, on.then_some(ip.as_str())).await {
        Ok(Some(l)) => l,
        Ok(None) if on => return too_many_guests(&st, &headers),
        Ok(None) => return private(StatusCode::NO_CONTENT.into_response()),
        Err(e) => return db_error(&st, &headers, e),
    };
    if let Err(e) = learn::set_watched(&st.db, l.id, &st.course.slug, &f.episode, on).await {
        return db_error(&st, &headers, e);
    }
    let r = if wants_json(&headers) {
        axum::Json(json!({"episode": f.episode, "watched": on})).into_response()
    } else {
        Redirect::to(&episode_href(&st, &f.episode)).into_response()
    };
    with_guest(&st, r, &l)
}

#[derive(Deserialize)]
pub struct CheckForm {
    task: String,
    proof: String,
}

/// `POST /learn/{course}/checks`: check a learner's proof of a task in QED's sandbox.
pub async fn submit(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(f): Form<CheckForm>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return fail(
            &st,
            &headers,
            StatusCode::FORBIDDEN,
            "invalid_origin",
            "This form did not come from qedsquare.com.",
            "Open the episode's page and try again.",
        );
    }
    let c = &st.course;
    // Questions, registry traces and pull requests are answered elsewhere.
    let Some((e, n, task)) = (slug == c.slug)
        .then(|| c.task(&f.task))
        .flatten()
        .filter(|(_, _, t)| t.kind == TaskKind::Lean)
    else {
        return fail(
            &st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "No such task.",
            "Open the episode's page and pick a task there.",
        );
    };
    if task.needs.is_some() {
        return fail(
            &st,
            &headers,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            &format!(
                "QED checks this task once it has Mathlib for {}.",
                util::lean_version(&c.toolchain)
            ),
            "Use the Lean playground meanwhile.",
        );
    }
    // QED judges a Lean task by its expected names, compared with the task's reference file,
    // and by its requirements. Course validation makes every Lean task state one of them.
    let reference_file = c.reference(e, n, task);
    if reference_file.is_none() && task.require.is_empty() {
        return fail(
            &st,
            &headers,
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "QED cannot check this task yet.",
            "Use the Lean playground meanwhile.",
        );
    }
    let theorem = task
        .expect
        .first()
        .map(String::as_str)
        .or_else(|| task.require.equivalent.as_ref().map(|q| q.theorem.trim()))
        .unwrap_or("");
    let proof = task
        .proof_theorem()
        .filter(|name| f.proof.contains(&format!("theorem {name} ")))
        .and_then(|_| course::proof_in_file(task, &f.proof))
        .unwrap_or_else(|| f.proof.clone());
    let max = task.max_region();
    if proof.trim().is_empty() || proof.len() > max || proof.contains('\0') {
        return fail(
            &st,
            &headers,
            StatusCode::BAD_REQUEST,
            "bad_proof",
            &format!("The proof is empty or longer than {} kB.", max / 1024),
            "Paste the lines that come after := by.",
        );
    }
    // A task that asks for an error takes only deletions from its starter: the error must come
    // from the starter's code, never from text the learner wrote that prints it.
    if task.require.error.is_some()
        && let Err(line) = course::only_deletes(&task.starter, &proof)
    {
        return fail(
            &st,
            &headers,
            StatusCode::BAD_REQUEST,
            "not_a_deletion",
            &format!("Only delete lines from the file; this line is new: {line}"),
            "Start again from the task's code and delete lines until only the error is left.",
        );
    }
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    if !st.limiter.hit(CHECKS, &format!("learn:{ip}")).allowed {
        return fail(
            &st,
            &headers,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "That's 60 checks from here in the past hour.",
            "Try again later, or use the Lean playground meanwhile.",
        );
    }
    let l = match learner(&st, &headers, Some(&ip)).await {
        Ok(Some(l)) => l,
        Ok(None) => return too_many_guests(&st, &headers),
        Err(err) => return db_error(&st, &headers, err),
    };
    let source = c.file(e, n, task, &proof);
    let revision = match qed_source::Revision::new(c.toolchain.clone(), source, None) {
        Ok(r) => r,
        Err(err) => {
            return fail(
                &st,
                &headers,
                StatusCode::BAD_REQUEST,
                "bad_proof",
                &format!("QED could not take this proof: {err}."),
                "Paste only the proof.",
            );
        }
    };
    let reference = match reference_file
        .map(|file| qed_source::Revision::new(c.toolchain.clone(), file, None))
        .transpose()
    {
        Ok(r) => r,
        Err(err) => {
            tracing::error!(error = %err, task = %f.task, "learn: the task's own file is not a revision");
            return fail(
                &st,
                &headers,
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "QED cannot check this task right now.",
                "Try another task, or come back later.",
            );
        }
    };
    let Some(statement) = c.statements().get(&f.task) else {
        return fail(
            &st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "No such task.",
            "Open the episode's page and pick a task there.",
        );
    };
    let (region, region_sha256) = c.region(e, n, task, &proof);
    let submission = learn::Submission {
        course: &c.slug,
        task: &f.task,
        theorem,
        statement_sha256: statement,
        revision: &revision,
        reference: reference.as_ref(),
        expect: &task.expect,
        requirements: &task.require,
        region,
        region_sha256: &region_sha256,
    };
    let id = match learn::submit(&st.db, l.id, &submission).await {
        Ok(id) => id,
        Err(learn::Error::Native(qed_core::db::native::Error::UnsupportedToolchain)) => {
            tracing::error!(toolchain = %c.toolchain, "learn: QED has no environment for the course's toolchain");
            return fail(
                &st,
                &headers,
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "QED cannot check this course's Lean version right now.",
                "Try again later; the Lean playground works meanwhile.",
            );
        }
        Err(err) => {
            tracing::error!(error = %err, "learn: could not queue a check");
            return fail(
                &st,
                &headers,
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                "QED could not queue the check.",
                "Try again in a minute.",
            );
        }
    };
    let url = format!("{}/checks/{id}", base(&st));
    let r = if wants_json(&headers) {
        (
            StatusCode::ACCEPTED,
            axum::Json(json!({"id": id, "url": url, "task": f.task})),
        )
            .into_response()
    } else {
        Redirect::to(&url).into_response()
    };
    with_guest(&st, r, &l)
}

fn check_json(st: &AppState, c: &Check) -> serde_json::Value {
    json!({
        "id": c.id, "task": c.task, "state": c.state, "outcome": c.outcome,
        "detail": c.detail, "step": c.step, "steps": c.steps,
        "log": c.log_seq.map(|s| json!({"seq": s, "url": format!("/api/v1/log/entries/{s}")})),
        "created_at": util::rfc3339(&c.created_at),
        "checked": c.settled_at.as_ref().map(util::day),
        "lean": util::lean_version(&st.course.toolchain),
    })
}

#[derive(Template)]
#[template(path = "learn_check.html")]
pub struct CheckPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub task: String,
    pub title: String,
    pub back: String,
    pub state: String,
    pub outcome: String,
    pub detail: String,
    pub step: String,
    pub log: Option<i64>,
    /// This page, to look again while the check runs.
    pub again: String,
}

/// `GET /learn/{course}/checks/{id}`: a check, as JSON for the script or as a page that reloads
/// itself until the check is done.
pub async fn check(
    State(st): State<Shared>,
    Path((slug, id)): Path<(String, Uuid)>,
    headers: HeaderMap,
) -> Response {
    let l = match learner(&st, &headers, None).await {
        Ok(Some(l)) if slug == st.course.slug => l,
        Ok(_) => {
            return fail(
                &st,
                &headers,
                StatusCode::NOT_FOUND,
                "not_found",
                "This browser has no such check.",
                "Checks belong to the browser or account that sent them.",
            );
        }
        Err(e) => return db_error(&st, &headers, e),
    };
    let c = match learn::check(&st.db, st.blobs.as_deref(), l.id, id).await {
        Ok(Some(c)) => c,
        Ok(None) => {
            return fail(
                &st,
                &headers,
                StatusCode::NOT_FOUND,
                "not_found",
                "This browser has no such check.",
                "Checks belong to the browser or account that sent them.",
            );
        }
        Err(e) => return db_error(&st, &headers, e),
    };
    if wants_json(&headers) {
        return with_guest(&st, axum::Json(check_json(&st, &c)).into_response(), &l);
    }
    let (episode, title) = match st.course.task(&c.task) {
        Some((e, _, t)) => (e.code.clone(), t.title.clone()),
        None => (String::new(), c.task.clone()),
    };
    let page = CheckPage {
        meta: Meta::new(&st, &format!("{}/checks/{id}", base(&st)), "Your check", "").noindex(),
        chrome: Chrome::new(&st, "learn"),
        task: c.task.clone(),
        title,
        back: format!(
            "{}#task-{}",
            episode_href(&st, &episode),
            c.task.rsplit('.').next().unwrap_or("1")
        ),
        state: c.state.clone(),
        outcome: c.outcome.clone().unwrap_or_default(),
        detail: c.detail.clone().unwrap_or_default(),
        step: c.step.clone().unwrap_or_default(),
        log: c.log_seq,
        again: format!("{}/checks/{id}", base(&st)),
    };
    private(html_status(&page, Some("noindex"), StatusCode::OK))
}

/// `POST /learn/{course}/quiz`: answer a module's quiz, from the script as `module` and
/// `answers` (`0,2,1`) or from the form as `module` and `q1`, `q2`, …. Every answer must be
/// right to pass. A wrong answer is marked wrong without saying which option is right.
pub async fn quiz(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(fields): Form<Vec<(String, String)>>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return fail(
            &st,
            &headers,
            StatusCode::FORBIDDEN,
            "invalid_origin",
            "This form did not come from qedsquare.com.",
            "Open the episode's page and try again.",
        );
    }
    let field = |name: &str| {
        fields
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let Some(m) = (slug == st.course.slug)
        .then(|| st.course.module(field("module").unwrap_or("")))
        .flatten()
        .filter(|m| !m.quiz.is_empty())
    else {
        return fail(
            &st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "No such quiz.",
            "Quizzes close each module.",
        );
    };
    let answers: Vec<Option<usize>> = match field("answers") {
        Some(a) => a.split(',').map(|a| a.trim().parse().ok()).collect(),
        None => (1..=m.quiz.len())
            .map(|n| field(&format!("q{n}")).and_then(|a| a.trim().parse().ok()))
            .collect(),
    };
    let right: Vec<bool> = m
        .quiz
        .iter()
        .enumerate()
        .map(|(i, q)| answers.get(i).copied().flatten() == Some(q.answer))
        .collect();
    let passed = right.iter().all(|r| *r);
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let l = match learner(&st, &headers, passed.then_some(ip.as_str())).await {
        Ok(None) if passed => return too_many_guests(&st, &headers),
        Ok(l) => l,
        Err(e) => return db_error(&st, &headers, e),
    };
    if passed
        && let Some(l) = &l
        && let Err(e) = learn::pass_quiz(&st.db, l.id, &st.course.slug, &m.id).await
    {
        return db_error(&st, &headers, e);
    }
    let why = |i: usize| -> String {
        if right[i] {
            m.quiz[i].explanation.clone()
        } else {
            String::new()
        }
    };
    let r = if wants_json(&headers) {
        let results: Vec<serde_json::Value> = (0..m.quiz.len())
            .map(|i| json!({"right": right[i], "explanation": why(i)}))
            .collect();
        axum::Json(json!({"module": m.id, "passed": passed, "results": results})).into_response()
    } else {
        let items = m
            .quiz
            .iter()
            .enumerate()
            .map(|(i, q)| (q.prompt.clone(), right[i], why(i)))
            .collect();
        let (title, message) = if passed {
            (
                "Quiz passed",
                "Every answer is right. It counts toward the certificate.",
            )
        } else {
            (
                "Not passed yet",
                "Go back, change the answers marked wrong and send the quiz again.",
            )
        };
        message_page(&st, StatusCode::OK, title, message, items)
    };
    match &l {
        Some(l) => with_guest(&st, r, l),
        None => private(r),
    }
}
