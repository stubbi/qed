//! `/log`: the attestation log, its signed head and how to check both; `/log/{seq}`: one entry.

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::header;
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
    pub run_href: String,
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
        run_href: format!("/v/{}", e.verification_id),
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
        let check = format!(
            "# 1. The newest signed head and the key that signed it\n\
             curl -s {o}/api/v1/log/head > head.json\n\
             curl -s {o}/log/key.pem > qed-log-key.pem\n\
             # 2. Rebuild the signed message and check the Ed25519 signature\n\
             printf 'qed-log-head/v1\\n%s\\n%s' \"$(jq -r .seq head.json)\" \"$(jq -r .head head.json)\" > head.txt\n\
             jq -r .signature_base64 head.json | base64 -d > head.sig\n\
             openssl pkeyutl -verify -pubin -inkey qed-log-key.pem -rawin -in head.txt -sigfile head.sig\n\
             # 3. Recompute every entry's hash and its link to the one before\n\
             prev=0000000000000000000000000000000000000000000000000000000000000000\n\
             curl -s '{o}/api/v1/log/entries?after=0&limit=1000' | jq -c '.entries[]' | while read -r e; do\n\
             \x20 got=$(echo \"$e\" | jq -cjS '{{attestation_sha256, prev, seq}}' | sha256sum | cut -d' ' -f1)\n\
             \x20 [ \"$got\" = \"$(echo \"$e\" | jq -r .entry_sha256)\" ] || echo \"entry $(echo \"$e\" | jq .seq): hash differs\"\n\
             \x20 [ \"$prev\" = \"$(echo \"$e\" | jq -r .prev)\" ] || echo \"entry $(echo \"$e\" | jq .seq): broken link\"\n\
             \x20 prev=$(echo \"$e\" | jq -r .entry_sha256)\n\
             done\n\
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
            keys: st.cfg.log_keys.iter().map(|(id, k)| (id.clone(), hex::encode(k))).collect(),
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
            &format!(
                "Entry {n} of the QED log: verification {}, {}.",
                e.verification_id, e.result
            ),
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

/// `/log/key.pem`: the public key(s) that sign heads.
pub async fn key_pem(State(st): State<Shared>) -> Response {
    let mut body = String::new();
    for (id, k) in &st.cfg.log_keys {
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
