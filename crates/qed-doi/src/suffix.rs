//! DOI suffixes and DOI syntax.
//!
//! A QED suffix reads `qed.2612.k7q2m`: the namespace, the year and month of minting, and five
//! characters of Crockford base 32 drawn from the operating system's random source. Nothing in it
//! names the entry, because names change and a DOI does not.

use chrono::{DateTime, Datelike, Utc};

use crate::error::DoiError;

/// Crockford base 32 in lower case: digits and letters without i, l, o and u.
pub const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

pub const NAMESPACE: &str = "qed";

/// Random characters in each suffix: 32^5 = 33,554,432 suffixes a month.
pub const RANDOM_CHARS: usize = 5;

/// A fresh suffix for `now`'s month.
pub fn doi_suffix(now: DateTime<Utc>) -> Result<String, DoiError> {
    let mut bytes = [0u8; RANDOM_CHARS];
    getrandom::fill(&mut bytes).map_err(|e| DoiError::Randomness(e.to_string()))?;
    Ok(suffix_from_bytes(now, bytes))
}

/// The suffix these random bytes give. 256 is a multiple of 32, so the low five bits of a uniform
/// byte are a uniform character.
fn suffix_from_bytes(now: DateTime<Utc>, bytes: [u8; RANDOM_CHARS]) -> String {
    let random: String = bytes
        .iter()
        .map(|b| char::from(ALPHABET[usize::from(b & 0x1f)]))
        .collect();
    format!("{NAMESPACE}.{}.{random}", month_code(now))
}

/// `2612` for December 2026.
pub fn month_code(now: DateTime<Utc>) -> String {
    format!("{:02}{:02}", now.year().rem_euclid(100), now.month())
}

/// Whether `value` is a DOI this registry could have minted: `10.`, four to nine digits, a slash,
/// and a lower-case suffix of letters, digits, `.`, `_` and `-` that starts with a letter or digit.
pub fn is_doi(value: &str) -> bool {
    let Some((prefix, suffix)) = value.split_once('/') else {
        return false;
    };
    is_prefix(prefix)
        && suffix
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && suffix.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-')
        })
}

/// Whether `value` is a QED suffix of the current shape, `qed.YYMM.xxxxx`.
pub fn is_qed_suffix(value: &str) -> bool {
    let mut parts = value.split('.');
    let (Some(ns), Some(month), Some(random), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let month_ok = month.len() == 4
        && month.bytes().all(|b| b.is_ascii_digit())
        && matches!(month[2..].parse::<u8>(), Ok(1..=12));
    ns == NAMESPACE
        && month_ok
        && random.len() == RANDOM_CHARS
        && random.bytes().all(|b| ALPHABET.contains(&b))
}

/// `10.` and four to nine digits.
pub fn is_prefix(value: &str) -> bool {
    value.strip_prefix("10.").is_some_and(|digits| {
        (4..=9).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
    })
}

/// A DOI of any registrant, as a related work names it. Accepts `doi:` and `https://doi.org/`
/// forms and returns the bare DOI. DOIs compare without regard to case, so the case is kept.
pub fn parse_related_doi(value: &str) -> Result<String, DoiError> {
    let trimmed = value.trim();
    let bare = [
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "doi:",
    ]
    .iter()
    .find_map(|p| {
        trimmed
            .get(..p.len())
            .filter(|head| head.eq_ignore_ascii_case(p))
            .map(|_| &trimmed[p.len()..])
    })
    .unwrap_or(trimmed);
    let valid = bare.split_once('/').is_some_and(|(prefix, suffix)| {
        is_registrant_prefix(prefix)
            && !suffix.is_empty()
            && !suffix.chars().any(|c| c.is_whitespace() || c.is_control())
    });
    if valid {
        Ok(bare.to_string())
    } else {
        Err(DoiError::NotADoi {
            value: value.to_string(),
        })
    }
}

/// `10.1000` or a subdivided prefix such as `10.1000.10`.
fn is_registrant_prefix(prefix: &str) -> bool {
    prefix.strip_prefix("10.").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The DOI arXiv registers for a paper: `10.48550/arXiv.2308.07915`. The version (`v2`) is
/// dropped, because arXiv's DOI names the paper and not one of its versions.
pub fn arxiv_doi(id: &str) -> Result<String, DoiError> {
    let raw = id.trim();
    let bare = raw
        .strip_prefix("arXiv:")
        .or_else(|| raw.strip_prefix("arxiv:"))
        .unwrap_or(raw);
    let unversioned = strip_version(bare);
    if is_new_arxiv_id(unversioned) || is_old_arxiv_id(unversioned) {
        Ok(format!("10.48550/arXiv.{unversioned}"))
    } else {
        Err(DoiError::NotAnArxivId {
            value: id.to_string(),
        })
    }
}

fn strip_version(id: &str) -> &str {
    match id.rfind('v') {
        Some(i) if i > 0 && i + 1 < id.len() && id[i + 1..].bytes().all(|b| b.is_ascii_digit()) => {
            &id[..i]
        }
        _ => id,
    }
}

/// `2308.07915` (since 2015) or `0704.0001` (2007 to 2014).
fn is_new_arxiv_id(id: &str) -> bool {
    let Some((yymm, number)) = id.split_once('.') else {
        return false;
    };
    yymm.len() == 4
        && yymm.bytes().all(|b| b.is_ascii_digit())
        && (4..=5).contains(&number.len())
        && number.bytes().all(|b| b.is_ascii_digit())
}

/// `math/0601001` or `math.NT/0601001`, before April 2007.
fn is_old_arxiv_id(id: &str) -> bool {
    let Some((archive, number)) = id.split_once('/') else {
        return false;
    };
    let (name, class) = match archive.split_once('.') {
        Some((name, class)) => (name, Some(class)),
        None => (archive, None),
    };
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && class.is_none_or(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()))
        && number.len() == 7
        && number.bytes().all(|b| b.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn december() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, 2, 18, 42, 0).unwrap()
    }

    #[test]
    fn suffix_names_the_month_and_five_crockford_characters() {
        for _ in 0..200 {
            let suffix = doi_suffix(december()).unwrap();
            assert!(suffix.starts_with("qed.2612."), "{suffix}");
            assert_eq!(suffix.len(), "qed.2612.".len() + 5);
            assert!(is_qed_suffix(&suffix), "{suffix}");
            assert!(is_doi(&format!("10.82995/{suffix}")));
            for c in suffix["qed.2612.".len()..].chars() {
                assert!(!matches!(c, 'i' | 'l' | 'o' | 'u'), "{suffix}");
            }
        }
    }

    #[test]
    fn alphabet_is_crockford_base_32() {
        assert_eq!(ALPHABET.len(), 32);
        let mut sorted = ALPHABET.to_vec();
        sorted.dedup();
        assert_eq!(sorted.len(), 32, "no character twice");
        for excluded in b"ilou" {
            assert!(!ALPHABET.contains(excluded));
        }
    }

    #[test]
    fn every_byte_maps_into_the_alphabet_evenly() {
        let mut counts = [0u32; 32];
        for b in 0..=255u8 {
            let s = suffix_from_bytes(december(), [b; 5]);
            let c = s.as_bytes()[s.len() - 1];
            let i = ALPHABET.iter().position(|a| *a == c).unwrap();
            counts[i] += 1;
        }
        assert!(counts.iter().all(|c| *c == 8), "{counts:?}");
        assert_eq!(
            suffix_from_bytes(december(), [0, 1, 31, 32, 255]),
            "qed.2612.01z0z"
        );
    }

    #[test]
    fn suffixes_differ_between_draws() {
        let draws: std::collections::BTreeSet<String> =
            (0..1000).map(|_| doi_suffix(december()).unwrap()).collect();
        // Two equal draws among 1,000 happen with probability below 1.5%; three would mean a broken
        // random source.
        assert!(draws.len() >= 998, "{}", draws.len());
    }

    #[test]
    fn january_and_two_digit_years() {
        let jan = Utc.with_ymd_and_hms(2030, 1, 31, 0, 0, 0).unwrap();
        assert_eq!(month_code(jan), "3001");
    }

    #[test]
    fn is_doi_accepts_only_what_qed_mints() {
        assert!(is_doi("10.82995/qed.2612.k7q2m"));
        assert!(is_doi("10.1234/a"));
        assert!(!is_doi("10.82995/Qed.2612.K7Q2M"), "upper case");
        assert!(!is_doi("10.82995/.qed"), "starts with a dot");
        assert!(!is_doi("10.123/qed.2612.k7q2m"), "prefix too short");
        assert!(!is_doi("11.82995/qed.2612.k7q2m"));
        assert!(!is_doi("10.82995/qed 2612"));
        assert!(!is_doi("10.82995"));
        assert!(!is_doi("not a doi"));
    }

    #[test]
    fn qed_suffix_shape() {
        assert!(is_qed_suffix("qed.2612.k7q2m"));
        assert!(!is_qed_suffix("qed.2613.k7q2m"), "month 13");
        assert!(!is_qed_suffix("qed.2612.k7q2"), "four characters");
        assert!(!is_qed_suffix("qed.2612.k7q2u"), "u is not Crockford");
        assert!(!is_qed_suffix("sh.2612.k7q2m"));
        assert!(!is_qed_suffix("qed.2612.k7q2m.x"));
    }

    #[test]
    fn related_dois_in_their_usual_forms() {
        assert_eq!(
            parse_related_doi("https://doi.org/10.1038/s41586-024-07107-7").unwrap(),
            "10.1038/s41586-024-07107-7"
        );
        assert_eq!(
            parse_related_doi("doi:10.4007/annals.2014.179.3.7").unwrap(),
            "10.4007/annals.2014.179.3.7"
        );
        assert_eq!(parse_related_doi("DOI:10.1000/ABC").unwrap(), "10.1000/ABC");
        assert_eq!(
            parse_related_doi("10.1000.10/x(y)").unwrap(),
            "10.1000.10/x(y)"
        );
        assert!(parse_related_doi("10.1000/").is_err());
        assert!(parse_related_doi("10.1000/a b").is_err());
        assert!(parse_related_doi("https://example.org/10.1000/x").is_err());
        assert_eq!(parse_related_doi("x").unwrap_err().code(), "not_a_doi");
    }

    #[test]
    fn arxiv_ids_become_arxiv_dois() {
        assert_eq!(
            arxiv_doi("2308.07915").unwrap(),
            "10.48550/arXiv.2308.07915"
        );
        assert_eq!(
            arxiv_doi("arXiv:2308.07915v3").unwrap(),
            "10.48550/arXiv.2308.07915"
        );
        assert_eq!(arxiv_doi("0704.0001").unwrap(), "10.48550/arXiv.0704.0001");
        assert_eq!(
            arxiv_doi("math/0601001v2").unwrap(),
            "10.48550/arXiv.math/0601001"
        );
        assert_eq!(
            arxiv_doi("math.NT/0601001").unwrap(),
            "10.48550/arXiv.math.NT/0601001"
        );
        assert_eq!(
            arxiv_doi("hep-th/9901001").unwrap(),
            "10.48550/arXiv.hep-th/9901001"
        );
        assert!(arxiv_doi("2308.079").is_err());
        assert!(arxiv_doi("v2").is_err());
        assert!(arxiv_doi("https://arxiv.org/abs/2308.07915").is_err());
        assert_eq!(arxiv_doi("nope").unwrap_err().code(), "not_an_arxiv_id");
    }
}
