//! Configuration from the environment. Every setting has a development default.

use std::net::SocketAddr;

const PUBLIC_HOSTS: &[&str] = &[
    "qedsquare.com",
    "www.qedsquare.com",
    "qedsquared.com",
    "www.qedsquared.com",
    "qedsquare.org",
    "www.qedsquare.org",
    "qedsquared.org",
    "www.qedsquared.org",
    "qed2.org",
    "www.qed2.org",
    "qed.so",
    "www.qed.so",
    "qed.show",
    "www.qed.show",
];

/// The shared IndexNow endpoint; it passes each submission to every engine that takes part.
pub const INDEXNOW_ENDPOINT: &str = "https://api.indexnow.org/IndexNow";

/// Where the site runs and what it may talk to.
#[derive(Debug, Clone)]
pub struct Config {
    /// The canonical origin, `https://qedsquare.com` in production. No trailing slash.
    pub origin: String,
    /// The canonical host, taken from `origin`.
    pub host: String,
    /// The public listener (`QED_HTTP`).
    pub bind: SocketAddr,
    /// The listener for `/metrics` and `/internal/*` (`QED_METRICS`). Unset, both are served on
    /// `bind`, which is for development only: the ingress routes every path of `bind`.
    pub metrics_bind: Option<SocketAddr>,
    pub database_url: String,
    pub production: bool,
    /// Public keys that sign log heads, as `(key_id, 32-byte public key)`.
    pub log_keys: Vec<(String, [u8; 32])>,
    /// The IndexNow key (`QED_INDEXNOW_KEY`, or derived from `QED_SECRET`). It is public: the
    /// site serves it at `/{key}.txt` so that IndexNow can check who sends.
    pub indexnow_key: Option<String>,
    /// Send changed theorem pages to IndexNow (`QED_INDEXNOW_ENABLED`). Off unless set.
    pub indexnow_enabled: bool,
    /// Where IndexNow submissions go (`QED_INDEXNOW_ENDPOINT`); tests point it at a fake.
    pub indexnow_endpoint: String,
    /// Bearer token for `/internal/*`, the hooks the worker calls.
    pub internal_token: Option<String>,
    /// Hosts that answer with a permanent redirect to `origin`.
    pub redirect_hosts: Vec<String>,
    /// Read the client address from `X-Forwarded-For` (behind Traefik).
    pub trust_proxy: bool,
    /// Salt for hashing client addresses before they are stored with a submission.
    pub ip_salt: String,
    /// The source repository, linked from the footer and the docs.
    pub repo_url: String,
    /// Public email for press inquiries, if configured.
    pub press_email: Option<String>,
    /// Where finished step logs are.
    pub blobs: Option<Blobs>,
    /// The GitHub App's client ID and secret (`QED_GITHUB_CLIENT_ID`, `_SECRET`): sign-in with
    /// GitHub. Both or neither.
    pub github_app: Option<(String, String)>,
    /// Resend's API key (`QED_RESEND_API_KEY`): sign-in with an email code.
    pub resend_key: Option<String>,
    /// The sender of sign-in codes (`QED_MAIL_FROM`).
    pub mail_from: String,
    /// The environments QED takes checks of submitted exports in (`QED_EXPORT_CHECKS`, ids
    /// separated by commas; ADR 0056). None, the default: off. It names no environment by itself.
    pub export_checks: qed_core::export_check::Serving,
    /// Uploads of exports one process streams at once (`QED_EXPORT_UPLOADS`, 1 to 16; 2 by
    /// default, [`crate::checks::UPLOADS`]). An account streams at most one less.
    pub export_uploads: usize,
}

/// The blob store the worker writes logs, exports and attestations to.
#[derive(Debug, Clone)]
pub enum Blobs {
    /// `QED_ARTIFACTS_BUCKET`, `_ENDPOINT`, `_REGION`, `_PREFIX`; credentials from
    /// `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`.
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        prefix: String,
    },
    /// `QED_BLOB_DIR`, for development.
    Local(std::path::PathBuf),
}

/// The development key that signs fixture log heads. Its private half is published in the seed
/// tool, so a head it signed proves nothing. Production refuses it.
pub const DEV_LOG_KEY_ID: &str = "dev-fixture-1";
pub const DEV_LOG_KEY_SEED: [u8; 32] = *b"qed dev fixture key, not secret!";

impl Config {
    /// The public origin, from `QED_BASE_URL`, without a trailing slash.
    pub fn origin_from_env() -> String {
        Self::public_origin(std::env::var("QED_BASE_URL").ok())
    }

    fn public_origin(value: Option<String>) -> String {
        value
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "http://127.0.0.1:8791".into())
            .trim_end_matches('/')
            .to_string()
    }

    /// Read the configuration from the environment.
    pub fn from_env() -> anyhow::Result<Config> {
        Self::from_lookup(|name| std::env::var(name).ok())
    }

    fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> anyhow::Result<Config> {
        let var = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
        let origin = Self::public_origin(var("QED_BASE_URL"));
        let url = url::Url::parse(&origin)?;
        let host = url.host_str().unwrap_or("qedsquare.com").to_string();
        // Every public QED host refuses development fixtures and the development log key,
        // including the retained domains when QED_ENV is absent.
        let production = var("QED_ENV").is_some_and(|v| v == "production")
            || PUBLIC_HOSTS.contains(&host.as_str());
        let bind: SocketAddr = var("QED_HTTP")
            .unwrap_or_else(|| "127.0.0.1:8791".into())
            .parse()?;
        let metrics_bind: Option<SocketAddr> = var("QED_METRICS").map(|v| v.parse()).transpose()?;
        // QED_SECRET (1Password item qed-app) is the one secret the site gets; the salt for client
        // addresses and the token for /internal/* are derived from it unless set on their own.
        let secret = var("QED_SECRET");
        let derived = |purpose: &str| {
            secret.as_ref().map(|s| {
                use sha2::{Digest, Sha256};
                hex::encode(Sha256::digest(format!("qed/{purpose}/v1\n{s}").as_bytes()))
            })
        };
        let ip_salt = var("QED_IP_SALT").or_else(|| derived("ip-salt"));
        if production && ip_salt.is_none() {
            anyhow::bail!(
                "QED_ENV is production and neither QED_SECRET nor QED_IP_SALT is set; set QED_SECRET from the 1Password item qed-app"
            );
        }
        let database_url =
            var("DATABASE_URL").unwrap_or_else(|| "postgres://qed@127.0.0.1:5434/qed_web".into());
        let mut log_keys = Vec::new();
        if let Some(keys) = var("QED_LOG_KEYS") {
            for item in keys.split(',') {
                let (id, hexkey) = item.split_once(':').ok_or_else(|| {
                    anyhow::anyhow!("QED_LOG_KEYS: expected key_id:hex, got {item}")
                })?;
                let bytes = hex::decode(hexkey.trim())?;
                let arr: [u8; 32] = bytes
                    .try_into()
                    .map_err(|_| anyhow::anyhow!("QED_LOG_KEYS: {id} is not 32 bytes"))?;
                log_keys.push((id.trim().to_string(), arr));
            }
        }
        if !production {
            let dev = ed25519_dalek::SigningKey::from_bytes(&DEV_LOG_KEY_SEED);
            log_keys.push((DEV_LOG_KEY_ID.to_string(), dev.verifying_key().to_bytes()));
        }
        let redirect_hosts = var("QED_REDIRECT_HOSTS")
            .unwrap_or_else(|| PUBLIC_HOSTS.join(","))
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        Ok(Config {
            origin,
            host,
            bind,
            metrics_bind,
            database_url,
            production,
            log_keys,
            // IndexNow keys are 8 to 128 characters of [a-zA-Z0-9-]; 32 hex digits of the derived
            // value are enough to show the submissions come from this site.
            indexnow_key: var("QED_INDEXNOW_KEY")
                .or_else(|| derived("indexnow").map(|k| k[..32].to_string())),
            indexnow_enabled: var("QED_INDEXNOW_ENABLED")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false),
            indexnow_endpoint: var("QED_INDEXNOW_ENDPOINT")
                .unwrap_or_else(|| INDEXNOW_ENDPOINT.into()),
            internal_token: var("QED_INTERNAL_TOKEN").or_else(|| derived("internal-token")),
            redirect_hosts,
            trust_proxy: var("QED_TRUST_PROXY")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(production),
            ip_salt: ip_salt.unwrap_or_else(|| "qed-dev-salt".into()),
            repo_url: var("QED_REPO_URL").unwrap_or_else(|| "https://github.com/stubbi/qed".into()),
            press_email: var("QED_PRESS_EMAIL"),
            github_app: var("QED_GITHUB_CLIENT_ID").zip(var("QED_GITHUB_CLIENT_SECRET")),
            resend_key: var("QED_RESEND_API_KEY"),
            mail_from: var("QED_MAIL_FROM")
                .unwrap_or_else(|| "QED <sign-in@mail.qedsquare.com>".into()),
            blobs: match var("QED_ARTIFACTS_BUCKET") {
                Some(bucket) => Some(Blobs::S3 {
                    bucket,
                    region: var("QED_ARTIFACTS_REGION").unwrap_or_else(|| "nbg1".into()),
                    endpoint: var("QED_ARTIFACTS_ENDPOINT"),
                    prefix: var("QED_ARTIFACTS_PREFIX").unwrap_or_default(),
                }),
                None => var("QED_BLOB_DIR").map(|d| Blobs::Local(d.into())),
            },
            export_checks: qed_core::export_check::Serving::parse(
                var(qed_core::export_check::Serving::VAR).as_deref(),
            )?
            .fc_access(
                var("QED_FC_QUALIFICATION_OWNERS").as_deref(),
                var("QED_FC_ACCESS").as_deref(),
            )?,
            export_uploads: match var("QED_EXPORT_UPLOADS") {
                None => crate::checks::UPLOADS,
                Some(v) => match v.trim().parse::<usize>() {
                    Ok(n) if (1..=16).contains(&n) => n,
                    _ => anyhow::bail!(
                        "QED_EXPORT_UPLOADS must be a whole number from 1 to 16, not {v:?}"
                    ),
                },
            },
        })
    }

    /// A configuration for tests.
    pub fn for_tests(database_url: &str) -> Config {
        let dev = ed25519_dalek::SigningKey::from_bytes(&DEV_LOG_KEY_SEED);
        Config {
            origin: "https://qedsquare.com".into(),
            host: "qedsquare.com".into(),
            bind: std::net::SocketAddr::from(([127, 0, 0, 1], 0)),
            metrics_bind: None,
            database_url: database_url.into(),
            production: false,
            log_keys: vec![(DEV_LOG_KEY_ID.into(), dev.verifying_key().to_bytes())],
            indexnow_key: Some("0123456789abcdef0123456789abcdef".into()),
            indexnow_enabled: false,
            indexnow_endpoint: INDEXNOW_ENDPOINT.into(),
            internal_token: Some("test-internal-token".into()),
            redirect_hosts: PUBLIC_HOSTS
                .iter()
                .map(|host| (*host).to_string())
                .collect(),
            trust_proxy: true,
            ip_salt: "test".into(),
            repo_url: "https://github.com/stubbi/qed".into(),
            press_email: None,
            blobs: None,
            github_app: None,
            resend_key: None,
            mail_from: "QED <sign-in@mail.qedsquare.com>".into(),
            export_checks: qed_core::export_check::Serving::default(),
            export_uploads: crate::checks::UPLOADS,
        }
    }

    /// An absolute URL on the canonical origin.
    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.origin, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_email_is_only_published_when_configured() {
        let config = Config::from_lookup(|_| None).expect("development configuration");
        assert!(config.press_email.is_none());
        let config = Config::from_lookup(|name| {
            (name == "QED_PRESS_EMAIL").then(|| "media@example.org".into())
        })
        .expect("press configuration");
        assert_eq!(config.press_email.as_deref(), Some("media@example.org"));
    }

    #[test]
    fn public_origins_require_production_secrets_and_never_add_the_fixture_key() {
        for origin in [
            "https://qedsquare.com",
            "https://QEDSQUARE.COM:443/",
            "https://qed.so",
        ] {
            let lookup = |name: &str| (name == "QED_BASE_URL").then(|| origin.to_string());
            let error = Config::from_lookup(lookup).expect_err("public origins require a secret");
            assert!(
                error.to_string().contains("QED_SECRET"),
                "{origin}: {error}"
            );
            let lookup = |name: &str| match name {
                "QED_BASE_URL" => Some(origin.to_string()),
                "QED_SECRET" => Some("test-secret".into()),
                _ => None,
            };
            let config = Config::from_lookup(lookup).expect("production configuration");
            assert!(config.production, "{origin}");
            assert!(config.log_keys.iter().all(|(id, _)| id != DEV_LOG_KEY_ID));
        }
        let config = Config::from_lookup(|_| None).expect("development configuration");
        assert!(!config.production);
        assert!(config.export_checks.is_off());
        assert!(config.log_keys.iter().any(|(id, _)| id == DEV_LOG_KEY_ID));
    }

    #[test]
    fn the_upload_slots_of_a_process_are_a_setting() {
        let with = |v: &str| {
            let v = v.to_string();
            Config::from_lookup(move |name| (name == "QED_EXPORT_UPLOADS").then(|| v.clone()))
        };
        assert_eq!(Config::from_lookup(|_| None).unwrap().export_uploads, 2);
        assert_eq!(with("6").unwrap().export_uploads, 6);
        for wrong in ["0", "17", "two"] {
            assert!(with(wrong).is_err(), "{wrong}");
        }
    }
}
