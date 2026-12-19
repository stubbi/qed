//! Exercise real transfer archives and collectors with the ordinary project's build and export
//! mount shapes. The fixture replaces only the Lean processes; no OS sandbox is needed.

use super::*;

const SOURCE: &str = "fetch-tmp/src";
const BUILD: &str = "fetch-tmp/src/.lake";
const DESCRIBED: &str = "exports/describe";

fn step(vol: &Path, pod: &Value) -> (i32, String) {
    let container = &pod["containers"][0];
    let mounts: BTreeMap<&str, bool> = container["volumeMounts"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["name"] == "run")
        .map(|m| {
            (
                m["subPath"].as_str().unwrap(),
                m["readOnly"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        std::fs::read(vol.join(SOURCE).join("Fixture.lean")).unwrap(),
        b"theorem t : True := True.intro\n"
    );
    if mounts == BTreeMap::from([(SOURCE, true), (BUILD, false)]) {
        std::fs::write(vol.join(BUILD).join("Fixture.olean"), b"compiled").unwrap();
    } else {
        let output = mounts
            .keys()
            .find(|m| m.starts_with(".qed/steps/"))
            .unwrap();
        assert_eq!(
            mounts,
            BTreeMap::from([(SOURCE, true), (DESCRIBED, false), (*output, false)])
        );
        assert_eq!(
            std::fs::read(vol.join(BUILD).join("Fixture.olean")).unwrap(),
            b"compiled"
        );
        std::fs::write(vol.join(DESCRIBED).join("project.jsonl"), b"description").unwrap();
        std::fs::create_dir_all(vol.join(output)).unwrap();
        std::fs::write(vol.join(output).join("stdout"), b"export").unwrap();
    }
    (0, String::new())
}

struct Fixture {
    _root: tempfile::TempDir,
    work: PathBuf,
    staging: Arc<MemoryStaging>,
    cluster: Arc<FakeCluster>,
    exec: KubeExecutor,
}

impl Fixture {
    fn new(codec: Codec) -> Self {
        let root = tempfile::Builder::new()
            .prefix("qed-project-copy-")
            .tempdir_in("/var/tmp")
            .unwrap();
        let work = root.path().join("work");
        let staging = Arc::new(MemoryStaging::default());
        let cluster = Arc::new(FakeCluster {
            volumes: root.path().join("volumes"),
            staging: staging.clone(),
            jobs: Mutex::new(vec![]),
            read_only: vec![],
            runsc: None,
            step_fixture: Some(step),
            deleted: Mutex::new(vec![]),
            simulate: None,
            after_batch: None,
            ends_128: Mutex::default(),
            kept: Mutex::default(),
            held: tokio::sync::watch::channel(vec![]).0,
            no_room_above: Mutex::default(),
            remove_takes: Mutex::default(),
        });
        let mut settings = spec::test_settings(&work);
        settings.stage_codec = codec;
        let exec = KubeExecutor::with(cluster.clone(), staging.clone(), settings).unwrap();
        Self {
            _root: root,
            work,
            staging,
            cluster,
            exec,
        }
    }

    fn prepare(&self, id: &str) -> PathBuf {
        let dir = self.work.join(format!("qed-run-{id}"));
        std::fs::create_dir_all(dir.join(BUILD)).unwrap();
        std::fs::create_dir_all(dir.join(DESCRIBED)).unwrap();
        std::fs::write(
            dir.join(SOURCE).join("Fixture.lean"),
            b"theorem t : True := True.intro\n",
        )
        .unwrap();
        dir
    }

    async fn build(&self, dir: &Path, selected: bool) -> KubernetesAttemptTiming {
        let mut build = step_in(dir, &[SOURCE], &[BUILD], None);
        build.stage = Stage::Build;
        build.prestage_source_export_dirs = selected;
        build.cwd = dir.join(SOURCE);
        let outcome = run(&self.exec, build).await.0;
        assert!(
            outcome.ok() && outcome.sandbox_error.is_none(),
            "{outcome:?}"
        );
        outcome.kubernetes_timing.unwrap().attempts.remove(0)
    }

    async fn export(&self, dir: &Path) -> KubernetesAttemptTiming {
        let mut export = step_in(dir, &[SOURCE], &[DESCRIBED], None);
        export.stdout_to = Some(dir.join("exports/project.ndjson"));
        let outcome = run(&self.exec, export).await.0;
        assert!(
            outcome.ok() && outcome.sandbox_error.is_none(),
            "{outcome:?}"
        );
        assert_eq!(
            std::fs::read(dir.join("exports/project.ndjson")).unwrap(),
            b"export"
        );
        assert_eq!(
            std::fs::read(dir.join(DESCRIBED).join("project.jsonl")).unwrap(),
            b"description"
        );
        outcome.kubernetes_timing.unwrap().attempts.remove(0)
    }

    fn first_input(&self, id: &str) -> BTreeMap<String, Item> {
        let objects = self.staging.0.lock().unwrap();
        let prefix = format!("{id}/");
        let (key, bytes) = objects
            .iter()
            .find(|(k, _)| k.starts_with(&prefix) && k.ends_with("-0001-in.archive"))
            .unwrap();
        let plan: Plan =
            serde_json::from_slice(&objects[&key.replace(".archive", ".plan")]).unwrap();
        let Plan::In {
            archive_sha256,
            archive_size,
            codec,
            wire,
            ..
        } = plan
        else {
            panic!("not an input plan")
        };
        let digest = wire::ArchiveDigest {
            raw: wire::Digest {
                size: archive_size,
                sha256: archive_sha256,
            },
            wire,
        };
        let mut encoded = tempfile::tempfile().unwrap();
        std::io::Write::write_all(&mut encoded, bytes).unwrap();
        let mut reader = wire::verified(&mut encoded, codec, &digest, 1 << 20).unwrap();
        let target = tempfile::tempdir().unwrap();
        transfer::read_archive(&mut reader, target.path(), None, &Limits::default()).unwrap()
    }
}

#[tokio::test]
async fn project_build_and_export_use_three_collectors_without_widening_mounts() {
    for codec in [Codec::Raw, Codec::Gzip1] {
        let fixture = Fixture::new(codec);
        let mut ordinary: Option<BTreeMap<String, Item>> = None;
        // Two selected runs on the same executor must each transfer the source and the exact
        // directory metadata to their own volume. A previous run cannot populate the next.
        for (id, selected) in [
            ("baseline", false),
            ("selected-a", true),
            ("fresh-selected", true),
        ] {
            let dir = fixture.prepare(id);
            let before = fixture.cluster.names().len();
            fixture.build(&dir, selected).await;
            let export = fixture.export(&dir).await;
            let jobs = fixture.cluster.names();
            let actual = &jobs[before..];
            let collectors = actual
                .iter()
                .filter(|name| !name.ends_with("-step"))
                .count();
            assert_eq!(
                collectors,
                if selected { 3 } else { 4 },
                "actual trace: {actual:?}"
            );
            assert_eq!(export.stage_in_archive.is_none(), selected);
            let actual_archive = fixture.first_input(id);
            if selected {
                let mut expected = ordinary.clone().unwrap();
                expected.insert("exports".into(), Item::Dir);
                expected.insert(DESCRIBED.into(), Item::Dir);
                assert_eq!(
                    actual_archive, expected,
                    "only the two directory entries are added"
                );
            } else {
                assert!(!actual_archive.keys().any(|p| p.starts_with("exports")));
                ordinary = Some(actual_archive);
            }
            fixture.exec.finish(&dir).await;
            assert!(
                !fixture
                    .cluster
                    .volumes
                    .join(dir.file_name().unwrap())
                    .exists()
            );
        }
    }
}

#[tokio::test]
async fn existing_export_content_is_left_to_ordinary_staging() {
    let fixture = Fixture::new(Codec::Raw);
    let dir = fixture.prepare("occupied");
    let existing = dir.join(DESCRIBED).join("existing.jsonl");
    std::fs::write(&existing, b"existing ordinary output").unwrap();
    fixture.build(&dir, true).await;
    assert!(
        !fixture
            .first_input("occupied")
            .keys()
            .any(|p| p.starts_with("exports"))
    );
    let export = fixture.export(&dir).await;
    assert!(export.stage_in_archive.is_some());
    assert_eq!(
        std::fs::read(existing).unwrap(),
        b"existing ordinary output"
    );
    let jobs = fixture.cluster.names();
    assert_eq!(
        jobs.iter().filter(|name| !name.ends_with("-step")).count(),
        4
    );
}

#[tokio::test]
async fn no_source_changes_means_no_extra_copy() {
    let fixture = Fixture::new(Codec::Raw);
    let dir = fixture.prepare("unchanged");
    fixture.build(&dir, false).await;
    let before = fixture.cluster.names().len();
    let second = fixture.build(&dir, true).await;
    assert_eq!(second.stage_in_archive, None);
    let jobs = fixture.cluster.names();
    assert_eq!(
        jobs.len() - before,
        2,
        "only the second build and its output collector"
    );
    assert!(fixture.export(&dir).await.stage_in_archive.is_some());
}

#[tokio::test]
async fn source_export_prestage_preserves_typed_room_refusal() {
    let (_root, cluster, _, exec, dir) = room_executor(RoomCluster {
        refuse_jobs: Some("-in"),
        ..Default::default()
    });
    for path in [BUILD, DESCRIBED] {
        std::fs::create_dir_all(dir.join(path)).unwrap();
    }
    let mut build = step_in(&dir, &[SOURCE], &[BUILD], None);
    build.stage = Stage::Build;
    build.cwd = dir.join(SOURCE);
    build.prestage_source_export_dirs = true;
    let (log, _rx) = tokio::sync::mpsc::channel(8);
    let error = exec.run(build, log).await.unwrap_err();
    assert!(crate::room::no_room(&error).is_some());
    let timing = KubernetesTimingError::timing(&error).unwrap();
    assert_eq!(timing.attempts[0].staging.len(), 1);
    assert_eq!(timing.attempts[0].staging[0].phase, StagingPhase::In);
    assert_eq!(timing.attempts[0].stage_in_archive, None);
    let jobs = cluster.jobs.lock().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].ends_with("-in"));
}
