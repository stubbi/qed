//! `/submit`: send a repository at a commit, or a challenge and a solution; `/submit/{id}`: where
//! a submission stands. Status pages are not indexed.

use askama::Template;
use axum::Form;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::read::submissions;
use serde::Deserialize;
use uuid::Uuid;

use super::browse::result_word;
use super::{Chrome, Meta, PageError, PageResult, html, html_status, marks, strip_html};
use crate::net::{Peer, client_ip};
use crate::ratelimit;
use crate::state::Shared;
use crate::submit::{self, Invalid, Via};
use crate::util;

#[derive(Deserialize, Default, Clone)]
pub struct SubmitForm {
    pub kind: Option<String>,
    pub repository: Option<String>,
    pub commit: Option<String>,
    pub challenge: Option<String>,
    pub solution: Option<String>,
}

#[derive(Template)]
#[template(path = "submit.html")]
pub struct SubmitPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub form: SubmitForm,
    pub errors: Vec<Invalid>,
    pub kind: String,
    pub hosts: String,
    pub max_kb: usize,
}

impl SubmitPage {
    pub fn error_for(&self, field: &str) -> Option<&Invalid> {
        self.errors.iter().find(|e| e.field == field)
    }
    pub fn value(&self, v: &Option<String>) -> String {
        v.clone().unwrap_or_default()
    }
}

fn page(st: &Shared, form: SubmitForm, errors: Vec<Invalid>) -> SubmitPage {
    let kind = form.kind.clone().unwrap_or_else(|| "repository".into());
    let meta = Meta::new(
        st,
        "/submit",
        "Submit to QED",
        "Send QED a public Lean repository at a commit. QED builds it in a sandbox, replays it through the kernels that count for its Lean version and checks its axioms. Only what passes is listed.",
    );
    SubmitPage {
        meta,
        chrome: Chrome::new(st, "submit", vec![]),
        form,
        errors,
        kind,
        hosts: submit::GIT_HOSTS.join(", "),
        max_kb: submit::MAX_FILE / 1024,
    }
}

pub async fn form(State(st): State<Shared>) -> Response {
    html(&page(&st, SubmitForm::default(), vec![]), None)
}

pub async fn post(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(f): Form<SubmitForm>,
) -> Response {
    let ip = client_ip(&headers, peer, st.cfg.trust_proxy);
    let d = st.limiter.hit(ratelimit::SUBMIT, &ip);
    if !d.allowed {
        let e = Invalid {
            field: "kind",
            code: "rate_limited",
            message: format!(
                "This address has sent {} submissions in the last hour, the limit.",
                d.limit
            ),
            next: format!("Try again in {} minutes.", d.reset.div_ceil(60)),
        };
        return html_status(&page(&st, f, vec![e]), None, StatusCode::TOO_MANY_REQUESTS);
    }
    let hash = submit::ip_hash(&st.cfg.ip_salt, &ip);
    let result = if f.kind.as_deref() == Some("pair") {
        Ok(submit::pair(
            f.challenge.as_deref().unwrap_or(""),
            f.solution.as_deref().unwrap_or(""),
        ))
    } else {
        submit::repository(
            &st.db,
            st.repo_files.as_ref(),
            f.repository.as_deref().unwrap_or(""),
            f.commit.as_deref().unwrap_or(""),
            Via::Web,
            &hash,
        )
        .await
    };
    match result {
        Ok(Ok(created)) => {
            Redirect::to(&format!("/submit/{}", created.submission_id)).into_response()
        }
        Ok(Err(errors)) => html_status(
            &page(&st, f, errors),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Err(e) => PageError::Db(e).render(&st, "/submit"),
    }
}

/// (link, result word, result class, finished, kernel strip, reason).
pub type RunRow = (
    String,
    &'static str,
    &'static str,
    String,
    String,
    Option<String>,
);

#[derive(Template)]
#[template(path = "submission.html")]
pub struct StatusPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub id: String,
    pub via: String,
    pub when: String,
    pub kind: String,
    pub what: String,
    pub state: String,
    pub state_class: &'static str,
    pub explain: String,
    pub reason: Option<String>,
    pub position: Option<i64>,
    pub runs: Vec<RunRow>,
    pub listed: Vec<(String, String, String)>,
    /// Theorems a run checked and QED did not list: page, name, status and why.
    pub not_listed: Vec<(String, String, String, &'static str)>,
    pub fixture: bool,
    /// The submission reached a final state.
    pub finished: bool,
}

pub async fn status(State(st): State<Shared>, Path(id): Path<String>) -> Response {
    let path = format!("/submit/{}", util::seg(&id));
    let r: PageResult = async {
        let Ok(uuid) = Uuid::parse_str(&id) else {
            return Err(PageError::not_found(format!("{id} is not a submission id"), "The id is in the link QED gave when you submitted."));
        };
        let Some(s) = submissions::get(&st.db, uuid).await? else {
            return Err(PageError::not_found("QED has no submission with this id", "The id is in the link QED gave when you submitted."));
        };
        let payload = s.payload.clone().unwrap_or_default();
        let fixture = payload.get("fixture").and_then(|f| f.as_bool()).unwrap_or(false);
        let what = match s.kind.as_deref() {
            Some("pair") => format!(
                "Challenge {} and solution {}",
                util::short(payload["challenge_sha256"].as_str().unwrap_or(""), 12),
                util::short(payload["solution_sha256"].as_str().unwrap_or(""), 12)
            ),
            _ => format!("{} at {}", payload["repo"].as_str().unwrap_or(""), util::short(payload["commit"].as_str().unwrap_or(""), 12)),
        };
        let state = s.state.clone().unwrap_or_else(|| "new".into());
        let (state_word, class, explain) = match state.as_str() {
            "new" | "queued" => ("Waiting", "run", "The submission is in the queue. A worker picks it up, fetches the source and runs every step. This page shows the run once it starts."),
            "running" => ("Running", "run", "A worker is running the verification now."),
            "verified" => ("Verified", "pass", "The run passed. The theorems it got listed are below and on their own pages, and so are any it checked and did not list, with the reason."),
            "failed" => ("Did not pass", "fail", "The run finished and a step failed. Nothing from it is listed. The run's page shows the step and its log."),
            "fault" => ("No verdict", "fault", "The run stopped before it reached a verdict, for example at a time or memory limit. This says nothing about the proof."),
            "skipped" => ("Skipped", "fault", "QED did not run this submission. The reason is below."),
            "parked" => ("Waiting for capacity", "run", "QED does not run work of this size yet. The submission stays in the queue until a worker takes it. The reason is below."),
            _ => ("Unknown", "fault", "QED does not recognise this state."),
        };
        let retry_in = match (state.as_str(), s.candidate_id) {
            ("fault", Some(c)) => submissions::next_attempt_in(&st.db, c).await?,
            _ => None,
        };
        let explain = match retry_in {
            Some(0) => format!("{explain} QED is trying the run again now."),
            Some(secs) => format!("{explain} QED tries the run again in {}. Reload this page then.", util::duration(secs as f64)),
            None => explain.to_string(),
        };
        let position = if state == "new" || state == "queued" || retry_in.is_some() { submissions::queue_position(&st.db, s.candidate_id.unwrap_or_default()).await? } else { None };
        let runs = match s.candidate_id {
            Some(c) => submissions::runs(&st.db, c).await?,
            None => vec![],
        };
        let live = match s.candidate_id {
            Some(c) => qed_core::read::runs::running_for_candidate(&st.db, c).await?,
            None => None,
        };
        let listed = match s.candidate_id {
            Some(c) => submissions::listed_theorems(&st.db, c).await?,
            None => vec![],
        };
        let meta = Meta::new(&st, &path, &format!("Submission {}", util::short(&id, 8)), &format!("Where QED submission {id} stands: {state_word}.")).noindex();
        let page = StatusPage {
            meta,
            chrome: Chrome::new(&st, "submit", vec![("QED".into(), "/".into()), ("Submit".into(), "/submit".into()), (format!("Submission {}", util::short(&id, 8)), path.clone())]),
            id: id.clone(),
            via: s.via.clone(),
            when: util::when(&s.created_at),
            kind: if s.kind.as_deref() == Some("pair") { "Challenge and solution".into() } else { "Repository at a commit".into() },
            what,
            finished: retry_in.is_none() && matches!(state.as_str(), "verified" | "failed" | "fault" | "skipped"),
            state: state_word.into(),
            state_class: class,
            explain,
            reason: s.reason.clone(),
            position,
            runs: live
                .map(|id| (format!("/v/{id}"), "Running", "run", "now".to_string(), String::new(), None))
                .into_iter()
                .chain(runs.iter().map(|r| {
                    let (w, c) = result_word(&r.result);
                    (format!("/v/{}", r.id), w, c, util::when(&r.finished_at), strip_html(&marks(&r.kernels), false), r.reason.clone())
                }))
                .collect(),
            not_listed: listed
                .iter()
                .filter_map(|(slug, name, status)| {
                    crate::api::not_listed_reason(status)
                        .map(|why| (util::slug_path(slug), name.clone(), status.clone(), why))
                })
                .collect(),
            listed: listed
                .into_iter()
                .filter(|(_, _, status)| qed_core::read::LISTED.contains(&status.as_str()))
                .map(|(slug, name, status)| (util::slug_path(&slug), name, status))
                .collect(),
            fixture,
        };
        let mut resp = html(&page, Some("noindex, nofollow"));
        resp.headers_mut().insert(header::CACHE_CONTROL, axum::http::HeaderValue::from_static("no-store"));
        Ok(resp)
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}
