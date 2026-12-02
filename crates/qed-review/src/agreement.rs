//! Agreement between providers (ADR 0001): the latest valid review from each provider, compared
//! in pairs. Two providers agree when they give the same answer to "faithful".

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use uuid::Uuid;

use crate::store::{AgreementRecord, Outcome, ReviewRecord};

/// One record for each pair of providers that both have a valid review, providers in name order.
/// `reviews` all concern one subject and prompt version.
pub fn agreements(reviews: &[ReviewRecord], now: DateTime<Utc>) -> Vec<AgreementRecord> {
    let mut latest: BTreeMap<&str, &ReviewRecord> = BTreeMap::new();
    for review in reviews.iter().filter(|r| r.outcome == Outcome::Valid) {
        let slot = latest.entry(review.provider.as_str()).or_insert(review);
        if (review.completed_at, review.id) > (slot.completed_at, slot.id) {
            *slot = review;
        }
    }
    let latest: Vec<&ReviewRecord> = latest.into_values().collect();
    let mut out = Vec::new();
    for (i, a) in latest.iter().enumerate() {
        for b in &latest[i + 1..] {
            let (Some(fa), Some(fb)) = (a.faithful, b.faithful) else {
                continue;
            };
            out.push(AgreementRecord {
                id: Uuid::new_v4(),
                subject: a.subject.clone(),
                prompt_version: a.prompt_version.clone(),
                review_a: a.id,
                review_b: b.id,
                provider_a: a.provider.clone(),
                provider_b: b.provider.clone(),
                faithful_a: fa,
                faithful_b: fb,
                agree: fa == fb,
                computed_at: now,
            });
        }
    }
    out
}
