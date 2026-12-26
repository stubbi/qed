//! Split only the pinned FC statement profile. The required record is immutable before
//! the caller starts the second phase. No diagnostic ever uses the primary observer.
use super::*;

pub(super) fn step_secs(env: &Environment) -> u64 {
    env.step_timeout_secs.min(60)
}
const FC: &str = "v4.33.1-fc-9097e2f9";

fn eligible(env: &Environment, style: PairStyle) -> bool {
    const REQUIRED: [&str; 2] = ["lean-4.33.1", "lean4lean-4.33.1"];
    const OPTIONAL: [&str; 5] = [
        "lean-default-4.36",
        "lean-paranoid-4.36",
        "nanoda-4.36",
        "con-leche-4.36",
        "con-ron-4.36",
    ];
    style == PairStyle::Statement
        && env.id == FC
        && env.toolchain == "leanprover/lean4:v4.33.1"
        && env.kernel_profile == "v4.33-module-replay+v4.36-advisory"
        && env.module_check.is_some()
        && env.kernels.len() == REQUIRED.len() + OPTIONAL.len()
        && env
            .kernels
            .iter()
            .zip(REQUIRED)
            .all(|(k, n)| k.counts && k.name == n && k.input == KernelInput::Module)
        && env
            .kernels
            .iter()
            .skip(2)
            .zip(OPTIONAL)
            .all(|(k, n)| !k.counts && k.name == n && k.input == KernelInput::Export)
        && env.comparator.as_ref().is_some_and(|c| !c.counts)
}

/// None means use the original full pipeline. No per-request switch can remove a counted step.
pub fn required(env: &Environment, style: PairStyle) -> Option<Environment> {
    if !eligible(env, style) {
        return None;
    }
    let mut required = env.clone();
    required.kernels.retain(|k| k.counts);
    required.comparator = None;
    Some(required)
}

#[derive(serde::Serialize)]
pub struct Report {
    pub attestation_sha256: String,
    pub step_timeout_s: u64,
    pub steps: Vec<StepRecord>,
}

/// Run using the original profile and the sealed pair's two exports. One turn at a time,
/// with a real executor deadline on each sandbox, including the comparator.
pub async fn diagnose(
    ctx: &Context<'_>,
    spec: &PairSpec,
    out: &RunOutput,
) -> anyhow::Result<Report> {
    let att = &out.attestation;
    anyhow::ensure!(
        eligible(ctx.env, spec.style)
            && att.claim.result == RunResult::Pass
            && att.environment.id == ctx.env.id
            && att.run.limits.get("post_seal_step_timeout_s") == Some(&step_secs(ctx.env)),
        "expected a sealed FC statement pass"
    );
    let mut env = ctx.env.clone();
    env.kernels.retain(|k| !k.counts);
    env.step_timeout_secs = step_secs(&env);
    anyhow::ensure!(
        Duration::from_secs(env.step_timeout_secs) >= ctx.executor.minimum_step_timeout(),
        "executor cannot bound advisory steps"
    );
    let ctx = Context {
        env: &env,
        observer: &NoObserver,
        ..ctx.clone()
    };
    let challenge = ctx.work.join("exports/challenge.ndjson");
    let solution = ctx.work.join("exports/solution.ndjson");
    for (role, path) in [("challenge", &challenge), ("solution", &solution)] {
        let digest = file_sha256(path)?;
        anyhow::ensure!(
            att.evidence
                .exports
                .iter()
                .any(|e| e.role == role && e.sha256 == digest),
            "advisory export differs from sealed {role}"
        );
    }
    let scratch = ctx.work.join("scratch");
    mkdir(&scratch)?;
    let lean_path = env.lean_path(&[], &[]);
    let axioms = STANDARD_AXIOMS
        .iter()
        .map(|x| x.to_string())
        .collect::<Vec<_>>();
    let mut rec = Recorder::new(&ctx);
    rec.places = tokio::sync::Semaphore::new(1);
    let mut steps = kernels(
        &rec,
        &ctx,
        0,
        Kernels::Exports,
        false,
        Some(&solution),
        &[],
        None,
        &ComparisonExports::default(),
        &lean_path,
        &scratch,
        &axioms,
    )
    .await;
    let idx = env.kernels.len() as u32;
    let cmp = comparator_command(
        &ctx,
        spec,
        false,
        out.pair.as_ref(),
        &challenge,
        &solution,
        &att.evidence.exports,
    )
    .unwrap_or_else(|e| CompareStep::Fault(e.to_string()));
    steps.push(compare_record(&rec, idx, false, cmp).await);
    steps.sort_by_key(|s| s.idx);
    anyhow::ensure!(
        steps.len() == 6 && steps.iter().all(|s| !s.counts),
        "unexpected advisory profile"
    );
    Ok(Report {
        attestation_sha256: att.attestation_sha256.clone(),
        step_timeout_s: env.step_timeout_secs,
        steps,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_fc_only_and_no_counted_step_can_move() {
        let mut env: Environment = serde_json::from_str(include_str!(
            "../../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))
        .unwrap();
        assert!(required(&env, PairStyle::Statement).is_none());
        env.id = FC.into();
        env.kernel_profile = "v4.33-module-replay+v4.36-advisory".into();
        for k in &mut env.kernels[..2] {
            k.input = KernelInput::Module;
        }
        assert_eq!(step_secs(&env), 60);
        env.step_timeout_secs = 12;
        assert_eq!(step_secs(&env), 12);
        let r = required(&env, PairStyle::Statement).unwrap();
        assert_eq!(r.kernels, env.kernels[..2]);
        assert!(r.comparator.is_none());
        assert!(required(&env, PairStyle::SameName).is_none());
        for i in 0..env.kernels.len() {
            let mut other = env.clone();
            other.kernels[i].counts = !other.kernels[i].counts;
            assert!(required(&other, PairStyle::Statement).is_none());
        }
        env.comparator.as_mut().unwrap().counts = true;
        assert!(required(&env, PairStyle::Statement).is_none());
    }
}
