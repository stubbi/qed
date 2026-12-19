//! `/toolchains`: every Lean release QED checks, the kernels that decide each verdict, and the
//! releases people asked for (ADR 0052). It reads `qed_core::read::toolchains::list`, the same list
//! the API and the MCP server return.

use askama::Template;
use axum::extract::State;
use axum::response::Response;
use qed_core::read::toolchains::{self as tc, State as Stage, Toolchain};

use super::{Chrome, Meta, PageError, html};
use crate::state::Shared;
use crate::util;

const PATH: &str = "/toolchains";

/// A kernel as a row of a release's table.
struct KernelRow {
    name: String,
    version: String,
    family: String,
    counts: bool,
    role: &'static str,
}

/// A release QED checks.
struct Checked {
    version: String,
    latest: bool,
    dormant: bool,
    deciding: usize,
    advisory: usize,
    /// `6 kernels decide` or `2 kernels decide, 5 advisory`.
    summary: String,
    /// The kernels by name and role, for the strip's accessible name; the count is in `summary`.
    names: String,
    kernels: Vec<KernelRow>,
    profile: Option<String>,
    listed: String,
    /// `theorem` or `theorems`.
    listed_unit: &'static str,
    /// Plain date, exact time and RFC 3339, of the newest run.
    last_run: Option<(String, String, String)>,
}

/// A release that is not checked yet, or never will be.
struct Asked {
    version: String,
    text: String,
}

#[derive(Template)]
#[template(path = "toolchains.html")]
struct Page {
    meta: Meta,
    chrome: Chrome,
    checked: Vec<Checked>,
    adding: Vec<Asked>,
    asked: Vec<Asked>,
    not_checked: Vec<Asked>,
    any_advisory: bool,
    wanted_at: i64,
    min_age_days: i64,
    window_days: i64,
}

pub async fn get(State(st): State<Shared>) -> Response {
    let rows = match tc::list(&st.db).await {
        Ok(rows) => rows,
        Err(e) => return PageError::Db(e).render(&st, PATH),
    };
    let ld_items: Vec<serde_json::Value> = rows
        .iter()
        .filter(|t| matches!(t.state, Stage::Serving | Stage::Dormant))
        .enumerate()
        .map(|(i, t)| {
            serde_json::json!({
                "@type": "ListItem",
                "position": i + 1,
                "name": format!("Lean {}", t.version),
                "item": {
                    "@type": "SoftwareApplication",
                    "name": "Lean 4",
                    "softwareVersion": t.version.trim_start_matches('v'),
                    "applicationCategory": "DeveloperApplication"
                }
            })
        })
        .collect();
    let meta = Meta::new(
        &st,
        PATH,
        "Lean versions QED checks",
        "The Lean 4 releases QED verifies proofs on, the kernels that decide each verdict, and the releases people have asked for.",
    )
    .ld(serde_json::json!({
        "@context": "https://schema.org",
        "@graph": [
            {
                "@type": "WebPage",
                "name": "Lean versions QED checks",
                "url": st.cfg.url(PATH),
                "about": {
                    "@type": "SoftwareApplication",
                    "name": "Lean 4",
                    "applicationCategory": "DeveloperApplication",
                    "url": "https://lean-lang.org"
                },
                "mainEntity": {"@id": st.cfg.url("/toolchains#checked")}
            },
            {
                "@type": "ItemList",
                "@id": st.cfg.url("/toolchains#checked"),
                "name": "Lean releases QED checks",
                "numberOfItems": ld_items.len(),
                "itemListElement": ld_items
            }
        ]
    }));

    // The newest served release that is not a candidate.
    let latest = rows
        .iter()
        .find(|t| t.state == Stage::Serving && !t.version.contains("-rc"))
        .map(|t| t.toolchain.clone());
    let mut page = Page {
        meta,
        chrome: Chrome::new(&st, "toolchains"),
        checked: Vec::new(),
        adding: Vec::new(),
        asked: Vec::new(),
        not_checked: Vec::new(),
        any_advisory: false,
        wanted_at: tc::WANTED_AT_ACCOUNTS,
        min_age_days: tc::MIN_ACCOUNT_AGE_DAYS,
        window_days: tc::WINDOW_DAYS,
    };
    for t in rows {
        match t.state {
            Stage::Serving | Stage::Dormant => {
                let row = checked(&t, latest.as_deref() == Some(t.toolchain.as_str()));
                page.any_advisory |= row.advisory > 0;
                page.checked.push(row);
            }
            Stage::Onboarding => page.adding.push(Asked {
                text: format!(
                    "{}. It is next in line to be added.",
                    accounts_asked(t.accounts_asking)
                ),
                version: t.version,
            }),
            Stage::Requested => page.asked.push(Asked {
                text: needed(t.accounts_asking, t.accounts_needed),
                version: t.version,
            }),
            Stage::Unsupported => page.not_checked.push(Asked {
                text: sentence(t.reason.as_deref().unwrap_or("QED does not check it")),
                version: t.version,
            }),
        }
    }
    html(&page, None)
}

fn checked(t: &Toolchain, latest: bool) -> Checked {
    let deciding = t.kernels.iter().filter(|k| k.counts).count();
    let advisory = t.kernels.len() - deciding;
    let mut summary = format!(
        "{deciding} {}",
        if deciding == 1 {
            "kernel decides"
        } else {
            "kernels decide"
        }
    );
    if advisory > 0 {
        summary.push_str(&format!(", {advisory} advisory"));
    }
    // Deciding kernels first, then the advisory ones, each in the profile's order.
    let mut kernels: Vec<KernelRow> = t
        .kernels
        .iter()
        .map(|k| KernelRow {
            name: k.name.clone(),
            version: k.version.clone(),
            family: family(k.family.as_deref()),
            counts: k.counts,
            role: match (k.counts, k.own) {
                (true, true) => "Decides, the release's own",
                (true, false) => "Decides",
                (false, _) => "Advisory",
            },
        })
        .collect();
    kernels.sort_by_key(|k| !k.counts);
    let named = |counts: bool| {
        kernels
            .iter()
            .filter(|k| k.counts == counts)
            .map(|k| k.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut names = format!("Deciding: {}.", named(true));
    if advisory > 0 {
        names.push_str(&format!(" Advisory: {}.", named(false)));
    }
    Checked {
        version: t.version.clone(),
        latest,
        dormant: t.state == Stage::Dormant,
        deciding,
        advisory,
        names,
        summary,
        kernels,
        profile: t.kernel_profile.clone(),
        listed: util::n(t.listed),
        listed_unit: if t.listed == 1 { "theorem" } else { "theorems" },
        last_run: t
            .last_run
            .map(|r| (util::day(&r), util::when(&r), util::rfc3339(&r))),
    }
}

/// `Lean`, `nanoda`, `lean4lean`, `con`: the family as people write it.
fn family(f: Option<&str>) -> String {
    match f {
        Some("lean") => "Lean".into(),
        Some(other) => other.into(),
        None => "Not recorded".into(),
    }
}

/// `1 account asked` or `3 accounts asked`.
fn accounts_asked(n: i64) -> String {
    if n == 1 {
        "1 account asked".into()
    } else {
        format!("{n} accounts asked")
    }
}

/// What a requested release still needs. An ask from an account too young to count still shows
/// the release, with no accounts counted yet.
fn needed(asking: i64, more: i64) -> String {
    if asking == 0 {
        format!(
            "Asked for. {more} more {} needed to add it.",
            if more == 1 { "account" } else { "accounts" }
        )
    } else {
        format!("{}. {more} more needed to add it.", accounts_asked(asking))
    }
}

/// A reason from the read model as a sentence, in this page's words: QED checks a release.
fn sentence(reason: &str) -> String {
    let reason = reason.replace("served", "checked");
    let mut chars = reason.trim().trim_end_matches('.').chars();
    match chars.next() {
        Some(c) => format!("{}{}.", c.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_read_in_whole_sentences() {
        assert_eq!(needed(2, 1), "2 accounts asked. 1 more needed to add it.");
        assert_eq!(needed(1, 2), "1 account asked. 2 more needed to add it.");
        assert_eq!(needed(0, 3), "Asked for. 3 more accounts needed to add it.");
        assert_eq!(needed(0, 1), "Asked for. 1 more account needed to add it.");
        assert_eq!(
            sentence("nightly toolchains are not served"),
            "Nightly toolchains are not checked."
        );
    }
}
