//! Fixture-only process adapter. No candidate can select the image, mounts or runtime.

use anyhow::{Context as _, Result, ensure};
use async_trait::async_trait;
use qed_verify::{
    local::{Command, Outcome},
    pipeline::Executor,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command as Process,
    sync::mpsc,
};

const DOCKER_TIMEOUT: Duration = Duration::from_secs(30);
const MEASURE: &str = "/usr/local/bin/qed-verify";
const CPU: &str = "2";
const MEMORY: &str = "10g";
const NOFILE: &str = "nofile=1048576:1048576";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Mount {
    source: PathBuf,
    target: PathBuf,
    read_only: bool,
}

fn valid_path(path: &Path) -> Result<()> {
    let path_str = path.to_str().context("non-UTF-8 fixture path")?;
    ensure!(
        path.is_absolute()
            && !path_str.contains([',', ':', '\n', '\r'])
            && path.components().all(|c| matches!(
                c,
                std::path::Component::RootDir | std::path::Component::Normal(_)
            )),
        "unsupported fixture path: {path_str}"
    );
    Ok(())
}

fn check_path(path: &Path) -> Result<()> {
    valid_path(path)?;
    ensure!(
        path.canonicalize()? == path,
        "linked fixture path: {}",
        path.display()
    );
    ensure!(path.is_dir(), "not a fixture directory: {}", path.display());
    Ok(())
}

/// The signed image contains these exact directories. They are never writable bind mounts.
fn mount_plan(
    cmd: &Command,
    run: &Path,
    fixture_reads: &BTreeSet<PathBuf>,
    image_reads: &BTreeSet<PathBuf>,
    scratch: &Path,
) -> Result<Vec<Mount>> {
    ensure!(!cmd.network, "the generic fixture must be offline");
    let mut plan = BTreeMap::new();
    for p in &cmd.ro {
        valid_path(p)?;
        if image_reads.iter().any(|d| p.starts_with(d)) {
            continue;
        }
        ensure!(
            p.starts_with(run) || fixture_reads.contains(p),
            "unexpected fixture read: {}",
            p.display()
        );
        check_path(p)?;
        plan.insert(
            p.clone(),
            Mount {
                source: p.clone(),
                target: p.clone(),
                read_only: true,
            },
        );
    }
    for (i, (p, ephemeral)) in cmd
        .rw
        .iter()
        .map(|p| (p, false))
        .chain(cmd.scratch.iter().map(|p| (p, true)))
        .enumerate()
    {
        check_path(p)?;
        ensure!(
            p.starts_with(run)
                && p != run
                && !fixture_reads
                    .iter()
                    .any(|d| p.starts_with(d) || d.starts_with(p)),
            "unexpected fixture write: {}",
            p.display()
        );
        ensure!(
            !plan.contains_key(p),
            "conflicting fixture mount: {}",
            p.display()
        );
        let source = if ephemeral {
            let dir = scratch.join(format!("scratch-{i}"));
            std::fs::create_dir(&dir)?;
            dir
        } else {
            p.clone()
        };
        plan.insert(
            p.clone(),
            Mount {
                source,
                target: p.clone(),
                read_only: false,
            },
        );
    }
    // A RO parent and a RW child is required for standalone source's .lake output.
    // The reverse would let a write bypass a protected child through the parent.
    let mounts: Vec<_> = plan.into_values().collect();
    for m in &mounts {
        ensure!(
            !mounts.iter().any(|p| p.target != m.target
                && m.target.starts_with(&p.target)
                && m.read_only
                && !p.read_only),
            "read-only child under writable fixture mount"
        );
    }
    Ok(mounts)
}

async fn docker_output(args: &[String]) -> Result<std::process::Output> {
    let mut process = Process::new("docker");
    process.args(args).stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(DOCKER_TIMEOUT, process.output())
        .await?
        .context("docker")
}

async fn checked_docker(args: &[String]) -> Result<Vec<u8>> {
    let result = docker_output(args).await?;
    ensure!(
        result.status.success(),
        "docker {} failed: {}",
        args.first().context("empty Docker command")?,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result.stdout)
}

struct Container {
    name: String,
    armed: bool,
}

impl Drop for Container {
    fn drop(&mut self) {
        // Synchronous cleanup is awaited before ordinary return; this is the emergency path
        // when the host future is cancelled. The hosted job is disposable.
        if !self.armed {
            return;
        }
        let _ = std::process::Command::new("docker")
            .args(["rm", "-f", &self.name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

async fn drain(
    mut source: impl AsyncRead + Unpin,
    log: &mpsc::Sender<Vec<u8>>,
    mut file: Option<tokio::fs::File>,
    max: u64,
) -> Result<()> {
    let mut buffer = vec![0; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = source.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        total += n as u64;
        ensure!(total <= max, "fixture step output exceeded its limit");
        if let Some(file) = &mut file {
            file.write_all(&buffer[..n]).await?;
        } else {
            log.send(buffer[..n].to_vec()).await?;
        }
    }
    if let Some(file) = &mut file {
        file.flush().await?;
    }
    Ok(())
}

pub struct Gvisor<'a> {
    pub image: &'a str,
    pub image_id: &'a str,
    pub run: &'a Path,
    pub fixture_reads: BTreeSet<PathBuf>,
    pub image_reads: BTreeSet<PathBuf>,
    pub uid: u32,
    pub gid: u32,
    pub failed: std::sync::atomic::AtomicBool,
}

impl Gvisor<'_> {
    async fn execute(&self, cmd: Command, log: mpsc::Sender<Vec<u8>>) -> Result<Outcome> {
        let mut container = Container {
            name: format!("qed-policy-{}", uuid::Uuid::new_v4()),
            armed: true,
        };
        let temp = tempfile::tempdir_in(self.run)?;
        let result = self
            .execute_container(cmd, log, &container, temp.path())
            .await;
        // An adapter fault is not a kernel rejection. Stop using this executor after one;
        // on every normal and error path remove the prior sandbox before dispatch can resume.
        let cleanup = docker_output(&["rm".into(), "-f".into(), container.name.clone()]).await;
        let removed = matches!(&cleanup, Ok(o) if o.status.success());
        container.armed = !removed;
        if result.is_err() || !removed {
            self.failed.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let out = result?;
        ensure!(
            cleanup?.status.success(),
            "could not remove prior fixture sandbox"
        );
        Ok(out)
    }

    async fn execute_container(
        &self,
        cmd: Command,
        log: mpsc::Sender<Vec<u8>>,
        container: &Container,
        temp: &Path,
    ) -> Result<Outcome> {
        let start = Instant::now();
        valid_path(temp)?;
        let stats = temp.join("stats.json");
        let mounts = mount_plan(&cmd, self.run, &self.fixture_reads, &self.image_reads, temp)?;
        let mut args: Vec<String> = [
            "create",
            "--pull=never",
            "--runtime=runsc",
            "--network=none",
            "--cap-drop=ALL",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--cpus",
            CPU,
            "--memory",
            MEMORY,
            "--memory-swap",
            MEMORY,
            "--pids-limit=256",
            "--ulimit",
            NOFILE,
            "--tmpfs",
            "/tmp:rw,nosuid,nodev,mode=1777",
            "--entrypoint",
            "/usr/bin/env",
            "--name",
            &container.name,
            "--workdir",
            cmd.cwd.to_str().context("cwd")?,
            "--user",
            &format!("{}:{}", self.uid, self.gid),
            "--ulimit",
            &format!("fsize={0}:{0}", cmd.max_file_bytes),
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut mounts = mounts;
        mounts.push(Mount {
            source: temp.to_path_buf(),
            target: temp.to_path_buf(),
            read_only: false,
        });
        for mount in &mounts {
            let suffix = if mount.read_only { ",readonly" } else { "" };
            args.extend([
                "--mount".into(),
                format!(
                    "type=bind,source={},target={}{}",
                    mount.source.display(),
                    mount.target.display(),
                    suffix
                ),
            ]);
        }
        args.extend([self.image.into(), "-i".into()]);
        args.extend(cmd.env.iter().map(|(k, v)| format!("{k}={v}")));
        args.extend([
            MEASURE.into(),
            "measure".into(),
            "--stats".into(),
            stats.display().to_string(),
            "--".into(),
        ]);
        args.extend(cmd.argv);
        checked_docker(&args).await?;
        let inspect: serde_json::Value = serde_json::from_slice(
            &checked_docker(&["inspect".into(), container.name.clone()]).await?,
        )?;
        let info = inspect.get(0).context("missing Docker container")?;
        ensure!(
            info["Image"] == self.image_id
                && info["HostConfig"]["Runtime"] == "runsc"
                && info["HostConfig"]["NetworkMode"] == "none"
                && info["HostConfig"]["ReadonlyRootfs"] == true
                && info["Config"]["User"].as_str()
                    == Some(format!("{}:{}", self.uid, self.gid).as_str())
                && info["HostConfig"]["NanoCpus"].as_u64() == Some(2_000_000_000)
                && info["HostConfig"]["Memory"].as_u64() == Some(10 << 30)
                && info["HostConfig"]["MemorySwap"].as_u64() == Some(10 << 30)
                && info["HostConfig"]["PidsLimit"].as_u64() == Some(256)
                && info["HostConfig"]["Privileged"] == false
                && info["HostConfig"]["CapDrop"]
                    .as_array()
                    .is_some_and(|caps| caps.iter().any(|c| c == "ALL"))
                && info["HostConfig"]["SecurityOpt"]
                    .as_array()
                    .is_some_and(|opts| opts.iter().any(|o| o == "no-new-privileges")),
            "unexpected fixture container identity or sandbox"
        );
        let actual = info["Mounts"].as_array().context("missing Docker mounts")?;
        let actual_binds: Vec<_> = actual.iter().filter(|m| m["Type"] == "bind").collect();
        ensure!(
            actual_binds.len() == mounts.len()
                && mounts.iter().all(|m| actual_binds
                    .iter()
                    .any(|a| a["Source"].as_str() == m.source.to_str()
                        && a["Destination"].as_str() == m.target.to_str()
                        && a["RW"].as_bool() == Some(!m.read_only))),
            "Docker bind mounts differ from fixture plan"
        );
        let stdout_file = match cmd.stdout_to {
            Some(p) => {
                let parent = p.parent().context("output parent")?;
                check_path(parent)?;
                ensure!(parent.starts_with(self.run), "output outside fixture run");
                Some(
                    tokio::fs::OpenOptions::new()
                        .create_new(true)
                        .write(true)
                        .open(p)
                        .await?,
                )
            }
            None => None,
        };
        let mut child = Process::new("docker")
            .args(["start", "-a", &container.name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let stdout = child.stdout.take().context("missing stdout")?;
        let stderr = child.stderr.take().context("missing stderr")?;
        let result = tokio::time::timeout(cmd.timeout, async {
            tokio::try_join!(
                child.wait(),
                async {
                    drain(stdout, &log, stdout_file, cmd.max_file_bytes)
                        .await
                        .map_err(std::io::Error::other)
                },
                async {
                    drain(stderr, &log, None, cmd.max_file_bytes)
                        .await
                        .map_err(std::io::Error::other)
                },
            )
        })
        .await;
        if result.is_err() {
            return Ok(Outcome {
                timed_out: true,
                wall_ms: start.elapsed().as_millis() as u64,
                ..Outcome::default()
            });
        }
        let (status, _, _) = result.context("step deadline")??;
        let state: serde_json::Value = serde_json::from_slice(
            &checked_docker(&[
                "inspect".into(),
                "--format={{json .State}}".into(),
                container.name.clone(),
            ])
            .await?,
        )?;
        ensure!(
            state["Running"] == false && state["Error"] == "",
            "fixture container did not terminate cleanly"
        );
        let exit = state["ExitCode"]
            .as_i64()
            .context("missing container exit code")?;
        ensure!(
            status.code().map(i64::from) == Some(exit),
            "Docker attach and container exit disagree"
        );
        let stats_bytes = std::fs::symlink_metadata(&stats)?;
        ensure!(
            stats_bytes.is_file() && stats_bytes.len() <= 65536,
            "invalid fixture measurement file"
        );
        let stats: serde_json::Value = serde_json::from_slice(&std::fs::read(&stats)?)?;
        Ok(Outcome {
            exit_code: i32::try_from(exit).ok(),
            wall_ms: start.elapsed().as_millis() as u64,
            container_wall_ms: stats["wall_ms"].as_u64(),
            cpu_ms: stats["cpu_ms"].as_u64().context("missing process CPU")?,
            peak_memory_bytes: stats["peak_memory_bytes"]
                .as_u64()
                .context("missing process RSS")?,
            out_of_memory: state["OOMKilled"]
                .as_bool()
                .filter(|v| *v)
                .map(|_| 10 << 30),
            ..Outcome::default()
        })
    }
}

#[async_trait]
impl Executor for Gvisor<'_> {
    async fn run(&self, cmd: Command, log: mpsc::Sender<Vec<u8>>) -> Result<Outcome> {
        ensure!(
            !self.failed.load(std::sync::atomic::Ordering::SeqCst),
            "fixture adapter halted after earlier fault"
        );
        self.execute(cmd, log).await
    }
    fn sandbox(&self) -> String {
        "research:docker:runsc".into()
    }
    fn image(&self) -> String {
        self.image.into()
    }
    fn host(&self) -> String {
        "github-hosted-research".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_named_reads_and_run_writes_are_bound() -> Result<()> {
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        let run = root.join("run");
        let base = root.join("base");
        let source = run.join("source");
        let lake = source.join(".lake");
        std::fs::create_dir_all(&lake)?;
        std::fs::create_dir(&base)?;
        let mut cmd = Command {
            ro: vec![source.clone(), base.clone()],
            rw: vec![lake.clone()],
            ..Default::default()
        };
        let allowed = BTreeSet::from([base.clone()]);
        let plan = mount_plan(&cmd, &run, &allowed, &BTreeSet::new(), &root)?;
        assert_eq!(plan.len(), 3);
        assert!(plan.iter().any(|m| m.target == base && m.read_only));
        assert!(plan.iter().any(|m| m.target == lake && !m.read_only));
        cmd.rw.push(base);
        assert!(mount_plan(&cmd, &run, &allowed, &BTreeSet::new(), &root).is_err());
        cmd.rw.pop();
        cmd.network = true;
        assert!(mount_plan(&cmd, &run, &allowed, &BTreeSet::new(), &root).is_err());
        Ok(())
    }

    #[test]
    fn links_and_unlisted_reads_are_refused() -> Result<()> {
        let d = tempfile::tempdir()?;
        let root = d.path().canonicalize()?;
        let run = root.join("run");
        std::fs::create_dir(&run)?;
        let link = run.join("link");
        std::os::unix::fs::symlink(&root, &link)?;
        for path in [root.clone(), link] {
            let cmd = Command {
                ro: vec![path],
                ..Default::default()
            };
            assert!(mount_plan(&cmd, &run, &BTreeSet::new(), &BTreeSet::new(), &root).is_err());
        }
        Ok(())
    }
}
