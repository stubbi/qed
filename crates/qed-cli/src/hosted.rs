use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use reqwest::{Client, Method, Url, redirect::Policy};
use serde_json::Value;

use crate::{restore, write_json};

pub(crate) async fn submit_batch(
    server: &str,
    token_file: Option<&Path>,
    batch: &qed_source::verification::Batch,
    json: bool,
) -> Result<()> {
    let result = request(
        Method::POST,
        endpoint(server, &["verification-batches"])?,
        Some(token_with_prefix(token_file, "qedv_")?),
        Some(serde_json::to_value(batch)?),
    )
    .await?;
    print_batch(&result, json)
}

pub(crate) async fn batch_status(
    server: &str,
    token_file: Option<&Path>,
    batch: &str,
    json: bool,
) -> Result<()> {
    let id = uuid::Uuid::parse_str(batch)
        .context("give the batch ID")?
        .to_string();
    let result = request(
        Method::GET,
        endpoint(server, &["verification-batches", &id])?,
        Some(token_with_prefix(token_file, "qedv_")?),
        None,
    )
    .await?;
    print_batch(&result, json)
}

pub(crate) async fn publish_batch(
    server: &str,
    token_file: Option<&Path>,
    batch: &str,
    publication: &qed_source::verification::PublicationRequest,
    json: bool,
) -> Result<()> {
    let id = uuid::Uuid::parse_str(batch)
        .context("give the batch ID")?
        .to_string();
    let result = request(
        Method::POST,
        endpoint(server, &["verification-batches", &id, "publish"])?,
        Some(token_with_prefix(token_file, "qedv_")?),
        Some(serde_json::to_value(publication)?),
    )
    .await?;
    if json {
        return write_json(&result);
    }
    println!("Batch {}", string(&result, "id")?);
    for item in result["items"]
        .as_array()
        .context("QED returned no batch items")?
    {
        let publication = &item["publication"];
        if publication.is_null() {
            continue;
        }
        println!(
            "{}\t{}\t{}",
            string(item, "key")?,
            string(publication, "state")?,
            publication["theorem"]
                .as_str()
                .or(publication["message"].as_str())
                .unwrap_or_default()
        );
    }
    Ok(())
}

fn print_batch(value: &Value, json: bool) -> Result<()> {
    if json {
        return write_json(value);
    }
    println!("Batch {}", string(value, "id")?);
    for item in value["items"]
        .as_array()
        .context("QED returned no batch items")?
    {
        let verdict = item["verdict"].as_str().unwrap_or("-");
        let display =
            if verdict == "pass" && item["matches_requested_claim"].as_bool() == Some(false) {
                format!(
                    "claim mismatch (requested {}, checked {})",
                    item["requested_polarity"].as_str().unwrap_or("unknown"),
                    item["polarity"].as_str().unwrap_or("unknown")
                )
            } else if let Some(polarity) = item["polarity"].as_str() {
                format!("{verdict} ({polarity})")
            } else {
                verdict.into()
            };
        println!(
            "{}\t{}\t{}",
            string(item, "key")?,
            string(item, "state")?,
            display
        );
    }
    Ok(())
}

pub(crate) async fn push(
    server: &str,
    token_file: Option<&Path>,
    project: &str,
    revision: &qed_source::Revision,
    fresh: bool,
    json: bool,
) -> Result<()> {
    let url = push_url(server, project, fresh)?;
    let result = request(
        Method::POST,
        url,
        Some(token(token_file)?),
        Some(serde_json::to_value(revision)?),
    )
    .await?;
    print_draft(&result, json)
}

/// Where `qed push` uploads; `fresh` runs the revision even when an identical earlier
/// verification could answer it.
fn push_url(server: &str, project: &str, fresh: bool) -> Result<Url> {
    let mut url = endpoint(server, &["native", "projects", project, "drafts"])?;
    if fresh {
        url.query_pairs_mut().append_pair("fresh", "true");
    }
    Ok(url)
}

pub(crate) async fn status(
    server: &str,
    token_file: Option<&Path>,
    draft: &str,
    json: bool,
) -> Result<()> {
    let url = endpoint(server, &["native", "drafts", draft])?;
    let result = request(Method::GET, url, Some(token(token_file)?), None).await?;
    print_draft(&result, json)
}

pub(crate) async fn publish(
    server: &str,
    token_file: Option<&Path>,
    draft: &str,
    verification: &str,
    json: bool,
) -> Result<()> {
    let url = endpoint(server, &["native", "drafts", draft, "publish"])?;
    let body = serde_json::json!({"verification_id": verification});
    let result = request(Method::POST, url, Some(token(token_file)?), Some(body)).await?;
    if json {
        return write_json(&result);
    }
    // `page_url` is the release's page at its project's address; servers before it answer only
    // `release_url`.
    let url = string(&result, "page_url").or_else(|_| string(&result, "release_url"))?;
    println!("{url}");
    Ok(())
}

pub(crate) async fn clone_release(server: &str, release: &str, directory: &Path) -> Result<()> {
    let id = release_id(server, release)?;
    let url = endpoint(server, &["native", "releases", &id])?;
    let mut result = request(Method::GET, url, None, None).await?;
    let revision = result
        .as_object_mut()
        .and_then(|value| value.remove("revision"))
        .context("QED returned no source revision")?;
    let revision: qed_source::Revision = serde_json::from_value(revision)?;
    ensure!(
        result["attestation"]["subject"]["revision_sha256"].as_str() == Some(revision.id()),
        "the downloaded source does not match the published attestation"
    );
    if result["withdrawn"].as_bool() == Some(true) {
        eprintln!("QED withdrew the verification. This is the original published source.");
    }
    restore(&revision, directory)
}

fn release_id(server: &str, reference: &str) -> Result<String> {
    if let Ok(id) = uuid::Uuid::parse_str(reference) {
        return Ok(id.to_string());
    }
    let url = Url::parse(reference).context("give a release ID or its QED release URL")?;
    let base = Url::parse(server)?;
    let retained = base.origin().ascii_serialization() == "https://qedsquare.com"
        && url.origin().ascii_serialization() == "https://qed.so";
    ensure!(
        (url.origin() == base.origin() || retained)
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "give a release URL on the configured QED server"
    );
    // A release's page is its project's address with `?release={id}`; the old `/r/{id}` still
    // names it.
    let pinned: Vec<_> = url.query_pairs().collect();
    let id = match (url.path().strip_prefix("/r/"), pinned.as_slice()) {
        (Some(id), []) => id.to_string(),
        (None, [(key, id)]) if key == "release" => id.to_string(),
        _ => anyhow::bail!("use a QED release page URL"),
    };
    Ok(uuid::Uuid::parse_str(&id)
        .context("the release URL has an invalid ID")?
        .to_string())
}

fn print_draft(value: &Value, json: bool) -> Result<()> {
    if json {
        return write_json(value);
    }
    for line in draft_lines(value)? {
        println!("{line}");
    }
    if let Some(reason) = value["reason"].as_str() {
        eprintln!("{reason}");
    }
    Ok(())
}

/// What `qed push` and `qed status` say about a draft. A draft answered from an identical earlier
/// verification names it, and says how to give the draft a run of its own, which publishing needs.
fn draft_lines(value: &Value) -> Result<Vec<String>> {
    let mut lines = vec![format!(
        "Draft {} is {}.",
        string(value, "id")?,
        string(value, "state")?
    )];
    if let Some(reused) = value["reused_from"].as_object() {
        lines.push(format!(
            "Answered from verification {} of {} (attestation {}); nothing ran for this draft.",
            reused["verification_id"].as_str().unwrap_or("-"),
            reused["verified_at"].as_str().unwrap_or("-"),
            reused["attestation_sha256"].as_str().unwrap_or("-"),
        ));
        lines.push(
            "To publish it, give it a run of its own: qed push --fresh with the same file and project."
                .into(),
        );
    } else if let Some(verification) = value["verification_id"].as_str() {
        lines.push(format!("Verification {verification}"));
    }
    Ok(lines)
}

fn string<'a>(value: &'a Value, field: &str) -> Result<&'a str> {
    value[field]
        .as_str()
        .with_context(|| format!("QED returned no {field}"))
}

pub(crate) fn endpoint(server: &str, parts: &[&str]) -> Result<Url> {
    let mut url = Url::parse(server).context("read the QED server URL")?;
    ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http"
                && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
        "use HTTPS for a remote QED server"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.path() == "/"
            && url.query().is_none()
            && url.fragment().is_none(),
        "give the QED server origin, such as https://qedsquare.com"
    );
    url.path_segments_mut()
        .map_err(|()| anyhow!("the QED server has no URL path"))?
        .clear()
        .extend(["api", "v1"])
        .extend(parts.iter().copied());
    Ok(url)
}

fn token(path: Option<&Path>) -> Result<String> {
    token_with_prefix(path, "qed_")
}

pub(crate) fn token_with_prefix(path: Option<&Path>, prefix: &str) -> Result<String> {
    let token = match path {
        Some(path) => {
            let file =
                std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
            String::from_utf8(qed_source::read_limited(file, 256)?)?
        }
        None => std::env::var("QED_TOKEN")
            .context("set QED_TOKEN or give --token-file with a QED access token")?,
    };
    let token = token.trim();
    ensure!(
        token.strip_prefix(prefix).is_some_and(|secret| {
            secret.len() == 64 && secret.bytes().all(|digit| digit.is_ascii_hexdigit())
        }),
        "the QED access token has an invalid format"
    );
    Ok(token.into())
}

async fn request(
    method: Method,
    url: Url,
    token: Option<String>,
    body: Option<Value>,
) -> Result<Value> {
    let client = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let mut request = client.request(method, url);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(body) = body {
        request = request.json(&body);
    }
    let response = request.send().await.context("contact QED")?;
    let status = response.status();
    if status.is_success() {
        return response.json().await.context("read QED response");
    }
    let error: Value = response.json().await.unwrap_or(Value::Null);
    let message = error["error"]["message"]
        .as_str()
        .unwrap_or("QED refused the request.");
    let next = error["error"]["next"].as_str().unwrap_or("");
    anyhow::bail!("{status}. {message} {next}");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_release_links_are_resolved_on_the_new_official_server_only() -> Result<()> {
        let id = "77b095ac-87dc-412f-b717-4d5e984480de";
        let reference = format!("https://qed.so/r/{id}");
        assert_eq!(release_id("https://qedsquare.com", &reference)?, id);
        assert!(release_id("https://example.com", &reference).is_err());
        for prefix in [
            "http://qed.so",
            "https://qed.so:444",
            "https://qed.so.example",
            "https://user@qed.so",
        ] {
            assert!(release_id("https://qedsquare.com", &format!("{prefix}/r/{id}")).is_err());
        }
        Ok(())
    }

    #[test]
    fn release_references_are_scoped_to_the_configured_origin() -> Result<()> {
        let id = "77b095ac-87dc-412f-b717-4d5e984480de";
        assert_eq!(release_id("https://qedsquare.com", id)?, id);
        assert_eq!(
            release_id(
                "https://qedsquare.com",
                &format!("https://qedsquare.com/r/{id}")
            )?,
            id
        );
        assert!(
            release_id(
                "https://qedsquare.com",
                &format!("https://example.com/r/{id}")
            )
            .is_err()
        );
        assert!(endpoint("http://qedsquare.com", &["native"]).is_err());
        Ok(())
    }

    #[test]
    fn release_pages_at_project_addresses_name_their_release() -> Result<()> {
        let id = "77b095ac-87dc-412f-b717-4d5e984480de";
        let server = "https://qedsquare.com";
        for page in [
            format!("https://qedsquare.com/alice/demo?release={id}"),
            format!("https://qedsquare.com/p/~alice.demo?release={id}"),
            format!("https://qedsquare.com/alice/demo/Demo.main?release={id}"),
        ] {
            assert_eq!(release_id(server, &page)?, id, "{page}");
        }
        for page in [
            "https://qedsquare.com/alice/demo".to_string(),
            format!("https://qedsquare.com/alice/demo?release={id}&tab=runs"),
            format!("https://qedsquare.com/alice/demo?version={id}"),
            format!("https://qedsquare.com/r/{id}?release={id}"),
            format!("https://example.com/alice/demo?release={id}"),
            "https://qedsquare.com/alice/demo?release=nope".to_string(),
        ] {
            assert!(release_id(server, &page).is_err(), "{page}");
        }
        assert!(endpoint("http://127.0.0.1:8791", &["native"]).is_ok());
        Ok(())
    }

    #[test]
    fn a_fresh_push_asks_for_a_run_and_a_reused_draft_says_so() -> Result<()> {
        assert_eq!(
            push_url("https://qedsquare.com", "research", true)?.as_str(),
            "https://qedsquare.com/api/v1/native/projects/research/drafts?fresh=true"
        );
        assert_eq!(
            push_url("https://qedsquare.com", "research", false)?.as_str(),
            "https://qedsquare.com/api/v1/native/projects/research/drafts"
        );
        let reused = serde_json::json!({"id": "d", "state": "verified", "verification_id": "v",
            "reused_from": {"verification_id": "v", "attestation_sha256": "a",
                            "verified_at": "2026-12-19T10:00:00Z"}});
        let lines = draft_lines(&reused)?;
        assert_eq!(lines[0], "Draft d is verified.");
        assert!(lines[1].starts_with("Answered from verification v of 2026-12-19T10:00:00Z"));
        assert!(lines[2].contains("qed push --fresh"));
        assert!(!lines.iter().any(|l| l.starts_with("Verification ")));
        let own = serde_json::json!({"id": "d", "state": "verified", "verification_id": "v"});
        assert_eq!(
            draft_lines(&own)?,
            ["Draft d is verified.", "Verification v"]
        );
        Ok(())
    }
}
