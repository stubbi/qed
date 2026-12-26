//! Browser authoring for private native QED revisions.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Redirect, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use qed_core::db::native::{self, Account};
use qed_core::read::runs::Step;
use qed_source::{Citation, MAX_SOURCE_BYTES, Revision};
use serde::Deserialize;
use uuid::Uuid;

use crate::api::ApiError;
use crate::native::{api_error, api_error_at};
use crate::pages::{Chrome, Meta, PageError, html_status};
use crate::state::{AppState, Shared};

const PATH: &str = "/workspace";
/// Sign-in, then back to the workspace.
const SIGN_IN: &str = "/auth?next=/workspace";

fn secret_cookie(state: &AppState) -> &'static str {
    if state.cfg.origin.starts_with("https://") {
        "__Host-qed-workspace"
    } else {
        "qed-dev-workspace"
    }
}

pub(crate) fn cookie_digest(state: &AppState, headers: &HeaderMap) -> Option<String> {
    let key = secret_cookie(state);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|cookie| cookie.trim().split_once('='))
        .find_map(|(name, value)| {
            (name == key && value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| qed_core::sha256_hex(value.as_bytes()))
        })
}

fn private(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response
}

pub(crate) async fn uncached(request: Request, next: Next) -> Response {
    private(next.run(request).await)
}

pub(crate) fn error_headers(mut response: Response, error: Option<&ApiError>) -> Response {
    if let Some(hints) = error.and_then(|e| e.hints.as_ref()) {
        for (name, value) in &hints.headers {
            if let (Ok(name), Ok(value)) = (
                axum::http::HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                response.headers_mut().insert(name, value);
            }
        }
    }
    response
}

pub(crate) fn cookie_response(
    state: &AppState,
    response: Response,
    secret: &str,
    age: i64,
) -> Response {
    let mut response = private(response);
    let secure = if state.cfg.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let value = format!(
        "{}={secret}; Path=/; Max-Age={age}; HttpOnly; SameSite=Strict{secure}",
        secret_cookie(state),
    );
    if let Ok(value) = HeaderValue::from_str(&value) {
        response.headers_mut().insert(header::SET_COOKIE, value);
    }
    response
}

pub(crate) fn verify_origin(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if headers
        .get(header::ORIGIN)
        .and_then(|origin| origin.to_str().ok())
        == Some(state.cfg.origin.as_str())
    {
        return Ok(());
    }
    Err(ApiError::new(
        StatusCode::FORBIDDEN,
        "invalid_origin",
        "QED could not confirm this form came from the workspace.",
        "Open the workspace again and submit the form from that page.",
    ))
}

pub(crate) async fn account(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<Account>, ApiError> {
    let Some(session) = cookie_digest(state, headers) else {
        return Ok(None);
    };
    native::browser_account(&state.db, &session)
        .await
        .map_err(api_error)
}

pub(crate) fn browser_error(state: &AppState, path: &str, error: ApiError) -> Response {
    if error.status == StatusCode::NOT_FOUND {
        return private(PageError::not_found(error.message, error.next).render(state, path));
    }
    let page = ErrorView {
        meta: Meta::new(state, path, "QED workspace", "Open your QED workspace.").noindex(),
        chrome: Chrome::new(state, "workspace"),
        message: error.message.clone(),
        next: error.next.clone(),
    };
    error_headers(
        private(html_status(&page, Some("noindex, follow"), error.status)),
        Some(&error),
    )
}

#[derive(Template)]
#[template(path = "workspace_error.html")]
struct ErrorView {
    meta: Meta,
    chrome: Chrome,
    message: String,
    next: String,
}

#[derive(Default, Deserialize)]
pub(crate) struct SourceForm {
    project: String,
    toolchain: String,
    lean: String,
    #[serde(default)]
    exact: String,
    paper: String,
    locator: String,
}

#[derive(Template)]
#[template(path = "workspace.html")]
struct Workspace {
    meta: Meta,
    chrome: Chrome,
    account: Option<String>,
    form: SourceForm,
    toolchains: Vec<String>,
    error: Option<String>,
    file_helper: String,
    /// The page that sends someone to sign in and back here.
    sign_in: String,
}

async fn workspace(
    state: &AppState,
    account: Option<Account>,
    form: SourceForm,
    error: Option<ApiError>,
) -> Response {
    let toolchains = if account.is_some() {
        match native::supported_toolchains(&state.db).await {
            Ok(pins) => pins,
            Err(error) => return browser_error(state, PATH, error.into()),
        }
    } else {
        Vec::new()
    };
    let status = error.as_ref().map_or(StatusCode::OK, |e| e.status);
    let page = Workspace {
        meta: Meta::new(
            state,
            PATH,
            "QED workspace",
            "Upload Lean source and follow private verification.",
        )
        .noindex(),
        chrome: Chrome::new(state, "workspace"),
        account: account.map(|a| a.name),
        form,
        toolchains,
        error: error.as_ref().map(|e| format!("{} {}", e.message, e.next)),
        file_helper: state.assets.url("workspace.js"),
        sign_in: SIGN_IN.into(),
    };
    error_headers(
        private(html_status(&page, Some("noindex, follow"), status)),
        error.as_ref(),
    )
}

#[derive(Deserialize)]
pub(crate) struct Resume {
    pub(crate) draft: Option<Uuid>,
    /// `project/Lean.Name` of a listed result whose statement starts a new draft.
    pub(crate) fork: Option<String>,
}

/// The name of a fork's theorem, as Lean must read it, and its words for a project name. The last
/// part of a Lean name is a plain identifier or a quoted one (`«two words»`, which may hold dots);
/// a quoted one stays quoted. Anything else gets a fixed name.
fn proof_name(name: &str) -> (String, String) {
    let last = match name
        .strip_suffix('»')
        .and_then(|n| n.rfind('«').map(|i| &n[i + '«'.len_utf8()..]))
    {
        Some(inner) if !inner.is_empty() && !inner.contains(['«', '»', '\n']) => {
            return (format!("«{inner}_proof»"), inner.to_string());
        }
        Some(_) => return ("forked_proof".into(), "forked".into()),
        None => name.rsplit('.').next().unwrap_or(name),
    };
    let mut chars = last.chars();
    let plain = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_' || c == '\'' || c == '!' || c == '?');
    if plain {
        (format!("{last}_proof"), last.to_string())
    } else {
        ("forked_proof".into(), "forked".into())
    }
}

/// A draft that restates a listed result's statement with `sorry`, for proving it again. A
/// verified proof of the same statement joins the result's other proofs.
async fn fork_form(state: &AppState, slug: &str) -> Option<SourceForm> {
    let row: (String, String, Option<String>, Option<String>) = sqlx::query_as(
        "select p.address, t.name, d.type_text, b.toolchain from theorems t
         join projects p on p.id = t.project_id and p.visibility = 'public'
         left join declarations d on d.id = t.latest_declaration_id
         left join verifications v on v.id = t.latest_verification_id
         left join builds b on b.id = v.build_id
         where t.slug = $1 and t.visibility = 'public' and t.status in ('verified', 'conditional', 'open')",
    )
    .bind(slug)
    .fetch_optional(&state.db)
    .await
    .ok()??;
    let (address, name, statement, toolchain) = row;
    let statement = crate::pages::list_statement(statement.as_deref()?).to_string();
    let (theorem, plain) = proof_name(&name);
    let mut project: String = plain
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    project.truncate(30);
    let project = format!("{}-proof", project.trim_end_matches('-'));
    Some(SourceForm {
        project,
        toolchain: toolchain.unwrap_or_default(),
        lean: format!(
            "-- Forked from {}.\n-- Add the imports the statement needs, then replace sorry with a proof.\n\ntheorem {theorem} : {statement} := by\n  sorry\n",
            state
                .cfg
                .url(&qed_core::address::theorem_path(&address, &name)),
        ),
        ..SourceForm::default()
    })
}

pub(crate) async fn get(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(resume): Query<Resume>,
) -> Response {
    match account(&state, &headers).await {
        Ok(Some(_)) if resume.draft.is_some() => private(
            Redirect::to(&resume.draft.map_or_else(|| PATH.into(), draft_path)).into_response(),
        ),
        Ok(owner) => {
            let form = match &resume.fork {
                Some(slug) => fork_form(&state, slug).await.unwrap_or_default(),
                None => SourceForm::default(),
            };
            workspace(&state, owner, form, None).await
        }
        Err(error) => browser_error(&state, PATH, error),
    }
}

fn draft_path(id: Uuid) -> String {
    format!("{PATH}/drafts/{id}")
}

pub(crate) async fn push(
    State(state): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<SourceForm>,
) -> Response {
    if let Err(error) = verify_origin(&state, &headers) {
        return browser_error(&state, PATH, error);
    }
    let owner = match account(&state, &headers).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return private(Redirect::to(PATH).into_response()),
        Err(error) => return browser_error(&state, PATH, error),
    };
    if let Err(limited) = crate::account_limits::draft(&state, owner.id).await {
        return workspace(&state, Some(owner), form, Some(limited)).await;
    }
    let result = match source_revision(&form) {
        Ok(revision) => native::enqueue_with(
            &state.db,
            &owner,
            form.project.trim(),
            &revision,
            native::Reuse::Allowed,
        )
        .await
        .map_err(|e| api_error_at(&state.cfg.origin, e)),
        Err(error) => {
            crate::native::record_refused_toolchain(&state, &form.toolchain, owner.id, "native")
                .await;
            Err(error)
        }
    };
    match result {
        Ok((draft, _)) => private(Redirect::to(&format!("{PATH}/drafts/{draft}")).into_response()),
        Err(error) => workspace(&state, Some(owner), form, Some(error)).await,
    }
}

fn source_revision(form: &SourceForm) -> Result<Revision, ApiError> {
    let paper = form.paper.trim();
    let locator = form.locator.trim();
    let citation = match (paper.is_empty(), locator.is_empty()) {
        (true, true) => None,
        (false, false) => Some(Citation {
            url: paper.into(),
            locator: locator.into(),
        }),
        _ => {
            return Err(ApiError::bad_request(
                "The citation is incomplete.",
                "Enter both the research URL and the result locator, or leave both empty.",
            ));
        }
    };
    let text = normalize_lines(&form.lean);
    let lean = if form.exact.is_empty() {
        text
    } else {
        let invalid_file = || {
            ApiError::bad_request(
                "QED could not read the source file.",
                "Select a UTF-8 Lean file or paste its source.",
            )
        };
        if form.exact.len() > MAX_SOURCE_BYTES.div_ceil(3) * 4 {
            return Err(invalid_file());
        }
        let bytes = STANDARD.decode(&form.exact).map_err(|_| invalid_file())?;
        let exact = String::from_utf8(bytes).map_err(|_| invalid_file())?;
        if normalize_lines(&exact) == text {
            exact
        } else {
            text
        }
    };
    Revision::new(form.toolchain.trim().into(), lean, citation).map_err(|error| {
        ApiError::bad_request(
            error.to_string(),
            "Review the source, toolchain and citation fields.",
        )
    })
}

fn normalize_lines(source: &str) -> String {
    source.replace("\r\n", "\n").replace('\r', "\n")
}

#[derive(Template)]
#[template(path = "workspace_draft.html")]
struct DraftView {
    meta: Meta,
    chrome: Chrome,
    handle: String,
    draft: native::Draft,
    /// The identical earlier verification that answered the draft, while it has no run of its
    /// own (docs/verification.md, "Identical inputs").
    reused: Option<Reused>,
    steps: Vec<Step>,
    theorems: Vec<native::ReleasedTheorem>,
    /// The page of the draft's published release.
    release: Option<String>,
    error: Option<String>,
}

struct Reused {
    verification: Uuid,
    attestation: String,
    day: String,
    iso: String,
}

async fn draft_view(
    state: &AppState,
    headers: &HeaderMap,
    id: Uuid,
    error: Option<ApiError>,
) -> Result<Response, ApiError> {
    let Some(owner) = account(state, headers).await? else {
        return Ok(private(Redirect::to(SIGN_IN).into_response()));
    };
    let draft = native::draft(&state.db, owner.id, id)
        .await
        .map_err(api_error)?;
    let steps = if let Some(run) = draft.run_id {
        qed_core::read::runs::run_steps(&state.db, run).await?
    } else {
        Vec::new()
    };
    let reused = draft.reused_from.as_ref().map(|r| Reused {
        verification: r.verification_id,
        attestation: r.attestation_sha256.clone(),
        day: crate::util::day(&r.verified_at),
        iso: r.verified_at.to_rfc3339(),
    });
    let theorems = if draft.state == "verified"
        && draft.release_id.is_none()
        && reused.is_none()
        && let Some(verification) = draft.verification_id
    {
        native::preview(&state.db, owner.id, id, verification)
            .await
            .map_err(api_error)?
    } else {
        Vec::new()
    };
    let release = match draft.release_id {
        Some(release) => native::release_address(&state.db, release)
            .await?
            .map(|address| crate::native::release_path(&address, release)),
        None => None,
    };
    let path = format!("{PATH}/drafts/{id}");
    let status = error.as_ref().map_or(StatusCode::OK, |e| e.status);
    let page = DraftView {
        meta: Meta::new(
            state,
            &path,
            "Private QED draft",
            "Follow verification of a private revision.",
        )
        .noindex(),
        chrome: Chrome::new(state, "workspace"),
        handle: owner.name.clone(),
        draft,
        reused,
        steps,
        theorems,
        release,
        error: error.as_ref().map(|e| format!("{} {}", e.message, e.next)),
    };
    Ok(private(html_status(&page, Some("noindex, follow"), status)))
}

pub(crate) async fn draft(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let path = format!("{PATH}/drafts/{id}");
    match draft_view(&state, &headers, id, None).await {
        Ok(response) => response,
        Err(error) => browser_error(&state, &path, error),
    }
}

#[derive(Deserialize)]
pub(crate) struct Publish {
    verification_id: Uuid,
}

pub(crate) async fn publish(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(form): Form<Publish>,
) -> Response {
    let path = format!("{PATH}/drafts/{id}");
    if let Err(error) = verify_origin(&state, &headers) {
        return browser_error(&state, &path, error);
    }
    let owner = match account(&state, &headers).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return private(Redirect::to(SIGN_IN).into_response()),
        Err(error) => return browser_error(&state, &path, error),
    };
    let published = match native::publish(&state.db, owner.id, id, form.verification_id).await {
        Ok(release) => native::release_address(&state.db, release)
            .await
            .map(|address| (release, address))
            .map_err(native::Error::from),
        Err(error) => Err(error),
    };
    match published {
        Ok((release, Some(address))) => {
            private(Redirect::to(&crate::native::release_path(&address, release)).into_response())
        }
        Ok((_, None)) => browser_error(&state, &path, api_error(native::Error::InvalidEvidence)),
        Err(error) => {
            let error = match error {
                native::Error::Reused => ApiError::new(
                    StatusCode::CONFLICT,
                    "reused_verification",
                    "An identical earlier verification answered this draft; a release needs a run of the draft's own.",
                    "Choose Run it again on this page, wait for the run to pass, then publish it.",
                ),
                error => api_error_at(&state.cfg.origin, error),
            };
            match draft_view(&state, &headers, id, Some(error)).await {
                Ok(response) => response,
                Err(error) => browser_error(&state, &path, error),
            }
        }
    }
}

/// "Run it again": a draft answered from an identical earlier verification gets a run of its own,
/// which a publication needs.
pub(crate) async fn run_again(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let path = format!("{PATH}/drafts/{id}");
    if let Err(error) = verify_origin(&state, &headers) {
        return browser_error(&state, &path, error);
    }
    let owner = match account(&state, &headers).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return private(Redirect::to(SIGN_IN).into_response()),
        Err(error) => return browser_error(&state, &path, error),
    };
    if let Err(error) = crate::account_limits::draft(&state, owner.id).await {
        return match draft_view(&state, &headers, id, Some(error)).await {
            Ok(response) => response,
            Err(error) => browser_error(&state, &path, error),
        };
    }
    match native::run_again(&state.db, &owner, id).await {
        Ok(_) => private(Redirect::to(&path).into_response()),
        Err(error) => browser_error(&state, &path, api_error(error)),
    }
}

#[cfg(test)]
mod fork_tests {
    use super::proof_name;

    #[test]
    fn fork_names_stay_valid_lean_identifiers() {
        assert_eq!(
            proof_name("Nat.exists_infinite_primes").0,
            "exists_infinite_primes_proof"
        );
        assert_eq!(proof_name("Foo.«two words»").0, "«two words_proof»");
        assert_eq!(proof_name("Foo.«a.b»").0, "«a.b_proof»");
        assert_eq!(
            proof_name("«théorème de l'addition»").0,
            "«théorème de l'addition_proof»"
        );
        assert_eq!(proof_name("Foo.1bad").0, "forked_proof");
        assert_eq!(proof_name("Foo.«»").0, "forked_proof");
    }
}
