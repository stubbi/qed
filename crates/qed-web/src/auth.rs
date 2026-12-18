//! `/auth`: signing in with GitHub or an email code, choosing a handle, signing out.
//!
//! A GitHub account is known by its numeric ID, an address by a code sent to it. Someone new
//! chooses a handle before an account exists. A session is a browser-only token with its session
//! row, in the workspace's cookie, so the workspace knows the same person. Every form checks its
//! origin; codes and attempts are limited per client and per address.

use askama::Template;
use axum::Form;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::native::Account;
use qed_core::db::signin::{self, CodeCheck, Proof};
use qed_core::read::owners;
use serde::Deserialize;
use uuid::Uuid;

use crate::filters;
use crate::net::{Peer, client_ip};
use crate::pages::{Chrome, Meta, html_status};
use crate::ratelimit;
use crate::state::{AppState, Shared};
use crate::workspace::{cookie_digest, cookie_response, verify_origin};

const PATH: &str = "/auth";
const STATE_COOKIE: (&str, &str) = ("__Host-qed-oauth", "qed-dev-oauth");
const PENDING_COOKIE: (&str, &str) = ("__Host-qed-pending", "qed-dev-pending");
const CODE_COOKIE: (&str, &str) = ("__Host-qed-code", "qed-dev-code");
/// Where to go after a sign-in: `settings` when settings asked for a fresh one, or a path on this
/// site that a page asked to return to, such as a course episode.
const NEXT_COOKIE: (&str, &str) = ("__Host-qed-next", "qed-dev-next");

/// A path on this site to return to after signing in: plain characters only, no scheme, host,
/// query or fragment, so it cannot lead anywhere else.
pub(crate) fn safe_next(next: &str) -> Option<&str> {
    let ok = (2..=80).contains(&next.len())
        && next.starts_with('/')
        && !next.starts_with("//")
        && next
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"/._-@~".contains(&b));
    ok.then_some(next)
}

/// The page a sign-in returns to when settings or another page asked for it, instead of
/// `fallback`.
pub(crate) fn after_sign_in(st: &AppState, headers: &HeaderMap, fallback: String) -> String {
    match read_cookie(st, headers, NEXT_COOKIE).as_deref() {
        Some("settings") => "/settings".into(),
        Some(path) if safe_next(path).is_some() => path.into(),
        _ => fallback,
    }
}

/// Forget where to go after a sign-in.
pub(crate) fn clear_next(st: &AppState, r: &mut Response) {
    set_cookie(st, r, NEXT_COOKIE, "", 0);
}
/// Codes one address may be sent in an hour.
const CODES_PER_HOUR: i64 = 5;

/// What the page shows.
pub enum Step {
    /// Ways to sign in.
    Start,
    /// Enter the code sent to an address.
    Code,
    /// Choose a handle for a new account.
    New {
        handle: String,
        name: String,
        github: Option<String>,
        email: Option<String>,
        /// A handle that is a GitHub login this sign-in did not prove: GitHub sign-in can.
        reserved: Option<String>,
    },
    /// Already signed in.
    In { handle: String },
}

#[derive(Template)]
#[template(path = "auth.html")]
pub struct AuthPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub step: Step,
    pub github: bool,
    pub email: bool,
    pub error: Option<String>,
    /// Settings sent someone here to sign in again.
    pub again: bool,
}

fn page(st: &AppState, step: Step, error: Option<String>, status: StatusCode) -> Response {
    let title = match &step {
        Step::Start | Step::In { .. } => "Sign in to QED",
        Step::Code => "Enter your code",
        Step::New { .. } => "Choose your handle",
    };
    let page = AuthPage {
        meta: Meta::new(
            st,
            PATH,
            title,
            "Sign in to QED with GitHub or an email code.",
        )
        .noindex(),
        chrome: Chrome::new(st, "auth"),
        step,
        github: st.github.is_some(),
        email: st.mailer.is_some(),
        error,
        again: false,
    };
    private(html_status(&page, Some("noindex"), status))
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

fn cookie_name(st: &AppState, pair: (&'static str, &'static str)) -> &'static str {
    if st.cfg.origin.starts_with("https://") {
        pair.0
    } else {
        pair.1
    }
}

/// A short-lived cookie for one step of a sign-in. Lax, because GitHub's redirect back is a
/// navigation from another site.
fn set_cookie(
    st: &AppState,
    r: &mut Response,
    pair: (&'static str, &'static str),
    value: &str,
    age: i64,
) {
    let secure = if st.cfg.origin.starts_with("https://") {
        "; Secure"
    } else {
        ""
    };
    let v = format!(
        "{}={value}; Path=/; Max-Age={age}; HttpOnly; SameSite=Lax{secure}",
        cookie_name(st, pair)
    );
    if let Ok(v) = HeaderValue::from_str(&v) {
        r.headers_mut().append(header::SET_COOKIE, v);
    }
}

fn read_cookie(
    st: &AppState,
    headers: &HeaderMap,
    pair: (&'static str, &'static str),
) -> Option<String> {
    let name = cookie_name(st, pair);
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|h| h.to_str().ok())
        .flat_map(|h| h.split(';'))
        .filter_map(|c| c.trim().split_once('='))
        .find(|(n, v)| *n == name && !v.is_empty() && v.len() <= 80)
        .map(|(_, v)| v.to_string())
}

pub(crate) fn random_hex() -> Option<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).ok()?;
    Some(hex::encode(b))
}

/// A six-digit code, uniform over 000000 to 999999.
fn random_code() -> Option<String> {
    loop {
        let mut b = [0u8; 4];
        getrandom::fill(&mut b).ok()?;
        let n = u32::from_le_bytes(b);
        // Reject the top of the range so that every code is equally likely.
        if n < 4_294_000_000 {
            return Some(format!("{:06}", n % 1_000_000));
        }
    }
}

/// An address as QED stores it, or `None` when it cannot be one.
fn clean_email(raw: &str) -> Option<String> {
    let e = raw.trim().to_ascii_lowercase();
    let (local, domain) = e.split_once('@')?;
    let ok = !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && e.len() <= 254
        && !e.contains(char::is_whitespace)
        && !domain.contains('@');
    ok.then_some(e)
}

/// The signed-in account, if any.
pub(crate) async fn current(st: &AppState, headers: &HeaderMap) -> Option<Account> {
    crate::workspace::account(st, headers).await.ok().flatten()
}

fn unavailable(st: &AppState, message: &str) -> Response {
    page(
        st,
        Step::Start,
        Some(message.into()),
        StatusCode::SERVICE_UNAVAILABLE,
    )
}

fn failed(st: &AppState, e: impl std::fmt::Display) -> Response {
    tracing::warn!(error = %e, "sign-in failed");
    unavailable(
        st,
        "QED could not finish signing you in. Try again in a minute.",
    )
}

/// Start a session for `account` and continue to `next` with a page of its own: a navigation
/// that began on github.com would not send the strict session cookie to the next page.
async fn signed_in(st: &AppState, headers: &HeaderMap, account: &Account, next: &str) -> Response {
    let (Some(token), Some(secret)) = (random_hex(), random_hex()) else {
        return unavailable(st, "QED could not start a session. Try again in a minute.");
    };
    let previous = cookie_digest(st, headers);
    let next = after_sign_in(st, headers, next.to_string());
    if let Err(e) = signin::start_session(
        &st.db,
        account.id,
        &qed_core::sha256_hex(token.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        previous.as_deref(),
    )
    .await
    {
        return failed(st, e);
    }
    let body = format!(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Signed in · QED</title>\
         <meta http-equiv=\"refresh\" content=\"0;url={next}\"></head>\
         <body><p>Signed in as @{}. <a href=\"{next}\">Continue</a></p></body></html>",
        account.name
    );
    let r = (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        body,
    )
        .into_response();
    let mut r = cookie_response(st, r, &secret, i64::from(signin::SESSION_DAYS) * 86_400);
    for pair in [STATE_COOKIE, PENDING_COOKIE, CODE_COOKIE, NEXT_COOKIE] {
        set_cookie(st, &mut r, pair, "", 0);
    }
    r
}

/// Hold a proof for someone new and send them to choose a handle.
async fn hold(st: &AppState, proof: &Proof) -> Response {
    let Some(token) = random_hex() else {
        return unavailable(st, "QED could not continue. Try again in a minute.");
    };
    if let Err(e) = signin::hold(&st.db, &qed_core::sha256_hex(token.as_bytes()), proof).await {
        return failed(st, e);
    }
    let body = "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>Continue · QED</title>\
                <meta http-equiv=\"refresh\" content=\"0;url=/auth/new\"></head>\
                <body><p><a href=\"/auth/new\">Choose your handle</a></p></body></html>";
    let mut r = private(
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            body,
        )
            .into_response(),
    );
    set_cookie(st, &mut r, PENDING_COOKIE, &token, 3600);
    set_cookie(st, &mut r, STATE_COOKIE, "", 0);
    set_cookie(st, &mut r, CODE_COOKIE, "", 0);
    r
}

#[derive(Deserialize, Default)]
pub struct AuthQuery {
    next: Option<String>,
}

pub async fn get(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<AuthQuery>,
) -> Response {
    // Settings asks for a fresh sign-in before it creates an access token.
    if q.next.as_deref() == Some("settings") {
        let page = AuthPage {
            meta: Meta::new(&st, PATH, "Sign in again", "Sign in to QED again.").noindex(),
            chrome: Chrome::new(&st, "auth"),
            step: Step::Start,
            github: st.github.is_some(),
            email: st.mailer.is_some(),
            error: None,
            again: true,
        };
        let mut r = private(html_status(&page, Some("noindex"), StatusCode::OK));
        set_cookie(&st, &mut r, NEXT_COOKIE, "settings", 600);
        return r;
    }
    // `/auth?next=/learn/…` comes back to that page once signed in.
    let next = q.next.as_deref().and_then(safe_next);
    match current(&st, &headers).await {
        Some(_) if next.is_some() => private(Redirect::to(next.unwrap_or("/")).into_response()),
        Some(a) => page(&st, Step::In { handle: a.name }, None, StatusCode::OK),
        None => {
            let mut r = page(&st, Step::Start, None, StatusCode::OK);
            if let Some(n) = next {
                set_cookie(&st, &mut r, NEXT_COOKIE, n, 1800);
            }
            r
        }
    }
}

/// `GET /auth/me`: who is signed in, for the header. 204 when nobody is.
pub async fn me(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let r = match current(&st, &headers).await {
        Some(a) => {
            let follows = qed_core::db::follows::following(&st.db, a.id)
                .await
                .unwrap_or_default();
            axum::Json(serde_json::json!({
                "handle": a.name,
                "url": qed_core::read::owners::page(&a.name),
                "follows": follows,
            }))
            .into_response()
        }
        None => StatusCode::NO_CONTENT.into_response(),
    };
    private(r)
}

fn limited(st: &AppState, headers: &HeaderMap, peer: Option<std::net::SocketAddr>) -> bool {
    let ip = client_ip(headers, peer, st.cfg.trust_proxy);
    !st.limiter
        .hit(ratelimit::SUBMIT, &format!("auth:{ip}"))
        .allowed
}

/// `GET /auth/github`: a link, not a form. The site's `form-action 'self'` stops a form whose answer
/// redirects to github.com, so the sign-in starts with a navigation. The state cookie and its check
/// at the callback guard the flow; starting one on someone's behalf does nothing.
pub async fn github_go(State(st): State<Shared>, Peer(peer): Peer, headers: HeaderMap) -> Response {
    begin_github(&st, peer, &headers)
}

pub async fn github_start(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return page(
            &st,
            Step::Start,
            Some("Start again from this page.".into()),
            StatusCode::FORBIDDEN,
        );
    }
    begin_github(&st, peer, &headers)
}

fn begin_github(
    st: &AppState,
    peer: Option<std::net::SocketAddr>,
    headers: &HeaderMap,
) -> Response {
    let Some(gh) = &st.github else {
        return unavailable(st, "Sign-in with GitHub is not set up on this server.");
    };
    if limited(st, headers, peer) {
        return page(
            st,
            Step::Start,
            Some("Too many sign-in attempts from here. Try again in an hour.".into()),
            StatusCode::TOO_MANY_REQUESTS,
        );
    }
    let Some(state) = random_hex() else {
        return unavailable(
            st,
            "QED could not start the sign-in. Try again in a minute.",
        );
    };
    let url = gh.authorize_url(&state, &st.cfg.url("/auth/github/callback"));
    let mut r = private(Redirect::to(&url).into_response());
    set_cookie(st, &mut r, STATE_COOKIE, &state, 600);
    r
}

#[derive(Deserialize)]
pub struct Callback {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

pub async fn github_callback(
    State(st): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<Callback>,
) -> Response {
    let Some(gh) = st.github.clone() else {
        return unavailable(&st, "Sign-in with GitHub is not set up on this server.");
    };
    if q.error.is_some() {
        return page(
            &st,
            Step::Start,
            Some("GitHub did not authorize QED. Nothing was changed.".into()),
            StatusCode::OK,
        );
    }
    let (Some(code), Some(state)) = (q.code, q.state) else {
        return page(
            &st,
            Step::Start,
            Some("This sign-in link is incomplete. Start again.".into()),
            StatusCode::BAD_REQUEST,
        );
    };
    // The state cookie lasts ten minutes: GitHub's page left open longer comes back without it.
    let Some(expected) = read_cookie(&st, &headers, STATE_COOKIE) else {
        return page(
            &st,
            Step::Start,
            Some(
                "This sign-in started more than ten minutes ago, or in another browser. \
                 Continue with GitHub again: GitHub will not ask a second time."
                    .into(),
            ),
            StatusCode::BAD_REQUEST,
        );
    };
    if state != expected {
        return page(
            &st,
            Step::Start,
            Some("This sign-in did not start in this browser. Start again.".into()),
            StatusCode::BAD_REQUEST,
        );
    }
    let redirect = st.cfg.url("/auth/github/callback");
    let token = match gh.exchange(&code, &redirect).await {
        Ok(t) => t,
        Err(e) => return failed(&st, e),
    };
    let user = match gh.user(&token).await {
        Ok(u) => u,
        Err(e) => return failed(&st, e),
    };
    let subject = user.id.to_string();
    // The repositories QED attributes to this login, if GitHub confirms the account owns them.
    let claim = match verified_owner(&st, gh.as_ref(), &token, &user).await {
        Ok(c) => c,
        Err(e) => return failed(&st, e),
    };
    match signin::account_for_github(&st.db, &subject, &user.login).await {
        Ok(Some(account)) => {
            if let Some(login) = &claim
                && let Err(e) = signin::claim(&st.db, account.id, login, &subject).await
            {
                return failed(&st, e);
            }
            // Credit reported for this login since the last sign-in (ADR 0045). A failure here
            // costs no sign-in: the next one claims it.
            if let Err(e) = qed_core::db::batch_publications::claim_reported(
                &st.db,
                account.id,
                &subject,
                &user.login,
            )
            .await
            {
                tracing::warn!(error = %e, "could not claim reported credit");
            }
            queue_github_picture(&st, account.id, &subject);
            signed_in(
                &st,
                &headers,
                &account,
                &qed_core::read::owners::page(&account.name),
            )
            .await
        }
        Ok(None) => {
            // An address this browser proved a moment ago, before its handle turned out to be
            // this GitHub login, stays with the new account.
            let carried = match current(&st, &headers).await {
                Some(_) => None,
                None => pending(&st, &headers)
                    .await
                    .and_then(|(_, p)| p.login.is_none().then_some(p.email).flatten()),
            };
            let proof = Proof {
                provider: Some("github".into()),
                subject: Some(subject),
                login: Some(user.login.clone()),
                email: carried,
                name: user.name.clone().filter(|n| !n.trim().is_empty()),
                claim_login: claim,
            };
            // Signed in already: link this GitHub account to that account.
            if let Some(account) = current(&st, &headers).await {
                let linked = async {
                    let mut tx = st.db.begin().await?;
                    signin::link(&mut tx, account.id, &proof).await?;
                    tx.commit().await?;
                    if let Some(l) = &proof.claim_login {
                        signin::claim(
                            &st.db,
                            account.id,
                            l,
                            proof.subject.as_deref().unwrap_or(""),
                        )
                        .await?;
                    }
                    Ok::<_, signin::Error>(())
                };
                if let Err(e) = linked.await {
                    return failed(&st, e);
                }
                if let Some(subject) = &proof.subject {
                    queue_github_picture(&st, account.id, subject);
                }
                return signed_in(&st, &headers, &account, "/settings").await;
            }
            hold(&st, &proof).await
        }
        Err(e) => failed(&st, e),
    }
}

/// Fetch the account's GitHub picture in the background after a sign-in with GitHub. The
/// sign-in does not wait for it; an uploaded picture stays.
fn queue_github_picture(st: &Shared, account: uuid::Uuid, github_id: &str) {
    crate::avatar::refresh_github(
        st.clone(),
        crate::avatar::AvatarOwner::Identity(account),
        Some(github_id.to_string()),
    );
}

/// The login whose repositories this GitHub account owns now, if QED lists any: GitHub must say
/// that the owner of one of them has this account's ID, so a renamed login cannot claim another
/// account's work.
async fn verified_owner(
    st: &AppState,
    gh: &dyn crate::identity::GitHub,
    token: &str,
    user: &crate::identity::GitHubUser,
) -> Result<Option<String>, Box<dyn std::error::Error + Send + Sync>> {
    let projects = owners::projects(&st.db, &user.login).await?;
    let Some((owner, repo)) = projects.iter().find_map(|p| {
        let url = p.repo_url.as_deref()?;
        let owner = owners::github_owner(url)?;
        let repo = url
            .trim_end_matches('/')
            .rsplit('/')
            .next()?
            .trim_end_matches(".git");
        Some((owner.to_string(), repo.to_string()))
    }) else {
        return Ok(None);
    };
    Ok(
        (gh.repo_owner_id(token, &owner, &repo).await? == Some(user.id))
            .then(|| user.login.to_ascii_lowercase()),
    )
}

#[derive(Deserialize)]
pub struct EmailForm {
    email: String,
}

pub async fn email_start(
    State(st): State<Shared>,
    Peer(peer): Peer,
    headers: HeaderMap,
    Form(form): Form<EmailForm>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return page(
            &st,
            Step::Start,
            Some("Start again from this page.".into()),
            StatusCode::FORBIDDEN,
        );
    }
    let Some(mailer) = st.mailer.clone() else {
        return unavailable(
            &st,
            "Sign-in with an email code is not set up on this server.",
        );
    };
    let Some(email) = clean_email(&form.email) else {
        return page(
            &st,
            Step::Start,
            Some("Enter an email address such as ada@example.org.".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    };
    if limited(&st, &headers, peer) {
        return page(
            &st,
            Step::Start,
            Some("Too many sign-in attempts from here. Try again in an hour.".into()),
            StatusCode::TOO_MANY_REQUESTS,
        );
    }
    let Some(code) = random_code() else {
        return unavailable(&st, "QED could not make a code. Try again in a minute.");
    };
    let (id, recent) =
        match signin::new_code(&st.db, &email, &signin::code_hash(&email, &code)).await {
            Ok(v) => v,
            Err(e) => return failed(&st, e),
        };
    if recent > CODES_PER_HOUR {
        return page(&st, Step::Start, Some("QED sent this address several codes in the past hour. Use the newest one, or try again later.".into()), StatusCode::TOO_MANY_REQUESTS);
    }
    let text = format!(
        "Your QED sign-in code is {code}.\n\nIt works for {} minutes, on the page where you asked for it. If you did not ask for it, ignore this email: nothing happens without the code.\n\nQED · {}\n",
        signin::CODE_MINUTES,
        st.cfg.origin
    );
    if let Err(e) = mailer
        .send(&email, &format!("{code} is your QED sign-in code"), &text)
        .await
    {
        return failed(&st, e);
    }
    let mut r = private(Redirect::to("/auth/code").into_response());
    set_cookie(
        &st,
        &mut r,
        CODE_COOKIE,
        &id.to_string(),
        i64::from(signin::CODE_MINUTES) * 60,
    );
    r
}

pub async fn code_get(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if read_cookie(&st, &headers, CODE_COOKIE).is_none() {
        return private(Redirect::to(PATH).into_response());
    }
    page(&st, Step::Code, None, StatusCode::OK)
}

#[derive(Deserialize)]
pub struct CodeForm {
    code: String,
}

pub async fn code_post(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<CodeForm>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return page(
            &st,
            Step::Start,
            Some("Start again from this page.".into()),
            StatusCode::FORBIDDEN,
        );
    }
    let Some(id) = read_cookie(&st, &headers, CODE_COOKIE).and_then(|v| Uuid::parse_str(&v).ok())
    else {
        return page(
            &st,
            Step::Start,
            Some("That code expired. Ask for a new one.".into()),
            StatusCode::BAD_REQUEST,
        );
    };
    let code: String = form.code.chars().filter(char::is_ascii_digit).collect();
    if code.len() != 6 {
        return page(
            &st,
            Step::Code,
            Some("Enter the six digits from the email.".into()),
            StatusCode::UNPROCESSABLE_ENTITY,
        );
    }
    match signin::use_code(&st.db, id, &code).await {
        Ok(CodeCheck::Proved(email)) => match signin::account_for_email(&st.db, &email).await {
            Ok(Some(account)) => {
                signed_in(
                    &st,
                    &headers,
                    &account,
                    &qed_core::read::owners::page(&account.name),
                )
                .await
            }
            Ok(None) => {
                let proof = Proof {
                    email: Some(email),
                    ..Default::default()
                };
                if let Some(account) = current(&st, &headers).await {
                    let mut tx = match st.db.begin().await {
                        Ok(tx) => tx,
                        Err(e) => return failed(&st, e),
                    };
                    if let Err(e) = signin::link(&mut tx, account.id, &proof).await {
                        return failed(&st, e);
                    }
                    if let Err(e) = tx.commit().await {
                        return failed(&st, e);
                    }
                    return signed_in(&st, &headers, &account, "/settings").await;
                }
                hold(&st, &proof).await
            }
            Err(e) => failed(&st, e),
        },
        Ok(CodeCheck::Wrong(left)) => page(
            &st,
            Step::Code,
            Some(format!(
                "That code does not match. {left} {} left.",
                if left == 1 { "try" } else { "tries" }
            )),
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        Ok(CodeCheck::Gone) => page(
            &st,
            Step::Start,
            Some("That code expired or was used. Ask for a new one.".into()),
            StatusCode::BAD_REQUEST,
        ),
        Err(e) => failed(&st, e),
    }
}

/// A handle and a GitHub login share `/name`, where QED attributes that login's repositories. So
/// a name that is a GitHub login now goes only to the account that signed in as it, even before
/// QED lists any of its repositories. A server without GitHub sign-in cannot ask and does not.
async fn github_name_free(
    st: &AppState,
    handle: &str,
    proof: &Proof,
) -> Result<(), (String, bool)> {
    let own = proof
        .login
        .as_deref()
        .is_some_and(|l| l.eq_ignore_ascii_case(handle));
    let Some(gh) = st.github.as_ref().filter(|_| !own) else {
        return Ok(());
    };
    match gh.login_exists(handle).await {
        Ok(false) => Ok(()),
        Ok(true) => Err((signin::Error::HandleReserved.to_string(), true)),
        Err(_) => Err((
            "QED could not check the name with GitHub. Try again in a minute.".into(),
            false,
        )),
    }
}

/// The handle to suggest: the GitHub login in lower case when it is free.
async fn suggestion(st: &AppState, proof: &Proof) -> String {
    let Some(login) = &proof.login else {
        return String::new();
    };
    let h = login.to_ascii_lowercase();
    match signin::handle_free(&st.db, &h, proof).await {
        Ok(()) => h,
        Err(_) => String::new(),
    }
}

async fn pending(st: &AppState, headers: &HeaderMap) -> Option<(String, Proof)> {
    let token = read_cookie(st, headers, PENDING_COOKIE)?;
    let digest = qed_core::sha256_hex(token.as_bytes());
    let proof = signin::held(&st.db, &digest).await.ok()??;
    Some((digest, proof))
}

fn new_step(proof: &Proof, handle: String, name: String) -> Step {
    Step::New {
        handle,
        name,
        github: proof.login.clone(),
        email: proof.email.clone(),
        reserved: None,
    }
}

pub async fn new_get(State(st): State<Shared>, headers: HeaderMap) -> Response {
    let Some((_, proof)) = pending(&st, &headers).await else {
        return private(Redirect::to(PATH).into_response());
    };
    let handle = suggestion(&st, &proof).await;
    let name = proof
        .name
        .clone()
        .or(proof.login.clone())
        .unwrap_or_default();
    page(&st, new_step(&proof, handle, name), None, StatusCode::OK)
}

#[derive(Deserialize)]
pub struct NewForm {
    handle: String,
    name: String,
}

pub async fn new_post(
    State(st): State<Shared>,
    headers: HeaderMap,
    Form(form): Form<NewForm>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return page(
            &st,
            Step::Start,
            Some("Start again from this page.".into()),
            StatusCode::FORBIDDEN,
        );
    }
    let Some((digest, proof)) = pending(&st, &headers).await else {
        return page(
            &st,
            Step::Start,
            Some("This sign-in expired. Start again.".into()),
            StatusCode::BAD_REQUEST,
        );
    };
    let handle = form
        .handle
        .trim()
        .trim_start_matches('@')
        .to_ascii_lowercase();
    let name: String = form.name.trim().chars().take(80).collect();
    let name = if name.is_empty() {
        handle.clone()
    } else {
        name
    };
    let again = |msg: String, reserved: bool| {
        let mut step = new_step(&proof, handle.clone(), name.clone());
        if let Step::New { reserved: r, .. } = &mut step
            && reserved
            && proof.login.is_none()
            && st.github.is_some()
        {
            *r = Some(handle.clone());
        }
        page(&st, step, Some(msg), StatusCode::UNPROCESSABLE_ENTITY)
    };
    if let Err(e) = signin::handle_free(&st.db, &handle, &proof).await {
        return match e {
            signin::Error::Database(e) => failed(&st, e),
            e @ signin::Error::HandleReserved => again(e.to_string(), true),
            e => again(e.to_string(), false),
        };
    }
    if let Err((msg, reserved)) = github_name_free(&st, &handle, &proof).await {
        return again(msg, reserved);
    }
    match signin::create_account(&st.db, &digest, &handle, &name).await {
        Ok(account) => {
            if proof.provider.as_deref() == Some("github")
                && let Some(subject) = &proof.subject
            {
                queue_github_picture(&st, account.id, subject);
            }
            signed_in(
                &st,
                &headers,
                &account,
                &qed_core::read::owners::page(&account.name),
            )
            .await
        }
        Err(signin::Error::Database(e)) => failed(&st, e),
        Err(e) => again(e.to_string(), matches!(e, signin::Error::HandleReserved)),
    }
}

pub async fn sign_out(State(st): State<Shared>, headers: HeaderMap) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return page(
            &st,
            Step::Start,
            Some("Sign out from a QED page.".into()),
            StatusCode::FORBIDDEN,
        );
    }
    if let Some(digest) = cookie_digest(&st, &headers)
        && let Err(e) = signin::end_session(&st.db, &digest).await
    {
        return failed(&st, e);
    }
    let r = Redirect::to("/").into_response();
    cookie_response(&st, r, "", 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_have_six_digits_and_addresses_are_cleaned() {
        for _ in 0..200 {
            let c = random_code().unwrap();
            assert_eq!(c.len(), 6);
            assert!(c.bytes().all(|b| b.is_ascii_digit()));
        }
        assert_eq!(
            clean_email(" Ada@Example.ORG "),
            Some("ada@example.org".into())
        );
        for bad in [
            "ada",
            "ada@",
            "@example.org",
            "ada@example",
            "a b@example.org",
            "a@b@c.org",
            "ada@.org",
        ] {
            assert_eq!(clean_email(bad), None, "{bad}");
        }
    }
}
