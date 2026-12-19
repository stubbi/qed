//! The page paths of projects, theorems and runs, built from a project's address.
//!
//! A project's address (`projects.address`) is set by the database when the project is written
//! (`migrations/0447_project_addresses.sql`): `owner/repo` for a GitHub repository,
//! `owner/repo/dir` for a Lake project in one of its directories, `handle/project` for a QED
//! project, `src/host/path` for other hosts and `p/slug` for the rest. Every path the site
//! links to is built here, so that the address has one encoding.

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use uuid::Uuid;

/// Characters kept as they are in a path segment. Everything else, `'` and non-ASCII included,
/// is percent-encoded, so a Lean name is always one unambiguous segment.
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');

/// First segments of addresses that QED itself gives: the fallback `p/{slug}` and other hosts'
/// `src/{host}/…`. No owner address starts with them (the migration sees to that), so they are
/// written without the `@` that other reserved names get.
const OWN_PREFIXES: &[&str] = &["p", "src"];

/// Percent-encode one path segment.
pub fn seg(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

/// The path of a project's page: `/` and its address, each segment encoded. A first segment that
/// is a reserved name is written `@{name}` (ADR 0051), except `p` and `src`, which only QED's own
/// addresses start with and which are written as they are. [`address_of_path`] reads it back.
pub fn project_path(address: &str) -> String {
    let mut path = String::with_capacity(address.len() + 2);
    for (i, part) in address.split('/').enumerate() {
        path.push('/');
        if i == 0 && crate::names::is_reserved(part) && !OWN_PREFIXES.contains(&part) {
            path.push('@');
        }
        path.push_str(&seg(part));
    }
    path
}

/// The first segment of an address, from the first (decoded) segment of a path that
/// [`project_path`] wrote; the inverse of its `@` rule. `None` when the segment cannot start a
/// project's path: a reserved name without `@` (other than `p` and `src`) is one of the site's
/// own routes, and `@` before a name that is not reserved, or before `p` or `src`, is never
/// written.
pub fn address_of_path(first_segment: &str) -> Option<&str> {
    let own = |s: &str| OWN_PREFIXES.contains(&s);
    match first_segment.strip_prefix('@') {
        Some(name) if crate::names::is_reserved(name) && !own(name) => Some(name),
        Some(_) => None,
        None if crate::names::is_reserved(first_segment) && !own(first_segment) => None,
        None => Some(first_segment),
    }
}

/// The path of the page of theorem `name` in the project at `address`.
pub fn theorem_path(address: &str, name: &str) -> String {
    format!("{}/{}", project_path(address), seg(name))
}

/// The fewest hex digits a run address has.
pub const RUN_DIGITS: usize = 8;

/// The path of a run's page: `/runs/` and the first 8 hex digits of its id. Two runs may share
/// them; that address then lists both ([`run_path_among`]).
pub fn run_path(id: Uuid) -> String {
    run_path_among(id, &[])
}

/// The path of run `id` among `alike`, the runs whose ids start with the same 8 hex digits: the
/// shortest prefix of at least 8 digits that none of the others starts with.
pub fn run_path_among(id: Uuid, alike: &[Uuid]) -> String {
    let hex = id.simple().to_string();
    let digits = alike
        .iter()
        .filter(|other| **other != id)
        .map(|other| {
            let shared = hex
                .bytes()
                .zip(other.simple().to_string().bytes())
                .take_while(|(a, b)| a == b)
                .count();
            shared + 1
        })
        .fold(RUN_DIGITS, usize::max)
        .min(hex.len());
    format!("/runs/{}", &hex[..digits])
}

/// The hex digits a run address names, in lower case: 8 to 32 of them, or a whole id with its
/// hyphens. `None` for anything else.
pub fn run_prefix(s: &str) -> Option<String> {
    let hex = match Uuid::parse_str(s) {
        Ok(id) if s.len() == 36 => id.simple().to_string(),
        _ => s.to_ascii_lowercase(),
    };
    ((RUN_DIGITS..=32).contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some(hex)
}

/// The path of the list of a project's runs.
pub fn project_runs_path(address: &str) -> String {
    format!("{}/-/runs", project_path(address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_path_is_its_address() {
        assert_eq!(project_path("stubbi/qed-examples"), "/stubbi/qed-examples");
        assert_eq!(
            project_path("stubbi/qed-examples/registry-final"),
            "/stubbi/qed-examples/registry-final"
        );
    }

    #[test]
    fn a_reserved_owner_is_written_with_an_at() {
        assert_eq!(project_path("explore/x"), "/@explore/x");
        assert_eq!(project_path("Settings/x"), "/@Settings/x");
        assert_eq!(project_path("runs/x"), "/@runs/x");
    }

    #[test]
    fn qeds_own_prefixes_stay_as_they_are() {
        assert_eq!(project_path("p/mathlib"), "/p/mathlib");
        assert_eq!(
            project_path("src/gitlab.com/group/repo"),
            "/src/gitlab.com/group/repo"
        );
    }

    /// `address_of_path` undoes the `@` of `project_path` and rejects what it never writes.
    #[test]
    fn a_first_segment_reads_back_to_its_address() {
        for address in ["stubbi/x", "explore/x", "runs/x", "p/x", "src/gitlab.com/x"] {
            let path = project_path(address);
            let first = path[1..].split('/').next().unwrap();
            let owner = address.split('/').next().unwrap();
            assert_eq!(address_of_path(first), Some(owner), "{path}");
        }
        assert_eq!(address_of_path("explore"), None);
        assert_eq!(address_of_path("@stubbi"), None);
        assert_eq!(address_of_path("@p"), None);
        assert_eq!(address_of_path("@src"), None);
    }

    #[test]
    fn segments_are_encoded() {
        assert_eq!(project_path("p/~stubbi.demo"), "/p/~stubbi.demo");
        assert_eq!(project_path("a b/c"), "/a%20b/c");
    }

    #[test]
    fn a_theorem_path_adds_the_name() {
        assert_eq!(
            theorem_path("stubbi/qed-examples/registry-final", "total_swap_shift"),
            "/stubbi/qed-examples/registry-final/total_swap_shift"
        );
        assert_eq!(
            theorem_path("leanprover-community/mathlib4", "Nat.Prime.two_le"),
            "/leanprover-community/mathlib4/Nat.Prime.two_le"
        );
    }

    /// Names are encoded as `/t/` addresses encode them: one segment, dots kept, the rest escaped.
    #[test]
    fn a_theorem_name_is_one_encoded_segment() {
        assert_eq!(
            theorem_path("a/b", "foo bar«x/y»'"),
            "/a/b/foo%20bar%C2%ABx%2Fy%C2%BB%27"
        );
        assert_eq!(seg("«x»"), "%C2%ABx%C2%BB");
    }

    #[test]
    fn a_run_path_uses_eight_hex_digits() {
        let id = Uuid::parse_str("d88c56c2-2f6f-4bf8-a475-a901e8673f15").unwrap();
        assert_eq!(run_path(id), "/runs/d88c56c2");
    }

    #[test]
    fn a_run_path_grows_until_it_is_unique() {
        let id = Uuid::parse_str("d88c56c2-2f6f-4bf8-a475-a901e8673f15").unwrap();
        let near = Uuid::parse_str("d88c56c2-0000-4000-8000-000000000001").unwrap();
        let nearer = Uuid::parse_str("d88c56c2-2f60-4000-8000-000000000001").unwrap();
        assert_eq!(run_path_among(id, &[id]), "/runs/d88c56c2");
        assert_eq!(run_path_among(id, &[id, near]), "/runs/d88c56c22");
        assert_eq!(run_path_among(near, &[id, near]), "/runs/d88c56c20");
        assert_eq!(run_path_among(id, &[near, nearer]), "/runs/d88c56c22f6f");
    }

    #[test]
    fn a_run_prefix_is_eight_to_thirty_two_hex_digits() {
        assert_eq!(run_prefix("D88C56C2").as_deref(), Some("d88c56c2"));
        assert_eq!(
            run_prefix("d88c56c2-2f6f-4bf8-a475-a901e8673f15").as_deref(),
            Some("d88c56c22f6f4bf8a475a901e8673f15")
        );
        assert_eq!(run_prefix("d88c56c"), None);
        assert_eq!(run_prefix("d88c56c2-2f6f"), None);
        assert_eq!(run_prefix("zzzzzzzz"), None);
        assert_eq!(run_prefix(&"a".repeat(33)), None);
    }

    #[test]
    fn a_project_runs_path_is_under_the_dash() {
        assert_eq!(project_runs_path("stubbi/qed"), "/stubbi/qed/-/runs");
        assert_eq!(project_runs_path("explore/x"), "/@explore/x/-/runs");
    }
}
