//! The course on `/learn`: its modules, episodes, tasks and quizzes, read from
//! `web/courses/lean-4-from-scratch.json` when the binary is built.
//!
//! The file is the contract with the video pipeline (docs/learn.md). An episode's video is out once
//! it has a YouTube ID; its page is open as soon as it has a video or tasks. A task is a Lean
//! statement a learner proves; QED checks the file [`Course::source`] writes as a private native
//! revision. Everyone takes the core modules and the final project, which earn the certificate;
//! optional modules earn badges of their own.

use std::collections::BTreeMap;

use serde::Deserialize;

/// The course definition QED serves.
const BUILTIN: &str = include_str!("../../../web/courses/lean-4-from-scratch.json");

/// Longest proof a learner can send, in bytes.
pub const MAX_PROOF: usize = 16 * 1024;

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
    /// Each task's ID to the SHA-256 of the toolchain, its preamble and its statement: a solution
    /// counts for that version only, so a task changed later is solved again.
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

#[derive(Debug, Clone, Deserialize)]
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

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Task {
    /// One to three: about 5 minutes, about 15, 30 or more.
    pub stars: u8,
    pub title: String,
    /// The name of the theorem the statement declares.
    pub theorem: String,
    /// The Lean statement up to and including `:= by`.
    pub statement: String,
    /// The proof the editor starts with.
    pub starter: String,
    pub hint: String,
    /// Lines before the statement, such as `import Mathlib`.
    #[serde(default)]
    pub preamble: String,
}

impl Task {
    pub fn minutes(&self) -> &'static str {
        stars_minutes(self.stars)
    }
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

    pub fn parse(json: &str) -> Result<Course, Invalid> {
        let mut c: Course = serde_json::from_str(json).map_err(|e| Invalid(e.to_string()))?;
        c.validate()?;
        for e in &c.episodes {
            for (i, t) in e.tasks.iter().enumerate() {
                // The toolchain is part of the task: a new Lean release asks for new solutions.
                let text = format!(
                    "{}\n{}\n{}",
                    c.toolchain,
                    t.preamble.trim(),
                    t.statement.trim()
                );
                c.statements.insert(
                    format!("{}.{}", e.code, i + 1),
                    crate::util::sha256_hex(text.as_bytes()),
                );
            }
        }
        Ok(c)
    }

    /// Each task's ID to the SHA-256 of its current preamble and statement.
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
                if !t.statement.trim_end().ends_with(":= by") {
                    return bad(format!("{at}: the statement must end with := by"));
                }
                if !t.statement.starts_with(&format!("theorem {} ", t.theorem))
                    || !names.insert(t.theorem.as_str())
                {
                    return bad(format!(
                        "{at}: the statement must declare {} once",
                        t.theorem
                    ));
                }
                if t.statement.lines().count() > 6 || t.hint.trim().is_empty() {
                    return bad(format!("{at}: keep the statement short and give a hint"));
                }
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
                .flat_map(|e| (1..=e.tasks.len()).map(move |n| format!("{}.{n}", e.code)))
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

    /// The file QED checks first for every task: the statement with `sorry`, whose theorem has
    /// the type a learner's must have.
    pub fn reference(&self, e: &Episode, n: usize, task: &Task) -> String {
        self.source(e, n, task, "  sorry")
    }

    /// The Lean file QED checks for a learner's `proof` of `task`.
    pub fn source(&self, e: &Episode, n: usize, task: &Task, proof: &str) -> String {
        let mut s = self.header(e, n, task);
        s.push_str(&proof_body(task, proof));
        s.push('\n');
        s
    }

    /// The file's lines up to the proof: where the learner's text starts is one line after.
    fn header(&self, e: &Episode, n: usize, task: &Task) -> String {
        let mut s = format!("-- {}, episode {}, task {n}\n", self.title, e.code);
        if !task.preamble.trim().is_empty() {
            s.push_str(task.preamble.trim_end());
            s.push('\n');
        }
        s.push('\n');
        s.push_str(task.statement.trim_end());
        s.push('\n');
        s
    }

    /// The line of [`Course::source`] where the learner's proof starts, counted from 1.
    pub fn proof_line(&self, e: &Episode, n: usize, task: &Task) -> i32 {
        self.header(e, n, task).lines().count() as i32 + 1
    }

    /// The assignment file of an episode: every task with its starter proof.
    pub fn assignment_file(&self, e: &Episode) -> String {
        let mut s = format!(
            "-- {}, episode {}: {}\n-- Prove each theorem, then paste the proofs on {}.\n",
            self.title, e.code, e.title, "qedsquare.com/learn"
        );
        let mut preambles = Vec::new();
        for t in &e.tasks {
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
        for t in &e.tasks {
            s.push('\n');
            s.push_str(t.statement.trim_end());
            s.push('\n');
            s.push_str(t.starter.trim_end_matches('\n'));
            s.push('\n');
        }
        s
    }

    /// A link that opens the task in the Lean playground with `proof` in place.
    pub fn playground(&self, e: &Episode, n: usize, task: &Task, proof: &str) -> String {
        format!(
            "https://live.lean-lang.org/#code={}",
            crate::util::q(&self.source(e, n, task, proof))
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

/// A learner's proof as it goes under the statement: without a copy of the statement pasted
/// above it, and indented when it starts at the margin, where Lean would read a new command.
pub fn proof_body(task: &Task, proof: &str) -> String {
    let proof = proof.replace("\r\n", "\n");
    let mut text = proof.trim_end().to_string();
    // Someone who pasted the whole theorem: keep what follows its `:= by`.
    let head = format!("theorem {}", task.theorem);
    if text.trim_start().starts_with(&head)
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
    let head = format!("theorem {} ", task.theorem);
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
        assert_eq!(c.episodes.len(), 41);
        assert_eq!(c.path().count(), 28);
        assert!(c.task("1.2.1").is_some());
        assert!(c.task("1.2.4").is_none());
        assert!(c.task("1.2.0").is_none());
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
        assert!(c.previous("0.1").is_none());
    }

    #[test]
    fn a_proof_goes_under_the_statement() {
        let c = Course::builtin();
        let (e, n, t) = c.task("1.2.1").unwrap();
        let src = c.source(
            e,
            n,
            t,
            "induction n with\n| zero => rfl\n| succ k ih => omega",
        );
        assert!(src.contains(
            "theorem zero_add' (n : Nat) : 0 + n = n := by\n  induction n with\n  | zero => rfl\n"
        ));
        let line = c.proof_line(e, n, t) as usize;
        assert_eq!(src.lines().nth(line - 1), Some("  induction n with"));
        // The whole theorem pasted: the statement is not repeated.
        let pasted = format!("{}\n  omega", t.statement);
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
        let (e, _, t1) = c.task("1.2.1").unwrap();
        let (_, _, t3) = c.task("1.2.3").unwrap();
        let file = c.assignment_file(e).replace(
            "  sorry\n\ntheorem add_zero'",
            "  induction n with\n  | zero => rfl\n  | succ k ih => omega\n\ntheorem add_zero'",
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
        c.episodes[0].tasks[0].statement = "theorem other : True := by".into();
        assert!(c.validate().is_err());
        let mut c = Course::builtin();
        c.episodes[1].code = "0.1".into();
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
        });
        assert!(c.validate().is_err());
    }
}
