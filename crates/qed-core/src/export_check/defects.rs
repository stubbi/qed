//! The defect gate of ADR 0056 decision 5.
//!
//! A profile serves this path only while no active `may_accept` defect record (ADR 0052, decision 5)
//! affects its counted kernels, its verifier's trusted side or its image. While one does, a
//! request in that environment is refused at intake with `environment_defect`, which names the
//! record. Until a fix serves, the path is off for that environment, and the next step names the
//! compile path.
//!
//! ADR 0052 decision 5 lands records through pull requests, as policy, and never edits one; a
//! correction is a new record that supersedes the old one. ADR 0052's Work 4 (the `defects`
//! table and its log entries) is not built yet, so the records live here, as code, the way ADR
//! 0058 keeps the images it takes as given: a change is a reviewed change. [`RECORDS`] is empty
//! today. When ADR 0052's table lands, [`gate`] reads it instead and these records move there.

use super::{Code, Refusal};

/// What a defect may do to a verdict (ADR 0052, decision 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// A false statement could pass.
    MayAccept,
    /// A true statement could fail.
    MayReject,
    /// A run could fault.
    MayFault,
}

/// A defect record, as ADR 0052 decision 5 describes it, reduced to what the gate reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DefectRecord {
    /// The record's identity, as pages and errors name it.
    pub id: &'static str,
    pub effect: Effect,
    /// Exact identities: `qed.kernel-build/v1` digests or binary SHA-256s, verifier versions or
    /// binary SHA-256s, image digests and environment ids.
    pub affects: &'static [&'static str],
    /// Records this one supersedes. A superseded record is no longer active.
    pub supersedes: &'static [&'static str],
    /// A successor environment that fixes it, once one serves.
    pub fixed_by: Option<&'static str>,
}

/// The defect records QED holds. None today.
pub const RECORDS: &[DefectRecord] = &[];

/// The first active `may_accept` record among `records` that affects any of `identities`: the
/// environment's id, its image digests, its verifier and each counted kernel's binary SHA-256 and
/// build digest. `None` when the environment may serve this path.
pub fn gate<'a>(records: &'a [DefectRecord], identities: &[&str]) -> Option<&'a DefectRecord> {
    records.iter().find(|r| {
        r.effect == Effect::MayAccept
            && !records.iter().any(|later| later.supersedes.contains(&r.id))
            && r.affects
                .iter()
                .any(|a| !a.is_empty() && identities.contains(a))
    })
}

/// The refusal of a request in `environment` while `record` is active.
pub fn refusal(record: &DefectRecord, environment: &str) -> Refusal {
    let next_step = match record.fixed_by {
        Some(fix) => format!("Send it in {fix}, which serves with the fix."),
        None => "No fix serves yet. Send the Lean source instead: QED compiles it and checks the \
                 result, under the listing rules for that path."
            .into(),
    };
    Refusal {
        code: Code::EnvironmentDefect,
        message: format!(
            "QED does not check submitted exports in {environment} while defect record {} is \
             active: a defect in something a verdict there rests on could let a false statement \
             pass.",
            record.id
        ),
        next_step,
        renews_at: None,
        defect: Some(record.id.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KERNEL: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    const RECORDS: &[DefectRecord] = &[
        DefectRecord {
            id: "d-reject",
            effect: Effect::MayReject,
            affects: &[KERNEL],
            supersedes: &[],
            fixed_by: None,
        },
        DefectRecord {
            id: "d-accept",
            effect: Effect::MayAccept,
            affects: &[KERNEL],
            supersedes: &[],
            fixed_by: Some("v4.33.2-fc-00000000"),
        },
    ];

    #[test]
    fn only_an_active_may_accept_record_that_names_the_environment_stops_it() {
        assert!(gate(&[], &[KERNEL]).is_none());
        let r = gate(RECORDS, &["v4.33.1-fc-9097e2f9", KERNEL]).unwrap();
        assert_eq!(r.id, "d-accept");
        assert!(gate(RECORDS, &["v4.33.1-fc-9097e2f9", "other"]).is_none());
        assert!(
            gate(&RECORDS[..1], &[KERNEL]).is_none(),
            "may_reject serves"
        );
        let withdrawn = [
            RECORDS[1],
            DefectRecord {
                id: "d-withdrawn",
                effect: Effect::MayReject,
                affects: &[],
                supersedes: &["d-accept"],
                fixed_by: None,
            },
        ];
        assert!(gate(&withdrawn, &[KERNEL]).is_none(), "a superseded record");
    }

    #[test]
    fn the_refusal_names_the_record_and_the_fix() {
        let r = refusal(&RECORDS[1], "v4.33.1-fc-9097e2f9");
        assert_eq!(r.code, Code::EnvironmentDefect);
        assert_eq!(r.defect.as_deref(), Some("d-accept"));
        assert!(r.next_step.contains("v4.33.2-fc-00000000"));
        assert!(refusal(&RECORDS[0], "e").next_step.contains("source"));
    }

    #[test]
    fn qed_holds_no_record_today() {
        assert!(super::RECORDS.is_empty());
    }
}
