//! Single-use, pre-imported export kernel. Only the image's own profile selects the command.
use super::{Args, Header, Inputs, Role, RoleKind, Served, Write};
use crate::kernel_export as ke;
use crate::slot::frame::SlotResult;
use anyhow::{Context, ensure};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Spec {
    environment: String,
    image_digest: String,
    name_table_sha256: String,
    imports: Vec<String>,
}

impl Spec {
    fn validate(&self, closure: Option<&str>) -> anyhow::Result<()> {
        use qed_core::library_basis::{Basis, basis_of_digest};
        use qed_core::library_replay::is_sha256;
        let digest = self
            .image_digest
            .strip_prefix("sha256:")
            .context("image digest")?;
        ensure!(
            self.environment == "v4.33.1-fc-9097e2f9"
                && is_sha256(digest)
                && basis_of_digest(&self.environment, digest) == Basis::Given
                && is_sha256(&self.name_table_sha256),
            "invalid library pins"
        );
        ensure!(
            !self.imports.is_empty() && self.imports.len() <= crate::delta::MAX_IMPORTS,
            "invalid import count"
        );
        let mut roots = std::collections::BTreeSet::new();
        let mut hash = Sha256::new();
        for m in &self.imports {
            ensure!(
                roots.insert(m)
                    && !m.starts_with('-')
                    && !m.contains(['\n', '\r', '\0'])
                    && ke::library_components(m).is_ok(),
                "invalid import"
            );
            hash.update(m.as_bytes());
            hash.update(b"\n");
        }
        let expected = hex::encode(hash.finalize());
        ensure!(closure == Some(expected.as_str()), "wrong import closure");
        Ok(())
    }

    fn input(&self, request: &ke::KernelRequest) -> anyhow::Result<ke::KernelInput> {
        let input = request.mounted_input(&ke::Pool {
            environment: self.environment.clone(),
            image_digest: self.image_digest.clone(),
            name_table_sha256: self.name_table_sha256.clone(),
        })?;
        ensure!(
            input.library_imports == self.imports,
            "resident imports differ"
        );
        Ok(input)
    }
}

pub(super) struct Resident {
    kernel: String,
    binary: PathBuf,
    closure: Option<String>,
    settings: Option<String>,
    ready: Option<(Spec, ke::PreparedKernel)>,
}

impl Drop for Resident {
    fn drop(&mut self) {
        if let Some((_, child)) = self.ready.take() {
            child.discard();
        }
    }
}

impl Resident {
    pub(super) fn new(args: &Args, kernel: String, binary: PathBuf) -> Self {
        Self {
            kernel,
            binary,
            closure: args.closure.clone(),
            settings: args.resident.clone(),
            ready: None,
        }
    }

    fn check(&mut self, h: &Header, inputs: Inputs) -> anyhow::Result<Served> {
        let file = std::fs::File::open(Inputs::path(std::os::fd::AsRawFd::as_raw_fd(
            &inputs.files[0],
        )))?;
        let req: ke::KernelRequest = serde_json::from_reader(std::io::BufReader::new(
            file.take(ke::MAX_REQUEST_BYTES as u64 + 1),
        ))?;
        let input = self.ready.as_ref().context("not ready")?.0.input(&req)?;
        let (_, child) = self.ready.take().context("already served")?;
        let out = child.check(
            &input,
            ke::Limits {
                cpu_seconds: h.cpu_secs,
                wall_seconds: h.timeout_secs,
            },
        );
        Self::answer(out, h.cpu_secs, h.timeout_secs)
    }

    fn answer(mut out: ke::Outcome, cpu: u64, wall: u64) -> anyhow::Result<Served> {
        let timed_out = out.verdict == ke::Verdict::KernelTimeLimit
            || out.cpu_ms >= cpu * 1000
            || out.wall_ms >= wall * 1000
            || out.code.as_deref() == Some("kernel_wall_limit");
        if timed_out {
            out.verdict = ke::Verdict::KernelTimeLimit;
            out.code = Some("kernel_time_limit".into());
        }
        ensure!(
            timed_out
                || matches!(
                    (out.verdict, out.exit_code),
                    (ke::Verdict::Accepted, Some(0)) | (ke::Verdict::Rejected, Some(10))
                ) && out.signal.is_none(),
            "kernel fault"
        );
        let result = SlotResult {
            timed_out,
            exit_code: Some(out.verdict.command_exit()),
            outputs: 1,
            wall_ms: out.wall_ms,
            cpu_ms: out.cpu_ms,
            ..Default::default()
        };
        Ok(Served {
            result,
            outputs: vec![("outcome".into(), serde_json::to_vec(&out)?)],
        })
    }
}

impl Role for Resident {
    fn kind(&self) -> RoleKind {
        RoleKind::Kernel
    }
    fn prepare(&mut self, _: &mut dyn Write) -> anyhow::Result<()> {
        let settings = self.settings.take().context("missing resident pins")?;
        ensure!(settings.len() <= 32768, "oversize resident settings");
        let spec: Spec = serde_json::from_str(&settings)?;
        spec.validate(self.closure.as_deref())?;
        ensure!(
            ke::switched_on(std::env::var(ke::SWITCH).ok().as_deref(), &spec.environment),
            "export checks disabled"
        );
        let cmd = ke::CheckCommand {
            env: "/opt/qed/environments/env-v4.33.1-core.json".into(),
            library_id: Some(spec.environment.clone()),
            kernel: self.kernel.clone(),
            request: "/dev/stdin".into(),
            image_digest: spec.image_digest.clone(),
            name_table_sha256: spec.name_table_sha256.clone(),
            cpu_seconds: ke::KERNEL_CPU_SECONDS,
        };
        let env = cmd.environment()?;
        let k = env
            .kernels
            .iter()
            .find(|k| k.name == self.kernel && k.counts)
            .context("not a counted kernel")?;
        ensure!(
            ke::command_of(k)?.argv.first().map(PathBuf::from).as_ref() == Some(&self.binary),
            "unexpected export executable"
        );
        let vars = vec![
            (
                "LEAN_SYSROOT".into(),
                k.toolchain_dir
                    .as_ref()
                    .unwrap_or(&env.toolchain_dir)
                    .display()
                    .to_string(),
            ),
            ("LEAN_PATH".into(), env.lean_path(&[], &[])),
        ];
        let child = ke::prepare(
            k,
            &ke::SlotMode::Pool(spec.imports.clone()),
            &vars,
            ke::KERNEL_CPU_SECONDS,
        )?;
        self.ready = Some((spec, child));
        Ok(())
    }
    fn admit(&self, h: &Header) -> Result<(), String> {
        if self.ready.is_none()
            || h.role != "kernel"
            || h.kernel.as_ref() != Some(&self.kernel)
            || h.closure != self.closure
            || !h.env.is_empty()
            || h.argv.len() != 1
            || h.argv.first().map(PathBuf::from).as_ref() != Some(&self.binary)
            || !(1..=ke::KERNEL_CPU_SECONDS).contains(&h.cpu_secs)
            || !(1..=120).contains(&h.timeout_secs)
            || h.inputs.len() != 1
            || h.inputs[0].template
            || h.inputs[0].name != "request"
            || !(1..=ke::MAX_REQUEST_BYTES as u64).contains(&h.inputs[0].bytes)
        {
            return Err("invalid resident request envelope".into());
        }
        Ok(())
    }
    fn serve(&mut self, h: &Header, inputs: Inputs, _: &mut dyn Write) -> Served {
        self.check(h, inputs).unwrap_or_else(|_| Served {
            outputs: Vec::new(),
            result: SlotResult {
                fault: Some("resident kernel could not serve".into()),
                ..Default::default()
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn spec() -> Spec {
        Spec {
            environment: "v4.33.1-fc-9097e2f9".into(),
            image_digest: format!("sha256:{}", qed_core::library_basis::GIVEN[0].image_sha256),
            name_table_sha256: "d".repeat(64),
            imports: vec!["Init".into(), "Mathlib.Data.Nat.Prime.Basic".into()],
        }
    }

    #[test]
    fn only_a_pinned_ordered_library_closure_can_start() {
        let hash = hex::encode(Sha256::digest(b"Init\nMathlib.Data.Nat.Prime.Basic\n"));
        let digest = Some(hash.as_str());
        spec().validate(digest).unwrap();
        assert!(spec().validate(None).is_err());
        let mut s = spec();
        s.imports.reverse();
        assert!(s.validate(digest).is_err());
        let mut s = spec();
        s.image_digest = format!("sha256:{}", "a".repeat(64));
        assert!(s.validate(digest).is_err());
        for m in [
            "Init\nMathlib.Data.Nat.Prime.Basic",
            "--pool",
            "../x",
            "Init\0",
        ] {
            let mut s = spec();
            s.imports = vec![m.into()];
            let h = hex::encode(Sha256::digest(format!("{m}\n")));
            assert!(s.validate(Some(&h)).is_err());
        }
    }

    #[test]
    fn request_cannot_change_pins_order_or_add_registry_imports() {
        let s = spec();
        let mut r = example(&s);
        s.input(&r).unwrap();
        r.imports.reverse();
        assert!(s.input(&r).is_err());
        r.imports.reverse();
        r.imports[0].registry = Some("a".repeat(64));
        assert!(s.input(&r).is_err());
        r.imports[0].registry = None;
        r.library.name_table_sha256 = "b".repeat(64);
        assert!(s.input(&r).is_err());
        r.library.name_table_sha256 = s.name_table_sha256.clone();
        r.export.lines.push("{}".into());
        assert!(s.input(&r).is_err());
    }

    #[test]
    fn both_transports_check_the_same_expanded_closure() {
        let s = spec();
        let mut r = example(&s);
        let lines = vec!["{}".into()];
        let mut m = ke::RegistryModule {
            hash: String::new(),
            environment: s.environment.clone(),
            module: "Challenge".into(),
            imports: std::mem::take(&mut r.imports),
            entries: vec![ke::Entry {
                name: "Challenge.t".into(),
                entry_sha256: "d".repeat(64),
                form: ke::CANONICAL_FORM.into(),
                lines_sha256: ke::lines_sha256(&lines),
                copy: false,
                lines,
            }],
        };
        m.hash = ke::registry_module_sha256(&m).unwrap();
        r.imports.push(ke::Import {
            module: m.module.clone(),
            registry: Some(m.hash.clone()),
        });
        r.registry_modules.push(m);
        let command = ke::CheckCommand {
            env: "env.json".into(),
            library_id: Some(s.environment.clone()),
            kernel: "lean-4.33.1".into(),
            request: "/dev/stdin".into(),
            image_digest: s.image_digest.clone(),
            name_table_sha256: s.name_table_sha256.clone(),
            cpu_seconds: 30,
        };
        assert_eq!(s.input(&r).unwrap().library_imports, s.imports);
        command.check_imports(&r).unwrap();
        let mut changed = r.clone();
        changed.registry_modules[0].entries[0].lines[0].push('x');
        assert!(command.check_imports(&changed).is_err());
        assert!(s.input(&changed).is_err());
        let m = &mut r.registry_modules[0];
        m.imports.reverse();
        m.hash = ke::registry_module_sha256(m).unwrap();
        r.imports[0].registry = Some(m.hash.clone());
        assert!(s.input(&r).is_err());
    }

    fn example(s: &Spec) -> ke::KernelRequest {
        ke::KernelRequest {
            schema: ke::REQUEST_SCHEMA.into(),
            environment: s.environment.clone(),
            library: ke::Library {
                image_digest: s.image_digest.clone(),
                name_table_sha256: s.name_table_sha256.clone(),
            },
            export: ke::CanonicalExport {
                form: ke::CANONICAL_FORM.into(),
                sha256: hex::encode(Sha256::digest(b"{}\n")),
                lines: vec!["{}".into()],
            },
            imports: s
                .imports
                .iter()
                .map(|m| ke::Import {
                    module: m.clone(),
                    registry: None,
                })
                .collect(),
            registry_modules: vec![],
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn one_frame_one_exit_and_no_late_success() {
        use crate::slot::tests::{header, request, serve_loaded};
        for (status, expected) in [(0, 0), (10, 1), (1, crate::slot::frame::FAULT_EXIT)] {
            let tmp = tempfile::tempdir().unwrap();
            let script =
                format!("echo ready\ncat >/dev/null\necho checked 1 declarations\nexit {status}\n");
            let k = ke::tests::fake_kernel(tmp.path(), &script);
            let s = spec();
            let req = serde_json::to_vec(&example(&s)).unwrap();
            let child = ke::prepare(&k, &ke::SlotMode::Pool(s.imports.clone()), &[], 30).unwrap();
            let closure = hex::encode(Sha256::digest(b"Init\nMathlib.Data.Nat.Prime.Basic\n"));
            let mut role = Resident {
                kernel: k.name.clone(),
                binary: "/bin/sh".into(),
                closure: Some(closure.clone()),
                settings: None,
                ready: Some((s, child)),
            };
            let mut h = header("kernel", &["/bin/sh"], &[("request", &req, false)]);
            h.kernel = Some(k.name.clone());
            h.closure = Some(closure.clone());
            h.env.clear();
            let bytes = request(&h, &[&req]);
            let (exit, answer, log) = serve_loaded(&mut role, Some(&closure), &bytes);
            assert_eq!(exit, expected, "{log}");
            assert!(role.admit(&h).is_err());
            let answer = answer.unwrap();
            if status == 1 {
                assert!(answer.result.fault.is_some());
                continue;
            }
            let mut out: ke::Outcome = serde_json::from_slice(&answer.outputs[0].1).unwrap();
            out.cpu_ms = 30_000;
            let late = Resident::answer(out, 30, 120).unwrap();
            assert!(late.result.timed_out);
            assert_eq!(late.result.exit_status(), 124);
        }
    }
}
