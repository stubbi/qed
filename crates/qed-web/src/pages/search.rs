//! `/search`: registry search, with PISA's declaration search mapped onto listed theorems when a
//! checker is configured.

use std::collections::HashMap;

use askama::Template;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use qed_core::read::theorems::{self, RecentKey, Sort};
use qed_core::read::{fields, query, registry, search, stats};
use serde::Deserialize;

use super::{Chrome, Meta, PageError, PageResult, Row, html};
use crate::api;
use crate::state::Shared;
use crate::util;

const PAGE: i64 = 25;

#[derive(Deserialize, Default, Clone)]
pub struct SearchQuery {
    pub q: Option<String>,
    pub project: Option<String>,
    pub field: Option<String>,
    pub status: Option<String>,
    /// Constants the statement must mention, comma-separated.
    pub mentions: Option<String>,
    /// Axioms the theorem must rest on, comma-separated.
    pub axiom: Option<String>,
    /// Where the page starts: the cursor of the previous page's last result.
    pub after: Option<String>,
    /// `1` returns only the results fragment, for the search-as-you-type script.
    pub partial: Option<String>,
    /// `statement` asks "has this been proved already?" for `statement`.
    pub mode: Option<String>,
    pub statement: Option<String>,
}

/// The answer to "has this been proved already?".
pub struct Found {
    pub answer: String,
    pub exact: Vec<(Row, &'static str)>,
    pub similar: Vec<Row>,
    /// Theorems that state the negation of the statement.
    pub disproved: Vec<Row>,
}

/// Does a search look like a Lean statement rather than words?
fn looks_like_statement(q: &str) -> bool {
    let t = q.trim_start();
    t.starts_with("theorem ")
        || t.starts_with("lemma ")
        || (t.contains(" : ")
            && t.chars()
                .any(|c| matches!(c, '=' | '≤' | '<' | '→' | '↔' | '∀' | '∃' | '¬')))
}

async fn find(st: &Shared, text: &str) -> Result<Found, sqlx::Error> {
    let m = search::find_statement(&st.db, Some(text), None, None, 10).await?;
    let mut exact: Vec<(Row, &'static str)> = m
        .by_hash
        .iter()
        .map(|r| (Row::from(r), "same type"))
        .collect();
    exact.extend(m.by_shape.iter().map(|r| (Row::from(r), "same statement")));
    let similar: Vec<Row> = m
        .similar
        .iter()
        .map(|(r, score)| {
            let mut row = Row::from(r);
            row.extra = Some(format!("score {score:.2}"));
            row
        })
        .collect();
    Ok(Found {
        answer: crate::api::answer_text(&m, true),
        exact,
        similar,
        disproved: m.disproved.iter().map(Row::from).collect(),
    })
}

#[derive(Template)]
#[template(path = "search.html")]
pub struct SearchPage {
    pub meta: Meta,
    pub chrome: Chrome,
    /// What the box shows: the words, or the text as typed when it did not parse.
    pub q: String,
    pub project: String,
    pub field: String,
    pub status: String,
    /// The `mentions` and `axiom` filters in force, carried by the form to the next search.
    pub mentions: String,
    pub axiom: String,
    pub projects: Vec<(String, String)>,
    pub fields: Vec<(String, String)>,
    pub results: Results,
    pub statement_mode: bool,
    pub statement: String,
    pub found: Option<Found>,
    /// Whether search by meaning runs: only with a Lean checker configured.
    pub by_meaning: bool,
}

/// A filter in force, with the address of the same search without it.
pub struct Chip {
    pub label: String,
    pub remove: String,
}

/// Why a search was refused, as the page shows it under the box.
pub struct Refused {
    pub message: String,
    pub next: String,
    /// Whether the text in the box is at fault (rather than a filter of the address).
    pub in_box: bool,
}

#[derive(Template)]
#[template(path = "parts/results.html")]
pub struct Results {
    pub searched: bool,
    pub count: String,
    pub rows: Vec<Row>,
    pub semantic: Vec<Row>,
    pub semantic_note: Option<String>,
    pub prev: Option<String>,
    pub next: Option<String>,
    pub chips: Vec<Chip>,
    pub error: Option<Refused>,
    /// With `mentions:`: how many listed theorems it could not search.
    pub unsearched: Option<String>,
    /// The page came from a walk that stopped at its bound: it may be short or empty, and the
    /// next page reads on.
    pub walked: bool,
    /// The text reads as a Lean statement, so qualifiers in it were read as words.
    pub read_as_words: bool,
}

/// The address of a search: its words and its filters as parameters, in a fixed order.
pub fn address(words: &str, f: &query::Filters) -> String {
    let mut a = format!("/search?q={}", util::q(words));
    for (k, v) in f.params() {
        a.push_str(&format!("&{k}={}", util::q(&v)));
    }
    a
}

/// How a filter reads on the page.
fn chip_label(a: &query::Active) -> String {
    match a.key {
        query::Key::Project => format!("Project: {}", a.value),
        query::Key::Field => format!(
            "Field: {}",
            fields::field(&a.value).map(|f| f.name).unwrap_or(&a.value)
        ),
        query::Key::Status => format!("Status: {}", a.value),
        query::Key::Mentions => format!("Statement mentions {}", a.value),
        query::Key::Axiom => format!("Rests on {}", a.value),
    }
}

/// One line that says what a result matched, from what QED stored for it.
pub fn matched_text(m: &query::Matched) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    match m.name {
        Some(query::NameMatch::Exact) => parts.push("the name".into()),
        Some(query::NameMatch::Prefix) => parts.push("the start of the name".into()),
        Some(query::NameMatch::LastPart) => parts.push("the last part of the name".into()),
        None => {}
    }
    for w in &m.words {
        parts.push(format!("{} in {}", w.word, w.r#in.join(", ")));
    }
    if !m.mentions.is_empty() {
        parts.push(format!("statement mentions {}", m.mentions.join(", ")));
    }
    if !m.axioms.is_empty() {
        parts.push(format!("rests on {}", m.axioms.join(", ")));
    }
    (!parts.is_empty()).then(|| format!("Matched: {}.", parts.join("; ")))
}

fn refused(r: api::SearchRefusal) -> Result<Refused, sqlx::Error> {
    Ok(match r {
        api::SearchRefusal::Query(e) => {
            // The page's own next step where the API's names an endpoint.
            let next = match e.key {
                Some(query::Key::Field) => "Field ids look like mathematics/number-theory. /f lists them.".to_string(),
                Some(query::Key::Status) if e.at.is_none() => "Choose verified or conditional. Theorems that are pending, failed, incomplete or unchecked are not listed.".to_string(),
                _ => e.next,
            };
            // In the box, a field is suggested as the qualifier the person can type.
            let field_in_box = e.key == Some(query::Key::Field) && e.at.is_some();
            Refused {
                in_box: e.at.is_some(),
                message: e.message,
                next: match e.did_you_mean.first() {
                    Some(d) if field_in_box => format!("Did you mean field:{d}? {next}"),
                    Some(d) => format!("Did you mean {d}? {next}"),
                    None => next,
                },
            }
        }
        api::SearchRefusal::UnknownProject { slug, at, near } => Refused {
            in_box: at.is_some(),
            message: format!("QED has no project {slug}{}.", query::QueryError::place(at)),
            next: match near.first() {
                Some(n) => format!("Did you mean project:{n}? /p lists every project."),
                None => "/p lists every project.".into(),
            },
        },
        api::SearchRefusal::BadProject(e) => Refused {
            in_box: false,
            message: e.message,
            next: "/p lists every project.".into(),
        },
        api::SearchRefusal::NotReady => Refused {
            in_box: false,
            message: api::NOT_READY.into(),
            next: "Try again in a few minutes, or remove the constants and axioms.".into(),
        },
        api::SearchRefusal::Db(e) => return Err(e),
    })
}

/// The `mentions` and `axiom` parameters of the address, each checked to be a list of names.
fn address_lists(
    mentions: Option<&str>,
    axiom: Option<&str>,
) -> Result<(Vec<String>, Vec<String>), api::SearchRefusal> {
    let read = |v: Option<&str>, key| {
        v.map(|v| query::Filters::list_param(key, v))
            .unwrap_or(Ok(vec![]))
    };
    Ok((
        read(mentions, query::Key::Mentions)?,
        read(axiom, query::Key::Axiom)?,
    ))
}

pub async fn get(State(st): State<Shared>, Query(q): Query<SearchQuery>) -> Response {
    // How the search could read less, once it is read: a search the database stops says so.
    let mut narrowing = api::Narrowing::default();
    let r: PageResult = async {
        let statement_mode = q.mode.as_deref() == Some("statement");
        let partial = q.partial.as_deref() == Some("1");
        let statement = q.statement.clone().unwrap_or_default().chars().take(20_000).collect::<String>();
        // The whole text is parsed or refused, never cut: a cut could change a qualifier's value.
        // A refused text stays in the box, up to 1,000 characters.
        let full = q.q.clone().unwrap_or_default();
        let length = full.chars().count();
        let text = full.chars().take(1_000).collect::<String>();
        let nonempty = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(String::from);
        let (project_p, field_p, status_p) = (nonempty(&q.project), nonempty(&q.field), nonempty(&q.status));
        let (mentions_p, axiom_p) = (nonempty(&q.mentions), nonempty(&q.axiom));
        // The box and the form's lists: what someone just typed in the box wins over a list.
        let (search, mut error) = if statement_mode {
            (None, None)
        } else if length > api::MAX_QUERY {
            (
                None,
                Some(Refused {
                    in_box: true,
                    message: format!("The search holds {} characters; QED reads at most {}.", util::n(length as i64), api::MAX_QUERY),
                    next: "Shorten it to a Lean name, a few words and qualifiers.".into(),
                }),
            )
        } else {
            let read = async {
                let (mentions, axioms) = address_lists(mentions_p.as_deref(), axiom_p.as_deref())?;
                let params = api::FilterParams {
                    project: project_p.as_deref(),
                    field: field_p.as_deref(),
                    status: status_p.as_deref(),
                    mentions: &mentions,
                    axiom: &axioms,
                };
                api::read_search(&st, &text, params, query::Conflict::QualifierWins).await
            };
            match read.await {
                Ok(s) => (Some(s), None),
                Err(e) => (None, Some(refused(e)?)),
            }
        };
        let filters = search.as_ref().map(|s| s.filters.clone()).unwrap_or_default();
        let words = search.as_ref().map(|s| s.parsed.words.clone()).unwrap_or_default();
        narrowing = api::Narrowing::of(&words, &filters);
        // Qualifiers typed in the box move to the address, where the form's lists and the
        // removable filters read them.
        if let Some(s) = &search
            && !partial
            && !s.parsed.qualifiers.is_empty()
        {
            return Ok(axum::response::Redirect::to(&address(&words, &filters)).into_response());
        }
        let found = if statement_mode && !statement.trim().is_empty() {
            Some(find(&st, &statement).await?)
        } else if !statement_mode && looks_like_statement(&words) {
            Some(find(&st, &words).await?).filter(|f| !f.exact.is_empty() || !f.disproved.is_empty())
        } else {
            None
        };
        let searched = search.is_some() && (!words.trim().is_empty() || filters.any());
        let after = q.after.clone().filter(|a| !a.is_empty());
        let first_page = after.is_none();
        let mut matched: HashMap<uuid::Uuid, query::Matched> = HashMap::new();
        // A walk that read its stretch of theorems by date without filling the page.
        let mut walked = false;
        // Words or a name: ranked matches. Filters alone: the newest verified theorems.
        let (rows, count, next) = if !searched {
            (vec![], String::new(), None)
        } else if !words.trim().is_empty() {
            let r = search::search(&st.db, &words, &filters, after.as_deref().and_then(search::SearchKey::decode), PAGE).await?;
            matched = r.matched;
            let count = if r.capped {
                format!("More than {} verified theorems match. Add a word, or choose a project or a field, to narrow them.", util::n(search::MATCH_CAP))
            } else if r.partial && r.total > 0 {
                format!("No verified theorem matches every word. {} match some of them.", util::n(r.total))
            } else if r.total == 0 && first_page {
                "No verified theorem matches.".to_string()
            } else {
                format!("{} verified theorem{} match{}.", util::n(r.total), if r.total == 1 { "" } else { "s" }, if r.total == 1 { "es" } else { "" })
            };
            (r.rows, count, r.next.map(|k| k.encode()))
        } else {
            let page = theorems::date_page_within(&st.db, &filters, Sort::FirstVerified, after.as_deref().and_then(RecentKey::decode), PAGE + 1, st.cfg.list_bounds).await?;
            let more = page.rows.len() as i64 > PAGE;
            walked = page.resume.is_some() && !more;
            let rows: Vec<_> = page.rows.into_iter().take(PAGE as usize).collect();
            let next = if more {
                rows.last().and_then(|r| RecentKey::of(r, Sort::FirstVerified)).map(|k| k.encode())
            } else {
                page.resume.map(|k| k.encode())
            };
            if filters.reads_declarations() {
                let ids: Vec<uuid::Uuid> = rows.iter().map(|r| r.id).collect();
                matched = query::explain(&st.db, &ids, &[], &filters).await?;
            }
            let narrowed = filters.status.is_some() || filters.reads_declarations();
            let project = search.as_ref().and_then(|s| s.project.as_ref());
            let total = match (project, filters.field.as_deref(), narrowed) {
                (Some(p), None, false) => Some(p.theorems),
                (None, Some(f), false) => Some(stats::field(&st.db, f).await?),
                _ => None,
            };
            let count = match total {
                Some(n) => format!("{}, newest first.", util::plural(n, "verified theorem", "verified theorems")),
                None if walked => {
                    let narrowed = filters.project.is_some() || filters.field.is_some() || filters.status.is_some();
                    let mut line = format!(
                        "{} of the next {} verified theorems by date{} match. The next page goes on with older ones.",
                        if rows.is_empty() { "None".to_string() } else { util::n(rows.len() as i64) },
                        util::n(st.cfg.list_bounds.walk),
                        if narrowed { " that pass the other filters" } else { "" }
                    );
                    if rows.is_empty() && filters.project.is_none() && filters.field.is_none() {
                        line.push_str(" Choose a project or a field to reach older matches sooner.");
                    }
                    line
                }
                None if rows.is_empty() && first_page => "No verified theorem matches.".to_string(),
                None if rows.is_empty() => "No more verified theorems match.".to_string(),
                None => "Verified theorems, newest first.".to_string(),
            };
            (rows, count, next)
        };
        // Nothing found with a constant or axiom no listed theorem has: say which.
        if rows.is_empty()
            && first_page
            && !walked
            && let Some(s) = &search
            && let Some(e) = api::unknown_name(&st, s).await?
        {
            error = Some(refused(api::SearchRefusal::Query(e))?);
        }
        // One theorem with exactly the name asked for: go to it.
        let exact: Vec<&theorems::TheoremRow> = rows.iter().filter(|r| r.name == words.trim()).collect();
        if first_page && !statement_mode && !partial && exact.len() == 1 {
            return Ok(axum::response::Redirect::to(&util::slug_path(&exact[0].slug)).into_response());
        }
        // PISA's semantic hits that QED lists and the registry search did not already return.
        let mut semantic = Vec::new();
        let mut semantic_note = None;
        if first_page && error.is_none() && words.trim().len() >= 3 && st.pisa.configured() {
            match st.pisa.search(&words, 10).await {
                Ok(hits) => {
                    let names: Vec<String> = hits.into_iter().map(|h| h.name).filter(|n| !rows.iter().any(|r| &r.name == n)).collect();
                    semantic = search::by_exact_names(&st.db, &names, &filters).await?;
                    if st.pisa.is_fake() && !semantic.is_empty() {
                        semantic_note = Some("These come from the fake PISA search used in development.".into());
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "PISA search failed");
                    semantic_note = Some("Search by meaning is not available right now. The results above match names and words.".into());
                }
            }
        }
        let unsearched = if searched && !filters.mentions.is_empty() {
            let n = query::unsearched(&st.db, filters.project.as_deref()).await?;
            (n > 0).then(|| format!(
                "{} recorded before QED kept the constants of statements. mentions: does not search them until QED records them again.",
                util::plural(n, "verified theorem was", "verified theorems were")
            ))
        } else {
            None
        };
        let base = address(&words, &filters);
        // A refused search keeps the address's own filters: each that reads has a chip that
        // removes it, and the form sends the lists again as given.
        // Each address list is read on its own: a list that does not read has a chip of its own,
        // with its text, that removes it, and the form never sends it again.
        let refused_page = search.is_none() && !statement_mode;
        let read_list = |v: &Option<String>, key| v.as_deref().map(|v| query::Filters::list_param(key, v));
        let (mentions_read, axiom_read) = if refused_page {
            (read_list(&mentions_p, query::Key::Mentions), read_list(&axiom_p, query::Key::Axiom))
        } else {
            (None, None)
        };
        let (chip_words, chip_filters) = if refused_page {
            let kept = query::Filters {
                project: project_p.clone(),
                field: field_p.clone().map(|f| f.to_ascii_lowercase()).filter(|f| fields::field(f).is_some()),
                status: status_p.clone().map(|s| s.to_ascii_lowercase()).filter(|s| qed_core::read::LISTED.contains(&s.as_str())),
                mentions: mentions_read.clone().and_then(Result::ok).unwrap_or_default(),
                axioms: axiom_read.clone().and_then(Result::ok).unwrap_or_default(),
                ..Default::default()
            };
            (text.clone(), kept)
        } else {
            (words.clone(), filters.clone())
        };
        let mut chips: Vec<Chip> = chip_filters
            .active()
            .iter()
            .map(|a| Chip { label: chip_label(a), remove: address(&chip_words, &chip_filters.without(a)) })
            .collect();
        // Each chip of a list that does not read removes that list alone: another list that does
        // not read stays in the address, and its message shows next.
        let bad = |read: &Option<Result<Vec<String>, query::QueryError>>, raw: &Option<String>| match (read, raw) {
            (Some(Err(_)), Some(raw)) => Some(raw.clone()),
            _ => None,
        };
        let (bad_mentions, bad_axiom) = (bad(&mentions_read, &mentions_p), bad(&axiom_read, &axiom_p));
        for (raw, what, other) in [
            (&bad_mentions, "Statement mentions", bad_axiom.as_ref().map(|a| ("axiom", a))),
            (&bad_axiom, "Rests on", bad_mentions.as_ref().map(|m| ("mentions", m))),
        ] {
            if let Some(raw) = raw {
                let mut remove = address(&chip_words, &chip_filters);
                if let Some((key, value)) = other {
                    remove.push_str(&format!("&{key}={}", util::q(value)));
                }
                chips.push(Chip { label: format!("{what} {} (not read)", util::clip(raw, 80)), remove });
            }
        }
        let results = Results {
            searched: searched || error.is_some(),
            count,
            rows: rows
                .iter()
                .map(|r| {
                    let mut row = Row::from(r);
                    row.matched = matched.get(&r.id).and_then(matched_text);
                    row
                })
                .collect(),
            semantic: semantic.iter().map(Row::from).collect(),
            semantic_note,
            prev: (!first_page).then(|| base.clone()),
            next: next.map(|n| format!("{base}&after={}", util::q(&n))),
            chips,
            error,
            unsearched,
            walked,
            read_as_words: searched && query::qualifiers_read_as_words(&words),
        };
        if partial {
            let body = results.render().unwrap_or_default();
            return Ok((
                [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"), (axum::http::header::CACHE_CONTROL, "no-cache")],
                [("x-robots-tag", "noindex")],
                body,
            )
                .into_response_parts());
        }
        let title = if statement_mode {
            "Has this been proved already?".to_string()
        } else if words.trim().is_empty() {
            "Search".to_string()
        } else {
            format!("Search: {}", util::clip(&words, 60))
        };
        let mut meta = Meta::new(&st, "/search", &title, if st.pisa.configured() {
            "Search the theorems QED has verified by Lean name, by words in the statement or docstring, by the constants a statement mentions, or by meaning. Paste a Lean statement to see whether QED has verified it already."
        } else {
            "Search the theorems QED has verified by Lean name, by words in the statement or docstring, or by the constants a statement mentions. Paste a Lean statement to see whether QED has verified it already."
        });
        if statement_mode {
            meta.canonical = st.cfg.url("/search?mode=statement");
        }
        if results.searched || found.is_some() || statement_mode {
            meta = meta.noindex();
        }
        let robots = meta.robots;
        let projects: Vec<(String, String)> = registry::projects(&st.db, None).await?.into_iter().map(|p| (p.slug, p.name)).collect();
        let page_view = SearchPage {
            meta,
            chrome: Chrome::new(&st, "search", vec![]),
            // A query that did not parse stays in the box as typed, so it can be fixed.
            q: if search.is_some() { words } else { text },
            // The address's project in any letter case selects its option, so that the next
            // search keeps it.
            project: {
                let p = filters.project.clone().or(project_p).unwrap_or_default();
                projects.iter().find(|(slug, _)| slug.eq_ignore_ascii_case(&p)).map(|(slug, _)| slug.clone()).unwrap_or(p)
            },
            field: filters.field.clone().or(field_p).unwrap_or_default().to_ascii_lowercase(),
            status: filters.status.clone().or(status_p).unwrap_or_default().to_ascii_lowercase(),
            // A refused search sends again the lists that read, never one that did not.
            mentions: if refused_page { chip_filters.mentions.join(",") } else { filters.mentions.join(",") },
            axiom: if refused_page { chip_filters.axioms.join(",") } else { filters.axioms.join(",") },
            projects,
            fields: fields::FIELDS.iter().map(|f| (f.id.to_string(), if f.is_top() { f.name.to_string() } else { format!("  {}", f.name) })).collect(),
            results,
            statement_mode,
            statement,
            found,
            by_meaning: st.pisa.configured(),
        };
        Ok(html(&page_view, robots))
    }
    .await;
    let r = r.map_err(|e| match e {
        PageError::Db(db) if crate::metrics::is_statement_timeout(&db) => match narrowing.steps() {
            Some(steps) => {
                crate::metrics::stopped(
                    crate::metrics::Stop::Statement,
                    crate::metrics::Surface::Page,
                    &db,
                );
                PageError::SearchStopped {
                    after: api::duration(st.cfg.statement_timeout_ms),
                    steps: steps.page,
                }
            }
            None => PageError::Db(db),
        },
        e => e,
    });
    r.unwrap_or_else(|e| e.render(&st, "/search"))
}

trait IntoParts {
    fn into_response_parts(self) -> Response;
}

impl<A, B, C> IntoParts for (A, B, C)
where
    (A, B, C): IntoResponse,
{
    fn into_response_parts(self) -> Response {
        IntoResponse::into_response(self)
    }
}
