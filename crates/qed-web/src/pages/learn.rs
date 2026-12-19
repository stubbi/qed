//! `/learn`: the course, its episodes, checks of learners' proofs, quizzes and certificates
//! (docs/learn.md).
//!
//! Pages are the same for everyone and cached; a learner's progress comes from
//! `/learn/{course}/progress` through `learn.js`. Someone who has not signed in is a guest: a random
//! secret in an HttpOnly cookie, made the first time they record anything, names their progress.
//! Signing in moves it to the account (`auth::signed_in`).

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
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
    let back = (base(st), st.course.title.clone());
    message_page_back(st, status, title, message, items, back)
}

/// A message page whose link leads back to `back` (address, name).
fn message_page_back(
    st: &AppState,
    status: StatusCode,
    title: &str,
    message: &str,
    items: Vec<(String, bool, String)>,
    back: (String, String),
) -> Response {
    let page = MessagePage {
        meta: Meta::new(st, &base(st), title, message).noindex(),
        chrome: Chrome::new(st, "learn"),
        title: title.to_string(),
        message: message.to_string(),
        back,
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
// The course page (docs/superpowers/specs/2026-12-18-course-page-design.md): the title, one
// line, one button and a sample certificate, then every episode. The page is the same for
// everyone; `learn.js` turns it into the page of a learner with progress.

/// The ID on the sample certificate. It can never name a real one: IDs are eight characters
/// from an alphabet without `L` (`qed_core::db::learn::new_id`).
pub const SAMPLE_ID: &str = "L4-7Q2M";

pub struct EpRow {
    pub code: String,
    pub tasks: usize,
    pub title: String,
    pub href: Option<String>,
    pub status: String,
    /// Whether the video is out: the status gets the play mark.
    pub video: bool,
    /// The one episode to do next, with what its button says.
    pub next: Option<String>,
}

pub struct ModuleView {
    pub id: String,
    pub label: String,
    pub name: String,
    pub episodes: Vec<EpRow>,
}

#[derive(Template)]
#[template(path = "learn_course.html")]
pub struct CoursePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub slug: String,
    pub title: String,
    /// "42 episodes", from the course file.
    pub episodes: String,
    /// "62 tasks solved": every task on the certificate's path.
    pub solved: String,
    pub start: Option<(String, String)>,
    pub sample: String,
    pub core: Vec<ModuleView>,
    pub optional: Vec<ModuleView>,
    pub learn_js: String,
}

fn module_label(m: &course::Module) -> String {
    match m.kind {
        Kind::Core => format!("Module {}", m.id),
        Kind::Project => "Final project".into(),
        Kind::Optional => "Optional module".into(),
    }
}

/// What an episode's row says on the right: the length once the video is out, **Video soon**
/// when only its tasks are, **Not out yet** when neither is.
fn ep_status(e: &Episode) -> String {
    match (e.released(), e.minutes) {
        (true, Some(min)) => format!("{min} min"),
        (true, None) => "Video".into(),
        (false, _) if !e.tasks.is_empty() => "Video soon".into(),
        _ => "Not out yet".into(),
    }
}

/// The button on the Up next row; `learn.js` words it the same way when the row moves.
fn ep_go(e: &Episode) -> String {
    match (e.released(), e.minutes) {
        (true, Some(min)) => format!("Play, {min} min"),
        (true, None) => "Play".into(),
        _ => "Start".into(),
    }
}

fn module_view(st: &AppState, m: &course::Module, next: Option<&str>) -> ModuleView {
    let c = &st.course;
    ModuleView {
        id: m.id.clone(),
        label: module_label(m),
        name: m.name.clone(),
        episodes: c
            .episodes_of(&m.id)
            .map(|e| EpRow {
                code: e.code.clone(),
                tasks: e.counted_tasks(),
                title: e.title.clone(),
                href: e.open().then(|| episode_href(st, &e.code)),
                status: ep_status(e),
                video: e.released(),
                next: (next == Some(e.code.as_str())).then(|| ep_go(e)),
            })
            .collect(),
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
    // Search results quote this, so it promises video only once a video is out.
    let description = if c.episodes.iter().any(|e| e.released()) {
        "A free video course on Lean 4 with exercises QED checks. Write your first proof, then \
         learn to read a proof someone else or an AI wrote."
            .to_owned()
    } else {
        format!(
            "A free Lean 4 course in {} with tasks QED checks. Write your first proof, then \
             learn to read a proof someone else or an AI wrote.",
            util::plural(c.episodes.len() as i64, "episode", "episodes")
        )
    };
    let meta = Meta::new(&st, &path, &format!("{}, a free Lean course", c.title), &description)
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
    // A first visit starts at the first episode of the path with anything to do.
    let start = c.path().find(|e| e.open());
    let next = start.map(|e| e.code.as_str());
    let tasks = c
        .parts()
        .into_iter()
        .find(|p| p.id == "course")
        .map_or(0, |p| p.tasks.len());
    let page = CoursePage {
        meta,
        chrome: Chrome::new(&st, "learn"),
        slug: c.slug.clone(),
        title: c.title.clone(),
        episodes: util::plural(c.episodes.len() as i64, "episode", "episodes"),
        solved: util::plural(tasks as i64, "task solved", "tasks solved"),
        start: start.map(|e| (e.code.clone(), episode_href(&st, &e.code))),
        sample: format!("{}/certificates/{SAMPLE_ID}", st.cfg.host),
        core: c
            .modules
            .iter()
            .filter(|m| m.kind != Kind::Optional)
            .map(|m| module_view(&st, m, next))
            .collect(),
        optional: c
            .modules
            .iter()
            .filter(|m| m.kind == Kind::Optional)
            .map(|m| module_view(&st, m, next))
            .collect(),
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
    /// `lean`, `questions`, `registry` or `pullrequest`.
    pub kind: &'static str,
    /// The moment of the video that shows the method: `m:ss` and its second.
    pub at: Option<(String, u32)>,
    /// What counts, one plain line each, for screen readers.
    pub requirements: Vec<Req>,
    /// The same, as short tags on screen ([`tags`]).
    pub tags: Vec<Req>,
    /// The task's own page: `/learn/{course}/{episode}/{n}`.
    pub href: String,
    pub hints: Vec<String>,
    /// The question and the video's answer.
    pub prompt: Option<(String, String)>,
    /// Lean before the learner's region, as the video shows it.
    pub given: String,
    pub starter: String,
    /// Lean after the learner's region.
    pub after: String,
    /// The field's height in lines: the starter and four more, at least eight. The script grows
    /// it as the learner writes.
    pub rows: usize,
    pub theorem: String,
    pub playground: String,
    /// The file's lines before the region, for the script's playground links.
    pub header: String,
    /// The region is a tactic proof under the last line of `given`.
    pub proof: bool,
    /// The region holds a whole development (`plan_of`, `min_theorems`).
    pub project: bool,
    /// QED cannot check it yet: it needs Mathlib.
    pub needs_mathlib: bool,
    pub questions: Vec<AskView>,
    /// For a registry trace: whether it asks for the axioms, the status, the kernels.
    pub asks: (bool, bool, bool),
    /// For a pull request: the repository on GitHub.
    pub repository: String,
}

/// One requirement of a task: words, then code if any, then words.
pub struct Req {
    pub text: String,
    pub code: String,
    pub tail: String,
}

impl Req {
    fn words(text: &str) -> Req {
        Req {
            text: text.into(),
            code: String::new(),
            tail: String::new(),
        }
    }

    fn code(text: &str, code: &str, tail: &str) -> Req {
        Req {
            text: text.into(),
            code: code.into(),
            tail: tail.into(),
        }
    }
}

/// What a task asks for, one line each, in the order the learner meets them.
fn requirements(t: &course::Task) -> Vec<Req> {
    let r = &t.require;
    let mut out = Vec::new();
    match t.kind {
        TaskKind::Questions => out.push(Req::words("Every answer right")),
        TaskKind::Registry => out.push(Req::words("Your answers match QED's record of the entry")),
        TaskKind::PullRequest => {
            let opens = t.pull_request.roles.iter().any(|x| x == "opened");
            let reviews = t.pull_request.roles.iter().any(|x| x == "reviewed");
            out.push(Req::code(
                "A pull request in ",
                &t.pull_request.repository,
                "",
            ));
            out.push(Req::words(match (opens, reviews) {
                (true, true) => "Opened by you or reviewed by you",
                (true, false) => "Opened by you",
                _ => "Reviewed by you",
            }));
            out.push(Req::words("A draft counts. It does not need to be merged"));
        }
        TaskKind::Lean => {
            if let Some(want) = &r.error {
                out.push(Req::code("Must fail with: ", want.trim(), ""));
                out.push(Req::words("Only delete lines"));
                match r.max_declarations.unwrap_or(0) {
                    0 => out.push(Req::words("No declarations left in your code")),
                    n => out.push(Req::words(&format!(
                        "At most {} in your code",
                        util::plural(n as i64, "declaration", "declarations")
                    ))),
                }
                return out;
            }
            match t.proof_theorem() {
                Some(name) => out.push(Req::code("Lean accepts your proof of ", name, "")),
                None => out.push(Req::words("Lean accepts the file")),
            }
            if r.sorry {
                out.push(Req::code("", "sorry", " is fine in a plan"));
            } else {
                out.push(Req::code("No ", "sorry", ""));
            }
            if r.clean {
                out.push(Req::words("No warnings"));
            }
            for f in &r.forbid {
                out.push(Req::code("Without ", f.trim(), ""));
            }
            if let Some(eq) = &r.equivalent {
                out.push(Req::code("Name your theorem ", eq.theorem.trim(), ""));
                out.push(Req::words(
                    "QED proves your statement says the same as the sentence",
                ));
            }
            for line in &r.contains {
                out.push(Req::code("Keep the line ", line.trim(), ""));
            }
            if let Some(plan) = &r.plan_of {
                out.push(Req::code(
                    "Keep every theorem of your plan from task ",
                    plan,
                    "",
                ));
            }
            if r.min_theorems > 0 {
                out.push(Req::words(&format!(
                    "At least {} of your own",
                    util::plural(r.min_theorems as i64, "theorem", "theorems")
                )));
            }
            out.push(Req::words("Only Lean's standard axioms"));
        }
    }
    out
}

/// What a task asks for as short tags, in the order of [`requirements`]. The code a learner must
/// match stays in the tag; the full sentences are read to screen readers.
fn tags(t: &course::Task) -> Vec<Req> {
    let r = &t.require;
    let mut out = Vec::new();
    match t.kind {
        TaskKind::Questions => out.push(Req::words("Every answer right")),
        TaskKind::Registry => out.push(Req::words("Matches QED's record")),
        TaskKind::PullRequest => {
            let opens = t.pull_request.roles.iter().any(|x| x == "opened");
            let reviews = t.pull_request.roles.iter().any(|x| x == "reviewed");
            out.push(Req::code("", &t.pull_request.repository, ""));
            out.push(Req::words(match (opens, reviews) {
                (true, true) => "Opened or reviewed by you",
                (true, false) => "Opened by you",
                _ => "Reviewed by you",
            }));
            out.push(Req::words("Drafts count"));
        }
        TaskKind::Lean => {
            if let Some(want) = &r.error {
                out.push(Req::code("Fails with ", want.trim(), ""));
                out.push(Req::words("Only delete lines"));
                match r.max_declarations.unwrap_or(0) {
                    0 => out.push(Req::words("No declarations left")),
                    n => out.push(Req::words(&format!(
                        "At most {}",
                        util::plural(n as i64, "declaration", "declarations")
                    ))),
                }
                return out;
            }
            out.push(Req::words(if r.sorry {
                "sorry allowed"
            } else {
                "No sorry"
            }));
            if r.clean {
                out.push(Req::words("No warnings"));
            }
            for f in &r.forbid {
                out.push(Req::code("Without ", f.trim(), ""));
            }
            if let Some(eq) = &r.equivalent {
                out.push(Req::code("Theorem named ", eq.theorem.trim(), ""));
                out.push(Req::words("Says the same as the sentence"));
            }
            for line in &r.contains {
                out.push(Req::code("Keep ", line.trim(), ""));
            }
            if let Some(plan) = &r.plan_of {
                out.push(Req::code("Keeps the plan of task ", plan, ""));
            }
            if r.min_theorems > 0 {
                out.push(Req::words(&format!(
                    "At least {} of your own",
                    util::plural(r.min_theorems as i64, "theorem", "theorems")
                )));
            }
            out.push(Req::words("Standard axioms only"));
        }
    }
    out
}

fn task_view(c: &course::Course, e: &Episode, i: usize, t: &course::Task) -> TaskView {
    let lean = t.kind == TaskKind::Lean;
    let project = t.require.plan_of.is_some() || t.require.min_theorems > 0;
    let asked = |f: course::RegistryField| t.registry.fields.contains(&f);
    TaskView {
        id: format!("{}.{}", e.code, i + 1),
        n: i + 1,
        title: t.title.clone(),
        stars: "★".repeat(t.stars as usize),
        stars_label: util::plural(t.stars as i64, "star", "stars"),
        minutes: t.minutes(),
        kind: match t.kind {
            TaskKind::Lean => "lean",
            TaskKind::Questions => "questions",
            TaskKind::Registry => "registry",
            TaskKind::PullRequest => "pullrequest",
        },
        at: t
            .at
            .as_ref()
            .filter(|_| e.youtube.is_some())
            .map(|m| (m.clone(), course::seconds(m))),
        requirements: requirements(t),
        tags: tags(t),
        href: format!("/learn/{}/{}/{}", c.slug, util::seg(&e.code), i + 1),
        hints: t.hints.clone(),
        prompt: t.prompt.as_ref().map(|p| (p.ask.clone(), p.answer.clone())),
        given: t.given.trim_end().to_string(),
        starter: t.starter.clone(),
        after: t.after.trim().to_string(),
        rows: (t.starter.lines().count() + 4).max(8),
        theorem: t.proof_theorem().unwrap_or_default().to_string(),
        playground: if lean {
            c.playground(e, i + 1, t, &t.starter)
        } else {
            String::new()
        },
        header: if lean {
            c.before_region(e, i + 1, t)
        } else {
            String::new()
        },
        proof: t.is_proof(),
        project,
        needs_mathlib: t.needs.as_deref() == Some("mathlib"),
        questions: t
            .questions
            .iter()
            .enumerate()
            .map(|(k, q)| AskView {
                n: k + 1,
                name: format!("q{k}"),
                prompt: q.prompt.clone(),
                code: q.code.clone(),
                options: q.options.iter().cloned().enumerate().collect(),
            })
            .collect(),
        asks: (
            asked(course::RegistryField::Axioms),
            asked(course::RegistryField::Status),
            asked(course::RegistryField::Kernels),
        ),
        repository: t.pull_request.repository.clone(),
    }
}

/// A question of a questions task.
pub struct AskView {
    pub n: usize,
    /// The form field: `q0`, `q1`, ….
    pub name: String,
    pub prompt: String,
    pub code: String,
    pub options: Vec<(usize, String)>,
}

pub struct QuestionView {
    pub n: usize,
    pub prompt: String,
    pub code: String,
    pub options: Vec<(usize, String)>,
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
    pub youtube: Option<String>,
    pub minutes: Option<u32>,
    pub poster: String,
    pub chapters: Vec<(String, u32, String)>,
    pub tasks: Vec<TaskView>,
    /// Tasks that count toward the episode, without those QED cannot check yet.
    pub counted: usize,
    /// Whether any task is a Lean task: the page offers them as one file.
    pub has_lean: bool,
    /// The kernels QED runs, for a registry trace's checkboxes.
    pub kernels: Vec<&'static str>,
    /// The episode that shows how to read a statement, linked from a solved check's result.
    pub statements_episode: Option<String>,
    pub quiz: Vec<QuestionView>,
    pub quiz_module: String,
    pub next: Option<(String, String, String)>,
    pub previous: Option<(String, String, String)>,
    /// No episode follows this one: the page ends with the course, or the certificate.
    pub last: bool,
    pub lean: String,
    pub learn_js: String,
}

/// `/learn/{course}/{episode}/{n}`: one task on its own page, with the same body as in the
/// episode's list (spec 2026-12-18-episode-and-certificate-design.md, section 3).
#[derive(Template)]
#[template(path = "learn_task.html")]
pub struct TaskPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub slug: String,
    pub base: String,
    pub code: String,
    /// The episode's title and page.
    pub episode_title: String,
    pub episode: String,
    pub t: TaskView,
    /// How many tasks the episode has.
    pub total: usize,
    /// The moment of the video that shows the method, as the episode page's address.
    pub at: Option<(String, String)>,
    /// After a solve: the next task, or the next episode, or the course page.
    pub then: (String, String),
    pub kernels: Vec<&'static str>,
    pub statements_episode: Option<String>,
    pub lean: String,
    pub learn_js: String,
}

fn nav(st: &AppState, e: Option<&Episode>) -> Option<(String, String, String)> {
    e.filter(|e| e.open())
        .map(|e| (e.code.clone(), e.title.clone(), episode_href(st, &e.code)))
}

/// The kernels QED runs, for a registry trace's checkboxes.
fn kernel_names() -> Vec<&'static str> {
    qed_core::read::kernels::KERNELS
        .iter()
        .map(|(name, _)| *name)
        .collect()
}

/// The episode that shows how to read a statement, unless it is this one.
fn statements_episode(st: &AppState, e: &Episode) -> Option<String> {
    st.course
        .episode("4.1")
        .filter(|x| x.open() && x.code != e.code)
        .map(|x| episode_href(st, &x.code))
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
    let tasks = e
        .tasks
        .iter()
        .enumerate()
        .map(|(i, t)| task_view(c, e, i, t))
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
        &format!("{} {}", e.code, e.title),
        &description,
    )
    .in_context(&c.title);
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
        youtube: e.youtube.clone(),
        minutes: e.minutes,
        poster: format!("/og/learn/{}-poster.png", util::seg(&e.code)),
        chapters: e
            .chapters
            .iter()
            .map(|(t, n)| (t.clone(), course::seconds(t), n.clone()))
            .collect(),
        tasks,
        counted: e.counted_tasks(),
        has_lean: e.tasks.iter().any(|t| t.kind == TaskKind::Lean),
        kernels: kernel_names(),
        statements_episode: statements_episode(&st, e),
        quiz,
        quiz_module: m.id.clone(),
        next: nav(&st, c.next(&e.code)),
        previous: nav(&st, c.previous(&e.code)),
        last: c.next(&e.code).is_none(),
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

/// `/learn/{course}/{episode}/{n}`: task `n` on its own page, and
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
    // Only the number as written: `01` or `+1` would be a second address of the same page.
    let n = rest
        .parse::<usize>()
        .ok()
        .filter(|n| n.to_string() == rest && (1..=e.tasks.len()).contains(n));
    match n {
        Some(n) => task_page(&st, e, n),
        None => PageError::not_found_near(
            format!("Episode {} has no task {rest}", e.code),
            format!(
                "Episode {} has {}, numbered from 1.",
                e.code,
                util::plural(e.tasks.len() as i64, "task", "tasks")
            ),
            vec![(
                format!("Episode {}: {}", e.code, e.title),
                episode_href(&st, &e.code),
            )],
        )
        .render(&st, &path),
    }
}

/// Task `n` (counted from 1) of an episode on its own page.
fn task_page(st: &AppState, e: &Episode, n: usize) -> Response {
    let c = &st.course;
    let task = &e.tasks[n - 1];
    let mut t = task_view(c, e, n - 1, task);
    // Alone on its page, the field has room to be taller.
    t.rows = t.rows.max(14);
    let episode = episode_href(st, &e.code);
    let then = if n < e.tasks.len() {
        (
            format!("Next: task {}", n + 1),
            format!("{episode}/{}", n + 1),
        )
    } else if let Some(x) = c.next(&e.code).filter(|x| x.open()) {
        ("Next episode".to_string(), episode_href(st, &x.code))
    } else {
        ("Back to the course".to_string(), base(st))
    };
    let title = format!("Task {n} of {}: {}", e.code, task.title);
    let description = format!(
        "Task {n} of episode {} of {}, {}: {}. Write it here and QED checks it.",
        e.code, c.title, e.title, task.title
    );
    let mut meta = Meta::new(st, &t.href, &title, &description).in_context(&c.title);
    meta.og_image = st.cfg.url(&format!("/og/learn/{}.png", util::seg(&e.code)));
    meta.og_image_alt = format!("Lean 4 from Scratch, episode {}: {}", e.code, e.title);
    // Indexed exactly when the episode page is: once its video is out.
    let meta = match e.youtube {
        Some(_) => meta.ld(json!({
            "@type": "LearningResource",
            "name": title,
            "description": description,
            "learningResourceType": "exercise",
            "url": st.cfg.url(&t.href),
            "isPartOf": {"@type": "Course", "name": c.title, "url": st.cfg.url(&base(st))},
        })),
        None => meta.noindex(),
    };
    let robots = meta.robots;
    let page = TaskPage {
        meta,
        chrome: Chrome::new(st, "learn"),
        slug: c.slug.clone(),
        base: base(st),
        code: e.code.clone(),
        episode_title: e.title.clone(),
        at: t
            .at
            .as_ref()
            .map(|(m, secs)| (m.clone(), format!("{episode}#t={secs}"))),
        episode,
        total: e.tasks.len(),
        then,
        kernels: kernel_names(),
        statements_episode: statements_episode(st, e),
        lean: util::lean_version(&c.toolchain),
        learn_js: st.assets.url("learn.js"),
        t,
    };
    html(&page, robots)
}

// ---------------------------------------------------------------------------------------------
// Progress, watching, checks and quizzes: what `learn.js` calls.

/// A signed-in learner's name for the course page's certificate, and the ID of the course
/// certificate they claimed. Only the course page asks for it (`?hero=1`).
#[derive(Default)]
struct Holder {
    name: Option<String>,
    certificate: Option<String>,
}

async fn holder(st: &AppState, account: &Account) -> Result<Holder, sqlx::Error> {
    let claimed = learn::certificates(&st.db, account.id, true)
        .await?
        .into_iter()
        .find(|x| x.course == st.course.slug && x.part == "course");
    if let Some(cert) = claimed {
        return Ok(Holder {
            name: Some(cert.holder),
            certificate: Some(super::certificates::display_id(&cert.id)),
        });
    }
    let display = qed_core::db::signin::profile(&st.db, &account.name)
        .await?
        .map(|p| p.name)
        .filter(|n| !n.trim().is_empty());
    Ok(Holder {
        name: Some(display.unwrap_or_else(|| account.name.clone())),
        certificate: None,
    })
}

/// Whether each module on the certificate's path is done: every task that counts solved and its
/// quiz passed. A module with neither is never done.
fn modules_done(c: &course::Course, p: &Progress) -> Vec<serde_json::Value> {
    c.modules
        .iter()
        .filter(|m| m.kind != Kind::Optional)
        .map(|m| {
            let tasks: Vec<String> = c
                .episodes_of(&m.id)
                .flat_map(|e| {
                    e.tasks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.counts())
                        .map(move |(i, _)| format!("{}.{}", e.code, i + 1))
                })
                .collect();
            let quiz = m.quiz.is_empty() || p.quizzes.contains(&m.id);
            let something = !tasks.is_empty() || !m.quiz.is_empty();
            json!({"id": m.id, "done": something && quiz && tasks.iter().all(|t| p.done(t))})
        })
        .collect()
}

fn progress_json(
    st: &AppState,
    p: &Progress,
    l: Option<&Learner>,
    github: bool,
    holder: &Holder,
) -> serde_json::Value {
    let c = &st.course;
    let solved: Vec<&String> = p.solved.keys().collect();
    let parts: Vec<serde_json::Value> = c
        .parts()
        .iter()
        .map(|part| {
            let done = part.tasks.iter().filter(|t| p.done(t)).count();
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
        "github": github,
        "watched": p.watched,
        "solved": solved,
        "done": p.solved.keys().chain(p.answered.keys()).chain(p.found.keys())
            .collect::<std::collections::BTreeSet<_>>(),
        "answered": p.answered.keys().collect::<Vec<_>>(),
        "findings": p.findings.iter().map(finding_json).collect::<Vec<_>>(),
        "open": p.open.iter().map(|(id, task)| json!({"id": id, "task": task})).collect::<Vec<_>>(),
        "quizzes": p.quizzes,
        "parts": parts,
        "certificate_open": c.certificate.open,
        "modules": modules_done(c, p),
        "name": holder.name,
        "certificate": holder.certificate,
        "merged": l.and_then(|l| l.merged).filter(|m| m.episodes + m.solved + m.checks > 0),
    })
}

/// `GET /learn/{course}/progress`: what this browser or account has done.
#[derive(Deserialize)]
pub struct ProgressQuery {
    /// Set by the course page, the only page that shows the holder.
    hero: Option<String>,
}

pub async fn progress(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Query(q): Query<ProgressQuery>,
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
    if let Some(l) = &l {
        recheck_pull_requests(&st, l).await;
    }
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
    let github = match l.as_ref().and_then(|l| l.account.as_ref()) {
        Some(a) => match learn::github_login(&st.db, a.id).await {
            Ok(login) => login.is_some(),
            Err(e) => return db_error(&st, &headers, e),
        },
        None => false,
    };
    let holder = match l.as_ref().and_then(|l| l.account.as_ref()) {
        Some(a) if q.hero.is_some() => match holder(&st, a).await {
            Ok(h) => h,
            Err(e) => return db_error(&st, &headers, e),
        },
        _ => Holder::default(),
    };
    let r = axum::Json(progress_json(&st, &p, l.as_ref(), github, &holder)).into_response();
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
    if let Some(r) = refuse_origin(&st, &headers) {
        return r;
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
    if let Some(r) = refuse_origin(&st, &headers) {
        return r;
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
        Err(learn::Error::Native(qed_core::db::native::Error::UnsupportedToolchain(_))) => {
            tracing::error!(toolchain = %c.toolchain, "learn: QED has no environment for the course's toolchain");
            let (message, next) =
                crate::native::unsupported_toolchain_copy(&c.toolchain, &st.cfg.origin);
            return fail(
                &st,
                &headers,
                StatusCode::SERVICE_UNAVAILABLE,
                "unavailable",
                &message,
                &next,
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

/// One kernel's square for a check: its name, its verdict in words and the class of its mark.
pub struct KernelMark {
    pub name: String,
    pub verdict: &'static str,
    pub class: &'static str,
    /// The kernel is advisory: its mark is drawn short, at full colour.
    pub advisory: bool,
}

fn kernel_marks(c: &Check) -> Vec<KernelMark> {
    kernel_marks_of(&c.kernels)
}

/// The squares of a run's kernels, for a check and for the final project on a certificate.
pub(crate) fn kernel_marks_of(kernels: &[learn::KernelVerdict]) -> Vec<KernelMark> {
    kernels
        .iter()
        .map(|k| KernelMark {
            name: k.name.clone(),
            // The strip's words: "did not run", as the sentence under it says.
            verdict: match k.verdict {
                qed_core::read::kernels::Verdict::NotRun => "did not run",
                v => v.label(),
            },
            class: k.verdict.class(),
            advisory: !k.counts,
        })
        .collect()
}

/// The strip's text alternative and its visible words: every kernel and its verdict, counted
/// kernels grouped by verdict in the strip's order, then the advisory ones: "Kernels: Lean default
/// and nanoda accepted. lean4lean did not run. Advisory, not deciding: con-leche accepted."
pub(crate) fn kernels_text(marks: &[KernelMark]) -> String {
    let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
    for k in marks.iter().filter(|k| !k.advisory) {
        let verdict = k.verdict;
        match groups.iter_mut().find(|(v, _)| *v == verdict) {
            Some((_, names)) => names.push(&k.name),
            None => groups.push((verdict, vec![&k.name])),
        }
    }
    let mut sentences: Vec<String> = groups
        .iter()
        .map(|(verdict, names)| {
            let list = match names.split_last() {
                Some((last, [])) => last.to_string(),
                Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
                None => String::new(),
            };
            format!("{list} {verdict}.")
        })
        .collect();
    let advisory: Vec<String> = marks
        .iter()
        .filter(|k| k.advisory)
        .map(|k| format!("{} {}", k.name, k.verdict))
        .collect();
    if !advisory.is_empty() {
        sentences.push(format!("Advisory, not deciding: {}.", advisory.join(", ")));
    }
    format!("Kernels: {}", sentences.join(" "))
}

/// The count beside a solved check's strip, in the words of a theorem page: "6 of 6 counted
/// kernels accepted; 1 advisory kernel also ran", so that it accounts for every square drawn.
fn accepted_text(c: &Check) -> String {
    use qed_core::read::kernels::{Tally, Verdict};
    Tally {
        accepted: c
            .kernels
            .iter()
            .filter(|k| k.counts && k.verdict == Verdict::Accepted)
            .count(),
        counted: c.kernels.iter().filter(|k| k.counts).count(),
        advisory: c
            .kernels
            .iter()
            .filter(|k| !k.counts && k.verdict != Verdict::NotRun)
            .count(),
    }
    .sentence()
}

/// The axioms line of a solved check: "Axioms: none", or the list, with Lean's standard ones
/// named as such.
pub(crate) fn axioms_text(axioms: &[String]) -> String {
    if axioms.is_empty() {
        return "Axioms: none.".into();
    }
    let standard = axioms
        .iter()
        .all(|a| qed_core::listing::STANDARD_AXIOMS.contains(&a.as_str()));
    if standard {
        format!(
            "Axioms: Lean's standard axioms only ({}).",
            axioms.join(", ")
        )
    } else {
        format!("Axioms: {}.", axioms.join(", "))
    }
}

/// What a check that waits for a sandbox waits for: the interactive checks ahead of it, which
/// run before QED's other work, room in QED's cluster, or the backoff after a fault. Empty for a
/// check whose draft is queued as batch work.
fn ahead_text(c: &Check) -> String {
    match (c.waiting.as_deref(), c.ahead) {
        (Some("room"), _) => {
            "QED's cluster has no room for another run right now. Checks run first once it has."
                .into()
        }
        (Some(_), _) => {
            "QED's sandbox failed on the last attempt. QED tries again after a short wait.".into()
        }
        (None, None) => String::new(),
        (None, Some(0)) => "No check is ahead of yours. Checks run before QED's other work.".into(),
        (None, Some(1)) => "1 check is ahead of yours. Checks run before QED's other work.".into(),
        (None, Some(n)) => {
            format!("{n} checks are ahead of yours. Checks run before QED's other work.")
        }
    }
}

fn check_json(st: &AppState, c: &Check) -> serde_json::Value {
    let marks = kernel_marks(c);
    let explained = crate::lean_messages::explain(
        c.outcome.as_deref().unwrap_or(""),
        c.detail.as_deref().unwrap_or(""),
    );
    json!({
        "id": c.id, "task": c.task, "state": c.state, "outcome": c.outcome,
        "ahead": c.ahead, "waiting": c.waiting, "ahead_text": ahead_text(c),
        "detail": c.detail, "step": c.step, "steps": c.steps,
        "log": c.log_seq.map(|s| json!({"seq": s, "url": format!("/api/v1/log/entries/{s}")})),
        "created_at": util::rfc3339(&c.created_at),
        "checked": c.settled_at.as_ref().map(util::day),
        "lean": util::lean_version(&st.course.toolchain),
        "kernels": c.kernels,
        "marks": marks.iter().map(|k| json!({"name": k.name, "verdict": k.verdict, "class": k.class, "advisory": k.advisory})).collect::<Vec<_>>(),
        "kernels_text": (!marks.is_empty()).then(|| kernels_text(&marks)),
        "accepted": (!marks.is_empty()).then(|| accepted_text(c)),
        "theorems": c.theorems,
        "axioms": c.axioms,
        "axioms_text": c.settled_at.is_some().then(|| axioms_text(&c.axioms)),
        "error": explained,
        "region": c.region,
        "outputs": c.outputs,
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
    /// What a queued check waits for ([`ahead_text`]).
    pub ahead: String,
    pub outcome: String,
    pub detail: String,
    pub log: Option<i64>,
    /// This page, to look again while the check runs; it keeps a stopped refresh stopped.
    pub again: String,
    /// The page reloads itself: the check runs and the learner did not stop it.
    pub refresh: bool,
    /// This page without the reload.
    pub stop: String,
    /// When the check was sent, as `HH:MM` UTC.
    pub sent: String,
    /// The steps of the run, named, with their state in words.
    pub steps: Vec<(String, String)>,
    pub lean: String,
    pub theorems: Vec<String>,
    pub marks: Vec<KernelMark>,
    pub kernels_text: String,
    /// "6 of 6 counted kernels accepted" ([`accepted_text`]).
    pub accepted: String,
    /// What the task asks for, in full, under the result.
    pub requirements: Vec<Req>,
    pub axioms_text: String,
    /// The episode that shows how to read a statement.
    pub statements_episode: Option<String>,
    pub outputs: Vec<String>,
    pub error: Option<crate::lean_messages::Explained>,
    /// The learner's lines around the error: number, text, whether it is the error's line.
    pub excerpt: Vec<(u32, String, bool)>,
    /// Lean's message ends with the goal still to prove, so it is not shown twice.
    pub goal_in_message: bool,
}

/// The learner's lines to show with an error, counted from 1, each with whether it is the
/// error's line: up to two either side of the error's line, or the last three when the error is
/// next to the end of their code. Blank lines at the end are not shown.
fn excerpt(region: &str, e: Option<&crate::lean_messages::Explained>) -> Vec<(u32, String, bool)> {
    let mut lines: Vec<&str> = region.lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let numbered = lines
        .iter()
        .enumerate()
        .map(|(i, l)| (i as u32 + 1, l.to_string()));
    match e {
        Some(e) if e.at_end => {
            let from = (lines.len() as u32).saturating_sub(2);
            numbered
                .filter(|(n, _)| *n >= from)
                .map(|(n, l)| (n, l, false))
                .collect()
        }
        Some(crate::lean_messages::Explained {
            line: Some(line), ..
        }) => numbered
            .filter(|(n, _)| n + 2 >= *line && *n <= line + 2)
            .map(|(n, l)| (n, l, n == *line))
            .collect(),
        _ => Vec::new(),
    }
}

/// A run's step in the learner's words.
fn step_name(name: &str) -> String {
    if let Some(k) = name.strip_prefix("kernel:") {
        return format!("Replay in the kernel {k}");
    }
    if name.starts_with("build") {
        return "Build the file".into();
    }
    if name.starts_with("export") {
        return "Export what Lean checked".into();
    }
    if name.starts_with("analy") {
        return "Read the theorems".into();
    }
    name.replace('_', " ")
}

/// `GET /learn/{course}/checks/{id}/events`: the check as server-sent events (ADR 0055). Each
/// `check` event carries what the check's JSON carries, once at first and again whenever that
/// changes; the stream ends with the event of a check that is done. It reads the check when the
/// database announces a change of its candidates, and every 2 s while the check is queued, for
/// where it stands. A browser or account without the check gets the JSON's 404. Opening a stream
/// counts against the address's API reads (`ratelimit::READ`); a learner has at most
/// `live::PER_FOLLOWER` streams open, and the stream ends when its session ends or its guest is
/// gone (`live::RECHECK_READS`). A refused stream leaves the page to poll.
pub async fn check_events(
    State(st): State<Shared>,
    Path((slug, id)): Path<(String, Uuid)>,
    Peer(peer): Peer,
    headers: HeaderMap,
) -> Response {
    let not_found = |st: &AppState| {
        fail(
            st,
            &headers,
            StatusCode::NOT_FOUND,
            "not_found",
            "This browser has no such check.",
            "Checks belong to the browser or account that sent them.",
        )
    };
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let read_limit = st.limiter.hit(ratelimit::READ, &ip);
    if !read_limit.allowed {
        let mut r = fail(
            &st,
            &headers,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            &format!("That's {} reads from here this minute.", read_limit.limit),
            "The page asks for the check by itself meanwhile.",
        );
        for (k, v) in read_limit.headers() {
            if let Ok(v) = HeaderValue::from_str(&v) {
                r.headers_mut().insert(k, v);
            }
        }
        return r;
    }
    let l = match learner(&st, &headers, None).await {
        Ok(Some(l)) if slug == st.course.slug => l,
        Ok(_) => return not_found(&st),
        Err(e) => return db_error(&st, &headers, e),
    };
    let candidates = match learn::check_candidates(&st.db, l.id, id).await {
        Ok(Some(c)) => c,
        Ok(None) => return not_found(&st),
        Err(e) => return db_error(&st, &headers, e),
    };
    let slot = match st.changes.open(&format!("learner:{}", l.id)) {
        Ok(slot) => slot,
        Err(refused) => {
            let (status, code, message) = match refused {
                crate::live::Refused::Follower => (
                    StatusCode::TOO_MANY_REQUESTS,
                    "too_many_streams",
                    format!(
                        "This browser follows {} checks already.",
                        crate::live::PER_FOLLOWER
                    ),
                ),
                crate::live::Refused::Process | crate::live::Refused::Stopping => (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "QED follows as many checks as it can right now.".to_string(),
                ),
            };
            let mut r = fail(
                &st,
                &headers,
                status,
                code,
                &message,
                "The page asks for the check by itself meanwhile.",
            );
            r.headers_mut().insert(
                header::RETRY_AFTER,
                HeaderValue::from_static(crate::live::RETRY_AFTER),
            );
            return r;
        }
    };
    let (reader, checker, learner_id) = (st.clone(), st.clone(), l.id);
    let (asked, account) = (headers.clone(), l.account.as_ref().map(|a| a.id));
    let allowed = move || {
        let (st, headers) = (checker.clone(), asked.clone());
        async move { still_learner(&st, &headers, learner_id, account).await }
    };
    let read = move || {
        let st = reader.clone();
        async move {
            let c = learn::check(&st.db, st.blobs.as_deref(), learner_id, id).await?;
            Ok(c.map(|c| crate::live::Read {
                data: check_json(&st, &c),
                last: c.state == "done",
                every: if c.state == "queued" {
                    crate::live::QUEUED_EVERY
                } else {
                    crate::live::RUNNING_EVERY
                },
            }))
        }
    };
    let events = crate::live::follow(&st.changes, slot, candidates, "check", read, allowed);
    with_guest(&st, crate::live::respond(events), &l)
}

/// Whether the request's cookies still name learner `id`: the account's session has not ended, or
/// the guest is still that guest. `None` when the database did not answer.
async fn still_learner(
    st: &AppState,
    headers: &HeaderMap,
    id: Uuid,
    account: Option<Uuid>,
) -> Option<bool> {
    match account {
        Some(account) => crate::workspace::account(st, headers)
            .await
            .ok()
            .map(|a| a.is_some_and(|a| a.id == account)),
        None => match guest_digest(st, headers) {
            Some(digest) => learn::for_guest(&st.db, &digest, false)
                .await
                .ok()
                .map(|guest| guest == Some(id)),
            None => Some(false),
        },
    }
}

/// The check page's query: `refresh=0` stops the page reloading itself.
#[derive(Deserialize)]
pub struct CheckQuery {
    #[serde(default)]
    refresh: Option<String>,
}

/// `GET /learn/{course}/checks/{id}`: a check, as JSON for the script or as a page that reloads
/// itself until the check is done.
pub async fn check(
    State(st): State<Shared>,
    Path((slug, id)): Path<(String, Uuid)>,
    Query(q): Query<CheckQuery>,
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
    let (back, title, statements, reqs) = match st.course.task(&c.task) {
        Some((e, n, t)) => (
            task_href(&st, e, n).0,
            t.title.clone(),
            statements_episode(&st, e),
            requirements(t),
        ),
        None => (base(&st), c.task.clone(), None, vec![]),
    };
    let marks = kernel_marks(&c);
    let stopped = q.refresh.as_deref() == Some("0");
    let error = crate::lean_messages::explain(
        c.outcome.as_deref().unwrap_or(""),
        c.detail.as_deref().unwrap_or(""),
    );
    let page = CheckPage {
        meta: Meta::new(&st, &format!("{}/checks/{id}", base(&st)), "Your check", "").noindex(),
        chrome: Chrome::new(&st, "learn"),
        task: c.task.clone(),
        title,
        back,
        state: c.state.clone(),
        ahead: ahead_text(&c),
        outcome: c.outcome.clone().unwrap_or_default(),
        detail: c.detail.clone().unwrap_or_default(),
        log: c.log_seq,
        again: format!(
            "{}/checks/{id}{}",
            base(&st),
            if stopped { "?refresh=0" } else { "" }
        ),
        refresh: c.state != "done" && !stopped,
        stop: format!("{}/checks/{id}?refresh=0", base(&st)),
        sent: c.created_at.format("%H:%M").to_string(),
        steps: c
            .steps
            .iter()
            .map(|s| (step_name(&s.name), s.status.clone()))
            .collect(),
        lean: util::lean_version(&st.course.toolchain),
        theorems: c.theorems.clone(),
        kernels_text: if marks.is_empty() {
            String::new()
        } else {
            kernels_text(&marks)
        },
        accepted: accepted_text(&c),
        requirements: reqs,
        marks,
        axioms_text: axioms_text(&c.axioms),
        statements_episode: statements,
        outputs: c.outputs.clone(),
        excerpt: excerpt(&c.region, error.as_ref()),
        goal_in_message: error
            .as_ref()
            .and_then(|e| {
                e.goal
                    .as_ref()
                    .map(|g| e.message.trim_end().ends_with(g.as_str()))
            })
            .unwrap_or(false),
        error,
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
    if let Some(r) = refuse_origin(&st, &headers) {
        return r;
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

// ---------------------------------------------------------------------------------------------
// Questions, registry traces and pull requests.

/// A form's fields, which may repeat (`kernels` from checkboxes).
type Fields = Vec<(String, String)>;

fn field<'a>(fields: &'a Fields, name: &str) -> Option<&'a str> {
    fields
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// Every value given for `name`, each split at `separators`, trimmed, without empty ones.
fn values(fields: &Fields, name: &str, separators: &[char]) -> Vec<String> {
    fields
        .iter()
        .filter(|(k, _)| k == name)
        .flat_map(|(_, v)| v.split(separators))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .collect()
}

/// Task `n`'s own page, and its name for a link back to it.
fn task_href(st: &AppState, e: &Episode, n: usize) -> (String, String) {
    (
        format!("{}/{n}", episode_href(st, &e.code)),
        format!("task {n} of {}", e.code),
    )
}

/// Every POST of the course must name the site as its `Origin`, as a browser does for a form
/// sent from the site's own page. A script or an agent sends the header itself.
fn refuse_origin(st: &AppState, headers: &HeaderMap) -> Option<Response> {
    verify_origin(st, headers).err().map(|_| {
        fail(
            st,
            headers,
            StatusCode::FORBIDDEN,
            "invalid_origin",
            &format!("This request did not come from {}.", st.cfg.host),
            &format!(
                "Send it from the episode's page. A script or an agent sends the header \
                 Origin: {} with every POST.",
                st.cfg.origin
            ),
        )
    })
}

fn no_task(st: &AppState, headers: &HeaderMap) -> Response {
    fail(
        st,
        headers,
        StatusCode::NOT_FOUND,
        "not_found",
        "No such task.",
        "Open the episode's page and pick a task there.",
    )
}

/// "1", "1 and 3", "1, 2 and 4".
fn numbers(ns: &[usize]) -> String {
    let words: Vec<String> = ns.iter().map(|n| n.to_string()).collect();
    match words.split_last() {
        Some((last, [])) => last.clone(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

pub struct AnsweredQuestion {
    pub n: usize,
    /// The form field: `q0`, `q1`, ….
    pub name: String,
    pub prompt: String,
    pub code: String,
    /// Index, text, whether the learner chose it, and why it is right or wrong (only once the
    /// question was answered right).
    pub options: Vec<(usize, String, bool, String)>,
    pub right: bool,
    /// Whether the learner chose an option at all.
    pub answered: bool,
    pub explanation: String,
}

#[derive(Template)]
#[template(path = "learn_answers.html")]
pub struct AnswersPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub title: String,
    pub message: String,
    pub action: String,
    pub task: String,
    pub questions: Vec<AnsweredQuestion>,
    pub right: bool,
    pub back: (String, String),
}

/// `POST /learn/{course}/answers`: answer every question of a task, as `task` and `q0`, `q1`, …
/// (the option's index) or as `task` and `answers` (`1,0`). All right records the task in its
/// current version; otherwise the reply says which questions are wrong, never which option is
/// right, and the page keeps the learner's choices.
pub async fn answers(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(fields): Form<Fields>,
) -> Response {
    if let Some(r) = refuse_origin(&st, &headers) {
        return r;
    }
    let c = &st.course;
    let id = field(&fields, "task").unwrap_or("");
    let Some((e, n, task)) = (slug == c.slug)
        .then(|| c.task(id))
        .flatten()
        .filter(|(_, _, t)| t.kind == TaskKind::Questions)
    else {
        return no_task(&st, &headers);
    };
    let Some(hash) = c.statements().get(id) else {
        return no_task(&st, &headers);
    };
    let chosen: Vec<Option<usize>> = match field(&fields, "answers") {
        Some(a) => a.split(',').map(|a| a.trim().parse().ok()).collect(),
        None => (0..task.questions.len())
            .map(|i| field(&fields, &format!("q{i}")).and_then(|a| a.trim().parse().ok()))
            .collect(),
    };
    let right: Vec<bool> = task
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| chosen.get(i).copied().flatten() == Some(q.answer))
        .collect();
    let all = right.iter().all(|r| *r);
    let wrong: Vec<usize> = (0..right.len())
        .filter(|i| !right[*i])
        .map(|i| i + 1)
        .collect();
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    if !st.limiter.hit(CHECKS, &format!("learn:{ip}")).allowed {
        return fail(
            &st,
            &headers,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "That's 60 checks from here in the past hour.",
            "Try again later.",
        );
    }
    let l = match learner(&st, &headers, all.then_some(ip.as_str())).await {
        Ok(None) if all => return too_many_guests(&st, &headers),
        Ok(l) => l,
        Err(err) => return db_error(&st, &headers, err),
    };
    if all
        && let Some(l) = &l
        && let Err(err) = learn::answer(&st.db, l.id, &c.slug, id, hash).await
    {
        return db_error(&st, &headers, err);
    }
    let (title, message) = if all {
        (
            "Every answer is right".to_string(),
            "It counts toward the certificate.".to_string(),
        )
    } else if wrong.len() == 1 {
        (
            "Not right yet".to_string(),
            format!(
                "Question {} is not right yet. Change it and send the answers again.",
                numbers(&wrong)
            ),
        )
    } else {
        (
            "Not right yet".to_string(),
            format!(
                "Questions {} are not right yet. Change them and send the answers again.",
                numbers(&wrong)
            ),
        )
    };
    let r = if wants_json(&headers) {
        let results: Vec<serde_json::Value> = task
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| {
                let (why, options) = if right[i] {
                    (q.explanation.as_str(), q.explanations.as_slice())
                } else {
                    ("", &[][..])
                };
                json!({"n": i + 1, "right": right[i], "explanation": why, "options": options})
            })
            .collect();
        axum::Json(json!({
            "task": id, "right": all, "wrong": wrong, "message": message, "results": results,
        }))
        .into_response()
    } else {
        let questions = task
            .questions
            .iter()
            .enumerate()
            .map(|(i, q)| AnsweredQuestion {
                n: i + 1,
                name: format!("q{i}"),
                prompt: q.prompt.clone(),
                code: q.code.clone(),
                options: q
                    .options
                    .iter()
                    .enumerate()
                    .map(|(k, o)| {
                        let why = if right[i] {
                            q.explanations.get(k).cloned().unwrap_or_default()
                        } else {
                            String::new()
                        };
                        (
                            k,
                            o.clone(),
                            chosen.get(i).copied().flatten() == Some(k),
                            why,
                        )
                    })
                    .collect(),
                right: right[i],
                answered: chosen.get(i).copied().flatten().is_some(),
                explanation: if right[i] {
                    q.explanation.clone()
                } else {
                    String::new()
                },
            })
            .collect();
        let page = AnswersPage {
            meta: Meta::new(&st, &episode_href(&st, &e.code), &title, &message).noindex(),
            chrome: Chrome::new(&st, "learn"),
            title,
            message,
            action: format!("{}/answers", base(&st)),
            task: id.to_string(),
            questions,
            right: all,
            back: task_href(&st, e, n),
        };
        private(html_status(&page, Some("noindex"), StatusCode::OK))
    };
    match &l {
        Some(l) => with_guest(&st, r, l),
        None => private(r),
    }
}

fn finding_json(f: &learn::Finding) -> serde_json::Value {
    json!({
        "id": f.id, "task": f.task, "kind": f.kind, "subject": f.subject, "state": f.state,
        "detail": f.detail, "verification_id": f.verification_id,
        "created_at": util::rfc3339(&f.created_at),
    })
}

/// A recorded finding, as JSON for the script or as a page that leads back to its task.
fn finding_reply(
    st: &AppState,
    headers: &HeaderMap,
    l: &Learner,
    (e, n): (&Episode, usize),
    f: &learn::Finding,
    differs: &[&str],
) -> Response {
    let r = if wants_json(headers) {
        let mut v = finding_json(f);
        v["differs"] = json!(differs);
        axum::Json(v).into_response()
    } else {
        let title = match f.state.as_str() {
            "solved" => "QED's record agrees",
            "waiting" => "Waiting for GitHub",
            _ => "Not right yet",
        };
        message_page_back(
            st,
            StatusCode::OK,
            title,
            f.detail.as_deref().unwrap_or(""),
            vec![],
            task_href(st, e, n),
        )
    };
    with_guest(st, r, l)
}

/// `POST /learn/{course}/findings`: what a learner found about a QED entry (`task`, `subject`,
/// `axioms`, `status`, `kernels`) or the address of their pull request (`task`, `subject`).
pub async fn findings(
    State(st): State<Shared>,
    Path(slug): Path<String>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(fields): Form<Fields>,
) -> Response {
    if let Some(r) = refuse_origin(&st, &headers) {
        return r;
    }
    let c = &st.course;
    let id = field(&fields, "task").unwrap_or("");
    let Some((e, n, task)) = (slug == c.slug)
        .then(|| c.task(id))
        .flatten()
        .filter(|(_, _, t)| matches!(t.kind, TaskKind::Registry | TaskKind::PullRequest))
    else {
        return no_task(&st, &headers);
    };
    let Some(hash) = c.statements().get(id) else {
        return no_task(&st, &headers);
    };
    let subject = field(&fields, "subject").unwrap_or("").trim();
    if subject.is_empty() || subject.len() > 500 {
        let next = if task.kind == TaskKind::Registry {
            "Paste the address of the entry's page, or its Lean name."
        } else {
            "Paste the address of the pull request on GitHub."
        };
        return fail(
            &st,
            &headers,
            StatusCode::BAD_REQUEST,
            "bad_subject",
            "Say which one you mean.",
            next,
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
            "Try again later.",
        );
    }
    let new = Finding {
        course: &c.slug,
        task: id,
        task_sha256: hash,
        episode: (e, n),
        subject,
    };
    if task.kind == TaskKind::Registry {
        registry_finding(&st, &headers, &ip, &new, &task.registry, &fields).await
    } else {
        pull_request_finding(&st, &headers, &new, &task.pull_request).await
    }
}

/// What every finding names.
struct Finding<'a> {
    course: &'a str,
    task: &'a str,
    task_sha256: &'a str,
    episode: (&'a Episode, usize),
    subject: &'a str,
}

/// What a learner's subject says about where it points.
enum Page<'a> {
    /// The path of a page on QED's own host.
    Own(&'a str),
    /// A URL on another host.
    Elsewhere,
    /// Not a URL.
    NotUrl,
}

/// Read `subject` as a URL: `https://qedsquare.com/o/r/X`, or `qedsquare.com/o/r/X` without the
/// scheme. QED's host counts with or without `www.`, and so does the retired host of the official
/// site. A subject without a scheme whose first segment is not QED's host is not a URL: it may be
/// a slug such as `mathlib/Nat.Prime.two_le`.
fn own_page<'a>(st: &AppState, subject: &'a str) -> Page<'a> {
    let (rest, scheme) = match subject.split_once("://") {
        Some((_, rest)) => (rest, true),
        None => (subject, false),
    };
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    let host = host.split(':').next().unwrap_or(host).to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let own = host == st.cfg.host.to_ascii_lowercase()
        || (st.cfg.host == "qedsquare.com" && host == "qed.so");
    match (own, scheme) {
        (true, _) if path.starts_with('/') => Page::Own(path),
        (true, _) => Page::Own("/"),
        (false, true) => Page::Elsewhere,
        (false, false) => Page::NotUrl,
    }
}

/// The slug of the entry a learner names: the address of its page (`…/{owner}/{repo}/{name}`, or
/// the old `…/t/{project}/{name}`), its slug (`{project}/{name}`), or its Lean name when one
/// public entry has it. `Err` is the reply to send.
async fn entry_slug(
    st: &AppState,
    headers: &HeaderMap,
    subject: &str,
) -> Result<Option<String>, Response> {
    let subject = subject.trim();
    // A page's address: a URL on QED's own host, with or without its scheme, or a path from the
    // site's root. A URL on another host names no entry of QED.
    let path = match own_page(st, subject) {
        Page::Own(path) => Some(path),
        Page::Elsewhere => return Ok(None),
        Page::NotUrl => subject.starts_with('/').then_some(subject),
    };
    if let Some(path) = path {
        let path = path.split(['?', '#']).next().unwrap_or("");
        if !path.starts_with("/t/") {
            return page_slug(st, path.strip_suffix(".md").unwrap_or(path))
                .await
                .map_err(|err| db_error(st, headers, err));
        }
    }
    if let Some(i) = subject.find("/t/") {
        let path = &subject[i + 3..];
        let path = path.split(['?', '#']).next().unwrap_or("");
        let decoded: Vec<String> = path
            .split('/')
            .map(|p| {
                percent_encoding::percent_decode_str(p)
                    .decode_utf8_lossy()
                    .to_string()
            })
            .collect();
        return Ok(match decoded.split_first() {
            Some((project, name)) if !project.is_empty() && !name.is_empty() => {
                Some(format!("{project}/{}", name.join("/")))
            }
            _ => None,
        });
    }
    // A Lean name has no slash, so `project/Name` is an entry's slug.
    if subject.contains('/') {
        return Ok(Some(subject.to_string()));
    }
    let slugs = qed_core::read::theorems::public_slugs_named(&st.db, subject, 2)
        .await
        .map_err(|err| db_error(st, headers, err))?;
    if slugs.len() > 1 {
        return Err(fail(
            st,
            headers,
            StatusCode::CONFLICT,
            "ambiguous",
            &format!("More than one project has a theorem named {subject}."),
            "Paste the address of the entry's page instead.",
        ));
    }
    Ok(slugs.into_iter().next())
}

/// The slug of the public theorem whose page is at `path` (`/{address}/{name}`).
async fn page_slug(st: &AppState, path: &str) -> Result<Option<String>, sqlx::Error> {
    let Some(segments) = util::segments(path) else {
        return Ok(None);
    };
    let parts: Vec<&str> = segments.iter().map(String::as_str).collect();
    match qed_core::read::resolve::resolve(&st.db, &parts).await? {
        Some(qed_core::read::resolve::Resolved::Theorem {
            project_id, name, ..
        }) => {
            sqlx::query_scalar(
                "select slug from theorems where project_id = $1 and name = $2 and visibility = 'public'",
            )
            .bind(project_id)
            .bind(name)
            .fetch_optional(&st.db)
            .await
        }
        _ => Ok(None),
    }
}

/// The hex digits of the run a learner names: the address of its page (`…/runs/{id}`, or the
/// old `…/v/{id}`) or its ID. `None` when it names no run.
fn run_hex(v: &str) -> Option<String> {
    let v = v.trim();
    let at = v
        .rfind("/runs/")
        .map(|i| i + "/runs/".len())
        .or_else(|| v.rfind("/v/").map(|i| i + "/v/".len()));
    let id = match at {
        Some(i) => v[i..].split(['/', '?', '#']).next().unwrap_or(""),
        None => v,
    };
    qed_core::address::run_prefix(id)
}

/// Whether the address digits `hex` name the run `id`.
fn names_run(hex: &str, id: Uuid) -> bool {
    id.simple().to_string().starts_with(hex)
}

/// A status as a learner may write it: the word the entry page shows.
fn status_word(s: &str) -> String {
    let s = s.trim().to_ascii_lowercase();
    match s.as_str() {
        "verified, conditional" | "conditional" | "verified conditional" => "conditional".into(),
        _ => s,
    }
}

/// One run's record of an entry, as the trace is compared with it.
struct Record {
    verification_id: Option<Uuid>,
    axioms: Vec<String>,
    status: String,
    /// The kernels as the theorem queries return them (`kernels::from_json`).
    kernels: serde_json::Value,
    finished_at: Option<chrono::DateTime<chrono::Utc>>,
}

/// An earlier public run of the entry `t`, from the list its page shows, or `None` when the
/// address digits `hex` name none of them, or more than one.
async fn earlier_record(
    st: &AppState,
    t: &qed_core::read::theorems::TheoremDetail,
    hex: &str,
) -> Result<Option<Record>, sqlx::Error> {
    use qed_core::read::theorems;
    let pair = t.candidate_kind.as_deref() == Some("pair") || t.polarity.is_some();
    let runs = theorems::runs(&st.db, t.project_id, &t.name, t.verification_id, pair).await?;
    let mut named = runs
        .into_iter()
        .filter(|r| names_run(hex, r.verification_id));
    let (Some(run), None) = (named.next(), named.next()) else {
        return Ok(None);
    };
    let v = run.verification_id;
    let name = t.declaration_name.as_deref().unwrap_or(&t.name);
    let Some(r) = theorems::run_record(&st.db, v, name).await? else {
        return Ok(None);
    };
    let Some(status) = r.status else {
        tracing::warn!(verification = %v, "learn: a run's attestation does not read");
        return Ok(None);
    };
    Ok(Some(Record {
        verification_id: Some(v),
        axioms: r.axioms,
        status,
        kernels: run.kernels,
        finished_at: Some(run.finished_at),
    }))
}

async fn registry_finding(
    st: &AppState,
    headers: &HeaderMap,
    ip: &str,
    f: &Finding<'_>,
    ask: &course::RegistryAsk,
    fields: &Fields,
) -> Response {
    use course::RegistryField;
    use qed_core::read::kernels;
    let slug = match entry_slug(st, headers, f.subject).await {
        Ok(s) => s,
        Err(r) => return r,
    };
    let entry = match slug {
        Some(slug) => match qed_core::read::theorems::detail(&st.db, &slug).await {
            Ok(t) => t,
            Err(err) => return db_error(st, headers, err),
        },
        None => None,
    };
    let Some(t) = entry.filter(|t| t.verification_id.is_some()) else {
        return fail(
            st,
            headers,
            StatusCode::NOT_FOUND,
            "no_entry",
            &format!("QED has no verified entry {}.", f.subject),
            "Paste the address of the entry's page, such as /leanprover-community/mathlib4/Nat.Prime.two_le, or its exact Lean name.",
        );
    };
    // The record the learner read: by default the latest public verification's axioms and
    // status, and the kernels its strip draws as accepted, as the entry's page shows them. A
    // form that names the run it showed (`verification`) is compared with that run, as the
    // entry's list of runs shows it, so a later run cannot change the answer under the learner.
    let shown = match field(fields, "verification").map(str::trim) {
        None | Some("") => None,
        Some(v) => match run_hex(v) {
            Some(hex) => Some(hex),
            None => {
                return fail(
                    st,
                    headers,
                    StatusCode::BAD_REQUEST,
                    "bad_verification",
                    "The run named with the trace is not the address of a run.",
                    "Send the trace again from the entry's page.",
                );
            }
        },
    };
    let latest = |hex: &String| t.verification_id.is_some_and(|v| names_run(hex, v));
    let record = match shown.filter(|hex| !latest(hex)) {
        None => Some(Record {
            verification_id: t.verification_id,
            axioms: t.axioms.clone().unwrap_or_default(),
            status: t.status.clone(),
            kernels: t.kernels.clone().unwrap_or(serde_json::Value::Null),
            finished_at: t.finished_at,
        }),
        Some(hex) => match earlier_record(st, &t, &hex).await {
            Ok(r) => r,
            Err(err) => return db_error(st, headers, err),
        },
    };
    let Some(record) = record else {
        return fail(
            st,
            headers,
            StatusCode::NOT_FOUND,
            "no_run",
            &format!("{} has no public run with this ID.", t.name),
            "Send the trace without a run to compare it with the entry's current record.",
        );
    };
    let record_axioms: std::collections::BTreeSet<String> = record.axioms.iter().cloned().collect();
    let record_kernels: std::collections::BTreeSet<String> = kernels::from_json(&record.kernels)
        .iter()
        .filter(|k| k.verdict == kernels::Verdict::Accepted)
        .map(|k| kernels::normalise(&k.name))
        .collect();
    let axioms: std::collections::BTreeSet<String> =
        values(fields, "axioms", &[',', ' ', '\n', '\r', '\t'])
            .into_iter()
            .collect();
    let status = status_word(field(fields, "status").unwrap_or(""));
    let named = values(fields, "kernels", &[',', '\n', '\r']);
    let chosen: std::collections::BTreeSet<String> =
        named.iter().map(|k| kernels::normalise(k)).collect();
    let mut differs: Vec<&str> = Vec::new();
    for asked in &ask.fields {
        let same = match asked {
            RegistryField::Axioms => axioms == record_axioms,
            RegistryField::Status => status == record.status,
            RegistryField::Kernels => chosen == record_kernels,
        };
        if !same {
            differs.push(match asked {
                RegistryField::Axioms => "axioms",
                RegistryField::Status => "status",
                RegistryField::Kernels => "kernels",
            });
        }
    }
    let when = record
        .finished_at
        .as_ref()
        .map(util::day)
        .unwrap_or_default();
    let (state, detail) = if differs.is_empty() {
        (
            "solved",
            format!(
                "Your trace matches QED's record of {}, from its verification of {when}.",
                t.name
            ),
        )
    } else {
        (
            "wrong",
            format!(
                "These differ from QED's record of {} (verification of {when}): {}. Open the \
                 entry's page and read them again.",
                t.name,
                differs.join(", ")
            ),
        )
    };
    let l = match learner(st, headers, Some(ip)).await {
        Ok(Some(l)) => l,
        Ok(None) => return too_many_guests(st, headers),
        Err(err) => return db_error(st, headers, err),
    };
    let answers = json!({
        "entry": t.slug, "axioms": axioms, "status": status, "kernels": named,
    });
    let new = learn::NewFinding {
        course: f.course,
        task: f.task,
        task_sha256: f.task_sha256,
        kind: "registry",
        subject: f.subject,
        answers: &answers,
        state,
        detail: Some(&detail),
        verification_id: record.verification_id,
    };
    match learn::add_finding(&st.db, l.id, &new).await {
        Ok(row) => finding_reply(st, headers, &l, f.episode, &row, &differs),
        Err(err) => db_error(st, headers, err),
    }
}

/// How long the first look at GitHub may take, its retries included. A slower answer leaves the
/// finding waiting.
const GITHUB_WAIT: std::time::Duration = std::time::Duration::from_secs(25);
/// How long a progress read may spend asking GitHub again, for all its waiting findings together.
const GITHUB_RECHECK: std::time::Duration = std::time::Duration::from_secs(5);

/// What GitHub's answer means for a pull-request task: `waiting` while GitHub cannot be asked,
/// then `solved` when `login` opened or reviewed it, as the task allows, and `wrong` otherwise.
fn judge_pull_request(
    answer: Option<Result<Option<crate::pulls::PullRequest>, crate::identity::ServiceError>>,
    login: &str,
    roles: &[String],
) -> (&'static str, String) {
    let opens = roles.iter().any(|r| r == "opened");
    let reviews = roles.iter().any(|r| r == "reviewed");
    match answer {
        None | Some(Err(_)) => (
            "waiting",
            "GitHub did not answer. QED asks again the next time you open the course, and \
             nothing counts as wrong meanwhile."
                .into(),
        ),
        Some(Ok(None)) => (
            "wrong",
            "GitHub has no pull request at this address.".into(),
        ),
        Some(Ok(Some(pr))) => {
            if opens && pr.author.eq_ignore_ascii_case(login) {
                (
                    "solved",
                    format!("GitHub lists {login} as the author of this pull request."),
                )
            } else if reviews && pr.reviewers.iter().any(|r| r.eq_ignore_ascii_case(login)) {
                (
                    "solved",
                    format!("GitHub lists a review by {login} on this pull request."),
                )
            } else if opens && reviews {
                (
                    "wrong",
                    format!(
                        "GitHub lists {} as the author and no review by {login}.",
                        pr.author
                    ),
                )
            } else if opens {
                (
                    "wrong",
                    format!("GitHub lists {} as the author, not {login}.", pr.author),
                )
            } else {
                (
                    "wrong",
                    format!("GitHub lists no review by {login} on this pull request."),
                )
            }
        }
    }
}

async fn pull_request_finding(
    st: &AppState,
    headers: &HeaderMap,
    f: &Finding<'_>,
    ask: &course::PullRequestAsk,
) -> Response {
    let l = match learner(st, headers, None).await {
        Ok(l) => l,
        Err(err) => return db_error(st, headers, err),
    };
    let login = match l.as_ref().and_then(|l| l.account.as_ref()) {
        Some(a) => match learn::github_login(&st.db, a.id).await {
            Ok(login) => login,
            Err(err) => return db_error(st, headers, err),
        },
        None => None,
    };
    let (Some(l), Some(login)) = (l, login) else {
        return fail(
            st,
            headers,
            StatusCode::UNAUTHORIZED,
            "github_required",
            "Sign in with GitHub to check a pull request.",
            "Sign in with the GitHub account that opened or reviewed it, then send the address again.",
        );
    };
    let Some((owner, repo, number)) = crate::pulls::parse_url(f.subject) else {
        return fail(
            st,
            headers,
            StatusCode::BAD_REQUEST,
            "bad_subject",
            "This is not the address of a pull request on GitHub.",
            &format!(
                "Copy the address from the pull request's page, such as https://github.com/{}/pull/123.",
                ask.repository
            ),
        );
    };
    if !format!("{owner}/{repo}").eq_ignore_ascii_case(&ask.repository) {
        return fail(
            st,
            headers,
            StatusCode::BAD_REQUEST,
            "wrong_repository",
            &format!("This pull request is not in {}.", ask.repository),
            &format!("The task asks for a pull request in {}.", ask.repository),
        );
    }
    let answer = tokio::time::timeout(GITHUB_WAIT, st.pulls.pull_request(&owner, &repo, number))
        .await
        .ok();
    let (state, detail) = judge_pull_request(answer, &login, &ask.roles);
    let answers = json!({"login": login, "repository": ask.repository, "number": number});
    let new = learn::NewFinding {
        course: f.course,
        task: f.task,
        task_sha256: f.task_sha256,
        kind: "pull_request",
        subject: f.subject,
        answers: &answers,
        state,
        detail: Some(&detail),
        verification_id: None,
    };
    match learn::add_finding(&st.db, l.id, &new).await {
        Ok(row) => finding_reply(st, headers, &l, f.episode, &row, &[]),
        Err(err) => db_error(st, headers, err),
    }
}

/// Ask GitHub again about a learner's pull requests that wait: a few at a time, each at most
/// once a minute, and for [`GITHUB_RECHECK`] in all, so that an outage does not hold up the page.
/// Errors and a slow GitHub leave them waiting.
async fn recheck_pull_requests(st: &AppState, l: &Learner) {
    if l.account.is_none() {
        return;
    }
    if tokio::time::timeout(GITHUB_RECHECK, recheck(st, l))
        .await
        .is_err()
    {
        tracing::info!("learn: GitHub did not answer in time; findings keep waiting");
    }
}

async fn recheck(st: &AppState, l: &Learner) {
    let waiting =
        match learn::waiting_findings(&st.db, l.id, &st.course.slug, "pull_request", 3).await {
            Ok(w) => w,
            Err(err) => {
                tracing::warn!(error = %err, "learn: could not read waiting findings");
                return;
            }
        };
    for f in waiting {
        if !st.finding_retry_due(f.id) {
            continue;
        }
        let Some((_, _, task)) = st.course.task(&f.task) else {
            continue;
        };
        let (Some(login), Some((owner, repo, number))) = (
            f.answers.get("login").and_then(|v| v.as_str()),
            crate::pulls::parse_url(&f.subject),
        ) else {
            continue;
        };
        let answer = Some(st.pulls.pull_request(&owner, &repo, number).await);
        let (state, detail) = judge_pull_request(answer, login, &task.pull_request.roles);
        if state != "waiting"
            && let Err(err) = learn::settle_finding(&st.db, f.id, state, &detail).await
        {
            tracing::warn!(error = %err, "learn: could not settle a finding");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SAMPLE_ID;

    /// The sample certificate's ID can never be issued, so its address never resolves: IDs are
    /// eight characters from an alphabet without L.
    #[test]
    fn the_sample_certificate_names_no_real_one() {
        let raw: String = SAMPLE_ID.chars().filter(|c| *c != '-').collect();
        assert_ne!(raw.len(), 8);
        assert!(raw.contains('L'));
    }
}
