//! A repeated check's key in #325's table (ADR 0056, decision 6, "Reuse"): the normalized spec of
//! the run kind `export`. #325's prefix adds the verifier, the environment's descriptor, the
//! policies and the library image's identity; for this kind the caller adds the library name
//! table's SHA-256 to it.

use serde_json::{Value, json};

use super::{Request, Subject, Target, Visibility};
use crate::canonical::{self, CanonicalError};

/// The schema of the normalized spec.
pub const SPEC_SCHEMA: &str = "qed.export-check-spec/v1";

/// Whether a request may take an answer from the table: only a private one that did not ask for a
/// fresh run. A request whose result would be public never does, as in #325.
pub fn may_take(request: &Request) -> bool {
    request.visibility == Visibility::Private && !request.fresh
}

/// Whether a sealed run of `request` may answer later requests: a private one, fresh or not.
pub fn may_answer(request: &Request) -> bool {
    request.visibility == Visibility::Private
}

/// The normalized spec of `request` once QED's reader wrote its canonical export
/// (`canonical_sha256`) and resolved a pair's target (`target_sha256`: the library constant's
/// `closure_sha256` or the statement entry's `entry_sha256`). The same export with other expected
/// names, another target, another namespace or another visibility has another spec.
pub fn spec(request: &Request, canonical_sha256: &str, target_sha256: Option<&str>) -> Value {
    let mut imports: Vec<&str> = request.imports.iter().map(|i| i.hash.as_str()).collect();
    imports.sort_unstable();
    imports.dedup();
    let asks = match &request.subject {
        Subject::Pair {
            target,
            expected,
            style,
        } => {
            let target = match target {
                Target::Library { name } => {
                    json!({"kind": "library", "name": name, "closure_sha256": target_sha256})
                }
                Target::Statement { entry_sha256 } => {
                    json!({"kind": "statement", "entry_sha256": entry_sha256})
                }
            };
            json!({"kind": "pair", "target": target, "expected": expected, "style": style})
        }
        Subject::Challenge { statements } => {
            json!({"kind": "challenge", "statements": statements})
        }
        Subject::Module => json!({"kind": "module"}),
    };
    json!({
        "schema": SPEC_SCHEMA,
        "kind": super::RUN_KIND,
        "environment": request.environment,
        "canonical_export_sha256": canonical_sha256,
        "module": request.module,
        "imports": imports,
        "asks": asks,
        "namespace": request.namespace,
        "visibility": request.visibility.as_str(),
    })
}

/// The SHA-256 of the canonical JSON of [`spec`].
pub fn spec_sha256(
    request: &Request,
    canonical_sha256: &str,
    target_sha256: Option<&str>,
) -> Result<String, CanonicalError> {
    canonical::sha256_of(&spec(request, canonical_sha256, target_sha256))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::export_check::tests::sample_request;
    use crate::export_check::{Import, KernelTime, Via};

    const CANONICAL: &str = "c0ffee";

    fn key(r: &Request) -> String {
        spec_sha256(r, CANONICAL, Some("aa")).unwrap()
    }

    #[test]
    fn only_a_private_request_that_is_not_fresh_takes_an_answer() {
        let mut r = sample_request();
        assert!(may_take(&r) && may_answer(&r));
        r.fresh = true;
        assert!(!may_take(&r));
        assert!(
            may_answer(&r),
            "a fresh private run still answers later requests"
        );
        r.fresh = false;
        r.visibility = Visibility::Public;
        assert!(!may_take(&r) && !may_answer(&r));
    }

    #[test]
    fn what_the_request_asks_is_in_the_key_and_how_it_came_is_not() {
        let base = sample_request();
        let k = key(&base);
        // How it came and how long its kernels may run change no verdict.
        let mut same = base.clone();
        same.via = Via::Batch;
        same.kernel_time = KernelTime::Batch;
        same.fresh = true;
        same.export.sha256 = "ff".repeat(32);
        same.export.bytes += 1;
        assert_eq!(key(&same), k);
        // Imports are a set of hashes; the order a header lists them in is not.
        let mut a = base.clone();
        a.imports = vec![
            Import {
                module: "A".into(),
                hash: "01".into(),
            },
            Import {
                module: "B".into(),
                hash: "02".into(),
            },
        ];
        let mut b = a.clone();
        b.imports.reverse();
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), k);
        // Everything a verdict or a binding rests on misses.
        let mut changes: Vec<Request> = Vec::new();
        let mut r = base.clone();
        r.environment = "v4.36.0-core".into();
        changes.push(r);
        let mut r = base.clone();
        r.module = "Other".into();
        changes.push(r);
        let mut r = base.clone();
        r.namespace = "lefttosolve/pr-2".into();
        changes.push(r);
        let mut r = base.clone();
        r.visibility = Visibility::Public;
        changes.push(r);
        let mut r = base.clone();
        if let Subject::Pair { expected, .. } = &mut r.subject {
            expected.reverse();
        }
        changes.push(r);
        let mut r = base.clone();
        if let Subject::Pair { style, .. } = &mut r.subject {
            *style = "other".into();
        }
        changes.push(r);
        let mut r = base.clone();
        r.subject = Subject::Module;
        changes.push(r);
        for (i, c) in changes.iter().enumerate() {
            assert_ne!(key(c), k, "change {i} kept the key");
        }
        assert_ne!(spec_sha256(&base, "other", Some("aa")).unwrap(), k);
        assert_ne!(spec_sha256(&base, CANONICAL, Some("bb")).unwrap(), k);
    }
}
