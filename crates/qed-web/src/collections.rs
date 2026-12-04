//! Publish and read named, immutable groups of public QED releases.

use askama::Template;
use axum::extract::{Path, State, rejection::JsonRejection};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Json};
use qed_core::db::collections::{self, Manifest, Member, Release, ReleaseLink};
use qed_core::db::native::Account;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::api::ApiError;
use crate::native::{Owner, body_error, no_store};
use crate::pages::{Chrome, Meta, PageError, html, html_status};
use crate::ratelimit;
use crate::state::{AppState, Shared};
use crate::workspace;

const NEW: &str = "/workspace/collections/new";
const API: &str = "/api/v1/native/collections";

pub(crate) fn release_path(account: &str, slug: &str, version: &str) -> String {
    format!("/c/{account}/{slug}/{version}")
}

fn api_error(error: collections::Error) -> ApiError {
    use collections::Error::*;
    match error {
        Database(error) => error.into(),
        UnavailableMember => ApiError::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "unavailable_release",
            "At least one release link is unavailable.",
            "Use links to published QED revisions with a current verification.",
        ),
        VersionExists => ApiError::new(
            StatusCode::CONFLICT,
            "version_exists",
            "That version already exists with different contents.",
            "Choose a new version to publish changed contents.",
        ),
        error => ApiError::bad_request("Check the collection release details.", error.to_string()),
    }
}

async fn publish(
    state: &AppState,
    owner: &Account,
    manifest: &Manifest,
) -> Result<(Uuid, bool), ApiError> {
    let limit = state
        .limiter
        .hit(ratelimit::SUBMIT, &format!("collection:{}", owner.id));
    if !limit.allowed {
        return Err(ApiError::limited(&limit, "collection publications an hour"));
    }
    collections::publish(&state.db, owner, manifest)
        .await
        .map_err(api_error)
}

#[derive(Serialize, JsonSchema)]
#[schemars(rename = "NativeCollectionPublication")]
pub(crate) struct Publication {
    id: Uuid,
    release_url: String,
    api_url: String,
}

pub(crate) async fn post_api(
    State(state): State<Shared>,
    Owner(owner): Owner,
    body: Result<Json<Manifest>, JsonRejection>,
) -> Result<Response, ApiError> {
    let Json(manifest) = body.map_err(body_error)?;
    let (release, created) = publication(&state, &owner, &manifest).await?;
    Ok(no_store(
        if created {
            StatusCode::CREATED
        } else {
            StatusCode::OK
        },
        release,
    ))
}

pub(crate) async fn publication(
    state: &AppState,
    owner: &Account,
    manifest: &Manifest,
) -> Result<(Publication, bool), ApiError> {
    let (id, created) = publish(state, owner, manifest).await?;
    let path = release_path(&owner.name, &manifest.slug, &manifest.version);
    Ok((
        Publication {
            id,
            release_url: state.cfg.url(&path),
            api_url: state.cfg.url(&format!(
                "{API}/{}/{}/{}",
                owner.name, manifest.slug, manifest.version
            )),
        },
        created,
    ))
}

#[derive(Serialize, JsonSchema)]
#[schemars(rename = "NativeCollectionRecord")]
pub(crate) struct Record {
    #[serde(flatten)]
    release: Release,
    revisions: Vec<Member>,
}

pub(crate) async fn record(
    state: &AppState,
    account: &str,
    slug: &str,
    version: &str,
) -> Result<Record, ApiError> {
    let release = collections::release(&state.db, account, slug, version)
        .await
        .map_err(api_error)?
        .ok_or_else(|| {
            ApiError::not_found(
                "QED could not find this collection release.",
                "Open a link to a published version.",
            )
        })?;
    let revisions = collections::members(&state.db, release.id)
        .await
        .map_err(api_error)?;
    Ok(Record { release, revisions })
}

pub(crate) async fn get_api(
    State(state): State<Shared>,
    Path((account, slug, version)): Path<(String, String, String)>,
) -> Result<Json<Record>, ApiError> {
    Ok(Json(record(&state, &account, &slug, &version).await?))
}

#[derive(Template)]
#[template(path = "collection_release.html")]
struct CollectionPage {
    meta: Meta,
    chrome: Chrome,
    release: Release,
    published_at: String,
    published_date: String,
    notes: Vec<String>,
    revisions: Vec<MemberView>,
    versions: Vec<CollectionLink>,
}

struct MemberView {
    href: String,
    name: String,
    toolchain: String,
    revision: String,
    verified_date: String,
    verified_at: String,
    state: &'static str,
    theorem_count: i32,
}

pub(crate) struct CollectionLink {
    pub href: String,
    pub title: String,
    pub version: String,
}

impl From<ReleaseLink> for CollectionLink {
    fn from(row: ReleaseLink) -> Self {
        Self {
            href: release_path(&row.account, &row.slug, &row.version),
            title: row.title,
            version: row.version,
        }
    }
}

impl From<Member> for MemberView {
    fn from(row: Member) -> Self {
        let state = match (row.withdrawn, row.conditional) {
            (true, _) => "Withdrawn",
            (false, true) => "Contains conditional theorems",
            (false, false) => "Verified",
        };
        Self {
            href: format!("/r/{}", row.id),
            name: format!("{} / {}", row.account, row.project),
            toolchain: row.toolchain,
            revision: crate::util::short(&row.revision_sha256, 12),
            verified_date: row.verified_at.date_naive().to_string(),
            verified_at: row.verified_at.to_rfc3339(),
            state,
            theorem_count: row.theorems,
        }
    }
}

pub(crate) async fn page(
    State(state): State<Shared>,
    Path((account, slug, version)): Path<(String, String, String)>,
) -> Response {
    let path = release_path(&account, &slug, &version);
    let Record { release, revisions } = match record(&state, &account, &slug, &version).await {
        Ok(record) => record,
        Err(error) if error.status == StatusCode::NOT_FOUND => {
            return PageError::not_found(error.message, error.next).render(&state, &path);
        }
        Err(error) => return error.into_response(),
    };
    let history = match collections::versions(&state.db, &account, &slug).await {
        Ok(history) => history,
        Err(error) => return api_error(error).into_response(),
    };
    let meta = Meta::new(
        &state,
        &path,
        &format!("{} {}", release.title, release.version),
        "A collection of published Lean revisions and their verification records.",
    )
    .ld(serde_json::json!({
        "@type": "CollectionPage",
        "name": release.title,
        "url": state.cfg.url(&path),
        "datePublished": release.published_at.to_rfc3339(),
    }));
    html(
        &CollectionPage {
            meta,
            chrome: Chrome::new(&state, "", vec![]),
            published_at: release.published_at.to_rfc3339(),
            published_date: release.published_at.date_naive().to_string(),
            notes: release.notes.lines().map(str::to_string).collect(),
            release,
            revisions: revisions.into_iter().map(MemberView::from).collect(),
            versions: history
                .into_iter()
                .filter(|item| item.version != version)
                .map(CollectionLink::from)
                .collect(),
        },
        None,
    )
}

#[derive(Default, Deserialize)]
pub(crate) struct ReleaseForm {
    slug: String,
    version: String,
    title: String,
    notes: String,
    links: String,
}

#[derive(Template)]
#[template(path = "collection_form.html")]
struct NewPage {
    meta: Meta,
    chrome: Chrome,
    form: ReleaseForm,
    error: Option<String>,
    max_members: usize,
}

fn form(state: &AppState, form: ReleaseForm, error: Option<ApiError>) -> Response {
    let status = error.as_ref().map_or(StatusCode::OK, |error| error.status);
    html_status(
        &NewPage {
            meta: Meta::new(
                state,
                NEW,
                "Publish a collection",
                "Group published QED revisions in a versioned collection.",
            )
            .noindex(),
            chrome: Chrome::new(state, "submit", vec![]),
            form,
            error: error.map(|error| format!("{} {}", error.message, error.next)),
            max_members: collections::MAX_MEMBERS,
        },
        Some("noindex, follow"),
        status,
    )
}

pub(crate) async fn new_page(State(state): State<Shared>, headers: HeaderMap) -> Response {
    match workspace::account(&state, &headers).await {
        Ok(Some(_)) => form(&state, ReleaseForm::default(), None),
        Ok(None) => Redirect::to("/workspace").into_response(),
        Err(error) => workspace::browser_error(&state, NEW, error),
    }
}

pub(crate) async fn post_form(
    State(state): State<Shared>,
    headers: HeaderMap,
    Form(input): Form<ReleaseForm>,
) -> Response {
    if let Err(error) = workspace::verify_origin(&state, &headers) {
        return workspace::browser_error(&state, NEW, error);
    }
    let owner = match workspace::account(&state, &headers).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return Redirect::to("/workspace").into_response(),
        Err(error) => return workspace::browser_error(&state, NEW, error),
    };
    let prefix = state.cfg.url("/r/");
    let links: Result<Vec<Uuid>, _> = input
        .links
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .take(collections::MAX_MEMBERS + 1)
        .map(|line| {
            line.strip_prefix(&prefix)
                .or_else(|| line.strip_prefix("/r/"))
                .unwrap_or(line)
                .parse()
        })
        .collect();
    let releases = match links {
        Ok(links) => links,
        Err(_) => {
            return form(
                &state,
                input,
                Some(ApiError::bad_request(
                    "A release link is invalid.",
                    "Paste one public QED revision link per line.",
                )),
            );
        }
    };
    let manifest = Manifest {
        slug: input.slug.trim().into(),
        version: input.version.trim().into(),
        title: input.title.clone(),
        notes: input.notes.clone(),
        releases,
    };
    match publish(&state, &owner, &manifest).await {
        Ok(_) => Redirect::to(&release_path(
            &owner.name,
            &manifest.slug,
            &manifest.version,
        ))
        .into_response(),
        Err(error) => form(&state, input, Some(error)),
    }
}
