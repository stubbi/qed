use super::*;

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
        let (verdict, why) = kernel(&exited(1), log);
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
            "stopped before deciding (exit 1), which is no verdict: (kernel) deep",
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
        let (verdict, why) = kernel(&exited(1), log);
        assert_eq!(verdict, StepVerdict::Fault, "{log}");
        assert!(why.contains(shown), "{why}");
    }
}

/// `lean4lean` goes on after a module it could not check: a verdict on another module still
/// rejects the root.
#[test]
fn a_verdict_after_a_resource_error_is_a_rejection() {
    let log = "lean4lean found a problem in A:\n(kernel) deep recursion detected\n\
               lean4lean found a problem in B:\n(kernel) declaration has metavariables 'B.x'\n";
    let (verdict, why) = kernel(&exited(1), log);
    assert_eq!(verdict, StepVerdict::Rejected);
    assert!(
        why.ends_with("(kernel) declaration has metavariables 'B.x'"),
        "{why}"
    );
}

/// The head holds the kernel's own output, without the step's command line: a verdict on its
/// first line counts, in an ordinary head and in a captured retry head alike.
#[test]
fn a_verdict_on_the_first_line_counts() {
    let log = "(kernel) declaration type mismatch\n";
    assert_eq!(kernel(&exited(1), log).0, StepVerdict::Rejected);
    let retried = Outcome {
        retry_log_head: Some(log.as_bytes().to_vec()),
        ..exited(1)
    };
    assert_eq!(kernel(&retried, log).0, StepVerdict::Rejected);
    // A step whose kernel ran again after running out of memory, with no head of its own.
    assert_eq!(kernel(&exited(1), "").0, StepVerdict::Fault);
}

#[test]
fn every_other_ending_is_judged_as_a_runs_kernel_step() {
    let log = "(kernel) declaration type mismatch\n";
    assert_eq!(kernel(&exited(0), "").0, StepVerdict::Ok);
    assert_eq!(kernel(&exited(2), log).0, StepVerdict::Fault);
    assert_eq!(kernel(&exited(134), log).0, StepVerdict::Fault);
    let killed = Outcome {
        signal: Some(9),
        ..Default::default()
    };
    assert_eq!(kernel(&killed, log).0, StepVerdict::Fault);
}

#[test]
fn the_module_check_rejects_only_with_its_refusal() {
    for refusal in [
        "a module's parts disagree: Fake: it has 3 .olean parts, and its first part says it is \
         not of the module system",
        "a module's names and constants disagree: Fake (Fake.olean): Fake.bad is declared twice",
    ] {
        let (verdict, why) = module_check(&exited(1), &format!("{refusal}\n"));
        assert_eq!(verdict, StepVerdict::Rejected);
        assert_eq!(why, refusal);
    }
    for log in [
        "uncaught exception: failed to write '/work/report/modcheck.jsonl'\n",
        "INTERNAL PANIC: out of memory\n",
        "",
    ] {
        let (verdict, why) = module_check(&exited(1), log);
        assert_eq!(verdict, StepVerdict::Fault, "{log}");
        assert!(
            why.starts_with("the module check exited with 1 without"),
            "{why}"
        );
    }
    assert_eq!(module_check(&exited(0), "").0, StepVerdict::Ok);
    assert_eq!(
        module_check(&exited(2), "Fake: no part was read\n").0,
        StepVerdict::Fault
    );
}

/// lean4lean names the declaration before the kernel's error, after its header for the module:
/// `at <declaration>: (kernel) …`. That is a verdict, as qed-leanchecker's `(kernel) …` line is,
/// and a kernel error QED does not know is one too.
#[test]
fn a_lean4lean_kernel_error_on_exit_1_is_a_rejection() {
    for (log, shown) in [
        (
            "lean4lean found a problem in Fake:\nat Fake.bad: (kernel) declaration type mismatch, \
             'Fake.bad' has type\n  True\nbut it is expected to have type\n  False\n",
            "at Fake.bad: (kernel) declaration type mismatch, 'Fake.bad' has type",
        ),
        (
            "Fake:thmDecl Fake.slow: lean4lean took 1200\nlean4lean found a problem in Fake:\nat \
             Fake.x: (kernel) unknown constant 'Fake.missing'\n",
            "at Fake.x: (kernel) unknown constant 'Fake.missing'",
        ),
        (
            "lean4lean found a problem in Fake:\nat Fake.p: (kernel) unsupported\n",
            "at Fake.p: (kernel) unsupported",
        ),
        (
            "lean4lean found a problem in Fake:\nat Fake.y: (kernel) type checker does not support \
             loose bound variables, replace them with free variables before invoking it\n",
            "(kernel) type checker does not support loose bound variables",
        ),
    ] {
        let (verdict, why) = kernel(&exited(1), log);
        assert_eq!(verdict, StepVerdict::Rejected, "{log}");
        assert!(why.contains(shown), "{why}");
    }
}

/// lean4lean's stops without a verdict: Lean's errors about the kernel's own resources, and the
/// two lean4lean throws as `.other` with fixed words (`Inductive/Add.lean`, `TypeChecker.lean`).
#[test]
fn a_lean4lean_stop_on_exit_1_is_a_fault() {
    for stop in [
        "(kernel) deterministic timeout",
        "(kernel) excessive memory consumption detected",
        "(kernel) deep recursion detected, use `set_option maxRecDepth <num>` to increase the limit",
        "(kernel) interrupted",
        "(kernel) deep recursion: ElimNestedInductive.run.loop",
        "(kernel) lean4lean does not support 'reduceBool Fake.n._nativeDecide_1' reduction",
        "(kernel) lean4lean does not support 'reduceNat Fake.k' reduction",
    ] {
        let line = format!("at Fake.walk._proof_1_1: {stop}");
        let log = format!(
            "Fake:thmDecl Fake.slow: lean4lean took 1200\nlean4lean found a problem in \
             Fake:\n{line}\n"
        );
        let (verdict, why) = kernel(&exited(1), &log);
        assert_eq!(verdict, StepVerdict::Fault, "{log}");
        assert!(
            why.ends_with(&format!("which is no verdict: {line}")),
            "{why}"
        );
    }
}

/// A declaration's name comes before lean4lean's message, and a name may hold any text. A name
/// that holds kernel text can only make the line a verdict: a stop must be the whole message.
#[test]
fn a_lean4lean_line_whose_name_holds_kernel_text_keeps_the_stricter_outcome() {
    for line in [
        "at «Fake.a: (kernel) deterministic timeout»: (kernel) declaration has metavariables \
         'Fake.a'",
        "at «x: (kernel) deep recursion: ElimNestedInductive.run.loop»: (kernel) declaration type \
         mismatch",
        "at «a: (kernel) lean4lean does not support 'reduceBool b»: (kernel) lean4lean does not \
         support 'reduceBool c' reduction",
        "at Fake.t: (kernel) deterministic timeout»",
    ] {
        let log = format!("lean4lean found a problem in Fake:\n{line}\n");
        assert_eq!(kernel(&exited(1), &log).0, StepVerdict::Rejected, "{log}");
    }
}

/// One process replays several modules and goes on after a stop: a verdict on any of them
/// rejects the root.
#[test]
fn a_lean4lean_verdict_after_a_stop_is_a_rejection() {
    let log = "lean4lean found a problem in A:\nat A.x: (kernel) deterministic timeout\n\
               lean4lean found a problem in B:\nat B.y: (kernel) declaration has metavariables \
               'B.y'\n";
    let (verdict, why) = kernel(&exited(1), log);
    assert_eq!(verdict, StepVerdict::Rejected);
    assert!(
        why.ends_with("at B.y: (kernel) declaration has metavariables 'B.y'"),
        "{why}"
    );
}

/// A line that names a declaration but carries no kernel error says nothing about it.
#[test]
fn a_lean4lean_error_without_a_kernel_message_is_a_fault() {
    let log = "lean4lean found a problem in Fake:\nat Fake.i: internal exception interrupt\n";
    let (verdict, why) = kernel(&exited(1), log);
    assert_eq!(verdict, StepVerdict::Fault);
    assert!(why.contains("shows no kernel verdict"), "{why}");
}

/// Logs a library's declaration names could shape: names that hold a NUL, a newline, kernel text
/// or a stop; a log whose start is lost; a chunk of stdout inside a line of stderr. From the
/// round-1 security review of stubbi/qed#279.
const SHAPED_LOGS: [&str; 12] = [
    "",
    "lean4lean found a problem in Fake:\nat Fake.a: (kernel) deterministic timeout\n",
    "lean4lean found a problem in Fake:\nat Fake.«a\nb»: (kernel) declaration type mismatch\n",
    "lean4lean found a problem in Fake:\nat Fake.«a\n(kernel) deterministic timeout\nb»: (kernel) \
     application type mismatch\n",
    "lean4lean found a problem in Fake:\nat Fake.«x\0y»: (kernel) application type mismatch\n",
    "uncaught exception: at «w: (kernel) deterministic timeout",
    "at «w: (kernel) deterministic timeout»: (kernel) deterministic timeout\n",
    "while replaying declaration 't»':\n(kernel) deterministic timeout\n",
    "at Fake.a: (kernel) appFake:thmDecl Fake.s: lean4lean took 1200\nlication type mismatch\n",
    "ication type mismatch\n  f a\nargument has type\n",
    "Fake:thmDecl «x\nat y: (kernel) deterministic timeout»: lean4lean took 1200\nchecked 3 \
     declarations\n",
    "uncaught exception: \u{0}(kernel) declaration type mismatch\n",
];

/// No log makes a root's kernel step or module check pass: on exit 1 the log chooses between a
/// rejection and a fault, and every other ending is decided without it.
#[test]
fn no_log_makes_a_pass() {
    let signalled = Outcome {
        signal: Some(9),
        ..Default::default()
    };
    for log in SHAPED_LOGS {
        assert!(
            matches!(
                kernel(&exited(1), log).0,
                StepVerdict::Rejected | StepVerdict::Fault
            ),
            "{log:?}"
        );
        assert!(
            matches!(
                module_check(&exited(1), log).0,
                StepVerdict::Rejected | StepVerdict::Fault
            ),
            "{log:?}"
        );
        for o in [
            exited(2),
            exited(137),
            signalled.clone(),
            Outcome::default(),
        ] {
            assert_eq!(kernel(&o, log).0, StepVerdict::Fault, "{log:?} {o:?}");
        }
        assert_eq!(kernel(&exited(0), log).0, StepVerdict::Ok, "{log:?}");
    }
}

/// How `RULES` 1 read a line of a kernel's log, kept to show what `RULES` 2 changed.
fn rules_1_kernel_line(line: &str) -> Option<KernelLine> {
    let l = line.trim_end();
    let l = l.strip_prefix("uncaught exception: ").unwrap_or(l);
    if RESOURCE_ERRORS.iter().any(|e| l.starts_with(e)) {
        Some(KernelLine::Stop)
    } else if l.starts_with("(kernel) ")
        || (l.starts_with("import ") && l.contains(" failed, environment already contains '"))
        || REPLAY_CHECKS.iter().any(|c| l.starts_with(c))
    {
        Some(KernelLine::Verdict)
    } else {
        None
    }
}

/// `RULES` 2 reads every line `RULES` 1 read as a verdict as a verdict, and every stop as a stop:
/// it only moves a root from a fault to a rejection.
#[test]
fn rules_2_only_adds_rejections() {
    let mut lines: Vec<&str> = SHAPED_LOGS.iter().flat_map(|l| l.lines()).collect();
    lines.extend([
        "(kernel) deterministic timeout",
        "uncaught exception: (kernel) interrupted",
        "(kernel) declaration has metavariables 'x'",
        "uncaught exception: import A failed, environment already contains 'x' from B",
        "No such recursor X.rec",
        "at (kernel) deterministic timeout",
        "at x: (kernel) deep recursion: a",
        "uncaught exception: at x: (kernel) deterministic timeout",
        "(kernel) unknown constant 'a: (kernel) deterministic timeout'",
        "(kernel) unexpected use of primitive name a: (kernel) deterministic timeout",
    ]);
    for line in lines {
        if let Some(old) = rules_1_kernel_line(line) {
            assert_eq!(kernel_line(line), Some(old), "{line:?}");
        }
    }
}

/// Lean prints a name part that holds a newline with the newline inside `«…»` (Lean v4.33.1). The
/// kernel's error then starts on a line of its own that does not start with `at `, and it is
/// still the verdict, whatever the name says before it.
#[test]
fn a_newline_in_a_lean4lean_name_keeps_the_rejection() {
    for log in [SHAPED_LOGS[2], SHAPED_LOGS[3]] {
        let (verdict, why) = kernel(&exited(1), log);
        assert_eq!(verdict, StepVerdict::Rejected, "{why}");
    }
}

/// A step that ran out of memory runs again, and its log holds both attempts. The notice between
/// them starts a line of its own, so a stop whose newline the kill cut off stays a stop.
#[test]
fn a_stop_before_the_memory_retry_notice_stays_a_stop() {
    let stop = "lean4lean found a problem in Fake:\nat Fake.a: (kernel) deterministic timeout";
    let mut log = stop.as_bytes().to_vec();
    log.extend(crate::local::memory_retry_notice(10 << 30, 16 << 30));
    log.extend(format!("{stop}\n").as_bytes());
    let (verdict, why) = classify_library_kernel(&exited(1), &log, Path::new("/work"));
    assert_eq!(verdict, StepVerdict::Fault, "{why}");
}

/// Text a library could put in a declaration's name. Lean prints a part that holds `»` without
/// guillemets, so the raw text of every fragment can reach the log.
const NAME_FRAGMENTS: [&str; 16] = [
    "a",
    "«",
    "»",
    "\n",
    "\r",
    "\0",
    " ",
    ":",
    ": (kernel) ",
    "(kernel) deterministic timeout",
    ": (kernel) deterministic timeout",
    "(kernel) deep recursion: x",
    "(kernel) lean4lean does not support 'reduceBool x' reduction",
    "uncaught exception: ",
    "at ",
    "'",
];

/// Every kernel error lean4lean can print for a rejection in Lean v4.33.1 and lean4lean 61ff34d
/// (`Kernel.Exception.toMessageData`, `.other`), with `{}` where a name or an expression goes.
const LEAN4LEAN_REJECTIONS: [&str; 21] = [
    "(kernel) unknown constant '{}'",
    "(kernel) constant has already been declared '{}'",
    "(kernel) declaration type mismatch, '{}' has type\n  {}\nbut it is expected to have type\n  {}",
    "(kernel) declaration type mismatch",
    "(kernel) declaration has metavariables '{}'",
    "(kernel) declaration has free variables '{}', expression: \n  {}",
    "(kernel) function expected\n  {}",
    "(kernel) type expected\n  {}",
    "(kernel) let-declaration type mismatch '{}'",
    "(kernel) type mismatch at\n  {}",
    "(kernel) application type mismatch\n  {}\nargument has type\n  {}\nbut function has type\n  {}",
    "(kernel) invalid projection\n  {}",
    "(kernel) type of theorem '{}' is not a proposition\n  {}",
    "(kernel) unsupported",
    "(kernel) unknown free variable",
    "(kernel) unexpected use of primitive name {}",
    "(kernel) import {} failed, environment already contains '{}' from {}",
    "(kernel) invalid declaration, it uses unsafe declaration '{}'",
    "(kernel) arg #1 of '{}' does not match inductive datatype parameters",
    "(kernel) failed to initialize quot module, {}",
    "(kernel) invalid mutual definition, duplicate declaration name '{}'",
];

/// lean4lean's rejection, printed whole, stays a rejection whatever the declaration's name holds,
/// also where the name appears again inside the message: every name of one to three fragments.
/// From the round-2 security review of stubbi/qed#279.
#[test]
fn no_name_hides_a_whole_lean4lean_rejection() {
    let mut names: Vec<String> = NAME_FRAGMENTS.iter().map(|f| f.to_string()).collect();
    for a in NAME_FRAGMENTS {
        for b in NAME_FRAGMENTS {
            names.push(format!("{a}{b}"));
            for c in NAME_FRAGMENTS {
                names.push(format!("{a}{b}{c}"));
            }
        }
    }
    for name in names {
        for message in LEAN4LEAN_REJECTIONS {
            let message = message.replace("{}", &name);
            let log = format!("lean4lean found a problem in Fake:\nat Fake.{name}: {message}\n");
            let (verdict, why) = kernel(&exited(1), &log);
            assert_eq!(verdict, StepVerdict::Rejected, "{log:?}: {why}");
        }
    }
}
