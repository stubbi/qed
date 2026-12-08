//! Return paths accepted after following an account.

pub(super) fn allowed(path: &str, origin: &str) -> bool {
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('\\')
        || path.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return false;
    }
    let Ok(origin) = url::Url::parse(origin) else {
        return false;
    };
    origin
        .join(path)
        .is_ok_and(|target| target.origin() == origin.origin())
}

#[cfg(test)]
mod tests {
    use super::allowed;

    #[test]
    fn rejects_browser_normalized_network_paths() {
        for path in [
            "/\t/evil.example",
            "/\r/evil.example",
            "/\n/evil.example",
            "//evil.example",
            "/\\evil.example",
        ] {
            assert!(!allowed(path, "https://qedsquare.com"), "accepted {path:?}");
        }
    }

    #[test]
    fn rejects_controls_and_whitespace_anywhere() {
        for path in ["/home\0", "/home\u{7f}", "/home next", "/home\u{a0}next"] {
            assert!(!allowed(path, "https://qedsquare.com"), "accepted {path:?}");
        }
    }

    #[test]
    fn accepts_local_paths_with_queries_fragments_and_encoded_text() {
        for origin in ["https://qedsquare.com", "http://localhost:3000"] {
            for path in [
                "/",
                "/home",
                "/@leanprover-community",
                "/explore?q=Lean%20proof#results",
                "/%2F%2Fevil.example",
                "/home?q=%09",
            ] {
                assert!(allowed(path, origin), "rejected {path:?}");
            }
        }
    }

    #[test]
    fn rejects_non_paths_and_invalid_origin() {
        for path in [
            "",
            "home",
            "https://evil.example/home",
            "javascript:alert(1)",
        ] {
            assert!(!allowed(path, "https://qedsquare.com"));
        }
        assert!(!allowed("/home", "invalid origin"));
    }
}
