//! A fake PISA, for tests only: `pisa.rs` includes it under `cfg(test)`, and the integration tests
//! include it from `tests/common`. Its checks never run Lean, so no build of qed-web serves it.
//! Search ranks a fixed list of names by shared words; a check passes unless the code contains
//! `sorry`, `admit` or `axiom`. Every answer says it is fake.

use async_trait::async_trait;

use super::{CheckRequest, Pisa, PisaError, PisaHealth, SearchHit};

pub struct FakePisa {
    names: Vec<(String, String)>,
}

impl FakePisa {
    /// A fake that searches these `(name, signature)` pairs.
    pub fn new(names: Vec<(String, String)>) -> Self {
        FakePisa { names }
    }
}

#[async_trait]
impl Pisa for FakePisa {
    async fn check(&self, req: CheckRequest) -> Result<serde_json::Value, PisaError> {
        let code = req.code;
        let mut reasons = Vec::new();
        let mut sorries = Vec::new();
        for (i, line) in code.lines().enumerate() {
            let words: Vec<&str> = line
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .collect();
            if words.contains(&"sorry") || words.contains(&"admit") {
                sorries.push(serde_json::json!({"goal": "⊢ (fake goal)", "pos": {"line": i + 1, "column": 0}}));
            }
            if line.trim_start().starts_with("axiom ") {
                reasons.push(format!("axiom: line {} declares an axiom", i + 1));
            }
        }
        if !sorries.is_empty() {
            reasons.push("axiom: the code uses sorryAx".into());
        }
        let ok = reasons.is_empty();
        let declarations: Vec<serde_json::Value> = code
            .lines()
            .filter_map(|l| {
                let t = l.trim_start();
                let rest = t.strip_prefix("theorem ").or_else(|| t.strip_prefix("lemma "))?;
                let name = rest.split_whitespace().next()?;
                Some(serde_json::json!({"name": name, "kind": "theorem", "status": if ok {"proved"} else {"sorry"}, "axioms": []}))
            })
            .collect();
        Ok(serde_json::json!({
            "ok": ok,
            "time": 0.01,
            "timing": {"queue": 0.0, "load": 0.0, "execution": 0.01, "tracing": 0.0, "verification": 0.0, "total": 0.01},
            "version": "fake-pisa",
            "messages": [],
            "sorries": sorries,
            "reasons": reasons,
            "declarations": declarations,
            "fake": "This answer comes from the fake PISA of QED's tests. Lean did not run."
        }))
    }

    async fn search(&self, text: &str, limit: u32) -> Result<Vec<SearchHit>, PisaError> {
        let words: Vec<String> = qed_core::read::search::words(text)
            .to_lowercase()
            .split_whitespace()
            .map(|w| w.to_string())
            .collect();
        if words.is_empty() {
            return Ok(vec![]);
        }
        let mut scored: Vec<(f64, &(String, String))> = self
            .names
            .iter()
            .filter_map(|e| {
                let hay = format!("{} {}", qed_core::read::search::words(&e.0), e.1).to_lowercase();
                let hits = words.iter().filter(|w| hay.contains(w.as_str())).count();
                (hits > 0).then_some((hits as f64 / words.len() as f64, e))
            })
            .collect();
        scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        Ok(scored
            .into_iter()
            .take(limit as usize)
            .map(|(score, (name, sig))| SearchHit {
                name: name.clone(),
                kind: Some("theorem".into()),
                library: Some("Mathlib".into()),
                module: None,
                signature: Some(sig.clone()),
                score: Some(score),
            })
            .collect())
    }

    async fn health(&self) -> PisaHealth {
        PisaHealth {
            reachable: true,
            status: Some("fake".into()),
            workers: Some(0),
            queued: Some(0),
            search_ready: Some(true),
            fake: true,
        }
    }

    fn is_fake(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn fake_check_flags_sorry() {
        let p = FakePisa::new(vec![]);
        let bad = p
            .check(CheckRequest {
                code: "theorem t : 1 = 1 := by sorry".into(),
                version: None,
                timeout: None,
            })
            .await
            .unwrap();
        assert_eq!(bad["ok"], false);
        let good = p
            .check(CheckRequest {
                code: "theorem t : 1 = 1 := rfl".into(),
                version: None,
                timeout: None,
            })
            .await
            .unwrap();
        assert_eq!(good["ok"], true);
        assert_eq!(good["declarations"][0]["name"], "t");
    }

    #[tokio::test]
    async fn fake_search_ranks_by_words() {
        let p = FakePisa::new(vec![
            ("Nat.Prime.two_le".into(), "2 ≤ p".into()),
            ("Real.exp_pos".into(), "0 < Real.exp x".into()),
        ]);
        let hits = p.search("prime two", 5).await.unwrap();
        assert_eq!(hits[0].name, "Nat.Prime.two_le");
    }
}
