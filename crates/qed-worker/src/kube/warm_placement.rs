//! A bounded observation of warm pods. This is a scheduling hint, never proof evidence.

use std::collections::{BTreeMap, BTreeSet};

use k8s_openapi::api::core::v1::Pod;
use qed_verify::telemetry::WarmPlacementTiming;

use super::JobSettings;

/// Node names and run IDs remain local to the scheduler hint. Seal only aggregate observations.
#[derive(Debug)]
pub(super) struct Snapshot {
    warm: BTreeSet<String>,
    active: BTreeMap<String, BTreeSet<String>>,
    complete: bool,
}

impl Snapshot {
    pub(super) fn preferred(&self) -> Vec<String> {
        let idle: Vec<_> = self
            .warm
            .iter()
            .filter(|node| !self.active.contains_key(*node))
            .cloned()
            .collect();
        if self.complete && !idle.is_empty() {
            idle
        } else {
            self.warm.iter().cloned().collect()
        }
    }

    pub(super) fn evidence(&self, selected: Option<&str>) -> WarmPlacementTiming {
        WarmPlacementTiming {
            warm_candidate_nodes: Some(self.warm.len() as u64),
            idle_warm_candidate_nodes: self.complete.then(|| {
                self.warm
                    .iter()
                    .filter(|n| !self.active.contains_key(*n))
                    .count() as u64
            }),
            selected_warm: selected.map(|n| self.warm.contains(n)),
            other_active_runs_on_selected: if self.complete {
                selected.map(|n| self.active.get(n).map_or(0, |runs| runs.len() as u64))
            } else {
                None
            },
        }
    }
}

/// A Ready warm Pod only establishes that its pinned image mount started. It says nothing about
/// page-cache residency or spare CPU, memory, disk or scheduling capacity.
fn warm_node<'a>(
    pod: &'a Pod,
    settings: &JobSettings,
    owner: &str,
    library: Option<(&str, &str)>,
) -> Option<&'a str> {
    let labels = pod.metadata.labels.as_ref()?;
    let spec = pod.spec.as_ref()?;
    let status = pod.status.as_ref()?;
    let container = spec.containers.first()?;
    if pod.metadata.deletion_timestamp.is_some()
        || labels.get("app.kubernetes.io/name")?.as_str() != owner
        || labels.get("app.kubernetes.io/part-of")?.as_str() != "qed"
        || labels.get("qed.so/step")?.as_str() != "warm"
        || !pod.metadata.owner_references.as_ref()?.iter().any(|o| {
            o.api_version == "apps/v1"
                && o.kind == "DaemonSet"
                && o.name == owner
                && o.controller == Some(true)
        })
        || spec.runtime_class_name.as_ref()? != &settings.runtime_class
        || spec.node_selector.as_ref()?.get(&settings.pool.0)? != &settings.pool.1
        || spec.containers.len() != 1
        || container.name != "warm"
        || container.image.as_ref()? != &settings.image
        || status.phase.as_deref()? != "Running"
        || !status
            .conditions
            .as_ref()?
            .iter()
            .any(|c| c.type_ == "Ready" && c.status == "True")
        || !status
            .container_statuses
            .as_ref()?
            .iter()
            .any(|c| c.name == "warm" && c.ready)
    {
        return None;
    }
    if let Some((id, image)) = library {
        let path = format!("/opt/env/{id}");
        let sub_path = format!("opt/env/{id}");
        let mounted = spec.volumes.as_ref()?.iter().any(|v| {
            v.image.as_ref().and_then(|i| i.reference.as_deref()) == Some(image)
                && container.volume_mounts.as_ref().is_some_and(|mounts| {
                    mounts.iter().any(|m| {
                        m.name == v.name
                            && m.read_only == Some(true)
                            && m.mount_path == path
                            && m.sub_path.as_deref() == Some(sub_path.as_str())
                    })
                })
        });
        if !mounted {
            return None;
        }
    }
    spec.node_name.as_deref().filter(|n| !n.is_empty())
}

/// Intersect both warm DaemonSets. Count distinct other active run IDs per node, combining
/// the namespace Pod snapshot with the worker's last-assigned nodes (including between Jobs).
/// An unassigned live run or unreadable assignment means no claim of idle nodes.
pub(super) fn observe(
    pods: &[Pod],
    settings: &JobSettings,
    library: (&str, &str),
    current: &str,
    last_assigned: Vec<(String, Option<String>)>,
    mut complete: bool,
) -> Snapshot {
    let verifier: BTreeSet<_> = pods
        .iter()
        .filter_map(|p| warm_node(p, settings, "qed-verify-warm", None))
        .collect();
    let library: BTreeSet<_> = pods
        .iter()
        .filter_map(|p| warm_node(p, settings, "qed-library-warm", Some(library)))
        .collect();
    let warm = verifier
        .intersection(&library)
        .map(|n| (*n).to_owned())
        .collect();
    let mut active = BTreeMap::<String, BTreeSet<String>>::new();
    let mut seen = BTreeSet::new();
    for pod in pods {
        let Some(run) = pod
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("qed.so/run"))
        else {
            continue;
        };
        if run == current
            || pod
                .status
                .as_ref()
                .and_then(|s| s.phase.as_deref())
                .is_some_and(|p| p == "Succeeded" || p == "Failed")
        {
            continue;
        }
        if let Some(node) = pod
            .spec
            .as_ref()
            .and_then(|s| s.node_name.as_ref())
            .filter(|n| !n.is_empty())
        {
            active.entry(node.clone()).or_default().insert(run.clone());
            seen.insert(run.clone());
        } else {
            complete = false;
        }
    }
    for (run, node) in last_assigned {
        if let Some(node) = node {
            active.entry(node).or_default().insert(run);
        } else if !seen.contains(&run) {
            complete = false;
        }
    }
    Snapshot {
        warm,
        active,
        complete,
    }
}

#[cfg(test)]
pub(super) fn ready_fixture(
    settings: &JobSettings,
    name: &str,
    node: &str,
    image: &str,
    ready: bool,
    library: Option<(&str, &str)>,
) -> Pod {
    use serde_json::json;
    let mut pod = json!({
        "metadata": {"labels":{"app.kubernetes.io/name":name,
            "app.kubernetes.io/part-of":"qed","qed.so/step":"warm"},
            "ownerReferences":[{"apiVersion":"apps/v1","kind":"DaemonSet","name":name,
                "uid":"fixture","controller":true}]},
        "spec":{"runtimeClassName":settings.runtime_class,"nodeName":node,
            "nodeSelector":{(settings.pool.0.clone()):settings.pool.1},
            "containers":[{"name":"warm","image":image}]},
        "status":{"phase":"Running","conditions":[{"type":"Ready","status":if ready {"True"} else {"False"}}],
            "containerStatuses":[{"name":"warm","ready":ready,"image":image,
                "imageID":"fixture","restartCount":0}]}
    });
    if let Some((id, pin)) = library {
        pod["spec"]["volumes"] = json!([{"name":"env","image":{"reference":pin}}]);
        pod["spec"]["containers"][0]["volumeMounts"] = json!([{"name":"env","readOnly":true,
            "mountPath":format!("/opt/env/{id}"),"subPath":format!("opt/env/{id}")}]);
    }
    serde_json::from_value(pod).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefer_warm_nodes_without_observed_other_runs() {
        let snapshot = Snapshot {
            warm: ["a".into(), "b".into()].into(),
            active: [("a".into(), ["one".into(), "two".into()].into())].into(),
            complete: true,
        };
        assert_eq!(snapshot.preferred(), ["b"]);
        let evidence = snapshot.evidence(Some("a"));
        assert_eq!(evidence.warm_candidate_nodes, Some(2));
        assert_eq!(evidence.idle_warm_candidate_nodes, Some(1));
        assert_eq!(evidence.selected_warm, Some(true));
        assert_eq!(evidence.other_active_runs_on_selected, Some(2));
        assert_eq!(snapshot.evidence(Some("c")).selected_warm, Some(false));
    }

    #[test]
    fn incomplete_assignment_never_claims_idle_or_zero_overlap() {
        let snapshot = Snapshot {
            warm: ["a".into(), "b".into()].into(),
            active: [("a".into(), ["one".into()].into())].into(),
            complete: false,
        };
        assert_eq!(snapshot.preferred(), ["a", "b"]);
        let evidence = snapshot.evidence(Some("b"));
        assert_eq!(evidence.idle_warm_candidate_nodes, None);
        assert_eq!(evidence.other_active_runs_on_selected, None);
        assert_eq!(snapshot.evidence(None).selected_warm, None);
    }

    #[test]
    fn exact_ready_warm_pair_and_distinct_other_runs_are_required() {
        use serde_json::json;
        let settings = super::super::spec::test_settings(std::path::Path::new("/var/lib/qed"));
        let id = "env";
        let pin = "ghcr.io/stubbi/qed-env@sha256:abc";
        let active = |node: &str, run: &str| -> Pod {
            serde_json::from_value(json!({
                "metadata":{"labels":{"qed.so/run":run}},
                "spec":{"nodeName":node,"containers":[{"name":"step"}]},
                "status":{"phase":"Running"}
            }))
            .unwrap()
        };
        let pods = vec![
            ready_fixture(
                &settings,
                "qed-verify-warm",
                "a",
                &settings.image,
                true,
                None,
            ),
            ready_fixture(
                &settings,
                "qed-library-warm",
                "a",
                &settings.image,
                true,
                Some((id, pin)),
            ),
            ready_fixture(
                &settings,
                "qed-verify-warm",
                "b",
                &settings.image,
                true,
                None,
            ),
            ready_fixture(
                &settings,
                "qed-library-warm",
                "b",
                "older-image",
                true,
                Some((id, pin)),
            ),
            ready_fixture(
                &settings,
                "qed-verify-warm",
                "c",
                &settings.image,
                true,
                None,
            ),
            ready_fixture(
                &settings,
                "qed-library-warm",
                "c",
                &settings.image,
                false,
                Some((id, pin)),
            ),
            active("a", "first"),
            active("a", "first"),
            active("a", "current"),
        ];
        let snapshot = observe(
            &pods,
            &settings,
            (id, pin),
            "current",
            vec![
                ("first".into(), Some("a".into())),
                ("second".into(), Some("a".into())),
            ],
            true,
        );
        assert_eq!(snapshot.preferred(), ["a"]);
        assert_eq!(snapshot.evidence(Some("a")).warm_candidate_nodes, Some(1));
        assert_eq!(
            snapshot.evidence(Some("a")).idle_warm_candidate_nodes,
            Some(0)
        );
        assert_eq!(
            snapshot.evidence(Some("a")).other_active_runs_on_selected,
            Some(2)
        );
        assert_eq!(snapshot.evidence(Some("b")).selected_warm, Some(false));
        assert_eq!(
            observe(
                &pods,
                &settings,
                (id, "other-library"),
                "current",
                vec![],
                true
            )
            .evidence(None)
            .warm_candidate_nodes,
            Some(0)
        );
    }
}
