//! The course on `/learn`: its modules, episodes, tasks and quizzes, read from
//! `web/courses/lean-4-from-scratch.json` when the binary is built.
//!
//! The file is the contract with the video pipeline (docs/learn.md). An episode's video is out once
//! it has a YouTube ID; its page is open as soon as it has a video or tasks. Everyone takes the
//! core modules and the final project, which earn the certificate; optional modules earn badges
//! of their own.
//!
//! A task is one of four kinds ([`TaskKind`]). Most are Lean tasks: the learner edits one region
//! of a Lean file, between fixed Lean before it (`given`) and after it (`after`), and QED checks
//! the file [`Course::file`] writes as a private native revision against the task's
//! [`Requirements`]. The others are questions, a trace of a registry entry, and a pull request.

use std::collections::BTreeMap;
use std::ops::Range;

use qed_core::learn_rules::Requirements;
use serde::{Deserialize, Serialize};

/// The course definition QED serves.
const BUILTIN: &str = include_str!("../../../web/courses/lean-4-from-scratch.json");

/// Longest region a learner can send, in bytes.
pub const MAX_PROOF: usize = 16 * 1024;
/// Longest region of a project task, which holds a whole development, in bytes.
pub const MAX_FILE: usize = 64 * 1024;

/// The environments a task may need beyond Lean's own library.
const NEEDS: &[&str] = &["mathlib"];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Course {
    pub slug: String,
    pub title: String,
    pub season: String,
    /// The Lean release every task is checked with, such as `leanprover/lean4:v4.36.0`.
    pub toolchain: String,
    pub summary: String,
    pub certificate: CertificateRule,
    pub modules: Vec<Module>,
    pub episodes: Vec<Episode>,
    /// Each task's ID to the SHA-256 of the toolchain and everything that decides its outcome
    /// ([`task_hash`]): a solution counts for that version only, so a task changed later is
    /// solved again.
    #[serde(skip)]
    statements: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CertificateRule {
    /// Whether QED issues certificates and badges yet. They open once every episode they need
    /// has its tasks and every module its quiz.
    pub open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    /// Everyone takes it; it counts toward the certificate.
    Core,
    /// The final project; it counts toward the certificate.
    Project,
    /// Taken by choice, with a badge of its own.
    Optional,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Module {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    /// The questions that close the module.
    #[serde(default)]
    pub quiz: Vec<Question>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Question {
    pub prompt: String,
    /// Lean shown with the question, if any.
    #[serde(default)]
    pub code: String,
    pub options: Vec<String>,
    /// The index of the right option.
    pub answer: usize,
    /// Shown once answered.
    pub explanation: String,
    /// Why each option is right or wrong, in the order of `options`; shown with a right answer.
    /// Words only: they decide nothing, so a task without them keeps its hash.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub explanations: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Episode {
    /// `0.1`, `M.4`: the number the video shows.
    pub code: String,
    pub module: String,
    pub title: String,
    /// What a learner can do after it, as a phrase starting with a verb.
    pub outcome: String,
    /// The assignment in a few words, as the course plan lists it.
    pub assignment: String,
    /// Stars of the hardest task: one to three.
    pub stars: u8,
    /// Length of the video, once it exists.
    pub minutes: Option<u32>,
    /// The YouTube video ID. An episode without one shows a placeholder.
    pub youtube: Option<String>,
    /// The day the video went out, `YYYY-MM-DD`.
    pub published: Option<String>,
    /// `(m:ss, name)` pairs.
    #[serde(default)]
    pub chapters: Vec<(String, String)>,
    #[serde(default)]
    pub tasks: Vec<Task>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    /// The learner edits a region of a Lean file; QED checks the file.
    #[default]
    Lean,
    /// Multiple-choice questions, answered on the page.
    Questions,
    /// The learner's findings about a QED entry, compared with QED's own record.
    Registry,
    /// A pull request the learner opened or reviewed, looked up on GitHub.
    PullRequest,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// One to three: about 5 minutes, about 15, 30 or more.
    pub stars: u8,
    pub title: String,
    /// One to three hints, from a direction to the answer; the page opens them in order.
    pub hints: Vec<String>,
    /// The moment of the video that shows the task's method, `m:ss`.
    #[serde(default)]
    pub at: Option<String>,
    #[serde(default)]
    pub kind: TaskKind,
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
    /// An environment the file needs beyond Lean's own library: `mathlib`.
    #[serde(default)]
    pub needs: Option<String>,
    #[serde(default)]
    pub questions: Vec<Question>,
    #[serde(default)]
    pub registry: RegistryAsk,
    #[serde(default)]
    pub pull_request: PullRequestAsk,
    /// A question in words, shown with the video's answer folded under it. Never graded.
    #[serde(default)]
    pub prompt: Option<Prompt>,
    /// The region as the video's solution writes it. Never shown on the page. A task whose
    /// region is not a proof builds its reference file from it, so that `after` can test what
    /// the region defines; the course's own check runs it through Lean as a
    /// learner's answer.
    #[serde(default)]
    pub solution: String,
}

/// What a registry trace asks the learner to read off a QED entry.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryAsk {
    pub fields: Vec<RegistryField>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RegistryField {
    Axioms,
    Status,
    Kernels,
}

/// The pull request a task asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestAsk {
    /// `owner/name` on GitHub, such as `leanprover-community/mathlib4`.
    pub repository: String,
    /// What the learner may have done: `opened`, `reviewed`.
    pub roles: Vec<String>,
}

/// The pull-request roles a task may accept.
const ROLES: &[&str] = &["opened", "reviewed"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prompt {
    pub ask: String,
    pub answer: String,
}

impl Episode {
    /// Tasks that count toward a part: all but those QED cannot check yet.
    pub fn counted_tasks(&self) -> usize {
        self.tasks.iter().filter(|t| t.counts()).count()
    }
}

impl Task {
    pub fn minutes(&self) -> &'static str {
        stars_minutes(self.stars)
    }

    /// Whether the region is the tactic proof of the last line of `given`.
    pub fn is_proof(&self) -> bool {
        self.kind == TaskKind::Lean && self.given.trim_end().ends_with(":= by")
    }

    /// The theorem whose proof the region is, when `given` ends with a named one. Its statement
    /// may run over several lines: the theorem is the last declaration at the margin.
    pub fn proof_theorem(&self) -> Option<&str> {
        if !self.is_proof() {
            return None;
        }
        let last = self
            .given
            .trim_end()
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with(' ') && !l.starts_with('\t'))?;
        let rest = last.strip_prefix("theorem ")?;
        rest.split(|c: char| c.is_whitespace() || c == ':')
            .next()
            .filter(|n| !n.is_empty())
    }

    /// Longest region QED takes for this task, in bytes.
    pub fn max_region(&self) -> usize {
        if self.require.plan_of.is_some() || self.require.min_theorems > 0 {
            MAX_FILE
        } else {
            MAX_PROOF
        }
    }

    /// Whether the task counts toward a part. One that needs an environment QED lacks waits.
    pub fn counts(&self) -> bool {
        self.needs.is_none()
    }

    /// The region of the task's reference file: `sorry` under a proof, whose starter may be a
    /// broken proof to repair and whose type does not depend on it; otherwise the video's
    /// solution, so that the tests in `after` hold of what it defines, or the starter when the
    /// task has none.
    pub fn reference_region(&self) -> &str {
        if self.is_proof() {
            "  sorry"
        } else if !self.solution.trim().is_empty() {
            &self.solution
        } else {
            &self.starter
        }
    }
}

/// The SHA-256 a solution of `t` is stored with: the toolchain and every field that decides the
/// outcome, but not the words around it (title, hints, prompt, the moment of the video).
fn task_hash(toolchain: &str, t: &Task) -> String {
    // A plain proof task keeps the hash tasks had before they had kinds and requirements, so
    // the learners who solved one stay solved. Every other field is at its default there, and
    // the expected theorem is the one `given` declares, so this text decides the outcome.
    let plain = t.is_proof()
        && t.after.trim().is_empty()
        && t.require.is_empty()
        && t.needs.is_none()
        && t.proof_theorem().is_some_and(|n| t.expect == [n]);
    if plain {
        let text = format!("{toolchain}\n{}\n{}", t.preamble.trim(), t.given.trim());
        return crate::util::sha256_hex(text.as_bytes());
    }
    #[derive(Serialize)]
    struct Decides<'a> {
        kind: TaskKind,
        preamble: &'a str,
        given: &'a str,
        starter: &'a str,
        after: &'a str,
        expect: &'a [String],
        require: &'a Requirements,
        needs: &'a Option<String>,
        questions: &'a [Question],
        registry: &'a RegistryAsk,
        pull_request: &'a PullRequestAsk,
        /// The reference file's region: the expected types and hashes come from it. Without
        /// expected names there is no reference, and its text decides nothing.
        reference: &'a str,
    }
    let decides = Decides {
        kind: t.kind,
        preamble: t.preamble.trim(),
        given: t.given.trim(),
        starter: &t.starter,
        after: t.after.trim(),
        expect: &t.expect,
        require: &t.require,
        needs: &t.needs,
        questions: &t.questions,
        registry: &t.registry,
        pull_request: &t.pull_request,
        reference: if t.expect.is_empty() {
            ""
        } else {
            t.reference_region()
        },
    };
    // Serialising plain structs and vectors cannot fail; the fallback still hashes the task.
    let json = serde_json::to_string(&decides).unwrap_or_else(|e| e.to_string());
    crate::util::sha256_hex(format!("{toolchain}\n{json}").as_bytes())
}

/// The names Lean declares at a line start of `text`.
fn declared(text: &str) -> impl Iterator<Item = &str> {
    const KEYWORDS: &[&str] = &[
        "theorem ",
        "lemma ",
        "def ",
        "abbrev ",
        "instance ",
        "structure ",
        "inductive ",
    ];
    text.lines().filter_map(|l| {
        let rest = KEYWORDS.iter().find_map(|k| l.strip_prefix(k))?;
        rest.split(|c: char| c.is_whitespace() || "({[:".contains(c))
            .next()
            .filter(|n| !n.is_empty())
    })
}

/// `text` with every `example` at a line start named `theorem qed_example_{k}`, counting from
/// `k`, and the next free number. QED records named declarations only, and the course's text
/// keeps the video's `example`.
fn name_examples(text: &str, mut k: usize) -> (String, usize) {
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

/// Whether `t` is a moment of a video as the course writes it: `m:ss` or `h:mm:ss`.
fn is_moment(t: &str) -> bool {
    let parts: Vec<&str> = t.split(':').collect();
    (2..=3).contains(&parts.len())
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts[1..].iter().all(|p| p.len() == 2 && p < &"60")
}

/// Seconds from the start of a video to the moment `m:ss` or `h:mm:ss`.
pub fn seconds(t: &str) -> u32 {
    t.split(':').fold(0u32, |acc, p| {
        acc.saturating_mul(60)
            .saturating_add(p.trim().parse::<u32>().unwrap_or(0))
    })
}

pub fn stars_minutes(stars: u8) -> &'static str {
    match stars {
        1 => "about 5 minutes",
        2 => "about 15 minutes",
        _ => "30 minutes or more",
    }
}

/// What a learner can earn: the certificate, or the badge of an optional module.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part {
    /// `course` for the certificate, else the optional module's ID.
    pub id: String,
    pub name: String,
    /// Task IDs that must be solved.
    pub tasks: Vec<String>,
    /// Modules whose quiz must be passed.
    pub quizzes: Vec<String>,
}

/// What is wrong with a course definition.
#[derive(Debug, thiserror::Error)]
#[error("course definition: {0}")]
pub struct Invalid(pub String);

impl Course {
    /// The course built into this binary.
    ///
    /// # Panics
    /// When the built-in file is not a valid course; a test checks that it is.
    pub fn builtin() -> Course {
        Course::parse(BUILTIN).expect("web/courses/lean-4-from-scratch.json is a valid course")
    }

    /// The course the site serves: the built-in one. A debug build takes the file named by
    /// `QED_DEV_COURSE` instead, so that the browser checks can show every task shape
    /// (`crates/qed-web/tests/fixtures/course-shapes.json`) without adding them to the course.
    ///
    /// # Panics
    /// At start-up, when that file does not read or is not a valid course.
    pub fn for_site() -> Course {
        #[cfg(debug_assertions)]
        if let Some(path) = std::env::var_os("QED_DEV_COURSE") {
            let json =
                std::fs::read_to_string(&path).expect("QED_DEV_COURSE names a readable file");
            return Course::parse(&json).expect("QED_DEV_COURSE names a valid course");
        }
        Course::builtin()
    }

    pub fn parse(json: &str) -> Result<Course, Invalid> {
        let mut c: Course = serde_json::from_str(json).map_err(|e| Invalid(e.to_string()))?;
        c.validate()?;
        if let Some((e, t)) = c.final_submission() {
            c.episodes[e].tasks[t].require.own_project = true;
        }
        for e in &c.episodes {
            for (i, t) in e.tasks.iter().enumerate() {
                // The toolchain is part of the task: a new Lean release asks for new solutions.
                c.statements
                    .insert(format!("{}.{}", e.code, i + 1), task_hash(&c.toolchain, t));
            }
        }
        Ok(c)
    }

    /// The task whose solve completes the final project, as indices of its episode and of the
    /// task in it: on the last episode of the path, when that is the project's, the last Lean
    /// task built on a plan (`plan_of`). Another learner's project does not count there
    /// ([`Requirements::own_project`]).
    fn final_submission(&self) -> Option<(usize, usize)> {
        let e = self
            .episodes
            .iter()
            .rposition(|e| self.kind_of(e) != Kind::Optional)?;
        if self.kind_of(&self.episodes[e]) != Kind::Project {
            return None;
        }
        let t = self.episodes[e]
            .tasks
            .iter()
            .rposition(|t| t.kind == TaskKind::Lean && t.require.plan_of.is_some())?;
        Some((e, t))
    }

    /// The final submission's task ID and the ID of the plan it is built on, for the project a
    /// certificate shows.
    pub fn final_project(&self) -> Option<(String, String)> {
        let (e, t) = self.final_submission()?;
        let e = &self.episodes[e];
        let plan = e.tasks[t].require.plan_of.clone()?;
        Some((format!("{}.{}", e.code, t + 1), plan))
    }

    /// Each task's ID to the SHA-256 of what decides its outcome.
    pub fn statements(&self) -> &BTreeMap<String, String> {
        &self.statements
    }

    fn validate(&self) -> Result<(), Invalid> {
        let bad = |m: String| Err(Invalid(m));
        if qed_source::validate_toolchain(&self.toolchain).is_err() {
            return bad(format!("{} is not a Lean release", self.toolchain));
        }
        let mut seen = std::collections::HashSet::new();
        for m in &self.modules {
            if !seen.insert(m.id.as_str()) {
                return bad(format!("module {} appears twice", m.id));
            }
            for (i, q) in m.quiz.iter().enumerate() {
                if q.options.len() < 2 || q.answer >= q.options.len() {
                    return bad(format!(
                        "module {} question {} has no right option",
                        m.id,
                        i + 1
                    ));
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        for e in &self.episodes {
            if !seen.insert(e.code.as_str()) {
                return bad(format!("episode {} appears twice", e.code));
            }
            if self.module(&e.module).is_none() {
                return bad(format!("episode {} names module {}", e.code, e.module));
            }
            if !e.code.starts_with(&format!("{}.", e.module)) {
                return bad(format!("episode {} is not numbered in its module", e.code));
            }
            if !(1..=3).contains(&e.stars) {
                return bad(format!("episode {} needs one to three stars", e.code));
            }
            if let Some(id) = &e.youtube
                && (id.len() != 11
                    || !id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
            {
                return bad(format!("episode {} has a malformed YouTube ID", e.code));
            }
            if let Some(d) = &e.published
                && chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err()
            {
                return bad(format!("episode {} has a malformed date", e.code));
            }
            let mut names = std::collections::HashSet::new();
            for (i, t) in e.tasks.iter().enumerate() {
                let at = format!("task {}.{}", e.code, i + 1);
                if !(1..=3).contains(&t.stars) {
                    return bad(format!("{at} needs one to three stars"));
                }
                if t.title.trim().is_empty() {
                    return bad(format!("{at}: give a title"));
                }
                if !(1..=3).contains(&t.hints.len()) || t.hints.iter().any(|h| h.trim().is_empty())
                {
                    return bad(format!("{at}: give one to three hints"));
                }
                if let Some(m) = &t.at
                    && !is_moment(m)
                {
                    return bad(format!("{at}: the moment of the video is m:ss, not {m}"));
                }
                if let Some(p) = &t.prompt
                    && (p.ask.trim().is_empty() || p.answer.trim().is_empty())
                {
                    return bad(format!("{at}: a prompt needs a question and its answer"));
                }
                if let Some(n) = &t.needs
                    && !NEEDS.contains(&n.as_str())
                {
                    return bad(format!("{at} needs {n}, which QED does not know"));
                }
                self.validate_task(&at, t, &mut names)?;
            }
        }
        Ok(())
    }

    /// What one task needs for its kind and for each requirement it states. `names` holds the
    /// expected names of the episode's earlier tasks: the assignment file declares them all.
    fn validate_task<'a>(
        &self,
        at: &str,
        t: &'a Task,
        names: &mut std::collections::HashSet<&'a str>,
    ) -> Result<(), Invalid> {
        let bad = |m: String| Err(Invalid(m));
        if t.require.own_project {
            return bad(format!(
                "{at}: QED sets own_project on the final submission; a course file cannot"
            ));
        }
        let lean_parts = !t.given.is_empty()
            || !t.starter.is_empty()
            || !t.after.is_empty()
            || !t.expect.is_empty()
            || !t.require.is_empty();
        if t.kind != TaskKind::Lean && lean_parts {
            return bad(format!("{at}: only a Lean task has Lean to check"));
        }
        if t.kind != TaskKind::Questions && !t.questions.is_empty() {
            return bad(format!("{at}: only a questions task has questions"));
        }
        if t.kind != TaskKind::Registry && t.registry != RegistryAsk::default() {
            return bad(format!("{at}: only a registry task reads an entry"));
        }
        if t.kind != TaskKind::PullRequest && t.pull_request != PullRequestAsk::default() {
            return bad(format!(
                "{at}: only a pull-request task names a pull request"
            ));
        }
        match t.kind {
            TaskKind::Lean => {}
            TaskKind::Questions => {
                if t.questions.is_empty() {
                    return bad(format!("{at}: ask at least one question"));
                }
                for (k, q) in t.questions.iter().enumerate() {
                    if q.options.len() < 2 || q.answer >= q.options.len() {
                        return bad(format!("{at}: question {} has no right option", k + 1));
                    }
                    if !q.explanations.is_empty() && q.explanations.len() != q.options.len() {
                        return bad(format!(
                            "{at}: question {} explains some options but not all",
                            k + 1
                        ));
                    }
                }
                return Ok(());
            }
            TaskKind::Registry => {
                if t.registry.fields.is_empty() {
                    return bad(format!("{at}: name what the trace reads off the entry"));
                }
                return Ok(());
            }
            TaskKind::PullRequest => {
                let p = &t.pull_request;
                if p.repository.split('/').filter(|s| !s.is_empty()).count() != 2
                    || p.roles.is_empty()
                    || p.roles.iter().any(|r| !ROLES.contains(&r.as_str()))
                {
                    return bad(format!(
                        "{at}: name the repository as owner/name and the roles: opened, reviewed"
                    ));
                }
                return Ok(());
            }
        }
        if t.given.trim().is_empty() && t.starter.trim().is_empty() && t.after.trim().is_empty() {
            return bad(format!("{at}: a Lean task needs Lean"));
        }
        // Without expected names or a requirement that asks for something, any verified file
        // would count.
        if t.expect.is_empty() && !t.require.judges_alone() {
            return bad(format!(
                "{at}: a Lean task needs expected names, an error, an equivalence, a plan or \
                 min_theorems"
            ));
        }
        if t.starter.len() > t.max_region() {
            return bad(format!(
                "{at}: the starter is longer than a learner may send"
            ));
        }
        // The names the fixed parts declare, as the checked file names them.
        let (given, k) = name_examples(&t.given, 1);
        let (after, k) = name_examples(&t.after, k);
        let fixed: Vec<&str> = declared(&given).chain(declared(&after)).collect();
        // An example of a region that is not a proof, numbered after the fixed ones, when the
        // video's solution declares it: the reference is built from the solution, so its type
        // is fixed there, and the learner cannot change it (`2 + 2 = 4`, not `1 = 1`).
        // The starter must declare it at the same place, or the learner would start from a
        // file whose example has another number than the reference's.
        let (solved, _) = name_examples(&t.solution, k);
        let (started, _) = name_examples(&t.starter, k);
        let region: Vec<&str> = if t.is_proof() {
            Vec::new()
        } else {
            declared(&solved)
                .filter(|n| n.starts_with("qed_example_"))
                .filter(|n| declared(&started).any(|s| s == *n))
                .collect()
        };
        for x in &t.expect {
            if !fixed.contains(&x.as_str()) && !region.contains(&x.as_str()) {
                return bad(format!(
                    "{at}: {x} must be declared at a line start of the fixed Lean, or be an \
                     example of both the solution and the starter"
                ));
            }
            // The assignment file declares every task's names, so two tasks may not share one.
            // An example stays an example there and declares no name.
            if !x.starts_with("qed_example_") && !names.insert(x.as_str()) {
                return bad(format!("{at}: {x} is declared twice in the episode"));
            }
        }
        let r = &t.require;
        // Constants that vary are declared by the task's Lean, and compared only through
        // expected names.
        if !r.varies.is_empty() {
            let (starter, _) = name_examples(&t.starter, k);
            let declares: Vec<&str> = fixed.iter().copied().chain(declared(&starter)).collect();
            if t.expect.is_empty() {
                return bad(format!("{at}: varies needs expected names"));
            }
            if let Some(v) = r.varies.iter().find(|v| !declares.contains(&v.as_str())) {
                return bad(format!(
                    "{at}: {v} varies, but the task's Lean does not declare it at a line start"
                ));
            }
        }
        if let Some(eq) = &r.equivalent {
            // Sorry would let any statement be equivalent to the course's.
            if r.sorry {
                return bad(format!("{at}: an equivalence never allows sorry"));
            }
            if eq.theorem.trim().is_empty()
                || eq.statement.trim().is_empty()
                || eq.tactic.trim().is_empty()
            {
                return bad(format!(
                    "{at}: an equivalence needs a theorem, a statement and a tactic"
                ));
            }
            // The learner writes the theorem; one the course fixed would prove nothing of theirs.
            if fixed.contains(&eq.theorem.as_str())
                || ["qed_statement", "qed_same"].contains(&eq.theorem.trim())
            {
                return bad(format!("{at}: {} is the learner's to write", eq.theorem));
            }
            // `qed_statement` follows `given`; after a `:= by` it would land inside the proof.
            if t.is_proof() {
                return bad(format!(
                    "{at}: an equivalence needs a region that is not a proof"
                ));
            }
        }
        if r.error.is_some() != r.max_declarations.is_some() {
            return bad(format!(
                "{at}: an expected error needs max_declarations, and only it"
            ));
        }
        if let Some(p) = &r.plan_of {
            let lean = self
                .task(p)
                .is_some_and(|(_, _, plan)| plan.kind == TaskKind::Lean && !std::ptr::eq(plan, t));
            if !lean {
                return bad(format!("{at}: the plan {p} must be another Lean task"));
            }
        }
        Ok(())
    }
    pub fn module(&self, id: &str) -> Option<&Module> {
        self.modules.iter().find(|m| m.id == id)
    }

    pub fn episode(&self, code: &str) -> Option<&Episode> {
        self.episodes.iter().find(|e| e.code == code)
    }

    /// The task with ID `{episode}.{n}`, such as `1.2.3`, with its episode and number.
    pub fn task(&self, id: &str) -> Option<(&Episode, usize, &Task)> {
        let (code, n) = id.rsplit_once('.')?;
        let n: usize = n.parse().ok()?;
        let e = self.episode(code)?;
        let t = e.tasks.get(n.checked_sub(1)?)?;
        Some((e, n, t))
    }

    pub fn episodes_of<'a>(&'a self, module: &'a str) -> impl Iterator<Item = &'a Episode> + 'a {
        self.episodes.iter().filter(move |e| e.module == module)
    }

    pub fn kind_of(&self, e: &Episode) -> Kind {
        self.module(&e.module).map(|m| m.kind).unwrap_or(Kind::Core)
    }

    /// The episodes everyone takes, in order: the core modules, then the final project.
    pub fn path(&self) -> impl Iterator<Item = &Episode> {
        self.episodes
            .iter()
            .filter(|e| self.kind_of(e) != Kind::Optional)
    }

    /// The next episode: along the path, or inside an optional module.
    pub fn next(&self, code: &str) -> Option<&Episode> {
        let e = self.episode(code)?;
        let list: Vec<&Episode> = match self.kind_of(e) {
            Kind::Optional => self.episodes_of(&e.module).collect(),
            _ => self.path().collect(),
        };
        let i = list.iter().position(|p| p.code == code)?;
        list.get(i + 1).copied()
    }

    pub fn previous(&self, code: &str) -> Option<&Episode> {
        let e = self.episode(code)?;
        let list: Vec<&Episode> = match self.kind_of(e) {
            Kind::Optional => self.episodes_of(&e.module).collect(),
            _ => self.path().collect(),
        };
        let i = list.iter().position(|p| p.code == code)?;
        i.checked_sub(1).and_then(|i| list.get(i).copied())
    }

    /// What a learner can earn, the certificate first.
    pub fn parts(&self) -> Vec<Part> {
        let tasks_of = |pred: &dyn Fn(&Episode) -> bool| -> Vec<String> {
            self.episodes
                .iter()
                .filter(|e| pred(e))
                .flat_map(|e| {
                    e.tasks
                        .iter()
                        .enumerate()
                        .filter(|(_, t)| t.counts())
                        .map(move |(i, _)| format!("{}.{}", e.code, i + 1))
                })
                .collect()
        };
        let mut parts = vec![Part {
            id: "course".into(),
            name: self.title.clone(),
            tasks: tasks_of(&|e| self.kind_of(e) != Kind::Optional),
            quizzes: self
                .modules
                .iter()
                .filter(|m| m.kind != Kind::Optional && !m.quiz.is_empty())
                .map(|m| m.id.clone())
                .collect(),
        }];
        for m in self.modules.iter().filter(|m| m.kind == Kind::Optional) {
            parts.push(Part {
                id: m.id.clone(),
                name: m.name.clone(),
                tasks: tasks_of(&|e| e.module == m.id),
                quizzes: if m.quiz.is_empty() {
                    vec![]
                } else {
                    vec![m.id.clone()]
                },
            });
        }
        parts
    }

    pub fn part(&self, id: &str) -> Option<Part> {
        self.parts().into_iter().find(|p| p.id == id)
    }

    /// The file QED checks first for a Lean task with expected names, whose declarations have
    /// the types a learner's must have: [`Task::reference_region`] in place of the region.
    pub fn reference(&self, e: &Episode, n: usize, task: &Task) -> Option<String> {
        if task.kind != TaskKind::Lean || task.expect.is_empty() {
            return None;
        }
        Some(self.file(e, n, task, task.reference_region()))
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
    ///   with the exported type the same name has in [`Course::reference`]. A missing name
    ///   leaves the task unsolved, never solved. The reference is built from the fixed parts and
    ///   the course's own region ([`Task::reference_region`]), so a region whose notation
    ///   changes a fixed theorem's type gives a mismatch.
    /// - For an equivalence, `qed_same` must exist under exactly that name, be verified, and
    ///   have an exported type that is structurally `Iff qed_statement T`, where `qed_statement`
    ///   is the constant declared before the region and `T` the exported type of
    ///   `equivalent.theorem`. The course's proposition sits in `qed_statement`, before the
    ///   region, so no learner text can change it. Its proof may come from anywhere: the kernel
    ///   checks it, and only its type matters.
    pub fn file(&self, e: &Episode, n: usize, task: &Task, region: &str) -> String {
        let (given, k) = checked_given(task);
        let (after, k) = name_examples(&task.after, k);
        let (region, _) = name_examples(&region_text(task, region), k);
        let mut s = self.compose(e, n, task, &given, &region, &after);
        if let Some(eq) = &task.require.equivalent {
            s.push_str(&format!(
                "\ntheorem qed_same : qed_statement ↔ type_of% @{} := by {}\n",
                eq.theorem.trim(),
                eq.tactic.trim()
            ));
        }
        s
    }

    /// The file as the page shows it: the video's text, without QED's names and additions.
    fn page_file(&self, e: &Episode, n: usize, task: &Task, region: &str) -> String {
        self.compose(
            e,
            n,
            task,
            &task.given,
            &region_text(task, region),
            &task.after,
        )
    }

    fn compose(
        &self,
        e: &Episode,
        n: usize,
        task: &Task,
        given: &str,
        region: &str,
        after: &str,
    ) -> String {
        let mut s = self.header(e, n, task, given);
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
    fn header(&self, e: &Episode, n: usize, task: &Task, given: &str) -> String {
        let mut s = format!("-- {}, episode {}, task {n}\n", self.title, e.code);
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

    /// The lines of the page's file before the region, for the script's playground links.
    pub fn before_region(&self, e: &Episode, n: usize, task: &Task) -> String {
        self.header(e, n, task, &task.given).trim_end().to_string()
    }

    /// The line of [`Course::file`] where the learner's region starts, counted from 1.
    pub fn region_line(&self, e: &Episode, n: usize, task: &Task) -> i32 {
        self.header(e, n, task, &checked_given(task).0)
            .lines()
            .count() as i32
            + 1
    }

    /// The lines of [`Course::file`] that hold the learner's `region`, end exclusive, and the
    /// SHA-256 of the region as the file has it.
    pub fn region(&self, e: &Episode, n: usize, task: &Task, region: &str) -> (Range<i32>, String) {
        let text = region_text(task, region);
        let start = self.region_line(e, n, task);
        let lines = text.lines().count().max(1) as i32;
        (
            start..start + lines,
            crate::util::sha256_hex(text.as_bytes()),
        )
    }

    /// The assignment file of an episode: every Lean task with its starter.
    pub fn assignment_file(&self, e: &Episode) -> String {
        let mut s = format!(
            "-- {}, episode {}: {}\n-- Prove each theorem, then paste the proofs on {}.\n",
            self.title, e.code, e.title, "qedsquare.com/learn"
        );
        let lean: Vec<&Task> = e
            .tasks
            .iter()
            .filter(|t| t.kind == TaskKind::Lean)
            .collect();
        let mut preambles = Vec::new();
        for t in &lean {
            for l in t.preamble.lines().filter(|l| !l.trim().is_empty()) {
                if !preambles.contains(&l) {
                    preambles.push(l);
                }
            }
        }
        for l in preambles {
            s.push_str(l);
            s.push('\n');
        }
        for t in &lean {
            s.push('\n');
            if !t.given.trim().is_empty() {
                s.push_str(t.given.trim_end());
                s.push('\n');
            }
            s.push_str(t.starter.trim_end_matches('\n'));
            s.push('\n');
            if !t.after.trim().is_empty() {
                s.push('\n');
                s.push_str(t.after.trim_end());
                s.push('\n');
            }
        }
        s
    }

    /// A link that opens the task in the Lean playground with `region` in place.
    pub fn playground(&self, e: &Episode, n: usize, task: &Task, region: &str) -> String {
        format!(
            "https://live.lean-lang.org/#code={}",
            crate::util::q(&self.page_file(e, n, task, region))
        )
    }
}

impl Episode {
    pub fn released(&self) -> bool {
        self.youtube.is_some()
    }

    /// Whether the episode's page has anything to do yet.
    pub fn open(&self) -> bool {
        self.released() || !self.tasks.is_empty()
    }
}

/// `given` as the checked file has it, and the next free example number: examples named, then
/// the course's proposition of an equivalence, where no learner text can reach it.
fn checked_given(task: &Task) -> (String, usize) {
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
fn region_text(task: &Task, region: &str) -> String {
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
pub fn proof_body(task: &Task, proof: &str) -> String {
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
pub fn proof_in_file(task: &Task, file: &str) -> Option<String> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_course_is_valid() {
        let c = Course::builtin();
        assert_eq!(c.slug, "lean-4-from-scratch");
        // One episode per video: 0.0 to 5.4, C.1 to C.3, and the optional modules.
        assert_eq!(c.episodes.len(), 42);
        assert_eq!(c.path().count(), 29);
        assert!(c.task("1.2.1").is_some());
        assert!(c.task("1.2.3").is_none());
        assert!(c.task("1.2.0").is_none());
        // Every Lean task carries the video's solution, which the course's own check runs.
        for e in &c.episodes {
            for (i, t) in e.tasks.iter().enumerate() {
                assert_eq!(
                    t.kind == TaskKind::Lean,
                    !t.solution.trim().is_empty(),
                    "{}.{}",
                    e.code,
                    i + 1
                );
            }
        }
        let parts = c.parts();
        assert_eq!(parts[0].id, "course");
        assert_eq!(
            parts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["course", "M", "P"]
        );
        assert!(!c.certificate.open);
    }

    #[test]
    fn the_next_episode_follows_the_path() {
        let c = Course::builtin();
        let next = |code: &str| c.next(code).map(|e| e.code.clone());
        assert_eq!(next("0.1").as_deref(), Some("0.2"));
        assert_eq!(next("4.5").as_deref(), Some("5.1"));
        assert_eq!(next("5.4").as_deref(), Some("C.1"));
        assert_eq!(next("C.3"), None);
        assert_eq!(next("M.1").as_deref(), Some("M.2"));
        assert_eq!(next("M.7"), None);
        assert_eq!(c.previous("C.1").map(|e| e.code.as_str()), Some("5.4"));
        assert_eq!(c.previous("0.1").map(|e| e.code.as_str()), Some("0.0"));
        assert!(c.previous("0.0").is_none());
    }

    #[test]
    fn a_proof_goes_under_the_statement() {
        let c = Course::builtin();
        let (e, n, t) = c.task("1.2.2").unwrap();
        let src = c.file(
            e,
            n,
            t,
            "induction n with\n| zero => rfl\n| succ k ih => omega",
        );
        assert!(src.contains(
            "theorem succ_add_ex (m n : Nat) :\n    m + 1 + n = m + n + 1 := by\n  induction n with\n  \
             | zero => rfl\n"
        ));
        // The statement runs over two lines; the theorem is still the one the region proves.
        assert_eq!(t.proof_theorem(), Some("succ_add_ex"));
        let line = c.region_line(e, n, t) as usize;
        assert_eq!(src.lines().nth(line - 1), Some("  induction n with"));
        // The whole theorem pasted: the statement is not repeated.
        let pasted = format!("{}\n  omega", t.given);
        assert_eq!(proof_body(t, &pasted), "  omega");
        // Indented already: kept as written.
        assert_eq!(proof_body(t, "  simp\n    omega\n"), "  simp\n    omega");
        assert!(
            c.playground(e, n, t, "  omega")
                .starts_with("https://live.lean-lang.org/#code=--%20")
        );
    }

    #[test]
    fn a_proof_is_found_in_a_whole_file() {
        let c = Course::builtin();
        let (e, _, t1) = c.task("1.1.4").unwrap();
        let (_, _, t3) = c.task("1.1.5").unwrap();
        let file = c.assignment_file(e).replace(
            "  sorry\n\ntheorem ex5",
            "  induction n with\n  | zero => rfl\n  | succ k ih => omega\n\ntheorem ex5",
        );
        assert_eq!(
            proof_in_file(t1, &file).as_deref(),
            Some("  induction n with\n  | zero => rfl\n  | succ k ih => omega")
        );
        assert_eq!(proof_in_file(t3, &file).as_deref(), Some("  sorry"));
        assert!(proof_in_file(t1, "theorem other : True := by trivial").is_none());
    }

    #[test]
    fn the_certificate_needs_every_quiz_on_the_path() {
        let mut c = Course::builtin();
        let quiz = Question {
            prompt: "?".into(),
            code: String::new(),
            options: vec!["a".into(), "b".into()],
            answer: 0,
            explanation: "-".into(),
            explanations: vec![],
        };
        for m in c.modules.iter_mut() {
            m.quiz.push(quiz.clone());
        }
        let parts = c.parts();
        let course = &parts[0];
        let core: Vec<&str> = c
            .modules
            .iter()
            .filter(|m| m.kind != Kind::Optional)
            .map(|m| m.id.as_str())
            .collect();
        assert_eq!(course.quizzes, core);
        assert!(
            course.quizzes.iter().any(|q| q == "C"),
            "the final project's quiz counts"
        );
        assert!(!course.quizzes.iter().any(|q| q == "M" || q == "P"));
        assert_eq!(
            parts
                .iter()
                .find(|p| p.id == "M")
                .map(|p| p.quizzes.clone()),
            Some(vec!["M".to_string()])
        );
    }

    #[test]
    fn a_broken_course_is_refused() {
        let mut c = Course::builtin();
        // A task whose expected theorem the fixed Lean no longer declares.
        let first = c.episodes.iter().position(|e| e.code == "1.1").unwrap();
        c.episodes[first].tasks[0].given = "theorem other : True := by".into();
        assert!(c.validate().is_err());
        let mut c = Course::builtin();
        c.episodes[2].code = "0.1".into();
        assert!(c.validate().is_err());
        let mut c = Course::builtin();
        c.episodes[0].youtube = Some("short".into());
        assert!(c.validate().is_err());
        let mut c = Course::builtin();
        c.modules[1].quiz.push(Question {
            prompt: "?".into(),
            code: String::new(),
            options: vec!["a".into(), "b".into()],
            answer: 2,
            explanation: "-".into(),
            explanations: vec![],
        });
        assert!(c.validate().is_err());
    }

    /// A course of one episode whose tasks are `tasks`, a JSON array.
    fn course_with(tasks: &str) -> Result<Course, Invalid> {
        Course::parse(&format!(
            r#"{{
  "slug": "s", "title": "T", "season": "1", "toolchain": "leanprover/lean4:v4.36.0",
  "summary": "-", "certificate": {{"open": false}},
  "modules": [{{"id": "1", "name": "One", "kind": "core"}}],
  "episodes": [{{"code": "1.1", "module": "1", "title": "E", "outcome": "o", "assignment": "a",
    "stars": 1, "tasks": {tasks}}}]
}}"#
        ))
    }

    #[test]
    fn the_region_sits_between_the_fixed_parts() {
        let c = course_with(
            r#"[{"stars": 1, "title": "Double", "hints": ["h"], "preamble": "import Std",
                "given": "def double (n : Nat) : Nat :=", "starter": "  sorry",
                "after": "theorem double_two : double 2 = 4 := by\n  rfl",
                "expect": ["double_two"]},
               {"stars": 1, "title": "Free", "hints": ["h"], "starter": "def x := 1",
                "require": {"min_theorems": 1}}]"#,
        )
        .unwrap();
        let (e, n, t) = c.task("1.1.1").unwrap();
        let file = c.file(e, n, t, "  2 * n");
        assert_eq!(
            file,
            "-- T, episode 1.1, task 1\nimport Std\n\ndef double (n : Nat) : Nat :=\n  2 * n\n\n\
             theorem double_two : double 2 = 4 := by\n  rfl\n"
        );
        let line = c.region_line(e, n, t) as usize;
        assert_eq!(file.lines().nth(line - 1), Some("  2 * n"));
        // The learner's lines end where `after` begins.
        let two = c.file(e, n, t, "  let m := n\n  2 * m\n\n");
        let (lines, sha) = c.region(e, n, t, "  let m := n\n  2 * m\n\n");
        assert_eq!(lines, line as i32..line as i32 + 2);
        let mine: Vec<&str> = two.lines().skip(line - 1).take(lines.len()).collect();
        assert_eq!(mine, ["  let m := n", "  2 * m"]);
        assert_eq!(sha, c.region(e, n, t, "  let m := n\r\n  2 * m").1);
        assert_eq!(c.reference(e, n, t), Some(c.file(e, n, t, "  sorry")));
        let (e, n, t) = c.task("1.1.2").unwrap();
        assert_eq!(
            c.reference(e, n, t),
            None,
            "nothing to compare without expect"
        );
        assert_eq!(
            c.file(e, n, t, "def x := 2"),
            "-- T, episode 1.1, task 2\n\ndef x := 2\n"
        );
    }

    #[test]
    fn examples_are_named_only_in_the_checked_file() {
        let c = course_with(
            r#"[{"stars": 1, "title": "Ex", "hints": ["h"],
                "given": "example : 2 + 2 = 4 := by", "starter": "  sorry",
                "require": {"min_theorems": 1}},
               {"stars": 1, "title": "Yours", "hints": ["h"], "starter": "example : True := trivial",
                "after": "example : 1 = 1 := rfl\nexamples_are_not_examples : True := trivial",
                "expect": ["qed_example_1"]}]"#,
        )
        .unwrap();
        let (e, n, t) = c.task("1.1.1").unwrap();
        assert!(
            t.given.starts_with("example : 2 + 2 = 4"),
            "the page shows the video's text"
        );
        let file = c.file(e, n, t, "  rfl");
        assert!(file.ends_with("\ntheorem qed_example_1 : 2 + 2 = 4 := by\n  rfl\n"));
        // The playground shows what the page shows.
        let link = c.playground(e, n, t, "  rfl");
        assert!(link.contains(&crate::util::q("example : 2 + 2 = 4")));
        assert!(!link.contains("qed_example"));
        // The learner's own examples come after the fixed ones, so a region cannot rename them.
        let (e, n, t) = c.task("1.1.2").unwrap();
        let file = c.file(e, n, t, "example : True := trivial\nexample : 3 = 3 := rfl");
        assert!(file.contains("\ntheorem qed_example_2 : True := trivial\n"));
        assert!(file.contains("\ntheorem qed_example_3 : 3 = 3 := rfl\n"));
        assert!(file.contains("\ntheorem qed_example_1 : 1 = 1 := rfl\n"));
        assert!(file.contains("\nexamples_are_not_examples : True"));
        assert!(!file.contains("\nexample "));
        assert!(
            c.reference(e, n, t)
                .is_some_and(|r| r.contains("qed_example_2 : True"))
        );
    }

    #[test]
    fn the_equivalence_theorem_follows_the_learners_file() {
        let c = course_with(
            r#"[{"stars": 2, "title": "Say it", "hints": ["h"],
                "starter": "theorem mine : ∀ n : Nat, n + 0 = n := by\n  sorry",
                "require": {"equivalent": {"theorem": "mine",
                  "statement": "∀ n : Nat, n + 0 = n", "tactic": "exact Iff.rfl"}}}]"#,
        )
        .unwrap();
        let (e, n, t) = c.task("1.1.1").unwrap();
        let region = "theorem mine : ∀ m : Nat, m + 0 = m := by\n  simp";
        let file = c.file(e, n, t, region);
        // The course's proposition is fixed before the region, where the learner's notation,
        // macros and namespaces cannot reach it; qed_same only refers to it.
        assert_eq!(
            file,
            format!(
                "-- T, episode 1.1, task 1\n\ndef qed_statement : Prop := (∀ n : Nat, n + 0 = n)\n\
                 {region}\n\ntheorem qed_same : qed_statement ↔ type_of% @mine := by \
                 exact Iff.rfl\n"
            )
        );
        let line = c.region_line(e, n, t) as usize;
        assert_eq!(file.lines().nth(line - 1), region.lines().next());
        // The playground is the learner's file; the equivalence is QED's addition.
        assert!(!c.playground(e, n, t, "  simp").contains("qed_same"));
    }

    #[test]
    fn an_error_task_takes_only_deletions() {
        let starter = "def a := 1\ndef b := 2\n#check foo\n#check bar";
        assert!(only_deletes(starter, "#check foo").is_ok());
        assert!(only_deletes(starter, "def a := 1  \r\n\n#check foo\n").is_ok());
        assert_eq!(
            only_deletes(starter, "#check foo\ndef a := 1"),
            Err("def a := 1".into()),
            "lines keep their order"
        );
        assert_eq!(
            only_deletes(
                starter,
                "example : True := by fail \"unknown identifier 'foo'\""
            ),
            Err("example : True := by fail \"unknown identifier 'foo'\"".into())
        );
    }

    #[test]
    fn the_fixture_with_every_task_shape_is_a_valid_course() {
        let c = Course::parse(include_str!("../tests/fixtures/course-shapes.json"))
            .expect("tests/fixtures/course-shapes.json");
        let kinds: std::collections::BTreeSet<_> = c
            .episodes
            .iter()
            .flat_map(|e| e.tasks.iter().map(|t| format!("{:?}", t.kind)))
            .collect();
        assert_eq!(kinds.len(), 4, "{kinds:?}");
    }

    #[test]
    fn a_task_has_one_to_three_hints_and_a_moment_of_the_video() {
        let task = |hints: &str, extra: &str| {
            course_with(&format!(
                r#"[{{"stars": 1, "title": "A", "hints": {hints}, "given": "theorem a : True := by",
                      "starter": "  sorry", "expect": ["a"]{extra}}}]"#
            ))
        };
        assert!(task(r#"["a direction", "the next goal", "the proof"]"#, "").is_ok());
        assert!(task(r#"["h"]"#, r#", "at": "4:12""#).is_ok());
        assert!(task(r#"["h"]"#, r#", "at": "1:02:03""#).is_ok());
        assert!(task("[]", "").is_err(), "no hint");
        assert!(task(r#"["a", "b", "c", "d"]"#, "").is_err(), "four hints");
        assert!(task(r#"["a", " "]"#, "").is_err(), "an empty hint");
        for bad in ["4", "4:6", "4:60", "a:12", ":12"] {
            assert!(
                task(r#"["h"]"#, &format!(r#", "at": "{bad}""#)).is_err(),
                "{bad}"
            );
        }
        assert_eq!(seconds("4:12"), 252);
        assert_eq!(seconds("1:02:03"), 3723);
    }

    #[test]
    fn the_reference_of_a_region_that_defines_is_the_solution() {
        let c = course_with(
            r#"[{"stars": 1, "title": "Double", "hints": ["h"],
                "starter": "def double (n : Nat) : Nat := sorry",
                "after": "example : double 2 = 4 := by decide",
                "solution": "def double (n : Nat) : Nat := n + n",
                "expect": ["qed_example_1"], "require": {"varies": ["double"]}},
               {"stars": 1, "title": "Proof", "hints": ["h"], "given": "example : 1 = 1 := by",
                "starter": "  exact foo", "solution": "  rfl", "expect": ["qed_example_1"]}]"#,
        )
        .unwrap();
        // The tests in `after` hold of the solution's definition, so the reference builds.
        let (e, n, t) = c.task("1.1.1").unwrap();
        assert_eq!(
            c.reference(e, n, t),
            Some(c.file(e, n, t, "def double (n : Nat) : Nat := n + n"))
        );
        // Under a proof the reference keeps sorry: the type does not depend on the proof.
        let (e, n, t) = c.task("1.1.2").unwrap();
        assert_eq!(c.reference(e, n, t), Some(c.file(e, n, t, "  sorry")));
        // Two tasks may each expect their first example: an example declares no name in the
        // assignment file.
        assert_eq!(t.expect, ["qed_example_1"]);
        // The solution decides the reference, so it is part of what a solution is stored with.
        let hash = |solution: &str| {
            course_with(&format!(
                r#"[{{"stars": 1, "title": "D", "hints": ["h"],
                    "starter": "def double (n : Nat) : Nat := sorry",
                    "after": "example : double 2 = 4 := by decide", "solution": "{solution}",
                    "expect": ["qed_example_1"], "require": {{"varies": ["double"]}}}}]"#
            ))
            .unwrap()
            .statements()
            .get("1.1.1")
            .cloned()
        };
        assert_ne!(
            hash("def double (n : Nat) : Nat := n + n"),
            hash("def double (n : Nat) : Nat := 2 * n")
        );
        // Without expected names nothing is compared with a reference, so rewording the
        // solution leaves solved tasks solved.
        let unjudged = |solution: &str| {
            course_with(&format!(
                r#"[{{"stars": 1, "title": "P", "hints": ["h"], "starter": "theorem t : True := by\n  sorry",
                    "solution": "{solution}", "require": {{"min_theorems": 1}}}}]"#
            ))
            .unwrap()
            .statements()
            .get("1.1.1")
            .cloned()
        };
        assert_eq!(
            unjudged("-- A plan.\\ntheorem t : True := trivial"),
            unjudged("-- The plan.\\ntheorem t : True := trivial")
        );
        // The region's own example may be expected when the solution declares it: the
        // reference, built from the solution, fixes its statement.
        let fix = |solution: &str| {
            course_with(&format!(
                r#"[{{"stars": 1, "title": "F", "hints": ["h"],
                    "starter": "example : 2 + 2 = 5 := by\n  decide", "solution": "{solution}",
                    "expect": ["qed_example_1"]}}]"#
            ))
        };
        let c = fix("example : 2 + 2 = 4 := by\\n  decide").unwrap();
        let (e, n, t) = c.task("1.1.1").unwrap();
        assert!(
            c.reference(e, n, t)
                .unwrap()
                .contains("theorem qed_example_1 : 2 + 2 = 4")
        );
        assert!(fix("theorem four : 2 + 2 = 4 := by decide").is_err());
        // The starter declares the expected example too, at the same index.
        let unstarted = course_with(
            r#"[{"stars": 1, "title": "F", "hints": ["h"], "starter": "theorem t : True := trivial",
                "solution": "example : 2 + 2 = 4 := by\n  decide", "expect": ["qed_example_1"]}]"#,
        );
        assert!(unstarted.is_err());
        assert!(fix("").is_err());
        // Two tasks may not expect the same named theorem.
        let twice = r#"[{"stars": 1, "title": "A", "hints": ["h"], "given": "theorem a : True := by",
            "starter": "  sorry", "expect": ["a"]},
            {"stars": 1, "title": "B", "hints": ["h"], "given": "theorem a : True := by",
            "starter": "  sorry", "expect": ["a"]}]"#;
        assert!(course_with(twice).is_err());
    }

    #[test]
    fn a_constant_that_varies_is_one_the_task_declares() {
        let ok = r#"[{"stars": 1, "title": "D", "hints": ["h"], "given": "def double (n : Nat) : Nat :=",
            "starter": "  sorry", "after": "theorem double_two : double 2 = 4 := by\n  rfl",
            "expect": ["double_two"], "require": {"varies": ["double"]}}]"#;
        assert!(course_with(ok).is_ok());
    }

    #[test]
    fn validation_needs_what_each_requirement_uses() {
        let ok = r#"{"stars": 1, "title": "A", "hints": ["h"], "given": "theorem a : True := by",
                     "starter": "  sorry", "expect": ["a"]}"#;
        assert!(course_with(&format!("[{ok}]")).is_ok());
        let broken = [
            // A Lean task with nothing to check: any verified file would count.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "theorem b : True := trivial"}"#,
            // Requirements that only restrict ask for nothing either.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "theorem b : True := trivial",
                "require": {"clean": true, "forbid": ["Nat.add_comm"], "sorry": true}}"#,
            // An equivalence with sorry allowed.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "theorem mine : True := trivial",
                "require": {"sorry": true, "equivalent": {"theorem": "mine",
                "statement": "True", "tactic": "exact Iff.rfl"}}}"#,
            // A constant that varies without expected names, or that the task does not declare.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "def d := 1",
                "require": {"min_theorems": 1, "varies": ["d"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "given": "theorem b : True := by",
                "starter": "  trivial", "expect": ["b"], "require": {"varies": ["zz"]}}"#,
            // An expected name the fixed parts do not declare.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "theorem b : True := trivial",
                "expect": ["b"]}"#,
            // The learner's theorem of an equivalence must be the learner's.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "given": "theorem b : True := by",
                "starter": "  trivial", "require": {"equivalent": {"theorem": "b",
                "statement": "True", "tactic": "exact Iff.rfl"}}}"#,
            // An expected error without a bound on what the learner may write.
            r##"{"stars": 1, "title": "B", "hints": ["h"], "starter": "#check x",
                "require": {"error": "unknown identifier 'x'"}}"##,
            // A plan from a task that does not exist, or is no Lean task.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
                "require": {"plan_of": "1.1.9"}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
                "require": {"plan_of": "1.1.3"}}"#,
            // A question whose answer is not one of its options.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "questions", "questions": [
                {"prompt": "?", "options": ["a", "b"], "answer": 2, "explanation": "-"}]}"#,
            // Explanations for some options only.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "questions", "questions": [
                {"prompt": "?", "options": ["a", "b"], "answer": 0, "explanation": "-",
                 "explanations": ["only a"]}]}"#,
            // Questions with none to ask.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "questions"}"#,
            // Another kind's data on a task.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
                "registry": {"fields": ["axioms"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
                "pull_request": {"repository": "a/b", "roles": ["opened"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "registry",
                "registry": {"fields": ["axioms"]},
                "pull_request": {"repository": "a/b", "roles": ["opened"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "pullrequest",
                "pull_request": {"repository": "a/b", "roles": ["opened"]},
                "registry": {"fields": ["status"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "registry",
                "registry": {"fields": ["axioms"]}, "starter": "-"}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "pullrequest",
                "pull_request": {"repository": "a/b", "roles": ["opened"]}, "questions": [
                {"prompt": "?", "options": ["a", "b"], "answer": 0, "explanation": "-"}]}"#,
            // An equivalence under a proof, where qed_statement would land inside it.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "given": "theorem b : True := by",
                "starter": "  trivial", "require": {"equivalent": {"theorem": "mine",
                "statement": "True", "tactic": "exact Iff.rfl"}}}"#,
            // A requirement name the course does not know.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-", "require": {"clear": true}}"#,
            // An environment QED does not know.
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-", "needs": "physlib"}"#,
        ];
        let question = r#"{"stars": 1, "title": "Q", "hints": ["h"], "kind": "questions",
            "questions": [{"prompt": "?", "options": ["a", "b"], "answer": 1, "explanation": "-"}]}"#;
        for b in broken {
            assert!(
                course_with(&format!("[{ok}, {b}, {question}]")).is_err(),
                "accepted {b}"
            );
        }
        // The same requirements, complete, are accepted.
        let fine = [
            r##"{"stars": 1, "title": "B", "hints": ["h"], "starter": "#check x",
                "require": {"error": "unknown identifier 'x'", "max_declarations": 0}}"##,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
                "require": {"plan_of": "1.1.1", "min_theorems": 3}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "registry",
                "registry": {"fields": ["axioms", "status", "kernels"]}}"#,
            r#"{"stars": 1, "title": "B", "hints": ["h"], "kind": "pullrequest",
                "pull_request": {"repository": "leanprover-community/mathlib4",
                "roles": ["opened", "reviewed"]}}"#,
        ];
        for f in fine {
            assert!(
                course_with(&format!("[{ok}, {f}, {question}]")).is_ok(),
                "refused {f}"
            );
        }
    }

    #[test]
    fn tasks_that_need_mathlib_do_not_count() {
        let c = course_with(
            r#"[{"stars": 1, "title": "A", "hints": ["h"], "given": "theorem a : True := by",
                 "starter": "  sorry", "expect": ["a"]},
                {"stars": 1, "title": "M", "hints": ["h"], "preamble": "import Mathlib",
                 "given": "theorem m : True := by", "starter": "  sorry", "expect": ["m"],
                 "needs": "mathlib"},
                {"stars": 1, "title": "P", "hints": ["h"], "prompt": {"ask": "Why?",
                 "answer": "Because."}, "kind": "questions", "questions": [
                 {"prompt": "?", "options": ["a", "b"], "answer": 0, "explanation": "-"}]}]"#,
        )
        .unwrap();
        assert_eq!(c.parts()[0].tasks, ["1.1.1", "1.1.3"]);
        assert!(c.task("1.1.2").is_some_and(|(_, _, t)| t.needs.is_some()));
    }

    #[test]
    fn the_hash_covers_what_decides_the_outcome() {
        // A proof task keeps the hash it had before tasks had kinds, so solutions stay solved.
        let c = Course::builtin();
        // A plain proof of the built-in course: its files and hash are the bytes QED checked
        // before.
        let plain = |t: &Task| {
            t.is_proof()
                && t.after.trim().is_empty()
                && t.require.is_empty()
                && t.needs.is_none()
                && t.proof_theorem().is_some_and(|n| t.expect == [n])
        };
        assert!(
            c.episodes
                .iter()
                .flat_map(|e| &e.tasks)
                .filter(|t| plain(t))
                .count()
                > 20
        );
        for e in &c.episodes {
            for (i, t) in e.tasks.iter().enumerate().filter(|(_, t)| plain(t)) {
                let (id, n) = (format!("{}.{}", e.code, i + 1), i + 1);
                let old = format!("{}\n{}\n{}", c.toolchain, t.preamble.trim(), t.given.trim());
                let old = crate::util::sha256_hex(old.as_bytes());
                assert_eq!(c.statements().get(&id), Some(&old), "{id}");
                let head = format!(
                    "-- {}, episode {}, task {n}\n\n{}\n",
                    c.title, e.code, t.given
                );
                assert_eq!(c.file(e, n, t, "rfl"), format!("{head}  rfl\n"), "{id}");
                assert_eq!(
                    c.reference(e, n, t),
                    Some(format!("{head}  sorry\n")),
                    "{id}"
                );
            }
        }
        let hash = |hint: &str, extra: &str| {
            course_with(&format!(
                r#"[{{"stars": 1, "title": "A", "hints": ["{hint}"], "given": "theorem a : True := by",
                      "starter": "  sorry", "expect": ["a"]{extra}}}]"#
            ))
            .unwrap()
            .statements()
            .get("1.1.1")
            .cloned()
        };
        let plain = hash("h", "");
        assert_eq!(
            plain,
            hash("Another hint.", ""),
            "words around the task decide nothing"
        );
        assert_ne!(plain, hash("h", r#", "require": {"clean": true}"#));
        assert_ne!(
            plain,
            hash("h", r#", "after": "theorem b : True := trivial""#)
        );
        assert_ne!(plain, hash("h", r#", "needs": "mathlib""#));
    }

    #[test]
    fn only_the_final_submission_must_be_the_learners_own_project() {
        let c = Course::builtin();
        let own: Vec<String> = c
            .episodes
            .iter()
            .flat_map(|e| {
                e.tasks
                    .iter()
                    .enumerate()
                    .filter(|(_, t)| t.require.own_project)
                    .map(move |(i, _)| format!("{}.{}", e.code, i + 1))
            })
            .collect();
        assert_eq!(own, ["C.3.1"]);
        // A course file cannot ask for it: QED sets it on the final submission alone.
        let set = r#"[{"stars": 1, "title": "P", "hints": ["h"], "starter": "-",
            "require": {"sorry": true, "min_theorems": 1}},
            {"stars": 1, "title": "B", "hints": ["h"], "starter": "-",
            "require": {"plan_of": "1.1.1", "own_project": true}}]"#;
        assert!(course_with(set).is_err());
    }
}
