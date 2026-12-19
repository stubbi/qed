//! Browse dependencies of theorems in an exact published native revision.

use askama::Template;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use qed_core::db::native;
use qed_core::db::native_graph::{self, Graph, ProofLink};
use uuid::Uuid;

use crate::api::ApiError;
use crate::filters;
use crate::pages::{Chrome, Meta, PageError, html};
use crate::state::Shared;
use crate::util;

/// The page of theorem `name` in release `release` of the QED project at `address`: the
/// theorem's address with the release pinned.
pub(crate) fn path(address: &str, release: Uuid, name: &str) -> String {
    format!(
        "{}?release={release}",
        qed_core::address::theorem_path(address, name)
    )
}

pub(crate) async fn load(state: &Shared, release: Uuid, name: &str) -> Result<Graph, ApiError> {
    native_graph::get(&state.db, release, name)
        .await?
        .ok_or_else(|| {
            ApiError::not_found(
                "QED could not find this theorem in the release.",
                "Open a theorem from the published revision.",
            )
        })
}

pub(crate) async fn get_api(
    State(state): State<Shared>,
    Path((release, name)): Path<(Uuid, String)>,
) -> Result<Json<Graph>, ApiError> {
    Ok(Json(load(&state, release, &name).await?))
}

struct Neighbor {
    name: String,
    href: String,
    status: &'static str,
}

fn status(withdrawn: bool, listed_status: &str) -> &'static str {
    match (withdrawn, listed_status) {
        (true, _) => "Withdrawn",
        (false, "verified") => "Verified",
        (false, _) => "Conditional",
    }
}

fn neighbors(
    address: &str,
    release: Uuid,
    proofs: Vec<ProofLink>,
    withdrawn: bool,
) -> Vec<Neighbor> {
    proofs
        .into_iter()
        .map(|proof| Neighbor {
            href: path(address, release, &proof.name),
            status: status(withdrawn, &proof.status),
            name: proof.name,
        })
        .collect()
}

#[derive(Template)]
#[template(path = "proof_graph.html")]
struct ProofPage {
    chrome: Chrome,
    meta: Meta,
    release_path: String,
    source_path: String,
    evidence_path: String,
    account: String,
    /// The published proof's name, after the account.
    release: String,
    name: String,
    statement: String,
    axioms: Vec<String>,
    status: &'static str,
    withdrawn: bool,
    verified_date: String,
    verified_at: String,
    uses: Vec<Neighbor>,
    used_by: Vec<Neighbor>,
}

/// `/r/{release}/theorems/{name}`: the old address of a released theorem moves to its page at
/// the project's address (308).
pub(crate) async fn moved(
    State(state): State<Shared>,
    Path((release, name)): Path<(Uuid, String)>,
) -> Response {
    let old = format!("/r/{release}/theorems/{}", util::seg(&name));
    match native::release_address(&state.db, release).await {
        Ok(Some(address)) => crate::moved(&path(&address, release, &name)),
        Ok(None) => PageError::not_found(
            "QED could not find this release.",
            "Use the published release link.",
        )
        .render(&state, &old),
        Err(error) => PageError::Db(error).render(&state, &old),
    }
}

/// The page of theorem `name` in release `release` of the QED project at `address`.
pub(crate) async fn page(
    state: &Shared,
    address: &str,
    release: Uuid,
    name: &str,
    as_markdown: bool,
) -> Response {
    let canonical = path(address, release, name);
    let graph = match load(state, release, name).await {
        Ok(graph) => graph,
        Err(error) if error.status == StatusCode::NOT_FOUND => {
            return PageError::not_found(error.message, error.next).render(state, &canonical);
        }
        Err(error) => return error.into_response(),
    };
    let release_path = crate::native::release_path(address, release);
    let place = format!("{}/{}", graph.account, graph.project);
    let day = crate::util::day(&graph.verified_at);
    let standing = match status(graph.withdrawn, &graph.theorem.status) {
        "Verified" => format!("verified by QED on {day}"),
        "Conditional" => format!("verified by QED on {day}, with conditions"),
        _ => format!("withdrawn, verified by QED on {day}"),
    };
    let description = format!(
        "{} in {place}, {standing}. The exact Lean statement and the results it uses.",
        graph.theorem.name
    );
    let mut meta = Meta::new(state, &canonical, &graph.theorem.name, &description)
        .in_context(&place)
        .ld(serde_json::json!({
            "@type": "SoftwareSourceCode",
            "name": graph.theorem.name,
            "description": description,
            "programmingLanguage": "Lean 4",
            "url": state.cfg.url(&canonical),
            "isPartOf": state.cfg.url(&release_path),
        }));
    if graph.withdrawn {
        meta = meta.noindex();
    }
    meta.markdown = Some(crate::native::markdown_path(&canonical));
    let robots = graph.withdrawn.then_some("noindex, follow");
    let page = ProofPage {
        meta,
        chrome: Chrome::new(state, ""),
        source_path: format!("/r/{release}/source.json"),
        evidence_path: format!("/api/v1/native/releases/{release}"),
        release_path,
        account: graph.account,
        release: graph.project,
        name: graph.theorem.name,
        statement: graph.theorem.statement,
        axioms: graph.theorem.axioms,
        status: status(graph.withdrawn, &graph.theorem.status),
        withdrawn: graph.withdrawn,
        verified_date: graph.verified_at.date_naive().to_string(),
        verified_at: graph.verified_at.to_rfc3339(),
        uses: neighbors(address, release, graph.uses, graph.withdrawn),
        used_by: neighbors(address, release, graph.used_by, graph.withdrawn),
    };
    if as_markdown {
        return crate::pages::markdown(proof_markdown(state, &page), &page.meta.canonical, robots);
    }
    html(&page, robots)
}

/// The Markdown copy of a theorem page in a release, for agents.
fn proof_markdown(state: &Shared, p: &ProofPage) -> String {
    let mut md = format!("# {}\n\n", p.name);
    md.push_str(&format!(
        "In {} / {}. Status: {}, verified by QED on {}.",
        p.account,
        p.release,
        p.status.to_lowercase(),
        p.verified_date
    ));
    if p.withdrawn {
        md.push_str(
            " A later verification rejected this revision. Its source and evidence stay available.",
        );
    }
    md.push_str("\n\nQED checked this Lean statement. It did not check whether the statement means what its authors or any informal text say.\n\n");
    md.push_str(&format!(
        "## Statement\n\n{}\n\n",
        crate::render::md_fence("lean", &p.statement)
    ));
    md.push_str(&format!(
        "## Axioms\n\n{}\n\n",
        if p.axioms.is_empty() {
            "None.".to_string()
        } else {
            p.axioms.join(", ")
        }
    ));
    for (heading, links) in [("Uses", &p.uses), ("Used by", &p.used_by)] {
        md.push_str(&format!("## {heading}\n\n"));
        if links.is_empty() {
            md.push_str("No other published theorem of this revision.\n\n");
            continue;
        }
        for l in links {
            md.push_str(&format!(
                "- [{}]({}): {}\n",
                crate::render::md_link_text(&l.name),
                state.cfg.url(&crate::native::markdown_path(&l.href)),
                l.status.to_lowercase()
            ));
        }
        md.push('\n');
    }
    md.push_str(&format!(
        "## Evidence\n\n- Release: {}\n- Source: {}\n- Evidence: {}\n",
        state.cfg.url(&p.release_path),
        state.cfg.url(&p.source_path),
        state.cfg.url(&p.evidence_path)
    ));
    md
}
