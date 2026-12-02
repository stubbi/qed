//! Sets `QED_VERSION` from the commit being built: `YYYY.M.DHHMM+sha`. A build without git
//! history (a container build from a source archive) can pass `QED_BUILD_COMMIT_TIME` (Unix
//! seconds) and `QED_BUILD_COMMIT` instead.

use std::process::Command;

include!("src/build_version.rs");

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=QED_BUILD_COMMIT_TIME");
    println!("cargo:rerun-if-env-changed=QED_BUILD_COMMIT");
    if let Some(dir) = git(&["rev-parse", "--git-dir"]) {
        println!("cargo:rerun-if-changed={dir}/HEAD");
        println!("cargo:rerun-if-changed={dir}/refs/heads");
    }
    let time = std::env::var("QED_BUILD_COMMIT_TIME")
        .ok()
        .or_else(|| git(&["log", "-1", "--format=%ct"]))
        .and_then(|t| t.parse::<i64>().ok());
    let sha = std::env::var("QED_BUILD_COMMIT")
        .ok()
        .map(|s| s.chars().take(7).collect::<String>())
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]));
    let version = match (time, sha) {
        (Some(t), Some(s)) => build_version(t, &s),
        _ => format!(
            "{}+unknown",
            std::env::var("CARGO_PKG_VERSION").unwrap_or_default()
        ),
    };
    println!("cargo:rustc-env=QED_VERSION={version}");
}
