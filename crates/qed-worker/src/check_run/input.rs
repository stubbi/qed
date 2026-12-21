//! The one-shot path for a library-only delta. The reader supplies the canonical bytes and
//! ordered library imports. Only a mounted, qualified profile can supply the commands.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, ensure};
use qed_core::attestation::EnvironmentRecord;
use qed_core::export_check::{KERNEL_CPU_SECS, Request, STEP_LIMIT_SECS};
use qed_core::library_basis::{Basis, basis};
use qed_core::library_replay::{image_sha256, is_sha256};
use qed_core::listing::{CountedKernel, KernelCheck, enough};
use qed_verify::env::{Environment, KernelSpec};
use qed_verify::kernel_export as ke;

use super::LIBRARY_ROLE;
use super::seams::Read;
use super::steps::{ExportInput, OneShot};

/// The worker mounts this directory from the same verifier image as the kernel pods (ADR 0007).
pub(super) const PROFILES: &str = "/opt/qed/environments";

/// The image build measures its own binary and the release smoke test verifies this exact file.
/// The worker's executable and its local copy of qed-verify can both differ from the pod's.
pub(super) fn verifier_sha256(profiles: &Path) -> Option<String> {
    let line = std::fs::read_to_string(profiles.join("qed-verify.sha256")).ok()?;
    let hash = line.strip_suffix("  /usr/local/bin/qed-verify\n")?;
    is_sha256(hash).then(|| hash.to_owned())
}

/// Only fully checked profiles can supply counted binaries or kernel commands.
#[derive(Default)]
pub(super) struct Mounted(BTreeMap<String, Profile>);

struct Profile {
    core: PathBuf,
    image: String,
    kernels: Vec<KernelSpec>,
}

impl Mounted {
    pub fn register(
        &mut self,
        env: &Environment,
        record: &EnvironmentRecord,
        verify_image: &str,
        profiles: &Path,
    ) -> anyhow::Result<Vec<(String, String)>> {
        let profile = Profile::load(env, record, verify_image, profiles)?;
        let counted = super::counted_binaries(&profile.kernels, record);
        self.0.insert(env.id.clone(), profile);
        Ok(counted)
    }
}

impl Profile {
    fn load(
        env: &Environment,
        record: &EnvironmentRecord,
        verify_image: &str,
        profiles: &Path,
    ) -> anyhow::Result<Self> {
        let image = env
            .images
            .get(LIBRARY_ROLE)
            .context("no mounted library image")?;
        ensure!(
            basis(&env.id, image) == Basis::Given,
            "unqualified library image for {}",
            env.id
        );
        ensure!(
            is_sha256(&record.verifier_sha256)
                && image_sha256(verify_image).is_some()
                && env.images.get("verify").is_some_and(|s| s == verify_image),
            "verifier image differs from the kernel pod's"
        );
        let version = env
            .toolchain
            .strip_prefix("leanprover/lean4:v")
            .context("unknown Lean toolchain")?;
        ensure!(
            version
                .split('.')
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())),
            "unexpected core toolchain version"
        );
        let core = profiles.join(format!("env-v{version}-core.json"));
        let admitted = Environment::read(&core)?;
        ensure!(
            admitted.toolchain == env.toolchain
                && admitted.packages.is_empty()
                && admitted.toolchain_dir == env.toolchain_dir
                && admitted.reference == env.reference
                && admitted.library_profile()?.1 == env.kernels,
            "mounted profile differs from the verifier's core"
        );
        let kernels = super::steps::counted(&env.kernels);
        counted_profile(&kernels, record)?;
        Ok(Self {
            core,
            image: image.clone(),
            kernels,
        })
    }

    async fn shot(
        &self,
        kernel: &KernelSpec,
        request: &Request,
        read: &Read,
        cpu: Duration,
    ) -> anyhow::Result<OneShot> {
        ensure!(self.kernels.contains(kernel), "unexpected counted kernel");
        ensure!(
            read.image == self.image && basis(&request.environment, &self.image) == Basis::Given,
            "library image changed after resolution"
        );
        ensure!(
            is_sha256(&read.name_table_sha256),
            "invalid name table SHA-256"
        );
        ensure!(
            matches!(cpu.as_secs(), KERNEL_CPU_SECS | STEP_LIMIT_SECS) && cpu.subsec_nanos() == 0,
            "unexpected kernel CPU limit"
        );
        ensure!(
            super::imports::matches(request, read),
            "registry inputs differ from owner-resolved closure"
        );
        ensure!(
            read.library_modules.len() <= qed_verify::delta::MAX_IMPORTS,
            "too many library imports"
        );
        let digest = image_sha256(&self.image).context("invalid library digest")?;
        let pool = ke::Pool {
            environment: request.environment.clone(),
            image_digest: format!("sha256:{digest}"),
            name_table_sha256: read.name_table_sha256.clone(),
        };
        let stdin = encode(read, pool.clone()).await?;
        let command = ke::CheckCommand {
            env: self.core.clone(),
            library_id: Some(pool.environment.clone()),
            kernel: kernel.name.clone(),
            request: "/dev/stdin".into(),
            image_digest: pool.image_digest,
            name_table_sha256: pool.name_table_sha256,
            cpu_seconds: cpu.as_secs(),
        };
        Ok(OneShot {
            argv: command.argv(),
            env: vec![(ke::SWITCH.into(), pool.environment)],
            stdin,
        })
    }
}

/// A missing binary, an unidentifiable parser or two commands sharing one implementation
/// cannot supply independent evidence (ADR 0056, decision 5).
fn counted_profile(kernels: &[KernelSpec], record: &EnvironmentRecord) -> anyhow::Result<()> {
    let mut identities = Vec::new();
    let mut checks = BTreeMap::new();
    let mut parsers = BTreeSet::new();
    let mut binaries = BTreeSet::new();
    for k in kernels {
        let input = ke::command_of(k)?;
        let binary = record
            .tools
            .iter()
            .find(|t| t.name == k.name)
            .context("missing export binary")?;
        ensure!(
            is_sha256(&binary.sha256)
                && binaries.insert(&binary.sha256)
                && is_sha256(&input.parser.sha256)
                && parsers.insert(&input.parser.sha256)
                && !input.parser.source.is_empty()
                && !input.parser.path.is_empty()
                && checks
                    .insert(k.name.clone(), KernelCheck::Accepted)
                    .is_none(),
            "missing or repeated export binary, parser or kernel name: {}",
            k.name
        );
        identities.push(CountedKernel {
            name: k.name.clone(),
            family: k.family.clone().unwrap_or_else(|| k.name.clone()),
            own: k.own,
            parser: Some(input.parser.id()),
            standard_axioms_only: k.standard_axioms_only,
        });
    }
    ensure!(
        enough(&checks, &identities),
        "the profile needs the toolchain's own kernel and an independent checker"
    );
    Ok(())
}

/// Keep the file read, hashing and encoding of up to 16 MiB off the lease-renewal runtime.
pub(super) async fn encode(read: &Read, pool: ke::Pool) -> anyhow::Result<Vec<u8>> {
    if let Some(resolved) = &read.resolved {
        ensure!(
            resolved.pool == pool && resolved.digest == read.canonical_sha256,
            "bound request differs"
        );
        return Ok(resolved.wire.clone());
    }
    let template = template(read, &pool);
    let path = read.canonical.clone();
    let len = read.canonical_bytes;
    tokio::task::spawn_blocking(move || {
        let request = fill(template, path, len)?;
        request.kernel_input(&pool)?;
        Ok(serde_json::to_vec(&request)?)
    })
    .await?
}

pub(super) fn template(read: &Read, pool: &ke::Pool) -> ke::KernelRequest {
    ke::KernelRequest {
        schema: ke::REQUEST_SCHEMA.into(),
        environment: pool.environment.clone(),
        library: ke::Library {
            image_digest: pool.image_digest.clone(),
            name_table_sha256: pool.name_table_sha256.clone(),
        },
        export: ke::CanonicalExport {
            form: read.form.clone(),
            sha256: read.canonical_sha256.clone(),
            lines: Vec::new(),
        },
        imports: read
            .library_modules
            .iter()
            .map(|name| ke::Import {
                module: name.clone(),
                registry: None,
            })
            .collect(),
        registry_modules: Vec::new(),
    }
}

pub(super) fn fill(
    mut request: ke::KernelRequest,
    path: PathBuf,
    len: u64,
) -> anyhow::Result<ke::KernelRequest> {
    ensure!(
        len <= ke::MAX_EXPORT_BYTES as u64,
        "canonical export too long"
    );
    let mut bytes = String::new();
    std::fs::File::open(path)?
        .take(len + 1)
        .read_to_string(&mut bytes)?;
    ensure!(
        bytes.len() as u64 == len
            && bytes.ends_with('\n')
            && !bytes.contains('\r')
            && !bytes.starts_with('\n')
            && !bytes.contains("\n\n"),
        "canonical export changed length or line endings"
    );
    request.export.lines = bytes.split_terminator('\n').map(str::to_owned).collect();
    drop(bytes);
    Ok(request)
}

#[async_trait::async_trait]
impl ExportInput for Mounted {
    async fn one_shot(
        &self,
        kernel: &KernelSpec,
        request: &Request,
        read: &Read,
        cpu: Duration,
    ) -> Result<OneShot, String> {
        let profile = self
            .0
            .get(&request.environment)
            .ok_or_else(|| "no mounted export profile on this worker".to_owned())?;
        profile
            .shot(kernel, request, read, cpu)
            .await
            .map_err(|e| format!("{e:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_run::{
        environment_record,
        tests::{read_of, request_in},
    };
    use qed_core::export_check::{Subject, Target};
    use qed_core::library_basis::GIVEN;
    use std::fs;

    fn fixture(root: &Path) -> anyhow::Result<(Profile, EnvironmentRecord)> {
        let pin = &GIVEN[0];
        let mut core: Environment = serde_json::from_str(include_str!(
            "../../../../deploy/verify/environments/env-v4.33.1-core.json"
        ))?;
        for k in core.kernels.iter_mut().filter(|k| k.counts) {
            let bin = root.join(format!("{}-export", k.name));
            fs::write(&bin, k.name.as_bytes())?;
            k.export_input.as_mut().unwrap().argv[0] = bin.display().to_string();
        }
        fs::write(
            root.join("env-v4.33.1-core.json"),
            serde_json::to_vec(&core)?,
        )?;
        let verify = format!("ghcr.io/stubbi/qed-verify@sha256:{}", "a".repeat(64));
        let mut mounted = core.clone();
        mounted.id = pin.environment.into();
        (mounted.kernel_profile, mounted.kernels) = core.library_profile()?;
        mounted.images.insert(
            LIBRARY_ROLE.into(),
            format!("ghcr.io/stubbi/qed-env@sha256:{}", pin.image_sha256),
        );
        mounted.images.insert("verify".into(), verify.clone());
        let verifier = qed_core::sha256_hex(b"pod verifier");
        fs::write(
            root.join("qed-verify.sha256"),
            format!("{verifier}  /usr/local/bin/qed-verify\n"),
        )?;
        let record = environment_record(&mounted, "hash", root);
        assert_eq!(record.verifier_sha256, verifier);
        let mut profiles = Mounted::default();
        let mut bad = record.clone();
        bad.tools[1].sha256 = bad.tools[0].sha256.clone();
        assert!(profiles.register(&mounted, &bad, &verify, root).is_err());
        assert!(profiles.0.is_empty());
        let counted = profiles.register(&mounted, &record, &verify, root)?;
        assert_eq!(counted.len(), 2);
        Ok((profiles.0.remove(&mounted.id).unwrap(), record))
    }

    #[test]
    fn only_a_single_checksum_for_the_pod_executable_names_the_verifier() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        assert_eq!(verifier_sha256(root), None);
        let hash = qed_core::sha256_hex(b"verifier");
        let line = format!("{hash}  /usr/local/bin/qed-verify\n");
        for bad in [
            line.replace("verify", "worker"),
            line.replace(&hash, "bad"),
            line.repeat(2),
            line.replace(&hash, &hash.to_uppercase()),
        ] {
            fs::write(root.join("qed-verify.sha256"), bad)?;
            assert_eq!(verifier_sha256(root), None);
        }
        fs::write(root.join("qed-verify.sha256"), line)?;
        assert_eq!(verifier_sha256(root), Some(hash));
        Ok(())
    }

    #[tokio::test]
    async fn both_counted_commands_consume_the_readers_exact_export() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (profile, record) = fixture(tmp.path())?;
        let req = request_in(&record.id);
        let mut read = read_of(tmp.path());
        read.image = profile.image.clone();
        read.library_modules = vec!["Init".into(), "FormalConjectures.ErdosProblems.«1»".into()];
        let text = "{\"meta\":1}\n{\"claim\":\"private bytes\"}\n";
        fs::write(&read.canonical, text)?;
        read.canonical_bytes = text.len() as u64;
        read.canonical_sha256 = qed_core::sha256_hex(text.as_bytes());
        assert_eq!(profile.kernels.len(), 2);
        for kernel in &profile.kernels {
            let shot = profile
                .shot(kernel, &req, &read, Duration::from_secs(30))
                .await?;
            let outputs = crate::check_run::steps::outputs(kernel);
            assert_eq!(outputs["parser"], ke::command_of(kernel)?.parser.id());
            assert_eq!(outputs["own"], kernel.own);
            assert_eq!(outputs["family"], kernel.family.as_ref().unwrap().as_str());
            let wire: ke::KernelRequest = serde_json::from_slice(&shot.stdin)?;
            let pool = ke::Pool {
                environment: req.environment.clone(),
                image_digest: format!("sha256:{}", GIVEN[0].image_sha256),
                name_table_sha256: read.name_table_sha256.clone(),
            };
            let input = wire.kernel_input(&pool)?;
            assert_eq!(input.library_imports, read.library_modules);
            assert!(input.bytes.ends_with(text.as_bytes()));
            assert!(wire.registry_modules.is_empty());
            assert!(!shot.argv.join(" ").contains("private bytes"));
            assert!(shot.argv.contains(&kernel.name));
            assert!(shot.argv.contains(&pool.image_digest));
            assert!(shot.argv.contains(&pool.name_table_sha256));
            assert_eq!(shot.env, [(ke::SWITCH.into(), req.environment.clone())]);
            let tool = record.tools.iter().find(|t| t.name == kernel.name).unwrap();
            assert_eq!(tool.sha256, qed_core::sha256_hex(kernel.name.as_bytes()));
        }
        // A second name for the same parser or binary must not count twice.
        let mut kernels = profile.kernels.clone();
        let same = kernels[0]
            .export_input
            .as_ref()
            .unwrap()
            .parser
            .sha256
            .clone();
        kernels[1].export_input.as_mut().unwrap().parser.sha256 = same;
        assert!(counted_profile(&kernels, &record).is_err());
        let mut same_record = record.clone();
        same_record.tools[1].sha256 = same_record.tools[0].sha256.clone();
        assert!(counted_profile(&profile.kernels, &same_record).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn no_registry_dependency_or_unbound_byte_reaches_a_pod() -> anyhow::Result<()> {
        let tmp = tempfile::tempdir()?;
        let (profile, record) = fixture(tmp.path())?;
        let mut req = request_in(&record.id);
        let mut read = read_of(tmp.path());
        read.image = profile.image.clone();
        read.library_modules = vec!["Init".into()];
        let shot = async |req: &Request, read: &Read| {
            profile
                .shot(&profile.kernels[0], req, read, Duration::from_secs(30))
                .await
        };
        assert!(shot(&req, &read).await.is_ok());
        req.imports.push(qed_core::export_check::Import {
            module: "Private".into(),
            hash: "a".repeat(64),
        });
        assert!(shot(&req, &read).await.is_err());
        req.imports.clear();
        read.image.push('x');
        assert!(shot(&req, &read).await.is_err());
        read.image = profile.image.clone();
        read.canonical_sha256 = "b".repeat(64);
        assert!(shot(&req, &read).await.is_err());
        let bytes = b"not terminated";
        read.canonical_sha256 = qed_core::sha256_hex(bytes);
        read.canonical_bytes = bytes.len() as u64;
        fs::write(&read.canonical, bytes)?;
        assert!(shot(&req, &read).await.is_err());
        req.subject = Subject::Pair {
            target: Target::Statement {
                entry_sha256: "d".repeat(64),
            },
            expected: vec![],
            style: "theorem".into(),
        };
        assert!(
            shot(&req, &read)
                .await
                .unwrap_err()
                .to_string()
                .contains("registry")
        );
        Ok(())
    }
}
