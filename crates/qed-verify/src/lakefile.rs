//! The Lake package name a project declares, read from its lakefile at the commit QED fetched.
//!
//! The site writes it into the `require` entry that pins the project at the verified commit
//! (`crates/qed-web/src/lake.rs`). It is display data: nothing here decides a step's verdict or a
//! run's result.
//!
//! The lakefile is untrusted text, so the trusted side never parses it. [`package_name`] runs inside
//! the sandbox of the `fetch:source` step, as `qed-verify lake-package`, right after the checkout
//! and before any of the project's code runs. It reads without following a link and with a size
//! cap. Lake loads `lakefile.lean` when it exists and `lakefile.toml` otherwise, and so does this
//! reader. The step writes the name, or nothing, to a file; the trusted side reads only that file,
//! with [`read_report`].
//!
//! The reader does not elaborate Lean. It gives no name for a lakefile with a construct it does not
//! follow: the list is at `from_lean`, and the tests hold a case for each. A construct not on that
//! list could still make it report a name Lake does not use. That gains nothing: the name is display
//! data in no hash, and only the project's author writes the lakefile, who can declare any name.

use std::path::Path;

use qed_core::project::lake_package_ok;

/// The largest lakefile QED reads a package name from. Mathlib's is under 10 KiB.
pub const MAX_LAKEFILE_BYTES: u64 = 256 * 1024;

/// How deeply arrays and inline tables of a lakefile.toml may nest before the reader gives up.
const MAX_TOML_DEPTH: usize = 32;

/// A reader of one kind of lakefile: its text to the package name it declares.
type Reader = fn(&str) -> Option<String>;

/// The most the `fetch:source` step's report of the package name may hold: one name and a line end.
pub const MAX_REPORT_BYTES: u64 = 512;

/// The package name the project in `dir` declares, when its lakefile states one that QED can read
/// and that [`lake_package_ok`] accepts. Runs in the sandbox, never on the trusted side.
pub fn package_name(dir: &Path) -> Option<String> {
    let readers: [(&str, Reader); 2] = [("lakefile.lean", from_lean), ("lakefile.toml", from_toml)];
    for (file, read) in readers {
        let path = dir.join(file);
        match std::fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            // Lake would load this file, so one QED cannot read gives no name, never the other's.
            Err(_) => return None,
            // A link, a directory or a special file such as a FIFO is never opened.
            Ok(m) if !m.file_type().is_file() => return None,
            Ok(_) => {}
        }
        let bytes = crate::local::read_capped(&path, MAX_LAKEFILE_BYTES + 1).ok()?;
        if bytes.len() as u64 > MAX_LAKEFILE_BYTES {
            return None;
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        return read(text).filter(|n| lake_package_ok(n));
    }
    None
}

/// The `fetch:source` step's report of the package name, as the trusted side reads it: a regular
/// file of at most [`MAX_REPORT_BYTES`], read without following a link, holding one name that
/// [`lake_package_ok`] accepts and an optional line end. Sandboxed code wrote it, so anything else
/// gives no name. This character check is the trusted side's whole reading of the lakefile.
pub fn read_report(path: &Path) -> Option<String> {
    let m = std::fs::symlink_metadata(path).ok()?;
    if !m.file_type().is_file() {
        return None;
    }
    let bytes = crate::local::read_capped(path, MAX_REPORT_BYTES + 1).ok()?;
    if bytes.len() as u64 > MAX_REPORT_BYTES {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    let name = text.strip_suffix('\n').unwrap_or(text);
    lake_package_ok(name).then(|| name.to_string())
}

/// A token of Lean source, as far as finding the `package` command needs.
#[derive(Debug, PartialEq)]
enum Tok {
    /// An identifier: its parts, each with whether it was written in `«»`.
    Ident(Vec<(String, bool)>),
    /// A string literal's value; `None` when it has an escape or a brace, or is a raw string.
    Str(Option<String>),
    /// `#`, which starts commands such as `#exit`.
    Hash,
    Other,
}

/// A token, with where it stands.
#[derive(Debug, PartialEq)]
struct Token {
    tok: Tok,
    /// The first token on its line.
    first: bool,
    /// A comment comes between it and the token before.
    after_comment: bool,
}

/// Lean's identifier characters, as far as telling tokens apart needs.
fn id_first(c: char) -> bool {
    c.is_alphabetic() || c == '_'
}

fn id_rest(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '\'' | '!' | '?')
}

/// Commands that declare syntax. A lakefile that declares its own tokens can split the rest of the
/// file in ways this reader does not follow (a token `q"` makes a quote start no string), so such a
/// lakefile gives no name.
const DECLARES_SYNTAX: &[&str] = &[
    "syntax",
    "macro",
    "macro_rules",
    "notation",
    "notation3",
    "infix",
    "infixl",
    "infixr",
    "prefix",
    "postfix",
    "elab",
    "elab_rules",
    "declare_syntax_cat",
    "binder_predicate",
];

/// Lean source as tokens, comments dropped. `None` for an unclosed comment, string or `«`, and for
/// any string this reader does not fully follow ([`string_end`]).
fn lean_tokens(text: &str) -> Option<Vec<Token>> {
    let cs: Vec<char> = text.chars().collect();
    let at = |i: usize| cs.get(i).copied();
    let mut out: Vec<Token> = Vec::new();
    let mut i = 0;
    // Whether no token has started on the current line yet; comments are not tokens.
    let mut line_start = true;
    // Whether a comment came after the last token.
    let mut comment = false;
    let push = |out: &mut Vec<Token>, tok: Tok, first: bool, comment: &mut bool| {
        out.push(Token {
            tok,
            first,
            after_comment: *comment,
        });
        *comment = false;
    };
    while let Some(c) = at(i) {
        let first = line_start;
        let before = out.len();
        if c.is_whitespace() {
            if c == '\n' {
                line_start = true;
            }
            i += 1;
        } else if c == '-' && at(i + 1) == Some('-') {
            while at(i).is_some_and(|c| c != '\n') {
                i += 1;
            }
            comment = true;
        } else if c == '/' && at(i + 1) == Some('-') {
            // Block comments nest; doc comments `/--` and `/-!` are block comments too.
            let mut depth = 1;
            i += 2;
            while depth > 0 {
                match (at(i)?, at(i + 1)) {
                    ('/', Some('-')) => {
                        depth += 1;
                        i += 2;
                    }
                    ('-', Some('/')) => {
                        depth -= 1;
                        i += 2;
                    }
                    ('\n', _) => {
                        line_start = true;
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            comment = true;
        } else if c == '"' {
            let (value, end) = string_end(&cs, i)?;
            i = end;
            push(&mut out, Tok::Str(value), first, &mut comment);
        } else if c == 'r' && matches!(at(i + 1), Some('"' | '#')) {
            // A raw string, `r"…"` or `r#"…"#`, or an identifier that starts with r.
            let hashes = cs[i + 1..].iter().take_while(|&&h| h == '#').count();
            if at(i + 1 + hashes) == Some('"') {
                let close: Vec<char> = std::iter::once('"')
                    .chain(std::iter::repeat_n('#', hashes))
                    .collect();
                let mut j = i + 2 + hashes;
                loop {
                    if j + close.len() > cs.len() {
                        return None;
                    }
                    if cs[j..j + close.len()] == close[..] {
                        break;
                    }
                    j += 1;
                }
                i = j + close.len();
                push(&mut out, Tok::Str(None), first, &mut comment);
            } else {
                let (t, next) = ident(&cs, i)?;
                push(&mut out, t, first, &mut comment);
                i = next;
            }
        } else if c == '\'' {
            // A character literal: `'a'`, `'\n'`, `'\''`, `'\u{3b1}'`.
            let mut j = i + 1;
            if at(j) == Some('\\') {
                j += 2;
            } else {
                j += 1;
            }
            while at(j).is_some_and(|c| c != '\'' && c != '\n') && j < i + 12 {
                j += 1;
            }
            if at(j) != Some('\'') {
                return None;
            }
            i = j + 1;
            push(&mut out, Tok::Other, first, &mut comment);
        } else if c == '`' {
            // A name literal (`` `package ``, ``` ``Lake.x ```) is a name, never the keyword.
            i += 1;
            if at(i) == Some('`') {
                i += 1;
            }
            if at(i).is_some_and(|c| id_first(c) || c == '«') {
                i = ident(&cs, i)?.1;
            }
            push(&mut out, Tok::Other, first, &mut comment);
        } else if id_first(c) || c == '«' {
            let (t, next) = ident(&cs, i)?;
            push(&mut out, t, first, &mut comment);
            i = next;
        } else {
            let t = if c == '#' { Tok::Hash } else { Tok::Other };
            push(&mut out, t, first, &mut comment);
            i += 1;
        }
        if out.len() > before {
            line_start = false;
        }
    }
    Some(out)
}

/// The string literal whose `"` is at `i`: its value (`None` when it holds an escape or a brace)
/// and where it ends.
///
/// Any string may be interpolated: Lean reads the braces of `s!"…"`, `m!"…"`, `throwError "…"`,
/// `dbg_trace "…"` and others as terms, with white space, a line break or a comment allowed between
/// the word and the quote. A term may hold quotes and comments that do not end the string where the
/// text seems to. So every string is read the same way: inside braces only names, dots, digits,
/// spaces and a prime that ends a name may stand, as in `{pkg.name}` and `{x'}`; anything else
/// there gives `None`. A string without braces ends at its first unescaped quote, as Lean reads it.
fn string_end(cs: &[char], mut i: usize) -> Option<(Option<String>, usize)> {
    i += 1;
    let mut value = String::new();
    let mut plain = true;
    let mut braces = false;
    // Whether the last character inside braces belongs to a name, which a prime may end.
    let mut in_name = false;
    loop {
        let c = *cs.get(i)?;
        if !braces {
            match c {
                '"' => return Some((plain.then_some(value), i + 1)),
                '\\' => {
                    plain = false;
                    cs.get(i + 1)?;
                    i += 2;
                }
                '{' => {
                    plain = false;
                    braces = true;
                    in_name = false;
                    i += 1;
                }
                c => {
                    value.push(c);
                    i += 1;
                }
            }
            continue;
        }
        match c {
            '}' => braces = false,
            c if c.is_alphabetic() || c == '_' => in_name = true,
            c if c.is_ascii_digit() => {}
            '\'' if in_name => {}
            '.' | ' ' => in_name = false,
            _ => return None,
        }
        i += 1;
    }
}

/// The identifier that starts at `i`, and where it ends: parts joined by dots, each plain or in
/// `«»`.
fn ident(cs: &[char], mut i: usize) -> Option<(Tok, usize)> {
    let mut parts = Vec::new();
    loop {
        if cs.get(i) == Some(&'«') {
            let len = cs[i + 1..].iter().position(|&c| c == '»')?;
            parts.push((cs[i + 1..i + 1 + len].iter().collect(), true));
            i += len + 2;
        } else {
            let start = i;
            i += 1;
            while cs.get(i).is_some_and(|&c| id_rest(c)) {
                i += 1;
            }
            parts.push((cs[start..i].iter().collect(), false));
        }
        match (cs.get(i), cs.get(i + 1)) {
            (Some('.'), Some(&c)) if id_first(c) || c == '«' => i += 1,
            _ => return Some((Tok::Ident(parts), i)),
        }
    }
}

/// Words that cannot name a package without `«»`: Lean's keywords that can follow `package`, and
/// the Lake DSL's own.
const NOT_A_NAME: &[&str] = &[
    "where",
    "with",
    "do",
    "if",
    "then",
    "else",
    "fun",
    "by",
    "in",
    "from",
    "at",
    "deriving",
    "extends",
    "package",
    "require",
    "lean_lib",
    "lean_exe",
    "script",
    "target",
    "extern_lib",
    "input_file",
    "input_dir",
    "post_update",
    "git",
];

/// The name of the one `package` command of a lakefile.lean: `package mathlib`, `package «foo-bar»`
/// or `package "foo-bar"`. `package` is a keyword in a lakefile, so every bare occurrence outside
/// comments and strings is the command or part of a quotation. The command starts its line; an
/// occurrence anywhere else, as in `` `(package x) ``, gives no name. With none, two or more, or a
/// name with dots, there is no name either.
///
/// A lakefile this reader may not follow gives no name at all: one with a string it does not
/// follow ([`string_end`]), one that declares syntax ([`DECLARES_SYNTAX`]), one with `#exit`, after
/// which Lean reads nothing, and one with a comment between `package` and the name.
fn from_lean(text: &str) -> Option<String> {
    let toks = lean_tokens(text)?;
    let word =
        |t: &Tok, w: &str| matches!(t, Tok::Ident(p) if p.len() == 1 && !p[0].1 && p[0].0 == w);
    if toks
        .iter()
        .any(|t| DECLARES_SYNTAX.iter().any(|w| word(&t.tok, w)))
        || toks
            .windows(2)
            .any(|w| w[0].tok == Tok::Hash && word(&w[1].tok, "exit"))
    {
        return None;
    }
    let mut found = toks
        .iter()
        .enumerate()
        .filter(|(_, t)| word(&t.tok, "package"));
    let (i, command) = found.next()?;
    if found.next().is_some() || !command.first {
        return None;
    }
    let name = toks.get(i + 1)?;
    if name.after_comment {
        return None;
    }
    match &name.tok {
        Tok::Ident(parts) if parts.len() == 1 => {
            let (name, quoted) = &parts[0];
            (*quoted || !NOT_A_NAME.contains(&name.as_str())).then(|| name.clone())
        }
        Tok::Str(Some(s)) => Some(s.clone()),
        _ => None,
    }
}

/// A reader of the TOML a lakefile.toml's root table holds, strict enough to find one key.
struct Toml {
    cs: Vec<char>,
    i: usize,
}

impl Toml {
    fn peek(&self) -> Option<char> {
        self.cs.get(self.i).copied()
    }

    fn starts(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, c)| self.cs.get(self.i + k) == Some(&c))
    }

    /// Spaces and tabs.
    fn ws(&mut self) {
        while matches!(self.peek(), Some(' ' | '\t')) {
            self.i += 1;
        }
    }

    fn comment(&mut self) {
        if self.peek() == Some('#') {
            while self.peek().is_some_and(|c| c != '\n') {
                self.i += 1;
            }
        }
    }

    /// White space, line ends and comments.
    fn blank(&mut self) {
        loop {
            self.ws();
            self.comment();
            match self.peek() {
                Some('\n' | '\r') => self.i += 1,
                _ => return,
            }
        }
    }

    /// The end of a key-value line: optional white space and comment, then a line end or the end.
    fn line_end(&mut self) -> Option<()> {
        self.ws();
        self.comment();
        if self.starts("\r\n") {
            self.i += 2;
        } else {
            match self.peek() {
                None => {}
                Some('\n') => self.i += 1,
                _ => return None,
            }
        }
        Some(())
    }

    /// A key: bare or quoted parts joined by dots.
    fn key(&mut self) -> Option<Vec<String>> {
        let mut parts = Vec::new();
        loop {
            self.ws();
            let part = match self.peek()? {
                '"' | '\'' => self.line_string()?,
                _ => {
                    let start = self.i;
                    while self
                        .peek()
                        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                    {
                        self.i += 1;
                    }
                    if self.i == start {
                        return None;
                    }
                    self.cs[start..self.i].iter().collect()
                }
            };
            parts.push(part);
            self.ws();
            if self.peek() == Some('.') {
                self.i += 1;
            } else {
                return Some(parts);
            }
        }
    }

    /// A basic (`"…"`) or literal (`'…'`) string on one line, with its escapes read.
    fn line_string(&mut self) -> Option<String> {
        if self.starts("\"\"\"") || self.starts("'''") {
            return None;
        }
        let quote = self.peek().filter(|q| matches!(q, '"' | '\''))?;
        self.i += 1;
        let mut s = String::new();
        loop {
            let c = self.peek()?;
            self.i += 1;
            match c {
                '\n' | '\r' => return None,
                c if c == quote => return Some(s),
                '\\' if quote == '"' => {
                    let e = self.peek()?;
                    self.i += 1;
                    match e {
                        'b' => s.push('\u{8}'),
                        't' => s.push('\t'),
                        'n' => s.push('\n'),
                        'f' => s.push('\u{c}'),
                        'r' => s.push('\r'),
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        'u' | 'U' => {
                            let n = if e == 'u' { 4 } else { 8 };
                            let hex: String = self.cs.get(self.i..self.i + n)?.iter().collect();
                            self.i += n;
                            s.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
                        }
                        _ => return None,
                    }
                }
                c => s.push(c),
            }
        }
    }

    /// Step over one value of any kind: strings, arrays, inline tables, numbers, booleans.
    fn skip_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_TOML_DEPTH {
            return None;
        }
        for quote in ["\"\"\"", "'''"] {
            if self.starts(quote) {
                self.i += 3;
                while !self.starts(quote) {
                    if quote == "\"\"\"" && self.peek() == Some('\\') {
                        self.i += 1;
                    }
                    self.peek()?;
                    self.i += 1;
                }
                // A closing delimiter may hold one or two quotes of the string's own.
                self.i += 3;
                let q = quote.chars().next()?;
                for _ in 0..2 {
                    if self.peek() == Some(q) {
                        self.i += 1;
                    }
                }
                return Some(());
            }
        }
        match self.peek()? {
            '"' | '\'' => self.line_string().map(|_| ()),
            '[' => {
                self.i += 1;
                loop {
                    self.blank();
                    if self.peek()? == ']' {
                        self.i += 1;
                        return Some(());
                    }
                    self.skip_value(depth + 1)?;
                    self.blank();
                    match self.peek()? {
                        ',' => self.i += 1,
                        ']' => {
                            self.i += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            '{' => {
                self.i += 1;
                loop {
                    self.blank();
                    if self.peek()? == '}' {
                        self.i += 1;
                        return Some(());
                    }
                    self.key()?;
                    self.ws();
                    (self.peek()? == '=').then_some(())?;
                    self.i += 1;
                    self.ws();
                    self.skip_value(depth + 1)?;
                    self.blank();
                    match self.peek()? {
                        ',' => self.i += 1,
                        '}' => {
                            self.i += 1;
                            return Some(());
                        }
                        _ => return None,
                    }
                }
            }
            _ => {
                let start = self.i;
                while self
                    .peek()
                    .is_some_and(|c| !c.is_whitespace() && !matches!(c, ',' | ']' | '}' | '#'))
                {
                    self.i += 1;
                }
                (self.i > start).then_some(())
            }
        }
    }
}

/// The root table's `name` of a lakefile.toml, a string on one line. Anything this reader does not
/// follow before the first table header, a second `name` included, gives none.
fn from_toml(text: &str) -> Option<String> {
    let mut p = Toml {
        cs: text.chars().collect(),
        i: 0,
    };
    let mut name = None;
    loop {
        p.blank();
        match p.peek() {
            None | Some('[') => return name,
            _ => {}
        }
        let key = p.key()?;
        p.ws();
        (p.peek()? == '=').then_some(())?;
        p.i += 1;
        p.ws();
        if key == ["name"] {
            if name.is_some() {
                return None;
            }
            let s = p.line_string()?;
            // Lake reads the string with `stringToLegalOrSimpleName`, which takes `«x»` as the name
            // `x`. One escaped part is read the same way here; anything else stays as written.
            name = Some(
                match s.strip_prefix('«').and_then(|r| r.strip_suffix('»')) {
                    Some(inner) if !inner.contains(['«', '»']) => inner.to_string(),
                    _ => s,
                },
            );
        } else {
            p.skip_value(0)?;
        }
        p.line_end()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lean_lakefile_names_its_package() {
        let mathlib = "import Lake\n\nopen Lake DSL\n\n/-!\n## Mathlib dependencies on upstream projects\n-/\n\nrequire \"leanprover-community\" / \"batteries\" @ git \"main\"\n\n/-- These options are used as `leanOptions`, prefixed by `` `weak``. -/\nabbrev mathlibLeanOptions := #[\n  ⟨`pp.unicode.fun, true⟩\n]\n\npackage mathlib where\n  testDriver := \"MathlibTest\"\n  leanOptions := mathlibLeanOptions\n\n@[default_target]\nlean_lib Mathlib where\n";
        assert_eq!(from_lean(mathlib).as_deref(), Some("mathlib"));
        for (src, want) in [
            ("package «mathlib» where\n", Some("mathlib")),
            ("package «lean4-example» where\n", Some("lean4-example")),
            ("package \"my-pkg\" where\n", Some("my-pkg")),
            ("package foo {\n  moreLeanArgs := #[]\n}\n", Some("foo")),
            ("package foo'", Some("foo'")),
            ("package «where» where", Some("where")),
            ("/-- The package. -/\npackage proj", Some("proj")),
            ("-- package wrong\npackage right", Some("right")),
            (
                "/- package wrong /- nested -/ still a comment -/ package right",
                Some("right"),
            ),
            ("def s := \"package wrong\"\npackage right", Some("right")),
            (
                "def s := r#\"package \"wrong\"\"#\npackage right",
                Some("right"),
            ),
            ("def n := `package\npackage right", Some("right")),
            ("def c := '\\''\npackage right", Some("right")),
            ("open Lake.package\npackage right", Some("right")),
            (
                "package_facet x : Unit := pure ()\npackage right",
                Some("right"),
            ),
            // No name, or one QED does not read.
            ("package where\n", None),
            ("package\n  where", None),
            ("package {}\n", None),
            ("package foo.bar where\n", None),
            ("package \"esc\\\"aped\" where\n", None),
            ("lean_lib Foo\n", None),
            ("package a\npackage b\n", None),
            ("def p := `(package x)\npackage right", None),
            ("/- unclosed comment\npackage x", None),
            ("def s := \"unclosed\npackage x", None),
            ("package «unclosed", None),
            // The command starts its line; comments are no tokens, white space before it is fine.
            ("/-- The package.\n-/ package proj", Some("proj")),
            ("  package indented where", Some("indented")),
            // A decoy in a quotation or an interpolated string is never the command.
            ("def q := `(package fake)\n", None),
            ("def s := s!\"{\"package fake\"}\"\n", None),
            // An interpolated string is skipped whole, braces and escapes included. A quote inside
            // its braces is Lean code, which the reader does not follow, so it gives no name.
            (
                "post_update pkg do\n  IO.println s!\"{pkg.name}: \\{ok\\} {x'} package fake\"\npackage right",
                Some("right"),
            ),
            (
                "def s := s!\"{'\"'}\" ++ \"'\"\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            ("def s := m!\"{\"x\"}\"\npackage right", None),
            ("def s := s!\"{1}\npackage x", None),
            (
                "def s := s!\"it's \\\"{1}\\\"\"\npackage right",
                Some("right"),
            ),
            // Any string may be interpolated, whatever comes before it: white space, a line break or
            // a comment after `s!`, or a word such as `dbg_trace`. Lake names each of these `real`
            // (Lake v4.36.0, reviewer B of issue #13, round 1).
            (
                "def s := s! \"{'\"'}\" ++ \"'\"\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            (
                "def s := s!\n  \"{'\"'}\" ++ \"'\"\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            (
                "def s := s! /- c -/ \"{'\"'}\" ++ \"'\"\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            (
                "def s : Nat := dbg_trace \"{'\"'}\"; \"'\".length\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            // A comment inside the braces is Lean's, and a quote in it ends nothing.
            (
                "def s := s!\"{(1 -- }\"\n  : Nat)}\npackage fake\n\"\npackage real where\n-- \"\n",
                None,
            ),
            (
                "def s := s!\"{1 /- }\"\n-/}\npackage fake\n\"\npackage real where\n-- \"\n",
                None,
            ),
            // A lakefile that declares a token, here one that starts with a quote.
            (
                "macro \"q\\\"\" : term => `(\"\")\ndef s := q\"\npackage real where\ndef decoy := \"\npackage fake\n\"\n-- \"\n",
                None,
            ),
            ("notation \"x\" => 1\npackage right", None),
            // Lean reads nothing after #exit.
            ("def x := 1\n#exit\npackage fake\n", None),
            // A comment between `package` and the name.
            ("package /- c -/ real where\n", None),
            ("package -- c\n  real where\n", None),
            // What honest lakefiles hold still reads: names in braces, escapes, a doc comment.
            (
                "package right where\npost_update pkg do\n  if (← IO.getEnv \"X\") != some \"1\" then\n    error s!\"{pkg.baseName}: failed to fetch cache, {out.exitCode} {rootMods.size}\"\n",
                Some("right"),
            ),
            ("def a := \"\\u{3b1}\"\npackage right", Some("right")),
            ("def a := \"{x}\"\npackage right", Some("right")),
            // A brace this reader cannot follow gives no name, even in a string Lean does not
            // interpolate.
            ("def a := \"{\"\npackage right", None),
            ("@[default_target] package attributed", None),
        ] {
            assert_eq!(from_lean(src).as_deref(), want, "{src:?}");
        }
    }

    #[test]
    fn a_toml_lakefile_names_its_package() {
        let n11 = "name = \"proj5\"\ndefaultTargets = [\"Proj5\"]\n\n[[lean_lib]]\nname = \"Proj5\"\nroots = [\"Proj5\", \"Badα\"]\n";
        assert_eq!(from_toml(n11).as_deref(), Some("proj5"));
        for (src, want) in [
            ("name = 'mathlib'", Some("mathlib")),
            ("\"name\" = \"quoted-key\"\n", Some("quoted-key")),
            ("name = \"tab\\u0041\" # a comment\r\n", Some("tabA")),
            ("# comment\n\n  name\t=\t\"spaced\"\n", Some("spaced")),
            (
                "version = \"0.1.0\"\nkeywords = [\n  \"a\", # name = \"wrong\"\n  [\"b\"],\n]\nname = \"after-array\"\n",
                Some("after-array"),
            ),
            (
                "description = \"\"\"\nname = \"wrong\"\n\"\"\"\nname = \"after-string\"\n",
                Some("after-string"),
            ),
            (
                "leanOptions = { pp.unicode.fun = true, autoImplicit = false }\nname = \"x\"\n",
                Some("x"),
            ),
            (
                "testDriver = 'T'\nname = \"x\"\n[[require]]\nname = \"dep\"\n",
                Some("x"),
            ),
            // No name, or one QED does not read.
            ("[[lean_lib]]\nname = \"Lib\"\n", None),
            ("version = \"1\"\n", None),
            ("name = \"a\"\nname = \"b\"\n", None),
            ("name = \"\"\"multi\"\"\"\n", None),
            ("name = \"unclosed\n", None),
            ("name = \"a\" junk\n", None),
            ("name = \"bad \\q escape\"\n", None),
            ("name.first = \"x\"\n", None),
            ("keywords = [\"a\"\nname = \"x\"\n", None),
            ("name = 3\n", None),
            // Lake takes `«x»` in a string as the name `x`.
            (
                "name = \"«lean-training-data»\"\n",
                Some("lean-training-data"),
            ),
            ("name = \"«a»b»\"\n", Some("«a»b»")),
            ("name = \"«»\"\n", Some("")),
        ] {
            assert_eq!(from_toml(src).as_deref(), want, "{src:?}");
        }
        let deep = format!("x = {}{}\nname = \"n\"\n", "[".repeat(100), "]".repeat(100));
        assert_eq!(from_toml(&deep), None, "nesting is bounded");
    }

    /// Arbitrary text never makes either reader panic or loop.
    #[test]
    fn any_text_is_read_without_panic() {
        let alphabet: Vec<char> = "package name = \"'«»#[]{}.,-/\n\r\\`rmathlib_αé0123456789 \t"
            .chars()
            .collect();
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        for _ in 0..20_000 {
            let len = (seed % 48) as usize;
            let mut s = String::new();
            for _ in 0..len {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                s.push(alphabet[(seed % alphabet.len() as u64) as usize]);
            }
            let _ = from_lean(&s);
            let _ = from_toml(&s);
        }
    }

    #[test]
    fn lake_takes_lakefile_lean_first_and_qed_reads_only_what_lake_would() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path();
        assert_eq!(package_name(p), None, "no lakefile");
        std::fs::write(p.join("lakefile.toml"), "name = \"from-toml\"\n").unwrap();
        assert_eq!(package_name(p).as_deref(), Some("from-toml"));
        std::fs::write(p.join("lakefile.lean"), "package «from-lean»\n").unwrap();
        assert_eq!(package_name(p).as_deref(), Some("from-lean"));
        // A lakefile.lean QED cannot read gives no name, never the toml's.
        std::fs::write(p.join("lakefile.lean"), "package foo.bar\n").unwrap();
        assert_eq!(package_name(p), None);
        std::fs::remove_file(p.join("lakefile.lean")).unwrap();
        std::os::unix::fs::symlink(p.join("lakefile.toml"), p.join("lakefile.lean")).unwrap();
        assert_eq!(package_name(p), None, "a link is not followed");
        std::fs::remove_file(p.join("lakefile.lean")).unwrap();
        let big = format!(
            "name = \"big\"\n{}",
            "# x\n".repeat(MAX_LAKEFILE_BYTES as usize / 4)
        );
        std::fs::write(p.join("lakefile.toml"), big).unwrap();
        assert_eq!(package_name(p), None, "over the cap");
        std::fs::write(p.join("lakefile.toml"), "name = \"a b\"\n").unwrap();
        assert_eq!(package_name(p), None, "a name lake_package_ok refuses");
        std::fs::write(p.join("lakefile.toml"), b"name = \"x\xff\"\n").unwrap();
        assert_eq!(package_name(p), None, "not UTF-8");
        std::fs::write(p.join("lakefile.toml"), "name = \"«a»b»\"\n").unwrap();
        assert_eq!(package_name(p), None, "a name with a guillemet inside");
        std::fs::write(p.join("lakefile.toml"), "name = \"«»\"\n").unwrap();
        assert_eq!(package_name(p), None, "an empty name");
        std::fs::remove_file(p.join("lakefile.toml")).unwrap();
        std::fs::create_dir(p.join("lakefile.lean")).unwrap();
        assert_eq!(package_name(p), None, "a directory");
        std::fs::remove_dir(p.join("lakefile.lean")).unwrap();
        mkfifo(&p.join("lakefile.lean"));
        assert_eq!(package_name(p), None, "a FIFO is never opened");
    }

    fn mkfifo(path: &Path) {
        let st = std::process::Command::new("mkfifo")
            .arg(path)
            .status()
            .expect("mkfifo runs");
        assert!(st.success(), "mkfifo");
    }

    /// The trusted side takes from the step's report one name and nothing else, whatever the
    /// sandboxed step wrote there.
    #[test]
    fn the_trusted_side_reads_one_checked_name_from_the_report() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("lake-package");
        assert_eq!(read_report(&f), None, "no report");
        for (body, want) in [
            (&b"mathlib\n"[..], Some("mathlib")),
            (b"lean4-example", Some("lean4-example")),
            (b"", None),
            (b"\n", None),
            (b"mathlib\n\n", None),
            (b"math lib\n", None),
            (b"a.b\n", None),
            (b"x\"\nrev = \"main\n", None),
            (b"x\xff\n", None),
            (b"caf\xc3\xa9\n", None),
        ] {
            std::fs::write(&f, body).unwrap();
            assert_eq!(read_report(&f).as_deref(), want, "{body:?}");
        }
        std::fs::write(&f, "a".repeat(MAX_REPORT_BYTES as usize + 1)).unwrap();
        assert_eq!(read_report(&f), None, "over the cap");
        std::fs::remove_file(&f).unwrap();
        let target = d.path().join("elsewhere");
        std::fs::write(&target, "mathlib\n").unwrap();
        std::os::unix::fs::symlink(&target, &f).unwrap();
        assert_eq!(read_report(&f), None, "a link is not followed");
        std::fs::remove_file(&f).unwrap();
        mkfifo(&f);
        assert_eq!(read_report(&f), None, "a FIFO is never opened");
    }
}
