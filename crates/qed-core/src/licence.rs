//! The licences QED recognises by their text. A recognised licence names the terms under which a
//! page shows a repository's statements and serves its files. It decides nothing about a verdict.

/// The files QED reads a repository's licence from, at its root, in this order.
pub const LICENCE_FILES: [&str; 5] = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENCE", "COPYING"];
/// The files QED reads a repository's notice from, at its root, in this order.
pub const NOTICE_FILES: [&str; 3] = ["NOTICE", "NOTICE.md", "NOTICE.txt"];
/// The largest licence file QED reads.
pub const MAX_LICENCE_BYTES: usize = 1 << 20;
/// The largest notice QED reads and shows.
pub const MAX_NOTICE_BYTES: usize = 64 << 10;

/// The SPDX identifier of a licence text, for the licences QED recognises; `None` for any other
/// text. The checks are ordered so that the Affero and Lesser GPLs are not read as the GPL.
pub fn recognise(text: &str) -> Option<&'static str> {
    let t = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = t.to_ascii_lowercase();
    let has = |s: &str| t.contains(s);
    let hasi = |s: &str| lower.contains(&s.to_ascii_lowercase());
    Some(if hasi("Apache License") && hasi("Version 2.0") {
        "Apache-2.0"
    } else if hasi("GNU AFFERO GENERAL PUBLIC LICENSE") && hasi("Version 3") {
        "AGPL-3.0"
    } else if hasi("GNU LESSER GENERAL PUBLIC LICENSE") && hasi("Version 3") {
        "LGPL-3.0"
    } else if hasi("GNU LESSER GENERAL PUBLIC LICENSE") && hasi("Version 2.1") {
        "LGPL-2.1"
    } else if hasi("GNU GENERAL PUBLIC LICENSE") && hasi("Version 3") {
        "GPL-3.0"
    } else if hasi("GNU GENERAL PUBLIC LICENSE") && hasi("Version 2") {
        "GPL-2.0"
    } else if has("Mozilla Public License Version 2.0")
        || has("Mozilla Public License, version 2.0")
    {
        "MPL-2.0"
    } else if has("CC0 1.0 Universal") {
        "CC0-1.0"
    } else if hasi("Creative Commons Attribution 4.0 International") && !hasi("ShareAlike") {
        "CC-BY-4.0"
    } else if has("This is free and unencumbered software released into the public domain") {
        "Unlicense"
    } else if has("Permission is hereby granted, free of charge") {
        "MIT"
    } else if has(
        "Permission to use, copy, modify, and/or distribute this software for any purpose with or without fee is hereby granted",
    ) {
        "ISC"
    } else if has("Redistribution and use in source and binary forms") {
        if has("Neither the name") || hasi("names of its contributors") {
            "BSD-3-Clause"
        } else {
            "BSD-2-Clause"
        }
    } else {
        return None;
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn licences_are_recognised_by_their_text() {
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
            recognise("GNU GENERAL PUBLIC LICENSE\n Version 3, 29 June 2007"),
            Some("GPL-3.0")
        );
        assert_eq!(
            recognise(
                "Redistribution and use in source and binary forms, with or without\nmodification. Neither the name of"
            ),
            Some("BSD-3-Clause")
        );
        assert_eq!(recognise("All rights reserved."), None);
        assert_eq!(recognise(""), None);
    }
}
