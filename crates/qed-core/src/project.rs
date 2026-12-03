//! Which project a repository's theorems belong to, and the name its pages have.
//!
//! A project's identity is its repository: the host, the owner and the repository's path there.
//! Names are scoped by the owner, as on the git hosts themselves, so nobody can take a name outside
//! their own namespace (`docs/decisions/0004-project-names.md`):
//!
//! | Repository | Key | Slug |
//! | --- | --- | --- |
//! | `https://github.com/Owner/Repo.git` | `github.com/owner/repo` | `owner.repo` |
//! | `https://gitlab.com/group/sub/repo` | `gitlab.com/group/sub/repo` | `gitlab-group-sub-repo-` + 12 hex |
//!
//! GitHub owners cannot contain a dot, so `owner.repo` names exactly one repository. Every other
//! form ends in the first 12 hex digits of the SHA-256 of the key. Names the operator registers
//! (`mathlib`) have neither a dot nor that ending, so a repository can never derive one.

use crate::sha256_hex;

/// Hosts where owner and repository names ignore case: `Owner/Repo` and `owner/repo` are one
/// repository, so they are one project.
const CASE_INSENSITIVE_HOSTS: &[&str] =
    &["github.com", "gitlab.com", "codeberg.org", "bitbucket.org"];

/// Longest slug a repository derives; longer ones are cut and keep their hash.
const MAX_SLUG: usize = 100;

/// A repository, as QED identifies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoId {
    /// `github.com/owner/repo`; `file:` and the absolute path for a repository on the worker's
    /// own machine (local runs).
    key: String,
    slug: String,
    name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct NotARepository(String);

impl RepoId {
    /// A repository from its https URL: `https://host/owner/repo`, optionally ending in `.git` or
    /// `/`. No user name, password, port, query or fragment; at least an owner and a repository.
    pub fn parse(url: &str) -> Result<RepoId, NotARepository> {
        let bad = |why: &str| NotARepository(format!("{url:?} is not a repository URL: {why}"));
        let rest = url
            .strip_prefix("https://")
            .ok_or_else(|| bad("it must start with https://"))?;
        if rest.contains(['?', '#', '@', '\\']) || rest.chars().any(char::is_whitespace) {
            return Err(bad(
                "it must not have a user, a query, a fragment or white space",
            ));
        }
        let (host, path) = rest
            .split_once('/')
            .ok_or_else(|| bad("it names no repository"))?;
        let host = host.to_ascii_lowercase();
        let host_ok = !host.is_empty()
            && host.split('.').count() >= 2
            && host.split('.').all(|l| {
                !l.is_empty()
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            });
        if !host_ok {
            return Err(bad("the host is not a domain name (a port is not allowed)"));
        }
        let path = path.trim_end_matches('/');
        let path = path.strip_suffix(".git").unwrap_or(path);
        let parts: Vec<&str> = path.split('/').collect();
        if parts.len() < 2
            || parts.iter().any(|p| {
                p.is_empty()
                    || *p == "."
                    || *p == ".."
                    || !p.bytes().all(|b| {
                        b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~')
                    })
            })
        {
            return Err(bad(
                "it must name an owner and a repository with letters, digits, '-', '_', '.' or '~'",
            ));
        }
        let fold = CASE_INSENSITIVE_HOSTS.contains(&host.as_str());
        let parts: Vec<String> = parts
            .iter()
            .map(|p| {
                if fold {
                    p.to_ascii_lowercase()
                } else {
                    p.to_string()
                }
            })
            .collect();
        let key = format!("{host}/{}", parts.join("/"));
        let github_owner = |o: &str| {
            o.len() <= 39
                && !o.starts_with('-')
                && !o.ends_with('-')
                && !o.contains("--")
                && o.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        let github_repo = |r: &str| {
            r.len() <= 100
                && r.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
                })
        };
        let slug = if host == "github.com"
            && parts.len() == 2
            && github_owner(&parts[0])
            && github_repo(&parts[1])
        {
            format!("{}.{}", parts[0], parts[1])
        } else {
            let label = host
                .trim_start_matches("www.")
                .split('.')
                .next()
                .unwrap_or("git");
            hashed_slug(&format!("{label}-{}", parts.join("-")), &key)
        };
        Ok(RepoId {
            name: parts.join("/"),
            key,
            slug,
        })
    }

    /// A repository on the worker's own machine, for local runs.
    pub fn local(path: &std::path::Path) -> Result<RepoId, NotARepository> {
        let p = path
            .to_str()
            .filter(|p| path.is_absolute() && !p.chars().any(char::is_whitespace))
            .ok_or_else(|| {
                NotARepository(format!(
                    "{} is not an absolute path without white space",
                    path.display()
                ))
            })?;
        let p = p.trim_end_matches('/');
        let last = p.rsplit('/').next().unwrap_or("repository");
        let key = format!("file:{p}");
        Ok(RepoId {
            slug: hashed_slug(&format!("local-{last}"), &key),
            name: last.to_string(),
            key,
        })
    }

    /// What identifies the project (`projects.repo_key`).
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The name of its pages, `/p/{slug}`, when no other project has it.
    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// The slug to take when another project holds [`RepoId::slug`]: the same, with more of the
    /// key's hash.
    pub fn longer_slug(&self) -> String {
        let h = sha256_hex(self.key.as_bytes());
        format!("{}-{}", self.slug, &h[12..24])
    }

    /// `owner/repo`, as the hosts show it.
    pub fn display_name(&self) -> &str {
        &self.name
    }
}

/// The project a discovery's candidates are listed under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectClaim {
    /// A repository's own project: found by the repository's key, and named from it when new.
    Repository { repo: RepoId, url: String },
    /// A project the operator names, such as a library's release tags or a catalogue, with the
    /// repository it is made from.
    Registered {
        slug: String,
        name: String,
        repo: Option<(RepoId, String)>,
    },
}

impl ProjectClaim {
    /// The project of the repository at `url` (https).
    pub fn repository(url: &str) -> Result<ProjectClaim, NotARepository> {
        Ok(ProjectClaim::Repository {
            repo: RepoId::parse(url)?,
            url: url.to_string(),
        })
    }

    /// The project of a repository on the worker's own machine (local runs).
    pub fn local(path: &std::path::Path) -> Result<ProjectClaim, NotARepository> {
        Ok(ProjectClaim::Repository {
            repo: RepoId::local(path)?,
            url: path.display().to_string(),
        })
    }

    /// A project the operator names `slug`, made from the repository at `url` (https, or an
    /// absolute path for local runs).
    pub fn registered(
        slug: &str,
        name: &str,
        url: Option<&str>,
    ) -> Result<ProjectClaim, NotARepository> {
        if !is_registered_slug(slug) {
            return Err(NotARepository(format!(
                "{slug:?} cannot be a registered project name: use a-z, 0-9 and '-', no dot, and no \
                 ending of '-' and 12 hex digits, which repositories' own projects use"
            )));
        }
        let repo = match url {
            Some(u) if u.starts_with('/') => Some((RepoId::local(std::path::Path::new(u))?, u)),
            Some(u) => Some((RepoId::parse(u)?, u)),
            None => None,
        };
        Ok(ProjectClaim::Registered {
            slug: slug.to_string(),
            name: name.to_string(),
            repo: repo.map(|(r, u)| (r, u.to_string())),
        })
    }

    /// The repository's key, when the project has a repository.
    pub fn key(&self) -> Option<&str> {
        match self {
            ProjectClaim::Repository { repo, .. } => Some(repo.key()),
            ProjectClaim::Registered { repo, .. } => repo.as_ref().map(|(r, _)| r.key()),
        }
    }
}

/// `text` in `[a-z0-9-]`, cut to fit, then `-` and the first 12 hex digits of the key's SHA-256.
fn hashed_slug(text: &str, key: &str) -> String {
    let mut s = String::new();
    for c in text.chars() {
        let c = c.to_ascii_lowercase();
        let c = if c.is_ascii_alphanumeric() { c } else { '-' };
        if !(c == '-' && (s.is_empty() || s.ends_with('-'))) {
            s.push(c);
        }
    }
    let mut s = s.trim_end_matches('-').to_string();
    s.truncate(MAX_SLUG - 13);
    let s = s.trim_end_matches('-');
    let h = sha256_hex(key.as_bytes());
    if s.is_empty() {
        format!("repository-{}", &h[..12])
    } else {
        format!("{s}-{}", &h[..12])
    }
}

/// Whether `slug` may be a name the operator registers: `[a-z0-9-]`, starting and ending with a
/// letter or digit, and not ending in `-` and 12 hex digits, the form repositories derive.
pub fn is_registered_slug(slug: &str) -> bool {
    let ok_chars = !slug.is_empty()
        && slug.len() <= MAX_SLUG
        && slug
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !slug.starts_with('-')
        && !slug.ends_with('-');
    let derived_ending = slug.len() > 13
        && slug.as_bytes()[slug.len() - 13] == b'-'
        && slug[slug.len() - 12..]
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    ok_chars && !derived_ending
}

/// Longest Lake package name QED records.
pub const MAX_LAKE_PACKAGE: usize = 100;

/// Whether `name` is a Lake package name QED records and shows: one name part of ASCII letters,
/// digits, `_`, `-`, `'`, `!` and `?`, at most [`MAX_LAKE_PACKAGE`] characters, not only digits.
/// ASCII keeps combining marks and right-to-left letters, which change how text around them looks,
/// out of every place the name is shown. A name may not start with `?`: Lake writes such a name
/// into `lake-manifest.json` without `«»` (Lean's `Name.toString` takes it for pseudo-syntax) and
/// then cannot read its own manifest back, so no project can depend on it. Nor may it be `_hyg`:
/// Lean reads a name whose last part is `_hyg` as one with macro scopes (`Name.hasMacroScopes`), and
/// a lakefile.lean that requires it stops with an internal error, bare or in `«»`.
///
/// Such a name means the same simple Lean name in every form a reader writes it: `name = "…"` in
/// lakefile.toml (Lake reads it with `stringToLegalOrSimpleName`, and without a dot or `«` the
/// string is never split or unescaped; only a string of digits would read as a number), and
/// `require …` in lakefile.lean, bare or in `«»`. The engine checks it when it reads a lakefile; the
/// site checks it again before it writes a `require` entry.
pub fn lake_package_ok(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= MAX_LAKE_PACKAGE
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '\'' | '!' | '?'))
        && !name.bytes().all(|b| b.is_ascii_digit())
        && !name.starts_with('?')
        && name != "_hyg"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lake_package_names_are_one_plain_part() {
        for ok in [
            "mathlib",
            "Qq",
            "lean4-example",
            "my_pkg",
            "foo'",
            "PhysLean",
            "4ever",
            "foo!",
            "x?",
            "_x",
            "_inaccessible",
            "_hyg2",
        ] {
            assert!(lake_package_ok(ok), "{ok}");
        }
        for bad in [
            "",
            "123",
            "a.b",
            "«mathlib»",
            "my pkg",
            "a\"b",
            "a\\b",
            "line\nbreak",
            "x»",
            "$(touch pwned)",
            "théorèmes",
            "a\u{345}\u{345}",
            "a\u{5b0}",
            "\u{5d0}\u{5d1}",
            "a\u{202e}b",
            "?",
            "?x",
            "_hyg",
            &"a".repeat(MAX_LAKE_PACKAGE + 1),
        ] {
            assert!(!lake_package_ok(bad), "{bad:?}");
        }
        assert!(lake_package_ok(&"a".repeat(MAX_LAKE_PACKAGE)));
    }

    fn id(url: &str) -> RepoId {
        RepoId::parse(url).unwrap_or_else(|e| panic!("{e}"))
    }

    #[test]
    fn a_github_repository_is_named_by_its_owner_and_name() {
        let r = id("https://github.com/leanprover-community/mathlib4");
        assert_eq!(r.key(), "github.com/leanprover-community/mathlib4");
        assert_eq!(r.slug(), "leanprover-community.mathlib4");
        assert_eq!(r.display_name(), "leanprover-community/mathlib4");
        for same in [
            "https://github.com/LeanProver-Community/Mathlib4",
            "https://github.com/leanprover-community/mathlib4.git",
            "https://github.com/leanprover-community/mathlib4/",
            "https://GitHub.com/leanprover-community/mathlib4.git/",
        ] {
            assert_eq!(id(same), r, "{same}");
        }
    }

    #[test]
    fn nobody_else_can_derive_a_projects_name() {
        // The last segment alone named both of these `mathlib` before.
        let real = id("https://github.com/leanprover-community/mathlib4");
        let other = id("https://github.com/anyone/mathlib");
        assert_ne!(other.slug(), "mathlib");
        assert_eq!(other.slug(), "anyone.mathlib");
        // Joining owner and repository with `-` named both of these alike.
        let a = id("https://github.com/leanprover/community-mathlib4");
        assert_ne!(a.slug(), real.slug());
        assert_ne!(a.key(), real.key());
        // A registered name has no dot and no hash ending, so no repository derives it.
        for url in [
            "https://github.com/x/mathlib",
            "https://gitlab.com/mathlib/mathlib",
            "https://codeberg.org/a/b",
            "https://git.example.org/Mathlib/Mathlib",
        ] {
            let r = id(url);
            assert!(!is_registered_slug(r.slug()), "{url}: {}", r.slug());
            assert!(!is_registered_slug(&r.longer_slug()), "{url}");
        }
        assert!(is_registered_slug("mathlib"));
        assert!(is_registered_slug("catalogue-a"));
        assert!(!is_registered_slug("x-0123456789ab"));
        assert!(!is_registered_slug("Mathlib"));
        assert!(!is_registered_slug("a.b"));
    }

    #[test]
    fn other_hosts_and_paths_carry_the_hash_of_their_key() {
        let g = id("https://gitlab.com/Group/Sub/Repo");
        assert_eq!(g.key(), "gitlab.com/group/sub/repo");
        assert_eq!(g.display_name(), "group/sub/repo");
        let h = sha256_hex(b"gitlab.com/group/sub/repo");
        assert_eq!(g.slug(), format!("gitlab-group-sub-repo-{}", &h[..12]));
        // A host QED does not know keeps the case of the path: it may tell Foo from foo.
        let a = id("https://git.example.org/Foo/bar");
        let b = id("https://git.example.org/foo/bar");
        assert_ne!(a.key(), b.key());
        assert_ne!(a.slug(), b.slug());
        // A GitHub owner outside GitHub's rules cannot use the short form.
        assert!(
            id("https://github.com/a--b/c")
                .slug()
                .starts_with("github-a-b-c-")
        );
        assert!(
            id("https://github.com/o/r~x")
                .slug()
                .starts_with("github-o-r-x-")
        );
        let long = id(&format!("https://gitlab.com/o/{}", "r".repeat(300)));
        assert!(long.slug().len() <= MAX_SLUG);
        assert!(
            long.longer_slug()
                .ends_with(&sha256_hex(long.key().as_bytes())[12..24])
        );
    }

    #[test]
    fn what_is_not_a_repository_is_refused() {
        for url in [
            "http://github.com/o/r",
            "https://github.com/o",
            "https://github.com/",
            "https://user@github.com/o/r",
            "https://github.com:443/o/r",
            "https://github.com/o/r?x=1",
            "https://github.com/o/r#x",
            "https://github.com/o/../r",
            "https://github.com/o//r",
            "https://github.com/o/r b",
            "https://localhost/o/r",
            "https://github.com/o/r%2f",
            "file:///etc/passwd",
        ] {
            assert!(RepoId::parse(url).is_err(), "{url}");
        }
    }

    #[test]
    fn a_local_repository_is_keyed_by_its_path() {
        let r = RepoId::local(std::path::Path::new("/home/x/demo/")).unwrap();
        assert_eq!(r.key(), "file:/home/x/demo");
        assert!(r.slug().starts_with("local-demo-"));
        assert!(RepoId::local(std::path::Path::new("demo")).is_err());
    }
}
