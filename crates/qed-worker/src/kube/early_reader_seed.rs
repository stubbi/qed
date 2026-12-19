//! Optional predictions for the exact advisory reader trial. Ordinary preparation remains authoritative.

use std::collections::BTreeMap;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use qed_verify::env::{Environment, KernelInput};
use qed_verify::export::STANDARD_AXIOMS;
use qed_verify::spec::{PairSpec, PairStyle, SUBMISSION};
use qed_verify::transfer::{self, Item};
use serde_json::json;
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Seed {
    files: BTreeMap<String, Vec<u8>>,
}

fn under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|suffix| suffix.starts_with('/'))
}

impl Seed {
    /// Predict the existing pipeline's config bytes for an unrestricted Statement pair.
    /// Any actual restriction or skipped reader is handled by the later ordinary mount checks.
    pub(crate) fn for_pair(work: &Path, env: &Environment, pair: &PairSpec) -> Option<Self> {
        if pair.style != PairStyle::Statement
            || pair.solution.module != SUBMISSION
            || !env.comparator.as_ref().is_some_and(|cmp| !cmp.counts)
        {
            return None;
        }
        let mut files = BTreeMap::new();
        for k in env
            .kernels
            .iter()
            .filter(|k| k.input == KernelInput::Export)
        {
            if k.counts {
                return None;
            }
            if !k.argv.iter().any(|a| a.contains("{config}")) {
                continue;
            }
            // The known profile has one plain config argument and simple kernel names.
            if !k.argv.iter().any(|a| a == "{config}")
                || k.name.is_empty()
                || k.name.len() > 80
                || !k
                    .name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                || files.len() >= 8
            {
                return None;
            }
            let path = format!("scratch/{}.json", k.name);
            transfer::check_rel(&path).ok()?;
            let bytes = json!({"use_stdin": false, "export_file_path": work.join("exports/solution.ndjson"),
                "permitted_axioms": STANDARD_AXIOMS, "unpermitted_axiom_hard_error": false,
                "num_threads": 2, "nat_extension": true, "string_extension": true}).to_string().into_bytes();
            if files.insert(path, bytes).is_some() {
                return None;
            }
        }
        if files.is_empty() {
            return None;
        }
        files.insert(
            "comparator/comparator.json".into(),
            serde_json::to_vec_pretty(&json!({
            "challenge_module": pair.target_module, "solution_module": SUBMISSION,
            "theorem_names": [pair.target], "definition_names": [],
            "permitted_axioms": ["propext", "Quot.sound", "Classical.choice"]}))
            .ok()?,
        );
        if files.values().map(Vec::len).sum::<usize>() > 16 << 10 {
            return None;
        }
        Some(Self { files })
    }

    /// Only the untouched reader roots and known parent directory metadata are eligible.
    /// Compare with both logical disk and tracked volume before constructing the private overlay.
    pub(super) fn additions(
        &self,
        work: &Path,
        volume: &BTreeMap<String, Item>,
    ) -> Option<BTreeMap<String, Item>> {
        if !std::fs::symlink_metadata(work.join("scratch")).is_ok_and(|m| m.is_dir())
            || !std::fs::read_dir(work.join("scratch")).is_ok_and(|mut d| d.next().is_none())
            || !std::fs::symlink_metadata(work.join("comparator"))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            || !std::fs::symlink_metadata(work.join("exports")).is_ok_and(|m| m.is_dir())
            || volume
                .keys()
                .any(|p| under(p, "scratch") || under(p, "comparator"))
            || volume.get("exports").is_some_and(|v| v != &Item::Dir)
        {
            return None;
        }
        let mut items = BTreeMap::from([
            ("scratch".into(), Item::Dir),
            ("comparator".into(), Item::Dir),
            ("comparator/tmp".into(), Item::Dir),
        ]);
        if !volume.contains_key("exports") {
            items.insert("exports".into(), Item::Dir);
        }
        for (path, bytes) in &self.files {
            items.insert(
                path.clone(),
                Item::File {
                    size: bytes.len() as u64,
                    executable: false,
                    sha256: hex::encode(Sha256::digest(bytes)),
                },
            );
        }
        Some(items)
    }
}

/// Private input tree for one existing archive. Never writes a prediction to the logical run.
/// Regular original files are linked, then the ordinary archive writer checks their exact bytes.
pub(super) struct Overlay {
    directory: tempfile::TempDir,
    pub(super) items: BTreeMap<String, Item>,
}

fn original_path(path: &str) -> bool {
    transfer::check_rel(path).is_ok()
        && [
            "sealed/challenge",
            "in/solution",
            "build/solution",
            "exports/describe-challenge",
        ]
        .iter()
        .any(|root| under(path, root))
}

/// Never follow an ancestor link while putting an ordinary file in the private archive input tree.
fn regular(work: &Path, path: &str) -> anyhow::Result<std::fs::Metadata> {
    anyhow::ensure!(
        std::fs::symlink_metadata(work)?.is_dir(),
        "run root is not a directory"
    );
    let mut current = work.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        current.push(part);
        let md = std::fs::symlink_metadata(&current)?;
        if parts.peek().is_none() {
            anyhow::ensure!(md.is_file(), "archive source is not a regular file");
            return Ok(md);
        }
        anyhow::ensure!(md.is_dir(), "archive source parent is not a directory");
    }
    anyhow::bail!("archive source is empty")
}

impl Overlay {
    pub(super) fn new(
        work: &Path,
        staging: &Path,
        ordinary: &BTreeMap<String, Item>,
        removed: &[String],
        seed: &Seed,
        additions: &BTreeMap<String, Item>,
    ) -> Option<Self> {
        Self::try_new(work, staging, ordinary, removed, seed, additions).ok()
    }

    fn try_new(
        work: &Path,
        staging: &Path,
        ordinary: &BTreeMap<String, Item>,
        removed: &[String],
        seed: &Seed,
        additions: &BTreeMap<String, Item>,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            ordinary.keys().chain(removed).all(|p| original_path(p)),
            "unexpected initial archive path"
        );
        let directory = tempfile::Builder::new()
            .prefix("reader-seed-")
            .tempdir_in(staging)?;
        let mut items = ordinary.clone();
        for (path, item) in ordinary {
            let destination = directory.path().join(path);
            match item {
                Item::Dir => std::fs::create_dir_all(destination)?,
                Item::File { .. } => {
                    regular(work, path)?;
                    let parent = destination
                        .parent()
                        .ok_or_else(|| anyhow::anyhow!("missing archive parent"))?;
                    std::fs::create_dir_all(parent)?;
                    std::fs::hard_link(work.join(path), destination)?;
                }
                _ => anyhow::bail!("optional seed requires ordinary regular input trees"),
            }
        }
        for (path, item) in additions {
            transfer::check_rel(path)?;
            let allowed = match item {
                Item::Dir => {
                    ["scratch", "comparator", "comparator/tmp", "exports"].contains(&path.as_str())
                }
                Item::File { .. } => {
                    path == "comparator/comparator.json"
                        || path
                            .strip_prefix("scratch/")
                            .is_some_and(|p| p.ends_with(".json") && !p.contains('/'))
                }
                _ => false,
            };
            anyhow::ensure!(
                allowed && !items.contains_key(path),
                "unexpected seed archive path"
            );
            let destination = directory.path().join(path);
            match item {
                Item::Dir => std::fs::create_dir_all(destination)?,
                Item::File { .. } => {
                    let bytes = seed
                        .files
                        .get(path)
                        .ok_or_else(|| anyhow::anyhow!("unknown seed file"))?;
                    let parent = destination
                        .parent()
                        .ok_or_else(|| anyhow::anyhow!("missing seed parent"))?;
                    std::fs::create_dir_all(parent)?;
                    use std::io::Write;
                    std::fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(destination)?
                        .write_all(bytes)?;
                }
                _ => anyhow::bail!("invalid seed entry"),
            }
            items.insert(path.clone(), item.clone());
        }
        Ok(Self { directory, items })
    }

    pub(super) fn root(&self) -> &Path {
        self.directory.path()
    }

    /// A replaced original path must not be hidden by a retained hard link. In-place changes are
    /// caught by the ordinary archive writer's byte check. Check identity again before upload.
    pub(super) fn check_sources(
        &self,
        work: &Path,
        ordinary: &BTreeMap<String, Item>,
    ) -> anyhow::Result<()> {
        for (path, item) in ordinary {
            if matches!(item, Item::File { .. }) {
                let original = regular(work, path)?;
                let linked = regular(self.root(), path)?;
                anyhow::ensure!(
                    original.dev() == linked.dev() && original.ino() == linked.ino(),
                    "initial archive source was replaced"
                );
            }
        }
        Ok(())
    }

    /// Remove the private overlay before any upload. A cleanup failure is an infrastructure fault.
    pub(super) fn finish(
        self,
        work: &Path,
        ordinary: &BTreeMap<String, Item>,
    ) -> anyhow::Result<BTreeMap<String, Item>> {
        self.check_sources(work, ordinary)?;
        let Self { directory, items } = self;
        directory.close()?;
        Ok(items)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn prediction_matches_the_actual_pair_pipeline_config_bytes() {
        use qed_core::{blob::LocalBlobStore, run::RunResult};
        use qed_verify::env::{ComparatorSpec, KernelSpec, Reference};
        use qed_verify::local::{Command, Outcome};
        use qed_verify::pipeline::{Context, Executor, NoObserver, run_pair};
        use qed_verify::spec::SourceFile;
        use std::path::PathBuf;
        use tokio::sync::mpsc::Sender;

        // An ordinary identity theorem, as the verifier's graph fixture exports it.
        fn identity(name: &str) -> String {
            let decl = r#"{"thm":{"name":3,"levelParams":[],"type":4,"value":6,"all":[3]}}"#;
            format!(
                r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"h"}}}}
{{"in":3,"str":{{"pre":0,"str":"{name}"}}}}
{{"ie":0,"sort":0}}
{{"ie":1,"bvar":0}}
{{"ie":2,"bvar":1}}
{{"ie":3,"forallE":{{"name":2,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":4,"forallE":{{"name":1,"type":0,"body":3,"binderInfo":"default"}}}}
{{"ie":5,"lam":{{"name":2,"type":1,"body":1,"binderInfo":"default"}}}}
{{"ie":6,"lam":{{"name":1,"type":0,"body":5,"binderInfo":"default"}}}}
{decl}
"#
            )
        }
        struct Fake;
        #[async_trait::async_trait]
        impl Executor for Fake {
            async fn run(&self, cmd: Command, _: Sender<Vec<u8>>) -> anyhow::Result<Outcome> {
                if let Some(i) = cmd.argv.iter().position(|a| a == "-o") {
                    std::fs::write(&cmd.argv[i + 1], b"compiled")?;
                }
                if let Some(path) = cmd.stdout_to {
                    std::fs::write(
                        &path,
                        identity(if path.ends_with("challenge.ndjson") {
                            "T"
                        } else {
                            "S"
                        }),
                    )?;
                }
                Ok(Outcome {
                    exit_code: Some(0),
                    ..Default::default()
                })
            }
            fn sandbox(&self) -> String {
                "test".into()
            }
            fn image(&self) -> String {
                "test".into()
            }
            fn host(&self) -> String {
                "test".into()
            }
        }
        let temp = tempfile::tempdir().unwrap();
        let toolchain_dir = temp.path().join("lean");
        std::fs::create_dir_all(toolchain_dir.join("lib/lean")).unwrap();
        let kernel = |name: &str, input: KernelInput, arg: &str, counts: bool| KernelSpec {
            name: name.into(),
            input,
            argv: vec![format!("/opt/test/{name}"), arg.into()],
            shared_module_imports: false,
            from: "test".into(),
            version: "1".into(),
            counts,
            note: String::new(),
            toolchain_dir: None,
            standard_axioms_only: false,
            family: None,
            own: false,
            export_input: None,
        };
        let env = Environment {
            id: "seed-fixture".into(),
            toolchain: "leanprover/lean4:v4.33.1".into(),
            toolchain_dir: toolchain_dir.clone(),
            lean_path: vec![],
            read_only: vec![],
            packages: Default::default(),
            packages_dir: None,
            roots: vec![],
            exporter: PathBuf::from("/opt/test/qed-export"),
            module_check: Some(PathBuf::from("/opt/test/qed-modcheck")),
            module_check_parts: false,
            reference: temp.path().join("reference.json"),
            kernel_profile: "test".into(),
            kernels: vec![
                kernel("module-a", KernelInput::Module, "{module}", true),
                kernel("nanoda-4.36", KernelInput::Export, "{config}", false),
            ],
            comparator: Some(ComparatorSpec {
                lake: PathBuf::from("/opt/test/lake"),
                toolchain_dir,
                from: "test".into(),
                counts: false,
                note: String::new(),
            }),
            images: Default::default(),
            step_timeout_secs: 60,
        };
        let pair = PairSpec {
            source: "seed-fixture".into(),
            external_id: "pair".into(),
            origin: None,
            challenge: vec![SourceFile {
                module: "QedStatement".into(),
                path: "Statement.lean".into(),
                text: "theorem T : ∀ (x : Prop), x → x := fun _ h => h\n".into(),
            }],
            solution: SourceFile {
                module: SUBMISSION.into(),
                path: "Proof.lean".into(),
                text: "import QedStatement\ntheorem S : ∀ (x : Prop), x → x := fun _ h => h\n"
                    .into(),
            },
            target: "T".into(),
            target_module: "QedStatement".into(),
            candidates: vec!["S".into()],
            style: PairStyle::Statement,
            theorem_names: vec![],
        };
        let work = temp.path().join("work");
        std::fs::create_dir(&work).unwrap();
        let prediction = Seed::for_pair(&work, &env, &pair).unwrap();
        assert!(!work.join("scratch").exists() && !work.join("comparator").exists());
        let reference = Reference {
            toolchain: env.toolchain.clone(),
            lean_githash: String::new(),
            export_sha256: String::new(),
            constants: Default::default(),
        };
        let blobs = LocalBlobStore::new(temp.path().join("blobs"));
        let ctx = Context {
            env: &env,
            reference: &reference,
            reference_sha256: String::new(),
            executor: &Fake,
            blobs: &blobs,
            observer: &NoObserver,
            work: work.clone(),
            run_id: "seed-fixture".into(),
            runner: "qed".into(),
            operated_by: "qed".into(),
            keep_exports_up_to: 0,
            limits: Default::default(),
            allow_shared_module_replay: false,
            replay_memory_canary: false,
            stage_codec_canary: false,
            comparator_derive_canary: true,
            warm_placement_canary: false,
            pair_readers_prestage_canary: true,
            library_replay: None,
            analyzer: &qed_verify::pipeline::IN_PROCESS,
            modules: None,
        };
        let result = run_pair(&ctx, &pair).await.unwrap();
        assert_eq!(result.attestation.claim.result, RunResult::Pass);
        assert_eq!(prediction.files.len(), 2);
        for (path, expected) in prediction.files {
            assert_eq!(std::fs::read(work.join(&path)).unwrap(), expected, "{path}");
        }
    }

    #[test]
    fn overlay_keeps_predictions_outside_the_workdir_and_normal_diff_repairs_them() {
        let temp = tempfile::tempdir().unwrap();
        let work = temp.path().join("work");
        let staging = temp.path().join("staging");
        for path in [
            "sealed/challenge",
            "in/solution",
            "exports/describe-challenge",
            "build/solution",
            "scratch",
        ] {
            std::fs::create_dir_all(work.join(path)).unwrap();
        }
        std::fs::create_dir(&staging).unwrap();
        std::fs::write(work.join("sealed/challenge/Statement.olean"), b"compiled").unwrap();
        let paths = vec![
            "sealed/challenge".into(),
            "in/solution".into(),
            "exports/describe-challenge".into(),
            "build/solution".into(),
        ];
        let ordinary = transfer::scan(&work, &paths).unwrap();
        let predicted = json!({"export_file_path": work.join("exports/solution.ndjson")})
            .to_string()
            .into_bytes();
        let seed = Seed {
            files: BTreeMap::from([
                ("scratch/kernel.json".into(), predicted.clone()),
                (
                    "scratch/skipped.json".into(),
                    b"predicted skipped config".to_vec(),
                ),
                (
                    "comparator/comparator.json".into(),
                    b"predicted comparator".to_vec(),
                ),
            ]),
        };
        let additions = seed.additions(&work, &BTreeMap::new()).unwrap();
        let overlay = Overlay::new(&work, &staging, &ordinary, &[], &seed, &additions).unwrap();
        assert!(!work.join("scratch/kernel.json").exists());
        assert!(!work.join("comparator").exists());
        let mut bytes = Vec::new();
        transfer::write_archive(
            overlay.root(),
            &overlay.items,
            &[],
            &transfer::Limits::default(),
            &mut bytes,
        )
        .unwrap();
        overlay.check_sources(&work, &ordinary).unwrap();
        let volume = temp.path().join("volume");
        std::fs::create_dir(&volume).unwrap();
        let known = transfer::read_archive(
            &mut std::io::Cursor::new(bytes),
            &volume,
            None,
            &transfer::Limits::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(volume.join("scratch/kernel.json")).unwrap(),
            predicted
        );
        assert_eq!(
            std::fs::read(volume.join("sealed/challenge/Statement.olean")).unwrap(),
            b"compiled"
        );
        let actual_config = json!({"export_file_path": work.join("scratch/restricted.ndjson")})
            .to_string()
            .into_bytes();
        std::fs::write(work.join("scratch/kernel.json"), &actual_config).unwrap();
        std::fs::write(
            work.join("scratch/restricted.ndjson"),
            b"ordinary filtered export",
        )
        .unwrap();
        std::fs::create_dir_all(work.join("comparator/tmp")).unwrap();
        std::fs::write(
            work.join("comparator/comparator.json"),
            b"predicted comparator",
        )
        .unwrap();
        let reader_paths = vec!["scratch".into(), "comparator".into()];
        let actual = transfer::scan(&work, &reader_paths).unwrap();
        let (send, removed) = transfer::diff(&actual, &known, &reader_paths);
        assert_eq!(
            send.keys().map(String::as_str).collect::<Vec<_>>(),
            ["scratch/kernel.json", "scratch/restricted.ndjson"]
        );
        assert_eq!(removed, ["scratch/skipped.json"]);
        let mut repair = Vec::new();
        transfer::write_archive(
            &work,
            &send,
            &removed,
            &transfer::Limits::default(),
            &mut repair,
        )
        .unwrap();
        transfer::read_archive(
            &mut std::io::Cursor::new(repair),
            &volume,
            None,
            &transfer::Limits::default(),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(volume.join("scratch/kernel.json")).unwrap(),
            actual_config
        );
        assert_eq!(
            std::fs::read(volume.join("scratch/restricted.ndjson")).unwrap(),
            b"ordinary filtered export"
        );
        assert!(!volume.join("scratch/skipped.json").exists());
        assert!(seed.additions(&work, &known).is_none());
        // A replaced original path cannot be silently hidden by the private overlay link.
        std::fs::remove_file(work.join("sealed/challenge/Statement.olean")).unwrap();
        std::fs::write(
            work.join("sealed/challenge/Statement.olean"),
            b"new ordinary compiled file",
        )
        .unwrap();
        assert!(overlay.check_sources(&work, &ordinary).is_err());
    }
}
