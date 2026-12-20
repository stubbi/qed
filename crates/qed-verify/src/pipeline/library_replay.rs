//! One root of a library image's replay (ADR 0048): the module checks a run's own modules get, then
//! every counted module kernel on the root's targets. The worker runs each root as a run of its
//! own, with the same executor, sandbox and step limits as a run.

use std::collections::BTreeSet;

use super::*;
use crate::library_replay::{Mode, Root};

/// The record of one root, `qed.library-replay/v3`. Its SHA-256 is that of its canonical JSON.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryReplayRecord {
    pub schema: String,
    pub environment: String,
    /// The library image with its digest.
    pub image: String,
    pub toolchain: String,
    pub packages: BTreeMap<String, String>,
    pub kernel_profile: String,
    pub kernels_sha256: String,
    pub root: String,
    pub targets: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declares_nothing: Option<String>,
    pub modules: Vec<String>,
    pub modules_sha256: String,
    pub mode: Mode,
    /// Constants in the last part of the root's modules, which the counted kernels replay, as
    /// `qed-modcheck --report` counted them. `None` when the check did not finish.
    pub constants: Option<u64>,
    pub result: RunResult,
    pub reason: String,
    pub run: RunInfo,
    pub steps: Vec<StepRecord>,
    /// The attempt this record ends (ADR 0048, decision 4). The worker's replay loop sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    /// Runs of the root cut off without a record before this one: its worker stopped, whether it
    /// was told to or killed, or the cluster had no room for a step's retry with more memory. The
    /// worker's replay loop set it until ADR 0058.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interruptions: Option<u32>,
    /// The memory `check:modules` and each kernel step of this attempt asked for, in bytes (ADR
    /// 0048, decision 2). The worker took it from `QED_LIBRARY_REPLAY_MEMORY` by attempt until
    /// ADR 0058 removed its replay loop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// The memory a step of this attempt asked for and the cluster had no room for, in bytes, when
    /// the root had no interruption left to wait with (ADR 0048, decision 4). The worker sets it;
    /// the attempt then ends as a fault for want of memory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused_memory_bytes: Option<u64>,
    /// The steps the cluster had no room for, by name: the first refused and those refused after
    /// it. Every other fault of the attempt is the step's own. The worker sets it with
    /// `refused_memory_bytes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refused_steps: Vec<String>,
}

/// One line of `qed-modcheck --report`: what Lean's reader found in a module's `.olean` parts.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportLine {
    module: String,
    /// `.olean` parts read: 1, or 3 for a module of the module system.
    parts: u8,
    /// What the first part says.
    module_system: bool,
    /// Constants in the last part.
    constants: u64,
}

/// The most a report may hold: a line per module of a root.
const MAX_REPORT_BYTES: u64 = 16 << 20;

/// Replay `root` of the library of `ctx.env`, whose kernels are bound by `kernels_sha256`
/// (`ReplayKernels::sha256`). `ctx.allow_shared_module_replay` gives every target to one process
/// (`Mode::Shared`); otherwise each target gets a process of its own. `check:modules` and each
/// kernel step ask for `memory_bytes`, the memory of the root's attempt; the Kubernetes executor
/// bounds it by the run's memory and gives a step no less than the step memory.
pub async fn run_library_root(
    ctx: &Context<'_>,
    root: &Root,
    kernels_sha256: &str,
    memory_bytes: u64,
) -> anyhow::Result<LibraryReplayRecord> {
    let started = now();
    let image = ctx
        .env
        .images
        .get("environment")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("{} has no library image", ctx.env.id))?;
    anyhow::ensure!(
        root.declares_nothing.is_some() != !root.targets.is_empty(),
        "root {} names targets or one module that declares nothing, not both",
        root.root
    );
    let mut rec = Recorder::new(ctx);
    let w = &ctx.work;
    for d in ["report", "scratch"] {
        mkdir(&w.join(d))?;
    }
    let lp = ctx.env.lean_path(&[], &[]);

    // 1. What each module is made of on disk, before any program reads it.
    let mut parts: BTreeMap<String, bool> = BTreeMap::new();
    rec.trusted(
        "check:library-parts",
        StepKind::Analyze,
        vec!["qed-verify".into(), "check-library-parts".into()],
        |log| {
            for m in &root.modules {
                match crate::library_replay::module_parts(ctx.env, m) {
                    Ok(p) => {
                        parts.insert(m.clone(), p);
                    }
                    Err(why) => return (StepVerdict::Fault, why, BTreeMap::new()),
                }
            }
            let split = parts.values().filter(|p| **p).count();
            log.extend_from_slice(
                format!(
                    "{} modules: {split} of the module system in five parts, {} in one\n",
                    parts.len(),
                    parts.len() - split
                )
                .as_bytes(),
            );
            (
                StepVerdict::Ok,
                String::new(),
                BTreeMap::from([
                    ("modules".to_string(), json!(parts.len())),
                    ("module_system".to_string(), json!(split)),
                ]),
            )
        },
    )
    .await;

    // 2. The module check, as for a run's modules, with what each module holds.
    let constants = check_and_count(&mut rec, ctx, root, &lp, &parts, memory_bytes).await?;

    // 3. Every counted module kernel on the root's targets. Like the module check, each asks for
    // the attempt's memory.
    if root.declares_nothing.is_none() {
        let axioms: Vec<String> = STANDARD_AXIOMS.iter().map(|a| a.to_string()).collect();
        let mut prepared = prepare_kernels(
            &rec,
            ctx,
            rec.next_idx(),
            Kernels::Modules,
            rec.decided(),
            None,
            &root.targets,
            None,
            &ComparisonExports::default(),
            &lp,
            &w.join("scratch"),
            &axioms,
        )
        .await;
        for k in &mut prepared.commands {
            k.cmd.memory = Some(memory_bytes);
            k.cmd.retry_memory = Some(memory_bytes);
            // The Kubernetes executor runs a step in the run directory one of its paths names,
            // and a root's lean path is all the image's.
            k.cmd.ro.push(w.join("scratch"));
            // A shared step that runs out of memory or time ends there, without ADR 0026's
            // fallback to one process per target: the worker splits a root of several targets
            // into halves that run in shared mode again (ADR 0048, decision 8). Within the 30
            // minutes left of the step the fallback could not replay a root of 64 Formal
            // Conjectures modules (25 to 30 s each under gVisor), and its rejection reads as a
            // fault, since it is judged without its log.
            k.fallback = None;
        }
        let replayed = dispatch_kernels_judged(&rec, prepared, classify_library_kernel).await;
        rec.record_all(replayed)?;
    }
    let steps = rec.steps;
    Ok(LibraryReplayRecord {
        schema: crate::library_replay::RECORD_SCHEMA.into(),
        environment: ctx.env.id.clone(),
        image,
        toolchain: ctx.env.toolchain.clone(),
        packages: ctx.env.packages.clone(),
        kernel_profile: ctx.env.kernel_profile.clone(),
        kernels_sha256: kernels_sha256.into(),
        root: root.root.clone(),
        targets: root.targets.clone(),
        declares_nothing: root.declares_nothing.clone(),
        modules: root.modules.clone(),
        modules_sha256: root.modules_sha256(),
        mode: if ctx.allow_shared_module_replay {
            Mode::Shared
        } else {
            Mode::PerModule
        },
        constants,
        result: RunResult::of_steps(&steps),
        reason: reason_of(&steps),
        run: ctx.run_info(&started),
        steps,
        attempt: None,
        interruptions: None,
        memory_bytes: Some(memory_bytes),
        refused_memory_bytes: None,
        refused_steps: vec![],
    })
}

/// `check:modules` with `qed-modcheck --report`: it refuses a module whose names and constants,
/// or whose parts, disagree, and reports what each module holds. The trusted side then reads the
/// report: every module once, its parts as step 1 found them, and for a `=M` root no constant in
/// `M`. Returns the constants the kernels replay.
async fn check_and_count(
    rec: &mut Recorder<'_>,
    ctx: &Context<'_>,
    root: &Root,
    lean_path: &str,
    parts: &BTreeMap<String, bool>,
    memory_bytes: u64,
) -> anyhow::Result<Option<u64>> {
    let name = "check:modules";
    let idx = rec.next_idx();
    if rec.decided() {
        rec.skip(
            name,
            StepKind::Analyze,
            true,
            "an earlier step decided the run",
        )
        .await;
        return Ok(None);
    }
    let Some(tool) = ctx
        .env
        .module_check
        .clone()
        .filter(|_| ctx.env.module_check_parts)
    else {
        let step = rec
            .unrun_at(
                idx,
                name,
                StepKind::Analyze,
                true,
                StepVerdict::Fault,
                "the environment's qed-modcheck does not check a module's parts \
                 (`module_check_parts`), which a library replay needs",
            )
            .await;
        rec.record(step);
        return Ok(None);
    };
    let dir = ctx.work.join("report");
    let report = dir.join("modcheck.jsonl");
    let mut argv = vec![
        tool.display().to_string(),
        "--report".into(),
        report.display().to_string(),
    ];
    argv.extend(root.modules.iter().cloned());
    let mut c = ctx.base_cmd(argv, Path::new("/tmp"));
    c.memory = Some(memory_bytes);
    c.retry_memory = Some(memory_bytes);
    c.env = ctx.lean_env(lean_path);
    for p in lean_path.split(':') {
        c.ro.push(PathBuf::from(p));
    }
    c.rw.push(dir);
    let mut ran = rec
        .run(
            idx,
            name,
            StepKind::Analyze,
            c,
            true,
            classify_library_module_check,
            BTreeMap::new(),
        )
        .await;
    let mut constants = None;
    if ran.record.verdict == StepVerdict::Ok {
        match read_report(&report, root, parts) {
            Ok(n) => {
                ran.record.outputs.insert("constants".into(), json!(n));
                constants = Some(n);
            }
            Err(why) => {
                ran.record.verdict = StepVerdict::Fault;
                ran.record.reason = why;
            }
        }
    }
    rec.announce(&ran.record).await;
    rec.record(ran.record);
    Ok(constants)
}

/// Read `qed-modcheck --report` for `root`: one line for each of its modules, each line's parts
/// as `parts` found them on disk, and no constant in a module that must declare nothing.
fn read_report(report: &Path, root: &Root, parts: &BTreeMap<String, bool>) -> Result<u64, String> {
    use std::io::Read;
    let f = open_export(report).map_err(|e| format!("the module check's report: {e}"))?;
    let mut text = String::new();
    f.take(MAX_REPORT_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("the module check's report cannot be read: {e}"))?;
    if text.len() as u64 > MAX_REPORT_BYTES {
        return Err("the module check's report is too large".into());
    }
    let mut seen: BTreeMap<String, ReportLine> = BTreeMap::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let l: ReportLine = serde_json::from_str(line)
            .map_err(|e| format!("the module check's report has a line QED cannot read: {e}"))?;
        if seen.contains_key(&l.module) {
            return Err(format!("the module check reported {} twice", l.module));
        }
        seen.insert(l.module.clone(), l);
    }
    let wanted: BTreeSet<&String> = root.modules.iter().collect();
    if seen.keys().collect::<BTreeSet<_>>() != wanted {
        return Err("the module check's report does not name exactly the root's modules".into());
    }
    for (m, l) in &seen {
        let split = parts.get(m).copied().unwrap_or(false);
        if l.module_system != split || l.parts != if split { 3 } else { 1 } {
            return Err(format!(
                "the module check read {} parts of {m} (module system: {}), and its files say \
                 otherwise",
                l.parts, l.module_system
            ));
        }
    }
    if let Some(m) = &root.declares_nothing {
        let n = seen.get(m).map_or(0, |l| l.constants);
        if n > 0 {
            return Err(format!(
                "{m} declares {n} constants and has more modules under it than a root holds; QED's \
                 kernels replay a module with every module under it (ADR 0022), so it cannot be \
                 replayed within a step. Raise the modules per root"
            ));
        }
    }
    Ok(seen.values().map(|l| l.constants).sum())
}

// A change to the rules below that can change a root's verdict raises
// `crate::library_replay::RULES`, so that the image is replayed again under them.
//
// A root's pass or fail is final and decides every run in the image (ADR 0048), so a library root
// counts exit 1 as a rejection only when the log shows the verdict. Lean's programs also exit 1 on
// an uncaught exception that is no verdict (a file that could not be read under memory pressure,
// ADR 0026; a module not found) and when the kernel stops before deciding: out of time, memory or
// stack, or on a reduction lean4lean does not support. Those are faults, which the worker tries
// again. Only the first 256 KiB of a step's log are read: a verdict past them is a fault too.
//
// The log decides between a rejection and a fault, never a pass, which only exit 0 gives. A run's
// kernel step reads no log, since the submission shapes it through its declarations' names (ADR
// 0050). A root's log shows the modules of the library image that stubbi/cloud pins by digest.
// Where a name could still shape it, the reading takes the stricter outcome: a line that reads both
// ways is a verdict, any kernel error that is not one of the stops below is a verdict, and a
// verdict on any line wins. A name can still hide a verdict only where the log loses it: a NUL
// that ends qed-leanchecker's uncaught exception, a log cut at its start or past its first
// 256 KiB. The step is then a fault (ADR 0048, decision 4).

/// qed-leanchecker's kernel errors about the kernel's own resources, at the start of a line: no
/// verdict on a module.
const RESOURCE_ERRORS: [&str; 4] = [
    "(kernel) deterministic timeout",
    "(kernel) excessive memory consumption",
    "(kernel) deep recursion detected",
    "(kernel) interrupted",
];

/// lean4lean's stops without a verdict, each its whole message after `at <declaration>: `: Lean's
/// errors about the kernel's own resources (`Kernel.Exception.toMessageData`, v4.33.1).
const LEAN4LEAN_STOPS: [&str; 4] = [
    "(kernel) deterministic timeout",
    "(kernel) excessive memory consumption detected",
    "(kernel) deep recursion detected, use `set_option maxRecDepth <num>` to increase the limit",
    "(kernel) interrupted",
];

/// lean4lean's own stops, thrown as `.other` (61ff34d): `deep recursion: <loop>` when a structural
/// loop runs out of fuel (`Inductive/Add.lean`), and `native_decide`'s reductions, which it does
/// not implement (`TypeChecker.lean`). The variable part is one name.
const LEAN4LEAN_OWN_STOPS: [(&str, &str); 3] = [
    ("(kernel) deep recursion: ", ""),
    (
        "(kernel) lean4lean does not support 'reduceBool ",
        "' reduction",
    ),
    (
        "(kernel) lean4lean does not support 'reduceNat ",
        "' reduction",
    ),
];

/// The replay's own checks that an inductive type's constructors and recursors are those the
/// kernel made of it (`Lean.Environment.replay`).
const REPLAY_CHECKS: [&str; 4] = [
    "Invalid constructor ",
    "No such constructor ",
    "Invalid recursor ",
    "No such recursor ",
];

/// What one line of a kernel's log says about the modules it replayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KernelLine {
    /// The kernel, the import or the replay refused a module's data.
    Verdict,
    /// The kernel stopped before deciding.
    Stop,
}

/// A line read as each kernel prints its errors. Where both readings apply, the stricter one
/// counts: a verdict over a stop.
fn kernel_line(line: &str) -> Option<KernelLine> {
    let l = line.trim_end();
    let l = l.strip_prefix("uncaught exception: ").unwrap_or(l);
    let lean4lean = lean4lean_error(l).map(|message| {
        if lean4lean_stop(message) {
            KernelLine::Stop
        } else {
            KernelLine::Verdict
        }
    });
    let leanchecker = if RESOURCE_ERRORS.iter().any(|e| l.starts_with(e)) {
        Some(KernelLine::Stop)
    } else if l.starts_with("(kernel) ")
        || (l.starts_with("import ") && l.contains(" failed, environment already contains '"))
        || REPLAY_CHECKS.iter().any(|c| l.starts_with(c))
    {
        Some(KernelLine::Verdict)
    } else {
        None
    };
    match (lean4lean, leanchecker) {
        (Some(KernelLine::Verdict), _) | (_, Some(KernelLine::Verdict)) => {
            Some(KernelLine::Verdict)
        }
        (a, b) => a.or(b),
    }
}

/// The kernel's error in lean4lean's line for a declaration it could not add, which follows
/// `lean4lean found a problem in M:`: `at <declaration>: (kernel) …` (`Lean4Lean/Replay.lean`).
/// The error starts at the first `: (kernel) ` of the line. Lean prints a name part that holds a
/// newline with the newline inside `«…»`, so the error can start a line that does not start with
/// `at `, and it is read there too. Text of a name before the error can only lengthen it.
fn lean4lean_error(line: &str) -> Option<&str> {
    let at = line.find(": (kernel) ")?;
    Some(&line[at + 2..])
}

/// Whether lean4lean's error is one of its stops: the whole message, with nothing before or after.
fn lean4lean_stop(message: &str) -> bool {
    LEAN4LEAN_STOPS.contains(&message)
        || LEAN4LEAN_OWN_STOPS.iter().any(|(start, end)| {
            message
                .strip_prefix(start)
                .and_then(|m| m.strip_suffix(end))
                .is_some_and(|name| {
                    !name.is_empty() && !name.contains(char::is_whitespace) && !name.contains(':')
                })
        })
}

/// A library root's kernel step: exit 1 is a rejection only with a kernel verdict in its log, and
/// a fault otherwise. Every other ending is judged as a run's kernel step is.
fn classify_library_kernel(o: &Outcome, head: &[u8], work: &Path) -> (StepVerdict, String) {
    if o.exit_code != Some(1) {
        return classify_kernel(o, head, work);
    }
    // The head holds the kernel's own output: the step's `$ command` header is not in it.
    let text = String::from_utf8_lossy(head);
    let lines = || text.lines();
    let clip = |l: &str| l.trim().chars().take(300).collect::<String>();
    let mut stop = None;
    for line in lines() {
        match kernel_line(line) {
            Some(KernelLine::Verdict) => {
                return (
                    StepVerdict::Rejected,
                    format!("the kernel rejected it (exit 1): {}", clip(line)),
                );
            }
            Some(KernelLine::Stop) => stop = stop.or(Some(line)),
            None => {}
        }
    }
    let why = match stop {
        Some(line) => format!(
            "the kernel stopped before deciding (exit 1), which is no verdict: {}",
            clip(line)
        ),
        None => {
            let last = lines().rev().find(|l| !l.trim().is_empty());
            format!(
                "the kernel exited with 1 and its log shows no kernel verdict, which is no \
                 verdict: {}",
                last.map_or_else(|| "no output".to_string(), clip)
            )
        }
    };
    (StepVerdict::Fault, why)
}

/// A library root's `check:modules`: exit 1 is a rejection only with `qed-modcheck`'s refusal on
/// its output, and a fault otherwise.
fn classify_library_module_check(o: &Outcome, head: &[u8], work: &Path) -> (StepVerdict, String) {
    let refused = String::from_utf8_lossy(head).lines().any(|l| {
        l.starts_with("a module's parts disagree: ")
            || l.starts_with("a module's names and constants disagree: ")
    });
    if o.exit_code == Some(1) && !refused {
        return (
            StepVerdict::Fault,
            format!(
                "the module check exited with 1 without refusing a module, which is no verdict: {}",
                first_error(head, work)
            ),
        );
    }
    classify_module_check(o, head, work)
}

#[cfg(test)]
mod tests;
