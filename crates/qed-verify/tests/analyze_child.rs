//! A pair's record is the same whether its exports are parsed in this process or in a child
//! process of the `qed-verify` binary, as the worker parses them (`pipeline::analyze`). Each pair
//! runs once with each analyzer, and the two attestations must be equal but for times, logs and
//! resource use and the seal over them.

mod analyze_pairs;

use std::collections::BTreeMap;

use analyze_pairs::*;
use qed_core::attestation::Attestation;
use qed_core::run::{RunResult, StepVerdict};
use qed_verify::pipeline;
use qed_verify::spec::PairStyle;

fn cases() -> Vec<Case> {
    let statement = |name, solution, result| Case {
        name,
        challenge: challenge(),
        solution,
        style: PairStyle::Statement,
        target: "QED.Statement.main",
        theorem_names: vec![],
        result,
        // As QED_KEEP_EXPORTS_UP_TO is by default.
        keep_exports_up_to: 256 << 20,
        reference: BTreeMap::new(),
    };
    // `QED.helper` (name 6), unsafe, and `QED.loop` (name 7), partial: the export kernels check
    // the solution without them.
    let unchecked = r#"{"in":6,"str":{"pre":1,"str":"helper"}}
{"in":7,"str":{"pre":1,"str":"loop"}}
{"def":{"name":6,"levelParams":[],"type":0,"value":0,"hints":"opaque","safety":"unsafe","all":[6]}}
{"def":{"name":7,"levelParams":[],"type":0,"value":0,"hints":"opaque","safety":"partial","all":[7]}}
"#;
    // The axiom `QED.cheat` (name 6) of the target's type, which the theorem uses.
    let cheat = r#"{"in":6,"str":{"pre":1,"str":"cheat"}}
{"axiom":{"name":6,"levelParams":[],"type":4,"isUnsafe":false}}
{"ie":7,"const":{"name":6,"us":[]}}
"#;
    // The axiom `QED.unused : Prop` (name 6), which the theorem does not use.
    let unused = r#"{"in":6,"str":{"pre":1,"str":"unused"}}
{"axiom":{"name":6,"levelParams":[],"type":0,"isUnsafe":false}}
"#;
    // `∀ p : Prop, p → p → p`, expression 8.
    let other = r#"{"ie":7,"bvar":2}
{"ie":8,"forallE":{"name":5,"type":1,"body":7,"binderInfo":"default"}}
{"ie":9,"forallE":{"name":5,"type":2,"body":8,"binderInfo":"default"}}
{"ie":10,"forallE":{"name":4,"type":0,"body":9,"binderInfo":"default"}}
"#;
    vec![
        statement("proof", solution(false, "", 4, 6), RunResult::Pass),
        statement(
            "unchecked declarations",
            solution(false, unchecked, 4, 6),
            RunResult::Pass,
        ),
        statement(
            "an unused axiom",
            solution(false, unused, 4, 6),
            RunResult::Pass,
        ),
        Case {
            // A reference table whose `QED.Statement.main` is another declaration: the analysis
            // reads the table, so a table lost on the way to a child would show here.
            reference: BTreeMap::from([("QED.Statement.main".into(), "0".repeat(64))]),
            ..statement(
                "a forged core declaration",
                solution(false, "", 4, 6),
                RunResult::Fail,
            )
        },
        statement(
            "another statement",
            solution(false, other, 10, 6),
            RunResult::Fail,
        ),
        statement(
            "a project axiom",
            solution(false, cheat, 4, 7),
            RunResult::Fail,
        ),
        Case {
            challenge: "not an export\n".into(),
            ..statement(
                "an unreadable export",
                solution(false, "", 4, 6),
                RunResult::Fault,
            )
        },
        Case {
            target: "QED.Statement.other",
            ..statement(
                "no such target",
                solution(false, "", 4, 6),
                RunResult::Fault,
            )
        },
        Case {
            style: PairStyle::SameName,
            theorem_names: vec!["QED.Statement.main".into()],
            ..statement("the same name", solution(true, "", 4, 6), RunResult::Pass)
        },
    ]
}

/// An attestation without what differs from one run to the next of the same pair: times, logs
/// and resource use, and the seal over them.
fn blanked(a: &Attestation) -> serde_json::Value {
    let mut v = serde_json::to_value(a).unwrap();
    v["attestation_sha256"] = serde_json::json!("");
    v["run"]["started_at"] = serde_json::json!("");
    v["run"]["finished_at"] = serde_json::json!("");
    for s in v["steps"].as_array_mut().unwrap() {
        for key in [
            "started_at",
            "finished_at",
            "wall_ms",
            "cpu_ms",
            "peak_memory_bytes",
            "log",
        ] {
            s[key] = serde_json::Value::Null;
        }
    }
    v
}

/// If this fails, the pair analysis in a child no longer gives what the analysis in the worker's
/// own process gives: a verdict, a reason, an output, an export kept or a file the kernels check
/// differs between them.
#[tokio::test]
async fn each_pair_records_the_same_from_a_child_analysis() {
    let analyzer = child(pipeline::analyze::DEFAULT_MEMORY_BYTES);
    for case in cases() {
        let root = tempfile::Builder::new()
            .prefix("qed-analyze-child-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let (env, reference) = toolchain(root.path(), &case);
        let here = run(root.path(), &env, &reference, &case, &pipeline::IN_PROCESS).await;
        let there = run(root.path(), &env, &reference, &case, &analyzer).await;
        let (a, b) = (&here.attestation, &there.attestation);
        assert_eq!(
            a.claim.result, case.result,
            "{}: {}",
            case.name, a.claim.reason
        );
        // Verdicts and reasons first, so that a difference reads in one line.
        let decided = |a: &Attestation| {
            let steps: Vec<_> = a
                .steps
                .iter()
                .map(|s| (s.name.clone(), s.verdict, s.reason.clone()))
                .collect();
            (a.claim.result, a.claim.reason.clone(), steps)
        };
        assert_eq!(decided(a), decided(b), "{}", case.name);
        assert_eq!(blanked(a), blanked(b), "{}", case.name);
        assert_eq!(here.pair, there.pair, "{}", case.name);
        assert_eq!(
            serde_json::to_value(&here.declarations).unwrap(),
            serde_json::to_value(&there.declarations).unwrap(),
            "{}",
            case.name
        );
        assert!(b.check_seal(), "{}", case.name);
        // What each case is there for.
        let analyze = step(b, "analyze");
        match case.name {
            "proof" | "the same name" => {
                assert_eq!(analyze.verdict, StepVerdict::Ok);
                assert!(
                    b.evidence.exports.iter().all(|e| e.stored),
                    "{:?}",
                    b.evidence.exports
                );
                assert_eq!(b.evidence.exports.len(), 2);
            }
            "unchecked declarations" => {
                for k in ["kernel:all-axioms", "kernel:standard-axioms"] {
                    let s = step(b, k);
                    assert_eq!(s.verdict, StepVerdict::Ok, "{k}: {}", s.reason);
                    assert_eq!(s.outputs["left_out_unsafe"], 1, "{k}");
                    assert_eq!(s.outputs["left_out_partial"], 1, "{k}");
                    assert!(s.outputs.contains_key("checked_export_sha256"), "{k}");
                }
            }
            "an unused axiom" => {
                let s = step(b, "kernel:standard-axioms");
                assert_eq!(s.verdict, StepVerdict::Ok, "{}", s.reason);
                assert_eq!(s.outputs["left_out"], 1);
                assert!(
                    !step(b, "kernel:all-axioms")
                        .outputs
                        .contains_key("left_out")
                );
            }
            "a forged core declaration" => {
                assert_eq!(analyze.verdict, StepVerdict::Rejected, "{}", analyze.reason);
                assert!(
                    analyze.reason.contains("QED.Statement.main differs"),
                    "{}",
                    analyze.reason
                );
            }
            "another statement" | "a project axiom" => {
                assert_eq!(analyze.verdict, StepVerdict::Rejected, "{}", analyze.reason);
            }
            "an unreadable export" => {
                assert_eq!(analyze.verdict, StepVerdict::Fault);
                assert!(
                    analyze.reason.starts_with("challenge: "),
                    "{}",
                    analyze.reason
                );
                assert!(b.evidence.exports.is_empty());
            }
            "no such target" => {
                assert_eq!(analyze.verdict, StepVerdict::Fault);
                assert!(
                    analyze.reason.contains("QED.Statement.other"),
                    "{}",
                    analyze.reason
                );
            }
            other => panic!("no expectation for {other}"),
        }
    }
}

/// A child that cannot run faults the analysis step, and this process goes on: the run ends in a
/// fault that says why, never in a pass.
#[tokio::test]
async fn a_child_without_room_faults_the_analysis_and_this_process_goes_on() {
    let case = cases().into_iter().next().unwrap();
    let root = tempfile::Builder::new()
        .prefix("qed-analyze-child-")
        .tempdir_in("/var/tmp")
        .unwrap();
    let (env, reference) = toolchain(root.path(), &case);
    // Too little address space to load the binary.
    let analyzer = child(4 << 20);
    let out = run(root.path(), &env, &reference, &case, &analyzer).await;
    let a = &out.attestation;
    assert_eq!(a.claim.result, RunResult::Fault, "{}", a.claim.reason);
    let analyze = step(a, "analyze");
    assert_eq!(analyze.verdict, StepVerdict::Fault);
    assert!(
        analyze.reason.starts_with("the analysis "),
        "{}",
        analyze.reason
    );
    assert!(out.pair.is_none());
    // The same pair, in the same process, with room: it passes.
    let out = run(
        root.path(),
        &env,
        &reference,
        &case,
        &child(pipeline::analyze::DEFAULT_MEMORY_BYTES),
    )
    .await;
    assert_eq!(out.attestation.claim.result, RunResult::Pass);
}
