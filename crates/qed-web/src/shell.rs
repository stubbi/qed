//! Shell commands that readers copy from QED's pages. Every value that comes from a record (a
//! repository URL, a commit, a module, a Lean name, a path) reaches the shell quoted, so a record
//! can never add a command of its own to a reader's terminal.

/// A word for a POSIX shell: bare when it holds only characters the shell treats as plain, else
/// in single quotes, with each `'` written as `'\''`.
pub fn quote(s: &str) -> String {
    let plain = !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c));
    if plain {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Text for a `#` comment: one line, whatever the record holds.
pub fn comment(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// A file written by a quoted here-document. The shell expands nothing in its body, and the
/// delimiter is chosen so that no line of the body ends it.
pub fn write_file(path: &str, lines: &[String]) -> String {
    let mut end = String::from("EOF");
    while lines.iter().any(|l| l.trim_end() == end) {
        end.push('_');
    }
    let mut s = format!("cat > {} <<'{end}'\n", quote(path));
    for l in lines {
        s.push_str(l);
        s.push('\n');
    }
    s.push_str(&end);
    s.push('\n');
    s
}

/// The components of a Lean name as QED stores it: dotted, with `«»` around a component that
/// needs them, each with whether it was written in `«»`. A name stored without escapes splits at
/// every dot.
pub fn name_components(name: &str) -> Vec<(String, bool)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut escaped = false;
    let mut was_escaped = false;
    for c in name.chars() {
        match c {
            '«' if !escaped && cur.is_empty() => {
                escaped = true;
                was_escaped = true;
            }
            '»' if escaped => escaped = false,
            '.' if !escaped => {
                out.push((std::mem::take(&mut cur), was_escaped));
                was_escaped = false;
            }
            _ => cur.push(c),
        }
    }
    out.push((cur, was_escaped));
    out
}

/// Lean's `isLetterLike`: Greek and Coptic letters except λ, Π and Σ, the letter-like symbols
/// block and the mathematical alphanumerics.
fn letter_like(c: char) -> bool {
    let v = c as u32;
    (0x3b1..=0x3c9).contains(&v) && v != 0x3bb
        || (0x391..=0x3a9).contains(&v) && v != 0x3a0 && v != 0x3a3
        || (0x3ca..=0x3fb).contains(&v)
        || (0x1f00..=0x1ffe).contains(&v)
        || (0x2100..=0x214f).contains(&v)
        || (0x1d49c..=0x1d59f).contains(&v)
}

/// Lean's `isSubScriptAlnum`.
fn subscript(c: char) -> bool {
    let v = c as u32;
    (0x2080..=0x2089).contains(&v)
        || (0x2090..=0x209c).contains(&v)
        || (0x1d62..=0x1d6a).contains(&v)
}

/// Words Lean reads as keywords, which a name component must escape.
const KEYWORDS: &[&str] = &[
    "at",
    "by",
    "do",
    "else",
    "fun",
    "from",
    "have",
    "if",
    "import",
    "in",
    "let",
    "match",
    "show",
    "then",
    "theorem",
    "def",
    "where",
    "with",
    "end",
    "open",
    "namespace",
    "section",
    "variable",
    "universe",
    "axiom",
    "lemma",
    "instance",
    "example",
    "structure",
    "class",
    "inductive",
    "deriving",
    "mutual",
    "private",
    "protected",
    "noncomputable",
    "partial",
    "unsafe",
    "macro",
    "syntax",
    "set_option",
    "attribute",
    "local",
    "scoped",
    "calc",
    "suffices",
    "obtain",
    "return",
    "for",
    "unless",
    "try",
    "catch",
    "finally",
    "mut",
    "Type",
    "Sort",
    "Prop",
];

/// Whether a component is an identifier Lean reads without `«»`.
fn plain_ident(c: &str) -> bool {
    let mut it = c.chars();
    let Some(first) = it.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_' || letter_like(first))
        && it.all(|ch| {
            ch.is_ascii_alphanumeric()
                || matches!(ch, '_' | '\'' | '!' | '?')
                || letter_like(ch)
                || subscript(ch)
        })
        && !KEYWORDS.contains(&c)
}

/// A Lean name as Lean source spells it: each component bare when Lean reads it as an identifier,
/// else in `«»`. `None` when no Lean source can spell it on one line: a component is empty, a
/// number (stored without `«»`; `«2024»` is a string component and is spelled so), or holds `»`
/// or a control character such as a line break.
pub fn lean_name(name: &str) -> Option<String> {
    let parts = name_components(name);
    let mut out = Vec::with_capacity(parts.len());
    for (p, escaped) in &parts {
        if p.is_empty()
            || (!escaped && p.chars().all(|c| c.is_ascii_digit()))
            || p.contains('»')
            || p.chars().any(char::is_control)
        {
            return None;
        }
        out.push(if plain_ident(p) {
            p.clone()
        } else {
            format!("«{p}»")
        });
    }
    Some(out.join("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs `script` in `sh` inside a fresh directory and returns its stdout. The directory gets a
    /// file `canary`; a script that removes it ran a command it should not have.
    fn run(script: &str) -> (String, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("qed-shell-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("canary"), "x").expect("canary");
        let out = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .current_dir(&dir)
            .env("HOME", &dir)
            .output()
            .expect("sh runs");
        (String::from_utf8_lossy(&out.stdout).into_owned(), dir)
    }

    #[test]
    fn quoted_words_reach_the_command_unchanged() {
        for s in [
            "Demo.add_comm'",
            "a'b''c",
            "$(touch pwned)",
            "`touch pwned`",
            "x; rm canary",
            "line\nbreak",
            "«théorème de l'addition»",
            "",
            "https://github.com/a/b",
            "~/x",
            "*",
        ] {
            let (out, dir) = run(&format!("printf '%s' {}", quote(s)));
            assert_eq!(out, s, "quote({s:?}) = {}", quote(s));
            assert!(dir.join("canary").exists(), "{s:?} ran a command");
            assert!(!dir.join("pwned").exists(), "{s:?} ran a command");
            let _ = std::fs::remove_dir_all(dir);
        }
        assert_eq!(quote("Mathlib.Data.Nat"), "Mathlib.Data.Nat");
        assert_eq!(quote("abc'd"), r"'abc'\''d'");
    }

    #[test]
    fn comments_stay_on_one_line() {
        assert_eq!(comment("v4\nrm -rf ~"), "v4 rm -rf ~");
    }

    #[test]
    fn lean_names_are_spelled_as_lean_reads_them() {
        assert_eq!(lean_name("Nat.add_comm").as_deref(), Some("Nat.add_comm"));
        assert_eq!(
            lean_name("Demo.add_comm'").as_deref(),
            Some("Demo.add_comm'")
        );
        assert_eq!(
            lean_name("Edge.ε_lt_δ₁_even").as_deref(),
            Some("Edge.ε_lt_δ₁_even")
        );
        assert_eq!(
            lean_name("Edge.«théorème de l'addition»").as_deref(),
            Some("Edge.«théorème de l'addition»")
        );
        assert_eq!(
            lean_name("Edge.théorème").as_deref(),
            Some("Edge.«théorème»"),
            "an unescaped stored name is escaped"
        );
        assert_eq!(lean_name("Foo.«a.b».c").as_deref(), Some("Foo.«a.b».c"));
        assert_eq!(lean_name("Foo.fun").as_deref(), Some("Foo.«fun»"));
        assert_eq!(
            lean_name("X.«$(touch pwned)»").as_deref(),
            Some("X.«$(touch pwned)»")
        );
        assert_eq!(lean_name("X.«a\nEOF\nrm canary»"), None);
        assert_eq!(lean_name("X.«a»b»"), None);
        assert_eq!(lean_name("_private.X.0.y"), None);
        assert_eq!(
            lean_name("Foo.«2024».Bar").as_deref(),
            Some("Foo.«2024».Bar"),
            "a string component of digits"
        );
        assert_eq!(lean_name("X..y"), None);
    }

    #[test]
    fn a_written_file_holds_exactly_its_lines() {
        let names = [
            "Demo.add_comm'",
            "X.«$(touch pwned)»",
            "X.«`touch pwned`»",
            "X.«'; touch pwned; '»",
            "Edge.«théorème de l'addition»",
            "X.EOF",
        ];
        for n in names {
            let lean = lean_name(n).expect("spellable");
            let lines = vec![
                "import Demo.Basic".to_string(),
                format!("#check @{lean}"),
                format!("#print axioms {lean}"),
            ];
            let script = format!("{}cat Check.lean", write_file("Check.lean", &lines));
            let (out, dir) = run(&script);
            assert_eq!(out, lines.join("\n") + "\n", "{n}");
            assert!(!dir.join("pwned").exists(), "{n} ran a command");
            let _ = std::fs::remove_dir_all(dir);
        }
        let lines = vec!["EOF".to_string(), "x".to_string()];
        let (out, dir) = run(&format!("{}cat f", write_file("f", &lines)));
        assert_eq!(out, "EOF\nx\n");
        let _ = std::fs::remove_dir_all(dir);
    }
}
