//! The services sign-in depends on, as ports: GitHub, which says who an account is, and a
//! mailer, which sends sign-in codes. The real adapters talk to github.com and Resend; tests use
//! fakes. Each call has a timeout, and an error says which service failed.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

const TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = "QED (https://qedsquare.com)";

/// A GitHub account as `GET /user` describes it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct GitHubUser {
    /// GitHub's numeric ID, which never changes.
    pub id: u64,
    pub login: String,
    pub name: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    #[error("GitHub did not accept the sign-in: {0}")]
    Rejected(String),
    #[error("{0} did not answer in time or answered with an error")]
    Unavailable(&'static str),
}

#[async_trait]
pub trait GitHub: Send + Sync {
    /// Where to send someone to authorize QED, with `state` echoed back to `redirect_uri`.
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String;
    /// Exchange the code GitHub sent back for a user access token.
    async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<String, ServiceError>;
    /// The account a user access token belongs to.
    async fn user(&self, token: &str) -> Result<GitHubUser, ServiceError>;
    /// The numeric ID of the GitHub user or organization that has `login` now, if one does.
    /// Public data: no user token.
    async fn account_id(&self, login: &str) -> Result<Option<u64>, ServiceError>;
    /// Whether a GitHub user or organization has `login` now.
    async fn login_exists(&self, login: &str) -> Result<bool, ServiceError> {
        Ok(self.account_id(login).await?.is_some())
    }
    /// The numeric ID of the account that owns `owner/repo`, as GitHub sees it now.
    async fn repo_owner_id(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> Result<Option<u64>, ServiceError>;
    /// The picture of the GitHub account with numeric ID `github_id`, at 460 pixels, as GitHub
    /// serves it: at most [`crate::avatar::MAX_BYTES`]. A fake that does not serve pictures
    /// answers that GitHub is unavailable, so a test never reaches the network.
    async fn avatar(&self, github_id: &str) -> Result<Vec<u8>, ServiceError> {
        let _ = github_id;
        Err(ServiceError::Unavailable("GitHub"))
    }
}

#[async_trait]
pub trait Mailer: Send + Sync {
    async fn send(&self, to: &str, subject: &str, text: &str) -> Result<(), ServiceError>;
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .unwrap_or_default()
}

/// The GitHub App QED Square, through its user authorization flow.
pub struct GitHubApp {
    client_id: String,
    client_secret: String,
    http: reqwest::Client,
    /// For pictures: it follows no redirect, so QED fetches from GitHub's picture host only.
    pictures: reqwest::Client,
}

impl GitHubApp {
    pub fn new(client_id: String, client_secret: String) -> GitHubApp {
        GitHubApp {
            client_id,
            client_secret,
            http: client(),
            pictures: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent(USER_AGENT)
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        }
    }
}

#[async_trait]
impl GitHub for GitHubApp {
    fn authorize_url(&self, state: &str, redirect_uri: &str) -> String {
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("client_id", &self.client_id)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state)
            .append_pair("allow_signup", "true")
            .finish();
        format!("https://github.com/login/oauth/authorize?{query}")
    }

    async fn exchange(&self, code: &str, redirect_uri: &str) -> Result<String, ServiceError> {
        #[derive(Deserialize)]
        struct Answer {
            access_token: Option<String>,
            error_description: Option<String>,
        }
        let answer: Answer = self
            .http
            .post("https://github.com/login/oauth/access_token")
            .header(reqwest::header::ACCEPT, "application/json")
            .form(&[
                ("client_id", self.client_id.as_str()),
                ("client_secret", self.client_secret.as_str()),
                ("code", code),
                ("redirect_uri", redirect_uri),
            ])
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| ServiceError::Unavailable("GitHub"))?
            .json()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        answer.access_token.ok_or_else(|| {
            ServiceError::Rejected(
                answer
                    .error_description
                    .unwrap_or_else(|| "no access token".into()),
            )
        })
    }

    async fn user(&self, token: &str) -> Result<GitHubUser, ServiceError> {
        self.http
            .get("https://api.github.com/user")
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| ServiceError::Unavailable("GitHub"))?
            .json()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))
    }

    async fn account_id(&self, login: &str) -> Result<Option<u64>, ServiceError> {
        #[derive(Deserialize)]
        struct Account {
            id: u64,
        }
        let url = format!("https://api.github.com/users/{login}");
        let ask = |app: bool| {
            let r = self
                .http
                .get(&url)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json");
            // The App's client credentials raise the limit from 60 requests an hour per address.
            if app {
                r.basic_auth(&self.client_id, Some(&self.client_secret))
            } else {
                r
            }
        };
        let mut r = ask(true)
            .send()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        if r.status() == reqwest::StatusCode::UNAUTHORIZED {
            r = ask(false)
                .send()
                .await
                .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        }
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let account: Account = r
            .error_for_status()
            .map_err(|_| ServiceError::Unavailable("GitHub"))?
            .json()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        Ok(Some(account.id))
    }

    async fn repo_owner_id(
        &self,
        token: &str,
        owner: &str,
        repo: &str,
    ) -> Result<Option<u64>, ServiceError> {
        #[derive(Deserialize)]
        struct Owner {
            id: u64,
        }
        #[derive(Deserialize)]
        struct Repo {
            owner: Owner,
        }
        let r = self
            .http
            .get(format!("https://api.github.com/repos/{owner}/{repo}"))
            .bearer_auth(token)
            .header(reqwest::header::ACCEPT, "application/vnd.github+json")
            .send()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        if r.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let repo: Repo = r
            .error_for_status()
            .map_err(|_| ServiceError::Unavailable("GitHub"))?
            .json()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        Ok(Some(repo.owner.id))
    }

    async fn avatar(&self, github_id: &str) -> Result<Vec<u8>, ServiceError> {
        if github_id.is_empty() || !github_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(ServiceError::Rejected(format!(
                "{github_id:?} is not a GitHub account ID"
            )));
        }
        let mut r = self
            .pictures
            .get(format!(
                "https://avatars.githubusercontent.com/u/{github_id}?s=460"
            ))
            .send()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?;
        // Only a 2xx answer is a picture: a redirect or an error page is not one.
        if !r.status().is_success() {
            return Err(ServiceError::Unavailable("GitHub"));
        }
        let max = crate::avatar::MAX_BYTES;
        let too_large = || ServiceError::Rejected("the picture is larger than 2 MB".into());
        if r.content_length().is_some_and(|n| n > max as u64) {
            return Err(too_large());
        }
        let mut body = Vec::new();
        while let Some(chunk) = r
            .chunk()
            .await
            .map_err(|_| ServiceError::Unavailable("GitHub"))?
        {
            if body.len() + chunk.len() > max {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }
}

/// Resend's email API.
pub struct Resend {
    key: String,
    from: String,
    http: reqwest::Client,
}

impl Resend {
    pub fn new(key: String, from: String) -> Resend {
        Resend {
            key,
            from,
            http: client(),
        }
    }
}

#[async_trait]
impl Mailer for Resend {
    async fn send(&self, to: &str, subject: &str, text: &str) -> Result<(), ServiceError> {
        self.http
            .post("https://api.resend.com/emails")
            .bearer_auth(&self.key)
            .json(&serde_json::json!({
                "from": self.from,
                "to": [to],
                "subject": subject,
                "text": text,
            }))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| ServiceError::Unavailable("The mail service"))?;
        Ok(())
    }
}
