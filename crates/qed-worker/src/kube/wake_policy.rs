//! Pure eligibility for a Kubernetes observation to wake the ordinary status poll.

pub(super) struct Owner<'a> {
    pub api_version: &'a str,
    pub kind: &'a str,
    pub name: &'a str,
    pub uid: &'a str,
    pub controller: bool,
}

pub(super) fn wakes<'a>(
    phase: Option<&str>,
    job: &str,
    uid: &str,
    mut owners: impl Iterator<Item = Owner<'a>>,
) -> bool {
    !job.is_empty()
        && !uid.is_empty()
        && matches!(phase, Some("Running" | "Succeeded" | "Failed"))
        && owners.any(|o| {
            o.controller
                && o.api_version == "batch/v1"
                && o.kind == "Job"
                && o.name == job
                && o.uid == uid
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(uid: &str) -> Owner<'_> {
        Owner {
            api_version: "batch/v1",
            kind: "Job",
            name: "step",
            uid,
            controller: true,
        }
    }

    #[test]
    fn only_explicit_post_pending_phase_with_exact_controller_can_wake() {
        for phase in ["Running", "Succeeded", "Failed"] {
            assert!(wakes(
                Some(phase),
                "step",
                "uid",
                [owner("uid")].into_iter()
            ));
        }
        for phase in [Some("Pending"), Some("Unknown"), None] {
            assert!(!wakes(phase, "step", "uid", [owner("uid")].into_iter()));
        }
        assert!(!wakes(
            Some("Running"),
            "step",
            "uid",
            [owner("wrong")].into_iter()
        ));
        assert!(!wakes(
            Some("Running"),
            "wrong",
            "uid",
            [owner("uid")].into_iter()
        ));
        assert!(!wakes(Some("Running"), "step", "", [owner("")].into_iter()));
        let mut not_controller = owner("uid");
        not_controller.controller = false;
        assert!(!wakes(
            Some("Running"),
            "step",
            "uid",
            [not_controller].into_iter()
        ));
        let mut wrong_kind = owner("uid");
        wrong_kind.kind = "Pod";
        assert!(!wakes(
            Some("Running"),
            "step",
            "uid",
            [wrong_kind].into_iter()
        ));
        let mut wrong_api = owner("uid");
        wrong_api.api_version = "batch/v2";
        assert!(!wakes(
            Some("Running"),
            "step",
            "uid",
            [wrong_api].into_iter()
        ));
    }
}
