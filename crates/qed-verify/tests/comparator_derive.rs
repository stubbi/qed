//! Ordinary export fixture: the internal wrapper never reports a comparator verdict for prep faults.
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use qed_verify::comparator_derivation::Identity;

#[test]
fn comparator_derivation_checks_bytes_before_executing_the_recorded_command() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("solution.ndjson");
    let fixture = b"{\"in\":1,\"str\":{\"pre\":0,\"str\":\"S\"}}\n{\"thm\":{\"name\":1,\"all\":[1],\"type\":1,\"value\":1}}\n";
    std::fs::write(&source, fixture).unwrap();
    let direct = root.path().join("direct.ndjson");
    qed_verify::pipeline::rename_for_comparator(&source, &direct, "S", "T", &[]).unwrap();
    let original = Identity::of(fixture);
    let expected = Identity::of(&std::fs::read(&direct).unwrap());
    let lake = root.path().join("lake");
    let invoke = |renamed: &Path, identity: &Identity, program: &Path| {
        Command::new(env!("CARGO_BIN_EXE_qed-verify"))
            .arg("comparator-derive")
            .arg("--source")
            .arg(&source)
            .args([
                "--source-sha256",
                &original.sha256,
                "--source-bytes",
                &original.bytes.to_string(),
            ])
            .arg("--renamed")
            .arg(renamed)
            .args([
                "--renamed-sha256",
                &identity.sha256,
                "--renamed-bytes",
                &identity.bytes.to_string(),
                "--from",
                "S",
                "--to",
                "T",
                "--",
            ])
            .arg(program)
            .args(["comparator", "--challenge-from-export"])
            .arg(&source)
            .arg("--solution-from-export")
            .arg(renamed)
            .arg("--config")
            .arg(root.path().join("comparator.json"))
            .arg("--inadvisably-no-sandbox")
            .output()
            .unwrap()
    };
    for code in [0, 1] {
        // A harmless substitute checks the exact argument shape and that the output exists.
        std::fs::write(&lake, format!("#!/bin/sh\n[ \"$1\" = comparator ] && [ \"$4\" = --solution-from-export ] && [ -f \"$5\" ] || exit 3\nprintf 'comparator ran\\n'\nexit {code}\n")).unwrap();
        std::fs::set_permissions(&lake, std::fs::Permissions::from_mode(0o700)).unwrap();
        let renamed = root.path().join(format!("renamed-{code}.ndjson"));
        let done = invoke(&renamed, &expected, &lake);
        assert_eq!(done.status.code(), Some(code), "{:?}", done);
        assert_eq!(done.stdout, b"comparator ran\n");
        assert_eq!(
            std::fs::read(&renamed).unwrap(),
            std::fs::read(&direct).unwrap()
        );
    }
    let mismatched = root.path().join("unmade.ndjson");
    let other = Identity::of(b"an unrelated ordinary export");
    let fault = invoke(&mismatched, &other, &lake);
    assert_eq!(fault.status.code(), Some(70));
    assert!(fault.stdout.is_empty() && !mismatched.exists());
    let missing = invoke(
        &root.path().join("exec-fault.ndjson"),
        &expected,
        &root.path().join("missing-lake"),
    );
    assert_eq!(missing.status.code(), Some(70));
}
