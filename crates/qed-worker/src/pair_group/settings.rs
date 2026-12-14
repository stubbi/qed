//! The settings of pair groups (ADR 0046). Groups are off unless `QED_PAIR_GROUP_SIZE` is above 1
//! and `QED_PAIR_GROUP_ENVIRONMENTS` names the environment.

use std::collections::BTreeSet;
use std::time::Duration;

/// The largest group: a verification batch holds at most 100 items (ADR 0017).
pub const MAX_SIZE: usize = 100;
/// The bounds of a member command's limit in a batch pod: no pod deadline is below a minute, and a
/// step's default limit is half an hour. A member's limit is the lesser of this and its own.
const MIN_STEP_SECS: u64 = 60;
const MAX_STEP_SECS: u64 = 1800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Members of a group, the lead included; 1 is off (`QED_PAIR_GROUP_SIZE`).
    pub size: usize,
    /// Environments whose pairs may be grouped (`QED_PAIR_GROUP_ENVIRONMENTS`, comma-separated).
    pub environments: BTreeSet<String>,
    /// Longest wait of a batch for more members (`QED_PAIR_GROUP_WINDOW_SECS`).
    pub window: Duration,
    /// Quiet time after which waiting batches start (`QED_PAIR_GROUP_SETTLE_MS`).
    pub settle: Duration,
    /// A member command's limit in a batch pod (`QED_PAIR_GROUP_STEP_SECS`). A member that reaches
    /// it before its own limit runs its pair again alone, with the full limits.
    pub step: Duration,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            size: 1,
            environments: BTreeSet::new(),
            window: Duration::from_secs(30),
            settle: Duration::from_secs(2),
            step: Duration::from_secs(600),
        }
    }
}

impl Settings {
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> anyhow::Result<Settings> {
        let d = Settings::default();
        let number = |name: &str, default: u64| -> anyhow::Result<u64> {
            var(name)
                .map(|v| {
                    v.trim()
                        .parse::<u64>()
                        .map_err(|_| anyhow::anyhow!("{name} must be a whole number, not {v:?}"))
                })
                .transpose()
                .map(|v| v.unwrap_or(default))
        };
        let size = number("QED_PAIR_GROUP_SIZE", 1)?;
        anyhow::ensure!(
            (1..=MAX_SIZE as u64).contains(&size),
            "QED_PAIR_GROUP_SIZE must be 1 (off) to {MAX_SIZE}, not {size}"
        );
        let window = number("QED_PAIR_GROUP_WINDOW_SECS", d.window.as_secs())?;
        anyhow::ensure!(
            (1..=600).contains(&window),
            "QED_PAIR_GROUP_WINDOW_SECS must be 1 to 600, not {window}"
        );
        let settle = number("QED_PAIR_GROUP_SETTLE_MS", d.settle.as_millis() as u64)?;
        anyhow::ensure!(
            settle <= window * 1000,
            "QED_PAIR_GROUP_SETTLE_MS must be at most the window, not {settle}"
        );
        let step = number("QED_PAIR_GROUP_STEP_SECS", d.step.as_secs())?;
        anyhow::ensure!(
            (MIN_STEP_SECS..=MAX_STEP_SECS).contains(&step),
            "QED_PAIR_GROUP_STEP_SECS must be {MIN_STEP_SECS} to {MAX_STEP_SECS}, not {step}"
        );
        let environments: BTreeSet<String> = var("QED_PAIR_GROUP_ENVIRONMENTS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|e| !e.is_empty())
            .map(String::from)
            .collect();
        anyhow::ensure!(
            size == 1 || !environments.is_empty(),
            "QED_PAIR_GROUP_SIZE above 1 needs QED_PAIR_GROUP_ENVIRONMENTS"
        );
        Ok(Settings {
            size: size as usize,
            environments,
            window: Duration::from_secs(window),
            settle: Duration::from_millis(settle),
            step: Duration::from_secs(step),
        })
    }

    /// Whether pairs in `environment` may be grouped.
    pub fn groups(&self, environment: &str) -> bool {
        self.size > 1 && self.environments.contains(environment)
    }

    /// Refuse at start what cannot work: an environment the worker does not have.
    pub fn check(&self, environments: &crate::config::Environments) -> anyhow::Result<()> {
        if self.size == 1 {
            return Ok(());
        }
        for id in &self.environments {
            anyhow::ensure!(
                environments.by_id.contains_key(id),
                "QED_PAIR_GROUP_ENVIRONMENTS names {id}, which this worker does not have"
            );
        }
        Ok(())
    }

    /// Refuse a Kubernetes executor whose batches do not share a pod: every member's command would
    /// run as a Job of its own, which costs what the members alone cost and saves nothing (ADR
    /// 0046, step 3).
    pub fn check_executor(
        &self,
        name: &str,
        executor: &dyn qed_verify::pipeline::Executor,
    ) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.size == 1 || name != "kube" || executor.batches_share_a_sandbox(),
            "QED_PAIR_GROUP_SIZE above 1 needs the Kubernetes batch Job (ADR 0046, step 3); \
             without it every member's command would run as a Job of its own"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(vars: &[(&str, &str)]) -> anyhow::Result<Settings> {
        Settings::from_vars(|name| {
            vars.iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        })
    }

    #[test]
    fn groups_are_off_by_default() {
        let s = parse(&[]).unwrap();
        assert_eq!(s, Settings::default());
        assert!(!s.groups("v4.33.1-fc-9097e2f9"));
    }

    #[test]
    fn a_group_size_needs_its_environments_and_stays_in_bounds() {
        let s = parse(&[
            ("QED_PAIR_GROUP_SIZE", "50"),
            ("QED_PAIR_GROUP_ENVIRONMENTS", "v4.33.1-fc-9097e2f9, other"),
            ("QED_PAIR_GROUP_WINDOW_SECS", "20"),
            ("QED_PAIR_GROUP_SETTLE_MS", "500"),
        ])
        .unwrap();
        assert_eq!(s.size, 50);
        assert!(s.groups("v4.33.1-fc-9097e2f9") && s.groups("other") && !s.groups("v4.36.0"));
        assert_eq!(
            (s.window, s.settle, s.step),
            (
                Duration::from_secs(20),
                Duration::from_millis(500),
                Duration::from_secs(600)
            )
        );
        let step = parse(&[("QED_PAIR_GROUP_STEP_SECS", "900")]).unwrap();
        assert_eq!(step.step, Duration::from_secs(900));
        for bad in [
            vec![("QED_PAIR_GROUP_SIZE", "2")],
            vec![("QED_PAIR_GROUP_SIZE", "0")],
            vec![
                ("QED_PAIR_GROUP_SIZE", "101"),
                ("QED_PAIR_GROUP_ENVIRONMENTS", "e"),
            ],
            vec![
                ("QED_PAIR_GROUP_SIZE", "ten"),
                ("QED_PAIR_GROUP_ENVIRONMENTS", "e"),
            ],
            vec![("QED_PAIR_GROUP_WINDOW_SECS", "0")],
            vec![
                ("QED_PAIR_GROUP_WINDOW_SECS", "1"),
                ("QED_PAIR_GROUP_SETTLE_MS", "1001"),
            ],
            vec![("QED_PAIR_GROUP_STEP_SECS", "59")],
            vec![("QED_PAIR_GROUP_STEP_SECS", "1801")],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    struct Batches(bool);

    #[async_trait::async_trait]
    impl qed_verify::pipeline::Executor for Batches {
        async fn run(
            &self,
            _cmd: qed_verify::local::Command,
            _log: tokio::sync::mpsc::Sender<Vec<u8>>,
        ) -> anyhow::Result<qed_verify::local::Outcome> {
            anyhow::bail!("not run")
        }
        fn batches_share_a_sandbox(&self) -> bool {
            self.0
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

    /// A Kubernetes executor whose batches ran each command as a Job of its own would group pairs
    /// for no saving: the worker refuses it above size 1.
    #[test]
    fn a_kubernetes_executor_groups_only_with_its_batch_pod() {
        let on = parse(&[
            ("QED_PAIR_GROUP_SIZE", "10"),
            ("QED_PAIR_GROUP_ENVIRONMENTS", "e"),
        ])
        .unwrap();
        assert!(on.check_executor("kube", &Batches(false)).is_err());
        assert!(on.check_executor("kube", &Batches(true)).is_ok());
        assert!(on.check_executor("local", &Batches(false)).is_ok());
        let off = Settings::default();
        assert!(off.check_executor("kube", &Batches(false)).is_ok());
    }
}
