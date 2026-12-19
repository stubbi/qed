//! `/auth/passkey/*`: adding a passkey to a signed-in account and signing in with one. The browser
//! side is in `site.js`; these answer JSON. Each challenge is QED's own, used once, for five
//! minutes, and a registration challenge belongs to the account that asked for it.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use qed_core::db::signin;
use serde::Deserialize;
use serde_json::json;

use crate::passkey::{self, EDDSA, ES256, PublicKey};
use crate::state::{AppState, Shared};
use crate::workspace::verify_origin;

fn answer(status: StatusCode, body: serde_json::Value) -> Response {
    let mut r = (status, Json(body)).into_response();
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

fn refuse(status: StatusCode, message: &str) -> Response {
    answer(status, json!({ "error": message }))
}

fn b64(v: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD
        .decode(v.trim_end_matches('=').as_bytes())
        .ok()
}

fn failed(e: impl std::fmt::Display) -> Response {
    tracing::warn!(error = %e, "passkey request failed");
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "QED could not finish this. Try again in a minute.",
    )
}

#[derive(Deserialize)]
pub struct OptionsAsk {
    purpose: String,
}

/// `POST /auth/passkey/options`: what `navigator.credentials` needs for `register` or `sign-in`.
pub async fn options(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(ask): Json<OptionsAsk>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return refuse(StatusCode::FORBIDDEN, "Ask from a QED page.");
    }
    let mut challenge = [0u8; 32];
    if getrandom::fill(&mut challenge).is_err() {
        return failed("no randomness");
    }
    let rp_id = st.cfg.host.clone();
    match ask.purpose.as_str() {
        "register" => {
            let Some(account) = crate::auth::current(&st, &headers).await else {
                return refuse(
                    StatusCode::UNAUTHORIZED,
                    "Sign in first, then add a passkey.",
                );
            };
            let existing = match signin::passkeys(&st.db, account.id).await {
                Ok(p) => p,
                Err(e) => return failed(e),
            };
            if let Err(e) = signin::new_challenge(&st.db, &challenge, Some(account.id)).await {
                return failed(e);
            }
            answer(
                StatusCode::OK,
                json!({
                    "challenge": URL_SAFE_NO_PAD.encode(challenge),
                    "rp": { "id": rp_id, "name": "QED" },
                    "user": {
                        "id": URL_SAFE_NO_PAD.encode(account.id.as_bytes()),
                        "name": account.name,
                        "displayName": format!("@{}", account.name),
                    },
                    "pubKeyCredParams": [{ "type": "public-key", "alg": ES256 }, { "type": "public-key", "alg": EDDSA }],
                    "authenticatorSelection": { "residentKey": "required", "userVerification": "preferred" },
                    "attestation": "none",
                    "excludeCredentials": existing.iter().map(|p| json!({ "type": "public-key", "id": URL_SAFE_NO_PAD.encode(&p.credential_id) })).collect::<Vec<_>>(),
                    "timeout": 300_000,
                }),
            )
        }
        "sign-in" => {
            if let Err(e) = signin::new_challenge(&st.db, &challenge, None).await {
                return failed(e);
            }
            answer(
                StatusCode::OK,
                json!({
                    "challenge": URL_SAFE_NO_PAD.encode(challenge),
                    "rpId": rp_id,
                    "userVerification": "preferred",
                    "timeout": 300_000,
                }),
            )
        }
        _ => refuse(StatusCode::BAD_REQUEST, "Ask for `register` or `sign-in`."),
    }
}

#[derive(Deserialize)]
pub struct Registration {
    #[serde(rename = "clientDataJSON")]
    client_data: String,
    #[serde(rename = "attestationObject")]
    attestation: String,
}

/// `POST /auth/passkey/register`: store the new passkey of the signed-in account.
pub async fn register(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(r): Json<Registration>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return refuse(StatusCode::FORBIDDEN, "Add a passkey from a QED page.");
    }
    let Some(account) = crate::auth::current(&st, &headers).await else {
        return refuse(
            StatusCode::UNAUTHORIZED,
            "Sign in first, then add a passkey.",
        );
    };
    let (Some(client), Some(att)) = (b64(&r.client_data), b64(&r.attestation)) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "The passkey's answer could not be read.",
        );
    };
    let Some(challenge) = passkey::challenge_of(&client) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "The passkey's answer could not be read.",
        );
    };
    match signin::take_challenge(&st.db, &challenge, Some(account.id)).await {
        Ok(true) => {}
        Ok(false) => return refuse(StatusCode::BAD_REQUEST, "This request expired. Try again."),
        Err(e) => return failed(e),
    }
    let expect = passkey::Expect {
        challenge: &challenge,
        origin: &st.cfg.origin,
        rp_id: &st.cfg.host,
    };
    let reg = match passkey::register(&client, &att, &expect) {
        Ok(r) => r,
        Err(e) => {
            return refuse(
                StatusCode::BAD_REQUEST,
                &format!("QED could not add it: {e}."),
            );
        }
    };
    match signin::add_passkey(
        &st.db,
        account.id,
        &reg.credential_id,
        reg.key.alg,
        &reg.key.key,
        reg.count,
    )
    .await
    {
        Ok(true) => answer(StatusCode::OK, json!({ "added": true })),
        Ok(false) => refuse(
            StatusCode::CONFLICT,
            "This passkey is already added, or the account has 20.",
        ),
        Err(e) => failed(e),
    }
}

#[derive(Deserialize)]
pub struct Assertion {
    id: String,
    #[serde(rename = "clientDataJSON")]
    client_data: String,
    #[serde(rename = "authenticatorData")]
    authenticator_data: String,
    signature: String,
}

/// `POST /auth/passkey/sign-in`: check the passkey's signature and start a session.
pub async fn sign_in(
    State(st): State<Shared>,
    headers: HeaderMap,
    Json(a): Json<Assertion>,
) -> Response {
    if verify_origin(&st, &headers).is_err() {
        return refuse(StatusCode::FORBIDDEN, "Sign in from a QED page.");
    }
    let (Some(id), Some(client), Some(data), Some(sig)) = (
        b64(&a.id),
        b64(&a.client_data),
        b64(&a.authenticator_data),
        b64(&a.signature),
    ) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "The passkey's answer could not be read.",
        );
    };
    let Some(challenge) = passkey::challenge_of(&client) else {
        return refuse(
            StatusCode::BAD_REQUEST,
            "The passkey's answer could not be read.",
        );
    };
    match signin::take_challenge(&st.db, &challenge, None).await {
        Ok(true) => {}
        Ok(false) => return refuse(StatusCode::BAD_REQUEST, "This request expired. Try again."),
        Err(e) => return failed(e),
    }
    let stored = match signin::passkey(&st.db, &id).await {
        Ok(Some(p)) => p,
        Ok(None) => {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "QED does not know this passkey. Sign in another way, then add it.",
            );
        }
        Err(e) => return failed(e),
    };
    let key = PublicKey {
        alg: i64::from(stored.alg),
        key: stored.public_key.clone(),
    };
    let count = u32::try_from(stored.sign_count).unwrap_or(u32::MAX);
    let expect = passkey::Expect {
        challenge: &challenge,
        origin: &st.cfg.origin,
        rp_id: &st.cfg.host,
    };
    let new_count = match passkey::sign_in(&client, &data, &sig, &key, count, &expect) {
        Ok(n) => n,
        Err(e) => {
            return refuse(
                StatusCode::UNAUTHORIZED,
                &format!("QED could not sign you in: {e}."),
            );
        }
    };
    match signin::passkey_used(&st.db, &id, new_count).await {
        Ok(true) => {}
        Ok(false) => {
            return refuse(
                StatusCode::UNAUTHORIZED,
                "QED could not sign you in: the passkey's counter went backwards.",
            );
        }
        Err(e) => return failed(e),
    }
    let account = match signin::account(&st.db, stored.identity_id).await {
        Ok(Some(a)) => a,
        Ok(None) => return refuse(StatusCode::UNAUTHORIZED, "This passkey's account is gone."),
        Err(e) => return failed(e),
    };
    start(&st, &headers, &account).await
}

async fn start(
    st: &AppState,
    headers: &HeaderMap,
    account: &qed_core::db::native::Account,
) -> Response {
    let mut token = [0u8; 32];
    let mut secret = [0u8; 32];
    if getrandom::fill(&mut token).is_err() || getrandom::fill(&mut secret).is_err() {
        return failed("no randomness");
    }
    let (token, secret) = (hex::encode(token), hex::encode(secret));
    let previous = crate::workspace::cookie_digest(st, headers);
    if let Err(e) = signin::start_session(
        &st.db,
        account.id,
        &qed_core::sha256_hex(token.as_bytes()),
        &qed_core::sha256_hex(secret.as_bytes()),
        previous.as_deref(),
    )
    .await
    {
        return failed(e);
    }
    let url = crate::auth::after_sign_in(st, headers, qed_core::read::owners::page(&account.name));
    let mut r = answer(StatusCode::OK, json!({ "url": url }));
    crate::auth::clear_next(st, &mut r);
    crate::workspace::cookie_response(st, r, &secret, i64::from(signin::SESSION_DAYS) * 86_400)
}
