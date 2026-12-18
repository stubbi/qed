//! `/settings`: an account's name, its ways to sign in, its browser sessions and its access tokens.
//! Every form posts back here and is checked for this site's origin and a signed-in session.

use askama::Template;
use axum::Form;
use axum::body::Bytes;
use axum::extract::multipart::MultipartRejection;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use qed_core::db::native::{self, Account};
use qed_core::db::profiles::{self, FieldError, MAX_PINS, ProfileInput};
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
    pub biography: String,
    pub affiliation: String,
    pub location: String,
    pub website: String,
    pub orcid: String,
    /// The field a message is about (`biography`, `affiliation`, `location`, `website`, `orcid`,
    /// `avatar` or `handle`), and the message. Empty when none.
    pub error_field: &'static str,
    pub field_error: String,
    /// The 64 pixel picture's address, when the account has one.
    pub avatar_src: Option<String>,
    pub initials: String,
    /// The handle is reserved for a page of QED: offer a rename.
    pub handle_reserved: bool,
    pub new_handle: String,
}

/// What a form post sends back to the page: the values to keep and the message for one field.
#[derive(Default)]
struct Back {
    input: Option<ProfileInput>,
    field: Option<(&'static str, String)>,
    handle: Option<String>,
}

/// The field a profile error is about.
fn field_of(e: &FieldError) -> &'static str {
    match e {
        FieldError::TooLong("Biography", _) => "biography",
        FieldError::TooLong("Affiliation", _) => "affiliation",
        FieldError::TooLong("Location", _) => "location",
        FieldError::TooLong(..) | FieldError::Website => "website",
        FieldError::Orcid => "orcid",
        FieldError::Pin | FieldError::Store => "",
    }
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
        Some("profile") => Some("Profile saved."),
        Some("avatar") => Some("Picture saved."),
        Some("avatar-removed") => Some("Picture removed."),
        Some("pins") => Some("Pinned results saved."),
        Some("handle") => Some("Your handle is changed. Your page is at its new address."),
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
    render_back(
        st,
        headers,
        account,
        notice,
        error,
        new_token,
        status,
        Back::default(),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn render_back(
    st: &AppState,
    headers: &HeaderMap,
    account: &Account,
    notice: Option<&'static str>,
    error: Option<String>,
    new_token: Option<String>,
    status: StatusCode,
    back: Back,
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
        let stored = profiles::fields(&st.db, account.id).await?;
        let input = back.input.unwrap_or_else(|| ProfileInput {
            biography: stored.biography.clone(),
            affiliation: stored.affiliation.clone(),
            location: stored.location.clone(),
            website: stored.website.clone().unwrap_or_default(),
            orcid: stored.orcid.clone().unwrap_or_default(),
        });
        let (error_field, field_error) = back.field.unwrap_or(("", String::new()));
        let avatar_src = crate::avatar::url(st, &crate::avatar::AvatarOwner::Identity(account.id))
            .await
            .map(|u| crate::avatar::small(&u));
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
            biography: input.biography,
            affiliation: input.affiliation,
            location: input.location,
            website: input.website,
            orcid: input.orcid,
            error_field,
            field_error,
            avatar_src,
            initials: account
                .name
                .chars()
                .take(2)
                .collect::<String>()
                .to_uppercase(),
            handle_reserved: qed_core::names::is_reserved(&account.name),
            new_handle: back.handle.unwrap_or_default(),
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

/// The page again with a message at one field and the values the person sent.
async fn again(
    st: &AppState,
    headers: &HeaderMap,
    account: &Account,
    field: &'static str,
    message: String,
    input: Option<ProfileInput>,
    handle: Option<String>,
) -> Response {
    render_back(
        st,
        headers,
        account,
        None,
        None,
        None,
        StatusCode::UNPROCESSABLE_ENTITY,
        Back {
            input,
            field: Some((field, message)),
            handle,
        },
    )
    .await
}

pub async fn profile(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<ProfileInput>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let fields = match profiles::validate(&f) {
        Ok(fields) => fields,
        Err(e) => {
            return again(
                &st,
                &headers,
                &account,
                field_of(&e),
                e.to_string(),
                Some(f),
                None,
            )
            .await;
        }
    };
    match profiles::save(&st.db, account.id, &fields).await {
        Ok(()) => done("profile"),
        Err(e) => failed(&st, e),
    }
}

/// Wait this long for a turn to decode a picture before saying the site is busy.
const DECODE_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Read the `avatar` part of an upload, at most [`crate::avatar::MAX_BYTES`] bytes.
async fn upload(
    multipart: Result<Multipart, MultipartRejection>,
) -> Result<Vec<u8>, crate::avatar::AvatarError> {
    use crate::avatar::AvatarError;
    let mut multipart = multipart.map_err(|_| AvatarError::Format)?;
    loop {
        let Some(mut field) = multipart
            .next_field()
            .await
            .map_err(|_| AvatarError::TooLarge)?
        else {
            return Err(AvatarError::Format);
        };
        if field.name() != Some("avatar") {
            continue;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|_| AvatarError::TooLarge)? {
            if bytes.len() + chunk.len() > crate::avatar::MAX_BYTES {
                return Err(AvatarError::TooLarge);
            }
            bytes.extend_from_slice(&chunk);
        }
        return if bytes.is_empty() {
            Err(AvatarError::Format)
        } else {
            Ok(bytes)
        };
    }
}

pub async fn avatar(
    State(st): State<Shared>,
    headers: HeaderMap,
    multipart: Result<Multipart, MultipartRejection>,
) -> Response {
    use crate::avatar::{AvatarOwner, DecodeError, Source};
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let bytes = match upload(multipart).await {
        Ok(b) => b,
        Err(e) => return again(&st, &headers, &account, "avatar", e.to_string(), None, None).await,
    };
    let pic = match crate::avatar::decode(&st, bytes, Some(DECODE_WAIT)).await {
        Ok(p) => p,
        Err(e @ DecodeError::Busy) => {
            let mut r = again(&st, &headers, &account, "avatar", e.to_string(), None, None).await;
            *r.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
            return r;
        }
        Err(e) => return again(&st, &headers, &account, "avatar", e.to_string(), None, None).await,
    };
    match qed_core::db::avatars::put(
        &st.db,
        &AvatarOwner::Identity(account.id),
        Source::Upload,
        &pic,
    )
    .await
    {
        Ok(_) => done("avatar"),
        Err(e) => failed(&st, e),
    }
}

pub async fn remove_avatar(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    match qed_core::db::avatars::remove(&st.db, account.id).await {
        Ok(()) => done("avatar-removed"),
        Err(e) => failed(&st, e),
    }
}

#[derive(Deserialize)]
pub struct HandleForm {
    handle: String,
}

/// Change the handle of an account whose handle is now reserved for a page of QED.
pub async fn handle(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(f): Form<HandleForm>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if !qed_core::names::is_reserved(&account.name) {
        // The page offers no rename form here, so the message goes to the top.
        let e = signin::Error::NotReserved;
        return render(
            &st,
            &headers,
            &account,
            None,
            Some(e.to_string()),
            None,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let new = f.handle.trim().trim_start_matches('@').to_ascii_lowercase();
    let github = match signin::profile(&st.db, &account.name).await {
        Ok(p) => p.and_then(|p| p.github),
        Err(e) => return failed(&st, e),
    };
    if !native::is_name(&new) {
        let e = signin::Error::InvalidHandle;
        return again(
            &st,
            &headers,
            &account,
            "handle",
            e.to_string(),
            None,
            Some(new),
        )
        .await;
    }
    match signin::rename_handle(&st.db, account.id, &new, github.as_deref()).await {
        Ok(()) => private(Redirect::to(&format!("{PATH}?done=handle")).into_response()),
        Err(signin::Error::Database(e)) => failed(&st, e),
        Err(e) => {
            again(
                &st,
                &headers,
                &account,
                "handle",
                e.to_string(),
                None,
                Some(new),
            )
            .await
        }
    }
}

const PINS_PATH: &str = "/settings/pins";
/// Results listed on one page of the pin chooser.
const PIN_PAGE: i64 = 50;

pub struct PinRow {
    pub id: Uuid,
    pub name: String,
    pub project: String,
    pub used_by: i64,
    pub chosen: bool,
}

#[derive(Template)]
#[template(path = "settings_pins.html")]
pub struct PinsPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub rows: Vec<PinRow>,
    /// Pinned results that are on another page of the list.
    pub kept: Vec<Uuid>,
    pub chosen: usize,
    pub max: usize,
    pub total: i64,
    pub page: i64,
    pub prev: Option<i64>,
    pub next: Option<i64>,
    pub error: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct PinsQuery {
    page: Option<i64>,
}

async fn pins_page(
    st: &AppState,
    account: &Account,
    page: i64,
    chosen: Option<Vec<Uuid>>,
    error: Option<String>,
    status: StatusCode,
) -> Response {
    let r: Result<Response, PageError> = async {
        let page = page.clamp(1, 100_000);
        // Only pins that can still be saved are carried along, so a result that became private
        // cannot lock the editor.
        let chosen = match chosen {
            Some(c) => profiles::eligible_among(&st.db, account.id, &c).await?,
            None => profiles::eligible_pins(&st.db, account.id).await?,
        };
        let (found, total) =
            profiles::pinnable(&st.db, account.id, PIN_PAGE, (page - 1) * PIN_PAGE).await?;
        let shown: Vec<Uuid> = found.iter().map(|p| p.id).collect();
        let kept = chosen
            .iter()
            .copied()
            .filter(|c| !shown.contains(c))
            .collect();
        let rows = found
            .into_iter()
            .map(|p| PinRow {
                chosen: chosen.contains(&p.id),
                id: p.id,
                name: p.name,
                project: p.project,
                used_by: p.used_by,
            })
            .collect();
        let prev = (page > 1).then_some(page - 1);
        let next = (page * PIN_PAGE < total).then_some(page + 1);
        let out = PinsPage {
            meta: Meta::new(
                st,
                PINS_PATH,
                "Pinned results",
                "Choose the results at the top of your profile.",
            )
            .noindex(),
            chrome: Chrome::new(st, "settings"),
            rows,
            kept,
            chosen: chosen.len(),
            max: MAX_PINS,
            total,
            page,
            prev,
            next,
            error,
        };
        let mut r = html(&out, Some("noindex"));
        *r.status_mut() = status;
        Ok(r)
    }
    .await;
    private(r.unwrap_or_else(|e| e.render(st, PINS_PATH)))
}

pub async fn pins_get(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<PinsQuery>,
) -> Response {
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return private(Redirect::to("/auth?next=settings").into_response());
    };
    pins_page(
        &st,
        &account,
        q.page.unwrap_or(1),
        None,
        None,
        StatusCode::OK,
    )
    .await
}

pub async fn pins_post(State(st): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    // The form repeats `pin`, which a derived form reader cannot collect.
    let mut ids = Vec::new();
    let mut bad = false;
    for (key, value) in url::form_urlencoded::parse(&body) {
        if key == "pin" {
            match value.parse::<Uuid>() {
                Ok(id) => ids.push(id),
                Err(_) => bad = true,
            }
        }
    }
    let result = if bad {
        Err(FieldError::Pin)
    } else {
        profiles::set_pins(&st.db, account.id, &ids).await
    };
    match result {
        Ok(()) => done("pins"),
        Err(FieldError::Store) => {
            pins_page(
                &st,
                &account,
                1,
                Some(ids),
                Some(FieldError::Store.to_string()),
                StatusCode::SERVICE_UNAVAILABLE,
            )
            .await
        }
        Err(e) => {
            pins_page(
                &st,
                &account,
                1,
                Some(ids),
                Some(e.to_string()),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}
