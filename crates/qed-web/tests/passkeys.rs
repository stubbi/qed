//! Passkeys end to end, with a software authenticator holding a P-256 key.
mod common;

use axum::http::{StatusCode, header};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use common::*;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const ORIGIN: &str = "https://qedsquare.com";

fn head(major: u8, n: usize) -> Vec<u8> {
    match n {
        0..=23 => vec![(major << 5) | n as u8],
        24..=255 => vec![(major << 5) | 24, n as u8],
        _ => {
            let mut v = vec![(major << 5) | 25];
            v.extend((n as u16).to_be_bytes());
            v
        }
    }
}
fn bytes(b: &[u8]) -> Vec<u8> {
    let mut v = head(2, b.len());
    v.extend(b);
    v
}
fn text(t: &str) -> Vec<u8> {
    let mut v = head(3, t.len());
    v.extend(t.as_bytes());
    v
}
fn int(n: i64) -> Vec<u8> {
    if n >= 0 {
        head(0, n as usize)
    } else {
        head(1, (-1 - n) as usize)
    }
}

struct Authenticator {
    key: SigningKey,
    id: Vec<u8>,
    count: u32,
}

impl Authenticator {
    fn new() -> Authenticator {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).unwrap();
        Authenticator {
            key: SigningKey::from_slice(&seed).unwrap(),
            id: seed[..16].to_vec(),
            count: 0,
        }
    }
    fn client(kind: &str, challenge: &str) -> Vec<u8> {
        serde_json::to_vec(&json!({ "type": kind, "challenge": challenge, "origin": ORIGIN, "crossOrigin": false })).unwrap()
    }
    fn data(&mut self, flags: u8, extra: &[u8]) -> Vec<u8> {
        self.count += 1;
        let mut d = Sha256::digest(b"qedsquare.com").to_vec();
        d.push(flags);
        d.extend(self.count.to_be_bytes());
        d.extend(extra);
        d
    }
    fn create(&mut self, challenge: &str) -> Value {
        let p = self.key.verifying_key().to_encoded_point(false);
        let mut cose = head(5, 5);
        for (k, v) in [
            (int(1), int(2)),
            (int(3), int(-7)),
            (int(-1), int(1)),
            (int(-2), bytes(p.x().unwrap())),
            (int(-3), bytes(p.y().unwrap())),
        ] {
            cose.extend(k);
            cose.extend(v);
        }
        let mut extra = vec![0u8; 16];
        extra.extend((self.id.len() as u16).to_be_bytes());
        extra.extend(&self.id);
        extra.extend(cose);
        let ad = self.data(0x45, &extra);
        let mut att = head(5, 3);
        att.extend(text("fmt"));
        att.extend(text("none"));
        att.extend(text("attStmt"));
        att.extend(head(5, 0));
        att.extend(text("authData"));
        att.extend(bytes(&ad));
        json!({
            "clientDataJSON": B64.encode(Self::client("webauthn.create", challenge)),
            "attestationObject": B64.encode(att),
        })
    }
    fn get(&mut self, challenge: &str) -> Value {
        let c = Self::client("webauthn.get", challenge);
        let ad = self.data(0x05, &[]);
        let mut signed = ad.clone();
        signed.extend(Sha256::digest(&c));
        let sig: Signature = self.key.sign(&signed);
        json!({
            "id": B64.encode(&self.id),
            "clientDataJSON": B64.encode(c),
            "authenticatorData": B64.encode(ad),
            "signature": B64.encode(sig.to_der().as_bytes()),
        })
    }
}

async fn post(a: &App, path: &str, body: &Value, cookie: &str) -> (StatusCode, Value, Resp) {
    let r = a
        .req(
            "POST",
            path,
            &[
                ("content-type", "application/json"),
                ("origin", ORIGIN),
                ("cookie", cookie),
            ],
            Some(&body.to_string()),
        )
        .await;
    let v = serde_json::from_str(&r.body).unwrap_or(Value::Null);
    (r.status, v, r)
}

#[tokio::test]
async fn a_passkey_is_added_signed_in_with_and_used_once_per_challenge() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let id: uuid::Uuid = sqlx::query_scalar(
        "insert into identities (kind, handle, display_name) values ('person', 'qed:keyholder', 'K') returning id",
    )
    .fetch_one(&db.pool)
    .await
    .unwrap();
    let secret = "cd".repeat(32);
    qed_core::db::signin::start_session(
        &db.pool,
        id,
        &qed_core::sha256_hex(b"t"),
        &qed_core::sha256_hex(secret.as_bytes()),
        None,
    )
    .await
    .unwrap();
    let me = format!("__Host-qed-workspace={secret}");
    let mut auth = Authenticator::new();

    // Registering needs a session.
    let (s, _, _) = post(
        &a,
        "/auth/passkey/options",
        &json!({ "purpose": "register" }),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    let (s, o, r) = post(
        &a,
        "/auth/passkey/options",
        &json!({ "purpose": "register" }),
        &me,
    )
    .await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(r.headers[header::CACHE_CONTROL], "private, no-store");
    assert_eq!(o["rp"]["id"], "qedsquare.com");
    assert_eq!(o["pubKeyCredParams"][0]["alg"], -7);
    let challenge = o["challenge"].as_str().unwrap().to_string();
    let (s, v, _) = post(&a, "/auth/passkey/register", &auth.create(&challenge), &me).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    // The challenge was used.
    let (s, _, _) = post(&a, "/auth/passkey/register", &auth.create(&challenge), &me).await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // Sign in with it, without a session.
    let (_, o, _) = post(
        &a,
        "/auth/passkey/options",
        &json!({ "purpose": "sign-in" }),
        "",
    )
    .await;
    let challenge = o["challenge"].as_str().unwrap().to_string();
    let answer = auth.get(&challenge);
    let (s, v, r) = post(&a, "/auth/passkey/sign-in", &answer, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["url"], "/@keyholder");
    let cookie = r.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let who = a.req("GET", "/auth/me", &[("cookie", &cookie)], None).await;
    assert!(who.body.contains("\"handle\":\"keyholder\""));

    // The same answer again: its challenge is gone.
    let (s, _, _) = post(&a, "/auth/passkey/sign-in", &answer, "").await;
    assert_eq!(s, StatusCode::BAD_REQUEST);

    // A key QED does not know signs nobody in.
    let (_, o, _) = post(
        &a,
        "/auth/passkey/options",
        &json!({ "purpose": "sign-in" }),
        "",
    )
    .await;
    let mut stranger = Authenticator::new();
    let (s, _, _) = post(
        &a,
        "/auth/passkey/sign-in",
        &stranger.get(o["challenge"].as_str().unwrap()),
        "",
    )
    .await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);

    // Another site's form is refused.
    let r = a
        .req(
            "POST",
            "/auth/passkey/options",
            &[
                ("content-type", "application/json"),
                ("origin", "https://evil.example"),
            ],
            Some("{\"purpose\":\"sign-in\"}"),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    db.drop().await;
}
