//! The licences QED recognises by their text. A recognised licence names the terms under which a
//! page shows a repository's statements and serves its files. It decides nothing about a verdict.
//!
//! A text is a licence QED recognises only when all of it is that licence: it matches the
//! licence's SPDX template (the SPDX License List's matching guidelines, with its variable parts
//! and optional parts) after letter case, quotes, dashes, brackets, white space, URLs and the Free
//! Software Foundation's addresses are made uniform, and nothing is left over but copyright lines
//! and a title. A text that holds a licence and more,
//! such as another licence or a clause that takes a right away, is no licence QED recognises. An
//! `SPDX-License-Identifier` line counts when it names exactly one recognised licence and the rest
//! of the file is that licence's text or only copyright lines.

use std::borrow::Cow;
use std::sync::LazyLock;

use regex::bytes::{Regex, RegexBuilder};

/// The files QED reads a repository's licence from, at its root, in this order.
pub const LICENCE_FILES: [&str; 5] = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENCE", "COPYING"];
/// The files QED reads a repository's notice from, at its root, in this order.
pub const NOTICE_FILES: [&str; 3] = ["NOTICE", "NOTICE.md", "NOTICE.txt"];
/// The largest licence file QED reads.
pub const MAX_LICENCE_BYTES: usize = 1 << 20;
/// The largest notice QED reads and shows.
pub const MAX_NOTICE_BYTES: usize = 64 << 10;

/// A licence QED recognises: its SPDX identifier as QED names it, the forms an identifier line may
/// use, and its SPDX template.
struct Known {
    spdx: &'static str,
    forms: &'static [&'static str],
    template: &'static str,
}

/// The templates are the SPDX License List's (`github.com/spdx/license-list-data`, `template/`),
/// unchanged; the SPDX License List is the Linux Foundation's and its contributors'.
const KNOWN: [Known; 14] = [
    Known {
        spdx: "MIT",
        forms: &["MIT"],
        template: include_str!("licence/templates/MIT.template.txt"),
    },
    Known {
        spdx: "Apache-2.0",
        forms: &["Apache-2.0"],
        template: include_str!("licence/templates/Apache-2.0.template.txt"),
    },
    Known {
        spdx: "BSD-2-Clause",
        forms: &["BSD-2-Clause"],
        template: include_str!("licence/templates/BSD-2-Clause.template.txt"),
    },
    Known {
        spdx: "BSD-3-Clause",
        forms: &["BSD-3-Clause"],
        template: include_str!("licence/templates/BSD-3-Clause.template.txt"),
    },
    Known {
        spdx: "ISC",
        forms: &["ISC"],
        template: include_str!("licence/templates/ISC.template.txt"),
    },
    Known {
        spdx: "MPL-2.0",
        forms: &["MPL-2.0"],
        template: include_str!("licence/templates/MPL-2.0.template.txt"),
    },
    Known {
        spdx: "GPL-2.0",
        forms: &["GPL-2.0", "GPL-2.0-only", "GPL-2.0-or-later"],
        template: include_str!("licence/templates/GPL-2.0-only.template.txt"),
    },
    Known {
        spdx: "GPL-3.0",
        forms: &["GPL-3.0", "GPL-3.0-only", "GPL-3.0-or-later"],
        template: include_str!("licence/templates/GPL-3.0-only.template.txt"),
    },
    Known {
        spdx: "LGPL-2.1",
        forms: &["LGPL-2.1", "LGPL-2.1-only", "LGPL-2.1-or-later"],
        template: include_str!("licence/templates/LGPL-2.1-only.template.txt"),
    },
    Known {
        spdx: "LGPL-3.0",
        forms: &["LGPL-3.0", "LGPL-3.0-only", "LGPL-3.0-or-later"],
        template: include_str!("licence/templates/LGPL-3.0-only.template.txt"),
    },
    Known {
        spdx: "AGPL-3.0",
        forms: &["AGPL-3.0", "AGPL-3.0-only", "AGPL-3.0-or-later"],
        template: include_str!("licence/templates/AGPL-3.0-only.template.txt"),
    },
    Known {
        spdx: "CC0-1.0",
        forms: &["CC0-1.0"],
        template: include_str!("licence/templates/CC0-1.0.template.txt"),
    },
    Known {
        spdx: "CC-BY-4.0",
        forms: &["CC-BY-4.0"],
        template: include_str!("licence/templates/CC-BY-4.0.template.txt"),
    },
    Known {
        spdx: "Unlicense",
        forms: &["Unlicense"],
        template: include_str!("licence/templates/Unlicense.template.txt"),
    },
];

/// Each known licence's template as one expression over normalised text; `None` for one that does
/// not compile, which then matches nothing (a test compiles them all).
static MATCHERS: LazyLock<Vec<Option<Regex>>> = LazyLock::new(|| {
    KNOWN
        .iter()
        .map(|k| template_regex(&template_of(k)))
        .collect()
});

/// Copyright notices, where a template has its copyright line: whole lines that start as a
/// copyright notice does, each of which may run on to one short line, so that no other text
/// passes for one.
const COPYRIGHT_LINES: &str =
    r"(?:(?:copyright|\(c\)|all rights reserved)[^\n]{0,300}(?:\n|$)(?:[^\n]{1,100}(?:\n|$))?\s*)*";
/// What [`normalise`] writes for each of the addresses the Free Software Foundation has used in
/// its licences.
const FSF_ADDRESS: &str = "<free software foundation address>";
/// A URL whose path ends in `/`, and what follows it. The end of a text is no URL's end: a
/// template's text can stop inside a URL that a variable part continues, so a template's URL that
/// ends a piece of its text keeps its `/`, and the expression makes it optional.
static URL_SLASH: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r#"(http://[^\s<>()"]*?)/+([.,;]?[\s<>()"])"#).ok());
/// The Free Software Foundation's addresses, as normalised text: its street addresses since 1989
/// and its web address.
static FSF_ADDRESSES: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(concat!(
        r"(?:51\s+franklin\s+st(?:reet|\.)?|59\s+temple\s+place",
        r"|675\s+mass(?:achusetts)?\s+ave(?:nue|\.)?)",
        r"(?:\s*,?\s*-?\s*(?:fifth\s+floor|suite\s+330))?",
        r"\s*,?\s*(?:boston|cambridge)\s*,?\s*ma\s*,?",
        r"\s*0[0-9]{4}(?:-[0-9]{4})?(?:\s*,?\s*usa)?",
        r"|<http://(?:www\.)?fsf\.org/?>",
    ))
    .ok()
});
/// Where the FSF's notices send a reader without a copy of the licence: to gnu.org in its later
/// texts, by post to the FSF in its earlier ones. [`normalise`] writes the earlier form for both,
/// without the sentence's full stop, which the LGPL 2.1's template leaves out.
static SEE_GNU_ORG: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"if\s+not,\s+see\s+<http://www\.gnu\.org/licenses>\.?").ok()
});
/// The longest text a variable part of a template may stand for, where the template allows any.
const MAX_VARIABLE: usize = 200;

/// The SPDX identifier of a licence text, for the licences QED recognises; `None` for any other
/// text.
pub fn recognise(text: &str) -> Option<&'static str> {
    let mut identifiers = Vec::new();
    let mut rest = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let bare = line
            .trim()
            .trim_start_matches(['#', '/', '*', '-', '<', '!', ' '])
            .trim_start();
        match bare
            .get(..24)
            .filter(|p| p.eq_ignore_ascii_case("SPDX-License-Identifier:"))
        {
            Some(_) => identifiers.push(
                bare[24..]
                    .trim()
                    .trim_end_matches(['*', '/', '-', '>', ' '])
                    .trim()
                    .to_string(),
            ),
            None => rest.push(line),
        }
    }
    let text = normalise(&rest.join("\n"));
    let matches = |k: usize| -> bool {
        let Some(Some(re)) = MATCHERS.get(k) else {
            return false;
        };
        re.is_match(text.as_bytes())
            || without_title(&text).is_some_and(|t| re.is_match(t.as_bytes()))
    };
    match identifiers.as_slice() {
        [] => {
            let mut found = (0..KNOWN.len()).filter(|k| matches(*k));
            match (found.next(), found.next()) {
                (Some(k), None) => Some(KNOWN[k].spdx),
                _ => None,
            }
        }
        [id] => {
            let k = KNOWN.iter().position(|k| k.forms.contains(&id.as_str()))?;
            (only_notices(&text) || matches(k)).then_some(KNOWN[k].spdx)
        }
        _ => None,
    }
}

/// Text as the matching compares it: lower case, one kind of quote and of dash (a run of either is
/// one), `[]` for `{}`, `(c)` for the copyright sign, `http` for `https`, `license` for `licence`,
/// URLs without a trailing `/`, one placeholder for every address of the Free Software Foundation,
/// `)(` for `) (`, single spaces, trimmed lines without Markdown heading marks or a box of `*`, and
/// no empty lines or rules.
fn normalise(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        // A box of `*` around a section, as the MPL 2.0 draws one, is layout.
        let line = line
            .trim()
            .trim_matches('*')
            .trim()
            .trim_start_matches('#')
            .trim();
        // A rule of `=`, `-`, `*`, `_` or `~` under a heading is layout, of any length.
        let rule = line.len() >= 3 && line.chars().all(|c| "=-*_~".contains(c));
        if line.is_empty() || rule {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        let mut space = false;
        for c in line.chars() {
            let c = match c {
                '\u{201c}' | '\u{201d}' | '\u{201e}' | '\u{201f}' | '\u{2033}' | '\u{00ab}'
                | '\u{00bb}' | '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' | '\u{2032}'
                | '`' | '\u{00b4}' | '\'' => '"',
                '\u{2010}' | '\u{2011}' | '\u{2012}' | '\u{2013}' | '\u{2014}' | '\u{2015}'
                | '\u{2212}' => '-',
                '{' => '[',
                '}' => ']',
                c => c,
            };
            if c.is_whitespace() {
                space = true;
                continue;
            }
            if space {
                out.push(' ');
                space = false;
            }
            if (c == '"' || c == '-') && out.ends_with(c) {
                // ``as is'' is one quotation, and `--` one dash.
                continue;
            }
            if c == '\u{00a9}' {
                out.push_str("(c)");
            } else {
                out.extend(c.to_lowercase());
            }
        }
    }
    let out = out
        .replace("https://", "http://")
        .replace("licence", "license")
        .replace(") (", ")(")
        .replace(")\n(", ")(");
    let out = match URL_SLASH.as_ref() {
        Some(re) => re.replace_all(&out, "${1}${2}").into_owned(),
        None => out,
    };
    let earlier = format!("if not, write to the free software foundation, inc., {FSF_ADDRESS}");
    let out = match SEE_GNU_ORG.as_ref() {
        Some(re) => re.replace_all(&out, regex::NoExpand(&earlier)).into_owned(),
        None => out,
    };
    match FSF_ADDRESSES.as_ref() {
        Some(re) => re.replace_all(&out, FSF_ADDRESS).into_owned(),
        None => out,
    }
}

/// The template a licence is matched against: SPDX's, except that the Apache License's appendix
/// may also be left out up to its boilerplate notice. The appendix tells users to fill in that
/// notice and to copy it, and licence files often end with the filled notice alone.
fn template_of(k: &Known) -> Cow<'static, str> {
    const APPENDIX: &str = "<<beginOptional>> APPENDIX:";
    const INSTRUCTIONS_END: &str = "third-party archives.";
    if k.spdx != "Apache-2.0" {
        return Cow::Borrowed(k.template);
    }
    Cow::Owned(
        k.template
            .replacen(APPENDIX, &format!("<<beginOptional>>{APPENDIX}"), 1)
            .replacen(
                INSTRUCTIONS_END,
                &format!("{INSTRUCTIONS_END}<<endOptional>>"),
                1,
            ),
    )
}

/// The text without its first line, when that line reads as a title: short, naming a licence, and
/// no sentence.
fn without_title(text: &str) -> Option<&str> {
    let (first, rest) = text.split_once('\n')?;
    (first.len() <= 80 && first.contains("license") && !first.ends_with('.')).then_some(rest)
}

/// Whether the text holds nothing but copyright lines and a title.
fn only_notices(text: &str) -> bool {
    text.lines().enumerate().all(|(i, l)| {
        l.starts_with("copyright")
            || l.starts_with("(c)")
            || l.starts_with("all rights reserved")
            || (i == 0 && without_title(text).is_some())
    })
}

/// One part of an SPDX template.
enum Part<'a> {
    Text(&'a str),
    Variable { name: &'a str, pattern: &'a str },
    BeginOptional,
    EndOptional,
}

/// The parts of an SPDX template. A `<` before a tag is text (`<<<endOptional>>` is an optional
/// `<`).
fn parts(template: &str) -> Option<Vec<Part<'_>>> {
    const TAGS: [&str; 3] = ["<<beginOptional", "<<endOptional", "<<var;"];
    let mut out = Vec::new();
    let mut rest = template;
    while let Some(at) = TAGS.iter().filter_map(|t| rest.find(t)).min() {
        out.push(Part::Text(&rest[..at]));
        let end = at + rest[at..].find(">>")?;
        let tag = &rest[at + 2..end];
        if tag.starts_with("beginOptional") {
            out.push(Part::BeginOptional);
        } else if tag.starts_with("endOptional") {
            out.push(Part::EndOptional);
        } else {
            let field = |key: &str| {
                let from = tag.find(&format!("{key}=\""))? + key.len() + 2;
                let len = if key == "match" {
                    tag[from..].rfind('"')?
                } else {
                    tag[from..].find('"')?
                };
                Some(&tag[from..from + len])
            };
            out.push(Part::Variable {
                name: field("name")?,
                pattern: field("match")?,
            });
        }
        rest = &rest[end + 2..];
    }
    out.push(Part::Text(rest));
    Some(out)
}

/// A variable part's pattern, with any unbounded or long repetition bounded by [`MAX_VARIABLE`],
/// so that a variable never stands for a clause of its own.
fn bounded(pattern: &str) -> String {
    let long = Regex::new(r"\{(\d+),(\d*)\}").ok();
    let mut out = pattern
        .replace(['\'', '\u{2018}', '\u{2019}', '\u{201c}', '\u{201d}'], "\"")
        .replace("https", "http");
    if let Some(re) = URL_SLASH.as_ref() {
        out = re.replace_all(&out, "${1}${2}").into_owned();
    }
    out = out
        .replace(".*", &format!(".{{0,{MAX_VARIABLE}}}"))
        .replace(".+", &format!(".{{1,{MAX_VARIABLE}}}"));
    if let Some(long) = long {
        out = String::from_utf8_lossy(&long.replace_all(
            out.as_bytes(),
            |c: &regex::bytes::Captures| {
                let low = String::from_utf8_lossy(&c[1]).to_string();
                let high: Option<usize> =
                    std::str::from_utf8(&c[2]).ok().and_then(|h| h.parse().ok());
                match high {
                    Some(h) if h <= MAX_VARIABLE => format!("{{{low},{h}}}").into_bytes(),
                    _ => format!("{{{low},{MAX_VARIABLE}}}").into_bytes(),
                }
            },
        ))
        .to_string();
    }
    out
}

/// One expression for a template: its text normalised as the input is, white space between words
/// optional, variable parts as their patterns, and optional parts optional.
fn template_regex(template: &str) -> Option<Regex> {
    let parts = parts(template)?;
    let mut pattern = String::from(r"^\s*");
    for (i, part) in parts.iter().enumerate() {
        match part {
            Part::Text(text) => {
                let mut words: Vec<String> = normalise(text)
                    .split_whitespace()
                    .map(|w| match w.contains("http://") && w.ends_with('/') {
                        true => format!("{}?", regex::escape(w)),
                        false => regex::escape(w),
                    })
                    .collect();
                // A template's own "Copyright" before its copyright variable is part of the
                // copyright lines that stand for it.
                if matches!(
                    parts.get(i + 1),
                    Some(Part::Variable {
                        name: "copyright",
                        ..
                    })
                ) && words.last().is_some_and(|w| w == "copyright")
                {
                    words.pop();
                }
                for w in words {
                    pattern.push_str(&w);
                    pattern.push_str(r"\s*");
                }
            }
            Part::Variable {
                name: "copyright", ..
            } => pattern.push_str(COPYRIGHT_LINES),
            Part::Variable {
                name: "freeSoftwareFoundationAddress",
                pattern: p,
            } => {
                pattern.push_str(&format!(
                    "(?:{}|(?i:{}))",
                    regex::escape(FSF_ADDRESS),
                    bounded(p)
                ));
                pattern.push_str(r"\s*");
            }
            Part::Variable { pattern: p, .. } => {
                pattern.push_str(&format!("(?i:{})", bounded(p)));
                pattern.push_str(r"\s*");
            }
            Part::BeginOptional => pattern.push_str("(?:"),
            Part::EndOptional => pattern.push_str(r")?\s*"),
        }
    }
    pattern.push('$');
    RegexBuilder::new(&pattern)
        .unicode(false)
        .dot_matches_new_line(true)
        .size_limit(64 << 20)
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Full licence texts, as Debian ships them in `/usr/share/common-licenses`.
    fn full(name: &str) -> String {
        let path = format!(
            "{}/tests/fixtures/licences/{name}.txt",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"))
    }

    #[test]
    fn full_licence_texts_are_recognised_as_themselves() {
        for (file, want) in [
            ("Apache-2.0", Some("Apache-2.0")),
            ("GPL-2", Some("GPL-2.0")),
            ("GPL-3", Some("GPL-3.0")),
            ("LGPL-2.1", Some("LGPL-2.1")),
            ("LGPL-3", Some("LGPL-3.0")),
            ("MPL-2.0", Some("MPL-2.0")),
            ("CC0-1.0", Some("CC0-1.0")),
            ("BSD", Some("BSD-3-Clause")),
            // Licences QED does not recognise, though they name ones it does.
            ("LGPL-2", None),
            ("MPL-1.1", None),
        ] {
            assert_eq!(recognise(&full(file)), want, "{file}");
        }
        // Both name the GNU Affero GPL in their bodies.
        for file in ["GPL-3", "MPL-2.0"] {
            let words = full(file).split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                words.contains("GNU Affero General Public License"),
                "{file}"
            );
        }
    }

    /// Texts that hold a recognised licence's sentence or title, and more: another licence, or
    /// terms that take rights away. None is that licence.
    #[test]
    fn a_text_that_holds_more_than_a_licence_is_not_that_licence() {
        for file in [
            "BSL-1.0",
            "0BSD",
            "JSON",
            "MIT-Commons-Clause",
            "BSD-4-Clause",
            "Apache-2.0-Commons-Clause",
        ] {
            assert_eq!(recognise(&full(file)), None, "{file}");
        }
        let mut evil = full("MIT");
        evil.push_str("\nThe Software shall be used for Good, not Evil.\n");
        assert_eq!(recognise(&evil), None);
    }

    /// The SPDX reference texts, and the forms repositories commonly hold, are recognised.
    #[test]
    fn reference_texts_and_their_common_forms_are_recognised() {
        for (file, want) in [
            ("MIT", "MIT"),
            ("BSD-2-Clause", "BSD-2-Clause"),
            ("BSD-3-Clause", "BSD-3-Clause"),
            ("ISC", "ISC"),
            ("AGPL-3.0-only", "AGPL-3.0"),
            ("CC-BY-4.0", "CC-BY-4.0"),
            ("Unlicense", "Unlicense"),
        ] {
            assert_eq!(recognise(&full(file)), Some(want), "{file}");
        }
        let mit = full("MIT")
            .replace("MIT License", "The MIT License (MIT)")
            .replace(
                "<year> <copyright holders>",
                "2024 Ada Lovelace <ada@example.org>\nCopyright (c) 2025 The Example Authors",
            );
        assert_eq!(recognise(&mit), Some("MIT"));
        let markdown = format!(
            "# MIT License\n\n{}",
            full("MIT").replace("MIT License", "")
        );
        assert_eq!(recognise(&markdown), Some("MIT"));
        let apache = full("Apache-2.0").replace("[yyyy] [name of copyright owner]", "2024 Example");
        assert_eq!(recognise(&apache), Some("Apache-2.0"));
        let without_appendix = full("Apache-2.0");
        let end = without_appendix
            .find("END OF TERMS AND CONDITIONS")
            .unwrap();
        assert_eq!(recognise(&without_appendix[..end + 27]), Some("Apache-2.0"));
        assert_eq!(
            recognise("SPDX-License-Identifier: Apache-2.0\n\nCopyright 2026 Example\n"),
            Some("Apache-2.0")
        );
        assert_eq!(
            recognise("SPDX-License-Identifier: MIT\n\nYou may not sell this software.\n"),
            None
        );
    }

    /// A title, a grant sentence or a fragment is no licence; an identifier line is one only when
    /// it names exactly one licence QED recognises and nothing but copyright lines comes with it.
    #[test]
    fn titles_fragments_and_identifiers() {
        for text in [
            "                                 Apache License\n                           Version 2.0, January 2004",
            "MIT License\n\nCopyright (c) 2026 A\n\nPermission is hereby granted, free of charge, to any person",
            "GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3, 19 November 2007",
            "Redistribution and use in source and binary forms, with or without\nmodification. Neither the name of",
            "Attribution 4.0 International\n\n=====",
            "SPDX-License-Identifier: MIT OR Apache-2.0\n",
            "SPDX-License-Identifier: MIT\nSPDX-License-Identifier: ISC\n",
            "SPDX-License-Identifier: WTFPL\n",
            "All rights reserved.",
            "",
        ] {
            assert_eq!(recognise(text), None, "{text:?}");
        }
        assert_eq!(
            recognise(&full("GPL-3").replacen(
                "GNU GENERAL PUBLIC LICENSE",
                "GNU AFFERO GENERAL PUBLIC LICENSE",
                1
            )),
            None,
            "the GPL 3.0 under another title"
        );
        assert_eq!(
            recognise("// SPDX-License-Identifier: GPL-3.0-or-later\n\nCopyright 2026 A"),
            Some("GPL-3.0")
        );
        assert_eq!(
            recognise(&format!("SPDX-License-Identifier: MIT\n\n{}", full("MIT"))),
            Some("MIT")
        );
        assert_eq!(
            recognise(&format!("SPDX-License-Identifier: ISC\n\n{}", full("MIT"))),
            None,
            "an identifier that names another licence than the text"
        );
    }

    /// Every text of the corpus is what `corpus/expected.txt` says, and every file of the corpus
    /// is listed there.
    #[test]
    fn the_whole_corpus_is_read_as_expected() {
        let dir = format!(
            "{}/tests/fixtures/licences/corpus",
            env!("CARGO_MANIFEST_DIR")
        );
        let expected = std::fs::read_to_string(format!("{dir}/expected.txt")).unwrap();
        let listed: Vec<(&str, Option<&str>)> = expected
            .lines()
            .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
            .map(|l| {
                let (file, want) = l.split_once(' ').unwrap();
                (file, (want != "none").then_some(want))
            })
            .collect();
        let mut files: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|f| f != "expected.txt")
            .collect();
        files.sort();
        let mut names: Vec<String> = listed.iter().map(|(f, _)| f.to_string()).collect();
        names.sort();
        assert_eq!(files, names, "every file is listed once");
        let wrong: Vec<String> = listed
            .iter()
            .filter_map(|(file, want)| {
                let text = std::fs::read_to_string(format!("{dir}/{file}")).unwrap();
                let got = recognise(&text);
                (got != *want).then(|| format!("{file}: {got:?}, expected {want:?}"))
            })
            .collect();
        assert!(wrong.is_empty(), "{wrong:#?}");
    }

    /// Forms that say the same thing read the same once normalised.
    #[test]
    fn equivalent_forms_normalise_alike() {
        for (a, b) in [
            ("reason\u{2013}for example", "reason--for example"),
            (
                "brackets \"[]\" Copyright [yyyy]",
                "brackets \"{}\" Copyright {yyyy}",
            ),
            (
                "refer to <https://unlicense.org/>",
                "refer to <http://unlicense.org>",
            ),
            ("Section 2(a)(4) never", "Section 2(a)\n(4) never"),
            (
                "Inc., 51 Franklin Street, Fifth Floor, Boston, MA 02110-1301 USA",
                "Inc., 59 Temple Place, Suite 330, Boston, MA  02111-1307  USA",
            ),
            (
                "Foundation, Inc.\n51 Franklin Street, Fifth Floor, Boston, MA 02110-1301 USA",
                "Foundation, Inc.\n<https://fsf.org/>",
            ),
            (
                "if not, write to the Free Software Foundation, Inc., 51 Franklin Street, \
                 Fifth Floor, Boston, MA 02110-1301 USA",
                "if not, see <https://www.gnu.org/licenses/>.",
            ),
        ] {
            assert_eq!(normalise(a), normalise(b), "{a:?}");
        }
        // A path that goes on keeps its slashes.
        assert_eq!(
            normalise("<https://www.gnu.org/licenses/why-not-lgpl.html>"),
            "<http://www.gnu.org/licenses/why-not-lgpl.html>"
        );
    }

    #[test]
    fn every_template_compiles() {
        for (k, m) in KNOWN.iter().zip(MATCHERS.iter()) {
            assert!(m.is_some(), "{}", k.spdx);
        }
    }
}
