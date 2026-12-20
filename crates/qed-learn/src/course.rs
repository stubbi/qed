//! The Lean file QED checks for a learner's region of a course task, and where the region sits in
//! it. The site writes the file when a learner submits (`qed-web`, `Course::file`); the check in the
//! browser writes the same file from the same task, so that Lean in the tab elaborates exactly the
//! file QED will check.
//!
//! A task reaches the browser as a [`LeanTask`]: the parts of a course task the file and the rules
//! read. It never holds the task's solution, which the page never shows.

use std::ops::Range;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::learn_rules::Requirements;

/// Longest region a learner can send, in bytes.
pub const MAX_PROOF: usize = 16 * 1024;
/// Longest region of a project task, which holds a whole development, in bytes.
pub const MAX_FILE: usize = 64 * 1024;

/// A Lean task of the course, as the checked file and the rules read it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeanTask {
    /// The course's title, which the file's first line names.
    pub course: String,
    /// The episode's code, such as `1.2`.
    pub episode: String,
    /// The task's number in its episode, counted from 1.
    pub n: usize,
    /// Lines before everything else, such as `import Mathlib`.
    #[serde(default)]
    pub preamble: String,
    /// Fixed Lean before the learner's region, as the video shows it.
    #[serde(default)]
    pub given: String,
    /// The region as it starts.
    #[serde(default)]
    pub starter: String,
    /// Fixed Lean after the learner's region.
    #[serde(default)]
    pub after: String,
    /// Names declared in `given` or `after`, after examples are named, whose exported type must
    /// equal the one in the task's reference file.
    #[serde(default)]
    pub expect: Vec<String>,
    #[serde(default)]
    pub require: Requirements,
}

impl LeanTask {
    /// Whether the region is the tactic proof of the last line of `given`.
    pub fn is_proof(&self) -> bool {
        proves(&self.given)
    }

    /// The theorem whose proof the region is, when `given` ends with a named one.
    pub fn proof_theorem(&self) -> Option<&str> {
        proved_theorem(&self.given)
    }

    /// Longest region QED takes for this task, in bytes ([`max_region`]).
    pub fn max_region(&self) -> usize {
        max_region(&self.require)
    }
}

/// Longest region QED takes for a task with requirements `require`, in bytes: a whole project
/// for a plan or a task that asks for theorems, else a proof.
pub fn max_region(require: &Requirements) -> usize {
    if require.plan_of.is_some() || require.min_theorems > 0 {
        MAX_FILE
    } else {
        MAX_PROOF
    }
}

/// Why the site takes no check of a region, before QED checks anything.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "code", rename_all = "snake_case")]
pub enum Refused {
    /// The region is empty, longer than `max` bytes, or holds a NUL byte.
    BadProof { max: usize },
    /// The task asks for an error and takes only deletions from its starter ([`only_deletes`]);
    /// this line is new.
    NotADeletion { line: String },
}

/// Why the site refuses `region` for `task`, the region QED would check ([`sent_region`]), when
/// it does. The site answers with these when a learner submits; the check in the browser shows
/// them before Lean runs.
pub fn refused(task: &LeanTask, region: &str) -> Option<Refused> {
    let max = task.max_region();
    if region.trim().is_empty() || region.len() > max || region.contains('\0') {
        return Some(Refused::BadProof { max });
    }
    // The error must come from the starter's code, never from text the learner wrote that prints
    // it.
    if task.require.error.is_some()
        && let Err(line) = only_deletes(&task.starter, region)
    {
        return Some(Refused::NotADeletion { line });
    }
    None
}

/// Whether a Lean task whose fixed Lean before the region is `given` takes a tactic proof: `given`
/// ends with `:= by`.
pub fn proves(given: &str) -> bool {
    given.trim_end().ends_with(":= by")
}

/// The theorem a Lean task's region proves, when its `given` ends with a named one. Its statement
/// may run over several lines: the theorem is the last declaration at the margin.
pub fn proved_theorem(given: &str) -> Option<&str> {
    if !proves(given) {
        return None;
    }
    let last = given
        .trim_end()
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty() && !l.starts_with(' ') && !l.starts_with('\t'))?;
    let rest = last.strip_prefix("theorem ")?;
    rest.split(|c: char| c.is_whitespace() || c == ':')
        .next()
        .filter(|n| !n.is_empty())
}

/// `text` with every `example` at a line start named `theorem qed_example_{k}`, counting from
/// `k`, and the next free number. QED records named declarations only, and the course's text
/// keeps the video's `example`.
pub fn name_examples(text: &str, mut k: usize) -> (String, usize) {
    let lines: Vec<String> = text
        .split('\n')
        .map(|l| match l.strip_prefix("example") {
            Some(rest)
                if rest
                    .chars()
                    .next()
                    .is_none_or(|c| c.is_whitespace() || "({[:⦃".contains(c)) =>
            {
                let named = format!("theorem qed_example_{k}{rest}");
                k += 1;
                named
            }
            _ => l.to_string(),
        })
        .collect();
    (lines.join("\n"), k)
}

/// The Lean file QED checks for a learner's `region` of `task`: the header comment, the
/// preamble, `given`, for an equivalence `def qed_statement : Prop := ({statement})`, the
/// region, `after`, and for an equivalence
/// `theorem qed_same : qed_statement ↔ type_of% @{theorem} := by {tactic}`.
/// Examples at a line start are named `theorem qed_example_{k}`: those of the fixed parts
/// first, so a region can never change the name of a fixed one.
///
/// Everything after the region is text the learner can reach: notation, macros, an open
/// `namespace`, `#exit` or `end` in the region change what Lean makes of `after` and of
/// `qed_same`, or keep them from being elaborated at all. The position of a fixed
/// declaration in this file therefore proves nothing. Judging must hold to these rules:
///
/// - Every `expect` name must exist in the learner's verification under exactly that name,
///   with the exported type the same name has in the task's reference file (`qed-web`,
///   `Course::reference`). A missing name leaves the task unsolved, never solved. The reference
///   is built from the fixed parts and the course's own region, so a region whose notation
///   changes a fixed theorem's type gives a mismatch.
/// - For an equivalence, `qed_same` must exist under exactly that name, be verified, and
///   have an exported type that is structurally `Iff qed_statement T`, where `qed_statement`
///   is the constant declared before the region and `T` the exported type of
///   `equivalent.theorem`. The course's proposition sits in `qed_statement`, before the
///   region, so no learner text can change it. Its proof may come from anywhere: the kernel
///   checks it, and only its type matters.
pub fn file(task: &LeanTask, region: &str) -> String {
    let (given, k) = checked_given(task);
    let (after, k) = name_examples(&task.after, k);
    let (region, _) = name_examples(&region_text(task, region), k);
    let mut s = compose(task, &given, &region, &after);
    if let Some(eq) = &task.require.equivalent {
        s.push_str(&format!(
            "\ntheorem qed_same : qed_statement ↔ type_of% @{} := by {}\n",
            eq.theorem.trim(),
            eq.tactic.trim()
        ));
    }
    s
}

/// The file from its header ([`header`] with `given`), the region and `after`.
pub fn compose(task: &LeanTask, given: &str, region: &str, after: &str) -> String {
    let mut s = header(task, given);
    s.push_str(region);
    s.push('\n');
    if !after.trim().is_empty() {
        s.push('\n');
        s.push_str(after.trim_end());
        s.push('\n');
    }
    s
}

/// The file's lines up to the region: where the learner's text starts is one line after.
pub fn header(task: &LeanTask, given: &str) -> String {
    let mut s = format!(
        "-- {}, episode {}, task {}\n",
        task.course, task.episode, task.n
    );
    if !task.preamble.trim().is_empty() {
        s.push_str(task.preamble.trim_end());
        s.push('\n');
    }
    s.push('\n');
    if !given.trim().is_empty() {
        s.push_str(given.trim_end());
        s.push('\n');
    }
    s
}

/// The line of [`file`] where the learner's region starts, counted from 1.
pub fn region_line(task: &LeanTask) -> i32 {
    header(task, &checked_given(task).0).lines().count() as i32 + 1
}

/// The lines of [`file`] that hold the learner's `region`, end exclusive, and the SHA-256 of the
/// region as the file has it.
pub fn region(task: &LeanTask, region: &str) -> (Range<i32>, String) {
    let text = region_text(task, region);
    let start = region_line(task);
    let lines = text.lines().count().max(1) as i32;
    (
        start..start + lines,
        hex::encode(Sha256::digest(text.as_bytes())),
    )
}

/// `given` as the checked file has it, and the next free example number: examples named, then
/// the course's proposition of an equivalence, where no learner text can reach it.
pub fn checked_given(task: &LeanTask) -> (String, usize) {
    let (mut given, k) = name_examples(&task.given, 1);
    if let Some(eq) = &task.require.equivalent {
        if !given.trim().is_empty() {
            given = format!("{}\n\n", given.trim_end());
        }
        // Parenthesised, so a statement with a binder cannot swallow what follows; continuation
        // lines indented, so Lean does not read them as new commands.
        let statement = eq.statement.trim().lines().collect::<Vec<_>>().join("\n  ");
        given.push_str(&format!("def qed_statement : Prop := ({statement})"));
    }
    (given, k)
}

/// A learner's region as it goes into the file: a proof as [`proof_body`] places it, any other
/// region with Windows line ends and the blank lines around it removed.
pub fn region_text(task: &LeanTask, region: &str) -> String {
    if task.is_proof() {
        return proof_body(task, region);
    }
    region
        .replace("\r\n", "\n")
        .trim_end()
        .trim_start_matches('\n')
        .to_string()
}

/// Whether `region` only deletes lines of `starter`: its lines, blank ones aside, are lines of
/// the starter in the same order (trailing whitespace ignored). An expected-error task takes
/// only this, so the error comes from the starter's own code and not from text that prints it.
/// The error names the first line that is new.
pub fn only_deletes(starter: &str, region: &str) -> Result<(), String> {
    let mut left = starter.lines().map(str::trim_end);
    for line in region.replace("\r\n", "\n").lines().map(str::trim_end) {
        if line.trim().is_empty() {
            continue;
        }
        if !left.any(|s| s == line) {
            return Err(line.trim().to_string());
        }
    }
    Ok(())
}

/// A learner's proof as it goes under the statement: without a copy of the statement pasted
/// above it, and indented when it starts at the margin, where Lean would read a new command.
pub fn proof_body(task: &LeanTask, proof: &str) -> String {
    let proof = proof.replace("\r\n", "\n");
    let mut text = proof.trim_end().to_string();
    // Someone who pasted the whole theorem: keep what follows its `:= by`.
    if let Some(name) = task.proof_theorem()
        && text.trim_start().starts_with(&format!("theorem {name}"))
        && let Some(i) = text.find(":= by")
    {
        text = text[i + ":= by".len()..].to_string();
    }
    let text = text.trim_start_matches('\n').trim_end();
    let lines: Vec<&str> = text.lines().collect();
    let at_margin = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .any(|l| !l.starts_with(' ') && !l.starts_with('\t'));
    if at_margin {
        lines
            .iter()
            .map(|l| {
                if l.trim().is_empty() {
                    String::new()
                } else {
                    format!("  {l}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    } else {
        text.to_string()
    }
}

/// The proof of `task` inside a whole file, such as one copied from the playground: the lines
/// after the theorem's `:= by` up to the next declaration at the margin.
pub fn proof_in_file(task: &LeanTask, file: &str) -> Option<String> {
    let file = file.replace("\r\n", "\n");
    let head = format!("theorem {} ", task.proof_theorem()?);
    let start = file
        .match_indices(&head)
        .map(|(i, _)| i)
        .find(|&i| i == 0 || file.as_bytes()[i - 1] == b'\n')?;
    let after = &file[start..];
    let by = after.find(":= by")?;
    let body = &after[by + ":= by".len()..];
    let mut out = Vec::new();
    for (i, line) in body.split('\n').enumerate() {
        if i > 0 && !line.is_empty() && !line.starts_with(' ') && !line.starts_with('\t') {
            break;
        }
        out.push(line);
    }
    let text = out.join("\n");
    let text = text.trim_matches('\n');
    (!text.trim().is_empty()).then(|| text.to_string())
}

/// The region QED checks for what a learner sent: the proof out of a whole file when they pasted
/// one that holds the task's theorem ([`proof_in_file`]), else what they sent.
pub fn sent_region(task: &LeanTask, sent: &str) -> String {
    task.proof_theorem()
        .filter(|name| sent.contains(&format!("theorem {name} ")))
        .and_then(|_| proof_in_file(task, sent))
        .unwrap_or_else(|| sent.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::learn_rules::Equivalent;

    fn task(given: &str, starter: &str, after: &str) -> LeanTask {
        LeanTask {
            course: "T".into(),
            episode: "1.1".into(),
            n: 1,
            given: given.into(),
            starter: starter.into(),
            after: after.into(),
            ..LeanTask::default()
        }
    }

    #[test]
    fn the_region_sits_between_the_fixed_parts() {
        let mut t = task(
            "def double (n : Nat) : Nat :=",
            "  sorry",
            "theorem double_two : double 2 = 4 := by\n  rfl",
        );
        t.preamble = "import Std".into();
        t.expect = vec!["double_two".into()];
        let f = file(&t, "  2 * n");
        assert_eq!(
            f,
            "-- T, episode 1.1, task 1\nimport Std\n\ndef double (n : Nat) : Nat :=\n  2 * n\n\n\
             theorem double_two : double 2 = 4 := by\n  rfl\n"
        );
        let line = region_line(&t) as usize;
        assert_eq!(f.lines().nth(line - 1), Some("  2 * n"));
        // The learner's lines end where `after` begins.
        let two = file(&t, "  let m := n\n  2 * m\n\n");
        let (lines, sha) = region(&t, "  let m := n\n  2 * m\n\n");
        assert_eq!(lines, line as i32..line as i32 + 2);
        let mine: Vec<&str> = two.lines().skip(line - 1).take(lines.len()).collect();
        assert_eq!(mine, ["  let m := n", "  2 * m"]);
        assert_eq!(sha, region(&t, "  let m := n\r\n  2 * m").1);
        assert_eq!(sha.len(), 64);
    }

    #[test]
    fn a_proof_goes_under_the_statement_and_a_pasted_file_gives_its_proof() {
        let t = task("theorem t (n : Nat) :\n    n + 0 = n := by", "  sorry", "");
        assert!(t.is_proof());
        assert_eq!(t.proof_theorem(), Some("t"));
        let f = file(&t, "induction n with\n| zero => rfl\n| succ k ih => omega");
        assert!(f.ends_with(
            "theorem t (n : Nat) :\n    n + 0 = n := by\n  induction n with\n  | zero => rfl\n  \
             | succ k ih => omega\n"
        ));
        let line = region_line(&t) as usize;
        assert_eq!(f.lines().nth(line - 1), Some("  induction n with"));
        // The whole theorem pasted: the statement is not repeated.
        assert_eq!(proof_body(&t, &format!("{}\n  omega", t.given)), "  omega");
        assert_eq!(proof_body(&t, "  simp\n    omega\n"), "  simp\n    omega");
        // A whole file pasted, as the site takes it.
        let pasted = "import Std\n\ntheorem t (n : Nat) : n + 0 = n := by\n  simp\n\ntheorem u : True := trivial\n";
        assert_eq!(sent_region(&t, pasted), "  simp");
        assert_eq!(sent_region(&t, "  simp"), "  simp");
        // Not a proof: kept as written, without the blank lines around it.
        let free = task("", "def x := 1", "");
        assert!(!free.is_proof());
        assert_eq!(free.proof_theorem(), None);
        assert_eq!(region_text(&free, "\n\ndef x := 2\r\n\n"), "def x := 2");
        assert_eq!(
            file(&free, "def x := 2"),
            "-- T, episode 1.1, task 1\n\ndef x := 2\n"
        );
    }

    #[test]
    fn examples_are_named_and_the_equivalence_follows_the_learners_file() {
        let t = task("example : 2 + 2 = 4 := by", "  sorry", "");
        assert!(file(&t, "  rfl").ends_with("\ntheorem qed_example_1 : 2 + 2 = 4 := by\n  rfl\n"));
        // The learner's own examples come after the fixed ones, so a region cannot rename them.
        let t = task("", "example : True := trivial", "example : 1 = 1 := rfl");
        let f = file(&t, "example : True := trivial\nexample : 3 = 3 := rfl");
        assert!(f.contains("\ntheorem qed_example_1 : 1 = 1 := rfl\n"));
        assert!(f.contains("\ntheorem qed_example_2 : True := trivial\n"));
        assert!(f.contains("\ntheorem qed_example_3 : 3 = 3 := rfl\n"));
        assert!(!f.contains("\nexample "));
        assert_eq!(
            name_examples("examples\nexample(x)", 4),
            ("examples\ntheorem qed_example_4(x)".into(), 5)
        );

        let mut eq = task("", "theorem mine : ∀ n : Nat, n + 0 = n := by\n  sorry", "");
        eq.require.equivalent = Some(Equivalent {
            theorem: "mine".into(),
            statement: "∀ n : Nat,\nn + 0 = n".into(),
            tactic: "exact Iff.rfl".into(),
        });
        let region = "theorem mine : ∀ m : Nat, m + 0 = m := by\n  simp";
        assert_eq!(
            file(&eq, region),
            format!(
                "-- T, episode 1.1, task 1\n\ndef qed_statement : Prop := (∀ n : Nat,\n  n + 0 = n)\n\
                 {region}\n\ntheorem qed_same : qed_statement ↔ type_of% @mine := by \
                 exact Iff.rfl\n"
            )
        );
        assert_eq!(
            file(&eq, region).lines().nth(region_line(&eq) as usize - 1),
            region.lines().next()
        );
    }

    #[test]
    fn the_site_refuses_what_it_does_not_check() {
        let mut t = task("theorem t : True := by", "  sorry", "");
        assert_eq!(refused(&t, "  trivial"), None);
        for bad in ["", "  \n", "  trivial\0"] {
            assert_eq!(refused(&t, bad), Some(Refused::BadProof { max: MAX_PROOF }));
        }
        assert_eq!(
            refused(&t, &"x".repeat(MAX_PROOF + 1)),
            Some(Refused::BadProof { max: MAX_PROOF })
        );
        t.require.min_theorems = 1;
        assert_eq!(t.max_region(), MAX_FILE);
        assert_eq!(refused(&t, &"x".repeat(MAX_PROOF + 1)), None);

        let mut error = task("", "def a := 1\n#check foo\n#check bar", "");
        error.require.error = Some("unknown identifier 'foo'".into());
        assert_eq!(refused(&error, "#check foo"), None);
        assert_eq!(
            refused(&error, "#check foo\ndef a := 1"),
            Some(Refused::NotADeletion {
                line: "def a := 1".into()
            })
        );
        assert_eq!(
            serde_json::to_value(refused(&error, "#check baz").unwrap()).unwrap(),
            serde_json::json!({"code": "not_a_deletion", "line": "#check baz"})
        );
        assert!(only_deletes("def a := 1\n#check foo", "def a := 1  \r\n\n#check foo\n").is_ok());
    }

    /// The browser is sent a task as JSON. It has no field for a solution, and a task the site
    /// sends with words for the page reads all the same.
    #[test]
    fn a_task_reads_from_the_json_the_site_sends() {
        let t: LeanTask = serde_json::from_str(
            r#"{"course": "T", "episode": "1.1", "n": 2, "given": "theorem t : True := by",
                "expect": ["t"], "require": {"clean": true}, "title": "words for the page"}"#,
        )
        .unwrap();
        assert_eq!(t.n, 2);
        assert!(t.require.clean && t.is_proof());
        let back = serde_json::to_value(&t).unwrap();
        assert!(back.get("solution").is_none());
        assert_eq!(serde_json::from_value::<LeanTask>(back).unwrap(), t);
    }
}
