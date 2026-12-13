use super::*;

const HEADER: &str = "$ /bin/sh -c ... kernel-replay qed-leanchecker Fake\n";

fn exited(code: i32) -> Outcome {
    Outcome {
        exit_code: Some(code),
        ..Default::default()
    }
}

fn kernel(o: &Outcome, log: &str) -> (StepVerdict, String) {
    classify_library_kernel(o, log.as_bytes(), Path::new("/work"))
}

fn module_check(o: &Outcome, log: &str) -> (StepVerdict, String) {
    classify_library_module_check(o, log.as_bytes(), Path::new("/work"))
}

/// What each counted kernel prints when it rejects a module's data: a kernel error, the import
/// refusing a name declared twice, the replay's check of an inductive type.
#[test]
fn a_kernel_verdict_on_exit_1_is_a_rejection() {
    for (log, shown) in [
        (
            "leanchecker found a problem in Fake\nuncaught exception: while replaying \
             declaration 'Fake.bad':\n(kernel) declaration type mismatch, 'Fake.bad' has type\n  \
             True\nbut it is expected to have type\n  False\n",
            "(kernel) declaration type mismatch, 'Fake.bad' has type",
        ),
        (
            "lean4lean found a problem in Fake:\n(kernel) unknown constant 'Fake.missing'\n",
            "(kernel) unknown constant 'Fake.missing'",
        ),
        (
            "uncaught exception: import Use failed, environment already contains 'Fake.bad' \
             from Fake\n",
            "uncaught exception: import Use failed, environment already contains 'Fake.bad'",
        ),
        (
            "uncaught exception: Invalid constructor Fake.T.mk\n",
            "Invalid constructor Fake.T.mk",
        ),
    ] {
        let (verdict, why) = kernel(&exited(1), &format!("{HEADER}{log}"));
        assert_eq!(verdict, StepVerdict::Rejected, "{log}");
        assert!(why.contains(shown), "{why}");
    }
}

/// Lean's programs exit 1 on an uncaught exception that is no verdict and when the kernel runs out
/// of a resource: a root's fail is final, so these are faults.
#[test]
fn exit_1_without_a_kernel_verdict_is_a_fault() {
    for (log, shown) in [
        (
            "uncaught exception: Could not find any oleans for: Fake\n",
            "shows no kernel verdict, which is no verdict: uncaught exception: Could not find",
        ),
        (
            "uncaught exception: failed to read file '/lib/lean/Fake.olean', invalid header\n",
            "failed to read file",
        ),
        (
            "leanchecker found a problem in Fake\nuncaught exception: while replaying \
             declaration 'Fake.deep':\n(kernel) deep recursion detected, use `set_option \
             maxRecDepth <num>` to increase the limit\n",
            "ran out of time, memory or stack (exit 1), which is no verdict: (kernel) deep",
        ),
        (
            "uncaught exception: (kernel) excessive memory consumption detected\n",
            "(kernel) excessive memory consumption detected",
        ),
        (
            "uncaught exception: (kernel) deterministic timeout\n",
            "(kernel) deterministic timeout",
        ),
        (
            "uncaught exception: (kernel) interrupted\n",
            "(kernel) interrupted",
        ),
        (
            "INTERNAL PANIC: out of memory\n",
            "INTERNAL PANIC: out of memory",
        ),
        ("", "no output"),
    ] {
        let (verdict, why) = kernel(&exited(1), &format!("{HEADER}{log}"));
        assert_eq!(verdict, StepVerdict::Fault, "{log}");
        assert!(why.contains(shown), "{why}");
    }
}

/// `lean4lean` goes on after a module it could not check: a verdict on another module still
/// rejects the root.
#[test]
fn a_verdict_after_a_resource_error_is_a_rejection() {
    let log = format!(
        "{HEADER}lean4lean found a problem in A:\n(kernel) deep recursion detected\n\
         lean4lean found a problem in B:\n(kernel) declaration has metavariables 'B.x'\n"
    );
    let (verdict, why) = kernel(&exited(1), &log);
    assert_eq!(verdict, StepVerdict::Rejected);
    assert!(
        why.ends_with("(kernel) declaration has metavariables 'B.x'"),
        "{why}"
    );
}

/// The command line is QED's, not the kernel's: a target named like a verdict is no verdict. A
/// captured retry head has no command line, and its first line counts.
#[test]
fn only_the_kernels_output_is_read() {
    let o = exited(1);
    let log = "$ qed-leanchecker (kernel) declaration type mismatch\n";
    assert_eq!(kernel(&o, log).0, StepVerdict::Fault);
    let retried = Outcome {
        retry_log_head: Some(b"(kernel) declaration type mismatch\n".to_vec()),
        ..exited(1)
    };
    assert_eq!(
        kernel(&retried, "(kernel) declaration type mismatch\n").0,
        StepVerdict::Rejected
    );
    // A step whose kernel ran again after running out of memory, with no head of its own.
    assert_eq!(kernel(&o, "").0, StepVerdict::Fault);
}

#[test]
fn every_other_ending_is_judged_as_a_runs_kernel_step() {
    let log = format!("{HEADER}(kernel) declaration type mismatch\n");
    assert_eq!(kernel(&exited(0), "").0, StepVerdict::Ok);
    assert_eq!(kernel(&exited(2), &log).0, StepVerdict::Fault);
    assert_eq!(kernel(&exited(134), &log).0, StepVerdict::Fault);
    let killed = Outcome {
        signal: Some(9),
        ..Default::default()
    };
    assert_eq!(kernel(&killed, &log).0, StepVerdict::Fault);
}

#[test]
fn the_module_check_rejects_only_with_its_refusal() {
    let header = "$ qed-modcheck --report /work/report/modcheck.jsonl Fake\n";
    for refusal in [
        "a module's parts disagree: Fake: it has 3 .olean parts, and its first part says it is \
         not of the module system",
        "a module's names and constants disagree: Fake (Fake.olean): Fake.bad is declared twice",
    ] {
        let (verdict, why) = module_check(&exited(1), &format!("{header}{refusal}\n"));
        assert_eq!(verdict, StepVerdict::Rejected);
        assert_eq!(why, refusal);
    }
    for log in [
        "uncaught exception: failed to write '/work/report/modcheck.jsonl'\n",
        "INTERNAL PANIC: out of memory\n",
        "",
    ] {
        let (verdict, why) = module_check(&exited(1), &format!("{header}{log}"));
        assert_eq!(verdict, StepVerdict::Fault, "{log}");
        assert!(
            why.starts_with("the module check exited with 1 without"),
            "{why}"
        );
    }
    assert_eq!(module_check(&exited(0), header).0, StepVerdict::Ok);
    assert_eq!(
        module_check(&exited(2), &format!("{header}Fake: no part was read\n")).0,
        StepVerdict::Fault
    );
}
