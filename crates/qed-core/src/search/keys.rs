//! The key format of statements and goals (ADR 0057, decision 2, "The key scheme";
//! docs/library-index.md, "Keys").
//!
//! A statement's conclusion is what is left of its type once its `∀` binders and hypotheses are
//! stripped. Its key path is the conclusion in preorder, one [`Key`] per node: a constant with its
//! number of explicit arguments, a wildcard for each bound variable of a theorem and for each
//! application of one, a local for each variable of a goal, literals as themselves. Instance and
//! implicit arguments are left out, since printed text does not show them. Each key says how many
//! children follow it ([`Key::arity`]), so a path is a tree without brackets.
//!
//! The library indexer (`deploy/lean/index/QedIndex.lean`) writes each key as a short string
//! ([`Key::encode`]), and the index stores a path as a `text[]` of them. The parser of printed goals
//! and the matcher of `find_lemmas` (ADR 0057, Work 4) read and write the same strings.
//!
//! | Key | String | Children |
//! | --- | --- | --- |
//! | [`Key::Star`] | `*` | 0 |
//! | [`Key::Local`] | `#` | 0 |
//! | [`Key::Other`] | `◾` | 0 |
//! | [`Key::Arrow`] | `→` | 2 |
//! | [`Key::Nat`] `2` | `n2` | 0 |
//! | [`Key::Str`] `"ab"` | `s"ab"` (the string as JSON) | 0 |
//! | [`Key::Const`] `LE.le`, 2 arguments | `c2:LE.le` | 2 |
//! | [`Key::Proj`] `Prod`, field 0, 1 argument | `p1:0:Prod` | 1 + 1 |

use std::collections::BTreeSet;
use std::fmt;

/// The most keys a path may have. The indexer writes no path for a longer statement (the same
/// bound as `maxKeys` in QedIndex.lean), so such a statement is never a candidate.
pub const MAX_KEYS: usize = 4096;

/// The most explicit arguments a key may count.
pub const MAX_ARGS: u16 = 4096;

/// One node of a statement or goal in preorder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Key {
    /// A bound variable of a theorem, or an application of one: it matches any one subterm.
    Star,
    /// A variable of a goal. Only a [`Key::Star`] of a theorem matches it.
    Local,
    /// Anything the scheme does not key: a `fun`, a `∀` whose body depends on its variable, a
    /// sort, a `let`.
    Other,
    /// A `∀` whose body does not depend on its variable, an implication: its domain, then its
    /// body.
    Arrow,
    /// A natural number literal, or a numeral as Lean elaborates it (`OfNat.ofNat _ 2 _`), in
    /// decimal digits.
    Nat(String),
    /// A string literal.
    Str(String),
    /// A constant applied to `args` explicit arguments, which follow it.
    Const { name: String, args: u16 },
    /// Field `index` of a structure `structure`, projected from the term that follows it and
    /// applied to `args` explicit arguments, which follow that term.
    Proj {
        structure: String,
        index: u32,
        args: u16,
    },
}

/// Why a key or a path does not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("the key {0:?} is not one QED reads")]
    Unknown(String),
    #[error("the path has {0} keys, more than {MAX_KEYS}")]
    TooLong(usize),
    #[error("the path is empty")]
    Empty,
    #[error("the path ends before the children of its key {0} are given")]
    Unfinished(usize),
    #[error("the path goes on past its first tree, at key {0}")]
    Trailing(usize),
}

impl Key {
    /// How many children follow the key in a path.
    pub fn arity(&self) -> usize {
        match self {
            Key::Star | Key::Local | Key::Other | Key::Nat(_) | Key::Str(_) => 0,
            Key::Arrow => 2,
            Key::Const { args, .. } => usize::from(*args),
            Key::Proj { args, .. } => 1 + usize::from(*args),
        }
    }

    /// The constant the key names, for a [`Key::Const`].
    pub fn constant(&self) -> Option<&str> {
        match self {
            Key::Const { name, .. } => Some(name),
            _ => None,
        }
    }

    /// The key as the index stores it.
    pub fn encode(&self) -> String {
        self.to_string()
    }

    /// Read a key as the index stores it.
    pub fn parse(s: &str) -> Result<Key, KeyError> {
        let unknown = || KeyError::Unknown(s.chars().take(200).collect());
        match s {
            "*" => return Ok(Key::Star),
            "#" => return Ok(Key::Local),
            "◾" => return Ok(Key::Other),
            "→" => return Ok(Key::Arrow),
            _ => {}
        }
        if let Some(digits) = s.strip_prefix('n') {
            let plain = !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'));
            return if plain {
                Ok(Key::Nat(digits.to_string()))
            } else {
                Err(unknown())
            };
        }
        if let Some(json) = s.strip_prefix('s') {
            return match serde_json::from_str::<serde_json::Value>(json) {
                Ok(serde_json::Value::String(v)) => Ok(Key::Str(v)),
                _ => Err(unknown()),
            };
        }
        if let Some(rest) = s.strip_prefix('c') {
            let (args, name) = rest.split_once(':').ok_or_else(unknown)?;
            let args = count(args).ok_or_else(unknown)?;
            if name.is_empty() {
                return Err(unknown());
            }
            return Ok(Key::Const {
                name: name.to_string(),
                args,
            });
        }
        if let Some(rest) = s.strip_prefix('p') {
            let (args, rest) = rest.split_once(':').ok_or_else(unknown)?;
            let (index, structure) = rest.split_once(':').ok_or_else(unknown)?;
            let args = count(args).ok_or_else(unknown)?;
            let index = digits(index)
                .and_then(|i| i.parse::<u32>().ok())
                .ok_or_else(unknown)?;
            if structure.is_empty() {
                return Err(unknown());
            }
            return Ok(Key::Proj {
                structure: structure.to_string(),
                index,
                args,
            });
        }
        Err(unknown())
    }
}

/// Decimal digits with no leading zero.
fn digits(s: &str) -> Option<&str> {
    (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) && (s == "0" || !s.starts_with('0')))
        .then_some(s)
}

/// A number of explicit arguments, at most [`MAX_ARGS`].
fn count(s: &str) -> Option<u16> {
    digits(s)?.parse::<u16>().ok().filter(|n| *n <= MAX_ARGS)
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Key::Star => f.write_str("*"),
            Key::Local => f.write_str("#"),
            Key::Other => f.write_str("◾"),
            Key::Arrow => f.write_str("→"),
            Key::Nat(n) => write!(f, "n{n}"),
            Key::Str(s) => write!(f, "s{}", serde_json::to_string(s).map_err(|_| fmt::Error)?),
            Key::Const { name, args } => write!(f, "c{args}:{name}"),
            Key::Proj {
                structure,
                index,
                args,
            } => write!(f, "p{args}:{index}:{structure}"),
        }
    }
}

/// Read a stored path: at most [`MAX_KEYS`] keys that make exactly one tree in preorder.
pub fn parse_path<S: AsRef<str>>(keys: &[S]) -> Result<Vec<Key>, KeyError> {
    if keys.len() > MAX_KEYS {
        return Err(KeyError::TooLong(keys.len()));
    }
    let path = keys
        .iter()
        .map(|k| Key::parse(k.as_ref()))
        .collect::<Result<Vec<_>, _>>()?;
    check_tree(&path)?;
    Ok(path)
}

/// Check that `path` is exactly one tree in preorder: every key's children follow it, and nothing
/// follows the tree.
pub fn check_tree(path: &[Key]) -> Result<(), KeyError> {
    if path.is_empty() {
        return Err(KeyError::Empty);
    }
    // Subterms still to read: starts at the root.
    let mut open = 1usize;
    for (i, k) in path.iter().enumerate() {
        if open == 0 {
            return Err(KeyError::Trailing(i));
        }
        open = open - 1 + k.arity();
    }
    if open > 0 {
        return Err(KeyError::Unfinished(path.len()));
    }
    Ok(())
}

/// Just past the subterm of `path` that starts at `at`, for a path [`check_tree`] accepts.
pub fn subterm_end(path: &[Key], at: usize) -> usize {
    let mut open = 1usize;
    let mut i = at;
    while open > 0 && i < path.len() {
        open = open - 1 + path[i].arity();
        i += 1;
    }
    i
}

/// The path as the index stores it.
pub fn encode_path(path: &[Key]) -> Vec<String> {
    path.iter().map(Key::encode).collect()
}

/// The head symbol of a path: the constant of its first key, if that is a [`Key::Const`].
pub fn head(path: &[Key]) -> Option<&str> {
    path.first().and_then(Key::constant)
}

/// The constants a path names, sorted.
pub fn constants(path: &[Key]) -> BTreeSet<&str> {
    path.iter().filter_map(Key::constant).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(name: &str, args: u16) -> Key {
        Key::Const {
            name: name.into(),
            args,
        }
    }

    #[test]
    fn every_key_reads_back_as_written() {
        let keys = [
            Key::Star,
            Key::Local,
            Key::Other,
            Key::Arrow,
            Key::Nat("0".into()),
            Key::Nat("18446744073709551617".into()),
            Key::Str("a \"b\"\n∑".into()),
            c("LE.le", 2),
            c("Finset.«term∑_∈_,_»", 0),
            c("a:b", 1),
            Key::Proj {
                structure: "Prod".into(),
                index: 1,
                args: 0,
            },
        ];
        for k in keys {
            let s = k.encode();
            assert_eq!(Key::parse(&s), Ok(k.clone()), "{s}");
        }
        assert_eq!(c("LE.le", 2).encode(), "c2:LE.le");
        assert_eq!(Key::Nat("2".into()).encode(), "n2");
        assert_eq!(Key::Str("x".into()).encode(), "s\"x\"");
    }

    #[test]
    fn malformed_keys_are_refused() {
        for bad in [
            "",
            "c",
            "c:Nat",
            "c2:",
            "cx:Nat",
            "c02:Nat",
            "c5000:Nat",
            "n",
            "n01",
            "n2a",
            "s",
            "sabc",
            "s1",
            "p1:Prod",
            "p1:0:",
            "p1:x:Prod",
            "?",
            "**",
        ] {
            assert!(Key::parse(bad).is_err(), "{bad:?} reads");
        }
    }

    #[test]
    fn a_path_is_exactly_one_tree() {
        // 2 ≤ p
        let ok = parse_path(&["c2:LE.le", "n2", "*"]).unwrap();
        assert_eq!(head(&ok), Some("LE.le"));
        assert_eq!(constants(&ok).into_iter().collect::<Vec<_>>(), ["LE.le"]);
        assert_eq!(
            parse_path(&["c2:LE.le", "n2"]),
            Err(KeyError::Unfinished(2))
        );
        assert_eq!(parse_path(&["*", "*"]), Err(KeyError::Trailing(1)));
        assert_eq!(parse_path::<&str>(&[]), Err(KeyError::Empty));
        let long = vec!["*"; MAX_KEYS + 1];
        assert_eq!(parse_path(&long), Err(KeyError::TooLong(MAX_KEYS + 1)));
        // A projection reads the term it projects, then its arguments.
        assert!(parse_path(&["p1:0:Prod", "*", "n1"]).is_ok());
        assert!(parse_path(&["p1:0:Prod", "*"]).is_err());
        // An implication has two children.
        assert!(parse_path(&["→", "*", "c0:False"]).is_ok());
    }

    #[test]
    fn subterms_end_where_their_children_do() {
        // a + b = c * d
        let p = parse_path(&["c2:Eq", "c2:HAdd.hAdd", "*", "*", "c2:HMul.hMul", "*", "*"]).unwrap();
        assert_eq!(subterm_end(&p, 0), 7);
        assert_eq!(subterm_end(&p, 1), 4);
        assert_eq!(subterm_end(&p, 4), 7);
        assert_eq!(subterm_end(&p, 2), 3);
        assert_eq!(encode_path(&p)[1], "c2:HAdd.hAdd");
    }

    #[test]
    fn a_deep_path_is_read_without_recursion() {
        // ¬¬…¬p, as deep as a path may be.
        let mut keys = vec!["c1:Not"; MAX_KEYS - 1];
        keys.push("*");
        let p = std::thread::Builder::new()
            .stack_size(64 * 1024)
            .spawn(move || parse_path(&keys).map(|p| p.len()))
            .unwrap()
            .join()
            .unwrap();
        assert_eq!(p, Ok(MAX_KEYS));
    }
}
