//! Print the checked file of every Lean task of the built-in course that needs nothing beyond
//! Lean's own library, as the site composes it ([`Course::file`]), once with the video's
//! solution and once with the starter. The browser build of Lean
//! (`deploy/lean-browser/bench.mjs`) checks these files, so it checks exactly what QED checks.
//!
//! usage: `cargo run -p qed-web --example course_files > course-files.json`
//!
//! Output: a JSON array of `{task, variant, file, line, column, error}`, where `line` and
//! `column` (from 1 and 0) are the end of the learner's region, where the page asks for the
//! goals, and `error` is the error a task expects (`require.error`), or null.

use qed_web::course::{Course, TaskKind};
use serde_json::json;

fn main() {
    let course = Course::builtin();
    let mut out = Vec::new();
    for e in &course.episodes {
        for (i, t) in e.tasks.iter().enumerate() {
            let n = i + 1;
            if t.kind != TaskKind::Lean || t.needs.is_some() {
                continue;
            }
            let first = course.region_line(e, n, t);
            for (variant, region) in [("solution", &t.solution), ("starter", &t.starter)] {
                if region.trim().is_empty() {
                    continue;
                }
                let file = course.file(e, n, t, region);
                let lines: Vec<&str> = region.trim_end().lines().collect();
                let line = first + lines.len().max(1) as i32 - 1;
                let column = lines.last().map_or(0, |l| l.chars().count());
                out.push(json!({
                    "task": format!("{}/{n}", e.code),
                    "variant": variant,
                    "file": file,
                    "line": line,
                    "column": column,
                    "error": t.require.error,
                }));
            }
        }
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&out).expect("the files serialise")
    );
}
