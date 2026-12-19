use std::collections::BTreeMap;

use super::*;

const E: &str = "v4.33.1-fc-e";
const S: &str = "v4.33.1-fc-s";
const IMAGE: &str = "sha256:image-e";
const NEW_IMAGE: &str = "sha256:image-s";
const V1: &str = "verifier-1";

/// A name table in memory: closure hashes by (module, name), and names it declares.
struct Table {
    digest: &'static str,
    closures: BTreeMap<(String, String), String>,
    declares: BTreeSet<String>,
}

impl LibraryImage for Table {
    fn digest(&self) -> &str {
        self.digest
    }
    fn closure_sha256(&self, module: &str, name: &str) -> Option<String> {
        self.closures
            .get(&(module.to_string(), name.to_string()))
            .cloned()
    }
    fn name_conflict(&self, c: &ConstantFacts) -> Option<String> {
        self.declares.get(&c.name).cloned()
    }
}

fn table(digest: &'static str, lib_c: &str) -> Table {
    Table {
        digest,
        closures: [(("Lib".to_string(), "Lib.c".to_string()), lib_c.to_string())].into(),
        declares: BTreeSet::new(),
    }
}

fn kernel(name: &str, binary: &str, accepted: bool) -> KernelFacts {
    KernelFacts {
        kernel: name.into(),
        binary_sha256: binary.into(),
        kernel_build_sha256: format!("build-{binary}"),
        accepted,
    }
}

fn check(environment: &str, image: &str, binaries: [&str; 2], accepted: bool) -> CheckFacts {
    CheckFacts {
        verification_id: Uuid::new_v4(),
        environment: environment.into(),
        image: image.into(),
        verifier: V1.into(),
        kernels: vec![
            kernel("qed-leanchecker", binaries[0], true),
            kernel("qed-lean4lean", binaries[1], accepted),
        ],
    }
}

/// A module made in E, with E's image and binaries `lc-1` and `l4l-1`, whose entry `X` names
/// `Lib.c` with closure hash `c1`.
fn module(sha: &str) -> ModuleFacts {
    ModuleFacts {
        module_sha256: sha.into(),
        lean_module: format!("M{sha}"),
        environment: E.into(),
        image: IMAGE.into(),
        checks: vec![check(E, IMAGE, ["lc-1", "l4l-1"], true)],
        trusted: Some(Ok(())),
        library: vec![(
            "X".into(),
            LibraryRef {
                module: "Lib".into(),
                name: "Lib.c".into(),
                closure_sha256: "c1".into(),
            },
        )],
        constants: vec![ConstantFacts {
            name: "X".into(),
            kind: ConstantKind::Theorem,
            levels: vec![],
            type_sha256: "t".into(),
            value_sha256: Some("v".into()),
            copy: false,
        }],
    }
}

fn link<'a>(environment: &str, earlier: &[&str], image: &'a Table) -> Link<'a> {
    Link {
        environment: environment.into(),
        earlier: earlier.iter().map(|e| e.to_string()).collect(),
        image,
    }
}

fn defect(id: &str, effect: Effect, affects: &[&str]) -> Defect {
    Defect {
        id: id.into(),
        effect,
        affects: affects.iter().map(|a| a.to_string()).collect(),
    }
}

fn reason(r: Result<Vec<usize>, NotCounted>) -> Option<Reason> {
    r.err().map(|n| n.findings[0].reason.clone())
}

#[test]
fn a_module_counts_in_its_environment_and_its_successors() {
    let t = table(IMAGE, "c1");
    let m = [module("x")];
    assert_eq!(
        evaluate(&m, Some(0), &link(E, &[], &t), &[], V1),
        Ok(vec![])
    );
    // Decision 13: a successor with the same image counts it at once.
    assert_eq!(
        evaluate(&m, Some(0), &link(S, &[E], &t), &[], V1),
        Ok(vec![])
    );
    // An environment outside the chain does not.
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(S, &[], &t), &[], V1)),
        Some(Reason::OtherEnvironment)
    );
}

#[test]
fn a_changed_library_constant_waits_for_the_successors_recheck() {
    let changed = table(NEW_IMAGE, "c2");
    let mut m = [module("x")];
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(S, &[E], &changed), &[], V1)),
        Some(Reason::LibraryChanged {
            entry: "X".into(),
            constant: "Lib.c".into()
        })
    );
    // An image that changed elsewhere keeps it counting.
    let same = table(NEW_IMAGE, "c1");
    assert_eq!(
        evaluate(&m, Some(0), &link(S, &[E], &same), &[], V1),
        Ok(vec![])
    );
    // So does a re-check by S's kernels with S's image.
    m[0].checks
        .push(check(S, NEW_IMAGE, ["lc-1", "l4l-1"], true));
    assert_eq!(
        evaluate(&m, Some(0), &link(S, &[E], &changed), &[], V1),
        Ok(vec![])
    );
    // A re-check in another image is no such re-check.
    m[0].checks[1].image = "sha256:other".into();
    assert!(evaluate(&m, Some(0), &link(S, &[E], &changed), &[], V1).is_err());
}

#[test]
fn a_successor_image_that_declares_a_name_takes_it_back() {
    let mut t = table(NEW_IMAGE, "c1");
    t.declares.insert("X".into());
    assert_eq!(
        reason(evaluate(
            &[module("x")],
            Some(0),
            &link(S, &[E], &t),
            &[],
            V1
        )),
        Some(Reason::NameConflict {
            constant: "X".into(),
            library: "X".into()
        })
    );
    // The image it was made with was judged at intake: its name table is not asked again.
    let t = Table {
        declares: ["X".to_string()].into(),
        ..table(IMAGE, "c9")
    };
    assert_eq!(
        evaluate(&[module("x")], Some(0), &link(E, &[], &t), &[], V1),
        Ok(vec![])
    );
}

#[test]
fn a_rejection_in_a_recheck_takes_it_back() {
    let t = table(IMAGE, "c1");
    let mut m = [module("x")];
    m[0].checks.push(check(S, IMAGE, ["lc-1", "l4l-2"], false));
    let id = m[0].checks[1].verification_id;
    let rejected = Some(Reason::Rejected {
        environment: S.into(),
        kernels: vec!["qed-lean4lean".into()],
        verification_id: id,
    });
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(S, &[E], &t), &[], V1)),
        rejected
    );
    // Also in E: a run in any link of the chain takes back as one in the same environment does.
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(E, &[], &t), &[], V1)),
        rejected
    );
    // A may_reject record against the rejecting build sets the rejection aside.
    let wrong = defect("d-reject", Effect::MayReject, &["build-l4l-2"]);
    assert_eq!(
        evaluate(&m, Some(0), &link(S, &[E], &t), &[wrong], V1),
        Ok(vec![])
    );
    // One against another build does not.
    let other = defect("d-other", Effect::MayReject, &["l4l-1"]);
    assert!(evaluate(&m, Some(0), &link(S, &[E], &t), &[other], V1).is_err());
}

#[test]
fn a_may_accept_record_takes_back_what_rests_on_what_it_names() {
    let t = table(IMAGE, "c1");
    let m = [module("x")];
    for named in ["lc-1", "build-l4l-1", V1, IMAGE, E] {
        let d = defect("d1", Effect::MayAccept, &[named]);
        assert_eq!(
            reason(evaluate(&m, Some(0), &link(E, &[], &t), &[d], V1)),
            Some(Reason::MayAccept {
                records: vec!["d1".into()]
            }),
            "{named}"
        );
    }
    let unrelated = defect("d2", Effect::MayAccept, &["lc-9"]);
    assert_eq!(
        evaluate(&m, Some(0), &link(E, &[], &t), &[unrelated], V1),
        Ok(vec![])
    );
    // A may_reject record against an accepting binary changes nothing.
    let reject = defect("d3", Effect::MayReject, &["lc-1"]);
    assert_eq!(
        evaluate(&m, Some(0), &link(E, &[], &t), &[reject], V1),
        Ok(vec![])
    );
}

#[test]
fn an_acceptance_by_unaffected_kernels_in_the_chain_keeps_it() {
    let t = table(IMAGE, "c1");
    let d = defect("d1", Effect::MayAccept, &["l4l-1"]);
    let mut m = [module("x")];
    m[0].checks.push(check(S, IMAGE, ["lc-1", "l4l-2"], true));
    assert_eq!(
        evaluate(
            &m,
            Some(0),
            &link(S, &[E], &t),
            std::slice::from_ref(&d),
            V1
        ),
        Ok(vec![])
    );
    // E's chain does not hold S's re-check.
    assert!(evaluate(&m, Some(0), &link(E, &[], &t), &[d], V1).is_err());
}

#[test]
fn everything_whose_closure_held_it_stops_with_it() {
    let t = table(IMAGE, "c1");
    let mut y = module("y");
    y.checks[0].kernels[1].binary_sha256 = "l4l-other".into();
    let x = module("x");
    let d = defect("d1", Effect::MayAccept, &["l4l-1"]);
    let r = evaluate(
        &[x.clone(), y.clone()],
        Some(1),
        &link(E, &[], &t),
        &[d],
        V1,
    )
    .unwrap_err();
    assert_eq!(r.subject.as_deref(), Some("y"));
    assert_eq!(r.findings.len(), 1);
    assert_eq!(r.findings[0].module_sha256, "x");
    assert!(r.to_string().contains("rests on Mx"), "{r}");
    assert_eq!(NotCounted::CODE, "entry_not_counted");
    assert_eq!(
        evaluate(&[x, y], Some(1), &link(E, &[], &t), &[], V1),
        Ok(vec![])
    );
}

#[test]
fn trusted_checks_run_once_per_verifier() {
    let t = table(IMAGE, "c1");
    let mut m = [module("x"), module("y")];
    m[1].trusted = None;
    assert_eq!(evaluate(&m, None, &link(E, &[], &t), &[], V1), Ok(vec![1]));
    m[1].trusted = Some(Err("a name is declared twice".into()));
    let r = evaluate(&m, None, &link(E, &[], &t), &[], "verifier-2").unwrap_err();
    assert_eq!(
        r.findings[0].reason,
        Reason::TrustedCheckRefused {
            verifier: "verifier-2".into(),
            reason: "a name is declared twice".into()
        }
    );
    assert!(r.next_step().contains("Send its declarations"));
}

#[test]
fn a_module_without_an_acceptance_in_the_chain_does_not_count() {
    let t = table(IMAGE, "c1");
    let mut m = [module("x")];
    m[0].checks.clear();
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(E, &[], &t), &[], V1)),
        Some(Reason::NoAcceptance)
    );
}

/// A check counts as an acceptance only when every counted kernel of it accepted. A may_reject
/// record sets a rejection aside, and the other kernel's acceptance in that check is still not
/// one by every counted kernel.
#[test]
fn an_excused_rejection_is_no_acceptance() {
    let t = table(IMAGE, "c1");
    let mut m = [module("x")];
    m[0].checks = vec![check(E, IMAGE, ["lc-1", "l4l-2"], false)];
    let wrong = defect("d-reject", Effect::MayReject, &["build-l4l-2"]);
    assert_eq!(
        reason(evaluate(&m, Some(0), &link(E, &[], &t), &[wrong], V1)),
        Some(Reason::NoAcceptance)
    );
}
