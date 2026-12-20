//! The describe lines the export step writes beside an export: one JSON object per own
//! declaration, with its name's parts, its module, its line, its docstring and the binders of its
//! type (`qed-export --describe-out`). The verifier reads them from a file (`qed-verify`,
//! `analysis::read_described`); the course's check in the browser gets them from Lean in the tab.
//! Both read them with [`read`], within the same bounds.

use serde::{Deserialize, Serialize};

/// A binder of a declaration's type as the exporter read it from the environment: its name and its
/// kind (0 default, 1 implicit, 2 strict implicit, 3 instance), in pre-order. The verifier's
/// printer shows it (`qed-verify`, `pretty`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binder {
    pub name: String,
    pub kind: u8,
}

/// The binder kind of an exporter's `binderInfo` string.
pub fn binder_kind(s: &str) -> Option<u8> {
    Some(match s {
        "default" => 0,
        "implicit" => 1,
        "strictImplicit" => 2,
        "instImplicit" => 3,
        _ => return None,
    })
}

/// What the export step wrote beside the export for one own declaration
/// (`qed-export --describe-out`): its name's parts, its module, its position, its docstring and the
/// binders of its type. The export step runs no code the modules registered; QED still treats these
/// lines as data: a name must be a constant of the export, and the statement text comes from the
/// export (`qed-verify`, `pretty`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Described {
    #[serde(default, deserialize_with = "bounded_parts")]
    pub parts: Vec<serde_json::Value>,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub line: u64,
    #[serde(default)]
    pub doc: Option<String>,
    #[serde(default, deserialize_with = "bounded_binders")]
    pub binders: Option<Vec<(String, String)>>,
}

/// A name's parts, refused past [`MAX_NAME_PARTS`] before more are read.
fn bounded_parts<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Vec<serde_json::Value>, D::Error> {
    struct Parts;
    impl<'de> serde::de::Visitor<'de> for Parts {
        type Value = Vec<serde_json::Value>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "a list of name parts")
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut s: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(v) = s.next_element::<serde_json::Value>()? {
                if out.len() == MAX_NAME_PARTS {
                    return Err(serde::de::Error::custom(format!(
                        "a name with more than {MAX_NAME_PARTS} parts"
                    )));
                }
                out.push(v);
            }
            Ok(out)
        }
    }
    d.deserialize_seq(Parts)
}

/// A type's binders, each name cut to [`MAX_BINDER_NAME`] characters as it is read; past
/// [`MAX_BINDERS`] the rest are skipped unread and the type keeps none.
fn bounded_binders<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<Option<Vec<(String, String)>>, D::Error> {
    struct Binders;
    impl<'de> serde::de::Visitor<'de> for Binders {
        type Value = Option<Vec<(String, String)>>;
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            write!(f, "a list of binders or null")
        }
        fn visit_none<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(None)
        }
        fn visit_some<D: serde::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
            d.deserialize_seq(self)
        }
        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut s: A,
        ) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some((mut name, kind)) = s.next_element::<(String, String)>()? {
                if out.len() == MAX_BINDERS {
                    while s.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                    return Ok(None);
                }
                if let Some((i, _)) = name.char_indices().nth(MAX_BINDER_NAME) {
                    name.truncate(i);
                    name.shrink_to_fit();
                }
                out.push((name, kind));
            }
            Ok(Some(out))
        }
    }
    d.deserialize_option(Binders)
}

/// Longest line of a describe file QED reads.
pub const MAX_DESCRIBE_LINE: usize = 8 << 20;
/// Largest describe file QED reads.
pub const MAX_DESCRIBE_BYTES: u64 = 64 << 20;
/// Most parts a declaration's name may have.
pub const MAX_NAME_PARTS: usize = 256;
/// Longest binder name QED keeps, in characters.
pub const MAX_BINDER_NAME: usize = 256;
/// Longest docstring QED keeps; a longer one is cut at a character boundary and marked.
pub const MAX_DOC_BYTES: usize = 16 << 10;
/// Most binders QED takes for one type.
pub const MAX_BINDERS: usize = 4096;

impl Described {
    /// The declaration's name as the export parser writes it, from its parts.
    pub fn name(&self) -> Option<String> {
        crate::export::name_from_parts(&self.parts)
    }

    /// The type's own binders, when the exporter wrote them all and they read as binders.
    pub fn own_binders(&self) -> Option<Vec<Binder>> {
        let b = self.binders.as_ref()?;
        if b.len() > MAX_BINDERS {
            return None;
        }
        b.iter()
            .map(|(n, k)| {
                Some(Binder {
                    name: n.chars().take(MAX_BINDER_NAME).collect(),
                    kind: binder_kind(k)?,
                })
            })
            .collect()
    }
}

/// Read describe lines from `r`: line by line, each line bounded, the whole at most `max_bytes`,
/// every docstring cut to [`MAX_DOC_BYTES`]. What it keeps of each line is bounded too: binder
/// names are cut, and a type with more binders than QED takes keeps none. A line that does not
/// parse is an error: the lines say which declarations the run lists, so they are read whole or
/// not at all.
pub fn read(mut r: impl std::io::BufRead, max_bytes: u64) -> Result<Vec<Described>, String> {
    use std::io::{BufRead, Read};
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut line = 0u64;
    let mut total = 0u64;
    loop {
        buf.clear();
        let n = std::io::Read::by_ref(&mut r)
            .take(MAX_DESCRIBE_LINE as u64 + 1)
            .read_until(b'\n', &mut buf)
            .map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        line += 1;
        total += n as u64;
        if total > max_bytes {
            return Err(format!(
                "the declaration list is larger than {} MiB",
                max_bytes >> 20
            ));
        }
        if n > MAX_DESCRIBE_LINE {
            return Err(format!(
                "line {line} of the declaration list is longer than {MAX_DESCRIBE_LINE} bytes"
            ));
        }
        if buf.iter().all(|b| b.is_ascii_whitespace()) {
            continue;
        }
        let mut d: Described = serde_json::from_slice(&buf)
            .map_err(|e| format!("line {line} of the declaration list does not parse: {e}"))?;
        if let Some(doc) = d.doc.as_mut() {
            cut_doc(doc);
        }
        out.push(d);
    }
    Ok(out)
}

/// Cut a docstring to [`MAX_DOC_BYTES`] at a character boundary, and say so.
pub fn cut_doc(doc: &mut String) {
    if doc.len() <= MAX_DOC_BYTES {
        return;
    }
    let mut end = MAX_DOC_BYTES;
    while !doc.is_char_boundary(end) {
        end -= 1;
    }
    doc.truncate(end);
    doc.push_str("\n\n[QED shows the first 16 KiB of this docstring.]");
    doc.shrink_to_fit();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_all(text: &str, max: u64) -> Result<Vec<Described>, String> {
        read(text.as_bytes(), max)
    }

    #[test]
    fn describe_lines_are_read_with_bounds() {
        let big = "x".repeat(MAX_DOC_BYTES * 4);
        let d = read_all(
            &format!(
                "{{\"parts\":[\"A\",\"b\"],\"module\":\"A\",\"line\":3,\"doc\":\"{big}\",\"binders\":[[\"n\",\"default\"]]}}\n\n{{\"parts\":[\"Edge\",\"théorème de l'addition\",1]}}\n"
            ),
            MAX_DESCRIBE_BYTES,
        )
        .unwrap();
        assert_eq!(d.len(), 2, "a blank line is skipped");
        assert_eq!(d[0].name().as_deref(), Some("A.b"));
        assert_eq!((d[0].module.as_str(), d[0].line), ("A", 3));
        assert!(d[0].doc.as_ref().unwrap().len() < MAX_DOC_BYTES + 64);
        assert_eq!(
            d[0].own_binders().unwrap(),
            vec![Binder {
                name: "n".into(),
                kind: 0
            }]
        );
        assert_eq!(
            d[1].name().as_deref(),
            Some("Edge.«théorème de l'addition».1")
        );
        // What is kept of a line is bounded, whatever the line holds.
        let many = vec![r#"["a","default"]"#; MAX_BINDERS + 1].join(",");
        let long = "n".repeat(10_000);
        let d = read_all(
            &format!(
                "{{\"parts\":[\"A\"],\"binders\":[{many}]}}\n{{\"parts\":[\"B\"],\"binders\":[[\"{long}\",\"default\"]]}}"
            ),
            MAX_DESCRIBE_BYTES,
        )
        .unwrap();
        assert_eq!(d[0].binders, None);
        assert_eq!(
            d[1].own_binders().unwrap()[0].name.chars().count(),
            MAX_BINDER_NAME
        );
        let deep = vec!["1"; MAX_NAME_PARTS + 1].join(",");
        assert!(
            read_all(&format!("{{\"parts\":[{deep}]}}\n"), MAX_DESCRIBE_BYTES)
                .unwrap_err()
                .contains("parts")
        );
        let lines = "{\"parts\":[\"A\"]}\n".repeat(100);
        assert_eq!(read_all(&lines, 2000).unwrap().len(), 100);
        assert!(read_all(&lines, 1000).unwrap_err().contains("larger"));
        assert!(
            read_all("{\"parts\":[\"A\"]}\nnot json\n", MAX_DESCRIBE_BYTES)
                .unwrap_err()
                .starts_with("line 2 of the declaration list does not parse")
        );
        assert!(
            read_all(&"x".repeat(MAX_DESCRIBE_LINE + 2), MAX_DESCRIBE_BYTES)
                .unwrap_err()
                .contains("longer")
        );
    }

    #[test]
    fn binder_kinds_are_the_exporters_four() {
        let kinds: Vec<Option<u8>> = ["default", "implicit", "strictImplicit", "instImplicit", "x"]
            .into_iter()
            .map(binder_kind)
            .collect();
        assert_eq!(kinds, [Some(0), Some(1), Some(2), Some(3), None]);
    }
}
