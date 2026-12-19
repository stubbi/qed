use std::fs;
use std::os::unix::fs::lchown;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

use serde_json::{Value, json};

/// Runs a step from its pod spec against a root filesystem exported from the verifier image.
/// The fake cluster runs collect in process. Kubelet, seccomp and the pod network are outside this
/// test. The step gets only loopback, including when its pod spec is for fetch.
///
/// With `QED_FAKE_CLUSTER_CGROUP`, a cgroup v2 directory whose children have the memory
/// controller, each step's sandbox (runsc, its sentry and gofer) runs in a cgroup of its own whose
/// `memory.max` is the pod's memory limit, without swap, as the kubelet's pod cgroup would hold
/// it, and the runtime records the cgroup's peak ([`StepMemory`]).
pub(super) struct Runtime {
    binary: PathBuf,
    rootfs: PathBuf,
    cgroup: Option<PathBuf>,
    pub(super) memory: Mutex<Vec<StepMemory>>,
}

/// What one step's cgroup recorded.
#[derive(Debug, Clone)]
pub(super) struct StepMemory {
    /// The step's program and first argument.
    pub(super) command: String,
    pub(super) limit: u64,
    pub(super) peak: u64,
    pub(super) oom_kills: u64,
}

impl Runtime {
    pub(super) fn from_env() -> Option<Self> {
        let binary = std::env::var_os("QED_FAKE_CLUSTER_RUNSC")?;
        assert_eq!(std::env::consts::OS, "linux", "runsc tests need Linux");
        let binary = PathBuf::from(binary)
            .canonicalize()
            .expect("resolve QED_FAKE_CLUSTER_RUNSC");
        assert!(
            binary.is_file(),
            "set QED_FAKE_CLUSTER_RUNSC to runsc's path"
        );
        let rootfs = PathBuf::from(
            std::env::var_os("QED_FAKE_CLUSTER_ROOTFS")
                .expect("set QED_FAKE_CLUSTER_ROOTFS to the unpacked verifier image"),
        )
        .canonicalize()
        .expect("resolve QED_FAKE_CLUSTER_ROOTFS");
        assert!(
            rootfs != Path::new("/") && rootfs.join("usr/local/bin/qed-verify").is_file(),
            "QED_FAKE_CLUSTER_ROOTFS must point to the unpacked verifier image"
        );
        let cgroup = std::env::var_os("QED_FAKE_CLUSTER_CGROUP").map(|dir| {
            let dir = PathBuf::from(dir);
            assert!(
                fs::read_to_string(dir.join("cgroup.subtree_control"))
                    .is_ok_and(|c| c.split_whitespace().any(|c| c == "memory")),
                "QED_FAKE_CLUSTER_CGROUP must be a cgroup v2 directory with +memory in its subtree_control"
            );
            dir
        });
        Some(Self {
            binary,
            rootfs,
            cgroup,
            memory: Mutex::default(),
        })
    }

    pub(super) fn run(&self, volume: &Path, pod: &Value) -> (i32, String) {
        let config = bundle_config(&self.rootfs, volume, pod);
        let user = &config["process"]["user"];
        let uid = user["uid"].as_u64().unwrap() as u32;
        let group = user["additionalGids"][0].as_u64().unwrap() as u32;
        // The fake collector extracts files as the test user. The real collector and step run
        // as the same user and share the volume's group.
        set_volume_owner(volume, uid, group);

        let bundle = tempfile::tempdir().unwrap();
        fs::write(
            bundle.path().join("config.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let state = tempfile::tempdir().unwrap();
        let id = format!("qed-step-{}", uuid::Uuid::new_v4().simple());
        let container = &pod["containers"][0];
        let limit = container["resources"]["limits"]["memory"]
            .as_str()
            .map(|m| super::spec::bytes(m).unwrap());
        let cgroup = self.cgroup.as_ref().map(|parent| {
            let dir = parent.join(&id);
            fs::create_dir(&dir).unwrap();
            if let Some(limit) = limit {
                fs::write(dir.join("memory.max"), limit.to_string()).unwrap();
            }
            let _ = fs::write(dir.join("memory.swap.max"), "0");
            dir
        });
        // A shell joins the step's cgroup, then becomes runsc, whose sandbox processes stay in it.
        let mut command = match &cgroup {
            Some(dir) => {
                let mut c = Command::new("sh");
                c.args(["-c", r#"echo $$ > "$1" && shift && exec "$@""#, "sh"])
                    .arg(dir.join("cgroup.procs"))
                    .arg(&self.binary);
                c
            }
            None => Command::new(&self.binary),
        };
        let out = command
            .arg("--root")
            .arg(state.path())
            .args(["--ignore-cgroups", "--network=none", "run", "--bundle"])
            .arg(bundle.path())
            .arg(id)
            .stdin(Stdio::null())
            .output()
            .expect("start runsc from QED_FAKE_CLUSTER_RUNSC");
        let mut log = String::from_utf8_lossy(&out.stdout).into_owned();
        log.push_str(&String::from_utf8_lossy(&out.stderr));
        if let Some(dir) = cgroup {
            let read = |file: &str| fs::read_to_string(dir.join(file)).unwrap_or_default();
            let peak = read("memory.peak").trim().parse().unwrap_or(0);
            let oom_kills = read("memory.events")
                .lines()
                .find_map(|l| l.strip_prefix("oom_kill "))
                .and_then(|n| n.trim().parse().ok())
                .unwrap_or(0);
            let args = container["command"].as_array().unwrap();
            self.memory.lock().unwrap().push(StepMemory {
                command: args
                    .iter()
                    .take(2)
                    .map(|a| a.as_str().unwrap_or(""))
                    .collect::<Vec<_>>()
                    .join(" "),
                limit: limit.unwrap_or(0),
                peak,
                oom_kills,
            });
            // The sandbox's last processes may still be leaving.
            for _ in 0..100 {
                if fs::remove_dir(&dir).is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        (out.status.code().unwrap_or(-1), log)
    }
}

fn bundle_config(rootfs: &Path, volume: &Path, pod: &Value) -> Value {
    let container = &pod["containers"][0];
    let user = &pod["securityContext"];
    let security = &container["securityContext"];
    assert_eq!(security["capabilities"]["drop"], json!(["ALL"]));
    assert_eq!(security["readOnlyRootFilesystem"], true);
    assert_eq!(security["allowPrivilegeEscalation"], false);
    let mut mounts = vec![
        json!({"destination": "/proc", "type": "proc", "source": "proc"}),
        json!({"destination": "/dev", "type": "tmpfs", "source": "tmpfs"}),
        json!({"destination": "/sys", "type": "sysfs", "source": "sysfs", "options": ["ro"]}),
    ];
    for mount in container["volumeMounts"].as_array().unwrap() {
        let destination = &mount["mountPath"];
        // A pod's /tmp and a batch member's scratch directories are empty directories of the pod.
        if mount["name"] == "tmp"
            || mount["name"]
                .as_str()
                .is_some_and(|n| n.starts_with("scratch-"))
        {
            mounts.push(
                json!({"destination": destination, "type": "tmpfs", "source": "tmpfs",
                "options": ["mode=1777"]}),
            );
            continue;
        }
        assert_eq!(mount["name"], "run");
        let source = mount_source(volume, mount["subPath"].as_str().unwrap_or(""));
        let access = if mount["readOnly"] == true {
            "ro"
        } else {
            "rw"
        };
        mounts.push(
            json!({"destination": destination, "type": "bind", "source": source,
            "options": ["rbind", access]}),
        );
    }
    let mut env = container["env"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            format!(
                "{}={}",
                entry["name"].as_str().unwrap(),
                entry["value"].as_str().unwrap()
            )
        })
        .collect::<Vec<_>>();
    if !env.iter().any(|entry| entry.starts_with("PATH=")) {
        env.push("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    }
    json!({
        "ociVersion": "1.1.0",
        "process": {
            "user": {"uid": user["runAsUser"], "gid": user["runAsGroup"], "additionalGids": [user["fsGroup"]]},
            "args": container["command"], "env": env, "cwd": container["workingDir"],
            "capabilities": {"bounding": [], "effective": [], "inheritable": [], "permitted": [], "ambient": []},
            "noNewPrivileges": true,
        },
        "root": {"path": rootfs, "readonly": true},
        "hostname": "qed-step",
        "mounts": mounts,
        "linux": {"namespaces": [{"type": "pid"}, {"type": "ipc"}, {"type": "uts"}, {"type": "mount"}, {"type": "network"}]},
    })
}

fn mount_source(volume: &Path, sub_path: &str) -> PathBuf {
    let mut source = volume.to_path_buf();
    for part in Path::new(sub_path).components() {
        let Component::Normal(name) = part else {
            panic!("invalid volume subPath {sub_path:?}");
        };
        source.push(name);
        match fs::create_dir(&source) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => assert!(
                source.symlink_metadata().unwrap().is_dir(),
                "mount source {} must be a directory in the test volume",
                source.display()
            ),
            Err(e) => panic!("create mount source {}: {e}", source.display()),
        }
    }
    source
}

fn set_volume_owner(path: &Path, uid: u32, group: u32) {
    lchown(path, Some(uid), Some(group)).unwrap();
    if path.symlink_metadata().unwrap().is_dir() {
        for entry in fs::read_dir(path).unwrap() {
            set_volume_owner(&entry.unwrap().path(), uid, group);
        }
    }
}

#[test]
fn runsc_bundle_uses_the_image_and_only_the_step_mounts() {
    use super::{sh, spec};

    let tmp = tempfile::tempdir().unwrap();
    let volume = tmp.path().join("volume");
    fs::create_dir(&volume).unwrap();
    let root = Path::new("/qed-test-work");
    let run = root.join("qed-run-test");
    let job = spec::step_job(
        &spec::test_settings(root),
        "qed-test-step",
        "test",
        "qed-run-test",
        &run,
        1,
        &sh(&run, "cat ../in/source > result"),
    )
    .unwrap();
    let job = serde_json::to_value(job).unwrap();
    let rootfs = Path::new("/qed-test-rootfs");
    let bundle = bundle_config(rootfs, &volume, &job["spec"]["template"]["spec"]);
    assert_eq!(bundle["root"], json!({"path": rootfs, "readonly": true}));
    assert_eq!(
        bundle["process"]["user"],
        json!({"uid": 65534, "gid": 65534, "additionalGids": [65534]})
    );
    assert_eq!(bundle["process"]["noNewPrivileges"], true);
    assert_eq!(bundle["process"]["cwd"], json!(run.join("out")));
    assert_eq!(
        bundle["process"]["env"],
        json!(["PATH=/usr/bin:/bin", "HOME=/tmp"])
    );
    assert_eq!(
        bundle["mounts"].as_array().unwrap()[3..],
        [
            json!({"destination": run.join("out"), "type": "bind", "source": volume.join("out"), "options": ["rbind", "rw"]}),
            json!({"destination": run.join("in"), "type": "bind", "source": volume.join("in"), "options": ["rbind", "ro"]}),
            json!({"destination": "/tmp", "type": "tmpfs", "source": "tmpfs", "options": ["mode=1777"]}),
        ]
    );
}

#[test]
#[should_panic(expected = "must be a directory in the test volume")]
fn runsc_bundle_refuses_symlinks_in_volume_subpaths() {
    let volume = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(outside.path(), volume.path().join("link")).unwrap();
    mount_source(volume.path(), "link/nested");
}
