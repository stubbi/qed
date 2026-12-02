//! What the running binary was built from. The image build (`deploy/<image>/Dockerfile`, through
//! `scripts/build-image.sh`) sets `QED_COMMIT` and `QED_TAG` at compile time; any other build
//! reports itself as a development build. `GET /api/v1/version` serves [`BuildInfo::document`],
//! and the production check compares its `commit` with the commit of main's latest release
//! (`docs/deployment.md`).

use std::collections::BTreeMap;

use serde_json::{Value, json};

/// The build of one binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInfo {
    /// The crate version, the same for every crate of the workspace.
    pub version: &'static str,
    /// The full commit the image was built from.
    pub commit: Option<&'static str>,
    /// The image tag, `main-<UTC yyyymmddhhmmss>-<7-char commit>`.
    pub tag: Option<&'static str>,
}

impl BuildInfo {
    /// The build of this binary.
    pub const fn current() -> BuildInfo {
        BuildInfo {
            version: env!("CARGO_PKG_VERSION"),
            commit: option_env!("QED_COMMIT"),
            tag: option_env!("QED_TAG"),
        }
    }

    /// When the image was built, read from its tag, as RFC 3339 UTC.
    pub fn built_at(&self) -> Option<String> {
        let time = self.tag?.strip_prefix("main-")?.get(..14)?;
        if !time.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(format!(
            "{}-{}-{}T{}:{}:{}Z",
            &time[0..4],
            &time[4..6],
            &time[6..8],
            &time[8..10],
            &time[10..12],
            &time[12..14]
        ))
    }

    /// One line for `--version`.
    pub fn line(&self, binary: &str) -> String {
        match (self.commit, self.tag) {
            (Some(commit), Some(tag)) => format!("{binary} {} {commit} {tag}", self.version),
            _ => format!("{binary} {} development build", self.version),
        }
    }

    /// The body of `GET /api/v1/version`. `images` maps a role (`web`, `worker`, `verify`) to the
    /// image reference the deployment runs, as the deployment states it.
    pub fn document(&self, images: &BTreeMap<String, String>) -> Value {
        json!({
            "version": self.version,
            "commit": self.commit,
            "built_at": self.built_at(),
            "tag": self.tag,
            "images": images,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: BuildInfo = BuildInfo {
        version: "0.1.0",
        commit: Some("0123456789abcdef0123456789abcdef01234567"),
        tag: Some("main-20261202150405-0123456"),
    };

    #[test]
    fn built_at_comes_from_the_tag() {
        assert_eq!(RELEASE.built_at().as_deref(), Some("2026-12-02T15:04:05Z"));
    }

    #[test]
    fn a_development_build_has_no_commit_or_time() {
        let dev = BuildInfo {
            commit: None,
            tag: None,
            ..RELEASE
        };
        assert_eq!(dev.built_at(), None);
        assert_eq!(dev.line("qed-web"), "qed-web 0.1.0 development build");
        assert_eq!(dev.document(&BTreeMap::new())["commit"], Value::Null);
    }

    #[test]
    fn a_tag_of_another_shape_has_no_time() {
        for tag in [
            "latest",
            "main-2026120215040-0123456",
            "main-2026120215040x-0123456",
        ] {
            let other = BuildInfo {
                tag: Some(tag),
                ..RELEASE
            };
            assert_eq!(other.built_at(), None, "{tag}");
        }
    }

    #[test]
    fn the_version_line_names_commit_and_tag() {
        assert_eq!(
            RELEASE.line("qed-worker"),
            "qed-worker 0.1.0 0123456789abcdef0123456789abcdef01234567 main-20261202150405-0123456"
        );
    }

    #[test]
    fn the_document_has_the_fields_the_production_check_reads() {
        let images = BTreeMap::from([(
            "web".to_string(),
            "ghcr.io/stubbi/qed-web:main-20261202150405-0123456@sha256:00".to_string(),
        )]);
        assert_eq!(
            RELEASE.document(&images),
            json!({
                "version": "0.1.0",
                "commit": "0123456789abcdef0123456789abcdef01234567",
                "built_at": "2026-12-02T15:04:05Z",
                "tag": "main-20261202150405-0123456",
                "images": {"web": "ghcr.io/stubbi/qed-web:main-20261202150405-0123456@sha256:00"},
            })
        );
    }
}
