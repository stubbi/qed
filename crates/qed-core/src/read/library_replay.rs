//! The state of each library image's replay (ADR 0048), for `GET /api/v1/status`: why a replay
//! ended or what it waits for, without the worker's logs.
//!
//! A replay is keyed by the image and `kernels_sha256`. The current key of an image is the one
//! whose newest root started last: the worker claims roots only under its own kernels, while it
//! may still touch rows of other keys (`db::library_replay::end_abandoned`), so the time of the
//! last update would not say which key the worker replays. Rows are never removed, so the reads
//! here find the keys with one probe each of `library_replays_status` and count only the newest
//! [`OLDER_KEYS`] + 1 keys of each image, from that index alone
//! (`migrations/0423_library_replays_status.sql`).
//!
//! A root replays public modules of a library image that stubbi/cloud pins, and its reason comes
//! from the worker's own steps on them. A step's reason can still quote an error of the cluster or
//! the object store, so a reason is shown without URLs, and cut at [`REASON_CHARS`].

use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::{FromRow, PgPool};

/// Keys before the current one shown for each image.
pub const OLDER_KEYS: i64 = 3;

/// Roots under the current key that have not passed, shown for each image.
pub const NOT_PASSED: i64 = 5;

/// The most characters of a root's reason shown; a longer reason is cut and ends in `…`.
pub const REASON_CHARS: usize = 400;

/// What a URL in a reason is replaced with.
pub const URL_REMOVED: &str = "<url>";

/// One library image's replay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ImageReplay {
    /// The environment of the current key's newest root.
    pub environment: String,
    pub image_sha256: String,
    pub current: CurrentKey,
    /// Up to [`OLDER_KEYS`] earlier keys, newest first.
    pub older: Vec<KeyCounts>,
}

/// The roots of one key, by state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct KeyCounts {
    pub kernels_sha256: String,
    /// `(state, roots)` for each state that has a root, in the order of the states' names.
    pub roots: Vec<(String, i64)>,
    /// The last update of any root under the key.
    pub updated_at: DateTime<Utc>,
}

/// The key an image is replayed under now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CurrentKey {
    pub counts: KeyCounts,
    /// The first set sealed for the image under this key.
    pub set_sha256: Option<String>,
    /// Up to [`NOT_PASSED`] roots that have not passed, the most recently updated first.
    pub not_passed: Vec<RootState>,
}

/// One root that has not passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RootState {
    pub root: String,
    pub state: String,
    pub attempts: i32,
    pub interruptions: i32,
    /// As [`public_reason`] shows it.
    pub reason: Option<String>,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

/// Each image's keys, ranked by the start of their newest root, and for the newest `$1` keys
/// their roots by state. The recursive part walks `library_replays_status` backwards, one probe
/// per key: the last entry of a key is its newest start, and the next probe looks below the key.
/// So the cost grows with the number of keys, never with the rows of keys not shown.
pub(crate) const KEYS_SQL: &str = "with recursive keys as (
        (select image_sha256, kernels_sha256, started_at from library_replays
         order by image_sha256 desc, kernels_sha256 desc, started_at desc limit 1)
        union all
        select n.image_sha256, n.kernels_sha256, n.started_at
        from keys k, lateral (
            select r.image_sha256, r.kernels_sha256, r.started_at from library_replays r
            where (r.image_sha256, r.kernels_sha256) < (k.image_sha256, k.kernels_sha256)
            order by r.image_sha256 desc, r.kernels_sha256 desc, r.started_at desc limit 1) n
     ), ranked as (
        select image_sha256, kernels_sha256,
               row_number() over (partition by image_sha256
                                  order by started_at desc, kernels_sha256) as n
        from keys
     )
     select r.image_sha256, r.kernels_sha256, r.n, c.state, c.roots, c.updated_at
     from ranked r, lateral (
        select x.state, count(*) as roots, max(x.updated_at) as updated_at
        from library_replays x
        where x.image_sha256 = r.image_sha256 and x.kernels_sha256 = r.kernels_sha256
        group by x.state) c
     where r.n <= $1
     order by r.image_sha256, r.n, c.state";

/// For each current key (`$1` images, `$2` kernels): the environment of its newest root, its first
/// sealed set, and its `$3` most recently updated roots that have not passed.
pub(crate) const CURRENT_SQL: &str = "select k.image_sha256, k.kernels_sha256, e.environment_id,
            s.sha256 as set_sha256, x.root, x.state, x.attempts, x.interruptions, x.reason,
            x.started_at, x.finished_at, x.updated_at
     from unnest($1::text[], $2::text[]) as k(image_sha256, kernels_sha256)
     cross join lateral (
        select e.environment_id from library_replays e
        where e.image_sha256 = k.image_sha256 and e.kernels_sha256 = k.kernels_sha256
        order by e.started_at desc, e.environment_id limit 1) e
     left join lateral (
        select s.sha256 from library_replay_sets s
        where s.image_sha256 = k.image_sha256 and s.kernels_sha256 = k.kernels_sha256
        order by s.created_at, s.sha256 limit 1) s on true
     left join lateral (
        select r.root, r.modules_sha256, r.state, r.attempts, r.interruptions, r.reason,
               r.started_at, r.finished_at, r.updated_at
        from library_replays r
        where r.image_sha256 = k.image_sha256 and r.kernels_sha256 = k.kernels_sha256
          and r.state <> 'pass'
        order by r.updated_at desc, r.root, r.modules_sha256 limit $3) x on true
     order by k.image_sha256, x.updated_at desc, x.root, x.modules_sha256";

#[derive(FromRow)]
struct CurrentRow {
    image_sha256: String,
    environment_id: String,
    set_sha256: Option<String>,
    root: Option<String>,
    state: Option<String>,
    attempts: Option<i32>,
    interruptions: Option<i32>,
    reason: Option<String>,
    started_at: Option<DateTime<Utc>>,
    finished_at: Option<DateTime<Utc>>,
    updated_at: Option<DateTime<Utc>>,
}

/// Every library image that has replay rows, by environment and image.
pub async fn status(pool: &PgPool) -> Result<Vec<ImageReplay>, sqlx::Error> {
    let rows: Vec<(String, String, i64, String, i64, DateTime<Utc>)> = sqlx::query_as(KEYS_SQL)
        .bind(1 + OLDER_KEYS)
        .fetch_all(pool)
        .await?;
    // `(image, rank, counts)`, one per key; the rows come by image, rank and state.
    let mut keys: Vec<(String, i64, KeyCounts)> = Vec::new();
    for (image, kernels, rank, state, roots, updated_at) in rows {
        match keys.last_mut() {
            Some((i, r, k)) if *i == image && *r == rank => {
                k.roots.push((state, roots));
                k.updated_at = k.updated_at.max(updated_at);
            }
            _ => keys.push((
                image,
                rank,
                KeyCounts {
                    kernels_sha256: kernels,
                    roots: vec![(state, roots)],
                    updated_at,
                },
            )),
        }
    }
    let (images, kernels): (Vec<String>, Vec<String>) = keys
        .iter()
        .filter(|(_, rank, _)| *rank == 1)
        .map(|(i, _, k)| (i.clone(), k.kernels_sha256.clone()))
        .unzip();
    if images.is_empty() {
        return Ok(Vec::new());
    }
    let current: Vec<CurrentRow> = sqlx::query_as(CURRENT_SQL)
        .bind(&images)
        .bind(&kernels)
        .bind(NOT_PASSED)
        .fetch_all(pool)
        .await?;
    let mut out: Vec<ImageReplay> = Vec::new();
    for (image, rank, counts) in keys {
        if rank > 1 {
            if let Some(last) = out.last_mut().filter(|o| o.image_sha256 == image) {
                last.older.push(counts);
            }
            continue;
        }
        let mine: Vec<&CurrentRow> = current.iter().filter(|c| c.image_sha256 == image).collect();
        let Some(first) = mine.first() else { continue };
        let not_passed = mine
            .iter()
            .filter_map(|c| {
                Some(RootState {
                    root: c.root.clone()?,
                    state: c.state.clone()?,
                    attempts: c.attempts?,
                    interruptions: c.interruptions?,
                    reason: c.reason.as_deref().map(public_reason),
                    started_at: c.started_at?,
                    finished_at: c.finished_at,
                    updated_at: c.updated_at?,
                })
            })
            .collect();
        out.push(ImageReplay {
            environment: first.environment_id.clone(),
            image_sha256: image,
            current: CurrentKey {
                counts,
                set_sha256: first.set_sha256.clone(),
                not_passed,
            },
            older: Vec::new(),
        });
    }
    out.sort_by(|a, b| (&a.environment, &a.image_sha256).cmp(&(&b.environment, &b.image_sha256)));
    Ok(out)
}

/// A root's reason as the status shows it: every URL replaced with [`URL_REMOVED`], then cut at
/// [`REASON_CHARS`] characters, the last of them `…`. URLs go first, so a cut never leaves part of
/// one.
pub fn public_reason(reason: &str) -> String {
    let text = without_urls(reason);
    if text.chars().count() <= REASON_CHARS {
        return text;
    }
    let mut cut: String = text.chars().take(REASON_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// `text` with each `://` and the scheme before it, up to the next space or quote, replaced. A
/// URL can name an internal host or carry a credential, and a step's reason can quote one from an
/// error of the cluster or the object store.
fn without_urls(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        // The scheme's characters are ASCII, so `start` is a character boundary.
        let scheme = rest[..at]
            .bytes()
            .rev()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            .count();
        let start = at - scheme;
        let tail = &rest[at + 3..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '`'))
            .unwrap_or(tail.len());
        out.push_str(&rest[..start]);
        out.push_str(URL_REMOVED);
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests;
