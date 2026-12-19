//! Retrieval metrics over the rank of each query's first answer.

/// Ranks past this count as not found, whatever a search returned.
pub const COUNTED: usize = 50;

/// Averages over queries. A query is found at `k` when an answer is among its first `k` hits;
/// MRR is the mean of 1 / rank; nDCG@10 is 1 / log2(rank + 1) within the first 10, the best
/// ranking for a query with one relevant hit being 1.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Metrics {
    pub queries: usize,
    pub r1: f64,
    pub r5: f64,
    pub r10: f64,
    pub r50: f64,
    pub mrr: f64,
    pub ndcg10: f64,
}

impl Metrics {
    /// Add one query by the rank of its first answer, from 1.
    pub fn add(&mut self, rank: Option<usize>) {
        self.queries += 1;
        let Some(r) = rank.filter(|r| (1..=COUNTED).contains(r)) else {
            return;
        };
        let within = |k: usize| if r <= k { 1.0 } else { 0.0 };
        self.r1 += within(1);
        self.r5 += within(5);
        self.r10 += within(10);
        self.r50 += within(50);
        self.mrr += 1.0 / r as f64;
        if r <= 10 {
            self.ndcg10 += 1.0 / (r as f64 + 1.0).log2();
        }
    }

    /// The averages.
    pub fn finish(mut self) -> Metrics {
        let n = self.queries.max(1) as f64;
        for v in [
            &mut self.r1,
            &mut self.r5,
            &mut self.r10,
            &mut self.r50,
            &mut self.mrr,
            &mut self.ndcg10,
        ] {
            *v /= n;
        }
        self
    }

    /// Half the width of a 95% interval for R@10 (normal approximation): how far a second sample
    /// of this size could land by chance.
    pub fn r10_margin(&self) -> f64 {
        let n = self.queries.max(1) as f64;
        1.96 * (self.r10 * (1.0 - self.r10) / n).sqrt()
    }
}

/// The rank, from 1, of the first hit that is one of `answers`.
pub fn rank(hits: &[String], answers: &[String]) -> Option<usize> {
    hits.iter().position(|h| answers.contains(h)).map(|p| p + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn averages_over_queries() {
        let mut m = Metrics::default();
        m.add(Some(1));
        m.add(Some(4));
        m.add(None);
        m.add(Some(60));
        let m = m.finish();
        assert_eq!(m.queries, 4);
        assert!(close(m.r1, 0.25));
        assert!(close(m.r5, 0.5));
        assert!(close(m.r50, 0.5));
        assert!(close(m.mrr, 1.25 / 4.0));
        assert!(close(m.ndcg10, (1.0 + 1.0 / 5f64.log2()) / 4.0));
        assert!(m.r10_margin() > 0.0);
    }

    #[test]
    fn rank_is_the_first_answer() {
        let hits: Vec<String> = ["a", "b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(rank(&hits, &["c".into(), "b".into()]), Some(2));
        assert_eq!(rank(&hits, &["z".into()]), None);
        assert_eq!(rank(&hits, &[]), None);
    }
}
