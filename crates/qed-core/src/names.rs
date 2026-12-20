//! Names that belong to QED pages. A handle lives at `/{handle}`, so a handle must never be the
//! first segment of a page of the site (ADR 0051).

/// Every first path segment the site serves or keeps for itself, sorted. The list only grows: a
/// name added later leaves the handles that already hold it at `/@name`.
pub const RESERVED: &[&str] = &[
    ".well-known",
    "about",
    "account",
    "admin",
    "api",
    "app",
    "auth",
    "badge",
    "billing",
    "blog",
    "careers",
    "certificates",
    "cli",
    "connect",
    "contact",
    "cookies",
    "d",
    "data",
    "docs",
    "doi",
    "explore",
    "f",
    "favicon.ico",
    "feed",
    "feed.xml",
    "follows",
    "healthz",
    "help",
    "home",
    "index",
    "index.md",
    "internal",
    "learn",
    "legal",
    "llms.txt",
    "log",
    "login",
    "logout",
    "mcp",
    "me",
    "metrics",
    "new",
    "notifications",
    "og",
    "opensearch.xml",
    "p",
    "press",
    "pricing",
    "privacy",
    "r",
    "robots.txt",
    "runs",
    "search",
    "security",
    "server.json",
    "settings",
    "signin",
    "signup",
    "site.webmanifest",
    "sitemap.xml",
    "sitemaps",
    "src",
    "static",
    "status",
    "support",
    "t",
    "terms",
    "toolchains",
    "v",
    "witness",
    "workspace",
];

/// Whether `name` is kept for a QED page. Letter case is ignored.
pub fn is_reserved(name: &str) -> bool {
    RESERVED.iter().any(|r| r.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_sorted_and_free_of_duplicates() {
        let mut sorted = RESERVED.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, RESERVED);
    }

    #[test]
    fn case_is_ignored() {
        assert!(is_reserved("Settings"));
        assert!(is_reserved("EXPLORE"));
        assert!(!is_reserved("leanprover-community"));
    }
}
