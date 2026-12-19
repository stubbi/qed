//! Pull requests on GitHub, as a port: the course's pull-request tasks ask who opened a pull
//! request and who reviewed it (docs/learn.md). The real adapter reads GitHub's public REST API;
//! tests use a fake. Every call has a timeout of 10 seconds and is tried up to four times, with
//! a backoff, while GitHub does not answer or answers with a server error.

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::identity::ServiceError;

const TIMEOUT: Duration = Duration::from_secs(10);
const USER_AGENT: &str = "QED (https://qedsquare.com)";
/// Tries after the first, and the wait before the first of them; each wait doubles.
const RETRIES: u32 = 3;
const BACKOFF: Duration = Duration::from_millis(500);
/// Reviews are read 100 to a page; a pull request with more than this many pages is rare.
const REVIEW_PAGES: u32 = 5;

/// What the course needs to know about a pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    /// The login of the account that opened it.
    pub author: String,
    /// The logins of the accounts that left a review, in GitHub's order.
    pub reviewers: Vec<String>,
}

#[async_trait]
pub trait PullRequests: Send + Sync {
    /// Pull request `number` of `owner/repo`, or `None` when GitHub has no such pull request.
    async fn pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<PullRequest>, ServiceError>;
}

/// GitHub's REST API. With the App's client credentials, GitHub allows 5,000 requests an hour
/// instead of 60 per address.
pub struct GitHubPulls {
    credentials: Option<(String, String)>,
    http: reqwest::Client,
}

impl GitHubPulls {
    /// The adapter, with a client that times out. Fails only when no HTTP client can be built
    /// (no TLS backend), which the site checks at start-up.
    pub fn new(credentials: Option<(String, String)>) -> Result<GitHubPulls, reqwest::Error> {
        Ok(GitHubPulls {
            credentials,
            http: reqwest::Client::builder()
                .timeout(TIMEOUT)
                .user_agent(USER_AGENT)
                .build()?,
        })
    }

    /// `GET url` as JSON, `None` on 404, retried while GitHub does not answer or fails.
    async fn get<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
    ) -> Result<Option<T>, ServiceError> {
        let mut wait = BACKOFF;
        for attempt in 0..=RETRIES {
            if attempt > 0 {
                tokio::time::sleep(wait).await;
                wait *= 2;
            }
            let mut req = self
                .http
                .get(url)
                .header(reqwest::header::ACCEPT, "application/vnd.github+json");
            if let Some((id, secret)) = &self.credentials {
                req = req.basic_auth(id, Some(secret));
            }
            let r = match req.send().await {
                Ok(r) => r,
                Err(e) => {
                    tracing::warn!(error = %e, attempt, "github: no answer");
                    continue;
                }
            };
            let status = r.status();
            if status == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            if status.is_server_error() {
                tracing::warn!(%status, attempt, "github: server error");
                continue;
            }
            // A rate limit or another refusal does not pass in seconds: the caller waits.
            if !status.is_success() {
                tracing::warn!(%status, "github: refused");
                return Err(ServiceError::Unavailable("GitHub"));
            }
            return r
                .json()
                .await
                .map(Some)
                .map_err(|_| ServiceError::Unavailable("GitHub"));
        }
        Err(ServiceError::Unavailable("GitHub"))
    }
}

#[derive(Deserialize)]
struct User {
    login: String,
}

#[derive(Deserialize)]
struct Pull {
    user: User,
}

#[derive(Deserialize)]
struct Review {
    user: Option<User>,
}

#[async_trait]
impl PullRequests for GitHubPulls {
    async fn pull_request(
        &self,
        owner: &str,
        repo: &str,
        number: u64,
    ) -> Result<Option<PullRequest>, ServiceError> {
        let base = format!("https://api.github.com/repos/{owner}/{repo}/pulls/{number}");
        let Some(pull) = self.get::<Pull>(&base).await? else {
            return Ok(None);
        };
        let mut reviewers = Vec::new();
        for page in 1..=REVIEW_PAGES {
            let reviews: Vec<Review> = self
                .get(&format!("{base}/reviews?per_page=100&page={page}"))
                .await?
                .unwrap_or_default();
            let full = reviews.len() == 100;
            reviewers.extend(reviews.into_iter().filter_map(|r| r.user.map(|u| u.login)));
            if !full {
                break;
            }
        }
        Ok(Some(PullRequest {
            author: pull.user.login,
            reviewers,
        }))
    }
}

/// A pull request's address on GitHub: `https://github.com/{owner}/{repo}/pull/{number}`, with
/// anything after the number (`/files`, a query, a fragment) ignored.
pub fn parse_url(url: &str) -> Option<(String, String, u64)> {
    let rest = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let rest = rest
        .strip_prefix("www.github.com/")
        .or_else(|| rest.strip_prefix("github.com/"))?;
    let mut parts = rest.split(['/', '?', '#']);
    let owner = parts.next().filter(|s| valid(s))?;
    let repo = parts.next().filter(|s| valid(s))?;
    if parts.next() != Some("pull") {
        return None;
    }
    let number = parts.next()?.parse().ok().filter(|n| *n > 0)?;
    Some((owner.to_string(), repo.to_string(), number))
}

fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 100
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pull_request_address_is_read() {
        let ok = Some(("leanprover-community".into(), "mathlib4".into(), 12));
        for url in [
            "https://github.com/leanprover-community/mathlib4/pull/12",
            "github.com/leanprover-community/mathlib4/pull/12/files",
            " https://www.github.com/leanprover-community/mathlib4/pull/12#discussion ",
            "https://github.com/leanprover-community/mathlib4/pull/12?w=1",
        ] {
            assert_eq!(parse_url(url), ok, "{url}");
        }
        for url in [
            "https://github.com/leanprover-community/mathlib4/issues/12",
            "https://github.com/leanprover-community/mathlib4/pull/0",
            "https://github.com/leanprover-community/mathlib4/pull/x",
            "https://example.com/leanprover-community/mathlib4/pull/12",
            "https://github.com/a b/c/pull/1",
            "mathlib4 pull 1",
        ] {
            assert_eq!(parse_url(url), None, "{url}");
        }
    }
}
