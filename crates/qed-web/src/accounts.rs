//! Self-service account access and short-lived browser sessions.

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::{Algorithm, Argon2, Params, Version};
use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::accounts::{self, Credentials};
use qed_core::db::native::Account;
use serde::Deserialize;
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::api::ApiError;
use crate::net::{Peer, client_ip};
use crate::pages::{Chrome, Meta, html_status};
use crate::ratelimit;
use crate::state::{AppState, Shared};
use crate::workspace;

const REGISTER: &str = "/workspace/register";
const RECOVER: &str = "/workspace/recover";
const SETTINGS: &str = "/workspace/account";
static HASH_SLOTS: Semaphore = Semaphore::const_new(4);

fn unavailable() -> ApiError {
    ApiError::unavailable("QED could not complete sign-in.", "Try again in a minute.")
}

fn db_error(error: accounts::Error) -> ApiError {
    match error {
        accounts::Error::Database(error) => error.into(),
        accounts::Error::NameTaken => ApiError::new(
            StatusCode::CONFLICT,
            "account_name_taken",
            "That account name is already in use.",
            "Choose another name or sign in to your existing account.",
        ),
        error => ApiError::bad_request(
            error.to_string(),
            "Review the account details and try again.",
        ),
    }
}

fn random_secret(prefix: &str) -> Result<String, ApiError> {
    let mut bytes = [0; 32];
    getrandom::fill(&mut bytes).map_err(|_| unavailable())?;
    Ok(format!("{prefix}{}", hex::encode(bytes)))
}

fn limit(
    state: &AppState,
    headers: &HeaderMap,
    peer: Option<std::net::SocketAddr>,
) -> Result<(), ApiError> {
    workspace::verify_origin(state, headers)?;
    let ip = client_ip(headers, peer, state.cfg.trust_proxy);
    let decision = state
        .limiter
        .hit(ratelimit::SUBMIT, &format!("account:{ip}"));
    if !decision.allowed {
        return Err(ApiError::limited(
            &decision,
            "account access attempts an hour",
        ));
    }
    Ok(())
}

fn password_problem(password: &str) -> Option<ApiError> {
    if !(15..=128).contains(&password.chars().count()) || password.len() > 512 {
        return Some(ApiError::bad_request(
            "Use a password of 15 to 128 characters.",
            "A unique passphrase or a password manager's generated password works well.",
        ));
    }
    let lower = password.to_lowercase();
    if [
        "123456789012345",
        "passwordpassword",
        "qwertyuiopasdfgh",
        "letmeinletmeinletmein",
    ]
    .contains(&lower.as_str())
        || password.chars().all(|c| password.starts_with(c))
    {
        return Some(ApiError::bad_request(
            "Choose a less predictable password.",
            "Use a unique passphrase or a password manager's generated password.",
        ));
    }
    None
}

// Holding the permit inside the blocking task bounds memory even when a client disconnects.
async fn password_hash(
    password: String,
    expected: Option<String>,
) -> Result<(String, bool), ApiError> {
    let permit = HASH_SLOTS.try_acquire().map_err(|_| unavailable())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let params = Params::new(19_456, 2, 1, None).map_err(|_| unavailable())?;
        let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
        if let Some(expected) = expected {
            let parsed = PasswordHash::new(&expected).map_err(|_| unavailable())?;
            let verified = argon.verify_password(password.as_bytes(), &parsed).is_ok();
            return Ok((expected, verified));
        }
        let mut salt = [0; 16];
        getrandom::fill(&mut salt).map_err(|_| unavailable())?;
        let salt = SaltString::encode_b64(&salt).map_err(|_| unavailable())?;
        let encoded = argon
            .hash_password(password.as_bytes(), &salt)
            .map_err(|_| unavailable())?;
        Ok((encoded.to_string(), false))
    })
    .await
    .map_err(|_| unavailable())?
}

async fn verify(
    state: &AppState,
    name: &str,
    password: String,
    confirmation: bool,
) -> Result<Credentials, ApiError> {
    if password.len() > 512 {
        return Err(invalid_credentials());
    }
    let remaining = if confirmation {
        accounts::reserve_confirmation_attempt(&state.db, name).await
    } else {
        accounts::reserve_password_attempt(&state.db, name).await
    }
    .map_err(db_error)?;
    if let Some(seconds) = remaining {
        let mut error = ApiError::new(
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            "This account has reached its password attempt limit.",
            "Wait up to ten minutes, or use your recovery code to reset account access.",
        );
        error.header("retry-after", seconds.to_string());
        return Err(error);
    }
    let credentials = accounts::credentials(&state.db, name)
        .await
        .map_err(db_error)?;
    let expected = credentials.as_ref().map(|c| c.password_hash.clone());
    let (_, valid) = password_hash(password, expected).await?;
    credentials
        .filter(|_| valid)
        .ok_or_else(invalid_credentials)
}

async fn confirmation_owner(state: &AppState, headers: &HeaderMap) -> Result<Account, ApiError> {
    let session = workspace::cookie_digest(state, headers).ok_or_else(invalid_credentials)?;
    accounts::password_session(&state.db, &session)
        .await
        .map_err(db_error)?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::FORBIDDEN,
                "password_session_required",
                "Sign in with your password to manage account access.",
                "Open /workspace/password, sign in, then return to Account access.",
            )
        })
}

fn invalid_credentials() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "invalid_credentials",
        "QED could not sign you in.",
        "Check your account name and password, or use your recovery code.",
    )
}

#[derive(Default, Deserialize)]
pub(crate) struct AccountForm {
    #[serde(default)]
    name: String,
    password: String,
    #[serde(default)]
    recovery: String,
    draft: Option<Uuid>,
}

#[derive(Template)]
#[template(path = "account_form.html")]
struct AccountPage {
    meta: Meta,
    chrome: Chrome,
    recovery: bool,
    name: String,
    draft: Option<Uuid>,
    error: Option<String>,
}

fn form(
    state: &AppState,
    recovery: bool,
    name: String,
    draft: Option<Uuid>,
    error: Option<ApiError>,
) -> Response {
    let path = if recovery { RECOVER } else { REGISTER };
    let title = if recovery {
        "Recover your account"
    } else {
        "Create your QED account"
    };
    let status = error.as_ref().map_or(StatusCode::OK, |e| e.status);
    let response = html_status(
        &AccountPage {
            meta: Meta::new(state, path, title, "Manage access to your QED account.").noindex(),
            chrome: Chrome::new(state, "submit", vec![]),
            recovery,
            name,
            draft,
            error: error.as_ref().map(|e| format!("{} {}", e.message, e.next)),
        },
        Some("noindex, nofollow"),
        status,
    );
    workspace::error_headers(response, error.as_ref())
}

pub(crate) async fn register_page(
    State(state): State<Shared>,
    Query(resume): Query<workspace::Resume>,
) -> Response {
    form(&state, false, String::new(), resume.draft, None)
}

pub(crate) async fn recover_page(
    State(state): State<Shared>,
    Query(resume): Query<workspace::Resume>,
) -> Response {
    form(&state, true, String::new(), resume.draft, None)
}

async fn signed_in(
    state: &AppState,
    headers: &HeaderMap,
    owner: Uuid,
    password_hash: &str,
    response: Response,
) -> Result<Response, ApiError> {
    let secret = random_secret("")?;
    let token = random_secret("qed_")?;
    accounts::start_session(
        &state.db,
        owner,
        password_hash,
        &qed_core::sha256_hex(token.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        workspace::cookie_digest(state, headers).as_deref(),
    )
    .await
    .map_err(db_error)?;
    Ok(workspace::cookie_response(
        state,
        response,
        &secret,
        8 * 60 * 60,
    ))
}

pub(crate) async fn register(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<AccountForm>,
) -> Response {
    let name = input.name.trim().to_ascii_lowercase();
    let result = async {
        limit(&state, &headers, peer)?;
        if let Some(error) = password_problem(&input.password) {
            return Err(error);
        }
        let (hash, _) = password_hash(input.password, None).await?;
        let recovery = random_secret("qed_recovery_")?;
        let owner = accounts::register(
            &state.db, &name, &hash, &qed_core::sha256_hex(recovery.as_bytes()),
        )
        .await
        .map_err(db_error)?;
        let response = secret_page(&state, "Save your recovery code", &recovery,
            "Save this code in your password manager. It restores account access if you lose your password. QED shows it once.", input.draft);
        match signed_in(&state, &headers, owner.id, &hash, response).await {
            Ok(response) => Ok(response),
            Err(_) => Ok(secret_page(&state, "Save your recovery code", &recovery,
                "Your account was created. Save this recovery code, then sign in with your password to continue.", input.draft)),
        }
    }
    .await;
    result.unwrap_or_else(|error| form(&state, false, name, input.draft, Some(error)))
}

pub(crate) async fn login(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<AccountForm>,
) -> Response {
    let name = input.name.trim().to_ascii_lowercase();
    let result = async {
        limit(&state, &headers, peer)?;
        let credentials = verify(&state, &name, input.password, false).await?;
        let destination = input.draft.map_or_else(
            || "/workspace".into(),
            |id| format!("/workspace/drafts/{id}"),
        );
        signed_in(
            &state,
            &headers,
            credentials.owner_id,
            &credentials.password_hash,
            Redirect::to(&destination).into_response(),
        )
        .await
    }
    .await;
    match result {
        Ok(response) => response,
        Err(error) => workspace::password_error(&state, name, input.draft, error).await,
    }
}

pub(crate) async fn recover(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<AccountForm>,
) -> Response {
    let name = input.name.trim().to_ascii_lowercase();
    let result = async {
        limit(&state, &headers, peer)?;
        if let Some(error) = password_problem(&input.password) {
            return Err(error);
        }
        let code = input.recovery.trim();
        if !code.strip_prefix("qed_recovery_").is_some_and(|s|
            s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid_recovery", "QED could not use this recovery code.", "Check the account name and use your latest saved recovery code."));
        }
        let (hash, _) = password_hash(input.password, None).await?;
        let replacement = random_secret("qed_recovery_")?;
        let recovered = accounts::recover(&state.db, &name,
            &qed_core::sha256_hex(code.as_bytes()), &hash,
            &qed_core::sha256_hex(replacement.as_bytes())).await.map_err(db_error)?;
        let Some(owner) = recovered else {
            return Err(ApiError::new(StatusCode::UNAUTHORIZED, "invalid_recovery", "QED could not use this recovery code.", "Check the account name and use your latest saved recovery code."));
        };
        let response = secret_page(&state, "Save your replacement recovery code", &replacement,
            "Your password has changed. Save this replacement code and continue to your workspace. Previous sessions and access tokens have ended.", input.draft);
        match signed_in(&state, &headers, owner, &hash, response).await {
            Ok(response) => Ok(response),
            Err(_) => Ok(secret_page(&state, "Save your replacement recovery code", &replacement,
                "Your password has changed. Save this replacement code. Sign in again to continue.", input.draft)),
        }
    }
    .await;
    result.unwrap_or_else(|error| form(&state, true, name, input.draft, Some(error)))
}

#[derive(Template)]
#[template(path = "account_secret.html")]
struct SecretPage<'a> {
    meta: Meta,
    chrome: Chrome,
    title: &'a str,
    secret: &'a str,
    hint: &'a str,
    continue_url: String,
}

fn secret_page(
    state: &AppState,
    title: &str,
    secret: &str,
    hint: &str,
    draft: Option<Uuid>,
) -> Response {
    html_status(
        &SecretPage {
            meta: Meta::new(state, SETTINGS, title, "Save your QED account credential.").noindex(),
            chrome: Chrome::new(state, "submit", vec![]),
            title,
            secret,
            hint,
            continue_url: draft.map_or_else(
                || "/workspace".into(),
                |id| format!("/workspace?draft={id}"),
            ),
        },
        Some("noindex, nofollow"),
        StatusCode::OK,
    )
}

#[derive(Template)]
#[template(path = "account_tokens.html")]
struct TokensPage {
    meta: Meta,
    chrome: Chrome,
    name: String,
    tokens: Vec<accounts::Token>,
    enrolled: bool,
    can_confirm: bool,
}

pub(crate) async fn settings(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let result = async {
        let Some(owner) = workspace::account(&state, &headers).await? else {
            return Ok(Redirect::to("/workspace").into_response());
        };
        let enrolled = accounts::credentials(&state.db, &owner.name)
            .await
            .map_err(db_error)?
            .is_some();
        let can_confirm = match workspace::cookie_digest(&state, &headers) {
            Some(session) => accounts::password_session(&state.db, &session)
                .await
                .map_err(db_error)?
                .is_some(),
            None => false,
        };
        let tokens = accounts::tokens(&state.db, owner.id)
            .await
            .map_err(db_error)?;
        Ok(html_status(
            &TokensPage {
                meta: Meta::new(
                    &state,
                    SETTINGS,
                    "Account access",
                    "Manage QED access tokens.",
                )
                .noindex(),
                chrome: Chrome::new(&state, "submit", vec![]),
                name: owner.name,
                tokens,
                enrolled,
                can_confirm,
            },
            Some("noindex, nofollow"),
            StatusCode::OK,
        ))
    }
    .await;
    result.unwrap_or_else(|error| workspace::browser_error(&state, SETTINGS, error))
}

#[derive(Deserialize)]
pub(crate) struct TokenForm {
    label: String,
    password: String,
}

pub(crate) async fn create_token(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<TokenForm>,
) -> Response {
    let result = async {
        limit(&state, &headers, peer)?;
        let owner = confirmation_owner(&state, &headers).await?;
        let credentials = verify(&state, &owner.name, input.password, true).await?;
        let label = input.label.trim();
        if label.is_empty() || label.chars().count() > 80 || label.chars().any(char::is_control) {
            return Err(ApiError::bad_request("Name this access token.", "Use 1 to 80 characters."));
        }
        let token = random_secret("qed_")?;
        accounts::create_token(&state.db, owner.id, &credentials.password_hash,
            &qed_core::sha256_hex(token.as_bytes()), label).await.map_err(db_error)?;
        Ok(secret_page(&state, "Save your access token", &token,
            "Save this token in a private file and pass its path to qed --token-file. It expires in 30 days. You can revoke it from Account access.", None))
    }.await;
    result.unwrap_or_else(|error| workspace::browser_error(&state, SETTINGS, error))
}

pub(crate) async fn revoke_token(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    Form(input): Form<RecoveryForm>,
) -> Response {
    let result = async {
        limit(&state, &headers, peer)?;
        let owner = confirmation_owner(&state, &headers).await?;
        let credentials = verify(&state, &owner.name, input.password, true).await?;
        accounts::revoke_token(&state.db, owner.id, id, &credentials.password_hash)
            .await
            .map_err(db_error)?;
        Ok(Redirect::to(SETTINGS).into_response())
    }
    .await;
    result.unwrap_or_else(|error| workspace::browser_error(&state, SETTINGS, error))
}

#[derive(Deserialize)]
pub(crate) struct RecoveryForm {
    password: String,
}

pub(crate) async fn replace_recovery(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<RecoveryForm>,
) -> Response {
    let result = async {
        limit(&state, &headers, peer)?;
        let owner = confirmation_owner(&state, &headers).await?;
        let credentials = verify(&state, &owner.name, input.password, true).await?;
        let recovery = random_secret("qed_recovery_")?;
        accounts::replace_recovery(
            &state.db,
            owner.id,
            &credentials.password_hash,
            &qed_core::sha256_hex(recovery.as_bytes()),
        )
        .await
        .map_err(db_error)?;
        Ok(secret_page(
            &state,
            "Save your replacement recovery code",
            &recovery,
            "Save this replacement code in your password manager. It takes effect now.",
            None,
        ))
    }
    .await;
    result.unwrap_or_else(|error| workspace::browser_error(&state, SETTINGS, error))
}

#[derive(Deserialize)]
pub(crate) struct EnrollmentForm {
    password: String,
    enrollment: String,
}

pub(crate) async fn enroll(
    State(state): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(input): Form<EnrollmentForm>,
) -> Response {
    let result = async {
        limit(&state, &headers, peer)?;
        let owner = workspace::account(&state, &headers)
            .await?
            .ok_or_else(invalid_credentials)?;
        if let Some(error) = password_problem(&input.password) {
            return Err(error);
        }
        let (hash, _) = password_hash(input.password, None).await?;
        let code = random_secret("qed_recovery_")?;
        let enrollment = input.enrollment.trim();
        if !enrollment
            .strip_prefix("qed_enroll_")
            .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(ApiError::bad_request(
                "Check your account setup code.",
                "Use the one-use code issued for this account.",
            ));
        }
        let session = workspace::cookie_digest(&state, &headers).ok_or_else(invalid_credentials)?;
        if !accounts::enroll(
            &state.db,
            owner.id,
            &hash,
            &qed_core::sha256_hex(code.as_bytes()),
            &qed_core::sha256_hex(enrollment.as_bytes()),
            &session,
        )
        .await
        .map_err(db_error)?
        {
            return Err(ApiError::bad_request(
                "QED could not set this password.",
                "Use a current setup code for this account, or sign in with its password.",
            ));
        }
        Ok(secret_page(
            &state,
            "Save your recovery code",
            &code,
            "Your account now has a password. Save this recovery code in your password manager.",
            None,
        ))
    }
    .await;
    result.unwrap_or_else(|error| workspace::browser_error(&state, SETTINGS, error))
}
