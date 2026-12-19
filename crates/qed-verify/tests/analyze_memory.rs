//! How much of a large pair's memory stays in the process that runs it, with the analysis in a
//! child (as the worker runs it) and in that process (as the worker ran it before). It runs alone
//! in its own test binary, so this process's peak (VmHWM) is the pair's.
//!
//! The pair is the identity pair of `analyze_pairs` with `QED_ANALYSIS_MEASURE_MB` (80 by default)
//! of definitions after each export, about the size of a Formal Conjectures pair (70 and 83 MB).
//! The test prints what it measured to stderr, past the test harness's capture, so CI shows it.

mod analyze_pairs;

use std::io::Write;
use std::path::Path;

use analyze_pairs::*;
use qed_core::run::{RunResult, StepVerdict};
use qed_verify::pipeline;
use qed_verify::spec::PairStyle;

const MIB: u64 = 1 << 20;

/// Appends about `megabytes` MB of definitions to the export at `path`, whose last name is 5 and
/// last expression `expr`: `QED.filler<i> : Prop := QED.filler<i-1> Prop`, in chains of 64, as a
/// library's constants refer to each other. The file is written as it goes, so this process does
/// not hold it.
fn fill(path: &Path, mut expr: u64, megabytes: u64) {
    let file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    let mut w = std::io::BufWriter::new(file);
    let mut written = 0;
    let mut i = 0u64;
    while written < megabytes * 1_000_000 {
        let name = 6 + i;
        let (head, value) = (expr + 1, expr + 2);
        let head_line = if i.is_multiple_of(64) {
            format!(r#"{{"ie":{head},"sort":0}}"#)
        } else {
            format!(r#"{{"ie":{head},"const":{{"name":{},"us":[]}}}}"#, name - 1)
        };
        let lines = format!(
            r#"{{"in":{name},"str":{{"pre":1,"str":"filler{i}"}}}}
{head_line}
{{"ie":{value},"app":{{"fn":{head},"arg":0}}}}
{{"def":{{"name":{name},"levelParams":[],"type":0,"value":{value},"hints":"opaque","safety":"safe","all":[{name}]}}}}
"#
        );
        w.write_all(lines.as_bytes()).unwrap();
        written += lines.len() as u64;
        expr = value;
        i += 1;
    }
    w.flush().unwrap();
}

/// This process's resident memory now and at its peak (VmRSS and VmHWM), where `/proc` has them.
fn resident() -> Option<(u64, u64)> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let bytes = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().strip_suffix("kB"))
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|kb| kb << 10)
    };
    Some((bytes("VmRSS:")?, bytes("VmHWM:")?))
}

fn mib(bytes: u64) -> String {
    format!("{} MiB", bytes.div_ceil(MIB))
}

/// If the first assertion fails, a pair's exports are parsed in the process that runs the pair
/// again when its analysis is meant to run in a child.
#[tokio::test]
async fn a_child_analysis_keeps_a_large_pair_out_of_this_process() {
    let megabytes = std::env::var("QED_ANALYSIS_MEASURE_MB")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(80);
    let case = Case {
        name: "large",
        challenge: challenge(),
        solution: solution(false, "", 4, 6),
        style: PairStyle::Statement,
        target: "QED.Statement.main",
        theorem_names: vec![],
        result: RunResult::Pass,
        // Keeping an export reads it whole on either path; this measures the analysis.
        keep_exports_up_to: 0,
        reference: Default::default(),
    };
    let root = tempfile::Builder::new()
        .prefix("qed-analyze-memory-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let (env, reference) = toolchain(root.path(), &case);
    fill(&root.path().join("ch.ndjson"), 4, megabytes);
    fill(&root.path().join("sol.ndjson"), 6, megabytes);
    let size = |name| std::fs::metadata(root.path().join(name)).unwrap().len();
    let (challenge_bytes, solution_bytes) = (size("ch.ndjson"), size("sol.ndjson"));

    // The child first: this process's peak only rises, so what it reaches here is the child's.
    let before = resident();
    let started = std::time::Instant::now();
    let there = run(
        root.path(),
        &env,
        &reference,
        &case,
        &child(pipeline::analyze::DEFAULT_MEMORY_BYTES),
    )
    .await;
    let child_secs = started.elapsed().as_secs_f64();
    let after_child = resident();
    let a = &there.attestation;
    assert_eq!(a.claim.result, case.result, "{}", a.claim.reason);
    let child_peak = step(a, "analyze").peak_memory_bytes;

    // A child with no more address space than the other one used at its peak runs out of it.
    // The run faults, and this process goes on.
    let cramped = run(
        root.path(),
        &env,
        &reference,
        &case,
        &child(child_peak.div_ceil(MIB) * MIB),
    )
    .await;
    let c = &cramped.attestation;
    assert_eq!(c.claim.result, RunResult::Fault, "{}", c.claim.reason);
    let cramped_step = step(c, "analyze");
    assert_eq!(cramped_step.verdict, StepVerdict::Fault);

    let started = std::time::Instant::now();
    let here = run(root.path(), &env, &reference, &case, &pipeline::IN_PROCESS).await;
    let in_process_secs = started.elapsed().as_secs_f64();
    let after = resident();
    let b = &here.attestation;
    assert_eq!(b.claim.result, RunResult::Pass, "{}", b.claim.reason);
    assert_eq!(a.claim, b.claim);

    let mut report = format!(
        "\nanalysis memory, a pair of {} and {} exports:\n\
         a child's own peak: {} in {child_secs:.1} s\n\
         a child with {} of address space: {}\n",
        mib(challenge_bytes),
        mib(solution_bytes),
        mib(child_peak),
        mib(child_peak.div_ceil(MIB) * MIB),
        cramped_step.reason,
    );
    let (Some((rss0, hwm0)), Some((rss1, hwm1)), Some((rss2, hwm2))) = (before, after_child, after)
    else {
        report += "this system has no /proc/self/status: nothing measured in this process\n";
        std::io::stderr().write_all(report.as_bytes()).unwrap();
        return;
    };
    let child_rise = hwm1.saturating_sub(hwm0);
    let in_process_rise = hwm2.saturating_sub(hwm0);
    report += &format!(
        "this process before: {} resident\n\
         with the analysis in a child: peak +{}, {} resident after\n\
         with the analysis in this process: peak +{}, {} resident after, in {in_process_secs:.1} s\n",
        mib(rss0),
        mib(child_rise),
        mib(rss1),
        mib(in_process_rise),
        mib(rss2),
    );
    std::io::stderr().write_all(report.as_bytes()).unwrap();
    assert!(
        child_rise * 2 < in_process_rise,
        "the peak rose {} with the analysis in a child, {} without",
        mib(child_rise),
        mib(in_process_rise)
    );
}
