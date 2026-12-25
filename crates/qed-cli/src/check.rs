//! `qed push --check FILE.lean`: check what you compiled (ADR 0056). The CLI builds the file's
//! module in your Lake project, writes its delta export with `qed-export --delta`, uploads the
//! export, and asks QED's kernels to check it. QED compiles nothing.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use qed_source::check::{
    CheckFields, CheckRequest, KernelTime, MAX_EXPORT_BYTES, MAX_SOURCE_BYTES, Scanner, Style,
    Target, Visibility,
};
use reqwest::{Client, Method, StatusCode, redirect::Policy};
use serde_json::Value;

use crate::hosted::{endpoint, token_with_prefix};

/// How long `qed push --check` waits for a verdict before it prints the check and stops.
const WAIT: Duration = Duration::from_secs(30 * 60);
/// How often the CLI asks for the check when it cannot follow the check's events: soon at first,
/// then twice as long each time up to [`POLL`]. A check in a warm slot ends within about a second.
const FIRST_POLL: Duration = Duration::from_millis(250);
const POLL: Duration = Duration::from_secs(2);
/// How long the CLI waits on a check's events before it asks for the check instead. A stream may
/// open and then bring nothing, as behind a proxy that holds answers back.
#[derive(Clone, Copy)]
struct Patience {
    /// For the verdict, over everything.
    total: Duration,
    /// For the stream to open.
    open: Duration,
    /// For the next bytes of an open stream: three of the keep-alives QED sends every 15 s.
    quiet: Duration,
}
const PATIENCE: Patience = Patience {
    total: WAIT,
    open: Duration::from_secs(10),
    quiet: Duration::from_secs(45),
};
/// The most one event of a check may weigh. More, and the CLI asks for the check instead.
const MAX_EVENT_BYTES: usize = 8 << 20;
/// How often a request QED answered as busy is sent again, waiting 1, 2, 4, … s (or what QED's
/// `Retry-After` says, at most 30 s) in between.
const BUSY_TRIES: u32 = 7;
/// The longest the CLI waits between two tries: as long as an upload may take on QED's side.
const MAX_PAUSE: Duration = Duration::from_secs(120);

/// How long to wait before the next try: the server's `Retry-After` or the CLI's own backoff,
/// whichever is longer, at most [`MAX_PAUSE`].
fn pause(retry_after: Option<Duration>, backoff: Duration) -> Duration {
    retry_after.unwrap_or_default().max(backoff).min(MAX_PAUSE)
}

#[derive(Args, Debug, Default)]
pub(crate) struct CheckArgs {
    /// With --check: the QED environment, such as v4.33.1-fc-9097e2f9.
    #[arg(long, requires = "check")]
    environment: Option<String>,
    /// With --check: where the submission's names bind, such as alice/pr-12.
    #[arg(long, requires = "check")]
    namespace: Option<String>,
    /// With --check: the Lean module name. Default: the file's path in the project, such as
    /// Submission.Main for Submission/Main.lean.
    #[arg(long, requires = "check")]
    module: Option<String>,
    /// With --check: a pair's target, a constant of the environment's library.
    #[arg(long, requires = "check", conflicts_with = "target_entry")]
    target: Option<String>,
    /// With --check: a pair's target, a statement entry by its entry_sha256.
    #[arg(long, requires = "check")]
    target_entry: Option<String>,
    /// With --check: an expected name of a pair, in order (repeat for each).
    #[arg(long = "expect", requires = "check")]
    expect: Vec<String>,
    /// With --check: compare a pair by name rather than by statement.
    #[arg(long, requires = "check")]
    same_name: bool,
    /// With --check: a theorem proved by sorry that becomes a statement entry (repeat for each).
    #[arg(long = "statement", requires = "check")]
    statement: Vec<String>,
    /// With --check: a registry module an import means, as NAME=HASH (repeat for each).
    #[arg(long = "import", requires = "check")]
    import: Vec<String>,
    /// With --check: list the result publicly. Checks are private by default.
    #[arg(long, requires = "check")]
    public: bool,
    /// With --check: give each counted kernel up to the step limit, charged to your budget.
    #[arg(long, requires = "check")]
    batch_kernel_time: bool,
    /// With --check: check again even when QED answered the same request before.
    #[arg(long, requires = "check")]
    fresh: bool,
    /// With --check: the qed-export program. Default: qed-export next to qed, else on PATH.
    #[arg(long, requires = "check", conflicts_with = "export")]
    exporter: Option<PathBuf>,
    /// With --check: an export you wrote already; QED's CLI then builds nothing.
    #[arg(long, requires = "check")]
    export: Option<PathBuf>,
    /// With --check: print the check once it is made instead of waiting for its verdict.
    #[arg(long, requires = "check")]
    no_wait: bool,
}

pub(crate) async fn push(
    server: &str,
    token_file: Option<&Path>,
    file: &Path,
    a: CheckArgs,
    json: bool,
) -> Result<()> {
    let token = token_with_prefix(token_file, "qed_")
        .or_else(|_| token_with_prefix(token_file, "qedv_"))
        .context("give a QED access token (qed_…) or a verification client credential (qedv_…)")?;
    let environment = a
        .environment
        .clone()
        .context("--check needs --environment, such as v4.33.1-fc-9097e2f9")?;
    let namespace = a
        .namespace
        .clone()
        .context("--check needs --namespace, such as yourname/pr-12")?;
    let module = match &a.module {
        Some(m) => m.clone(),
        None => module_of(file)?,
    };
    let source = read_source(file)?;
    let export = match &a.export {
        Some(path) => read_export(
            std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?,
        )?,
        None => build_and_export(&module, a.exporter.as_deref())?,
    };
    let mut scanner = Scanner::new();
    scanner
        .feed(&export)
        .map_err(|r| anyhow::anyhow!("{} {}", r.message, r.next))?;
    let summary = scanner
        .finish()
        .map_err(|r| anyhow::anyhow!("{} {}", r.message, r.next))?;
    ensure!(
        summary.module == module,
        "the export is of {}, not of {module}; pass --module {}",
        summary.module,
        summary.module
    );

    let client = Client::builder()
        .redirect(Policy::none())
        .user_agent(concat!("qed-cli/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()?;
    let export_url = endpoint(server, &["exports", &summary.sha256])?;
    let known = client
        .get(export_url.clone())
        .bearer_auth(&token)
        .send()
        .await
        .context("contact QED")?;
    if known.status() == StatusCode::NOT_FOUND {
        eprintln!("Uploading the export ({} bytes)", summary.bytes);
        retry_busy(|| {
            client
                .put(export_url.clone())
                .bearer_auth(&token)
                .header("content-type", "application/x-ndjson")
                .body(export.clone())
        })
        .await
        .context("upload the export")?;
    } else {
        answer(known).await?;
    }

    let request = CheckRequest {
        environment,
        export_sha256: summary.sha256.clone(),
        fields: fields(&a, module, namespace, source)?,
    };
    request
        .validate()
        .map_err(|r| anyhow::anyhow!("{} {}", r.message, r.next))?;
    // One key for this check request: sent again, it answers the check it made and makes none.
    let key = uuid::Uuid::new_v4().to_string();
    let checks_url = endpoint(server, &["checks"])?;
    let made = retry_busy(|| {
        client
            .request(Method::POST, checks_url.clone())
            .bearer_auth(&token)
            .header("idempotency-key", &key)
            .json(&request)
    })
    .await?;
    let id = made["id"]
        .as_str()
        .context("QED returned no check id")?
        .to_string();
    let mut check = made;
    if !a.no_wait {
        let mut last = String::new();
        let mut say = |check: &Value| {
            let state = check["state"].as_str().unwrap_or_default();
            if state != "ended" && state != last && !json {
                eprintln!("Check {id}: {state}");
                last = state.to_string();
            }
        };
        say(&check);
        if check["state"] != "ended" {
            check = until_ended(&client, server, &id, &token, PATIENCE, &mut say).await?;
        }
    }
    if json {
        return crate::write_json(&check);
    }
    print(server, &check)
}

/// The check once it ended, or as QED has it when `patience` runs out: followed by its events, and
/// asked for when they bring no end. QED is asked at least once then, so what is returned is
/// never an older state than the last one it gave.
async fn until_ended(
    client: &Client,
    server: &str,
    id: &str,
    token: &str,
    patience: Patience,
    say: &mut impl FnMut(&Value),
) -> Result<Value> {
    let started = Instant::now();
    let events = endpoint(server, &["checks", id, "events"])?;
    if let Some(ended) = follow(client, events, token, patience, say).await {
        return Ok(ended);
    }
    let mut wait = FIRST_POLL;
    loop {
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(POLL);
        let check = answer(
            client
                .get(endpoint(server, &["checks", id])?)
                .bearer_auth(token)
                .send()
                .await
                .context("contact QED")?,
        )
        .await?;
        say(&check);
        if check["state"] == "ended" || started.elapsed() >= patience.total {
            return Ok(check);
        }
    }
}

/// Follow the check's server-sent events until it ended, and return it as its last event has it.
/// `None` when QED opens no stream, or the stream stops or goes quiet first: the caller then asks
/// for the check, which also reports a refusal in QED's words.
async fn follow(
    client: &Client,
    events: reqwest::Url,
    token: &str,
    patience: Patience,
    say: &mut impl FnMut(&Value),
) -> Option<Value> {
    let request = client
        .get(events)
        .bearer_auth(token)
        .header("accept", "text/event-stream")
        // In place of the client's own limit, which would end a stream after 5 minutes.
        .timeout(patience.total)
        .send();
    let mut response = tokio::time::timeout(patience.open, request)
        .await
        .ok()?
        .ok()
        .filter(|r| r.status().is_success())?;
    let mut unread = Vec::new();
    while let Ok(Ok(Some(chunk))) = tokio::time::timeout(patience.quiet, response.chunk()).await {
        unread.extend_from_slice(&chunk);
        // An event's data is one line of JSON. A line is read once its end arrived.
        while let Some(end) = unread.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = unread.drain(..=end).collect();
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let check: Value = serde_json::from_slice(data).ok()?;
            say(&check);
            if check["state"] == "ended" {
                return Some(check);
            }
        }
        if unread.len() > MAX_EVENT_BYTES {
            return None;
        }
    }
    None
}

fn print(server: &str, check: &Value) -> Result<()> {
    let id = check["id"].as_str().unwrap_or_default();
    let state = check["state"].as_str().unwrap_or_default();
    let outcome = check["outcome"].as_str();
    println!(
        "Check {id}: {state}{}",
        outcome.map(|o| format!(", {o}")).unwrap_or_default()
    );
    println!(
        "Status: {}/api/v1/checks/{id}",
        server.trim_end_matches('/')
    );
    if let Some(module) = check["registry_module"]["module_sha256"].as_str() {
        println!(
            "Registered: module {module}, {} entries",
            check["registry_module"]["entry_count"]
        );
    }
    if let Some(reason) = check["reason"].as_str() {
        println!(
            "{reason} {}",
            check["next_step"].as_str().unwrap_or_default()
        );
    }
    match (state, outcome) {
        ("ended", Some("pass" | "reused")) | ("queued" | "started", _) => Ok(()),
        ("ended", Some(other)) => bail!(
            "the check ended with {other}{}",
            check["code"]
                .as_str()
                .map(|c| format!(" ({c})"))
                .unwrap_or_default()
        ),
        _ => Ok(()),
    }
}

/// The JSON of a successful answer, or QED's error with its next step.
/// Send the request `build` makes, and again while QED answers that it is busy: `429` with
/// `uploads_busy`, or `409` with `check_in_progress`. Returns the answer as [`answer`] reads it.
async fn retry_busy(build: impl Fn() -> reqwest::RequestBuilder) -> Result<Value> {
    let mut wait = Duration::from_secs(1);
    for tries in 1.. {
        let response = build().send().await.context("contact QED")?;
        let status = response.status();
        if status.is_success() || tries >= BUSY_TRIES {
            return answer(response).await;
        }
        let after = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .map(Duration::from_secs);
        let error: Value = response.json().await.unwrap_or(Value::Null);
        let code = error["error"]["code"].as_str().unwrap_or_default();
        let busy = matches!(
            (status, code),
            (StatusCode::TOO_MANY_REQUESTS, "uploads_busy")
                | (StatusCode::CONFLICT, "check_in_progress")
        );
        if !busy {
            return refusal(status, &error);
        }
        let pause = pause(after, wait);
        eprintln!(
            "QED is busy ({code}); trying again in {} s",
            pause.as_secs()
        );
        tokio::time::sleep(pause).await;
        wait = (wait * 2).min(Duration::from_secs(30));
    }
    unreachable!("the loop returns by its last try")
}

async fn answer(response: reqwest::Response) -> Result<Value> {
    let status = response.status();
    if status.is_success() {
        return response.json().await.context("read QED response");
    }
    let error: Value = response.json().await.unwrap_or(Value::Null);
    refusal(status, &error)
}

fn refusal(status: StatusCode, error: &Value) -> Result<Value> {
    let message = error["error"]["message"]
        .as_str()
        .unwrap_or("QED refused the request.");
    let next = error["error"]["next"].as_str().unwrap_or("");
    bail!("{status}. {message} {next}");
}

fn fields(a: &CheckArgs, module: String, namespace: String, source: String) -> Result<CheckFields> {
    let mut imports = BTreeMap::new();
    for pair in &a.import {
        let (name, hash) = pair
            .split_once('=')
            .with_context(|| format!("--import {pair}: give NAME=HASH"))?;
        imports.insert(name.to_string(), hash.to_string());
    }
    let target = match (&a.target, &a.target_entry) {
        (Some(name), None) => Some(Target::Constant(name.clone())),
        (None, Some(hash)) => Some(Target::Entry(hash.clone())),
        _ => None,
    };
    Ok(CheckFields {
        module,
        imports,
        source,
        style: (target.is_some() && a.same_name).then_some(Style::SameName),
        target,
        expected_names: a.expect.clone(),
        statements: a.statement.clone(),
        namespace,
        visibility: if a.public {
            Visibility::Public
        } else {
            Visibility::Private
        },
        kernel_time: if a.batch_kernel_time {
            KernelTime::Batch
        } else {
            KernelTime::Check
        },
        fresh: a.fresh,
        unknown: BTreeMap::new(),
    })
}

/// `Submission/Main.lean` in the project is the module `Submission.Main`.
fn module_of(file: &Path) -> Result<String> {
    let relative = if file.is_absolute() {
        let here = std::env::current_dir()?;
        file.strip_prefix(&here)
            .with_context(|| {
                format!(
                    "{} is outside this directory; run qed from the Lake project, or pass --module",
                    file.display()
                )
            })?
            .to_path_buf()
    } else {
        file.to_path_buf()
    };
    ensure!(
        relative.extension().is_some_and(|e| e == "lean"),
        "{} is not a .lean file",
        file.display()
    );
    let parts: Vec<String> = relative
        .with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    ensure!(
        !parts.is_empty() && parts.iter().all(|p| !p.is_empty() && p != "." && p != ".."),
        "cannot name the module of {}; pass --module",
        file.display()
    );
    Ok(parts.join("."))
}

fn read_source(file: &Path) -> Result<String> {
    let f = std::fs::File::open(file).with_context(|| format!("open {}", file.display()))?;
    let mut bytes = Vec::new();
    f.take(MAX_SOURCE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() <= MAX_SOURCE_BYTES,
        "{} is over {MAX_SOURCE_BYTES} bytes, the most QED shows",
        file.display()
    );
    String::from_utf8(bytes).with_context(|| format!("{} is not UTF-8", file.display()))
}

fn read_export(r: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    r.take(MAX_EXPORT_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_EXPORT_BYTES,
        "the export is over {MAX_EXPORT_BYTES} bytes, the most QED takes; split the module"
    );
    Ok(bytes)
}

/// The exporter: `--exporter`, else `qed-export` next to this program, else on PATH.
fn exporter(given: Option<&Path>) -> PathBuf {
    if let Some(p) = given {
        return p.to_path_buf();
    }
    let name = if cfg!(windows) {
        "qed-export.exe"
    } else {
        "qed-export"
    };
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.join(name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

fn build_and_export(module: &str, given: Option<&Path>) -> Result<Vec<u8>> {
    eprintln!("Building {module} with lake");
    let status = Command::new("lake")
        .args(["build", module])
        .status()
        .context("run lake; install elan and run qed from your Lake project")?;
    ensure!(status.success(), "lake build {module} failed");
    let program = exporter(given);
    eprintln!("Exporting {module} with {}", program.display());
    let mut child = Command::new("lake")
        .arg("env")
        .arg(&program)
        .args(["--delta", module])
        .stdout(Stdio::piped())
        .spawn()
        .with_context(|| format!("run lake env {} --delta {module}", program.display()))?;
    let out = child.stdout.take().context("read the exporter's output")?;
    let bytes = read_export(out);
    let status = child.wait()?;
    let bytes = bytes?;
    ensure!(
        status.success(),
        "{} --delta {module} failed; it is built for Lean v4.33.1 (docs/export-format.md)",
        program.display()
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_names_its_module() {
        assert_eq!(
            module_of(Path::new("Submission.lean")).unwrap(),
            "Submission"
        );
        assert_eq!(module_of(Path::new("OMA/P123.lean")).unwrap(), "OMA.P123");
        assert!(module_of(Path::new("notes.txt")).is_err());
        assert!(module_of(Path::new("../Outside.lean")).is_err());
    }

    #[test]
    fn the_request_carries_what_was_asked() {
        let a = CheckArgs {
            target: Some("Erdos.erdos_1".into()),
            expect: vec!["OMA.solution".into(), "OMA.disproof".into()],
            import: vec![format!("Challenge={}", "c".repeat(64))],
            ..CheckArgs::default()
        };
        let f = fields(
            &a,
            "OMA.P1".into(),
            "alice/pr-1".into(),
            "theorem x : True := trivial".into(),
        )
        .unwrap();
        assert_eq!(f.target, Some(Target::Constant("Erdos.erdos_1".into())));
        assert_eq!(f.imports["Challenge"], "c".repeat(64));
        assert_eq!(f.visibility, Visibility::Private);
        let r = CheckRequest {
            environment: "v4.33.1-fc-9097e2f9".into(),
            export_sha256: "a".repeat(64),
            fields: f,
        };
        r.validate().unwrap();
        let bad = CheckArgs {
            import: vec!["NoHash".into()],
            ..CheckArgs::default()
        };
        assert!(fields(&bad, "M".into(), "alice/x".into(), "s".into()).is_err());
    }

    /// A server that answers each request with the next of `answers`, and counts the requests.
    async fn serve(
        answers: Vec<&'static str>,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = seen.clone();
        tokio::spawn(async move {
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                }
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let (status, body) = answer.split_once('|').unwrap();
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\nretry-after: 0\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.ok();
            }
        });
        (url, seen)
    }

    /// A server that sends `parts` of one event stream, `gap` apart, then closes it.
    async fn stream(status: &'static str, parts: Vec<&'static str>, gap: Duration) -> reqwest::Url {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/events", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await.unwrap();
            let head = format!(
                "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n"
            );
            socket.write_all(head.as_bytes()).await.unwrap();
            for part in parts {
                socket.write_all(part.as_bytes()).await.unwrap();
                socket.flush().await.unwrap();
                tokio::time::sleep(gap).await;
            }
        });
        url.parse().unwrap()
    }

    #[tokio::test]
    async fn a_followed_check_is_answered_when_it_ends_not_at_the_next_poll() {
        let gap = Duration::from_millis(50);
        let url = stream(
            "200 OK",
            vec![
                ": keep-alive\n\nevent: check\ndata: {\"state\":\"star",
                "ted\"}\n\n",
                "event: check\ndata: {\"state\":\"ended\",\"outcome\":\"pass\"}\n\n",
            ],
            gap,
        )
        .await;
        let mut states = Vec::new();
        let started = Instant::now();
        let check = follow(&Client::new(), url, "t", PATIENCE, &mut |c| {
            states.push(c["state"].as_str().unwrap().to_string())
        })
        .await
        .unwrap();
        assert_eq!(check["outcome"], "pass");
        assert_eq!(states, ["started", "ended"]);
        assert!(started.elapsed() < POLL / 2, "{:?}", started.elapsed());
    }

    #[tokio::test]
    async fn no_verdict_is_read_from_a_stream_that_is_refused_or_stops_early() {
        let started = "event: check\ndata: {\"state\":\"started\"}\n\n";
        let ended = "event: check\ndata: {\"state\":\"ended\",\"outcome\":\"pass\"}\n\n";
        // The last one's end never arrives.
        let cut = "event: check\ndata: {\"state\":\"ended\",\"outcome\":\"pass\"}";
        for (status, parts) in [
            ("503 Service Unavailable", vec![ended]),
            ("200 OK", vec![started]),
            ("200 OK", vec![started, cut]),
            ("200 OK", vec!["data: not json\n\n"]),
        ] {
            let url = stream(status, parts, Duration::ZERO).await;
            let got = follow(&Client::new(), url, "t", PATIENCE, &mut |_| {}).await;
            assert_eq!(got, None, "{status}");
        }
    }

    /// A server whose event stream sends `opening` and then nothing, with the connection open,
    /// and which answers every other request with `check`. Counts those requests.
    async fn stalled(
        opening: &'static str,
        check: &'static str,
    ) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = asked.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut buf = [0u8; 4096];
                while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = socket.read(&mut buf).await.unwrap();
                    assert!(n > 0, "the request was cut");
                    request.extend_from_slice(&buf[..n]);
                }
                let request = String::from_utf8(request).unwrap();
                if request.lines().next().unwrap().contains("/events ") {
                    socket.write_all(opening.as_bytes()).await.unwrap();
                    held.push(socket);
                    continue;
                }
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{check}",
                    check.len()
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
                socket.shutdown().await.ok();
            }
        });
        (url, asked)
    }

    #[tokio::test]
    async fn a_stream_that_goes_quiet_or_never_opens_is_given_up_and_the_check_asked_for() {
        let quiet = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n\r\nevent: check\ndata: {\"state\":\"started\"}\n\n";
        for opening in [quiet, ""] {
            let (url, asked) = stalled(opening, r#"{"state":"ended","outcome":"fail"}"#).await;
            let patience = Patience {
                total: WAIT,
                open: Duration::from_millis(200),
                quiet: Duration::from_millis(200),
            };
            let client = Client::new();
            let mut say = |_: &Value| {};
            let got = until_ended(&client, &url, "c1", "t", patience, &mut say);
            let check = tokio::time::timeout(Duration::from_secs(10), got)
                .await
                .expect("it gives the stream up")
                .unwrap();
            assert_eq!(check["outcome"], "fail");
            assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
        }
    }

    /// Out of patience, the CLI prints what QED says now, not what it said when the check began.
    #[tokio::test]
    async fn the_check_is_asked_for_once_more_when_the_time_ran_out_on_its_events() {
        let (url, asked) = stalled("", r#"{"state":"ended","outcome":"fail"}"#).await;
        let soon = Duration::from_millis(100);
        let patience = Patience {
            total: soon,
            open: soon * 2,
            quiet: soon * 2,
        };
        let check = until_ended(&Client::new(), &url, "c1", "t", patience, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(check["outcome"], "fail");
        assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn a_busy_answer_is_sent_again_and_a_refusal_is_not() {
        let busy = r#"429 Too Many Requests|{"error":{"code":"uploads_busy","message":"busy","next":"later"}}"#;
        let in_progress = r#"409 Conflict|{"error":{"code":"check_in_progress","message":"wait","next":"again"}}"#;
        let ok = r#"200 OK|{"id":"x"}"#;
        let (url, seen) = serve(vec![busy, in_progress, ok]).await;
        let client = Client::new();
        let made = retry_busy(|| client.get(&url)).await.unwrap();
        assert_eq!(made["id"], "x");
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 3);

        // Another limit is no reason to send again.
        let limited = r#"429 Too Many Requests|{"error":{"code":"rate_limited","message":"slow down","next":"later"}}"#;
        let (url, seen) = serve(vec![limited, ok]).await;
        let err = retry_busy(|| client.get(&url)).await.unwrap_err();
        assert!(err.to_string().contains("slow down"), "{err}");
        assert_eq!(seen.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// A short Retry-After never cuts the backoff short, and a long one is waited out, up to the
    /// longest an upload may take.
    #[test]
    fn the_cli_waits_the_longer_of_retry_after_and_its_backoff() {
        let s = Duration::from_secs;
        assert_eq!(pause(Some(s(2)), s(8)), s(8));
        assert_eq!(pause(Some(s(20)), s(1)), s(20));
        assert_eq!(pause(None, s(4)), s(4));
        assert_eq!(pause(Some(s(500)), s(1)), MAX_PAUSE);
    }
}
