//! A slot serving requests in this process, with the test role and a kernel role that runs a shell.

use std::time::Duration;

use super::frame::{self, AnswerReader, Fault, Header, InputMeta, LeaseKey, SCHEMA};
use super::role::{self, RoleKind};
use super::*;
use sha2::Digest;

const LEASE: uuid::Uuid = uuid::Uuid::from_u128(0x51);
const GENERATION: i64 = 9;

fn key() -> LeaseKey {
    LeaseKey([5u8; frame::KEY_BYTES])
}

pub(crate) fn header(role: &str, argv: &[&str], inputs: &[(&str, &[u8], bool)]) -> Header {
    Header {
        schema: SCHEMA.into(),
        lease: LEASE,
        generation: GENERATION,
        role: role.into(),
        kernel: None,
        closure: None,
        argv: argv.iter().map(|a| a.to_string()).collect(),
        env: vec![("PATH".into(), "/usr/bin:/bin".into())],
        timeout_secs: 20,
        cpu_secs: 20,
        inputs: inputs
            .iter()
            .map(|(name, bytes, template)| InputMeta {
                name: (*name).into(),
                bytes: bytes.len() as u64,
                sha256: hex::encode(sha2::Sha256::digest(bytes)),
                template: *template,
            })
            .collect(),
    }
}

/// Serve `request` with `role` and read the answer as the worker does.
fn serve_with(
    role: &mut dyn role::Role,
    request: &[u8],
) -> (i32, Result<frame::Answer, Fault>, String) {
    serve_loaded(role, None, request)
}

/// Serve `request` with `role` in a slot that loaded `closure`.
pub(crate) fn serve_loaded(
    role: &mut dyn role::Role,
    closure: Option<&str>,
    request: &[u8],
) -> (i32, Result<frame::Answer, Fault>, String) {
    let mut out = Vec::new();
    let mut log = Vec::new();
    let code = super::serve(role, closure, &mut &request[..], &mut out, &mut log);
    let mut reader = AnswerReader::new(&key(), LEASE, GENERATION, role.kind().caps());
    let answer = reader.push(&out).and_then(|()| reader.finish());
    (code, answer, String::from_utf8_lossy(&log).into_owned())
}

pub(crate) fn request(h: &Header, inputs: &[&[u8]]) -> Vec<u8> {
    frame::request_frames(h, &key(), inputs).unwrap().concat()
}

fn test_role() -> Box<dyn role::Role> {
    role::from_args(&Args {
        role: "test".into(),
        kernel: None,
        binary: None,
        mode: KernelMode::OneShot,
        resident: None,
        closure: None,
    })
    .unwrap()
}

#[test]
fn the_test_role_reads_its_inputs_and_answers_sealed() {
    let h = header(
        "test",
        &[
            "/bin/sh",
            "-c",
            "cat {input:greeting}; cat {input:config}; echo to-the-log >&2",
        ],
        &[
            ("greeting", b"hello\n", false),
            ("config", b"path={input:greeting}\n", true),
        ],
    );
    let bytes = request(&h, &[b"hello\n", b"path={input:greeting}\n"]);
    let (code, answer, log) = serve_with(test_role().as_mut(), &bytes);
    assert_eq!(code, 0, "{log}");
    let answer = answer.unwrap();
    assert_eq!(answer.result.exit_code, Some(0));
    assert!(!answer.result.budget);
    let (name, stdout) = &answer.outputs[0];
    assert_eq!(name, "stdout");
    let stdout = String::from_utf8_lossy(stdout);
    assert!(stdout.starts_with("hello\npath=/proc/self/fd/"), "{stdout}");
    assert!(log.contains("to-the-log"), "{log}");
}

#[test]
fn the_command_sees_only_the_plans_environment() {
    // Cargo runs tests with its own variables, such as CARGO_MANIFEST_DIR.
    assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
    let h = header("test", &["/bin/sh", "-c", "env"], &[]);
    let (code, answer, log) = serve_with(test_role().as_mut(), &request(&h, &[]));
    assert_eq!(code, 0, "{log}");
    let stdout = String::from_utf8_lossy(&answer.unwrap().outputs[0].1).into_owned();
    assert!(!stdout.contains("CARGO_MANIFEST_DIR"), "{stdout}");
    assert!(stdout.contains("PATH=/usr/bin:/bin"), "{stdout}");
}

#[test]
fn the_exit_code_and_a_signal_come_through() {
    let h = header("test", &["/bin/sh", "-c", "exit 3"], &[]);
    let (code, answer, _) = serve_with(test_role().as_mut(), &request(&h, &[]));
    assert_eq!(code, 3);
    assert_eq!(answer.unwrap().result.exit_code, Some(3));
    let h = header("test", &["/bin/sh", "-c", "kill -9 $$"], &[]);
    let (code, answer, _) = serve_with(test_role().as_mut(), &request(&h, &[]));
    assert_eq!(code, 128 + 9);
    let result = answer.unwrap().result;
    assert_eq!(result.signal, Some(9));
    assert_eq!(result.exit_status(), 137);
}

#[test]
fn a_command_past_the_slots_limits_is_a_budget_end() {
    let mut h = header("test", &["/bin/sh", "-c", "sleep 30"], &[]);
    h.timeout_secs = 1;
    let (_, answer, _) = serve_with(test_role().as_mut(), &request(&h, &[]));
    let result = answer.unwrap().result;
    assert!(result.timed_out && result.budget, "{result:?}");
    let mut h = header("test", &["/bin/sh", "-c", "while :; do :; done"], &[]);
    h.cpu_secs = 1;
    let (_, answer, _) = serve_with(test_role().as_mut(), &request(&h, &[]));
    let result = answer.unwrap().result;
    assert!(result.budget && !result.timed_out, "{result:?}");
}

#[test]
fn a_refused_request_gets_no_answer() {
    let h = header("test", &["/bin/sh", "-c", "true"], &[("a", b"x", false)]);
    let mut bytes = request(&h, &[b"y"]);
    let (code, answer, log) = serve_with(test_role().as_mut(), &bytes);
    assert_eq!(code, frame::FAULT_EXIT);
    assert_eq!(answer.unwrap_err(), Fault::Truncated("the magic"));
    assert!(log.contains("does not have the SHA-256"), "{log}");
    // Bytes after the end: the slot reads standard input to its end before it runs anything.
    bytes = request(&h, &[b"x"]);
    bytes.extend_from_slice(b"second request");
    let (code, answer, log) = serve_with(test_role().as_mut(), &bytes);
    assert_eq!(code, frame::FAULT_EXIT);
    assert_eq!(answer.unwrap_err(), Fault::Truncated("the magic"));
    assert!(log.contains("after the end frame"), "{log}");
}

#[test]
fn a_request_for_another_role_is_a_sealed_fault() {
    let h = header("kernel", &["/bin/sh", "-c", "true"], &[]);
    let (code, answer, _) = serve_with(test_role().as_mut(), &request(&h, &[]));
    assert_eq!(code, frame::FAULT_EXIT);
    let result = answer.unwrap().result;
    assert!(result.fault.unwrap().contains("not this slot's"));
}

#[test]
fn a_kernel_slot_admits_only_its_own_kernel() {
    let mut role = role::from_args(&Args {
        role: "kernel".into(),
        kernel: Some("shell".into()),
        binary: Some("/bin/sh".into()),
        mode: KernelMode::OneShot,
        resident: None,
        closure: None,
    })
    .unwrap();
    let mut log = Vec::new();
    role.prepare(&mut log).unwrap();
    assert!(String::from_utf8_lossy(&log).contains("sha256"));
    assert_eq!(role.kind(), RoleKind::Kernel);
    let mut h = header(
        "kernel",
        &["/bin/sh", "-c", "test \"$(cat {input:export})\" = export"],
        &[("export", b"export", false)],
    );
    h.kernel = Some("shell".into());
    let (code, answer, log) = serve_with(role.as_mut(), &request(&h, &[b"export"]));
    assert_eq!(code, 0, "{log}");
    assert!(
        answer.unwrap().outputs.is_empty(),
        "a kernel writes only its log"
    );
    for (kernel, binary) in [("other", "/bin/sh"), ("shell", "/bin/true")] {
        let mut h = header("kernel", &[binary], &[]);
        h.kernel = Some(kernel.into());
        let (code, answer, _) = serve_with(role.as_mut(), &request(&h, &[]));
        assert_eq!(code, frame::FAULT_EXIT, "{kernel} {binary}");
        assert!(answer.unwrap().result.fault.is_some());
    }
    // Without pinned resident settings a kernel must never become ready.
    let mut resident = role::from_args(&Args {
        role: "kernel".into(),
        kernel: Some("shell".into()),
        binary: Some("/bin/sh".into()),
        mode: KernelMode::Resident,
        resident: None,
        closure: None,
    })
    .unwrap();
    assert!(resident.prepare(&mut Vec::new()).is_err());
}

#[test]
fn inputs_are_sealed_against_the_command() {
    let h = header(
        "test",
        &[
            "/bin/sh",
            "-c",
            "echo changed > {input:a} && echo wrote || echo refused; cat {input:a}",
        ],
        &[("a", b"original\n", false)],
    );
    let (code, answer, log) = serve_with(test_role().as_mut(), &request(&h, &[b"original\n"]));
    assert_eq!(code, 0, "{log}");
    let stdout = String::from_utf8_lossy(&answer.unwrap().outputs[0].1).into_owned();
    assert_eq!(stdout, "refused\noriginal\n");
}

#[test]
fn a_request_has_its_window_once_it_starts() {
    let (mut w, r) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut d = Deadlined::of(r, Duration::from_millis(200));
    std::io::Write::write_all(&mut w, b"Q").unwrap();
    let mut buf = [0u8; 4];
    assert_eq!(std::io::Read::read(&mut d, &mut buf).unwrap(), 1);
    let e = std::io::Read::read(&mut d, &mut buf).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
}

#[test]
fn standard_input_after_the_request_is_seen_without_waiting_for_its_end() {
    let (mut w, r) = std::os::unix::net::UnixStream::pair().unwrap();
    let mut d = Deadlined::of(r, Duration::from_secs(5));
    let h = header("test", &["/bin/sh", "-c", "true"], &[]);
    std::io::Write::write_all(&mut w, &request(&h, &[])).unwrap();
    let mut caps_sink = frame::Collect::default();
    frame::read_request_into(&mut d, &RoleKind::Test.caps(), &mut caps_sink).unwrap();
    // Standard input stays open: nothing more came, and the slot does not wait.
    assert_eq!(d.trailing(), Ok(()));
    std::io::Write::write_all(&mut w, b"x").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(d.trailing(), Err(Fault::Trailing(1)));
}

#[test]
fn a_slot_refuses_a_request_for_another_closure() {
    let mut role = test_role();
    let mut h = header("test", &["/bin/sh", "-c", "true"], &[]);
    h.closure = Some("b".repeat(64));
    let (code, answer, log) = serve_loaded(role.as_mut(), Some(&"a".repeat(64)), &request(&h, &[]));
    assert_eq!(code, FAULT_EXIT, "{log}");
    assert!(answer.unwrap().result.fault.unwrap().contains("closure"));

    // A request that names none, to a slot that loaded one, and the other way round.
    let mut role = test_role();
    h.closure = None;
    let (code, _, log) = serve_loaded(role.as_mut(), Some(&"a".repeat(64)), &request(&h, &[]));
    assert_eq!(code, FAULT_EXIT, "{log}");
    let mut role = test_role();
    h.closure = Some("a".repeat(64));
    let (code, _, log) = serve_loaded(role.as_mut(), None, &request(&h, &[]));
    assert_eq!(code, FAULT_EXIT, "{log}");

    // The same closure is served.
    let mut role = test_role();
    let (code, answer, log) = serve_loaded(role.as_mut(), Some(&"a".repeat(64)), &request(&h, &[]));
    assert_eq!(code, 0, "{log}");
    assert!(answer.unwrap().result.fault.is_none());
}
