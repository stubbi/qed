//! Citations of a listed theorem as reference managers and agents read them: the Cite block with a
//! tab per format, the files at `{page}/cite.bib`, `cite.ris` and `cite.csl.json`, the same by
//! `Accept` at the page's own address, Dublin Core in the page's head, FAIR Signposting in its
//! `Link` header, and `cite` in the API record and over MCP. Every format carries the status, the
//! date of the run and any axiom the theorem is conditional on. Needs `DATABASE_URL`; without it
//! the test prints a note and passes.

mod common;

use axum::http::{StatusCode, header};
use common::*;
use serde_json::{Value, json};

const PAGE: &str = "/t/mathlib/Nat.exists_infinite_primes";
const CONDITIONAL: &str = "/t/qed-dev-native/QedNative.fib_thirty";
const UNLISTED: &str = "/t/qed-dev-broken/QedBroken.lt_double";

const FILES: [(&str, &str, &str); 3] = [
    ("cite.bib", "application/x-bibtex", "cite-bib"),
    (
        "cite.ris",
        "application/x-research-info-systems",
        "cite-ris",
    ),
    (
        "cite.csl.json",
        "application/vnd.citationstyles.csl+json",
        "cite-csl",
    ),
];

/// The text of the `<pre>` with this id, as a reader copies it.
fn block(html: &str, id: &str) -> Option<String> {
    let open = format!("id=\"{id}\">");
    let start = html.find(&open)? + open.len();
    let end = html[start..].find("</pre>")? + start;
    Some(unescape(&html[start..end]))
}

fn head(r: &Resp, name: header::HeaderName) -> &str {
    r.headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
}

async fn with_accept(a: &App, path: &str, accept: &str) -> Resp {
    a.req("GET", path, &[("accept", accept)], None).await
}

#[tokio::test]
async fn a_listed_theorem_is_cited_in_every_format() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let page = a.get(PAGE).await;
    assert_eq!(page.status, StatusCode::OK);
    let html = &page.body;
    let url = format!("https://qed.so{PAGE}");

    // The Cite block: one panel per format, each focusable, with a copy button the script reveals
    // and a link to its file; the tab list is hidden until the script turns the panels into tabs.
    let cite = &html[html.find("id=\"h-cite\"").expect("a Cite section")..];
    let cite = &cite[..cite.find("</section>").expect("its end")];
    assert!(cite.contains("role=\"tablist\" aria-label=\"Citation formats\" hidden"));
    for id in ["cite-bib", "cite-ris", "cite-csl", "cite-text"] {
        assert!(
            cite.contains(&format!("tabindex=\"0\" id=\"{id}\"")),
            "{id}"
        );
        assert!(cite.contains(&format!("data-copy=\"{id}\"")), "{id}");
        assert!(
            cite.contains(&format!("aria-controls=\"panel-{id}\"")),
            "{id}"
        );
        assert!(cite.contains(&format!("id=\"panel-{id}\"")), "{id}");
    }

    for (file, media_type, id) in FILES {
        // The file.
        let r = a.get(&format!("{PAGE}/{file}")).await;
        assert_eq!(r.status, StatusCode::OK, "{file}");
        assert!(
            head(&r, header::CONTENT_TYPE).starts_with(media_type),
            "{file}"
        );
        assert_eq!(
            head(&r, header::LINK),
            format!("<{url}>; rel=\"describes\"; type=\"text/html\""),
            "{file} names the page it describes"
        );
        assert_eq!(
            head(&r, header::HeaderName::from_static("x-robots-tag")),
            "noindex"
        );
        assert!(
            head(&r, header::CONTENT_DISPOSITION)
                .starts_with("inline; filename=\"qed-mathlib-Nat.exists_infinite_primes-x1."),
            "{file}"
        );
        assert!(
            !head(&r, header::VARY).contains("Accept,"),
            "{file} does not vary"
        );
        // The page shows the same text, and links the file for download.
        assert_eq!(
            block(html, id).map(|t| t.replace('\r', "")),
            Some(r.body.replace('\r', "")),
            "{file}"
        );
        assert!(
            cite.contains(&format!(
                "href=\"{PAGE}/{file}\" download=\"qed-mathlib-Nat.exists_infinite_primes-x1."
            )),
            "{file}"
        );
        // The page's own address answers the same by Accept, says that it varies, and names the
        // file's address.
        let n = with_accept(&a, PAGE, media_type).await;
        assert_eq!(n.status, StatusCode::OK);
        assert_eq!(n.body, r.body, "{media_type}");
        assert!(head(&n, header::CONTENT_TYPE).starts_with(media_type));
        assert!(head(&n, header::VARY).contains("Accept"), "{media_type}");
        assert_eq!(head(&n, header::CONTENT_LOCATION), format!("{url}/{file}"));
        // Every format carries the status, the date of the run and the address.
        for want in ["Verified by QED on 2026-12-01", url.as_str()] {
            assert!(r.body.contains(want), "{file}: {want}\n{}", r.body);
        }
    }
    let bib = a.get(&format!("{PAGE}/cite.bib")).await.body;
    assert!(bib.starts_with("@misc{qed:mathlib:Nat.exists_infinite_primes-x1,\n"));
    assert!(bib.contains("  author       = {{Mathlib contributors}},\n"));
    let ris = a.get(&format!("{PAGE}/cite.ris")).await.body;
    assert!(ris.starts_with("TY  - COMP\r\nID  - qed:mathlib:Nat.exists_infinite_primes-x1\r\n"));
    assert!(ris.ends_with("ER  - \r\n"));
    let csl: Value =
        serde_json::from_str(&a.get(&format!("{PAGE}/cite.csl.json")).await.body).expect("json");
    assert_eq!(csl[0]["type"], "dataset");
    assert_eq!(
        csl[0]["genre"],
        "Lean 4 theorem, verified by QED on 2026-12-01"
    );
    assert_eq!(csl[0]["issued"], json!({"date-parts": [[2026, 12, 1]]}));
    let text = block(html, "cite-text").expect("plain text");
    assert!(text.starts_with(
        "Mathlib contributors. Nat.exists_infinite_primes. Lean 4 theorem in Mathlib (module "
    ));
    assert!(
        text.ends_with(&format!("Verified by QED on 1 Dec 2026. {url}")),
        "{text}"
    );

    // Dublin Core in the head, declared with schema.DC, and no citation_* tag. No DC.creator:
    // reference managers split a group's name there into a given and a family name.
    for (name, content) in [
        ("DC.title", "Nat.exists_infinite_primes"),
        ("DC.date", "2026-12-01"),
        ("DC.identifier", url.as_str()),
        ("DC.type", "Dataset"),
    ] {
        assert!(
            html.contains(&format!("<meta name=\"{name}\" content=\"{content}\">")),
            "{name}"
        );
    }
    assert!(
        html.contains("<meta name=\"DC.description\" content=\"Verified by QED on 2026-12-01. ")
    );
    assert!(html.contains("<link rel=\"schema.DC\" href=\"http://purl.org/dc/elements/1.1/\">"));
    assert!(
        !html.contains("citation_"),
        "pages carry no citation_* tags"
    );
    assert!(!html.contains("DC.creator"));

    // FAIR Signposting: the address to cite, the type, each format and the record, the licence.
    let link = head(&page, header::LINK);
    for want in [
        format!("<{url}>; rel=\"cite-as\""),
        "<https://schema.org/SoftwareSourceCode>; rel=\"type\"".into(),
        "<https://schema.org/AboutPage>; rel=\"type\"".into(),
        format!("<{url}/cite.bib>; rel=\"describedby\"; type=\"application/x-bibtex\""),
        format!("<{url}/cite.ris>; rel=\"describedby\"; type=\"application/x-research-info-systems\""),
        format!("<{url}/cite.csl.json>; rel=\"describedby\"; type=\"application/vnd.citationstyles.csl+json\""),
        "<https://qed.so/api/v1/theorems/mathlib/Nat.exists_infinite_primes>; rel=\"describedby\"; type=\"application/json\"; profile=\"https://qed.so/api/openapi.json#/components/schemas/TheoremRecord\"".into(),
        "<https://spdx.org/licenses/Apache-2.0>; rel=\"license\"".into(),
    ] {
        assert!(link.contains(&want), "{want}\n{link}");
    }
    let record = a
        .get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes")
        .await;
    assert_eq!(
        head(&record, header::LINK),
        format!("<{url}>; rel=\"describes\"; type=\"text/html\""),
        "the record names the page back"
    );
    let openapi: Value =
        serde_json::from_str(&a.get("/api/openapi.json").await.body).expect("json");
    assert!(
        openapi["components"]["schemas"]["TheoremRecord"].is_object(),
        "the profile names a schema the document has"
    );

    // The markdown copy has BibTeX, the plain text and the files.
    let md = a.get(&format!("{PAGE}.md")).await.body;
    let md_cite =
        &md[md.find("## Cite").expect("Cite")..md.find("## Check it yourself").expect("Check")];
    assert!(
        md_cite.contains(&format!("```bibtex\n{bib}```")),
        "{md_cite}"
    );
    assert!(md_cite.contains(&text));
    for (file, _, _) in FILES {
        assert!(md_cite.contains(&format!("{url}/{file}")), "{file}");
    }
    db.drop().await;
}

#[tokio::test]
async fn accept_keeps_the_page_unless_it_names_a_format() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    for accept in [
        "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
        "*/*",
        "application/*",
        "application/json",
        "application/x-bibtex;q=0",
        "text/html, application/x-bibtex",
        "application/x-bibtex;q=0.1, text/html",
    ] {
        let r = with_accept(&a, PAGE, accept).await;
        assert_eq!(r.status, StatusCode::OK, "{accept}");
        assert!(
            head(&r, header::CONTENT_TYPE).starts_with("text/html"),
            "{accept}: {}",
            head(&r, header::CONTENT_TYPE)
        );
        assert!(head(&r, header::VARY).contains("Accept"), "{accept}");
        assert!(
            head(&r, header::LINK).contains("rel=\"cite-as\""),
            "{accept}"
        );
    }
    // No header at all.
    let r = a.req("GET", PAGE, &[], None).await;
    assert!(head(&r, header::CONTENT_TYPE).starts_with("text/html"));
    // The more specific range wins at equal quality, and markdown is still offered.
    let r = with_accept(&a, PAGE, "*/*, application/x-research-info-systems").await;
    assert!(head(&r, header::CONTENT_TYPE).starts_with("application/x-research-info-systems"));
    let r = with_accept(&a, PAGE, "text/markdown").await;
    assert!(head(&r, header::CONTENT_TYPE).starts_with("text/markdown"));
    // HEAD answers the headers a client sniffs for.
    let r = a
        .req("HEAD", PAGE, &[("accept", "application/x-bibtex")], None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(head(&r, header::CONTENT_TYPE).starts_with("application/x-bibtex"));
    assert!(r.body.is_empty());
    let r = a.req("HEAD", PAGE, &[], None).await;
    assert!(head(&r, header::LINK).contains("rel=\"cite-as\""));
    db.drop().await;
}

#[tokio::test]
async fn conditional_unlisted_and_unknown_theorems() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;

    // A conditional theorem names its axiom in every format, the page's head included.
    let axioms: Vec<String> = sqlx::query_scalar(
        "select d.axioms from theorems t join declarations d on d.id = t.latest_declaration_id
         where t.slug = 'qed-dev-native/QedNative.fib_thirty'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("the conditional fixture");
    let extra: Vec<&String> = axioms
        .iter()
        .filter(|x| !["propext", "Classical.choice", "Quot.sound"].contains(&x.as_str()))
        .collect();
    assert!(!extra.is_empty(), "{axioms:?}");
    let page = a.get(CONDITIONAL).await;
    let title = format!("QedNative.fib_thirty, conditional on {}", extra[0]);
    // The title, which every style prints, names the condition, and the field each format's styles
    // print names the verdict and the date: BibTeX howpublished, RIS PB, CSL genre.
    for (file, printed) in [
        ("cite.bib", ". Verified by QED on 2026-12-02},\n"),
        ("cite.ris", ". Verified by QED on 2026-12-02\r\n"),
        (
            "cite.csl.json",
            "\"genre\": \"Lean 4 theorem, verified by QED on 2026-12-02\"",
        ),
    ] {
        // BibTeX escapes the underscores of the names.
        let body = a
            .get(&format!("{CONDITIONAL}/{file}"))
            .await
            .body
            .replace("\\_", "_");
        assert!(body.contains(&title), "{file}\n{body}");
        assert!(body.contains(printed), "{file}\n{body}");
    }
    let bib = a.get(&format!("{CONDITIONAL}/cite.bib")).await.body;
    assert!(bib.contains("  howpublished = {Lean 4 theorem in QED native\\_decide example, module QedNative.Basic, commit "), "{bib}");
    let status = format!("Verified by QED on 2026-12-02, conditional on {}", extra[0]);
    assert!(
        page.body
            .contains(&format!("<meta name=\"DC.title\" content=\"{title}\">"))
    );
    assert!(
        page.body
            .contains(&format!("<meta name=\"DC.description\" content=\"{status}"))
    );
    let text = block(&page.body, "cite-text").expect("plain text");
    assert!(
        text.contains(&format!(
            "QED native_decide example contributors. {title}. "
        )),
        "{text}"
    );
    assert!(text.contains(". Verified by QED on 2 Dec 2026. "), "{text}");

    // A theorem QED does not list has no citation: its files are 404s that link the page, and its
    // page carries neither Dublin Core nor Signposting.
    for (file, _, _) in FILES {
        let r = a.get(&format!("{UNLISTED}/{file}")).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{file}");
        assert!(r.body.contains("so it offers no citation"), "{file}");
        assert!(
            r.body.contains(&format!(
                "<link rel=\"canonical\" href=\"https://qed.so{UNLISTED}\">"
            )),
            "{file}: the error answers for the theorem's page"
        );
        assert!(r.body.contains(&format!("href=\"{UNLISTED}\"")), "{file}");
        assert!(head(&r, header::HeaderName::from_static("x-robots-tag")).contains("noindex"));
    }
    let r = with_accept(&a, UNLISTED, "application/x-bibtex").await;
    assert!(head(&r, header::CONTENT_TYPE).starts_with("text/html"));
    assert!(!r.body.contains("DC.title") && !r.body.contains("@misc"));
    assert!(head(&r, header::LINK).is_empty());
    let api: Value = serde_json::from_str(
        &a.get("/api/v1/theorems/qed-dev-broken/QedBroken.lt_double")
            .await
            .body,
    )
    .expect("json");
    assert_eq!(api["cite"], Value::Null);

    // An unknown theorem: the usual 404 with the nearest names.
    let r = a.get("/t/mathlib/Nat.no_such_theorem/cite.bib").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body
            .contains("QED has no theorem Nat.no_such_theorem in mathlib")
    );
    // A slash inside the name is percent-encoded, so `%2Fcite.bib` is part of a name, not a file.
    let r = a.get(&format!("{PAGE}%2Fcite.bib")).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(
        r.body
            .contains("QED has no theorem Nat.exists_infinite_primes/cite.bib")
    );
    db.drop().await;
}

#[tokio::test]
async fn the_record_cites_it_over_rest_and_mcp() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    let a = app(&db.pool).await;
    let v: Value = serde_json::from_str(
        &a.get("/api/v1/theorems/mathlib/Nat.exists_infinite_primes?fields=cite")
            .await
            .body,
    )
    .expect("json");
    let c = &v["cite"];
    let url = format!("https://qed.so{PAGE}");
    assert_eq!(c["cite_as"], url);
    assert_eq!(c["bibtex"], a.get(&format!("{PAGE}/cite.bib")).await.body);
    assert_eq!(c["ris"], a.get(&format!("{PAGE}/cite.ris")).await.body);
    let csl: Value =
        serde_json::from_str(&a.get(&format!("{PAGE}/cite.csl.json")).await.body).expect("csl");
    assert_eq!(c["csl_json"], csl);
    assert_eq!(c["files"]["bibtex"], format!("{url}/cite.bib"));
    assert_eq!(c["files"]["ris"], format!("{url}/cite.ris"));
    assert_eq!(c["files"]["csl_json"], format!("{url}/cite.csl.json"));
    let html = a.get(PAGE).await.body;
    assert_eq!(c["text"], block(&html, "cite-text").expect("plain text"));
    // fields=cite keeps only cite and what every theorem keeps.
    let keys: Vec<&str> = v
        .as_object()
        .expect("object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(keys, ["checked_at", "cite", "polarity", "status"]);

    // MCP: get_theorem sends cite with detail full, its default, and leaves it out of concise.
    let call = |detail: Option<&str>| {
        let mut args = json!({"project": "mathlib", "name": "Nat.exists_infinite_primes"});
        if let Some(d) = detail {
            args["detail"] = json!(d);
        }
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "get_theorem", "arguments": args}})
    };
    let mcp = |body: Value| {
        let a = &a;
        async move {
            let r = a
                .req(
                    "POST",
                    "/mcp",
                    &[
                        ("content-type", "application/json"),
                        ("accept", "application/json, text/event-stream"),
                        ("mcp-protocol-version", "2025-06-18"),
                    ],
                    Some(&body.to_string()),
                )
                .await;
            let v: Value = serde_json::from_str(&r.body).expect("json-rpc");
            v["result"]["structuredContent"].clone()
        }
    };
    let full = mcp(call(None)).await;
    assert_eq!(&full["cite"], c, "MCP and REST agree");
    let concise = mcp(call(Some("concise"))).await;
    assert!(concise.get("cite").is_none(), "{concise}");
    db.drop().await;
}

/// pandoc's grammar of a citation key without braces: a letter, digit or `_` first, then letters,
/// digits, `_`, and punctuation from `:.#$%&-+?<>~/` that a letter, digit or `_` follows.
fn pandoc_reads(key: &str) -> bool {
    let regular = |c: char| c.is_alphanumeric() || c == '_';
    let cs: Vec<char> = key.chars().collect();
    cs.first().is_some_and(|&c| regular(c))
        && cs.iter().enumerate().skip(1).all(|(i, &c)| {
            regular(c)
                || (":.#$%&-+?<>~/".contains(c) && cs.get(i + 1).is_some_and(|&n| regular(n)))
        })
}

#[tokio::test]
async fn every_theorem_has_its_own_key() {
    let Some(db) = fresh_db().await else {
        eprintln!("DATABASE_URL is not set: skipping the database tests");
        return;
    };
    seed(&db.pool).await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "select p.slug, t.name from theorems t join projects p on p.id = t.project_id",
    )
    .fetch_all(&db.pool)
    .await
    .expect("theorems");
    assert!(rows.len() > 100, "{}", rows.len());
    assert!(
        rows.iter().any(|(_, n)| n.ends_with('\'')),
        "the seed has primed names"
    );
    // BibTeX compares keys without regard to case, so they must differ in lower case too.
    let mut seen = std::collections::BTreeMap::new();
    for (project, name) in &rows {
        let k = qed_web::cite::key(project, name);
        assert!(pandoc_reads(&k), "{project}/{name}: {k}");
        if let Some(other) = seen.insert(k.to_ascii_lowercase(), name.clone()) {
            panic!("{name} and {other} share the key {k}");
        }
    }
    db.drop().await;
}
