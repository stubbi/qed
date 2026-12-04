//! What a dry run prints: the candidates an adapter would queue, those it would store as skipped,
//! and what it refused, counted, so that the operator can check the numbers before a real run.

use std::collections::BTreeMap;
use std::fmt::Write;

use qed_verify::spec::Spec;

use super::Discovery;

/// Most reasons a summary names one by one; the rest are counted together.
const REASONS: usize = 25;

pub fn summary(source: &str, d: &Discovery, list: bool) -> String {
    let mut out = String::new();
    let queued: Vec<_> = d.candidates.iter().filter(|c| c.skip.is_none()).collect();
    let skipped: Vec<_> = d.candidates.iter().filter(|c| c.skip.is_some()).collect();
    let _ = writeln!(
        out,
        "{source}: dry run, nothing stored or queued; {} candidates, {} refused",
        d.candidates.len(),
        d.refused.len()
    );
    let mut by_env: BTreeMap<&str, usize> = BTreeMap::new();
    let (mut in_dir, mut compared) = (0, 0);
    for c in &queued {
        *by_env
            .entry(c.environment.as_deref().unwrap_or("(the worker chooses)"))
            .or_default() += 1;
        if let Spec::Project(p) = &c.spec {
            in_dir += usize::from(p.path.is_some());
            compared += usize::from(!p.comparators.is_empty());
        }
    }
    let _ = writeln!(out, "would queue {}", queued.len());
    for (e, n) in &by_env {
        let _ = writeln!(out, "  {n:>6}  {e}");
    }
    let _ = writeln!(
        out,
        "  of them {in_dir} in a directory of their repository, {compared} with comparator configurations"
    );
    let _ = writeln!(out, "would store as skipped {}", skipped.len());
    reasons(&mut out, skipped.iter().filter_map(|c| c.skip.as_deref()));
    let _ = writeln!(out, "refused {}", d.refused.len());
    reasons(&mut out, d.refused.iter().map(|(_, r)| r.as_str()));
    if list {
        for c in &d.candidates {
            let what = match (&c.skip, &c.environment) {
                (Some(why), _) => format!("skip   {why}"),
                (None, Some(e)) => format!("queue  {e}"),
                (None, None) => "queue".to_string(),
            };
            let _ = writeln!(out, "{}  {what}", c.external_id);
        }
        for (id, why) in &d.refused {
            let _ = writeln!(out, "{id}  refused  {why}");
        }
    }
    out
}

fn reasons<'a>(out: &mut String, all: impl Iterator<Item = &'a str>) {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in all {
        *counts.entry(r).or_default() += 1;
    }
    let mut v: Vec<(&str, usize)> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    for (r, n) in v.iter().take(REASONS) {
        let _ = writeln!(out, "  {n:>6}  {r}");
    }
    if v.len() > REASONS {
        let rest: usize = v[REASONS..].iter().map(|(_, n)| n).sum();
        let _ = writeln!(out, "  {rest:>6}  ({} other reasons)", v.len() - REASONS);
    }
}
