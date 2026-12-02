// Shared by build.rs and the crate (`include!`), so the version format has unit tests.

/// The version of a build from its commit: `YYYY.M.DHHMM+sha`, from the commit time in UTC.
/// It is valid semver, it grows with every commit time down to the minute, and the same commit
/// always gives the same version. The MCP Registry refuses to publish one version twice.
pub fn build_version(commit_unix_secs: i64, short_sha: &str) -> String {
    let days = commit_unix_secs.div_euclid(86_400);
    let secs = commit_unix_secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let patch = d * 10_000 + (secs / 3600) * 100 + (secs % 3600) / 60;
    format!("{y}.{m}.{patch}+{short_sha}")
}

/// Days since 1970-01-01 to a proleptic Gregorian date (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_follow_commit_time() {
        // 2026-12-02 15:30:00 UTC
        assert_eq!(
            build_version(1_796_225_400, "7d16c6d"),
            "2026.12.21530+7d16c6d"
        );
        assert_eq!(build_version(0, "abc1234"), "1970.1.10000+abc1234");
        let earlier = build_version(1_796_225_400, "a");
        let later = build_version(1_796_225_460, "b");
        assert_ne!(earlier, later, "a minute later is a new version");
        // 2027-01-01 00:05 UTC: the year moves into the major part.
        assert_eq!(build_version(1_798_761_900, "c"), "2027.1.10005+c");
    }

    #[test]
    fn the_server_json_version_is_this_build() {
        let v = crate::mcp::server_json("https://qed.so");
        assert_eq!(v["version"], crate::VERSION);
        assert_ne!(crate::VERSION, env!("CARGO_PKG_VERSION"));
        let core = crate::VERSION.split('+').next().unwrap_or("");
        let parts: Vec<&str> = core.split('.').collect();
        assert_eq!(parts.len(), 3, "{core}");
        assert!(
            parts
                .iter()
                .all(|p| p.parse::<u64>().is_ok() && !(p.len() > 1 && p.starts_with('0'))),
            "{core} is not semver"
        );
    }
}
