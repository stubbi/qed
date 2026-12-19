//! `/{handle}`: the page of an account, or of a GitHub owner whose repositories QED verified,
//! unclaimed until someone signs in as that owner. A side column says who it is; the main column
//! has tabs at `?tab=`: the overview, results, projects and certificates, and the lists of
//! followers and follows. `cite.bib`, `cite.json` and `feed.xml` under the profile's address give
//! its citation and its newest results.

mod cite;
pub(crate) mod overview;
mod tabs;

use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::avatars::AvatarOwner;
use qed_core::db::profiles::Fields;
use qed_core::db::signin;
use qed_core::read::owners;
use qed_core::read::registry::Project;
use serde::Deserialize;
use uuid::Uuid;

use super::{Meta, PageError, PageResult};
use crate::state::{AppState, Shared};
use crate::util;

#[derive(Deserialize, Default)]
pub struct ProfileQuery {
    /// Where a list starts: the cursor of the previous page's last entry.
    pub after: Option<String>,
    /// The tab: `results`, `projects`, `certificates`, `followers` or `following`.
    pub tab: Option<String>,
}

/// Who stands behind the page.
pub enum Standing {
    /// A GitHub owner nobody has claimed.
    Unclaimed,
    /// A GitHub owner claimed by the account with this handle.
    ClaimedBy(String),
    /// A QED account.
    Account,
}

/// The pages under a profile: the tabs, at `?tab={name}`, and the files, at `/{file}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sub {
    Overview,
    Results,
    Projects,
    Certificates,
    Followers,
    Following,
    CiteBib,
    CiteJson,
    Feed,
}

impl Sub {
    /// The tabs and files by name. A tab's name is its `?tab=` value and was the last segment of
    /// its old address `/{handle}/{tab}`; a file's is the last segment of its address.
    const NAMES: [(&'static str, Sub); 8] = [
        ("results", Sub::Results),
        ("projects", Sub::Projects),
        ("certificates", Sub::Certificates),
        ("followers", Sub::Followers),
        ("following", Sub::Following),
        ("cite.bib", Sub::CiteBib),
        ("cite.json", Sub::CiteJson),
        ("feed.xml", Sub::Feed),
    ];

    /// The tab or file with this name.
    fn parse(name: &str) -> Option<Sub> {
        Self::NAMES
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, sub)| *sub)
    }

    /// The tab a `?tab=` value names; files are not tabs.
    pub fn tab(name: &str) -> Option<Sub> {
        Self::parse(name).filter(|s| s.is_tab())
    }

    /// The file a last segment names: `cite.bib`, `cite.json` or `feed.xml`.
    pub fn file(name: &str) -> Option<Sub> {
        Self::parse(name).filter(|s| !s.is_tab())
    }

    fn is_tab(self) -> bool {
        !matches!(
            self,
            Sub::Overview | Sub::CiteBib | Sub::CiteJson | Sub::Feed
        )
    }

    fn name(self) -> &'static str {
        Self::NAMES
            .iter()
            .find(|(_, sub)| *sub == self)
            .map_or("", |(n, _)| *n)
    }

    /// The address of this page under the profile page `page`.
    pub fn path(self, page: &str) -> String {
        match self {
            Sub::Overview => page.to_string(),
            s if s.is_tab() => format!("{page}?tab={}", s.name()),
            s => format!("{page}/{}", s.name()),
        }
    }
}

/// Who a profile is about.
pub(crate) struct Who {
    /// The name in the address: an account's handle, or an owner's login as GitHub writes it.
    pub login: String,
    /// `owners::page(login)`.
    pub page: String,
    pub account: Option<signin::Profile>,
    pub standing: Standing,
    /// The GitHub owners whose repositories the profile lists, in lower case.
    pub logins: Vec<String>,
    /// The account whose own published projects the profile lists.
    pub native: Option<Uuid>,
    /// The account's fields; empty for an owner.
    pub fields: Fields,
    /// The account behind the page for follows: the account, or the one that claimed the owner.
    pub identity: Option<Uuid>,
    pub summary: owners::Summary,
    pub projects: Vec<Project>,
}

impl Who {
    /// The name people read: the account's name, or the owner's login.
    pub fn name(&self) -> String {
        match &self.account {
            Some(a) if !a.name.trim().is_empty() => a.name.clone(),
            _ => self.login.clone(),
        }
    }

    pub fn results(&self) -> i64 {
        self.summary.verified + self.summary.conditional
    }

    /// Whose picture the page shows.
    pub(crate) fn avatar_owner(&self) -> AvatarOwner {
        match &self.account {
            Some(a) => AvatarOwner::Identity(a.id),
            None => AvatarOwner::GitHub(self.login.to_ascii_lowercase()),
        }
    }
}

/// An account that signed in as the GitHub account `login` before QED listed its repositories
/// holds no claim to them. When it does now, ask GitHub by account ID whether `login` still
/// belongs to that account, and record the claim the sign-in would have recorded (ADR 0013). At
/// most once an hour per login.
async fn claim_on_sight(st: &AppState, login: &str) {
    let Some(gh) = &st.github else {
        return;
    };
    if !owners::valid_login(login) || !matches!(signin::claimed_by(&st.db, login).await, Ok(None)) {
        return;
    }
    let Ok(Some((id, subject))) = signin::github_holder(&st.db, login).await else {
        return;
    };
    let listed = owners::projects(&st.db, login)
        .await
        .is_ok_and(|ps| ps.iter().any(|p| p.theorems > 0));
    if !listed || !st.claim_check_due(login) {
        return;
    }
    match gh.account_id(login).await {
        Ok(Some(n)) if n.to_string() == subject => {
            if let Err(e) = signin::claim(&st.db, id, login, &subject).await {
                tracing::warn!(error = %e, login, "could not record a claim");
            }
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, login, "GitHub did not say who has a login"),
    }
}

/// `/{name}`, `/{name}?tab={tab}` and `/{name}/{file}`. `root` is whether the request came to
/// `/{name}` rather than `/@{name}`. An unknown name at the root is usually a mistyped page of the
/// site, so it gets the site's own 404.
pub async fn get(
    st: Shared,
    handle: &str,
    root: bool,
    sub: Sub,
    q: ProfileQuery,
    headers: &HeaderMap,
) -> Response {
    let path = sub.path(&format!("/{}", util::seg(handle)));
    match inner(&st, handle, root, sub, &q, headers).await {
        Ok(r) => r,
        Err(e) => e.render(&st, &path),
    }
}

async fn inner(
    st: &Shared,
    handle: &str,
    root: bool,
    sub: Sub,
    q: &ProfileQuery,
    headers: &HeaderMap,
) -> PageResult {
    let (handle, md_path) = match handle.strip_suffix(".md") {
        Some(h) if sub == Sub::Overview => (h, true),
        _ => (handle, false),
    };
    let as_md = sub == Sub::Overview && (md_path || super::wants_markdown(headers));
    let who = match resolve(st, handle, root).await? {
        Ok(who) => who,
        Err(login) => {
            // One address per page: the login in lower case.
            let mut at = owners::page(&login);
            if md_path {
                at.push_str(".md");
            }
            let mut to = sub.path(&at);
            if let Some(a) = &q.after {
                to = util::with_query(&to, "after", a);
            }
            return Ok(Redirect::permanent(&to).into_response());
        }
    };
    // Later pages of the newest results were at the profile's own address.
    if sub == Sub::Overview
        && !as_md
        && let Some(a) = &q.after
    {
        let to = util::with_query(&Sub::Results.path(&who.page), "after", a);
        return Ok(Redirect::permanent(&to).into_response());
    }
    if who.account.is_none() {
        // An owner's picture is GitHub's: fetch it in the background when none is stored or the
        // stored one is old. The page shows initials until then.
        crate::avatar::refresh_github(st.clone(), who.avatar_owner(), None);
    }
    match sub {
        Sub::Overview if as_md => overview::markdown(st, &who).await,
        Sub::Overview => overview::page(st, &who, headers).await,
        Sub::CiteBib => Ok(cite::bibtex(st, &who)),
        Sub::CiteJson => Ok(cite::csl(st, &who)),
        Sub::Feed => cite::feed(st, &who).await,
        _ => tabs::page(st, &who, sub, q, headers).await,
    }
}

/// The profile `handle` names, or, when the page has another address, the login to redirect to.
pub(crate) async fn resolve(
    st: &Shared,
    handle: &str,
    root: bool,
) -> Result<Result<Who, String>, PageError> {
    let missing = || {
        if root {
            return PageError::not_found(
                "There is no page at this address",
                "Check the address for a typing mistake, or start from search.",
            );
        }
        PageError::not_found(
            format!("QED has no owner called @{handle}"),
            "An owner's page appears once QED has verified a theorem from one of its GitHub repositories.",
        )
    };
    if !owners::valid_login(handle) {
        return Err(missing());
    }
    let listed = |ps: Vec<Project>| ps.iter().any(|p| p.theorems > 0);
    // A probe such as `/wp-admin` ends here, before the claim check and the page's queries.
    if root
        && signin::profile(&st.db, handle).await?.is_none()
        && !listed(owners::projects(&st.db, handle).await?)
    {
        return Err(missing());
    }
    claim_on_sight(st, handle).await;
    let mut account = signin::profile(&st.db, handle).await?;
    if let Some(g) = account
        .as_ref()
        .and_then(|a| a.github.clone())
        .filter(|g| !g.eq_ignore_ascii_case(handle))
    {
        claim_on_sight(st, &g).await;
        account = signin::profile(&st.db, handle).await?;
    }
    // GitHub's ownership of a repository is evidence; a handle is a name someone chose. When a
    // GitHub account took a handle's name later and QED lists its work, the page is that owner's.
    if let Some(a) = &account {
        let own = a
            .github
            .as_deref()
            .is_some_and(|g| g.eq_ignore_ascii_case(handle))
            || a.claims.iter().any(|c| c.eq_ignore_ascii_case(handle));
        if !own && listed(owners::projects(&st.db, handle).await?) {
            account = None;
        }
    }
    let (logins, native) = match &account {
        // An account shows the GitHub owners it claimed and the projects it published itself.
        Some(a) => (a.claims.clone(), Some(a.id)),
        None => (vec![handle.to_ascii_lowercase()], None),
    };
    let projects = owners::projects_of(&st.db, &logins, native).await?;
    let (login, standing) = match &account {
        Some(a) => (a.handle.clone(), Standing::Account),
        None => {
            let Some(login) = projects
                .iter()
                .find_map(|p| p.repo_url.as_deref().and_then(owners::github_owner))
                .map(str::to_string)
            else {
                return Err(missing());
            };
            let standing = match signin::claimed_by(&st.db, &login).await? {
                Some(h) => Standing::ClaimedBy(h),
                None => Standing::Unclaimed,
            };
            (login, standing)
        }
    };
    if login.to_ascii_lowercase() != handle {
        return Ok(Err(login));
    }
    let fields = match &account {
        Some(a) => qed_core::db::profiles::fields(&st.db, a.id).await?,
        None => Fields::default(),
    };
    let identity = match &account {
        Some(a) => Some(a.id),
        None => qed_core::db::follows::identity_of(&st.db, &login).await?,
    };
    let summary = owners::summary(&st.db, &logins, native).await?;
    Ok(Ok(Who {
        page: owners::page(&login),
        login,
        account,
        standing,
        logins,
        native,
        fields,
        identity,
        summary,
        projects,
    }))
}

// ---------------------------------------------------------------------------------------------
// The side column and the tabs, shared by every page of a profile.

/// One line of facts in the side column.
pub struct Fact {
    pub label: &'static str,
    pub text: String,
    pub href: Option<String>,
    pub rel: &'static str,
    /// A `datetime` for a date.
    pub iso: Option<String>,
    /// A few muted words after the value.
    pub note: Option<&'static str>,
}

/// The side column: who the profile is.
pub struct Side {
    pub login: String,
    pub page: String,
    /// The profile's canonical address.
    pub url: String,
    pub name: String,
    /// The picture at 460 pixels, served by QED.
    pub avatar: Option<String>,
    pub initials: String,
    /// One of a few background colours for the initials, chosen by the login.
    pub hue: u8,
    pub biography: String,
    pub claimed: bool,
    pub claimed_by: Option<String>,
    pub account: bool,
    pub followers: i64,
    pub following: Option<i64>,
    pub facts: Vec<Fact>,
    /// Lower case, for the follow form and the script that marks the owner's own page.
    pub key: String,
    /// The page is rendered for its owner.
    pub own: bool,
    /// The `@misc` entry of `cite.bib`.
    pub bibtex: String,
}

/// A tab of the main column.
pub struct TabLink {
    pub label: &'static str,
    pub count: Option<String>,
    pub href: String,
    pub current: bool,
}

/// Initials for a picture: the first letters of the first two words of `name`, else of `login`.
pub(crate) fn initials(name: &str, login: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .filter(|w| !w.is_empty())
        .collect();
    let from: String = match words.as_slice() {
        [a, b, ..] => a.chars().take(1).chain(b.chars().take(1)).collect(),
        [a] => a.chars().take(2).collect(),
        [] => login.chars().take(2).collect(),
    };
    from.to_uppercase()
}

/// How many colours the initials are drawn on (`.pf-h0` to `.pf-h4` in site.css).
const HUES: u32 = 5;

/// The colour of `login`'s initials: the same for a login every time.
pub(crate) fn hue(login: &str) -> u8 {
    // FNV-1a: stable across builds and platforms, unlike the standard library's hasher.
    let mut h: u32 = 0x811c_9dc5;
    for b in login.to_ascii_lowercase().bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    (h % HUES) as u8
}

/// The host and path of a website, without the scheme, for display.
fn bare(url: &str) -> String {
    url.strip_prefix("https://")
        .unwrap_or(url)
        .trim_end_matches('/')
        .to_string()
}

async fn side(st: &AppState, who: &Who, own: bool) -> Result<Side, PageError> {
    let avatar = crate::avatar::url(st, &who.avatar_owner()).await;
    let followers = qed_core::db::follows::followers_of(&st.db, who.identity, &who.login).await?;
    let following = match &who.account {
        Some(a) => Some(qed_core::db::follows::following_count(&st.db, a.id).await?),
        None => None,
    };
    let f = &who.fields;
    let mut facts = Vec::new();
    let text = |label, text: &str| Fact {
        label,
        text: text.to_string(),
        href: None,
        rel: "",
        iso: None,
        note: None,
    };
    if !f.affiliation.is_empty() {
        facts.push(text("Affiliation", &f.affiliation));
    }
    if !f.location.is_empty() {
        facts.push(text("Location", &f.location));
    }
    if let Some(w) = &f.website {
        facts.push(Fact {
            href: Some(w.clone()),
            rel: "me ugc nofollow",
            ..text("Website", &bare(w))
        });
    }
    let github = match &who.account {
        Some(a) => a.github.clone(),
        None => Some(who.login.clone()),
    };
    if let Some(g) = github {
        facts.push(Fact {
            href: Some(format!("https://github.com/{g}")),
            rel: if who.account.is_some() {
                "me nofollow"
            } else {
                "nofollow"
            },
            ..text("GitHub", &g)
        });
    }
    if let Some(o) = &f.orcid {
        facts.push(Fact {
            href: Some(format!("https://orcid.org/{o}")),
            rel: "me nofollow",
            // Until it is confirmed through ORCID's sign-in, the iD is the owner's word.
            note: Some("Entered by the owner"),
            ..text("ORCID iD", o)
        });
    }
    if let Some(a) = &who.account {
        facts.push(Fact {
            iso: Some(util::rfc3339(&a.created_at)),
            ..text("Joined", &util::day(&a.created_at))
        });
    }
    let name = who.name();
    Ok(Side {
        initials: initials(&name, &who.login),
        hue: hue(&who.login),
        login: who.login.clone(),
        page: who.page.clone(),
        url: st.cfg.url(&who.page),
        name,
        avatar,
        biography: f.biography.clone(),
        claimed: !matches!(who.standing, Standing::Unclaimed),
        claimed_by: match &who.standing {
            Standing::ClaimedBy(h) => Some(h.clone()),
            _ => None,
        },
        account: who.account.is_some(),
        followers,
        following,
        facts,
        key: who.login.to_ascii_lowercase(),
        own,
        bibtex: cite::entry(st, who),
    })
}

/// Whether the signed-in reader is the account the page is about.
async fn is_own(st: &AppState, who: &Who, headers: &HeaderMap) -> bool {
    let Some(a) = &who.account else {
        return false;
    };
    if headers.get(header::COOKIE).is_none() {
        return false;
    }
    crate::auth::current(st, headers)
        .await
        .is_some_and(|me| me.id == a.id)
}

/// The tabs, with `current` marked. Certificates shows only when the account has some.
fn tab_links(who: &Who, current: Sub, certificates: usize) -> Vec<TabLink> {
    let mut tabs = vec![
        TabLink {
            label: "Overview",
            count: None,
            href: who.page.clone(),
            current: current == Sub::Overview,
        },
        TabLink {
            label: "Results",
            count: Some(util::n(who.results())),
            href: Sub::Results.path(&who.page),
            current: current == Sub::Results,
        },
        TabLink {
            label: "Projects",
            count: Some(util::n(who.projects.len() as i64)),
            href: Sub::Projects.path(&who.page),
            current: current == Sub::Projects,
        },
    ];
    if certificates > 0 {
        tabs.push(TabLink {
            label: "Certificates",
            count: Some(util::n(certificates as i64)),
            href: Sub::Certificates.path(&who.page),
            current: current == Sub::Certificates,
        });
    }
    tabs
}

/// The certificates the account shows, or none for an owner.
async fn badges(st: &AppState, who: &Who) -> Vec<super::certificates::Badge> {
    match &who.account {
        Some(a) => super::certificates::badges(st, a.id).await,
        None => Vec::new(),
    }
}

/// Structured data and search-engine rules shared by the pages of a profile. A profile is
/// indexed only once QED verified one of its results.
fn meta(st: &AppState, who: &Who, side: &Side, path: &str, title: &str, description: &str) -> Meta {
    let canonical = st.cfg.url(&who.page);
    // A GitHub owner nobody claimed may be a person or an organisation, and QED does not know
    // which, so its entity has no type. An account says what it is.
    let kind = who.account.as_ref().map(|a| match a.kind.as_str() {
        "organisation" => "Organization",
        _ => "Person",
    });
    let same_as: Vec<String> = side
        .facts
        .iter()
        // Accounts QED can name: GitHub and ORCID. A website is the owner's own claim.
        .filter(|f| matches!(f.label, "GitHub" | "ORCID iD"))
        .filter_map(|f| f.href.clone())
        .collect();
    let mut entity = serde_json::json!({
        "name": side.name,
        "alternateName": who.login,
        "identifier": who.login,
        "url": canonical,
        "sameAs": same_as,
    });
    if let Some(a) = &side.avatar {
        entity["image"] = serde_json::json!(st.cfg.url(a));
    }
    if !side.biography.is_empty() {
        entity["description"] = serde_json::json!(side.biography);
    }
    if let Some(kind) = kind {
        entity["@type"] = serde_json::json!(kind);
    }
    if !who.fields.affiliation.is_empty() {
        entity["affiliation"] =
            serde_json::json!({"@type": "Organization", "name": who.fields.affiliation});
    }
    let mut page = serde_json::json!({
        "@type": "ProfilePage",
        "name": title,
        "url": st.cfg.url(path),
        "mainEntity": entity,
    });
    if let Some(a) = &who.account {
        page["dateCreated"] = serde_json::json!(util::rfc3339(&a.created_at));
    }
    // `{name} · Verified Lean results`: the context goes first when the name is long.
    let m = match title.rsplit_once(" · ") {
        Some((name, context)) => Meta::new(st, path, name, description).in_context(context),
        None => Meta::new(st, path, title, description),
    };
    let mut m = m.ld(page);
    m.og_type = "profile";
    m.feed = Some((
        format!("QED: results of {}", side.name),
        Sub::Feed.path(&who.page),
    ));
    if who.summary.verified == 0 {
        m = m.noindex();
    }
    m
}

/// "Ada Lovelace (ada-l)", or the login alone when it is the name.
fn title_name(name: &str, login: &str) -> String {
    if name == login {
        login.to_string()
    } else {
        format!("{name} ({login})")
    }
}

/// A response for the owner's own view is never stored by a shared cache.
fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_and_colours_are_stable() {
        assert_eq!(initials("Ada Lovelace", "ada-l"), "AL");
        assert_eq!(initials("Noor", "noor"), "NO");
        assert_eq!(
            initials("leanprover-community", "leanprover-community"),
            "LC"
        );
        assert_eq!(initials("", "x1"), "X1");
        assert_eq!(hue("Ada-L"), hue("ada-l"));
        assert!((0..HUES as u8).contains(&hue("stubbi")));
        let spread: std::collections::BTreeSet<u8> = [
            "ada-l",
            "noor",
            "emmy",
            "stubbi",
            "leanprover",
            "mathlib",
            "kevin",
        ]
        .iter()
        .map(|l| hue(l))
        .collect();
        assert!(spread.len() > 2, "{spread:?}");
    }

    #[test]
    fn every_page_has_an_address_under_the_profile() {
        for s in ["cite.bib", "cite.json", "feed.xml"] {
            let sub = Sub::file(s).expect(s);
            assert_eq!(sub.path("/ada"), format!("/ada/{s}"));
            assert_eq!(Sub::tab(s), None);
        }
        for s in [
            "results",
            "projects",
            "certificates",
            "followers",
            "following",
        ] {
            let sub = Sub::tab(s).expect(s);
            assert_eq!(Sub::file(s), None);
            assert_eq!(sub.path("/ada"), format!("/ada?tab={s}"));
        }
        assert_eq!(Sub::parse("avatar"), None);
        assert_eq!(Sub::tab("overview"), None);
        assert_eq!(Sub::Overview.path("/@learn"), "/@learn");
    }
}
