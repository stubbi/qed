//! QED's course judge as WebAssembly, for the check in the browser (docs/learn.md, "Checking in
//! the browser"). It runs the code QED's servers run (`qed-learn`), so its outcome is the one
//! QED's check would give, except for what only QED's own run can show: the kernels that accept
//! it (`learn_rules::evaluate_in_file`). Only QED's check counts.
//!
//! Built for `wasm32-unknown-unknown`, the module imports nothing. It exports its memory and these
//! functions, with a C ABI:
//!
//! - `alloc(len) -> ptr` gives `len` bytes for an argument, and `free(ptr, len)` gives back an
//!   argument or a result.
//! - `file(input, input_len) -> result`: the file QED checks for a learner's region ([`file`]).
//! - `judge(input, input_len, export, export_len, describe, describe_len) -> result`: the outcome
//!   of the task's rules for that file, once Lean in the tab has built it ([`judge`]).
//!
//! An argument is UTF-8 bytes the caller wrote into memory from `alloc`, and the caller frees it
//! after the call. A result is UTF-8 JSON: its address is the high 32 bits of the `u64`, its
//! length the low 32 bits, and the caller gives it back with `free`. An input that does not read
//! gives `{"error": "…"}`.

use qed_learn::course::{self, LeanTask};
use qed_learn::declarations::{self, SOURCE_MODULE};
use qed_learn::describe;
use qed_learn::export::{Export, Limits};
use qed_learn::lean_messages;
use qed_learn::learn_rules::{self, Built, Decl, Message, ModuleGraph, Recorded, Severity};
use serde::Deserialize;
use serde_json::{Value, json};

/// The input of [`file`].
#[derive(Deserialize)]
struct FileInput {
    task: LeanTask,
    /// What the learner wrote: their region, or a whole file that holds the task's theorem.
    region: String,
}

/// The file QED checks for a learner's region, from JSON `{"task": LeanTask, "region": "…"}`:
///
/// ```json
/// {"file": "…", "region": "…", "lines": {"start": 5, "end": 7}, "region_sha256": "…",
///  "refused": null}
/// ```
///
/// `region` is the region QED checks, taken out of a whole file when the learner pasted one, as
/// the site takes it (`course::sent_region`). `lines` are the lines of the file that hold it,
/// counted from 1, `end` excluded. `refused` is null, or why the site refuses the region before
/// QED checks anything: `{"code": "bad_proof", "max": 16384}` or
/// `{"code": "not_a_deletion", "line": "…"}`.
pub fn file(input: &[u8]) -> Value {
    let input: FileInput = match serde_json::from_slice(input) {
        Ok(i) => i,
        Err(e) => return error(format!("the input does not read: {e}")),
    };
    let region = course::sent_region(&input.task, &input.region);
    let (lines, region_sha256) = course::region(&input.task, &region);
    json!({
        "file": course::file(&input.task, &region),
        "lines": {"start": lines.start, "end": lines.end},
        "region_sha256": region_sha256,
        "refused": course::refused(&input.task, &region),
        "region": region,
    })
}

/// The input of [`judge`].
#[derive(Deserialize)]
struct JudgeInput {
    task: LeanTask,
    /// What the learner wrote, as [`file`] takes it.
    region: String,
    /// The declarations QED recorded of the task's own file, for a task that has one: its
    /// statements are what the learner's are compared with. Leaving them out of such a task
    /// gives the outcome QED gives while that file is not verified.
    #[serde(default)]
    reference: Option<Vec<Decl>>,
    /// Lean's messages on the file.
    #[serde(default)]
    messages: Messages,
    /// The theorems of the learner's solved plan, for a task that builds on one.
    #[serde(default)]
    plan: Option<Vec<Decl>>,
}

/// Lean's messages: a list, or a build log as Lake prints it (`learn_rules::messages`).
#[derive(Deserialize)]
#[serde(untagged)]
enum Messages {
    List(Vec<Message>),
    Log(String),
}

impl Default for Messages {
    fn default() -> Self {
        Messages::List(Vec::new())
    }
}

/// The outcome of the task's rules for a learner's file, without the kernel count. It takes JSON
/// `{"task", "region", "reference", "messages", "plan"}`, the LeanExport NDJSON of the file's
/// constants and those they depend on (`export`), and the describe lines of the module's own
/// constants (`describe`). The module is named `Proof`, as in QED's build.
///
/// ```json
/// {"code": "failed", "detail": "Line 1 of your code: …", "explained": {…},
///  "lines": {"start": 5, "end": 7}}
/// ```
///
/// `code` is one of `learn_rules::CODES`. `solved` means the file meets every rule of the task
/// that a build in the browser can show; QED's own check decides. `explained` is the first error
/// as the page shows it (`lean_messages::Explained`), for a failed check, and null otherwise.
///
/// A message is `{"severity": "error" | "warning" | "info", "line": 3, "column": 2, "text": "…"}`,
/// its line counted from 1 and its column from 0, as Lean prints them. The build failed when a
/// message is an error. As on QED's servers, the messages count only for a failed build or a
/// task that wants no warnings, and the export and describe lines only for a build that passed.
pub fn judge(input: &[u8], export: &[u8], describe: &[u8]) -> Value {
    let input: JudgeInput = match serde_json::from_slice(input) {
        Ok(i) => i,
        Err(e) => return error(format!("the input does not read: {e}")),
    };
    let task = &input.task;
    let req = &task.require;
    let region = course::sent_region(task, &input.region);
    let source = course::file(task, &region);
    let (range, _) = course::region(task, &region);
    let lines = learn_rules::region_lines(range.start, Some(range.end));
    let messages = match input.messages {
        Messages::List(m) => m,
        Messages::Log(log) => learn_rules::messages(&log),
    };
    let built = if messages.iter().any(|m| m.severity == Severity::Error) {
        Built::Fail
    } else {
        Built::Pass
    };
    // What QED's check reads (`qed-core`, `db::learn::judge`): the log when it can decide, the
    // graph for the rules that follow references.
    let (messages, log_complete) = if built == Built::Fail || req.clean {
        (messages, true)
    } else {
        (Vec::new(), false)
    };
    let (declarations, graph) = match built {
        Built::Fail => (Vec::new(), None),
        Built::Pass => match recorded(export, describe) {
            Ok(r) => r,
            Err(e) => return error(e),
        },
    };
    let graph = graph.filter(|_| !req.forbid.is_empty() || req.equivalent.is_some());
    // Checks name the task's expected theorems, or the one theorem of a proof task that has its
    // own file.
    let names = match (&input.reference, task.proof_theorem()) {
        _ if !task.expect.is_empty() => task.expect.clone(),
        (Some(_), Some(t)) if !t.is_empty() => vec![t.to_string()],
        _ => Vec::new(),
    };
    let reference = match built {
        Built::Pass => input.reference.unwrap_or_default(),
        Built::Fail => Vec::new(),
    };
    let rec = Recorded {
        result: built,
        declarations,
        kernels: Vec::new(),
        messages,
        log_complete,
        region: learn_rules::learner_text(&source, &lines),
        region_lines: lines,
        graph,
    };
    let o = learn_rules::evaluate_in_file(req, &names, &reference, &rec, input.plan.as_deref());
    let explained = o
        .detail
        .as_deref()
        .and_then(|d| lean_messages::explain(o.code, d));
    json!({
        "code": o.code,
        "detail": o.detail,
        "explained": explained,
        "lines": {"start": range.start, "end": range.end},
    })
}

/// What QED records of a course file's run: its declarations, and the graph of its module.
fn recorded(export: &[u8], describe: &[u8]) -> Result<(Vec<Decl>, Option<ModuleGraph>), String> {
    let export = Export::parse(export, Limits::default())
        .map_err(|e| format!("the export does not read: {e}"))?;
    let described = describe::read(describe, describe::MAX_DESCRIBE_BYTES)?;
    let (declarations, graph) =
        declarations::course(&export, &described, &[SOURCE_MODULE.to_string()], &[])?;
    Ok((declarations, Some(graph)))
}

fn error(message: String) -> Value {
    json!({ "error": message })
}

/// The C ABI of the module. Host builds leave it out, so that their `free` is libc's.
#[cfg(target_arch = "wasm32")]
mod abi {
    use std::alloc::Layout;

    /// `len` bytes for an argument, given back with [`free`]; null when there is no room.
    #[unsafe(no_mangle)]
    pub extern "C" fn alloc(len: usize) -> *mut u8 {
        if len == 0 {
            return std::ptr::NonNull::<u8>::dangling().as_ptr();
        }
        match Layout::array::<u8>(len) {
            // SAFETY: the layout's size is above zero.
            Ok(layout) => unsafe { std::alloc::alloc(layout) },
            Err(_) => std::ptr::null_mut(),
        }
    }

    /// Give back the `len` bytes at `ptr`.
    ///
    /// # Safety
    /// `ptr` and `len` are those of one [`alloc`] or of one result, given back once.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn free(ptr: *mut u8, len: usize) {
        if ptr.is_null() || len == 0 {
            return;
        }
        // SAFETY: by the caller's promise, `ptr` holds `len` bytes allocated at alignment 1, by
        // `alloc` or as the boxed bytes of a result, and not yet freed.
        unsafe { std::alloc::dealloc(ptr, Layout::from_size_align_unchecked(len, 1)) }
    }

    /// The argument at `ptr`.
    ///
    /// # Safety
    /// The `len` bytes at `ptr`, from [`alloc`], are written and stay so until the call returns.
    unsafe fn arg<'a>(ptr: *const u8, len: usize) -> &'a [u8] {
        if ptr.is_null() || len == 0 {
            return &[];
        }
        // SAFETY: by the caller's promise, `ptr` holds `len` initialised bytes for the call.
        unsafe { std::slice::from_raw_parts(ptr, len) }
    }

    /// A result for the caller, who gives it back with [`free`]. Addresses and lengths fit in 32
    /// bits on wasm32.
    fn result(v: serde_json::Value) -> u64 {
        let bytes = v.to_string().into_bytes().into_boxed_slice();
        let len = bytes.len() as u64;
        let ptr = Box::into_raw(bytes) as *mut u8 as usize as u64;
        (ptr << 32) | len
    }

    /// [`super::file`].
    ///
    /// # Safety
    /// As for [`arg`].
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn file(input: *const u8, input_len: usize) -> u64 {
        // SAFETY: the caller keeps its promise for the input.
        result(super::file(unsafe { arg(input, input_len) }))
    }

    /// [`super::judge`].
    ///
    /// # Safety
    /// As for [`arg`], for each of the three arguments.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn judge(
        input: *const u8,
        input_len: usize,
        export: *const u8,
        export_len: usize,
        describe: *const u8,
        describe_len: usize,
    ) -> u64 {
        // SAFETY: the caller keeps its promise for each argument.
        let (input, export, describe) = unsafe {
            (
                arg(input, input_len),
                arg(export, export_len),
                arg(describe, describe_len),
            )
        };
        result(super::judge(input, export, describe))
    }
}

#[cfg(test)]
mod tests;
