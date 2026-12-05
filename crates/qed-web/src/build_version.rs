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

/// The time in an image tag, `main-<UTC yyyymmddhhmmss>-<sha>`, as Unix seconds.
pub fn tag_unix_secs(tag: &str) -> Option<i64> {
    let t = tag.strip_prefix("main-")?.get(..14)?;
    if !t.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = |r: std::ops::Range<usize>| t[r].parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(4..6)?, n(6..8)?);
    let (hh, mm, ss) = (n(8..10)?, n(10..12)?, n(12..14)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 60 {
        return None;
    }
    Some(days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// A proleptic Gregorian date to days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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
    fn image_tags_give_the_build_time() {
        assert_eq!(
            tag_unix_secs("main-20261202153000-7d16c6d"),
            Some(1_796_225_400)
        );
        assert_eq!(tag_unix_secs("main-19700101000000-abc1234"), Some(0));
        assert_eq!(
            build_version(tag_unix_secs("main-20270101000500-c").unwrap_or(0), "c"),
            "2027.1.10005+c"
        );
        for bad in [
            "20261202153000-7d16c6d",
            "main-2026120215300-x",
            "main-20261302153000-x",
        ] {
            assert_eq!(tag_unix_secs(bad), None, "{bad}");
        }
        for days in [-1, 0, 59, 60, 365, 10_957, 20_789, 146_097] {
            let (y, m, d) = civil_from_days(days);
            assert_eq!(days_from_civil(y, m, d), days);
        }
    }

    #[test]
    fn the_server_json_version_is_this_build() {
        let v = crate::mcp::server_json("https://qedsquare.com");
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
