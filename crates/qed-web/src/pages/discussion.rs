//! `/d/{id}`: a discussion on a result, and the forms that start one and reply. Only signed-in
//! accounts post, a limited number an hour. A discussion never changes a verdict, and its pages
//! are not indexed: what people write there is not what QED verified.

use askama::Template;
use axum::Form;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Redirect, Response};
use qed_core::db::discussions;
use qed_core::read::theorems;
use serde::Deserialize;

use super::{Chrome, Meta, PageError, PageResult, html};
use crate::filters;
use crate::state::Shared;
use crate::util;

/// A discussion in a list.
pub struct ThreadRow {
    pub href: String,
    pub title: String,
    pub meta: String,
}

impl ThreadRow {
    pub fn from(t: &discussions::Thread) -> ThreadRow {
        ThreadRow {
            href: format!("/d/{}", t.id),
            title: t.title.clone(),
            meta: format!(
                "@{} · {} · {}",
                t.author,
                util::plural(t.comments, "comment", "comments"),
                util::day(&t.updated_at)
            ),
        }
    }
}

pub struct CommentView {
    pub id: i64,
    pub author: String,
    pub date: String,
    pub date_iso: String,
    pub paragraphs: Vec<String>,
}

#[derive(Template)]
#[template(path = "discussion.html")]
pub struct DiscussionPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub id: i64,
    pub title: String,
    pub theorem: (String, String),
    pub comments: Vec<CommentView>,
    /// Links to the earlier and the later comments, when there are any.
    pub earlier: Option<String>,
    pub later: Option<String>,
}

/// Comments on one page of a discussion.
const PER_PAGE: i64 = 100;

#[derive(Deserialize, Default)]
pub struct Paging {
    after: Option<i64>,
    before: Option<i64>,
    last: Option<String>,
}

pub async fn get(
    State(st): State<Shared>,
    Path(id): Path<String>,
    Query(p): Query<Paging>,
) -> Response {
    let r: PageResult = async {
        let missing = || {
            PageError::not_found(
                "QED has no discussion with this number",
                "Discussions are linked from the results they are about.",
            )
        };
        let id: i64 = id.parse().map_err(|_| missing())?;
        let t = discussions::thread(&st.db, id).await?.ok_or_else(missing)?;
        let theorem: Option<(String, String)> = sqlx::query_as(
            "select t.name, p.address from theorems t join projects p on p.id = t.project_id
             where t.id = $1 and t.visibility = 'public' and p.visibility = 'public'",
        )
        .bind(t.theorem_id)
        .fetch_optional(&st.db)
        .await?;
        let (name, address) = theorem.ok_or_else(missing)?;
        let window = match (p.after, p.before, p.last.is_some()) {
            (Some(a), _, _) => discussions::Window::After(a),
            (None, Some(b), _) => discussions::Window::Before(b),
            (None, None, true) => discussions::Window::Last,
            _ => discussions::Window::First,
        };
        let (rows, earlier, later) = discussions::comments(&st.db, id, window, PER_PAGE).await?;
        let earlier = earlier
            .then(|| rows.first().map(|c| format!("/d/{id}?before={}", c.id)))
            .flatten();
        let later = later
            .then(|| rows.last().map(|c| format!("/d/{id}?after={}", c.id)))
            .flatten();
        let comments = rows
            .into_iter()
            .map(|c| CommentView {
                id: c.id,
                author: c.author,
                date: util::when(&c.created_at),
                date_iso: util::rfc3339(&c.created_at),
                paragraphs: c
                    .body
                    .split("\n\n")
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect(),
            })
            .collect();
        let path = format!("/d/{id}");
        let page = DiscussionPage {
            meta: Meta::new(
                &st,
                &path,
                &format!("{} · Discussion on {name}", t.title),
                &format!("A discussion on {name}. Discussions never change QED's verdicts."),
            )
            .noindex(),
            chrome: Chrome::new(&st, "discussion"),
            id,
            title: t.title,
            theorem: (
                name.clone(),
                qed_core::address::theorem_path(&address, &name),
            ),
            comments,
            earlier,
            later,
        };
        Ok(html(&page, Some("noindex")))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/d"))
}

fn private(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

#[derive(Deserialize)]
pub struct Start {
    theorem: String,
    title: String,
    body: String,
}

/// The account posting, or where to send someone who may not post now.
async fn poster(
    st: &Shared,
    headers: &HeaderMap,
) -> Result<qed_core::db::native::Account, Response> {
    if crate::workspace::verify_origin(st, headers).is_err() {
        return Err(private(Redirect::to("/auth").into_response()));
    }
    let Some(account) = crate::auth::current(st, headers).await else {
        return Err(private(Redirect::to("/auth").into_response()));
    };
    match discussions::recent(&st.db, account.id).await {
        Ok(n) if n < discussions::PER_HOUR => Ok(account),
        Ok(_) => Err(PageError::not_found(
            "You posted a lot in the past hour",
            "Wait a little, then post again.",
        )
        .render(st, "/d")),
        Err(e) => Err(PageError::from(e).render(st, "/d")),
    }
}

fn clean(s: &str, max: usize) -> Option<String> {
    let t: String = s.replace("\r\n", "\n").trim().chars().take(max).collect();
    (!t.is_empty()).then_some(t)
}

pub async fn start(State(st): State<Shared>, headers: HeaderMap, Form(f): Form<Start>) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let (Some(title), Some(body)) = (clean(&f.title, 140), clean(&f.body, 10_000)) else {
        // Back to the result's page, to write the title and the text.
        let back = match theorems::address_of_slug(&st.db, &f.theorem).await {
            Ok(Some((address, name))) => qed_core::address::theorem_path(&address, &name),
            Ok(None) => "/explore".to_string(),
            Err(e) => {
                tracing::error!(error = %e, theorem = %f.theorem, "a discussion's result could not be read");
                "/explore".to_string()
            }
        };
        return private(Redirect::to(&back).into_response());
    };
    let theorem: Result<Option<uuid::Uuid>, sqlx::Error> = sqlx::query_scalar(
        "select t.id from theorems t join projects p on p.id = t.project_id
         where t.slug = $1 and t.visibility = 'public' and p.visibility = 'public'",
    )
    .bind(&f.theorem)
    .fetch_optional(&st.db)
    .await;
    match theorem {
        Ok(Some(t)) => match discussions::start(&st.db, t, account.id, &title, &body).await {
            Ok(id) => private(Redirect::to(&format!("/d/{id}")).into_response()),
            Err(e) => PageError::from(e).render(&st, "/d"),
        },
        Ok(None) => PageError::not_found(
            "QED has no such result",
            "Start a discussion from a result's page.",
        )
        .render(&st, "/d"),
        Err(e) => PageError::from(e).render(&st, "/d"),
    }
}

#[derive(Deserialize)]
pub struct Reply {
    body: String,
}

pub async fn reply(
    State(st): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<i64>,
    Form(f): Form<Reply>,
) -> Response {
    let account = match poster(&st, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let back = format!("/d/{id}");
    let Some(body) = clean(&f.body, 10_000) else {
        return private(Redirect::to(&back).into_response());
    };
    match discussions::thread(&st.db, id).await {
        Ok(Some(_)) => match discussions::reply(&st.db, id, account.id, &body).await {
            Ok(()) => private(Redirect::to(&format!("{back}?last=1#end")).into_response()),
            Err(e) => PageError::from(e).render(&st, &back),
        },
        Ok(None) => PageError::not_found(
            "QED has no discussion with this number",
            "Discussions are linked from the results they are about.",
        )
        .render(&st, &back),
        Err(e) => PageError::from(e).render(&st, &back),
    }
}
