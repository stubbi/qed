//! The licences QED recognises by their text. A recognised licence names the terms under which a
//! page shows a repository's statements and serves its files. It decides nothing about a verdict.
//!
//! A licence is recognised by an `SPDX-License-Identifier` line, by its title in the file's first
//! lines, or, for the short permissive licences, by the sentence that grants them. Long licences
//! cite one another in their bodies (the GPL 3.0 and the MPL 2.0 both name the GNU Affero GPL), so
//! their titles are read only where a title stands.

/// The files QED reads a repository's licence from, at its root, in this order.
pub const LICENCE_FILES: [&str; 5] = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENCE", "COPYING"];
/// The files QED reads a repository's notice from, at its root, in this order.
pub const NOTICE_FILES: [&str; 3] = ["NOTICE", "NOTICE.md", "NOTICE.txt"];
/// The largest licence file QED reads.
pub const MAX_LICENCE_BYTES: usize = 1 << 20;
/// The largest notice QED reads and shows.
pub const MAX_NOTICE_BYTES: usize = 64 << 10;

/// The SPDX identifiers QED recognises, and the forms of each it reads in an identifier line.
const IDENTIFIERS: [(&str, &[&str]); 14] = [
    ("MIT", &["MIT"]),
    ("Apache-2.0", &["Apache-2.0"]),
    ("BSD-2-Clause", &["BSD-2-Clause"]),
    ("BSD-3-Clause", &["BSD-3-Clause"]),
    ("ISC", &["ISC"]),
    ("MPL-2.0", &["MPL-2.0"]),
    ("GPL-2.0", &["GPL-2.0", "GPL-2.0-only", "GPL-2.0-or-later"]),
    ("GPL-3.0", &["GPL-3.0", "GPL-3.0-only", "GPL-3.0-or-later"]),
    (
        "LGPL-2.1",
        &["LGPL-2.1", "LGPL-2.1-only", "LGPL-2.1-or-later"],
    ),
    (
        "LGPL-3.0",
        &["LGPL-3.0", "LGPL-3.0-only", "LGPL-3.0-or-later"],
    ),
    (
        "AGPL-3.0",
        &["AGPL-3.0", "AGPL-3.0-only", "AGPL-3.0-or-later"],
    ),
    ("CC0-1.0", &["CC0-1.0"]),
    ("CC-BY-4.0", &["CC-BY-4.0"]),
    ("Unlicense", &["Unlicense"]),
];

/// How many of a file's first non-empty lines may hold its title.
const TITLE_LINES: usize = 3;

/// The SPDX identifier of a licence text, for the licences QED recognises; `None` for any other
/// text.
pub fn recognise(text: &str) -> Option<&'static str> {
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .take(16)
        .collect();
    if let Some(spdx) = identifier(&lines) {
        return spdx;
    }
    let first = lines
        .first()
        .map(|l| l.to_ascii_uppercase())
        .unwrap_or_default();
    let lead = lines
        .iter()
        .take(TITLE_LINES)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let lead_upper = lead.to_ascii_uppercase();
    let gnu = |title: &str| first.trim_start_matches(['#', ' ']).starts_with(title);
    let version = |v: &str| lead_upper.contains(&format!("VERSION {v}"));
    if gnu("GNU AFFERO GENERAL PUBLIC LICENSE") {
        return version("3").then_some("AGPL-3.0");
    }
    if gnu("GNU LESSER GENERAL PUBLIC LICENSE") {
        return if version("3") {
            Some("LGPL-3.0")
        } else if version("2.1") {
            Some("LGPL-2.1")
        } else {
            None
        };
    }
    if gnu("GNU GENERAL PUBLIC LICENSE") {
        return if version("3") {
            Some("GPL-3.0")
        } else if lead_upper.contains("VERSION 2,") || lead_upper.ends_with("VERSION 2") {
            Some("GPL-2.0")
        } else {
            None
        };
    }
    if first.starts_with("MOZILLA PUBLIC LICENSE") {
        return (first.contains("VERSION 2.0") || version("2.0")).then_some("MPL-2.0");
    }
    if lead_upper.contains("APACHE LICENSE") && version("2.0") {
        return Some("Apache-2.0");
    }
    if lead.contains("CC0 1.0 Universal") {
        return Some("CC0-1.0");
    }
    if lead.contains("Attribution 4.0 International")
        && !["ShareAlike", "NonCommercial", "NoDerivatives"]
            .iter()
            .any(|w| lead.contains(w))
    {
        return Some("CC-BY-4.0");
    }
    // The short permissive licences, by the sentence that grants each. They name no other licence.
    let body = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if body.contains("This is free and unencumbered software released into the public domain") {
        Some("Unlicense")
    } else if body.contains("Permission is hereby granted, free of charge") {
        Some("MIT")
    } else if body.contains(
        "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted",
    ) {
        Some("ISC")
    } else if body.contains("Redistribution and use in source and binary forms") {
        if body.contains("Neither the name") || body.contains("names of its contributors") {
            Some("BSD-3-Clause")
        } else {
            Some("BSD-2-Clause")
        }
    } else {
        None
    }
}

/// The licence an `SPDX-License-Identifier:` line among the first lines names: `Some(None)` for an
/// identifier QED does not recognise or an expression of several, `None` when there is no such line.
fn identifier(lines: &[String]) -> Option<Option<&'static str>> {
    let line = lines.iter().find_map(|l| {
        l.trim_start_matches(['#', '/', '*', '-', '<', '!', ' '])
            .strip_prefix("SPDX-License-Identifier:")
    })?;
    let id = line
        .trim()
        .trim_end_matches(['*', '/', '-', '>', ' '])
        .trim();
    Some(
        IDENTIFIERS
            .iter()
            .find(|(_, forms)| forms.contains(&id))
            .map(|(spdx, _)| *spdx),
    )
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

    #[test]
    fn short_licences_titles_and_identifiers_are_recognised() {
        assert_eq!(
            recognise(
                "                                 Apache License\n                           Version 2.0, January 2004"
            ),
            Some("Apache-2.0")
        );
        assert_eq!(
            recognise(
                "MIT License\n\nCopyright (c) 2026 A\n\nPermission is hereby granted, free of charge, to any person"
            ),
            Some("MIT")
        );
        assert_eq!(
            recognise("GNU AFFERO GENERAL PUBLIC LICENSE\nVersion 3, 19 November 2007"),
            Some("AGPL-3.0")
        );
        assert_eq!(
            recognise(&full("GPL-3").replacen(
                "GNU GENERAL PUBLIC LICENSE",
                "GNU AFFERO GENERAL PUBLIC LICENSE",
                1
            )),
            Some("AGPL-3.0")
        );
        assert_eq!(
            recognise(
                "Redistribution and use in source and binary forms, with or without\nmodification. Neither the name of"
            ),
            Some("BSD-3-Clause")
        );
        assert_eq!(
            recognise("// SPDX-License-Identifier: GPL-3.0-or-later\n\nCopyright 2026 A"),
            Some("GPL-3.0")
        );
        assert_eq!(
            recognise("SPDX-License-Identifier: MIT OR Apache-2.0\n"),
            None
        );
        assert_eq!(
            recognise("Attribution-ShareAlike 4.0 International\n\n====="),
            None
        );
        assert_eq!(
            recognise("Attribution 4.0 International\n\n====="),
            Some("CC-BY-4.0")
        );
        assert_eq!(recognise("All rights reserved."), None);
        assert_eq!(recognise(""), None);
    }
}
