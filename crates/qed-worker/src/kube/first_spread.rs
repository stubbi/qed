//! The trial only constrains the first unknown placement among selected runs. It does not
//! reserve a node across Jobs or give a run any new trust, mount or scheduling priority.

use k8s_openapi::api::batch::v1::Job;
use k8s_openapi::api::core::v1::{Affinity, Pod, PodAffinityTerm, PodAntiAffinity, PodSpec};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{
    LabelSelector, LabelSelectorRequirement, ObjectMeta,
};

pub(super) const LABEL: &str = "qed.so/placement-spread";
pub(super) const VALUE: &str = "trial";
const RUN: &str = "qed.so/run";

fn term(run: &str) -> PodAffinityTerm {
    PodAffinityTerm {
        topology_key: "kubernetes.io/hostname".into(),
        // The default namespace scope is this Job's own namespace. The trial label prevents
        // symmetric hard anti-affinity on the first Pod from affecting unselected runs.
        label_selector: Some(LabelSelector {
            match_labels: Some([(LABEL.into(), VALUE.into())].into()),
            match_expressions: Some(vec![
                LabelSelectorRequirement {
                    key: RUN.into(),
                    operator: "Exists".into(),
                    values: None,
                },
                LabelSelectorRequirement {
                    key: RUN.into(),
                    operator: "NotIn".into(),
                    values: Some(vec![run.into()]),
                },
            ]),
        }),
        ..Default::default()
    }
}

fn mark(meta: &mut ObjectMeta, run: &str) -> anyhow::Result<()> {
    let labels = meta
        .labels
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("the spread Job has no labels"))?;
    anyhow::ensure!(
        labels.get(RUN).is_some_and(|r| r == run),
        "the spread Job has a different run identity"
    );
    labels.insert(LABEL.into(), VALUE.into());
    Ok(())
}

pub(super) fn apply(job: &mut Job, run: &str, first: bool) -> anyhow::Result<()> {
    anyhow::ensure!(!run.is_empty(), "the spread Job has no run identity");
    mark(&mut job.metadata, run)?;
    let template = &mut job
        .spec
        .as_mut()
        .ok_or_else(|| anyhow::anyhow!("the spread Job has no spec"))?
        .template;
    mark(
        template
            .metadata
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("the spread Job has no pod metadata"))?,
        run,
    )?;
    if first {
        template
            .spec
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("the spread Job has no pod spec"))?
            .affinity
            .get_or_insert_with(Affinity::default)
            .pod_anti_affinity
            .get_or_insert_with(PodAntiAffinity::default)
            .required_during_scheduling_ignored_during_execution
            .get_or_insert_with(Vec::new)
            .push(term(run));
    }
    Ok(())
}

fn marked(meta: &ObjectMeta, run: &str) -> bool {
    meta.labels.as_ref().is_some_and(|labels| {
        labels.get(RUN).is_some_and(|r| r == run) && labels.get(LABEL).is_some_and(|v| v == VALUE)
    })
}

fn sole_rule(spec: &PodSpec, run: &str) -> bool {
    spec.affinity
        .as_ref()
        .and_then(|a| a.pod_anti_affinity.as_ref())
        .and_then(|a| {
            a.required_during_scheduling_ignored_during_execution
                .as_ref()
        })
        .is_some_and(|terms| terms.as_slice() == [term(run)])
}

fn generated(job: &Job, run: &str) -> bool {
    marked(&job.metadata, run)
        && job.spec.as_ref().is_some_and(|s| {
            s.template.metadata.as_ref().is_some_and(|m| marked(m, run))
                && s.template.spec.as_ref().is_some_and(|p| sole_rule(p, run))
        })
}

/// Only the exact generated first rule, confirmed after API submission. Never reinterpret
/// an unrelated affinity fault, admission refusal or later Job as a trial room refusal.
pub(super) struct Readback {
    run: String,
    job: String,
    uid: String,
}

impl Readback {
    pub(super) fn new(submitted: &Job, created: &Job) -> Option<Self> {
        let run = submitted.metadata.labels.as_ref()?.get(RUN)?.clone();
        let job = submitted.metadata.name.as_ref()?.clone();
        let uid = created.metadata.uid.as_ref()?.clone();
        if run.is_empty()
            || job.is_empty()
            || uid.is_empty()
            || created.metadata.name.as_ref()? != &job
            || !generated(submitted, &run)
            || !generated(created, &run)
        {
            return None;
        }
        Some(Self { run, job, uid })
    }

    pub(super) fn blocked<'a>(&self, pod: &'a Pod) -> Option<&'a str> {
        if !marked(&pod.metadata, &self.run)
            || !pod.metadata.owner_references.as_ref()?.iter().any(|owner| {
                owner.api_version == "batch/v1"
                    && owner.kind == "Job"
                    && owner.controller == Some(true)
                    && owner.name == self.job
                    && owner.uid == self.uid
            })
        {
            return None;
        }
        let spec = pod.spec.as_ref()?;
        if spec.node_name.as_ref().is_some_and(|n| !n.is_empty()) || !sole_rule(spec, &self.run) {
            return None;
        }
        let status = pod.status.as_ref()?;
        if status.phase.as_deref() != Some("Pending") {
            return None;
        }
        let condition = status
            .conditions
            .as_ref()?
            .iter()
            .find(|c| c.type_ == "PodScheduled" && c.status == "False")?;
        let message = condition.message.as_deref()?;
        (condition.reason.as_deref() == Some("Unschedulable")
            && message.contains("node(s) didn't match pod anti-affinity rules"))
        .then_some(message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn job() -> Job {
        let settings = super::super::spec::test_settings(std::path::Path::new("/var/lib/qed"));
        super::super::spec::collect_job(
            &settings,
            "first",
            "a",
            "qed-run-a",
            "https://example.test",
            "sha",
        )
        .unwrap()
    }

    #[test]
    fn label_all_selected_jobs_but_rule_only_the_first() {
        let mut first = job();
        super::super::spec::require_node(&mut first, "old-required");
        super::super::spec::prefer_node(&mut first, "warm");
        let before = serde_json::to_value(&first).unwrap();
        apply(&mut first, "a", true).unwrap();
        let after = serde_json::to_value(&first).unwrap();
        let pod = &after["spec"]["template"]["spec"];
        let old = &before["spec"]["template"]["spec"];
        assert_eq!(after["metadata"]["labels"][LABEL], VALUE);
        assert_eq!(
            after["spec"]["template"]["metadata"]["labels"][LABEL],
            VALUE
        );
        assert_eq!(
            pod["affinity"]["nodeAffinity"],
            old["affinity"]["nodeAffinity"]
        );
        for field in [
            "nodeSelector",
            "tolerations",
            "runtimeClassName",
            "volumes",
            "containers",
            "activeDeadlineSeconds",
            "automountServiceAccountToken",
        ] {
            assert_eq!(pod[field], old[field], "{field}");
        }
        assert_eq!(
            pod["affinity"]["podAntiAffinity"]["requiredDuringSchedulingIgnoredDuringExecution"],
            json!([{
                "topologyKey": "kubernetes.io/hostname",
                "labelSelector": {
                    "matchLabels": {(LABEL): VALUE},
                    "matchExpressions":[
                        {"key":"qed.so/run","operator":"Exists"},
                        {"key":"qed.so/run","operator":"NotIn","values":["a"]}
                    ]
                }
            }])
        );
        let mut later = job();
        apply(&mut later, "a", false).unwrap();
        let later = serde_json::to_value(later).unwrap();
        assert_eq!(
            later["spec"]["template"]["metadata"]["labels"][LABEL],
            VALUE
        );
        assert!(later["spec"]["template"]["spec"]["affinity"]["podAntiAffinity"].is_null());
    }

    #[test]
    fn readback_requires_exact_submitted_and_owned_first_pod() {
        let mut sent = job();
        apply(&mut sent, "a", true).unwrap();
        let mut created = sent.clone();
        created.metadata.uid = Some("job-uid".into());
        let template = serde_json::to_value(&created.spec.as_ref().unwrap().template).unwrap();
        let mut value = json!({
            "metadata": template["metadata"], "spec": template["spec"],
            "status": {"phase":"Pending", "conditions":[{"type":"PodScheduled","status":"False",
                "reason":"Unschedulable", "message":"0/2 nodes are available: 2 node(s) didn't match pod anti-affinity rules."}]}
        });
        value["metadata"]["ownerReferences"] = json!([{
            "apiVersion":"batch/v1","kind":"Job","name":"first","uid":"job-uid","controller":true
        }]);
        let readback = Readback::new(&sent, &created).unwrap();
        let p: Pod = serde_json::from_value(value.clone()).unwrap();
        assert!(readback.blocked(&p).is_some());
        assert!(Readback::new(&job(), &created).is_none());
        value["metadata"]["ownerReferences"][0]["uid"] = json!("wrong");
        let p: Pod = serde_json::from_value(value).unwrap();
        assert!(readback.blocked(&p).is_none());
    }

    #[test]
    fn preserve_existing_pod_anti_affinity_and_refuse_mismatched_run() {
        let mut job = job();
        let pod = job.spec.as_mut().unwrap().template.spec.as_mut().unwrap();
        pod.affinity = Some(Affinity {
            pod_anti_affinity: Some(PodAntiAffinity {
                required_during_scheduling_ignored_during_execution: Some(vec![PodAffinityTerm {
                    topology_key: "topology.kubernetes.io/zone".into(),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
            ..Default::default()
        });
        apply(&mut job, "a", true).unwrap();
        let pod = job.spec.as_ref().unwrap().template.spec.as_ref().unwrap();
        let terms = pod
            .affinity
            .as_ref()
            .unwrap()
            .pod_anti_affinity
            .as_ref()
            .unwrap()
            .required_during_scheduling_ignored_during_execution
            .as_ref()
            .unwrap();
        assert_eq!(terms.len(), 2);
        assert_eq!(terms[0].topology_key, "topology.kubernetes.io/zone");
        assert_eq!(terms[1], term("a"));
        assert!(apply(&mut job, "different", true).is_err());
    }
}
