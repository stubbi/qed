//! `/log`: the attestation log, its signed head and how to check both; `/log/{seq}`: one entry.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use qed_core::read::log as qlog;
use serde::Deserialize;

use super::browse::result_word;
use super::run::{HeadView, head_view};
use super::{Chrome, Meta, PageError, PageResult, breadcrumb_ld, html};
use crate::state::Shared;
use crate::util;

pub struct EntryRow {
    pub seq: i64,
    pub href: String,
    /// `None` for a private run, which the log holds by its hashes only.
    pub run_href: Option<String>,
    pub result: &'static str,
    pub result_class: &'static str,
    pub subject: String,
    pub entry: String,
    pub when: String,
    pub fixture: bool,
}

fn row(e: &qlog::Entry) -> EntryRow {
    let (result, class) = result_word(&e.result);
    EntryRow {
        seq: e.seq,
        href: format!("/log/{}", e.seq),
        run_href: e.verification_id.map(|v| format!("/v/{v}")),
        result,
        result_class: class,
        subject: match (&e.project_slug, &e.label) {
            (Some(p), Some(l)) => format!("{p} {}", util::short(l, 14)),
            (Some(p), None) => p.clone(),
            (None, Some(l)) => l.clone(),
            _ => String::new(),
        },
        entry: util::short(&e.entry_sha256, 16),
        when: util::when(&e.created_at),
        fixture: e.fixture,
    }
}

#[derive(Template)]
#[template(path = "log.html")]
pub struct LogPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub size: String,
    pub head: Option<HeadView>,
    pub heads: Vec<HeadView>,
    pub rows: Vec<EntryRow>,
    pub older: Option<String>,
    pub keys: Vec<(String, String)>,
    pub check: String,
    pub origin: String,
}

#[derive(Deserialize, Default)]
pub struct LogQuery {
    pub before: Option<i64>,
}

/// The PEM form of an Ed25519 public key.
pub fn pem(key: &[u8; 32]) -> String {
    let mut der = hex::decode("302a300506032b6570032100").unwrap_or_default();
    der.extend_from_slice(key);
    format!(
        "-----BEGIN PUBLIC KEY-----\n{}\n-----END PUBLIC KEY-----\n",
        base64::engine::general_purpose::STANDARD.encode(der)
    )
}

pub async fn index(State(st): State<Shared>, Query(q): Query<LogQuery>) -> Response {
    let r: PageResult = async {
        let (count, max) = qlog::size(&st.db).await?;
        let entries = qlog::entries(&st.db, q.before, 50).await?;
        let older = entries.last().filter(|e| e.seq > 1).map(|e| format!("/log?before={}", e.seq));
        let head = qlog::latest_head(&st.db).await?;
        let heads = qlog::heads(&st.db, 10).await?;
        let o = &st.cfg.origin;
        let head_url = crate::shell::quote(&format!("{o}/api/v1/log/head"));
        let check = format!(
            "# 1. The newest signed head and the key that signed it\n\
             curl -s {head_url} > head.json\n\
             curl -s \"$(jq -r .public_key_url head.json)\" > qed-log-key.pem\n\
             # 2. Rebuild the signed message and check the Ed25519 signature\n\
             printf 'qed-log-head/v1\\n%s\\n%s' \"$(jq -r .seq head.json)\" \"$(jq -r .head head.json)\" > head.txt\n\
             jq -r .signature_base64 head.json | base64 -d > head.sig\n\
             openssl pkeyutl -verify -pubin -inkey qed-log-key.pem -rawin -in head.txt -sigfile head.sig\n\
             # 3. Recompute every entry's hash from the whole log, and each entry's link to the one before\n\
             curl -s {o}/data/log.jsonl > log.jsonl\n\
             jq -cS '{{attestation_sha256, prev, seq}}' log.jsonl | while IFS= read -r line; do printf '%s' \"$line\" | sha256sum | cut -d' ' -f1; done > computed.txt\n\
             jq -r .entry_sha256 log.jsonl | diff - computed.txt && echo \"every entry hash matches\"\n\
             jq -rs '. as $e | range(1; length) | select($e[.].prev != $e[. - 1].entry_sha256) | \"entry \\($e[.].seq): broken link\"' log.jsonl\n\
             # The last entry_sha256 at the head's seq must equal the signed head."
        );
        let size = format!("{} entries{}", util::n(count), max.map(|m| format!(", newest {m}")).unwrap_or_default());
        let paged = q.before.is_some();
        let mut meta = Meta::new(&st, "/log", "The log", "Every QED verification is sealed in an append-only, hash-chained log whose head is signed with Ed25519 and recorded in Sigstore's Rekor. This page shows the head, the newest entries and the commands to check them.");
        if paged {
            meta = meta.noindex();
        }
        let crumbs = vec![("QED".to_string(), "/".to_string()), ("Log".to_string(), "/log".to_string())];
        let meta = meta.ld(serde_json::json!({"@context": "https://schema.org", "@graph": [
            {"@type": "CollectionPage", "name": "The QED log", "url": st.cfg.url("/log")}, breadcrumb_ld(&st, &crumbs)]}));
        let robots = meta.robots;
        let page = LogPage {
            meta,
            chrome: Chrome::new(&st, "log", crumbs),
            size,
            head: head.as_ref().map(|h| head_view(&st, h)),
            heads: heads.iter().map(|h| head_view(&st, h)).collect(),
            rows: entries.iter().map(row).collect(),
            older,
            keys: st.log_keys().iter().map(|(id, k)| (id.clone(), hex::encode(k))).collect(),
            check,
            origin: st.cfg.origin.clone(),
        };
        Ok(html(&page, robots))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, "/log"))
}

#[derive(Template)]
#[template(path = "log_entry.html")]
pub struct EntryPage {
    pub meta: Meta,
    pub chrome: Chrome,
    pub seq: i64,
    pub row: EntryRow,
    pub prev: String,
    pub entry: String,
    pub attestation: String,
    pub preimage: String,
    pub preimage_cmd: String,
    pub matches: bool,
    pub head: Option<HeadView>,
    pub newer: Option<String>,
    pub older: Option<String>,
}

pub async fn entry(State(st): State<Shared>, Path(seq): Path<String>) -> Response {
    let path = format!("/log/{}", util::seg(&seq));
    let r: PageResult = async {
        let Ok(n) = seq.parse::<i64>() else {
            return Err(PageError::not_found(
                format!("{seq} is not a log position"),
                "Log entries are numbered from 1.",
            ));
        };
        let Some(e) = qlog::entry(&st.db, n).await? else {
            return Err(PageError::not_found(
                format!("The log has no entry {n} yet"),
                "The log page shows the newest entry.",
            ));
        };
        let head = qlog::head_covering(&st.db, n).await?;
        let (_, max) = qlog::size(&st.db).await?;
        let preimage = qlog::entry_preimage(e.seq, &e.prev, &e.attestation_sha256);
        let matches = util::sha256_hex(preimage.as_bytes()) == e.entry_sha256;
        let meta = Meta::new(
            &st,
            &path,
            &format!("Log entry {n}"),
            &match e.verification_id {
                Some(v) => format!("Entry {n} of the QED log: verification {v}, {}.", e.result),
                None => format!("Entry {n} of the QED log: a private run, held by its hashes."),
            },
        )
        .noindex();
        let crumbs = vec![
            ("QED".to_string(), "/".to_string()),
            ("Log".to_string(), "/log".to_string()),
            (format!("Entry {n}"), path.clone()),
        ];
        let page = EntryPage {
            meta,
            chrome: Chrome::new(&st, "log", crumbs),
            seq: n,
            prev: e.prev.clone(),
            entry: e.entry_sha256.clone(),
            attestation: e.attestation_sha256.clone(),
            preimage_cmd: format!("printf '%s' {} | sha256sum", crate::shell::quote(&preimage)),
            preimage,
            matches,
            head: head.as_ref().map(|h| head_view(&st, h)),
            newer: max.filter(|m| *m > n).map(|_| format!("/log/{}", n + 1)),
            older: (n > 1).then(|| format!("/log/{}", n - 1)),
            row: row(&e),
        };
        Ok(html(&page, Some("noindex, follow")))
    }
    .await;
    r.unwrap_or_else(|e| e.render(&st, &path))
}

/// Where the PEM of one signing key is: `/log/keys/{key_id}.pem`.
pub fn key_path(key_id: &str) -> String {
    format!("/log/keys/{}.pem", util::seg(key_id))
}

/// `/log/keys/{key_id}.pem`: one key, so that `openssl` reads the key that signed a head.
pub async fn one_key_pem(State(st): State<Shared>, Path(file): Path<String>) -> Response {
    let id = file.strip_suffix(".pem").unwrap_or(&file);
    match st.log_keys().into_iter().find(|(k, _)| k == id) {
        Some((_, k)) => (
            [
                (header::CONTENT_TYPE, "application/x-pem-file"),
                (header::CACHE_CONTROL, "public, max-age=86400"),
            ],
            pem(&k),
        )
            .into_response(),
        None => (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
            format!("QED has no signing key {id}. The keys are listed at /log and, together, at /log/key.pem.\n"),
        )
            .into_response(),
    }
}

/// `/log/key.pem`: every public key that signs heads, each after a `# key_id` line.
pub async fn key_pem(State(st): State<Shared>) -> Response {
    let mut body = String::new();
    for (id, k) in &st.log_keys() {
        body.push_str(&format!("# key_id {id}\n{}", pem(k)));
    }
    (
        [
            (header::CONTENT_TYPE, "application/x-pem-file"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    #[test]
    fn pem_wraps_spki() {
        let p = super::pem(&[0u8; 32]);
        assert!(p.starts_with("-----BEGIN PUBLIC KEY-----\nMCowBQYDK2VwAyEA"));
    }
}
