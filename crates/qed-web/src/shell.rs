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

/// The toolchains whose tokens [`LEAN_TOKENS`] lists.
pub const TOKENS_OF: &[&str] = &["leanprover/lean4:v4.33.1", "leanprover/lean4:v4.36.0"];

/// The tokens of Lean v4.33.1 and v4.36.0 that look like identifiers, with `import Lake` and
/// `open Lake DSL`, as each toolchain's parser token table (`Lean.Parser.parserExtension`) lists
/// them: words Lean source cannot use as a bare name of one part (in a dotted name the longer
/// identifier wins). v4.33.1's are a subset of v4.36.0's. Lake's `git` and `copy` are
/// non-reserved and read as names. A library a file imports can add tokens of its own.
pub const LEAN_TOKENS: &str = "\
    Prop Sort StateRefT Type abbrev add_decl_doc assert_not_exists assert_not_imported at \
    attribute axiom bif binder_predicate break builtin_cbv_simproc builtin_cbv_simproc_decl \
    builtin_dsimproc builtin_dsimproc_decl builtin_facet builtin_grind_propagator \
    builtin_initialize builtin_simproc builtin_simproc_decl by by_elab calc catch cbv_eval \
    cbv_simproc cbv_simproc_decl class coinductive coinductive_fixpoint configuration \
    continue custom_data data_type dbg_trace declare_bitwise_int_theorems \
    declare_bitwise_uint_theorems declare_decidable_int_quantifiers \
    declare_decidable_uint_quantifiers declare_int_theorems declare_simp_like_tactic \
    declare_syntax_cat declare_uint_theorems decreasing_by def deprecated_module \
    deprecated_syntax deriving do docs_to_verso dsimproc dsimproc_decl elab elab_rules else \
    end eval_prec eval_prio example exists export extends extern_lib facet_data family_def \
    finally for forall from fun generalizing grind_annotated grind_pattern grind_propagator \
    have haveI hiding hydrate_opaque_type idbg if import in include include_str inductive \
    inductive_fixpoint inferInstanceAs infix infixl infixr init_grind_norm init_quot \
    initialize input_dir input_file instance leading_parser lean_exe lean_lib let letI \
    let_delayed let_expr let_fun let_tmp library_data library_facet local logNamedError \
    logNamedErrorAt logNamedWarning logNamedWarningAt macro macro_rules match match_expr \
    matches max_prec meta mod_cast module_data module_facet monotonicity_by mut mutual \
    namespace nat_lit no_index nofun nomatch noncomputable nonempty_type nonrec \
    norm_cast_add_elim notation omit opaque open package package_data package_facet partial \
    partial_fixpoint post_update postfix prefix private protected public recall \
    recommended_spelling register_builtin_option register_error_explanation register_option \
    register_parser_alias register_sym_dsimp register_sym_simp register_tactic_tag renaming \
    repeat require return run_cmd run_elab run_io run_meta scoped script seal section \
    set_library_suggestions set_option show show_term show_term_elab simproc simproc_decl \
    sorry structure suffices syntax tactic_alt tactic_extension tactic_name tactic_tag \
    target termination_by then theorem throwError throwErrorAt throwNamedError \
    throwNamedErrorAt trailing_parser try unif_hint universe unless unlock_limits unsafe \
    unseal until using variable where while with with_annotate_term with_weak_namespace \
    without_expected_type";

/// Whether [`LEAN_TOKENS`] lists the tokens of this toolchain.
pub fn tokens_known(toolchain: Option<&str>) -> bool {
    toolchain.is_some_and(|t| TOKENS_OF.contains(&t))
}

/// Whether `word` is one of [`LEAN_TOKENS`].
pub fn is_lean_token(word: &str) -> bool {
    LEAN_TOKENS.split_ascii_whitespace().any(|t| t == word)
}

/// A Lean name as an `import` line spells it: each component bare when Lean reads it as an
/// identifier, else in `«»`. A name of one part is bare only for a toolchain whose tokens
/// [`LEAN_TOKENS`] lists and only when it is none of them; the header of a file is read with those
/// tokens alone. `None` when no Lean source can spell it on one line: a component is empty, a
/// number (stored without `«»`; `«2024»` is a string component and is spelled so), or holds `»`
/// or a control character such as a line break.
pub fn lean_name(name: &str, toolchain: Option<&str>) -> Option<String> {
    spell(name, |p| tokens_known(toolchain) && !is_lean_token(p))
}

/// A Lean name as a term after the imports spells it (`#check @…`, `#print axioms …`): as
/// [`lean_name`], except that a name of one part is always in `«»`, because a library the file
/// imports may make any word a token.
pub fn lean_term(name: &str) -> Option<String> {
    spell(name, |_| false)
}

/// The spelling both of them share; `one_part_bare` decides for a plain name of one part.
fn spell(name: &str, one_part_bare: impl Fn(&str) -> bool) -> Option<String> {
    let parts = name_components(name);
    let one_part = parts.len() == 1;
    let mut out = Vec::with_capacity(parts.len());
    for (p, escaped) in &parts {
        if p.is_empty()
            || (!escaped && p.chars().all(|c| c.is_ascii_digit()))
            || p.contains('»')
            || p.chars().any(char::is_control)
        {
            return None;
        }
        out.push(if plain_ident(p) && (!one_part || one_part_bare(p)) {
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

    /// `lean_name` for a toolchain whose tokens QED lists.
    fn import_name(name: &str) -> Option<String> {
        lean_name(name, Some("leanprover/lean4:v4.36.0"))
    }

    /// Every word of the token list looks like an identifier, so the list cannot hide a typo that
    /// joins two tokens.
    #[test]
    fn the_token_list_holds_identifier_words() {
        let words: Vec<&str> = LEAN_TOKENS.split_ascii_whitespace().collect();
        assert!(words.len() > 200, "{} tokens", words.len());
        for w in &words {
            assert!(
                w.starts_with(|c: char| c.is_ascii_alphabetic())
                    && w.chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\''),
                "{w}"
            );
        }
        assert!(
            !words.contains(&"git") && !words.contains(&"copy"),
            "non-reserved in Lake"
        );
    }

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
        assert_eq!(import_name("Nat.add_comm").as_deref(), Some("Nat.add_comm"));
        assert_eq!(
            import_name("Demo.add_comm'").as_deref(),
            Some("Demo.add_comm'")
        );
        assert_eq!(
            import_name("Edge.ε_lt_δ₁_even").as_deref(),
            Some("Edge.ε_lt_δ₁_even")
        );
        assert_eq!(
            import_name("Edge.«théorème de l'addition»").as_deref(),
            Some("Edge.«théorème de l'addition»")
        );
        assert_eq!(
            import_name("Edge.théorème").as_deref(),
            Some("Edge.«théorème»"),
            "an unescaped stored name is escaped"
        );
        assert_eq!(import_name("Foo.«a.b».c").as_deref(), Some("Foo.«a.b».c"));
        assert_eq!(import_name("Foo.fun").as_deref(), Some("Foo.«fun»"));
        assert_eq!(
            import_name("X.«$(touch pwned)»").as_deref(),
            Some("X.«$(touch pwned)»")
        );
        assert_eq!(import_name("X.«a\nEOF\nrm canary»"), None);
        assert_eq!(import_name("X.«a»b»"), None);
        assert_eq!(import_name("_private.X.0.y"), None);
        assert_eq!(
            import_name("Foo.«2024».Bar").as_deref(),
            Some("Foo.«2024».Bar"),
            "a string component of digits"
        );
        assert_eq!(import_name("X..y"), None);
        // One part: tokens go in «» in an import; any word does in a term, after the imports.
        assert_eq!(import_name("Demo").as_deref(), Some("Demo"));
        assert_eq!(import_name("abbrev").as_deref(), Some("«abbrev»"));
        assert_eq!(import_name("sorry").as_deref(), Some("«sorry»"));
        assert_eq!(import_name("fun").as_deref(), Some("«fun»"));
        assert_eq!(
            lean_name("Demo", Some("leanprover/lean4:v4.40.0")).as_deref(),
            Some("«Demo»"),
            "a toolchain whose tokens QED does not list"
        );
        assert_eq!(lean_name("Demo", None).as_deref(), Some("«Demo»"));
        assert_eq!(lean_term("abbrev").as_deref(), Some("«abbrev»"));
        assert_eq!(lean_term("foo").as_deref(), Some("«foo»"));
        assert_eq!(lean_term("Dep.abbrev").as_deref(), Some("Dep.abbrev"));
        assert_eq!(lean_term("Dep.sorry").as_deref(), Some("Dep.sorry"));
        assert_eq!(lean_term("Foo.fun").as_deref(), Some("Foo.«fun»"));
        assert_eq!(lean_term("X.«a\nb»"), None);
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
            let lean = lean_term(n).expect("spellable");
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
