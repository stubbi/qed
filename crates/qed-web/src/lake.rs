//! How to depend on a listed theorem from another Lake project: the `require` entry for
//! lakefile.toml and for lakefile.lean, pinned to the commit QED verified, the `import` of the
//! declaration's module, a `#check`, and the `lean-toolchain` line. The theorem page, its markdown
//! copy, the REST API and MCP (`get_theorem`'s `use`) take them from here.
//!
//! The package name is the one the project's lakefile declares, as the run's fetch step read it
//! (`qed_verify::lakefile`). It is untrusted text, so it is checked again with
//! [`lake_package_ok`] before it is used. Every value from a record is escaped for the language it
//! lands in: TOML strings, Lean strings, Lean names. QED never guesses a package name: a record
//! without one gets no `require` entry, and says why.

use qed_core::project::lake_package_ok;
use qed_core::read::theorems::TheoremDetail;

use crate::shell;

/// Why a listed theorem has no `require` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoRequire {
    /// A challenge and solution pair: its files are not a library.
    Pair,
    /// The project has no repository address.
    NoRepository,
    /// The record has no commit.
    NoCommit,
    /// The run recorded no package name: it ran before QED recorded one, or the lakefile states
    /// none that QED reads.
    NoPackage,
}

/// The lines that put a theorem to use in another Lake project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    pub package: Option<String>,
    pub require_toml: Option<String>,
    pub require_lean: Option<String>,
    /// `lake update <package>`, which fetches the dependency once the lakefile requires it.
    pub update: Option<String>,
    pub import: Option<String>,
    pub check: Option<String>,
    pub lean_toolchain: Option<String>,
    /// Set when there is no `require` entry.
    pub no_require: Option<NoRequire>,
}

impl Use {
    /// Whether the record is a challenge and solution pair, which no project can depend on.
    pub fn pair(&self) -> bool {
        self.no_require == Some(NoRequire::Pair)
    }

    /// Why a project theorem has no import or no `#check` line, when it lacks one: the page, its
    /// markdown copy and the API's `note` say the same.
    pub fn missing_lines(&self) -> Option<&'static str> {
        if self.pair() {
            return None;
        }
        match (&self.import, &self.check) {
            (None, None) => Some(
                "QED shows no import or #check line: Lean source cannot spell this theorem's module and name, or QED has no module for it.",
            ),
            (None, Some(_)) => Some(
                "QED shows no import line: Lean source cannot spell the module, or QED has no module for this theorem.",
            ),
            (Some(_), None) => {
                Some("QED shows no #check line: Lean source cannot spell this theorem's name.")
            }
            _ => None,
        }
    }

    /// Why there is no `require` entry, for the template: `pair`, `no_repository`, `no_commit`,
    /// `no_package`, or empty when there is one.
    pub fn why(&self) -> &'static str {
        match self.no_require {
            None => "",
            Some(NoRequire::Pair) => "pair",
            Some(NoRequire::NoRepository) => "no_repository",
            Some(NoRequire::NoCommit) => "no_commit",
            Some(NoRequire::NoPackage) => "no_package",
        }
    }
}

/// The toolchains whose tokens [`LEAN_TOKENS`] lists.
const TOKENS_OF: &[&str] = &["leanprover/lean4:v4.33.1", "leanprover/lean4:v4.36.0"];

/// The tokens of Lean v4.33.1 and v4.36.0 that look like identifiers, with `import Lake` and
/// `open Lake DSL`, as each toolchain's parser token table (`Lean.Parser.parserExtension`) lists
/// them: words a lakefile.lean cannot use as a bare name. v4.33.1's are a subset of v4.36.0's.
/// Lake's `git` and `copy` are non-reserved and read as names.
const LEAN_TOKENS: &str = "\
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

/// A package name as a lakefile.lean `require` spells it: bare when it is an ASCII identifier and
/// no token of the toolchain the project needs, else in `«»`, which every toolchain reads. A
/// toolchain whose tokens [`LEAN_TOKENS`] does not list gets `«»` always. `None` for a name
/// [`lake_package_ok`] refuses.
pub fn lean_package(name: &str, toolchain: Option<&str>) -> Option<String> {
    if !lake_package_ok(name) {
        return None;
    }
    let ident = name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'');
    let known = toolchain.is_some_and(|t| TOKENS_OF.contains(&t));
    let token = LEAN_TOKENS.split_ascii_whitespace().any(|t| t == name);
    Some(if ident && known && !token {
        name.to_string()
    } else {
        format!("«{name}»")
    })
}

/// `lake update <package>`, with the name as Lake's command line reads it (a name literal, or in
/// `«»`) and quoted for the shell.
fn update_command(name: &str) -> String {
    let literal = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '\'' | '!' | '?'));
    let arg = if literal {
        name.to_string()
    } else {
        format!("«{name}»")
    };
    format!("lake update {}", shell::quote(&arg))
}

/// A TOML basic string: `"…"`, with `"`, `\` and control characters escaped.
pub fn toml_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A Lean string literal: `"…"`, with `"`, `\` and control characters escaped.
pub fn lean_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// What the lines are made from, as a record holds it.
#[derive(Debug, Clone)]
pub struct Source {
    /// The theorem's Lean name, as QED stores it.
    pub name: String,
    pub module: Option<String>,
    pub repository: Option<String>,
    pub commit: Option<String>,
    /// The toolchain QED verified the project with.
    pub toolchain: Option<String>,
    /// The package name the run recorded.
    pub package: Option<String>,
    /// A challenge and solution pair.
    pub pair: bool,
}

impl Source {
    pub fn of(t: &TheoremDetail) -> Source {
        Source {
            name: t.name.clone(),
            module: t.module.clone(),
            repository: t.repository(),
            commit: t.commit(),
            toolchain: t.toolchain.clone(),
            package: t.lake_package.clone(),
            pair: t.candidate_kind.as_deref() == Some("pair") || t.polarity.is_some(),
        }
    }
}

/// The lines for a listed theorem. The caller decides that it is listed.
pub fn for_theorem(t: &TheoremDetail) -> Use {
    lines(&Source::of(t))
}

/// The lines [`Source`] gives.
pub fn lines(s: &Source) -> Use {
    if s.pair {
        return Use {
            package: None,
            require_toml: None,
            require_lean: None,
            update: None,
            import: None,
            check: None,
            lean_toolchain: None,
            no_require: Some(NoRequire::Pair),
        };
    }
    let package = s.package.clone().filter(|p| lake_package_ok(p));
    let no_require = match (&s.repository, &s.commit, &package) {
        (None, _, _) => Some(NoRequire::NoRepository),
        (_, None, _) => Some(NoRequire::NoCommit),
        (_, _, None) => Some(NoRequire::NoPackage),
        _ => None,
    };
    let (require_toml, require_lean, update) = match (&s.repository, &s.commit, &package) {
        (Some(r), Some(c), Some(p)) => (
            Some(format!(
                "[[require]]\nname = {}\ngit = {}\nrev = {}",
                toml_string(p),
                toml_string(r),
                toml_string(c)
            )),
            lean_package(p, s.toolchain.as_deref()).map(|i| {
                format!(
                    "require {i} from git\n  {} @ {}",
                    lean_string(r),
                    lean_string(c)
                )
            }),
            Some(update_command(p)),
        ),
        _ => (None, None, None),
    };
    Use {
        package,
        require_toml,
        require_lean,
        update,
        import: s
            .module
            .as_deref()
            .and_then(shell::lean_name)
            .map(|m| format!("import {m}")),
        check: shell::lean_name(&s.name).map(|n| format!("#check @{n}")),
        lean_toolchain: s
            .toolchain
            .clone()
            .filter(|tc| !tc.is_empty() && !tc.chars().any(char::is_control)),
        no_require,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mathlib(package: Option<&str>) -> Source {
        Source {
            name: "Nat.exists_infinite_primes".into(),
            module: Some("Mathlib.Data.Nat.Prime.Infinite".into()),
            repository: Some("https://github.com/leanprover-community/mathlib4".into()),
            commit: Some("fc4f59e5b6a0f5d2a4c8e1b3d7f9a2c4e6b8d0f1".into()),
            toolchain: Some("leanprover/lean4:v4.36.0".into()),
            package: package.map(String::from),
            pair: false,
        }
    }

    #[test]
    fn a_project_theorem_gets_both_require_entries_pinned_to_the_commit() {
        let u = lines(&mathlib(Some("mathlib")));
        assert_eq!(u.no_require, None);
        assert_eq!(
            u.require_toml.as_deref(),
            Some(
                "[[require]]\nname = \"mathlib\"\ngit = \"https://github.com/leanprover-community/mathlib4\"\nrev = \"fc4f59e5b6a0f5d2a4c8e1b3d7f9a2c4e6b8d0f1\""
            )
        );
        assert_eq!(
            u.require_lean.as_deref(),
            Some(
                "require mathlib from git\n  \"https://github.com/leanprover-community/mathlib4\" @ \"fc4f59e5b6a0f5d2a4c8e1b3d7f9a2c4e6b8d0f1\""
            )
        );
        assert_eq!(u.update.as_deref(), Some("lake update mathlib"));
        assert_eq!(
            u.import.as_deref(),
            Some("import Mathlib.Data.Nat.Prime.Infinite")
        );
        assert_eq!(
            u.check.as_deref(),
            Some("#check @Nat.exists_infinite_primes")
        );
        assert_eq!(
            u.lean_toolchain.as_deref(),
            Some("leanprover/lean4:v4.36.0")
        );
    }

    #[test]
    fn a_name_lean_cannot_read_bare_is_quoted_in_lean_and_plain_in_toml() {
        let u = lines(&mathlib(Some("lean4-example")));
        assert!(
            u.require_toml
                .unwrap()
                .contains("name = \"lean4-example\"\n")
        );
        assert!(
            u.require_lean
                .unwrap()
                .starts_with("require «lean4-example» from git\n")
        );
        assert_eq!(u.update.as_deref(), Some("lake update '«lean4-example»'"));
        let v436 = Some("leanprover/lean4:v4.36.0");
        let v433 = Some("leanprover/lean4:v4.33.1");
        for (name, want) in [
            ("mathlib", "mathlib"),
            ("Qq", "Qq"),
            ("foo'", "foo'"),
            ("git", "git"),
            ("lean4-example", "«lean4-example»"),
            ("4ever", "«4ever»"),
            ("foo!", "«foo!»"),
            ("_", "«_»"),
            ("_x", "«_x»"),
            // Tokens of Lean or of the Lake DSL: written bare, none of these parse.
            ("from", "«from»"),
            ("sorry", "«sorry»"),
            ("abbrev", "«abbrev»"),
            ("opaque", "«opaque»"),
            ("notation", "«notation»"),
            ("package", "«package»"),
            ("require", "«require»"),
            ("lean_lib", "«lean_lib»"),
            ("where", "«where»"),
            ("meta", "«meta»"),
            ("Type", "«Type»"),
        ] {
            assert_eq!(lean_package(name, v436).as_deref(), Some(want), "{name}");
        }
        assert_eq!(lean_package("sorry", v433).as_deref(), Some("«sorry»"));
        assert_eq!(lean_package("recall", v433).as_deref(), Some("«recall»"));
        // A toolchain whose tokens QED does not list: always in «».
        for tc in [Some("leanprover/lean4:v4.40.0"), None] {
            assert_eq!(lean_package("mathlib", tc).as_deref(), Some("«mathlib»"));
        }
        assert_eq!(lean_package("a.b", v436), None);
        assert_eq!(lean_package("a»b", v436), None);
        assert_eq!(lean_package("théorèmes", v436), None);
        assert_eq!(update_command("mathlib"), "lake update mathlib");
        assert_eq!(update_command("sorry"), "lake update sorry");
        assert_eq!(update_command("foo!"), "lake update 'foo!'");
        assert_eq!(update_command("4ever"), "lake update '«4ever»'");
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

    #[test]
    fn no_package_name_means_no_require_entry() {
        for p in [None, Some("bad name"), Some("x\"; rm -rf ~"), Some("a.b")] {
            let u = lines(&mathlib(p));
            assert_eq!(u.no_require, Some(NoRequire::NoPackage), "{p:?}");
            assert_eq!(
                (u.require_toml, u.require_lean, u.update),
                (None, None, None)
            );
            assert!(u.import.is_some() && u.check.is_some() && u.lean_toolchain.is_some());
        }
        let mut t = mathlib(Some("mathlib"));
        t.repository = None;
        assert_eq!(lines(&t).no_require, Some(NoRequire::NoRepository));
        let mut t = mathlib(Some("mathlib"));
        t.commit = None;
        assert_eq!(lines(&t).no_require, Some(NoRequire::NoCommit));
        let mut t = mathlib(Some("mathlib"));
        t.pair = true;
        let u = lines(&t);
        assert!(u.pair());
        assert_eq!(
            (u.require_toml, u.import, u.check, u.lean_toolchain),
            (None, None, None, None)
        );
    }

    #[test]
    fn values_from_a_record_are_escaped_for_toml_and_lean() {
        let mut t = mathlib(Some("mathlib"));
        t.repository = Some("https://example.org/a\"b\\c\nd".into());
        let u = lines(&t);
        let toml = u.require_toml.unwrap();
        assert!(
            toml.contains("git = \"https://example.org/a\\\"b\\\\c\\nd\"\n"),
            "{toml}"
        );
        assert_eq!(toml.lines().count(), 4, "one value per line: {toml}");
        let lean = u.require_lean.unwrap();
        assert!(
            lean.contains("\"https://example.org/a\\\"b\\\\c\\nd\" @ "),
            "{lean}"
        );
        assert_eq!(toml_string("\u{7}é"), "\"\\u0007é\"");
        assert_eq!(lean_string("\u{0}\t"), "\"\\u0000\\t\"");
        let mut t = mathlib(Some("mathlib"));
        t.name = "X.«a\nb»".into();
        t.module = Some("M.a\nb".into());
        t.toolchain = Some("v4\nrm".into());
        let u = lines(&t);
        assert_eq!((u.check, u.import, u.lean_toolchain), (None, None, None));
        let mut t = mathlib(Some("mathlib"));
        t.name = "Foo.fun".into();
        t.module = Some("Proj.fun".into());
        let u = lines(&t);
        assert_eq!(u.check.as_deref(), Some("#check @Foo.«fun»"));
        assert_eq!(u.import.as_deref(), Some("import Proj.«fun»"));
    }
}
