//! The public keys that sign the attestation chain's heads, as PEM: `/log/key.pem` and
//! `/log/keys/{key_id}.pem`. Witnesses and `openssl` read them; there is no page for people.

use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;

use crate::state::Shared;
use crate::util;

/// The PEM form of an Ed25519 public key.
pub fn pem(key: &[u8; 32]) -> String {
    let mut der = hex::decode("302a300506032b6570032100").unwrap_or_default();
    der.extend_from_slice(key);
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    )
}

/// Where the PEM of one signing key is: `/log/keys/{key_id}.pem`.
pub fn key_path(key_id: &str) -> String {
    format!("/log/keys/{}.pem", util::seg(key_id))
}

/// `/log/keys/{key_id}.pem`: one key, so that `openssl` reads the key that signed a head.
pub async fn one_key_pem(State(st): State<Shared>, Path(file): Path<String>) -> Response {
    let id = file.strip_suffix(".pem").unwrap_or(&file);
    match st.log_keys().into_iter().find(|(k, _)| k == id) {
        Some((_, k)) => (
            [
                (header::CONTENT_TYPE, "application/x-pem-file"),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            pem(&k),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("QED has no signing key {id}. Every key is at /log/key.pem.\n"),
        )
            .into_response(),
    }
}

/// `/log/key.pem`: every public key that signs heads, each after a `# key_id` line.
pub async fn key_pem(State(st): State<Shared>) -> Response {
    let mut body = String::new();
    for (id, k) in &st.log_keys() {
        body.push_str(&format!("# key_id {id}\n{}", pem(k)));
    }
    (
        [
            (header::CONTENT_TYPE, "application/x-pem-file"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn pem_wraps_spki() {
        let p = super::pem(&[0u8; 32]);
        assert!(p.starts_with("-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA"));
    }
}
