//! Run the sets through QED's search code and report.
//!
//! Each configuration names a way the site, the API or the MCP server answers a query:
//!
//! - `search`: `read::search::search`, the registry search behind `/search`,
//!   `GET /api/v1/theorems?q=` and the MCP tool `search_theorems`, first page of
//!   [`metrics::COUNTED`] results.
//! - `find_statement`: `read::search::find_statement`, "has this been proved already?", behind
//!   `/api/v1/statements/find`, the MCP tool `find_statement` and the statement box of
//!   `/search`: its lists in the order they are shown (same statement, same hash, same shape,
//!   then close statements by similarity).
//!
//! Each runs with full text alone and with the structural lane at the weights asked for
//! (`read::search::Lanes`): `search + constants ×4` is search with the constants of the query
//! weighing 4.

use std::collections::BTreeMap;
use std::time::Instant;

use futures::StreamExt;
use serde::Serialize;
use sqlx::PgPool;

use qed_core::read::search::Lanes;

use crate::metrics::{self, Metrics};
use crate::sets::{Item, Split};

/// Queries run at once.
const CONCURRENCY: usize = 8;
/// Hits a record keeps.
const KEPT: usize = 10;
/// What `find_statement` returns of each list.
const FIND_LIMIT: i64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    Search,
    FindStatement,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::Search => "search",
            Engine::FindStatement => "find_statement",
        }
    }
}

/// An engine and the lanes it runs with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Config {
    pub engine: Engine,
    pub lanes: Lanes,
}

impl Config {
    pub fn label(&self) -> String {
        if self.lanes.structural > 0.0 {
            format!(
                "{} + constants ×{}",
                self.engine.label(),
                self.lanes.structural
            )
        } else {
            self.engine.label().to_string()
        }
    }
}

/// One query's outcome under one configuration.
#[derive(Debug, Clone, Serialize)]
pub struct Record {
    pub set: &'static str,
    pub config: String,
    pub id: String,
    pub style: String,
    pub split: Split,
    pub kind: Option<String>,
    pub answers: Vec<String>,
    pub rank: Option<usize>,
    pub hits: Vec<String>,
    /// For `search`: no theorem matched every word, and these match some.
    pub partial: bool,
    /// For `search`: the query searched instead, with a misspelt word corrected.
    pub corrected: Option<String>,
    /// For `search`: matches ranked.
    pub total: i64,
    /// For `find_statement`: why the text does not read as a statement.
    pub problem: Option<String>,
    pub millis: f64,
}

async fn one(pool: &PgPool, config: Config, item: &Item) -> anyhow::Result<Record> {
    let started = Instant::now();
    let mut r = Record {
        set: item.set,
        config: config.label(),
        id: item.id.clone(),
        style: item.style.clone(),
        split: item.split,
        kind: item.kind.clone(),
        answers: item.answers.clone(),
        rank: None,
        hits: Vec::new(),
        partial: false,
        corrected: None,
        total: 0,
        problem: None,
        millis: 0.0,
    };
    let hits: Vec<String> = match config.engine {
        Engine::Search => {
            let res = qed_core::read::search::search_lanes(
                pool,
                &item.query,
                &Default::default(),
                None,
                metrics::COUNTED as i64,
                true,
                config.lanes,
            )
            .await?;
            r.partial = res.partial;
            r.corrected = res.corrected;
            r.total = res.total;
            res.rows.into_iter().map(|t| t.name).collect()
        }
        Engine::FindStatement => {
            let m = qed_core::read::search::find_statement_lanes(
                pool,
                Some(&item.query),
                None,
                None,
                FIND_LIMIT,
                config.lanes,
            )
            .await?;
            r.problem = m.problem;
            let mut names: Vec<String> = Vec::new();
            for t in m
                .by_statement
                .into_iter()
                .chain(m.by_hash)
                .chain(m.by_shape)
                .chain(m.similar.into_iter().map(|(t, _)| t))
            {
                if !names.contains(&t.name) {
                    names.push(t.name);
                }
            }
            names
        }
    };
    r.millis = started.elapsed().as_secs_f64() * 1000.0;
    r.rank = metrics::rank(&hits, &item.answers);
    r.hits = hits.into_iter().take(KEPT).collect();
    Ok(r)
}

/// Run `items` under `config`, in the order of `items`.
pub async fn run(pool: &PgPool, config: Config, items: &[Item]) -> anyhow::Result<Vec<Record>> {
    futures::stream::iter(items)
        .map(|item| one(pool, config, item))
        .buffered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect()
}

/// What a report describes besides the records.
#[derive(Debug, Default, Clone)]
pub struct Context {
    pub commit: String,
    pub declarations: usize,
    pub theorems: usize,
    pub auxiliary: usize,
    pub unrewritten: usize,
    pub load_seconds: f64,
}

fn row(out: &mut String, label: &str, style: &str, m: &Metrics) {
    out.push_str(&format!(
        "| {label} | {style} | {} | {:.3} | {:.3} | {:.3} ± {:.3} | {:.3} | {:.3} | {:.3} |\n",
        m.queries,
        m.r1,
        m.r5,
        m.r10,
        m.r10_margin(),
        m.r50,
        m.mrr,
        m.ndcg10
    ));
}

const HEADER: &str = "| Config | Queries of | Queries | R@1 | R@5 | R@10 | R@50 | MRR | nDCG@10 |\n\
                      | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n";

/// The time each configuration takes on each style of a set without answers.
fn timings(out: &mut String, set: &str, queries: usize, records: &[Record]) {
    out.push_str(&format!(
        "{queries} queries without an answer, timed only.\n\n| Config | Queries | Median ms | p95 ms | Max ms |\n| --- | --- | ---: | ---: | ---: |\n"
    ));
    let mut keys: Vec<(&str, &str)> = Vec::new();
    for r in records.iter().filter(|r| r.set == set) {
        if !keys.contains(&(r.config.as_str(), r.style.as_str())) {
            keys.push((&r.config, &r.style));
        }
    }
    for (config, style) in keys {
        let mut ms: Vec<f64> = records
            .iter()
            .filter(|r| r.set == set && r.config == config && r.style == style)
            .map(|r| r.millis)
            .collect();
        ms.sort_by(f64::total_cmp);
        out.push_str(&format!(
            "| {config} | {style} | {:.0} | {:.0} | {:.0} |\n",
            percentile(&ms, 0.5),
            percentile(&ms, 0.95),
            ms.last().copied().unwrap_or(0.0)
        ));
    }
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let k = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[k]
}

/// The report, in Markdown.
pub fn report(ctx: &Context, items: &[Item], records: &[Record]) -> String {
    let mut out = String::from("# Search evaluation\n\n");
    out.push_str(&format!(
        "Commit `{}`. The corpus has {} declarations of Lean v4.36.0 with Mathlib, Physlib and CSLib \
         (environment `{}`); QED lists {} of its theorems ({} auxiliary ones left out). {} statements \
         are kept as the exporter printed them, where the rewrite to QED's printed form did not read \
         them. Loading and indexing took {:.0} s.\n\n",
        ctx.commit,
        ctx.declarations,
        crate::load::ENVIRONMENT,
        ctx.theorems,
        ctx.auxiliary,
        ctx.unrewritten,
        ctx.load_seconds
    ));
    out.push_str(
        "R@k: share of queries with an answer among the first k results. MRR: mean of 1 / rank of \
         the first answer, counting the first 50. The ± is half a 95% interval for R@10.\n",
    );
    let mut sets: Vec<&'static str> = items.iter().map(|i| i.set).collect();
    sets.dedup();
    for set in sets {
        let of_set: Vec<&Item> = items.iter().filter(|i| i.set == set).collect();
        let answered = of_set.iter().filter(|i| !i.answers.is_empty()).count();
        out.push_str(&format!("\n## {set}\n\n"));
        if answered == 0 {
            timings(&mut out, set, of_set.len(), records);
            continue;
        }
        out.push_str(&format!(
            "{answered} of {} queries ask for a theorem QED lists from this corpus.",
            of_set.len()
        ));
        if answered < of_set.len() {
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for i in of_set.iter().filter(|i| i.answers.is_empty()) {
                *kinds
                    .entry(i.kind.clone().unwrap_or_else(|| "unknown".into()))
                    .or_default() += 1;
            }
            let list: Vec<String> = kinds.iter().map(|(k, n)| format!("{n} {k}")).collect();
            out.push_str(&format!(
                " The others ask for declarations QED does not list or that the corpus lacks, by the \
                 kind the set gives: {}. The rows \"every query\" count them as not found.",
                list.join(", ")
            ));
        }
        out.push_str("\n\n");
        out.push_str(HEADER);
        // In the order they ran.
        let mut configs: Vec<&str> = Vec::new();
        for r in records.iter().filter(|r| r.set == set) {
            if !configs.contains(&r.config.as_str()) {
                configs.push(&r.config);
            }
        }
        for config in &configs {
            let recs: Vec<&Record> = records
                .iter()
                .filter(|r| r.set == set && r.config == *config)
                .collect();
            let metrics_of = |keep: &dyn Fn(&Record) -> bool| {
                let mut m = Metrics::default();
                for r in recs.iter().filter(|r| keep(r)) {
                    m.add(r.rank);
                }
                m.finish()
            };
            let answered = |r: &Record| !r.answers.is_empty();
            row(&mut out, config, "a listed theorem", &metrics_of(&answered));
            for split in [Split::Dev, Split::Test] {
                row(
                    &mut out,
                    config,
                    &format!("a listed theorem, {} split", split.as_str()),
                    &metrics_of(&|r| answered(r) && r.split == split),
                );
            }
            let mut styles: Vec<&str> = recs.iter().map(|r| r.style.as_str()).collect();
            styles.sort();
            styles.dedup();
            if styles.len() > 1 {
                for style in styles {
                    row(
                        &mut out,
                        config,
                        &format!("a listed theorem, {style}"),
                        &metrics_of(&|r| answered(r) && r.style == style),
                    );
                }
            }
            if recs.iter().any(|r| !answered(r)) {
                row(&mut out, config, "every query", &metrics_of(&|_| true));
            }
        }
        out.push_str("\n| Config | Partial matches | Corrected | Median ms | p95 ms |\n| --- | ---: | ---: | ---: | ---: |\n");
        for config in &configs {
            let recs: Vec<&Record> = records
                .iter()
                .filter(|r| r.set == set && r.config == *config)
                .collect();
            let mut ms: Vec<f64> = recs.iter().map(|r| r.millis).collect();
            ms.sort_by(f64::total_cmp);
            out.push_str(&format!(
                "| {config} | {} | {} | {:.0} | {:.0} |\n",
                recs.iter().filter(|r| r.partial).count(),
                recs.iter().filter(|r| r.corrected.is_some()).count(),
                percentile(&ms, 0.5),
                percentile(&ms, 0.95)
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(config: &str, style: &str, split: Split, rank: Option<usize>) -> Record {
        Record {
            set: "S",
            config: config.into(),
            id: format!("x#{style}"),
            style: style.into(),
            split,
            kind: Some("theorem".into()),
            answers: vec!["x".into()],
            rank,
            hits: vec![],
            partial: false,
            corrected: None,
            total: 0,
            problem: None,
            millis: 3.0,
        }
    }

    #[test]
    fn a_report_has_a_row_per_config_and_style() {
        let item = |style: &str, answers: Vec<String>, kind: &str| Item {
            set: "S",
            id: format!("x#{style}"),
            style: style.into(),
            split: Split::Dev,
            query: "q".into(),
            target: "x".into(),
            kind: Some(kind.into()),
            answers,
        };
        let items = vec![
            item("a", vec!["x".into()], "theorem"),
            item("b", vec!["x".into()], "theorem"),
            item("b", vec![], "structure"),
        ];
        let mut unanswered = record("search", "b", Split::Dev, None);
        unanswered.answers.clear();
        let records = vec![
            record("search", "a", Split::Dev, Some(1)),
            record("search", "b", Split::Test, Some(20)),
            unanswered,
        ];
        let text = report(&Context::default(), &items, &records);
        assert!(text.contains("2 of 3 queries"), "{text}");
        assert!(text.contains("1 structure"), "{text}");
        assert!(
            text.contains("| search | a listed theorem | 2 | 0.500 |"),
            "{text}"
        );
        assert!(
            text.contains("| search | a listed theorem, b | 1 | 0.000 |"),
            "{text}"
        );
        assert!(text.contains("| search | every query | 3 |"), "{text}");
    }
}
