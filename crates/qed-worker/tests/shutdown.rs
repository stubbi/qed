//! `qed-worker serve` stops the way Kubernetes stops a pod: on SIGTERM it takes no new job, gives
//! the running ones its grace period (`QED_SHUTDOWN_GRACE_SECS`), and exits 0. Needs
//! `DATABASE_URL`; skipped without it.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

#[test]
fn serve_stops_on_sigterm_and_exits_zero() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        eprintln!("DATABASE_URL not set; skipped");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_qed-worker"))
        .arg("serve")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("DATABASE_URL", url)
        .env("QED_EXECUTOR", "local")
        .env("QED_SANDBOX", "none")
        .env("QED_ENVIRONMENTS", dir.path().join("environments"))
        .env("QED_BLOB_DIR", dir.path().join("blobs"))
        .env("QED_WORK_ROOT", dir.path())
        .env("QED_SHUTDOWN_GRACE_SECS", "5")
        .env("RUST_LOG", "info")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let (tx, rx) = mpsc::channel();
    let stderr = child.stderr.take().unwrap();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let mut log = Vec::new();
    let started = Instant::now();
    while !log.iter().any(|l: &String| l.contains("taking jobs")) {
        let line = rx
            .recv_timeout(Duration::from_secs(60).saturating_sub(started.elapsed()))
            .unwrap_or_else(|_| panic!("the worker did not start: {log:#?}"));
        log.push(line);
    }
    // SAFETY: kill(2) on the child we spawned; it touches no memory of ours.
    assert_eq!(
        unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    let stopped = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().unwrap() {
            break s;
        }
        assert!(
            stopped.elapsed() < Duration::from_secs(30),
            "the worker did not stop within 30 s of SIGTERM"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    log.extend(rx.try_iter());
    assert!(status.success(), "{status:?}: {log:#?}");
    assert!(log.iter().any(|l| l.contains("SIGTERM")), "{log:#?}");
}
