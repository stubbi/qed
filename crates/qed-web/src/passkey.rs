//! Passkeys: the parts of WebAuthn Level 3 a relying party checks. QED asks for no attestation and
//! accepts ES256 (P-256) and EdDSA (Ed25519) keys. Registration yields a credential ID and public
//! key; sign-in checks a signature over the authenticator data and the client data's hash.
//!
//! The CBOR reader takes only what WebAuthn sends (maps, arrays, integers, byte and text strings,
//! simple values), with limits on size and depth, and never trusts a length it has not checked.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

/// COSE algorithm numbers.
pub const ES256: i64 = -7;
pub const EDDSA: i64 = -8;

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("the passkey's data could not be read")]
    Malformed,
    #[error("the passkey answered a different request")]
    Challenge,
    #[error("the passkey was made for another site")]
    Origin,
    #[error("the passkey did not confirm that someone was present")]
    Presence,
    #[error("the passkey uses a key type QED does not accept")]
    Algorithm,
    #[error("the passkey's signature does not match")]
    Signature,
    #[error("the passkey's counter went backwards, which a copied passkey does")]
    Counter,
}

/// A CBOR value, as far as WebAuthn needs.
#[derive(Debug, Clone, PartialEq)]
enum Cbor {
    Int(i64),
    Bytes(Vec<u8>),
    Text(String),
    Array(Vec<Cbor>),
    Map(Vec<(Cbor, Cbor)>),
    Simple,
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.i.checked_add(n).ok_or(Error::Malformed)?;
        let s = self.b.get(self.i..end).ok_or(Error::Malformed)?;
        self.i = end;
        Ok(s)
    }

    fn arg(&mut self, info: u8) -> Result<u64, Error> {
        Ok(match info {
            0..=23 => u64::from(info),
            24 => u64::from(self.take(1)?[0]),
            25 => u64::from(u16::from_be_bytes(
                self.take(2)?.try_into().map_err(|_| Error::Malformed)?,
            )),
            26 => u64::from(u32::from_be_bytes(
                self.take(4)?.try_into().map_err(|_| Error::Malformed)?,
            )),
            27 => u64::from_be_bytes(self.take(8)?.try_into().map_err(|_| Error::Malformed)?),
            _ => return Err(Error::Malformed),
        })
    }

    fn value(&mut self, depth: u8) -> Result<Cbor, Error> {
        if depth > 8 {
            return Err(Error::Malformed);
        }
        let head = self.take(1)?[0];
        let (major, info) = (head >> 5, head & 0x1f);
        let n = self.arg(info)?;
        // No collection may claim more items than there are bytes left.
        let left = (self.b.len() - self.i) as u64;
        Ok(match major {
            0 => Cbor::Int(i64::try_from(n).map_err(|_| Error::Malformed)?),
            1 => Cbor::Int(-1 - i64::try_from(n).map_err(|_| Error::Malformed)?),
            2 => Cbor::Bytes(
                self.take(usize::try_from(n).map_err(|_| Error::Malformed)?)?
                    .to_vec(),
            ),
            3 => Cbor::Text(
                String::from_utf8(
                    self.take(usize::try_from(n).map_err(|_| Error::Malformed)?)?
                        .to_vec(),
                )
                .map_err(|_| Error::Malformed)?,
            ),
            4 if n <= left => Cbor::Array(
                (0..n)
                    .map(|_| self.value(depth + 1))
                    .collect::<Result<_, _>>()?,
            ),
            5 if n <= left => Cbor::Map(
                (0..n)
                    .map(|_| Ok((self.value(depth + 1)?, self.value(depth + 1)?)))
                    .collect::<Result<_, Error>>()?,
            ),
            7 if info < 24 => Cbor::Simple,
            _ => return Err(Error::Malformed),
        })
    }
}

/// Read one CBOR value from the start of `b`, and how many bytes it took.
fn cbor(b: &[u8]) -> Result<(Cbor, usize), Error> {
    if b.len() > 64 * 1024 {
        return Err(Error::Malformed);
    }
    let mut r = Reader { b, i: 0 };
    let v = r.value(0)?;
    Ok((v, r.i))
}

fn get<'a>(map: &'a Cbor, key: &Cbor) -> Option<&'a Cbor> {
    match map {
        Cbor::Map(entries) => entries.iter().find(|(k, _)| k == key).map(|(_, v)| v),
        _ => None,
    }
}

/// A credential's public key, as QED stores it: the algorithm and the raw key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub alg: i64,
    /// ES256: the 65-byte uncompressed point. EdDSA: the 32-byte key.
    pub key: Vec<u8>,
}

fn cose_key(v: &Cbor) -> Result<PublicKey, Error> {
    let int = |k: i64| match get(v, &Cbor::Int(k)) {
        Some(Cbor::Int(n)) => Some(*n),
        _ => None,
    };
    let bytes = |k: i64| match get(v, &Cbor::Int(k)) {
        Some(Cbor::Bytes(b)) => Some(b.clone()),
        _ => None,
    };
    match (int(1), int(3)) {
        // EC2, ES256, P-256.
        (Some(2), Some(ES256)) if int(-1) == Some(1) => {
            let (x, y) = (
                bytes(-2).ok_or(Error::Malformed)?,
                bytes(-3).ok_or(Error::Malformed)?,
            );
            if x.len() != 32 || y.len() != 32 {
                return Err(Error::Malformed);
            }
            let mut key = vec![4u8];
            key.extend(x);
            key.extend(y);
            p256::ecdsa::VerifyingKey::from_sec1_bytes(&key).map_err(|_| Error::Malformed)?;
            Ok(PublicKey { alg: ES256, key })
        }
        // OKP, EdDSA, Ed25519.
        (Some(1), Some(EDDSA)) if int(-1) == Some(6) => {
            let x = bytes(-2).ok_or(Error::Malformed)?;
            let key: [u8; 32] = x.as_slice().try_into().map_err(|_| Error::Malformed)?;
            ed25519_dalek::VerifyingKey::from_bytes(&key).map_err(|_| Error::Malformed)?;
            Ok(PublicKey { alg: EDDSA, key: x })
        }
        _ => Err(Error::Algorithm),
    }
}

/// What the client data says, checked against what QED expects.
fn client_data(json: &[u8], kind: &str, challenge: &[u8], origin: &str) -> Result<(), Error> {
    #[derive(serde::Deserialize)]
    struct ClientData {
        #[serde(rename = "type")]
        kind: String,
        challenge: String,
        origin: String,
        #[serde(rename = "crossOrigin", default)]
        cross_origin: bool,
    }
    let c: ClientData = serde_json::from_slice(json).map_err(|_| Error::Malformed)?;
    if c.kind != kind {
        return Err(Error::Malformed);
    }
    if URL_SAFE_NO_PAD
        .decode(c.challenge.as_bytes())
        .ok()
        .as_deref()
        != Some(challenge)
    {
        return Err(Error::Challenge);
    }
    if c.origin != origin || c.cross_origin {
        return Err(Error::Origin);
    }
    Ok(())
}

/// The authenticator data's fixed part: the relying party's hash, the flags and the counter.
struct AuthData<'a> {
    flags: u8,
    count: u32,
    rest: &'a [u8],
}

fn auth_data<'a>(b: &'a [u8], rp_id: &str) -> Result<AuthData<'a>, Error> {
    if b.len() < 37 {
        return Err(Error::Malformed);
    }
    if b[..32] != Sha256::digest(rp_id.as_bytes())[..] {
        return Err(Error::Origin);
    }
    let flags = b[32];
    if flags & 0x01 == 0 {
        return Err(Error::Presence);
    }
    let count = u32::from_be_bytes([b[33], b[34], b[35], b[36]]);
    Ok(AuthData {
        flags,
        count,
        rest: &b[37..],
    })
}

/// What a passkey's answer must match: QED's challenge, the site's origin and its relying party ID.
#[derive(Debug, Clone, Copy)]
pub struct Expect<'a> {
    pub challenge: &'a [u8],
    pub origin: &'a str,
    pub rp_id: &'a str,
}

/// A new passkey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub credential_id: Vec<u8>,
    pub key: PublicKey,
    pub count: u32,
}

/// Check a registration: the client data's challenge and origin, the authenticator data's relying
/// party and presence, and read the credential. QED asks for no attestation and reads none.
pub fn register(
    client_data_json: &[u8],
    attestation_object: &[u8],
    e: &Expect,
) -> Result<Registered, Error> {
    client_data(client_data_json, "webauthn.create", e.challenge, e.origin)?;
    let (att, _) = cbor(attestation_object)?;
    let Some(Cbor::Bytes(ad)) = get(&att, &Cbor::Text("authData".into())) else {
        return Err(Error::Malformed);
    };
    let a = auth_data(ad, e.rp_id)?;
    if a.flags & 0x40 == 0 || a.rest.len() < 18 {
        return Err(Error::Malformed);
    }
    let id_len = usize::from(u16::from_be_bytes([a.rest[16], a.rest[17]]));
    if id_len == 0 || id_len > 1023 {
        return Err(Error::Malformed);
    }
    let id = a.rest.get(18..18 + id_len).ok_or(Error::Malformed)?;
    let (key, _) = cbor(&a.rest[18 + id_len..])?;
    Ok(Registered {
        credential_id: id.to_vec(),
        key: cose_key(&key)?,
        count: a.count,
    })
}

/// Check a sign-in with a stored key: the client data, the authenticator data, the signature and
/// the counter. Returns the new counter.
pub fn sign_in(
    client_data_json: &[u8],
    authenticator_data: &[u8],
    signature: &[u8],
    key: &PublicKey,
    stored_count: u32,
    e: &Expect,
) -> Result<u32, Error> {
    client_data(client_data_json, "webauthn.get", e.challenge, e.origin)?;
    let a = auth_data(authenticator_data, e.rp_id)?;
    let mut signed = authenticator_data.to_vec();
    signed.extend_from_slice(&Sha256::digest(client_data_json));
    match key.alg {
        ES256 => {
            use p256::ecdsa::signature::Verifier;
            let k = p256::ecdsa::VerifyingKey::from_sec1_bytes(&key.key)
                .map_err(|_| Error::Malformed)?;
            let sig = p256::ecdsa::Signature::from_der(signature).map_err(|_| Error::Signature)?;
            k.verify(&signed, &sig).map_err(|_| Error::Signature)?;
        }
        EDDSA => {
            let k: [u8; 32] = key
                .key
                .as_slice()
                .try_into()
                .map_err(|_| Error::Malformed)?;
            let k = ed25519_dalek::VerifyingKey::from_bytes(&k).map_err(|_| Error::Malformed)?;
            let sig: [u8; 64] = signature.try_into().map_err(|_| Error::Signature)?;
            k.verify_strict(&signed, &ed25519_dalek::Signature::from_bytes(&sig))
                .map_err(|_| Error::Signature)?;
        }
        _ => return Err(Error::Algorithm),
    }
    // Authenticators that keep no counter send 0 every time.
    if (a.count != 0 || stored_count != 0) && a.count <= stored_count {
        return Err(Error::Counter);
    }
    Ok(a.count)
}

/// The challenge a client data JSON answers, if it names one.
pub fn challenge_of(client_data_json: &[u8]) -> Option<Vec<u8>> {
    let v: serde_json::Value = serde_json::from_slice(client_data_json).ok()?;
    let c = URL_SAFE_NO_PAD
        .decode(v.get("challenge")?.as_str()?.as_bytes())
        .ok()?;
    (c.len() == 32).then_some(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey;
    use p256::ecdsa::signature::Signer;

    const ORIGIN: &str = "https://qedsquare.com";
    const RP: &str = "qedsquare.com";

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
    fn int(n: i64) -> Vec<u8> {
        if n >= 0 {
            head(0, n as usize)
        } else {
            head(1, (-1 - n) as usize)
        }
    }

    /// A software authenticator with one P-256 key.
    struct Authenticator {
        pub key: SigningKey,
        pub id: Vec<u8>,
        pub count: u32,
    }

    impl Authenticator {
        fn new() -> Authenticator {
            let mut seed = [7u8; 32];
            getrandom::fill(&mut seed).unwrap();
            Authenticator {
                key: SigningKey::from_slice(&seed).unwrap(),
                id: seed[..16].to_vec(),
                count: 0,
            }
        }
        fn client(kind: &str, challenge: &[u8], origin: &str) -> Vec<u8> {
            serde_json::to_vec(&serde_json::json!({
                "type": kind, "challenge": URL_SAFE_NO_PAD.encode(challenge), "origin": origin, "crossOrigin": false
            }))
            .unwrap()
        }
        fn data(&mut self, rp: &str, flags: u8, extra: &[u8]) -> Vec<u8> {
            self.count += 1;
            let mut d = Sha256::digest(rp.as_bytes()).to_vec();
            d.push(flags);
            d.extend(self.count.to_be_bytes());
            d.extend(extra);
            d
        }
        /// `(clientDataJSON, attestationObject)` for a registration.
        fn create(&mut self, challenge: &[u8], origin: &str, rp: &str) -> (Vec<u8>, Vec<u8>) {
            let point = self.key.verifying_key().to_encoded_point(false);
            let mut cose = head(5, 5);
            for (k, v) in [(int(1), int(2)), (int(3), int(ES256)), (int(-1), int(1))] {
                cose.extend(k);
                cose.extend(v);
            }
            cose.extend(int(-2));
            cose.extend(bytes(point.x().unwrap()));
            cose.extend(int(-3));
            cose.extend(bytes(point.y().unwrap()));
            let mut extra = vec![0u8; 16];
            extra.extend((self.id.len() as u16).to_be_bytes());
            extra.extend(&self.id);
            extra.extend(cose);
            let ad = self.data(rp, 0x45, &extra);
            let mut att = head(5, 3);
            att.extend([0x63, b'f', b'm', b't']);
            att.extend([0x64, b'n', b'o', b'n', b'e']);
            att.extend([0x67, b'a', b't', b't', b'S', b't', b'm', b't', 0xa0]);
            att.extend([0x68, b'a', b'u', b't', b'h', b'D', b'a', b't', b'a']);
            att.extend(bytes(&ad));
            (Self::client("webauthn.create", challenge, origin), att)
        }
        /// `(clientDataJSON, authenticatorData, signature)` for a sign-in.
        fn get(&mut self, challenge: &[u8], origin: &str, rp: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
            let c = Self::client("webauthn.get", challenge, origin);
            let ad = self.data(rp, 0x05, &[]);
            let mut signed = ad.clone();
            signed.extend(Sha256::digest(&c));
            let sig: p256::ecdsa::Signature = self.key.sign(&signed);
            (c, ad, sig.to_der().as_bytes().to_vec())
        }
    }

    #[test]
    fn a_registered_passkey_signs_in_and_nothing_else_does() {
        let mut a = Authenticator::new();
        let ch = [1u8; 32];
        let (c, att) = a.create(&ch, ORIGIN, RP);
        let ex = |ch: &'static [u8], origin: &'static str| Expect {
            challenge: ch,
            origin,
            rp_id: RP,
        };
        let reg = register(&c, &att, &ex(&[1u8; 32], ORIGIN)).unwrap();
        assert_eq!(reg.credential_id, a.id);
        assert_eq!(reg.key.alg, ES256);
        assert_eq!(
            register(&c, &att, &ex(&[2u8; 32], ORIGIN)),
            Err(Error::Challenge)
        );
        assert_eq!(
            register(&c, &att, &ex(&[1u8; 32], "https://evil.example")),
            Err(Error::Origin)
        );
        let (c2, att2) = a.create(&ch, ORIGIN, "evil.example");
        assert_eq!(
            register(&c2, &att2, &ex(&[1u8; 32], ORIGIN)),
            Err(Error::Origin)
        );

        let ch = [3u8; 32];
        let (c, ad, sig) = a.get(&ch, ORIGIN, RP);
        let n = sign_in(&c, &ad, &sig, &reg.key, reg.count, &ex(&[3u8; 32], ORIGIN)).unwrap();
        assert!(n > reg.count);
        // Replaying the same answer fails on the counter, another challenge on the challenge.
        assert_eq!(
            sign_in(&c, &ad, &sig, &reg.key, n, &ex(&[3u8; 32], ORIGIN)),
            Err(Error::Counter)
        );
        assert_eq!(
            sign_in(&c, &ad, &sig, &reg.key, reg.count, &ex(&[4u8; 32], ORIGIN)),
            Err(Error::Challenge)
        );
        // Another key's signature fails.
        let other = Authenticator::new();
        let (c, ad, _) = a.get(&ch, ORIGIN, RP);
        let mut signed = ad.clone();
        signed.extend(Sha256::digest(&c));
        let bad: p256::ecdsa::Signature = other.key.sign(&signed);
        assert_eq!(
            sign_in(
                &c,
                &ad,
                bad.to_der().as_bytes(),
                &reg.key,
                n,
                &ex(&[3u8; 32], ORIGIN)
            ),
            Err(Error::Signature)
        );
    }

    #[test]
    fn cbor_refuses_what_it_cannot_bound() {
        assert_eq!(
            cbor(&[0x5a, 0xff, 0xff, 0xff, 0xff]).map(|v| v.1),
            Err(Error::Malformed)
        );
        assert_eq!(
            cbor(&[0x9b, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]).map(|v| v.1),
            Err(Error::Malformed)
        );
        let deep = vec![0x81u8; 20];
        assert_eq!(cbor(&deep).map(|v| v.1), Err(Error::Malformed));
        assert_eq!(cbor(&[0xa1, 0x01, 0x02]).map(|v| v.1), Ok(3));
    }
}
