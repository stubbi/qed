//! `qed-verify lake-package`, which the `fetch:source` step runs in its sandbox: it prints the
//! package name a lakefile declares and a line end, or nothing, and always exits 0.

use std::path::Path;
use std::process::Command;

fn run(dir: &Path) -> (bool, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_qed-verify"))
        .arg("lake-package")
        .arg(dir)
        .output()
        .expect("qed-verify runs");
    (
        o.status.success(),
        String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

#[test]
fn prints_the_declared_name_or_nothing() {
    let d = tempfile::tempdir().unwrap();
    assert_eq!(run(d.path()), (true, String::new()), "no lakefile");
    std::fs::write(d.path().join("lakefile.toml"), "name = \"proj5\"\n").unwrap();
    assert_eq!(run(d.path()), (true, "proj5\n".into()));
    std::fs::write(
        d.path().join("lakefile.lean"),
        "package «lean4-example» where\n",
    )
    .unwrap();
    assert_eq!(
        run(d.path()),
        (true, "lean4-example\n".into()),
        "lakefile.lean first"
    );
    std::fs::write(d.path().join("lakefile.lean"), "package a.b where\n").unwrap();
    assert_eq!(
        run(d.path()),
        (true, String::new()),
        "a name QED does not read"
    );
    assert_eq!(
        run(&d.path().join("missing")),
        (true, String::new()),
        "a directory that does not exist"
    );
}
