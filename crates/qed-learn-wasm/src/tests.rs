use super::*;
use qed_learn::export::testing::W;

const CASES: &str = include_str!("../smoke/cases.json");
const EXPORT: &str = include_str!("../smoke/export.ndjson");
const DESCRIBE: &str = include_str!("../smoke/describe.ndjson");

/// The smoke test's files by name.
fn fixture(name: Option<&str>) -> &'static [u8] {
    match name {
        Some("export.ndjson") => EXPORT.as_bytes(),
        Some("describe.ndjson") => DESCRIBE.as_bytes(),
        Some(other) => panic!("no fixture {other}"),
        None => b"",
    }
}

fn run(case: &Value) -> Value {
    let input = serde_json::to_vec(&case["input"]).unwrap();
    match case["call"].as_str().unwrap() {
        "file" => file(&input),
        "judge" => judge(
            &input,
            fixture(case["export"].as_str()),
            fixture(case["describe"].as_str()),
        ),
        other => panic!("no call {other}"),
    }
}

fn smoke_input() -> Value {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    cases[3]["input"].clone()
}

/// The cases the module's smoke test runs in Node give these outcomes here too, so the module
/// and the code QED's servers run agree on them.
#[test]
fn the_smoke_cases_give_their_outcomes() {
    let cases: Vec<Value> = serde_json::from_str(CASES).unwrap();
    assert!(cases.len() >= 9);
    for case in &cases {
        assert_eq!(run(case), case["expect"], "{}", case["name"]);
    }
}

/// The smoke test's export is a hand-made one: `True` from the library, and
/// `theorem ex1 : True := True.intro` declared in `Proof`, as the writer of the export tests
/// writes them.
#[test]
fn the_smoke_export_is_the_writers() {
    let mut w = W::whole();
    let prop = w.prop();
    w.inductive(
        &[("True", &["True"], &["True.intro"])],
        &[("True.intro", "True")],
        &["True.rec"],
        prop,
    );
    let tt = w.c("True", &[]);
    let intro = w.c("True.intro", &[]);
    w.thm("ex1", &[], tt, intro);
    assert_eq!(EXPORT, w.finish());
    // The reference is the file's own declarations: the task's statement as QED recorded it.
    let (decls, _) = recorded(EXPORT.as_bytes(), DESCRIBE.as_bytes()).unwrap();
    let reference: Vec<Decl> = serde_json::from_value(smoke_input()["reference"].clone()).unwrap();
    assert_eq!(decls, reference);
}

/// A warning counts only for a task that wants none, as in QED's check, which reads the log for
/// a passing build only then.
#[test]
fn warnings_count_for_a_task_that_wants_none() {
    let warning = json!([{"severity": "warning", "line": 4, "column": 2,
                          "text": "declaration uses 'sorry'"}]);
    let mut input = smoke_input();
    input["messages"] = warning;
    let plain = judge(
        input.to_string().as_bytes(),
        EXPORT.as_bytes(),
        DESCRIBE.as_bytes(),
    );
    assert_eq!(plain["code"], "solved");
    input["task"]["require"] = json!({"clean": true});
    let clean = judge(
        input.to_string().as_bytes(),
        EXPORT.as_bytes(),
        DESCRIBE.as_bytes(),
    );
    assert_eq!(clean["code"], "warnings", "{clean}");
}

/// A failed build is judged by its messages alone: its export is not read.
#[test]
fn a_failed_build_reads_no_export() {
    let mut input = smoke_input();
    input["messages"] = json!([{"severity": "error", "line": 4, "column": 2,
                                "text": "unknown identifier 'foo'"}]);
    let o = judge(input.to_string().as_bytes(), b"not an export", b"");
    assert_eq!(o["code"], "failed", "{o}");
}

/// Without the reference, a task that compares with it gets the outcome QED gives while the
/// task's own file is not verified.
#[test]
fn a_task_without_its_reference_is_the_courses_fault() {
    let mut input = smoke_input();
    input.as_object_mut().unwrap().remove("reference");
    let o = judge(
        input.to_string().as_bytes(),
        EXPORT.as_bytes(),
        DESCRIBE.as_bytes(),
    );
    assert_eq!(o["code"], "fault", "{o}");
}

/// The judge gives what `learn_rules::evaluate_in_file` gives for the file as QED records it.
#[test]
fn the_judge_is_the_rules_of_the_file() {
    let input = smoke_input();
    let task: LeanTask = serde_json::from_value(input["task"].clone()).unwrap();
    let reference: Vec<Decl> = serde_json::from_value(input["reference"].clone()).unwrap();
    let (declarations, _) = recorded(EXPORT.as_bytes(), DESCRIBE.as_bytes()).unwrap();
    let source = course::file(&task, "  rfl");
    let rec = Recorded {
        result: Built::Pass,
        declarations,
        kernels: Vec::new(),
        messages: Vec::new(),
        log_complete: false,
        region_lines: 4..5,
        region: learn_rules::learner_text(&source, &(4..5)),
        graph: None,
    };
    let o = learn_rules::evaluate_in_file(&task.require, &task.expect, &reference, &rec, None);
    let judged = judge(
        input.to_string().as_bytes(),
        EXPORT.as_bytes(),
        DESCRIBE.as_bytes(),
    );
    assert_eq!(judged["code"], o.code);
    assert_eq!(o.code, "solved");
    // QED's own check also counts its kernels, which accept nothing here.
    assert_ne!(
        learn_rules::evaluate(&task.require, &task.expect, &reference, &rec, None).code,
        "solved"
    );
}
