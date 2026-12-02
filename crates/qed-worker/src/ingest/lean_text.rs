//! Reading Lean source as text, without running it: comments removed, the header's imports.
//!
//! Lean's lexical rules, as far as this needs them: block comments `/- … -/` nest and nothing inside
//! them is special; `--` comments run to the end of the line; a string `"…"` may contain an escaped
//! quote and a gap (backslash, newline); the character literals `'"'` and `'\"'` are not strings.

/// The source with comments replaced by their newlines and string contents removed, so that line
/// numbers hold.
pub fn strip_comments(src: &str) -> String {
    let b: Vec<char> = src.chars().collect();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == '/' && b.get(i + 1) == Some(&'-') {
            let mut depth = 1;
            i += 2;
            while i < b.len() && depth > 0 {
                if b[i] == '/' && b.get(i + 1) == Some(&'-') {
                    depth += 1;
                    i += 2;
                } else if b[i] == '-' && b.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                } else {
                    if b[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
        } else if b[i] == '-' && b.get(i + 1) == Some(&'-') {
            while i < b.len() && b[i] != '\n' {
                i += 1;
            }
        } else if b[i] == '\'' && b.get(i + 1) == Some(&'"') && b.get(i + 2) == Some(&'\'') {
            out.push_str("'\"'");
            i += 3;
        } else if b[i] == '\''
            && b.get(i + 1) == Some(&'\\')
            && b.get(i + 2) == Some(&'"')
            && b.get(i + 3) == Some(&'\'')
        {
            out.push_str("'\\\"'");
            i += 4;
        } else if b[i] == '"' {
            let mut j = i + 1;
            let mut newlines = 0;
            let mut closed = false;
            while j < b.len() {
                if b[j] == '\\' {
                    if b.get(j + 1) == Some(&'\n') {
                        newlines += 1;
                    }
                    j += 2;
                    continue;
                }
                if b[j] == '\n' {
                    newlines += 1;
                }
                if b[j] == '"' {
                    closed = true;
                    break;
                }
                j += 1;
            }
            if closed {
                out.push_str("\"\"");
                for _ in 0..newlines {
                    out.push('\n');
                }
                i = j + 1;
            } else {
                out.push('"');
                i += 1;
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    out
}

/// The modules a file's header imports (`import M`, `public import M`, `import all M`), in order.
pub fn imports(src: &str) -> Vec<String> {
    let code = strip_comments(src);
    let mut out = Vec::new();
    let mut words = code.split_whitespace().peekable();
    while let Some(w) = words.next() {
        match w {
            "module" | "prelude" | "public" | "meta" | "all" => continue,
            "import" => {
                while let Some(&next) = words.peek() {
                    if next == "all" || next == "public" || next == "meta" {
                        words.next();
                        continue;
                    }
                    break;
                }
                if let Some(m) = words.next() {
                    out.push(m.to_string());
                }
            }
            _ => break,
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comments_that_fooled_the_first_lint_are_removed() {
        let src = "/- Hough--Nielsen -/\ntheorem a : True := sorry\n/- one \" quote -/ x\n/- nested /- deep -/ still -/ y";
        let s = strip_comments(src);
        assert!(s.contains("sorry") && s.contains(" x") && s.contains(" y"));
        assert!(!s.contains("Hough") && !s.contains("deep") && !s.contains("still"));
        assert_eq!(s.lines().count(), src.lines().count());
    }

    #[test]
    fn strings_and_char_literals() {
        assert_eq!(strip_comments("a \"-- not a comment\" b"), "a \"\" b");
        assert_eq!(strip_comments("c '\"' d -- x"), "c '\"' d ");
    }

    #[test]
    fn header_imports() {
        let src = "/- doc -/\nimport Mathlib.Data.Nat.Basic\n-- c\nimport Statements.S_x_1\n\ntheorem x : True := trivial\nimport Nope";
        assert_eq!(
            imports(src),
            vec!["Mathlib.Data.Nat.Basic", "Statements.S_x_1"]
        );
        assert_eq!(
            imports("module\npublic import Mathlib\nimport all Foo\n"),
            vec!["Mathlib", "Foo"]
        );
    }
}
