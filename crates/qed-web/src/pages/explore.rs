//! `/explore`: search and browse every listed theorem in one list. The fields with their counts on
//! the left, orders by date and by use, removable filters, and the week's popular searches.
//! Every control is a link, so the page works without JavaScript; with it, `site.js` loads the
//! list in place as the reader types or clicks.

use std::collections::BTreeMap;

use askama::Template;
use axum::extract::{Form, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use qed_core::read::explore::{self, Facets, Filters, Order, Usage};
use qed_core::read::query::Parsed;
use qed_core::read::theorems::TheoremRow;
use qed_core::read::{fields, native_search, search, stats};
use serde::Deserialize;

use super::{Chrome, Meta, PageResult, html, list_statement, marks, strip_html};
use crate::net::{Peer, client_ip};
use crate::ratelimit;
use crate::state::Shared;
use crate::util::{self, esc};

/// Results per page.
const PAGE: i64 = 20;
/// Published QED proofs shown above the list for a query.
const NATIVE: i64 = 5;
/// Areas of a field shown before "Show more".
const AREAS_SHOWN: usize = 10;

/// The examples shown while too few searches qualify as popular.
pub const EXAMPLES: [&str; 3] = [
    "infinitely many primes",
    "Nat.Prime.two_le",
    "quadratic reciprocity",
];

#[derive(Deserialize, Default, Clone)]
pub struct ExploreQuery {
    pub q: Option<String>,
    /// Field ids separated by commas.
    pub field: Option<String>,
    pub status: Option<String>,
    pub since: Option<String>,
    pub sort: Option<String>,
    pub after: Option<String>,
    /// `all`, or a cursor: the full list of published proofs for the query, a page at a time.
    pub proofs: Option<String>,
    /// `1` returns only the part of the page below the search box, for `site.js`.
    pub partial: Option<String>,
    /// `1` searches the query as typed, without correcting its spelling.
    pub verbatim: Option<String>,
}

/// The state of the page: what the reader asked for, read leniently from the query string.
#[derive(Clone, Default, PartialEq, Eq)]
struct Ask {
    q: String,
    filters: Filters,
    sort: Option<Order>,
    /// Search the query as typed, without correcting it.
    verbatim: bool,
}

impl Ask {
    fn from(p: &ExploreQuery) -> Ask {
        let mut fields_asked: Vec<String> = p
            .field
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|f| fields::field(f).is_some())
            .map(String::from)
            .collect();
        fields_asked.sort();
        fields_asked.dedup();
        Ask {
            q: p.q
                .clone()
                .unwrap_or_default()
                .chars()
                .take(300)
                .collect::<String>()
                .trim()
                .to_string(),
            filters: Filters {
                fields: fields_asked,
                status: p
                    .status
                    .clone()
                    .filter(|s| s == "verified" || s == "conditional" || s == "open"),
                since: p
                    .since
                    .as_deref()
                    .and_then(|s| s.parse().ok())
                    .filter(|d| explore::AGES.contains(d)),
            },
            sort: p.sort.as_deref().and_then(Order::parse),
            verbatim: p.verbatim.as_deref() == Some("1"),
        }
    }

    /// The order shown: the one asked for, else the best match for a query and the newest first
    /// without one. The best match needs a query.
    fn order(&self) -> Order {
        match self.sort {
            Some(Order::Best) if self.q.is_empty() => Order::New,
            Some(o) => o,
            None if self.q.is_empty() => Order::New,
            None => Order::Best,
        }
    }

    /// The address of this state, without a page cursor.
    fn href(&self) -> String {
        let mut parts: Vec<String> = Vec::new();
        if !self.q.is_empty() {
            parts.push(format!("q={}", util::q(&self.q)));
        }
        if !self.filters.fields.is_empty() {
            parts.push(format!("field={}", util::q(&self.filters.fields.join(","))));
        }
        if let Some(s) = &self.filters.status {
            parts.push(format!("status={s}"));
        }
        if let Some(d) = self.filters.since {
            parts.push(format!("since={d}"));
        }
        if let Some(o) = self.sort {
            parts.push(format!("sort={}", o.as_str()));
        }
        if self.verbatim && !self.q.is_empty() {
            parts.push("verbatim=1".into());
        }
        if parts.is_empty() {
            "/explore".into()
        } else {
            format!("/explore?{}", parts.join("&"))
        }
    }

    fn with(&self, change: impl FnOnce(&mut Ask)) -> String {
        let mut next = self.clone();
        change(&mut next);
        next.href()
    }

    /// This state with field `id` chosen or not. Choosing an area replaces its top-level field,
    /// and choosing a top-level field replaces its areas.
    fn toggle_field(&self, id: &str) -> String {
        self.with(|a| {
            let f = &mut a.filters.fields;
            if f.iter().any(|x| x == id) {
                f.retain(|x| x != id);
                return;
            }
            let top = id.split('/').next().unwrap_or(id);
            if id.contains('/') {
                f.retain(|x| x != top);
            } else {
                f.retain(|x| x.split('/').next() != Some(id));
            }
            f.push(id.to_string());
            f.sort();
        })
    }
}

/// A filter choice: a link that sets or clears it.
pub struct Opt {
    pub label: String,
    pub count: String,
    pub href: String,
    pub on: bool,
    /// Nothing matches it and it is not chosen.
    pub empty: bool,
    /// Stable across reloads, so that focus can return to it after the list changes.
    pub key: String,
    pub hint: Option<&'static str>,
}

pub struct FieldGroup {
    pub top: Opt,
    pub areas: Vec<Opt>,
    pub more: Vec<Opt>,
}

/// A removable filter above the list.
pub struct Chip {
    pub label: String,
    pub href: String,
}

pub struct Tab {
    pub label: &'static str,
    pub href: String,
    pub on: bool,
}

/// A theorem in the list.
pub struct Card {
    pub href: String,
    pub copy_id: String,
    pub name_html: String,
    pub disproof: bool,
    pub exact: bool,
    pub strip: String,
    pub status: &'static str,
    pub conditional: bool,
    pub date: String,
    pub date_iso: String,
    pub rerun: Option<(String, String)>,
    pub doc_html: Option<String>,
    pub hypotheses_html: Option<String>,
    pub claim_html: String,
    pub field: Option<(String, String)>,
    /// The repository's owner and its profile, when the repository is on GitHub.
    pub owner: Option<(String, String)>,
    /// The repository's name and address.
    pub repo: (String, Option<String>),
    /// Show the whole statement instead of its first lines.
    pub full: bool,
    pub module: Option<String>,
    pub used: Option<String>,
    pub used_em: bool,
    pub note: Option<String>,
}

/// A published QED proof that matches the query.
pub struct NativeCard {
    pub href: String,
    pub name_html: String,
    pub statement: String,
    pub project: String,
    pub release: String,
    pub date: String,
    pub date_iso: String,
    pub conditional: bool,
}

/// The notice above results found for a corrected query.
pub struct Corrected {
    /// The query searched.
    pub query: String,
    /// That query, as the search.
    pub href: String,
    /// The query as typed.
    pub typed: String,
    /// The search for the query as typed.
    pub verbatim_href: String,
}

/// What the "No result" box offers.
pub struct Fix {
    pub label: String,
    pub href: String,
}

/// Everything below the search box, rendered alone for `site.js`.
#[derive(Template)]
#[template(path = "parts/explore_body.html")]
pub struct Body {
    pub count_num: String,
    pub count_text: String,
    pub counted: Option<(String, String)>,
    pub examples_label: &'static str,
    pub examples: Vec<(String, String)>,
    pub filters_on: usize,
    pub top_chips: Vec<Opt>,
    pub all_fields: Opt,
    pub groups: Vec<FieldGroup>,
    pub fields_clear: Option<String>,
    pub statuses: Vec<Opt>,
    pub ages: Vec<Opt>,
    pub show_label: String,
    pub tabs: Vec<Tab>,
    pub caption: &'static str,
    pub chips: Vec<Chip>,
    pub clear_all: String,
    pub statement_like: bool,
    pub corrected: Option<Corrected>,
    pub partial_note: Option<String>,
    pub native: Vec<NativeCard>,
    pub native_more: Option<(String, &'static str)>,
    pub cards: Vec<Card>,
    pub more: Option<String>,
    pub empty_registry: bool,
    pub no_match: Option<String>,
    pub fixes: Vec<Fix>,
}

#[derive(Template)]
#[template(path = "explore.html")]
pub struct ExplorePage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub q: String,
    /// The filters and order the search box keeps when it is sent.
    pub keep: Vec<(&'static str, String)>,
    pub body: String,
}

/// Highlight the query's words in `text`, where a word or a part of a Lean name starts, and
/// escape it. With `breaks`, long names may wrap after dots and underscores.
pub fn marked(text: &str, terms: &[String], breaks: bool) -> String {
    let chars: Vec<char> = text.chars().collect();
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let mut hit = vec![false; chars.len()];
    for t in terms.iter().filter(|t| t.chars().count() >= 2) {
        let tc: Vec<char> = t.chars().collect();
        for i in 0..chars.len() {
            let starts = i == 0
                || !chars[i - 1].is_alphanumeric()
                || (chars[i].is_uppercase() && chars[i - 1].is_lowercase());
            if starts && lower[i..].starts_with(&tc) {
                hit[i..i + tc.len()].iter_mut().for_each(|h| *h = true);
            }
        }
    }
    let mut out = String::with_capacity(text.len() + 16);
    let mut i = 0;
    while i < chars.len() {
        let on = hit[i];
        let mut j = i;
        while j < chars.len() && hit[j] == on {
            j += 1;
        }
        let piece: String = chars[i..j].iter().collect();
        let mut piece = esc(&piece);
        if breaks {
            piece = piece.replace('.', ".<wbr>").replace('_', "_<wbr>");
        }
        if on {
            out.push_str("<mark>");
            out.push_str(&piece);
            out.push_str("</mark>");
        } else {
            out.push_str(&piece);
        }
        i = j;
    }
    out
}

/// A statement split into its hypotheses and its claim, at the first colon outside brackets when
/// it starts with a binder: `(n : ℕ) : 2 ≤ n` gives `(n : ℕ)` and `2 ≤ n`.
pub fn split_statement(s: &str) -> (Option<&str>, &str) {
    let s = s.trim();
    if !s.starts_with(['(', '{', '[', '⦃']) {
        return (None, s);
    }
    let mut depth = 0i32;
    let mut prev = ' ';
    for (i, c) in s.char_indices() {
        match c {
            '(' | '{' | '[' | '⦃' | '⟨' => depth += 1,
            ')' | '}' | ']' | '⦄' | '⟩' => depth -= 1,
            ':' if depth == 0 && prev == ' ' => {
                let rest = &s[i + 1..];
                if rest.starts_with(' ') {
                    let head = s[..i].trim();
                    return (Some(head).filter(|h| !h.is_empty()), rest.trim());
                }
            }
            _ => {}
        }
        prev = c;
    }
    (None, s)
}

/// Why a conditional theorem is conditional, in a few words, from its axioms.
fn condition(axioms: &[String]) -> Option<String> {
    let extra: Vec<&String> = axioms
        .iter()
        .filter(|a| !qed_core::read::is_standard_axiom(a))
        .collect();
    if extra.is_empty() {
        return None;
    }
    if extra.iter().any(|a| {
        a.as_str() == "Lean.ofReduceBool" || qed_core::read::native_decide_parent(a).is_some()
    }) {
        return Some("Uses native_decide".into());
    }
    Some(match extra.len() {
        1 => format!("Uses the axiom {}", extra[0]),
        n => format!("Uses the axiom {} and {} more", extra[0], n - 1),
    })
}

impl Card {
    /// A result as Explore shows it outside a search: newest first, nothing marked.
    pub(crate) fn plain(r: &TheoremRow) -> Card {
        Card::from(r, Usage::default(), &[], Order::New, false, &Ask::default())
    }

    /// As [`Card::plain`], with the whole statement.
    pub(crate) fn whole(r: &TheoremRow) -> Card {
        let mut c = Card::plain(r);
        let statement = list_statement(r.type_text.as_deref().unwrap_or(""));
        let (hypotheses, claim) = split_statement(statement);
        c.hypotheses_html = hypotheses.map(|h| marked(h, &[], false));
        c.claim_html = marked(claim, &[], false);
        c.full = true;
        c
    }

    fn from(
        r: &TheoremRow,
        usage: Usage,
        terms: &[String],
        order: Order,
        exact: bool,
        ask: &Ask,
    ) -> Card {
        let statement = util::clip(list_statement(r.type_text.as_deref().unwrap_or("")), 700);
        let (hypotheses, claim) = split_statement(&statement);
        let field = r.fields.first().and_then(|id| fields::field(id)).map(|f| {
            (
                f.name.to_string(),
                ask.with(|a| {
                    if !a.filters.fields.iter().any(|x| x == f.id) {
                        a.filters.fields = vec![f.id.to_string()];
                    }
                }),
            )
        });
        let used = match order {
            Order::Rising if usage.used_recently > 0 => Some(format!(
                "{} new {} in 30 days",
                util::n(usage.used_recently),
                if usage.used_recently == 1 {
                    "use"
                } else {
                    "uses"
                }
            )),
            Order::Rising => Some("No new uses in 30 days".into()),
            _ if usage.used_by > 0 => Some(format!("Used by {}", util::n(usage.used_by))),
            _ => None,
        };
        let conditional = r.status == "conditional";
        let open = r.status == "open";
        Card {
            owner: qed_core::read::owners::of(r.project_repo_url.as_deref()),
            repo: super::repository(&r.project_name, r.project_repo_url.as_deref()),
            full: false,
            href: util::slug_path(&r.slug),
            copy_id: format!("xn-{}", r.id.simple()),
            name_html: marked(&r.name, terms, true),
            disproof: qed_core::read::is_disproof(r.polarity.as_deref()),
            exact,
            // The kernels accepted an open statement with sorry; a strip of accepted squares would
            // read as a proof.
            strip: if open {
                String::new()
            } else {
                strip_html(
                    &marks(r.kernels.as_ref().unwrap_or(&serde_json::Value::Null)),
                    false,
                )
            },
            status: if open {
                "Open statement"
            } else if conditional {
                "Conditional"
            } else {
                "Verified"
            },
            conditional,
            date: util::day_opt(&r.first_verified_at.or(r.last_verified_at)),
            date_iso: r
                .first_verified_at
                .or(r.last_verified_at)
                .as_ref()
                .map(util::rfc3339)
                .unwrap_or_default(),
            rerun: match (r.first_verified_at, r.last_verified_at) {
                (Some(f), Some(l)) if util::day(&f) != util::day(&l) => {
                    Some((util::day(&l), util::rfc3339(&l)))
                }
                _ => None,
            },
            doc_html: r
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| marked(&util::clip(t, 400), terms, false)),
            hypotheses_html: hypotheses.map(|h| marked(h, terms, false)),
            claim_html: marked(claim, terms, false),
            field,
            module: r.module.clone(),
            used_em: matches!(order, Order::Used | Order::Rising),
            used,
            note: if conditional {
                condition(r.axioms.as_deref().unwrap_or(&[]))
            } else {
                None
            },
        }
    }
}

fn count_of(facets: &Facets, field: &str) -> i64 {
    facets.fields.get(field).copied().unwrap_or(0)
}

/// "4 minutes ago", for when the counts were computed.
fn ago(at: chrono::DateTime<Utc>) -> String {
    let m = (Utc::now() - at).num_minutes().max(0);
    match m {
        0 => "just now".into(),
        1 => "1 minute ago".into(),
        m if m < 120 => format!("{m} minutes ago"),
        m => format!("{} hours ago", m / 60),
    }
}

/// Build what the page shows below the search box.
async fn body(
    st: &Shared,
    ask: &Ask,
    after: Option<&str>,
    proofs: Option<&str>,
) -> Result<(Body, explore::Page), sqlx::Error> {
    let order = ask.order();
    let page = explore::page(
        &st.db,
        &ask.q,
        &ask.filters,
        order,
        after,
        PAGE,
        !ask.verbatim,
    )
    .await?;
    let terms = Parsed::parse(page.corrected.as_deref().unwrap_or(&ask.q)).marks();
    let f = &ask.filters;
    let facets = &page.facets;
    let browsing = ask.q.is_empty() && f.is_empty();

    let open_list = f.status.as_deref() == Some("open");
    let (count_num, count_text) = if open_list {
        let n = page.facets.open;
        (
            if n == 0 { "No".into() } else { util::n(n) },
            format!(
                "open {} · {} proof is sorry",
                if n == 1 { "statement" } else { "statements" },
                if n == 1 { "its" } else { "each" }
            ),
        )
    } else if browsing {
        let week = page.facets.since[1];
        let mut text = format!(
            "verified Lean {}",
            if page.verified == 1 {
                "result"
            } else {
                "results"
            }
        );
        if page.conditional > 0 {
            text.push_str(&format!(" · {} conditional", util::n(page.conditional)));
        }
        if week > 0 {
            text.push_str(&format!(
                " · {} first verified in the past 7 days",
                util::n(week)
            ));
        }
        (util::n(page.verified), text)
    } else if page.capped {
        (
            format!("More than {}", util::n(search::MATCH_CAP)),
            "results match. Add a word or a filter to narrow them.".into(),
        )
    } else if page.total() == 0 {
        ("No".into(), "results match".into())
    } else if page.verified > 0 && page.conditional > 0 {
        (
            util::n(page.total()),
            format!(
                "results match · {} verified, {} conditional",
                util::n(page.verified),
                util::n(page.conditional)
            ),
        )
    } else if page.conditional > 0 {
        (
            util::n(page.conditional),
            if page.conditional == 1 {
                "conditional result matches"
            } else {
                "conditional results match"
            }
            .into(),
        )
    } else {
        (
            util::n(page.verified),
            if page.verified == 1 {
                "verified result matches"
            } else {
                "verified results match"
            }
            .into(),
        )
    };
    let counted = if browsing {
        stats::refreshed_at(&st.db)
            .await?
            .map(|at| (ago(at), util::rfc3339(&at)))
    } else {
        None
    };

    let popular = st.popular_searches().await;
    let (examples_label, examples): (&'static str, Vec<String>) = if popular.len() >= 3 {
        ("Popular this week", popular)
    } else {
        ("Try", EXAMPLES.iter().map(|s| s.to_string()).collect())
    };
    let examples = examples
        .into_iter()
        .map(|e| {
            let href = format!("/explore?q={}", util::q(&e));
            (e, href)
        })
        .collect();

    let groups_by_top: BTreeMap<&str, Vec<(&fields::Field, i64)>> =
        explore::field_counts(facets, &f.fields);
    let sizes = st.field_sizes().await;
    let mut groups = Vec::new();
    for top in fields::FIELDS.iter().filter(|x| x.is_top()) {
        let on = f.fields.iter().any(|x| x == top.id);
        let mut areas: Vec<(&fields::Field, i64)> =
            groups_by_top.get(top.id).cloned().unwrap_or_default();
        // Largest first, by the registry's own sizes, so the order holds while the reader types.
        areas.sort_by_key(|(a, _)| std::cmp::Reverse(sizes.get(a.id).copied().unwrap_or(0)));
        let opts: Vec<Opt> = areas
            .iter()
            .map(|(a, n)| {
                let chosen = f.fields.iter().any(|x| x == a.id);
                Opt {
                    label: a.name.to_string(),
                    count: util::n(*n),
                    href: ask.toggle_field(a.id),
                    on: chosen,
                    empty: *n == 0 && !chosen,
                    key: format!("f-{}", a.id),
                    hint: None,
                }
            })
            .collect();
        let (mut shown, mut more) = (Vec::new(), Vec::new());
        for (i, o) in opts.into_iter().enumerate() {
            if i < AREAS_SHOWN || o.on {
                shown.push(o);
            } else {
                more.push(o);
            }
        }
        if more.len() <= 2 {
            shown.append(&mut more);
        }
        let n = count_of(facets, top.id);
        groups.push(FieldGroup {
            top: Opt {
                label: top.name.to_string(),
                count: util::n(n),
                href: ask.toggle_field(top.id),
                on,
                empty: n == 0 && !on,
                key: format!("f-{}", top.id),
                hint: None,
            },
            areas: shown,
            more,
        });
    }
    let all_n = count_of(facets, "");
    let all_fields = Opt {
        label: "All fields".into(),
        count: util::n(all_n),
        href: ask.with(|a| a.filters.fields.clear()),
        on: f.fields.is_empty(),
        empty: false,
        key: "f-all".into(),
        hint: None,
    };
    let top_chips = std::iter::once(Opt {
        key: "m-all".into(),
        ..clone_opt(&all_fields)
    })
    .chain(groups.iter().map(|g| Opt {
        key: format!("m-{}", g.top.key),
        ..clone_opt(&g.top)
    }))
    .collect();

    let status_opt = |value: &str, label: &str, n: i64, hint: &'static str| {
        let on = f.status.as_deref() == Some(value);
        Opt {
            label: label.into(),
            count: util::n(n),
            href: ask.with(|a| a.filters.status = (!on).then(|| value.to_string())),
            on,
            empty: n == 0 && !on,
            key: format!("s-{value}"),
            hint: Some(hint),
        }
    };
    let statuses = vec![
        status_opt(
            "verified",
            "Verified",
            facets.verified,
            "Every kernel that counts accepted it, with the standard axioms only.",
        ),
        status_opt(
            "conditional",
            "Conditional",
            facets.conditional,
            "Accepted with an extra axiom, such as the one native_decide adds.",
        ),
        status_opt(
            "open",
            "Open",
            facets.open,
            "Its proof is sorry: a statement Lean accepts that nobody has proved. Never counted as verified.",
        ),
    ];
    let mut ages = vec![Opt {
        label: "Any time".into(),
        count: util::n(facets.since[0]),
        href: ask.with(|a| a.filters.since = None),
        on: f.since.is_none(),
        empty: false,
        key: "a-any".into(),
        hint: None,
    }];
    for (i, (d, label)) in [(7, "Past 7 days"), (30, "Past 30 days"), (365, "Past year")]
        .into_iter()
        .enumerate()
    {
        let n = facets.since[i + 1];
        let on = f.since == Some(d);
        ages.push(Opt {
            label: label.into(),
            count: util::n(n),
            href: ask.with(|a| a.filters.since = Some(d)),
            on,
            empty: n == 0 && !on,
            key: format!("a-{d}"),
            hint: None,
        });
    }

    let mut tabs = Vec::new();
    for (o, label) in [
        (Order::Best, "Best match"),
        (Order::New, "New"),
        (Order::Used, "Most used"),
        (Order::Rising, "Rising"),
    ] {
        if o == Order::Best && ask.q.is_empty() {
            continue;
        }
        tabs.push(Tab {
            label,
            href: ask.with(|a| a.sort = Some(o)),
            on: o == order,
        });
    }
    let caption = match order {
        Order::Best => "Lean name matches first, then words in the docstring and the statement.",
        Order::New => "Newest first, by the date QED first verified each result.",
        Order::Used => "By the number of verified results that use it.",
        Order::Rising => "By new uses in verified results over the past 30 days.",
    };

    let mut chips = Vec::new();
    for id in &f.fields {
        if let Some(field) = fields::field(id) {
            chips.push(Chip {
                label: field.name.to_string(),
                href: ask.toggle_field(id),
            });
        }
    }
    if let Some(s) = &f.status {
        chips.push(Chip {
            label: match s.as_str() {
                "verified" => "Verified",
                "open" => "Open",
                _ => "Conditional",
            }
            .into(),
            href: ask.with(|a| a.filters.status = None),
        });
    }
    if let Some(d) = f.since {
        chips.push(Chip {
            label: match d {
                7 => "First verified in the past 7 days",
                30 => "First verified in the past 30 days",
                _ => "First verified in the past year",
            }
            .into(),
            href: ask.with(|a| a.filters.since = None),
        });
    }
    let clear_all = ask.with(|a| a.filters = Filters::default());

    let (native, native_more) =
        if !ask.q.is_empty() && after.is_none() && f.fields.is_empty() && !open_list {
            let all = proofs.is_some();
            let from = proofs.and_then(search::SearchKey::decode);
            let limit = if all { PAGE } else { NATIVE };
            let found =
                native_search::search(&st.db, &ask.q, f.status.as_deref(), from, limit).await?;
            let more = match (&found.next, all) {
                (Some(key), true) => Some((
                    format!("{}&proofs={}", ask.href(), util::q(&key.encode())),
                    "More published proofs",
                )),
                (_, false) if found.capped || found.next.is_some() => Some((
                    format!("{}&proofs=all", ask.href()),
                    "All published proofs for this search",
                )),
                _ => None,
            };
            (
                found
                    .proofs
                    .into_iter()
                    .map(|p| NativeCard {
                        href: crate::proof_graph::path(p.release_id, &p.name),
                        name_html: marked(&p.name, &terms, true),
                        statement: util::clip(list_statement(&p.statement), 300),
                        project: format!("{} / {}", p.account, p.project),
                        release: format!("/r/{}", p.release_id),
                        date: util::day(&p.verified_at),
                        date_iso: util::rfc3339(&p.verified_at),
                        conditional: p.status == "conditional",
                    })
                    .collect(),
                more,
            )
        } else {
            (vec![], None)
        };

    let cards: Vec<Card> = page
        .rows
        .iter()
        .map(|(r, u)| Card::from(r, *u, &terms, order, page.exact == Some(r.id), ask))
        .collect();
    let empty_registry = browsing && all_n == 0 && cards.is_empty();
    let mut fixes = Vec::new();
    let no_match = if cards.is_empty() && native.is_empty() && !empty_registry && after.is_none() {
        if !f.fields.is_empty() && f.len() > f.fields.len() {
            let n = all_n;
            if n > 0 {
                fixes.push(Fix {
                    label: format!("Search all fields ({})", util::n(n)),
                    href: ask.with(|a| a.filters.fields.clear()),
                });
            }
        }
        if !f.is_empty() {
            fixes.push(Fix {
                label: "Remove the filters".into(),
                href: clear_all.clone(),
            });
        }
        Some(if ask.q.is_empty() {
            "No result matches these filters".to_string()
        } else if f.is_empty() {
            format!("No result matches “{}”", util::clip(&ask.q, 80))
        } else {
            format!(
                "No result matches “{}” with these filters",
                util::clip(&ask.q, 80)
            )
        })
    } else if order == Order::Rising && cards.is_empty() && !empty_registry {
        Some("No result gained new uses in the past 30 days".into())
    } else {
        None
    };
    let corrected = page.corrected.as_ref().map(|c| Corrected {
        query: c.clone(),
        href: ask.with(|a| {
            a.q = c.clone();
            a.verbatim = false;
        }),
        typed: util::clip(&ask.q, 80),
        verbatim_href: ask.with(|a| a.verbatim = true),
    });
    let total = page.total();
    let partial_note = page.partial.then(|| {
        format!(
            "No result matches every word. {} {} some of them.",
            util::n(total),
            if total == 1 { "matches" } else { "match" }
        )
    });
    let more = page.next.as_ref().map(|n| {
        format!(
            "{}{}after={}",
            ask.href(),
            if ask.href().contains('?') { "&" } else { "?" },
            util::q(n)
        )
    });
    let body = Body {
        count_num,
        count_text,
        counted,
        examples_label,
        examples,
        filters_on: f.len(),
        top_chips,
        all_fields,
        groups,
        fields_clear: (!f.fields.is_empty()).then(|| ask.with(|a| a.filters.fields.clear())),
        statuses,
        ages,
        show_label: if total == 0 {
            "No results".into()
        } else {
            format!("Show {}", util::plural(total, "result", "results"))
        },
        tabs,
        caption,
        chips,
        clear_all,
        statement_like: super::search::looks_like_statement(&ask.q),
        corrected,
        partial_note,
        native,
        native_more,
        cards,
        more,
        empty_registry,
        no_match,
        fixes,
    };
    Ok((body, page))
}

fn clone_opt(o: &Opt) -> Opt {
    Opt {
        label: o.label.clone(),
        count: o.count.clone(),
        href: o.href.clone(),
        on: o.on,
        empty: o.empty,
        key: o.key.clone(),
        hint: o.hint,
    }
}

/// True for a client that says it is a crawler; its searches are not counted.
fn is_bot(headers: &HeaderMap) -> bool {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    ua.is_empty()
        || ["bot", "crawl", "spider", "slurp", "preview", "headless"]
            .iter()
            .any(|w| ua.contains(w))
}

/// Who searched, for counting a visitor once a day: the client address and user agent. Only a
/// salted hash of it is stored (`explore::record_search`).
fn visitor(st: &Shared, headers: &HeaderMap, peer: &Peer) -> String {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    format!("{}\n{ua}", client_ip(headers, peer.0, st.cfg.trust_proxy))
}

async fn count_search(st: &Shared, q: &str, headers: &HeaderMap, peer: &Peer) {
    if is_bot(headers) {
        return;
    }
    if let Err(e) = explore::record_search(&st.db, q, &visitor(st, headers, peer)).await {
        tracing::warn!(error = %e, "counting a search failed");
    }
}

pub async fn get(
    State(st): State<Shared>,
    headers: HeaderMap,
    peer: Peer,
    Query(p): Query<ExploreQuery>,
) -> Response {
    let r: PageResult = async {
        let ask = Ask::from(&p);
        let after = p.after.as_deref().filter(|a| !a.is_empty());
        let proofs = p.proofs.as_deref().filter(|a| !a.is_empty());
        let (body, page) = body(&st, &ask, after, proofs).await?;
        if p.partial.as_deref() == Some("1") {
            let html = body.render().unwrap_or_default();
            return Ok((
                [
                    (header::CONTENT_TYPE, "text/html; charset=utf-8"),
                    (header::CACHE_CONTROL, "no-cache"),
                ],
                [("x-robots-tag", "noindex")],
                html,
            )
                .into_response());
        }
        // Only a search that finds every word as typed can become a popular one.
        if !ask.q.is_empty()
            && after.is_none()
            && page.total() > 0
            && !page.partial
            && page.corrected.is_none()
        {
            count_search(&st, &ask.q, &headers, &peer).await;
        }
        let title = if ask.q.is_empty() {
            "Explore verified Lean theorems".to_string()
        } else {
            format!("Explore: {}", util::clip(&ask.q, 60))
        };
        let mut meta = Meta::new(
            &st,
            "/explore",
            &title,
            "Search and browse the Lean results QED has verified: by name, by words in the statement or docstring, by field, status and date, newest or most used first.",
        );
        if ask != Ask::default() || after.is_some() {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        let mut keep: Vec<(&'static str, String)> = Vec::new();
        if !ask.filters.fields.is_empty() {
            keep.push(("field", ask.filters.fields.join(",")));
        }
        if let Some(s) = &ask.filters.status {
            keep.push(("status", s.clone()));
        }
        if let Some(d) = ask.filters.since {
            keep.push(("since", d.to_string()));
        }
        if let Some(o) = ask.sort.filter(|o| *o != Order::Best) {
            keep.push(("sort", o.as_str().to_string()));
        }
        let page_view = ExplorePage {
            meta,
            chrome: Chrome::new(&st, "explore"),
            q: ask.q.clone(),
            keep,
            body: body.render().unwrap_or_default(),
        };
        Ok(html(&page_view, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/explore"))
}

#[derive(Deserialize)]
pub struct Searched {
    pub q: String,
}

/// `POST /explore/searches`: `site.js` reports a search the reader typed and then stayed on. It is
/// counted when it finds a listed theorem.
pub async fn searched(
    State(st): State<Shared>,
    headers: HeaderMap,
    peer: Peer,
    Form(s): Form<Searched>,
) -> Response {
    let ip = client_ip(&headers, peer.0, st.cfg.trust_proxy);
    if !st.limiter.hit(ratelimit::READ, &ip).allowed {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    }
    let q: String = s.q.chars().take(300).collect();
    if explore::search_key(&q).is_some() && !is_bot(&headers) {
        match search::search(&st.db, &q, &search::Filters::default(), None, 1).await {
            Ok(found) if !found.rows.is_empty() && !found.partial => {
                count_search(&st, &q, &headers, &peer).await
            }
            Ok(_) => {}
            Err(e) => tracing::warn!(error = %e, "checking a counted search failed"),
        }
    }
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_word_starts_only() {
        let terms = vec!["prime".to_string(), "le".to_string()];
        assert_eq!(
            marked("Nat.Prime.two_le", &terms, true),
            "Nat.<wbr><mark>Prime</mark>.<wbr>two_<wbr><mark>le</mark>"
        );
        assert_eq!(marked("multiple <b>", &terms, false), "multiple &lt;b&gt;");
        assert_eq!(marked("isPrime", &terms, false), "is<mark>Prime</mark>");
    }

    #[test]
    fn splits_statements() {
        assert_eq!(
            split_statement("{p : ℕ} (hp : p.Prime) : 2 ≤ p"),
            (Some("{p : ℕ} (hp : p.Prime)"), "2 ≤ p")
        );
        assert_eq!(
            split_statement("∀ n : ℕ, n + 0 = n"),
            (None, "∀ n : ℕ, n + 0 = n")
        );
        assert_eq!(
            split_statement("(f : α → β) : f = f"),
            (Some("(f : α → β)"), "f = f")
        );
        assert_eq!(split_statement("(x : ℕ) := 3"), (None, "(x : ℕ) := 3"));
    }

    #[test]
    fn reads_the_address() {
        let ask = Ask::from(&ExploreQuery {
            q: Some(" prime ".into()),
            field: Some("physics,nonsense,mathematics/algebra".into()),
            status: Some("failed".into()),
            since: Some("30".into()),
            sort: Some("used".into()),
            ..Default::default()
        });
        assert_eq!(ask.q, "prime");
        assert_eq!(ask.filters.fields, vec!["mathematics/algebra", "physics"]);
        assert_eq!(ask.filters.status, None);
        assert_eq!(ask.filters.since, Some(30));
        assert_eq!(ask.order(), Order::Used);
        assert_eq!(
            ask.href(),
            "/explore?q=prime&field=mathematics%2Falgebra%2Cphysics&since=30&sort=used"
        );
        // An area replaces its field, a field its areas.
        assert!(
            ask.toggle_field("physics/relativity")
                .contains("field=mathematics%2Falgebra%2Cphysics%2Frelativity")
        );
        assert!(
            ask.toggle_field("mathematics")
                .contains("field=mathematics%2Cphysics")
        );
        assert_eq!(Ask::default().order(), Order::New);
        assert_eq!(
            Ask {
                sort: Some(Order::Best),
                ..Ask::default()
            }
            .order(),
            Order::New
        );
    }

    #[test]
    fn says_why_a_result_is_conditional() {
        assert_eq!(
            condition(&["propext".into(), "Lean.ofReduceBool".into()]).as_deref(),
            Some("Uses native_decide")
        );
        assert_eq!(
            condition(&["Foo.bar._native.native_decide.ax_1_1".into()]).as_deref(),
            Some("Uses native_decide")
        );
        assert_eq!(condition(&["Classical.choice".into()]), None);
        assert_eq!(
            condition(&["My.axiom".into()]).as_deref(),
            Some("Uses the axiom My.axiom")
        );
    }
}
