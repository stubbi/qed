//! The Lean toolchain a submitted repository asks for, read from its `lean-toolchain` file at the
//! commit, so that a submission QED cannot check is refused at once and the worker knows which
//! environment to run it in. Behind a trait: tests answer without the network.

use std::time::Duration;

use async_trait::async_trait;

/// What reading `lean-toolchain` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Toolchain {
    /// The file's first line, such as `leanprover/lean4:v4.36.0`.
    Named(String),
    /// The host answered that there is no such file, repository or commit.
    Missing,
    /// The host did not answer; the reason is for the log.
    Unreachable(String),
}

#[async_trait]
pub trait RepoFiles: Send + Sync {
    /// `lean-toolchain` of `repo` (normalised, `https://host/owner/repo`) at `commit`, in the
    /// project's directory `dir` (checked by `qed_verify::spec::project_path`) or at the root.
    async fn lean_toolchain(&self, repo: &str, commit: &str, dir: Option<&str>) -> Toolchain;
}

/// The URL of a file at a commit on the hosts QED fetches from.
pub fn raw_url(repo: &str, commit: &str, path: &str) -> Option<String> {
    let rest = repo.strip_prefix("https://")?;
    let (host, owner_repo) = rest.split_once('/')?;
    Some(match host {
        "github.com" => {
            format!("https://raw.githubusercontent.com/{owner_repo}/{commit}/{path}")
        }
        "gitlab.com" => format!("https://gitlab.com/{owner_repo}/-/raw/{commit}/{path}"),
        "codeberg.org" => format!("https://codeberg.org/{owner_repo}/raw/commit/{commit}/{path}"),
        "git.sr.ht" => format!("https://git.sr.ht/{owner_repo}/blob/{commit}/{path}"),
        "bitbucket.org" => format!("https://bitbucket.org/{owner_repo}/raw/{commit}/{path}"),
        _ => return None,
    })
}

/// The first non-empty line of a `lean-toolchain` file.
pub fn parse(text: &str) -> Option<String> {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    (line.len() <= 200
        && line
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/:.-_+".contains(c)))
    .then(|| line.to_string())
}

/// Reads the file over HTTPS from the host, with a 10-second limit and a 4 KiB cap.
pub struct HttpRepoFiles {
    client: reqwest::Client,
}

impl Default for HttpRepoFiles {
    fn default() -> Self {
        HttpRepoFiles {
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(10))
                .connect_timeout(Duration::from_secs(5))
                .redirect(reqwest::redirect::Policy::limited(3))
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
        }
    }
}

#[async_trait]
impl RepoFiles for HttpRepoFiles {
    async fn lean_toolchain(&self, repo: &str, commit: &str, dir: Option<&str>) -> Toolchain {
        let file = match dir {
            Some(d) => format!("{d}/lean-toolchain"),
            None => "lean-toolchain".to_string(),
        };
        let Some(url) = raw_url(repo, commit, &file) else {
            return Toolchain::Missing;
        };
        let resp = match self.client.get(&url).send().await {
            Ok(r) => r,
            Err(e) => return Toolchain::Unreachable(e.without_url().to_string()),
        };
        match resp.status().as_u16() {
            200 => {}
            404 | 410 => return Toolchain::Missing,
            s => return Toolchain::Unreachable(format!("{} answered {s}", host_of(repo))),
        }
        let mut body = Vec::new();
        let mut resp = resp;
        loop {
            match resp.chunk().await {
                Ok(Some(c)) => {
                    body.extend_from_slice(&c);
                    if body.len() > 4096 {
                        return Toolchain::Missing;
                    }
                }
                Ok(None) => break,
                Err(e) => return Toolchain::Unreachable(e.without_url().to_string()),
            }
        }
        match parse(&String::from_utf8_lossy(&body)) {
            Some(t) => Toolchain::Named(t),
            None => Toolchain::Missing,
        }
    }
}

fn host_of(repo: &str) -> &str {
    repo.trim_start_matches("https://")
        .split('/')
        .next()
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn raw_urls_per_host() {
        let c = "0123456789012345678901234567890123456789";
        assert_eq!(
            raw_url("https://github.com/o/r", c, "lean-toolchain").unwrap(),
            format!("https://raw.githubusercontent.com/o/r/{c}/lean-toolchain")
        );
        assert!(
            raw_url("https://gitlab.com/g/s/r", c, "lean-toolchain")
                .unwrap()
                .starts_with("https://gitlab.com/g/s/r/-/raw/")
        );
        assert!(raw_url("https://example.org/o/r", c, "x").is_none());
    }

    #[test]
    fn toolchain_files() {
        assert_eq!(
            parse("leanprover/lean4:v4.36.0\n").as_deref(),
            Some("leanprover/lean4:v4.36.0")
        );
        assert_eq!(
            parse("\n  leanprover/lean4:v4.33.1  \n"),
            Some("leanprover/lean4:v4.33.1".into())
        );
        assert_eq!(parse(""), None);
        assert_eq!(parse("<html>"), None);
    }
}
