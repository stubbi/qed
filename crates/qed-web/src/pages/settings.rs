//! `/settings`: an account's name, its ways to sign in, its browser sessions and its access tokens.
//! Every form posts back here and is checked for this site's origin and a signed-in session.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use qed_core::db::native::Account;
use qed_core::db::{accounts, settings, signin};
use serde::Deserialize;
use uuid::Uuid;

use super::{Chrome, Meta, PageError, html};
use crate::filters;
use crate::state::{AppState, Shared};
use crate::util;
use crate::workspace::{cookie_digest, verify_origin};

const PATH: &str = "/settings";

pub struct Method {
    pub kind: &'static str,
    pub name: String,
    pub meta: String,
    /// The passkey's ID for the remove form, when the account can spare it.
    pub remove: Option<String>,
}

pub struct SessionRow {
    pub current: bool,
    pub since: String,
    pub since_iso: String,
    pub ends: String,
}

pub struct TokenRow {
    pub id: Uuid,
    pub label: String,
    pub expires: String,
    pub expires_iso: String,
}

#[derive(Template)]
#[template(path = "settings.html")]
pub struct SettingsPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub handle: String,
    pub name: String,
    pub notice: Option<&'static str>,
    pub error: Option<String>,
    pub methods: Vec<Method>,
    pub only_one: bool,
    pub github_linked: bool,
    pub can_link_github: bool,
    pub can_add_email: bool,
    pub sessions: Vec<SessionRow>,
    pub others: usize,
    pub tokens: Vec<TokenRow>,
    pub recent: bool,
    /// A token just created, shown once.
    pub new_token: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct SettingsQuery {
    done: Option<String>,
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

fn to_auth() -> Response {
    private(Redirect::to("/auth?next=settings").into_response())
}

pub async fn get(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<SettingsQuery>,
) -> Response {
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return to_auth();
    };
    let notice = match q.done.as_deref() {
        Some("name") => Some("Your name is saved."),
        Some("passkey") => Some("The passkey is removed. It no longer signs you in."),
        Some("sessions") => Some("Your other sessions are signed out."),
        Some("revoked") => Some("The access token is revoked."),
        _ => None,
    };
    render(&st, &headers, &account, notice, None, None, StatusCode::OK).await
}

async fn render(
    st: &AppState,
    headers: &HeaderMap,
    account: &Account,
    notice: Option<&'static str>,
    error: Option<String>,
    new_token: Option<String>,
    status: StatusCode,
) -> Response {
    let r: Result<Response, PageError> = async {
        let session = cookie_digest(st, headers).unwrap_or_default();
        let profile = signin::profile(&st.db, &account.name).await?;
        let m = settings::methods(&st.db, account.id).await?;
        let only_one = m.count() <= 1;
        let mut methods = Vec::new();
        if let Some(g) = &m.github {
            methods.push(Method {
                kind: "GitHub",
                name: g.login.clone(),
                meta: format!("Linked {}", util::day(&g.created_at)),
                remove: None,
            });
        }
        for e in &m.emails {
            methods.push(Method {
                kind: "Email code",
                name: e.email.clone(),
                meta: format!("Confirmed {}", util::day(&e.verified_at)),
                remove: None,
            });
        }
        for p in &m.passkeys {
            let used = p
                .last_used_at
                .as_ref()
                .map_or("never used".to_string(), |t| {
                    format!("last used {}", util::day(t))
                });
            methods.push(Method {
                kind: "Passkey",
                name: p.name.clone(),
                meta: format!("Added {}, {used}", util::day(&p.created_at)),
                remove: (!only_one).then(|| URL_SAFE_NO_PAD.encode(&p.credential_id)),
            });
        }
        if m.password {
            methods.push(Method {
                kind: "Password",
                name: "Workspace password".into(),
                meta: "Change it from the workspace".into(),
                remove: None,
            });
        }
        let sessions: Vec<SessionRow> = settings::sessions(&st.db, account.id, &session)
            .await?
            .into_iter()
            .map(|s| SessionRow {
                current: s.current,
                since: util::day(&s.created_at),
                since_iso: util::rfc3339(&s.created_at),
                ends: util::day(&s.expires_at),
            })
            .collect();
        let others = sessions.iter().filter(|s| !s.current).count();
        let tokens = accounts::tokens(&st.db, account.id)
            .await
            .map_err(|e| match e {
                accounts::Error::Database(e) => PageError::Db(e),
                e => PageError::BadRequest(e.to_string()),
            })?
            .into_iter()
            .map(|t| TokenRow {
                id: t.id,
                label: t.label,
                expires: util::day(&t.expires_at),
                expires_iso: util::rfc3339(&t.expires_at),
            })
            .collect();
        let recent = settings::signed_in_at(&st.db, &session)
            .await?
            .is_some_and(|t| {
                chrono::Utc::now() - t
                    < chrono::Duration::minutes(i64::from(accounts::RECENT_SIGN_IN_MINUTES))
            });
        let page = SettingsPage {
            meta: Meta::new(st, PATH, "Settings", "Your QED account.").noindex(),
            chrome: Chrome::new(st, "settings"),
            handle: account.name.clone(),
            name: profile
                .map(|p| p.name)
                .unwrap_or_else(|| account.name.clone()),
            notice,
            error,
            only_one,
            github_linked: m.github.is_some(),
            can_link_github: m.github.is_none() && st.github.is_some(),
            can_add_email: st.mailer.is_some(),
            methods,
            sessions,
            others,
            tokens,
            recent,
            new_token,
        };
        let mut r = html(&page, Some("noindex"));
        *r.status_mut() = status;
        Ok(r)
    }
    .await;
    private(r.unwrap_or_else(|e| e.render(st, PATH)))
}

/// The account behind a form post from this site, or where to send the browser instead.
async fn poster(st: &AppState, headers: &HeaderMap) -> Result<Account, Response> {
    if verify_origin(st, headers).is_err() {
        return Err(private(Redirect::to(PATH).into_response()));
    }
    crate::auth::current(st, headers).await.ok_or_else(to_auth)
}

fn done(what: &str) -> Response {
    private(Redirect::to(&format!("{PATH}?done={what}")).into_response())
}

fn failed(st: &AppState, e: sqlx::Error) -> Response {
    tracing::warn!(error = %e, "settings change failed");
    private(PageError::Db(e).render(st, PATH))
}

#[derive(Deserialize)]
pub struct NameForm {
    name: String,
}

pub async fn name(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<NameForm>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let name: String = f
        .name
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    let name = if name.is_empty() {
        account.name.clone()
    } else {
        name
    };
    match signin::rename(&st.db, account.id, &name).await {
        Ok(()) => done("name"),
        Err(signin::Error::Database(e)) => failed(&st, e),
        Err(e) => {
            render(
                &st,
                &headers,
                &account,
                None,
                Some(e.to_string()),
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

#[derive(Deserialize)]
pub struct PasskeyForm {
    id: String,
}

pub async fn remove_passkey(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<PasskeyForm>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Ok(id) = URL_SAFE_NO_PAD.decode(f.id.trim()) else {
        return private(Redirect::to(PATH).into_response());
    };
    match settings::remove_passkey(&st.db, account.id, &id).await {
        Ok(_) => done("passkey"),
        Err(settings::RemoveError::Last) => {
            render(
                &st,
                &headers,
                &account,
                None,
                Some(settings::RemoveError::Last.to_string()),
                None,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(settings::RemoveError::Database(e)) => failed(&st, e),
    }
}

pub async fn end_other_sessions(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(session) = cookie_digest(&st, &headers) else {
        return to_auth();
    };
    match settings::end_other_sessions(&st.db, account.id, &session).await {
        Ok(_) => done("sessions"),
        Err(e) => failed(&st, e),
    }
}

#[derive(Deserialize)]
pub struct TokenForm {
    label: String,
}

pub async fn create_token(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<TokenForm>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let Some(session) = cookie_digest(&st, &headers) else {
        return to_auth();
    };
    let again = |msg: String| {
        render(
            &st,
            &headers,
            &account,
            None,
            Some(msg),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    };
    let label = f.label.trim();
    if label.is_empty() || label.chars().count() > 80 || label.chars().any(char::is_control) {
        return again("Name the token, in 1 to 80 characters.".into()).await;
    }
    let Some(token) = crate::auth::random_hex().map(|h| format!("qed_{h}")) else {
        return again("QED could not create a token. Try again in a minute.".into()).await;
    };
    match accounts::create_token_after_sign_in(
        &st.db,
        account.id,
        &session,
        &qed_core::sha256_hex(token.as_bytes()),
        label,
    )
    .await
    {
        Ok(()) => {
            render(
                &st,
                &headers,
                &account,
                None,
                None,
                Some(token),
                StatusCode::OK,
            )
            .await
        }
        Err(accounts::Error::Database(e)) => failed(&st, e),
        Err(e) => again(e.to_string()).await,
    }
}

pub async fn revoke_token(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match accounts::revoke_own_token(&st.db, account.id, id).await {
        Ok(_) => done("revoked"),
        Err(accounts::Error::Database(e)) => failed(&st, e),
        Err(_) => private(Redirect::to(PATH).into_response()),
    }
}
