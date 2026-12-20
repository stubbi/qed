//! Premise retrieval, ADR 0057's Work 1: how often search puts among its first results the
//! theorems a real proof cites, given the statement that proof proves.
//!
//! - `premises`: Mathlib theorems drawn by the SHA-256 of their names, from each area of Mathlib
//!   (`Mathlib.Algebra`, `Mathlib.Topology`, …) in proportion to its size and at least [`FLOOR`]
//!   from each, the areas of tooling ([`TOOLING`]) left out. A query is the theorem's
//!   statement. Its answers are the theorems its proof cites: the constants of its proof that its
//!   type does not name, kept when QED lists them, less instances, the theorem's own module and
//!   the [`STOP`] theorems proofs across the corpus cite most (`congrArg`, `of_eq_true`, …). A
//!   theorem whose proof cites none of them is left out, and so is a restatement, one with an
//!   answer whose statement is its own.
//! - `closing`: theorems whose proof cites one theorem and no other, drawn the same way. That
//!   theorem is the answer: what `exact?` would find.
//!
//! Results leave out the theorem and the rest of its module, as if the theorem were new. The
//! benchmark loads the corpus without the proofs of the theorems it asks about
//! ([`withhold`]), so how often a theorem is used does not count their citations.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Instant;

use futures::StreamExt;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, QueryBuilder};

use qed_core::read::constants;
use qed_core::read::search::{self, Lanes};

use crate::conclusion::{self, Fit};
use crate::corpus::{Read, Theorem};
use crate::metrics::COUNTED;
use crate::sets::{Split, split_of};

pub const PREMISES: &str = "premises";
pub const CLOSING: &str = "closing";

/// The theorems proofs cite most, left out of the answers.
pub const STOP: usize = 50;
/// The fewest theorems drawn from an area of Mathlib that has as many.
pub const FLOOR: usize = 5;
/// Areas of Mathlib that hold tooling rather than mathematics.
pub const TOOLING: [&str; 6] = [
    "Deprecated",
    "Lean",
    "Mathport",
    "Tactic",
    "Testing",
    "Util",
];

/// The query styles: the signature with the theorem's name, the same without it, and what
/// follows its colon. The conclusion lane reads the statement as a term instead.
pub const NAMED: &str = "named";
pub const STATEMENT: &str = "statement";
pub const TARGET: &str = "target";
pub const TERM: &str = "term";
pub const STYLES: [&str; 3] = [NAMED, STATEMENT, TARGET];

/// Results a search is asked for, before the theorem's module is taken out of them.
const FETCH: i64 = 100;
/// Queries run at once.
const CONCURRENCY: usize = 8;
/// Hits a record keeps.
const KEPT: usize = 10;
/// Reciprocal rank fusion's constant.
const RRF_K: f64 = 60.0;

pub const FULL_TEXT: &str = "search, full text alone";
pub const CONSTANTS: &str = "constants lane alone";
pub const SEARCH: &str = "search + constants ×4 (today)";
pub const FIND: &str = "find_statement";
pub const CONCLUSION: &str = "conclusion match (sketch)";
pub const FUSED: &str = "today + conclusion match, fused";
pub const CONSTANTS_FUSED: &str = "constants lane + conclusion match, fused";

/// One theorem asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    pub set: &'static str,
    /// Its index among the corpus's theorems.
    pub theorem: usize,
    pub name: String,
    pub module: String,
    pub area: String,
    pub split: Split,
    pub answers: Vec<String>,
    /// The signature as Lean prints it with notation, without the name.
    pub statement: String,
}

impl Goal {
    pub fn text(&self, style: &str) -> String {
        match style {
            NAMED => format!("{} {}", self.name, self.statement),
            TARGET => target(&self.statement).to_string(),
            _ => self.statement.clone(),
        }
    }
}

/// What follows the colon of a signature, `Nat.Prime p → 2 ≤ p` for `{p : ℕ} : Nat.Prime p → 2 ≤ p`.
pub fn target(signature: &str) -> &str {
    let mut depth = 0i32;
    for (i, c) in signature.char_indices() {
        match c {
            '(' | '{' | '[' | '⦃' | '⟨' => depth += 1,
            ')' | '}' | ']' | '⦄' | '⟩' => depth -= 1,
            ':' if depth == 0 && !signature[i + 1..].starts_with('=') => {
                return signature[i + 1..].trim();
            }
            _ => {}
        }
    }
    signature.trim()
}

/// The sets and how they were drawn.
#[derive(Debug, Clone, Default)]
pub struct Sets {
    pub goals: Vec<Goal>,
    /// The stop list, with how many proofs cite each.
    pub stop: Vec<(String, u32)>,
    /// Theorems left out as restatements.
    pub restatements: usize,
    /// Theorems each set could draw from.
    pub pools: BTreeMap<&'static str, usize>,
}

/// A theorem a set may draw: its area, its index and its answers' indexes.
type Candidate<'a> = (&'a str, usize, Vec<usize>);

/// The area of Mathlib `t` belongs to, unless it is not Mathlib's or is tooling.
fn area(t: &Theorem) -> Option<&str> {
    if t.library != "Mathlib" {
        return None;
    }
    let area = t.module.strip_prefix("Mathlib.")?.split('.').next()?;
    (!TOOLING.contains(&area)).then_some(area)
}

/// How many proofs cite each theorem, by index, but the proofs of `left_out`.
pub fn citations(theorems: &[Theorem], left_out: &HashSet<usize>) -> Vec<u32> {
    let index: HashMap<&str, usize> = (theorems.iter().enumerate())
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();
    let mut cited = vec![0u32; theorems.len()];
    for (i, t) in theorems.iter().enumerate() {
        if left_out.contains(&i) {
            continue;
        }
        for r in &t.proof_refs {
            if let Some(&p) = index.get(r.as_str()) {
                cited[p] += 1;
            }
        }
    }
    cited
}

/// The `premises` set of `premises` theorems and the `closing` set of `closing`, with a stop
/// list of `stop`.
pub fn sets(read: &Read, premises: usize, closing: usize, stop: usize) -> Sets {
    let theorems = &read.theorems;
    let index: HashMap<&str, usize> = (theorems.iter().enumerate())
        .map(|(i, t)| (t.name.as_str(), i))
        .collect();
    let cited = citations(theorems, &HashSet::new());
    let mut order: Vec<usize> = (0..theorems.len()).filter(|&i| cited[i] > 0).collect();
    order.sort_by(|&a, &b| (cited[b].cmp(&cited[a])).then(theorems[a].name.cmp(&theorems[b].name)));
    order.truncate(stop);
    let stopped: HashSet<usize> = order.iter().copied().collect();
    let mut out = Sets {
        stop: (order.iter())
            .map(|&i| (theorems[i].name.clone(), cited[i]))
            .collect(),
        ..Default::default()
    };
    let mut pools: BTreeMap<&'static str, Vec<Candidate<'_>>> = BTreeMap::new();
    for (i, t) in theorems.iter().enumerate() {
        let Some(area) = area(t) else { continue };
        if t.instance || t.deprecated_to.is_some() || t.written.is_none() {
            continue;
        }
        let answers: Vec<usize> = (t.proof_refs.iter())
            .filter_map(|r| index.get(r.as_str()).copied())
            .filter(|&p| {
                p != i
                    && !stopped.contains(&p)
                    && !theorems[p].instance
                    && theorems[p].module != t.module
            })
            .collect();
        if answers.is_empty() {
            continue;
        }
        if answers
            .iter()
            .any(|&p| theorems[p].type_text == t.type_text)
        {
            out.restatements += 1;
            continue;
        }
        let cites_theorems = (t.proof_refs.iter())
            .filter(|r| index.contains_key(r.as_str()) || read.auxiliary_theorems.contains(*r))
            .count();
        if cites_theorems == 1 && answers.len() == 1 {
            pools
                .entry(CLOSING)
                .or_default()
                .push((area, i, answers.clone()));
        }
        pools.entry(PREMISES).or_default().push((area, i, answers));
    }
    for (set, n) in [(PREMISES, premises), (CLOSING, closing)] {
        let pool = pools.remove(set).unwrap_or_default();
        out.pools.insert(set, pool.len());
        for (area, i, answers) in draw(set, pool, n, theorems) {
            let t = &theorems[i];
            let mut answers: Vec<String> =
                answers.iter().map(|&p| theorems[p].name.clone()).collect();
            answers.sort();
            out.goals.push(Goal {
                set,
                theorem: i,
                name: t.name.clone(),
                module: t.module.clone(),
                area: area.to_string(),
                split: split_of(&t.name),
                answers,
                statement: t.written.clone().unwrap_or_default(),
            });
        }
    }
    out
}

/// About `n` of `pool`, from each area in proportion to its size and at least [`FLOOR`], each
/// area's those whose names hash lowest.
fn draw<'a>(
    set: &str,
    pool: Vec<Candidate<'a>>,
    n: usize,
    theorems: &[Theorem],
) -> Vec<Candidate<'a>> {
    let total = pool.len().max(1);
    let mut by_area: BTreeMap<&str, Vec<(Vec<u8>, Candidate<'a>)>> = BTreeMap::new();
    for item in pool {
        let key = Sha256::digest(format!("{set}\n{}", theorems[item.1].name)).to_vec();
        by_area.entry(item.0).or_default().push((key, item));
    }
    let mut out = Vec::new();
    for (_, mut items) in by_area {
        if n == 0 {
            break;
        }
        items.sort_by(|a, b| a.0.cmp(&b.0));
        let share = (n as f64 * items.len() as f64 / total as f64).round() as usize;
        let quota = share.max(FLOOR.min(items.len()));
        out.extend(items.into_iter().take(quota).map(|x| x.1));
    }
    out
}

/// Load the theorems of `sets` without what their proofs cite.
pub fn withhold(theorems: &mut [Theorem], sets: &Sets) {
    for g in &sets.goals {
        let t = &mut theorems[g.theorem];
        t.uses = t.type_refs.clone();
    }
}

/// One query's outcome under one lane.
#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub set: &'static str,
    pub lane: &'static str,
    pub style: &'static str,
    pub id: String,
    pub split: Split,
    pub area: String,
    pub answers: Vec<String>,
    /// The rank, from 1, of each answer found among the first [`COUNTED`] results.
    pub found: Vec<(String, usize)>,
    /// The query was cut to `search::QUERY_CHARS` characters, as the API takes it.
    pub cut: bool,
    pub hits: Vec<String>,
    pub millis: f64,
    /// The first [`COUNTED`] results, for fusing.
    #[serde(skip)]
    pub ranked: Vec<String>,
}

/// The query search is sent: cut to the characters the API takes.
fn cut(q: &str) -> (String, bool) {
    let n = q.chars().count();
    (
        q.chars().take(search::QUERY_CHARS).collect(),
        n > search::QUERY_CHARS,
    )
}

/// The constants lane alone: the theorems that name the query's rarest constants, as search
/// takes them, ranked by the weight of the query's constants they name, then by use.
async fn constants_alone(pool: &PgPool, q: &str) -> anyhow::Result<Vec<String>> {
    let resolved = constants::resolve(pool, &constants::mentions(q)).await;
    let Some(rare) = resolved.rare(search::STRUCTURAL_CAP) else {
        return Ok(Vec::new());
    };
    let mut b: QueryBuilder<'_, Postgres> = QueryBuilder::new(format!(
        "with s as materialized (
            select t.name, sh.constants
            from statement_shapes sh join theorems t on t.latest_declaration_id = sh.declaration_id
            where t.status in {} and t.visibility = 'public' and sh.constants && ",
        qed_core::read::LISTED_SQL
    ));
    b.push_bind(rare)
        .push("::text[] limit ")
        .push_bind(search::STRUCTURAL_CAP)
        .push(") select s.name from s left join web_usage_stats u on u.name = s.name order by (0");
    for (names, weight, _) in &resolved.groups {
        b.push(" + (case when s.constants && ")
            .push_bind(names.clone())
            .push("::text[] then ")
            .push_bind(*weight)
            .push("::float8 else 0 end)");
    }
    b.push(") desc, coalesce(u.used_by, 0) desc, s.name limit ")
        .push_bind(FETCH);
    Ok(b.build_query_scalar::<String>().fetch_all(pool).await?)
}

/// Where each listed theorem is declared.
pub struct Modules<'a>(HashMap<&'a str, &'a str>);

impl<'a> Modules<'a> {
    pub fn new(theorems: &'a [Theorem]) -> Modules<'a> {
        Modules(
            (theorems.iter())
                .map(|t| (t.name.as_str(), t.module.as_str()))
                .collect(),
        )
    }

    /// `names` less `goal` and the rest of its module, each once, at most [`COUNTED`].
    fn keep(&self, goal: &Goal, names: Vec<String>) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for n in names {
            if n == goal.name
                || self.0.get(n.as_str()) == Some(&goal.module.as_str())
                || out.contains(&n)
            {
                continue;
            }
            out.push(n);
            if out.len() == COUNTED {
                break;
            }
        }
        out
    }
}

fn outcome(
    goal: &Goal,
    lane: &'static str,
    style: &'static str,
    ranked: Vec<String>,
    cut: bool,
    millis: f64,
) -> Outcome {
    let found = (goal.answers.iter())
        .filter_map(|a| {
            let r = ranked.iter().position(|h| h == a)?;
            Some((a.clone(), r + 1))
        })
        .collect();
    Outcome {
        set: goal.set,
        lane,
        style,
        id: goal.name.clone(),
        split: goal.split,
        area: goal.area.clone(),
        answers: goal.answers.clone(),
        found,
        cut,
        hits: ranked.iter().take(KEPT).cloned().collect(),
        millis,
        ranked,
    }
}

async fn one(
    pool: &PgPool,
    modules: &Modules<'_>,
    goal: &Goal,
    lane: &'static str,
    style: &'static str,
) -> anyhow::Result<Outcome> {
    let started = Instant::now();
    let (q, was_cut) = cut(&goal.text(style));
    let names: Vec<String> = match lane {
        FULL_TEXT | SEARCH => {
            let lanes = if lane == SEARCH {
                Lanes::default()
            } else {
                Lanes::LEXICAL
            };
            let res = search::search_lanes(pool, &q, &Default::default(), None, FETCH, true, lanes)
                .await?;
            res.rows.into_iter().map(|t| t.name).collect()
        }
        CONSTANTS => constants_alone(pool, &q).await?,
        _ => {
            let m = search::find_statement_lanes(
                pool,
                Some(&goal.statement),
                None,
                None,
                COUNTED as i64,
                Lanes::default(),
            )
            .await?;
            (m.by_statement.into_iter())
                .chain(m.by_hash)
                .chain(m.by_shape)
                .chain(m.similar.into_iter().map(|(t, _)| t))
                .map(|t| t.name)
                .collect()
        }
    };
    let millis = started.elapsed().as_secs_f64() * 1000.0;
    let was_cut = was_cut && lane != FIND;
    Ok(outcome(
        goal,
        lane,
        style,
        modules.keep(goal, names),
        was_cut,
        millis,
    ))
}

/// What the conclusion lane read.
#[derive(Debug, Clone, Copy, Default)]
pub struct Coverage {
    pub theorems: usize,
    pub statements_read: usize,
    pub goals: usize,
    pub goals_read: usize,
}

/// Run every lane on every goal of `sets`.
pub async fn run(
    pool: &PgPool,
    theorems: &[Theorem],
    sets: &Sets,
) -> anyhow::Result<(Vec<Outcome>, Coverage)> {
    let modules = Modules::new(theorems);
    let mut out = Vec::new();
    let mut jobs: Vec<(&Goal, &'static str, &'static str)> = Vec::new();
    for lane in [FULL_TEXT, CONSTANTS, SEARCH] {
        for style in STYLES {
            for g in &sets.goals {
                jobs.push((g, lane, style));
            }
        }
    }
    for g in &sets.goals {
        jobs.push((g, FIND, STATEMENT));
    }
    eprintln!("premises: {} searches", jobs.len());
    let results: Vec<anyhow::Result<Outcome>> = futures::stream::iter(&jobs)
        .map(|&(g, lane, style)| one(pool, &modules, g, lane, style))
        .buffered(CONCURRENCY)
        .collect()
        .await;
    for r in results {
        out.push(r?);
    }
    // The sketch, in memory.
    let left_out: HashSet<usize> = sets.goals.iter().map(|g| g.theorem).collect();
    let statements: Vec<&str> = theorems.iter().map(|t| t.type_full.as_str()).collect();
    let started = Instant::now();
    let mut lane = conclusion::Lane::new(&statements, citations(theorems, &left_out));
    eprintln!(
        "conclusion lane: read {} of {} statements in {:.0} s",
        lane.read,
        theorems.len(),
        started.elapsed().as_secs_f64()
    );
    let mut coverage = Coverage {
        theorems: theorems.len(),
        statements_read: lane.read,
        goals: sets.goals.len(),
        goals_read: 0,
    };
    let mut sketch: HashMap<(&str, &str), Outcome> = HashMap::new();
    for g in &sets.goals {
        let started = Instant::now();
        let hits: Vec<(usize, Fit)> = match lane.goal(&theorems[g.theorem].type_full) {
            Some(shape) => {
                coverage.goals_read += 1;
                lane.search(
                    &shape,
                    |p| p == g.theorem || theorems[p].module == g.module,
                    COUNTED,
                )
            }
            None => Vec::new(),
        };
        let names = hits
            .into_iter()
            .map(|(p, _)| theorems[p].name.clone())
            .collect();
        let millis = started.elapsed().as_secs_f64() * 1000.0;
        let o = outcome(g, CONCLUSION, TERM, names, false, millis);
        sketch.insert((g.set, g.name.as_str()), o.clone());
        out.push(o);
    }
    // Today's search, and the constants lane without full text, each fused with the sketch.
    let mut fused = Vec::new();
    for o in out
        .iter()
        .filter(|o| o.lane == SEARCH || o.lane == CONSTANTS)
    {
        let Some(c) = sketch.get(&(o.set, o.id.as_str())) else {
            continue;
        };
        let Some(g) = sets.goals.iter().find(|g| g.set == o.set && g.name == o.id) else {
            continue;
        };
        let ranked = rrf(&[&o.ranked, &c.ranked]);
        fused.push(outcome(
            g,
            if o.lane == SEARCH {
                FUSED
            } else {
                CONSTANTS_FUSED
            },
            o.style,
            ranked,
            o.cut,
            o.millis + c.millis,
        ));
    }
    out.extend(fused);
    Ok((out, coverage))
}

/// `lists` fused by reciprocal rank, at most [`COUNTED`].
pub fn rrf(lists: &[&Vec<String>]) -> Vec<String> {
    let mut score: HashMap<&str, (f64, usize)> = HashMap::new();
    for list in lists {
        for (r, n) in list.iter().enumerate() {
            let e = score.entry(n.as_str()).or_insert((0.0, usize::MAX));
            e.0 += 1.0 / (RRF_K + r as f64 + 1.0);
            e.1 = e.1.min(r);
        }
    }
    let mut out: Vec<(&str, f64, usize)> = score.into_iter().map(|(n, (s, r))| (n, s, r)).collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.2.cmp(&b.2)).then(a.0.cmp(b.0)));
    out.into_iter()
        .take(COUNTED)
        .map(|x| x.0.to_string())
        .collect()
}

/// Recall and rank over queries with several answers.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Scores {
    pub queries: usize,
    pub recall1: f64,
    pub recall10: f64,
    pub recall50: f64,
    pub any10: f64,
    pub all10: f64,
    pub mrr: f64,
    /// Half a 95% interval for Recall@10.
    pub margin10: f64,
    pub p50: f64,
    pub p95: f64,
}

pub fn scores<'a>(outcomes: impl Iterator<Item = &'a Outcome>) -> Scores {
    let mut s = Scores::default();
    let mut squares = 0.0;
    let mut ms = Vec::new();
    for o in outcomes {
        s.queries += 1;
        ms.push(o.millis);
        let n = o.answers.len().max(1) as f64;
        let within = |k: usize| o.found.iter().filter(|f| f.1 <= k).count() as f64;
        s.recall1 += within(1) / n;
        let r10 = within(10) / n;
        s.recall10 += r10;
        squares += r10 * r10;
        s.recall50 += within(50) / n;
        if within(10) > 0.0 {
            s.any10 += 1.0;
        }
        if within(10) == o.answers.len() as f64 {
            s.all10 += 1.0;
        }
        if let Some(first) = o.found.iter().map(|f| f.1).min() {
            s.mrr += 1.0 / first as f64;
        }
    }
    let q = s.queries.max(1) as f64;
    for v in [
        &mut s.recall1,
        &mut s.recall10,
        &mut s.recall50,
        &mut s.any10,
        &mut s.all10,
        &mut s.mrr,
    ] {
        *v /= q;
    }
    let var = (squares / q - s.recall10 * s.recall10).max(0.0);
    s.margin10 = 1.96 * (var / q).sqrt();
    ms.sort_by(f64::total_cmp);
    let pct = |p: f64| {
        ms.get(((ms.len().max(1) - 1) as f64 * p).round() as usize)
            .copied()
            .unwrap_or(0.0)
    };
    s.p50 = pct(0.5);
    s.p95 = pct(0.95);
    s
}

const LANES: [&str; 7] = [
    FULL_TEXT,
    CONSTANTS,
    SEARCH,
    FIND,
    CONCLUSION,
    FUSED,
    CONSTANTS_FUSED,
];

fn table(out: &mut String, outcomes: &[&Outcome], keep: &dyn Fn(&Outcome) -> bool) {
    out.push_str(
        "| Lane | Query | Queries | Recall@1 | Recall@10 | Recall@50 | any@10 | all@10 | MRR | p50 ms | p95 ms |\n\
         | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    );
    for lane in LANES {
        for style in [NAMED, STATEMENT, TARGET, TERM] {
            let s = scores(
                outcomes
                    .iter()
                    .copied()
                    .filter(|o| o.lane == lane && o.style == style && keep(o)),
            );
            if s.queries == 0 {
                continue;
            }
            out.push_str(&format!(
                "| {lane} | {style} | {} | {:.3} | {:.3} ± {:.3} | {:.3} | {:.3} | {:.3} | {:.3} | {:.0} | {:.0} |\n",
                s.queries,
                s.recall1,
                s.recall10,
                s.margin10,
                s.recall50,
                s.any10,
                s.all10,
                s.mrr,
                s.p50,
                s.p95
            ));
        }
    }
}

/// The premise sections of the report, in Markdown.
pub fn report(sets: &Sets, outcomes: &[Outcome], coverage: Coverage) -> String {
    let mut out = String::from("\n## Premise retrieval\n\n");
    let stop: Vec<String> = (sets.stop.iter().take(8))
        .map(|(n, c)| format!("`{n}` ({c})"))
        .collect();
    out.push_str(&format!(
        "Mathlib theorems drawn by hash from each area of Mathlib in proportion to its size, at \
         least {FLOOR} from each, without the areas {}. A query is the theorem's statement; its \
         answers are the theorems its proof cites, less instances, its own module and the {} \
         theorems proofs cite most: {}, …. {} restatements were left out. Results leave out the \
         theorem and its module, and the database was loaded without the proofs asked about.\n\n\
         Query: `named` is the signature with the theorem's name, `statement` the same without \
         it, `target` what follows its colon; search takes the first {} characters, as the API \
         does. `term`: the conclusion lane reads the statement as a term. Recall@k: the share of \
         a query's answers among its first k results, averaged; any@10: a query with an answer \
         among the first 10 (R@10 above); all@10: every answer among the first 10; MRR counts \
         the first answer within {COUNTED}. The ± is half a 95% interval. The lanes that ask \
         the database run {CONCURRENCY} queries at once, as MathlibQR's do; the conclusion lane \
         runs in memory, one query at a time, so its times are not a database's. Fused: \
         reciprocal rank fusion (k = {RRF_K}) of today's search, or of the constants lane alone, \
         with the conclusion lane, timed as the sum of both. There is no \
         dense lane to measure (ADR 0054 proposes one).\n\n\
         The conclusion lane read {} of {} statements and {} of {} goals.\n",
        TOOLING.join(", "),
        sets.stop.len(),
        stop.join(", "),
        sets.restatements,
        search::QUERY_CHARS,
        coverage.statements_read,
        coverage.theorems,
        coverage.goals_read,
        coverage.goals
    ));
    for set in [PREMISES, CLOSING] {
        let goals: Vec<&Goal> = sets.goals.iter().filter(|g| g.set == set).collect();
        if goals.is_empty() {
            continue;
        }
        let mut counts: Vec<usize> = goals.iter().map(|g| g.answers.len()).collect();
        counts.sort();
        let mut areas: BTreeMap<&str, usize> = BTreeMap::new();
        for g in &goals {
            *areas.entry(&g.area).or_default() += 1;
        }
        let areas: Vec<String> = areas.iter().map(|(a, n)| format!("{a} {n}")).collect();
        let recs: Vec<&Outcome> = outcomes.iter().filter(|o| o.set == set).collect();
        let cut = (recs.iter())
            .filter(|o| o.lane == SEARCH && o.cut)
            .map(|o| o.style)
            .fold(BTreeMap::<&str, usize>::new(), |mut m, s| {
                *m.entry(s).or_default() += 1;
                m
            });
        let cut: Vec<String> = cut.iter().map(|(s, n)| format!("{n} {s}")).collect();
        out.push_str(&format!(
            "\n### {set}\n\n{} theorems of {} that qualify. Answers per query: median {}, mean \
             {:.1}, most {}. By area: {}. Cut to {} characters: {}.\n\n",
            goals.len(),
            sets.pools.get(set).copied().unwrap_or(0),
            counts[counts.len() / 2],
            counts.iter().sum::<usize>() as f64 / counts.len() as f64,
            counts.last().copied().unwrap_or(0),
            areas.join(", "),
            search::QUERY_CHARS,
            if cut.is_empty() {
                "none".to_string()
            } else {
                cut.join(", ")
            }
        ));
        table(&mut out, &recs, &|_| true);
        out.push_str("\nTest split only:\n\n");
        table(&mut out, &recs, &|o| o.split == Split::Test);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn theorem(name: &str, module: &str, proof: &[&str]) -> Theorem {
        Theorem {
            name: name.into(),
            module: module.into(),
            library: module.split('.').next().unwrap().into(),
            line: None,
            type_text: format!("statement of {name}"),
            docstring: None,
            uses: vec![],
            type_refs: vec!["Nat".into()],
            proof_refs: proof.iter().map(|s| s.to_string()).collect(),
            type_full: "True".into(),
            instance: false,
            written: Some(format!("(n : ℕ) : {name} n")),
            deprecated_to: None,
        }
    }

    fn read() -> Read {
        let mut theorems = vec![
            theorem("congrArg", "Init.Prelude", &[]),
            theorem("Nat.le_of_lt", "Mathlib.Order.Basic", &["congrArg"]),
            theorem("Nat.lt_irrefl", "Mathlib.Order.Basic", &["congrArg"]),
            theorem("Nat.inst", "Mathlib.Order.Basic", &["congrArg"]),
            theorem(
                "Nat.two_le",
                "Mathlib.Data.Nat.Prime",
                &[
                    "congrArg",
                    "Nat.le_of_lt",
                    "Nat.inst",
                    "Nat.add",
                    "Nat.two_le_aux",
                ],
            ),
            theorem("Nat.two_le_aux", "Mathlib.Data.Nat.Prime", &["congrArg"]),
            theorem("Nat.one_le", "Mathlib.Data.Nat.Prime", &["Nat.le_of_lt"]),
            theorem(
                "Nat.same",
                "Mathlib.Data.Nat.Prime",
                &["Nat.lt_irrefl", "congrArg"],
            ),
            theorem(
                "Nat.with_aux",
                "Mathlib.Data.Nat.Prime",
                &["Nat.le_of_lt", "Nat.foo.eq_1"],
            ),
            theorem("Tac.lemma", "Mathlib.Tactic.Ring", &["Nat.le_of_lt"]),
        ];
        theorems[3].instance = true;
        theorems[7].type_text = theorems[2].type_text.clone();
        Read {
            theorems,
            auxiliary_theorems: ["Nat.foo.eq_1".to_string()].into_iter().collect(),
            ..Default::default()
        }
    }

    #[test]
    fn answers_are_the_cited_theorems_a_search_could_offer() {
        let sets = sets(&read(), 100, 100, 1);
        assert_eq!(sets.stop, [("congrArg".to_string(), 6)]);
        let premises: Vec<&Goal> = sets.goals.iter().filter(|g| g.set == PREMISES).collect();
        let names: Vec<&str> = premises.iter().map(|g| g.name.as_str()).collect();
        // Not the stop list, an instance, a definition or the module's own; not a restatement,
        // nor tooling.
        assert!(!names.contains(&"Nat.same"), "{names:?}");
        assert!(!names.contains(&"Tac.lemma"), "{names:?}");
        assert_eq!(sets.restatements, 1);
        let two = premises.iter().find(|g| g.name == "Nat.two_le").unwrap();
        assert_eq!(two.answers, ["Nat.le_of_lt"]);
        assert_eq!(two.area, "Data");
        // Its proof cites two theorems besides the stop list's, so it does not close.
        let closing: Vec<&str> = (sets.goals.iter())
            .filter(|g| g.set == CLOSING)
            .map(|g| g.name.as_str())
            .collect();
        assert_eq!(closing, ["Nat.one_le"]);
        assert_eq!(sets.pools[CLOSING], 1);
    }

    #[test]
    fn withheld_proofs_cite_nothing() {
        let mut r = read();
        r.theorems[4].uses = vec!["Nat".into(), "Nat.le_of_lt".into()];
        let s = sets(&r, 100, 100, 1);
        withhold(&mut r.theorems, &s);
        assert_eq!(r.theorems[4].uses, ["Nat"]);
        let left_out: HashSet<usize> = s.goals.iter().map(|g| g.theorem).collect();
        assert!(left_out.contains(&4));
        let cited = citations(&r.theorems, &left_out);
        assert_eq!(cited[1], 1, "only Tac.lemma's proof counts, not the goals'");
    }

    #[test]
    fn the_target_is_what_follows_the_colon() {
        assert_eq!(
            target("{p : ℕ} : Nat.Prime p → 2 ≤ p"),
            "Nat.Prime p → 2 ≤ p"
        );
        assert_eq!(target(": True"), "True");
        assert_eq!(target("(h : ⟨a, b⟩ = c) : x ∈ s"), "x ∈ s");
    }

    #[test]
    fn scores_count_each_answer() {
        let goal = Goal {
            set: PREMISES,
            theorem: 0,
            name: "T".into(),
            module: "M".into(),
            area: "A".into(),
            split: Split::Test,
            answers: vec!["a".into(), "b".into()],
            statement: ": True".into(),
        };
        let ranked = |names: &[&str]| names.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let hit = outcome(&goal, SEARCH, NAMED, ranked(&["a", "x", "b"]), false, 2.0);
        let miss = outcome(&goal, SEARCH, NAMED, ranked(&["x"]), false, 4.0);
        let s = scores([hit, miss].iter());
        assert_eq!(s.queries, 2);
        assert!((s.recall1 - 0.25).abs() < 1e-9);
        assert!((s.recall10 - 0.5).abs() < 1e-9);
        assert!((s.any10 - 0.5).abs() < 1e-9);
        assert!((s.all10 - 0.5).abs() < 1e-9);
        assert!((s.mrr - 0.5).abs() < 1e-9);
        assert_eq!(s.p50, 4.0);
    }

    #[test]
    fn module_mates_and_the_theorem_leave_the_results() {
        let r = read();
        let modules = Modules::new(&r.theorems);
        let goal = Goal {
            set: PREMISES,
            theorem: 4,
            name: "Nat.two_le".into(),
            module: "Mathlib.Data.Nat.Prime".into(),
            area: "Data".into(),
            split: Split::Dev,
            answers: vec![],
            statement: String::new(),
        };
        let names = [
            "Nat.two_le",
            "Nat.one_le",
            "Nat.le_of_lt",
            "Nat.le_of_lt",
            "Other.x",
        ];
        let kept = modules.keep(&goal, names.iter().map(|s| s.to_string()).collect());
        assert_eq!(kept, ["Nat.le_of_lt", "Other.x"]);
    }

    #[test]
    fn fusion_rewards_agreement() {
        let a: Vec<String> = ["x", "y", "z"].iter().map(|s| s.to_string()).collect();
        let b: Vec<String> = ["z", "w"].iter().map(|s| s.to_string()).collect();
        assert_eq!(rrf(&[&a, &b]), ["z", "x", "w", "y"]);
    }
}
