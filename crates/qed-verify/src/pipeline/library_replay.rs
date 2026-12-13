//! One root of a library image's replay (ADR 0048): the module checks a run's own modules get, then
//! every counted module kernel on the root's targets. The worker runs each root as a run of its
//! own, with the same executor, sandbox and step limits as a run.

use std::collections::BTreeSet;

use super::*;
use crate::library_replay::{Mode, Root};

/// The record of one root, `qed.library-replay/v1`. Its SHA-256 is that of its canonical JSON.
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
/// (`Mode::Shared`); otherwise each target gets a process of its own.
pub async fn run_library_root(
    ctx: &Context<'_>,
    root: &Root,
    kernels_sha256: &str,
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
    let constants = check_and_count(&mut rec, ctx, root, &lp, &parts).await?;

    // 3. Every counted module kernel on the root's targets.
    if root.declares_nothing.is_none() {
        let axioms: Vec<String> = STANDARD_AXIOMS.iter().map(|a| a.to_string()).collect();
        let replayed = kernels(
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
            classify_module_check,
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
