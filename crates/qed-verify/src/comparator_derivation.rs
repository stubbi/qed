//! Internal comparator preparation shared by the worker and the pinned verifier.

use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Write};
use std::path::Path;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::export::plain_name;

/// Leave room in the comparator's existing 1 GiB scratch volume and memory limit.
pub const MAX_BYTES: u64 = 256 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub sha256: String,
    pub bytes: u64,
}

impl Identity {
    pub fn of(bytes: &[u8]) -> Self {
        Self {
            sha256: hex::encode(Sha256::digest(bytes)),
            bytes: bytes.len() as u64,
        }
    }
}

/// Read and check the same bytes that will be transformed. Never parse a different read.
/// `universes` are the target's universe parameters when the theorem names its own otherwise
/// (ADR 0049), and empty when it does not.
pub fn derive(
    source: &Path,
    original: &Identity,
    from: &str,
    to: &str,
    universes: &[String],
) -> anyhow::Result<String> {
    anyhow::ensure!(
        original.bytes <= MAX_BYTES,
        "original export exceeds derivation limit"
    );
    let mut file = crate::pipeline::open_export(source).map_err(anyhow::Error::msg)?;
    anyhow::ensure!(
        file.metadata()?.len() == original.bytes,
        "original export size differs"
    );
    let mut bytes = vec![0; usize::try_from(original.bytes)?];
    file.read_exact(&mut bytes)?;
    let mut end = [0];
    anyhow::ensure!(
        file.read(&mut end)? == 0 && &Identity::of(&bytes) == original,
        "original export identity differs"
    );
    let text = String::from_utf8(bytes)?;
    crate::pipeline::rename_for_comparator_text(&text, from, to, universes)
}

/// The worker computes the expected bytes without writing a duplicate into the run's paths.
/// An oversized input or result keeps the established staged path.
pub fn trial(
    source: &Path,
    original: &Identity,
    from: &str,
    to: &str,
    universes: &[String],
) -> anyhow::Result<Option<Identity>> {
    if original.bytes > MAX_BYTES {
        return Ok(None);
    }
    let derived = derive(source, original, from, to, universes)?;
    let expected = Identity::of(derived.as_bytes());
    Ok((expected.bytes <= MAX_BYTES).then_some(expected))
}

/// Derive into this Job's private scratch only after verifying both identities.
pub fn derive_file(
    source: &Path,
    original: &Identity,
    from: &str,
    to: &str,
    universes: &[String],
    output: &Path,
    expected: &Identity,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        expected.bytes <= MAX_BYTES,
        "derived export exceeds derivation limit"
    );
    let derived = derive(source, original, from, to, universes)?;
    anyhow::ensure!(
        &Identity::of(derived.as_bytes()) == expected,
        "derived export identity differs"
    );
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(output)?;
    file.write_all(derived.as_bytes())?;
    drop(file);
    anyhow::ensure!(
        std::fs::metadata(output)?.len() == expected.bytes
            && crate::pipeline::file_sha256(output)? == expected.sha256,
        "written export identity differs"
    );
    Ok(())
}

/// The names of an export as the comparator's copy reads them. Two entries with the same parts
/// are one name, as in Lean; the spelling, parts joined by `.` and not quoted, is only for
/// finding the theorem by the name QED gives it and for messages.
pub(crate) struct Names {
    /// Each entry's spelling.
    spelled: Vec<String>,
    /// Each entry's name: the first entry with the same parts.
    same: Vec<u64>,
    /// Each entry's prefix and last part (`s` and a string, or `n` and a number), by name.
    parts: Vec<(u64, String)>,
    /// The first entry of each prefix and last part.
    by_parts: HashMap<(u64, String), u64>,
}

impl Default for Names {
    fn default() -> Names {
        Names {
            spelled: vec![String::new()],
            same: vec![0],
            parts: vec![(0, String::new())],
            by_parts: HashMap::new(),
        }
    }
}

impl Names {
    /// Note `v` if it is a name entry.
    pub(crate) fn note(&mut self, v: &Value) -> anyhow::Result<()> {
        let Some(i) = v.get("in").and_then(Value::as_u64) else {
            return Ok(());
        };
        anyhow::ensure!(i as usize == self.same.len(), "name indices out of order");
        let (pre, part, spelled) = if let Some(s) = v.get("str") {
            let pre = index(&s["pre"])?;
            let text = s["str"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("a name part is not a string"))?;
            let before = self
                .spelled(pre)
                .ok_or_else(|| anyhow::anyhow!("name {pre} is not defined before {i}"))?;
            let spelled = if before.is_empty() {
                text.to_string()
            } else {
                format!("{before}.{text}")
            };
            (pre, format!("s{text}"), spelled)
        } else {
            let pre = index(&v["num"]["pre"])?;
            let k = index(&v["num"]["i"])?;
            let before = self
                .spelled(pre)
                .ok_or_else(|| anyhow::anyhow!("name {pre} is not defined before {i}"))?;
            (pre, format!("n{k}"), format!("{before}.{k}"))
        };
        let key = (self.name_of(pre)?, part);
        let name = *self.by_parts.entry(key.clone()).or_insert(i);
        self.spelled.push(spelled);
        self.same.push(name);
        self.parts.push(key);
        Ok(())
    }

    /// The name of entry `i`: the first entry with its parts.
    pub(crate) fn name_of(&self, i: u64) -> anyhow::Result<u64> {
        self.same
            .get(i as usize)
            .copied()
            .ok_or_else(|| anyhow::anyhow!("name {i} is not in the export"))
    }

    pub(crate) fn spelled(&self, i: u64) -> Option<&str> {
        self.spelled.get(i as usize).map(String::as_str)
    }

    /// The string of name `n` when it has one part.
    fn one_part(&self, n: u64) -> Option<&str> {
        match self.parts.get(n as usize) {
            Some((0, part)) => part.strip_prefix('s'),
            _ => None,
        }
    }

    /// The name `pre` (a name's entry, 0 for none) followed by the string part `part`: the entry
    /// the export has for it, or a new entry appended to `out`.
    pub(crate) fn child(
        &mut self,
        pre: u64,
        part: &str,
        out: &mut Vec<String>,
    ) -> anyhow::Result<u64> {
        let key = (self.name_of(pre)?, format!("s{part}"));
        if let Some(&i) = self.by_parts.get(&key) {
            return Ok(i);
        }
        let i = self.same.len() as u64;
        out.push(json!({"in": i, "str": {"pre": pre, "str": part}}).to_string());
        let before = self.spelled(pre).unwrap_or("");
        self.spelled.push(if before.is_empty() {
            part.to_string()
        } else {
            format!("{before}.{part}")
        });
        self.same.push(i);
        self.parts.push(key.clone());
        self.by_parts.insert(key, i);
        Ok(i)
    }
}

/// The name entries a declaration line declares: every constant of an inductive block, or the one
/// constant of any other declaration.
pub(crate) fn declared_names(v: &Value) -> anyhow::Result<Vec<u64>> {
    if let Some(d) = v.get("inductive") {
        let mut out = Vec::new();
        for key in ["types", "ctors", "recs"] {
            for c in d[key].as_array().into_iter().flatten() {
                out.push(index(&c["name"])?);
            }
        }
        return Ok(out);
    }
    for kind in ["axiom", "def", "thm", "opaque", "quot"] {
        if let Some(d) = v.get(kind) {
            return Ok(vec![index(&d["name"])?]);
        }
    }
    Ok(vec![])
}

/// The level and expression lines of an export, by index, as the renaming reads them.
#[derive(Default)]
pub(crate) struct Entries<'a> {
    /// Index 0 is the level zero, which has no line.
    levels: Vec<&'a str>,
    exprs: Vec<&'a str>,
}

impl<'a> Entries<'a> {
    /// Note `line` (parsed as `v`) if it is a level or an expression.
    pub(crate) fn note(&mut self, v: &Value, line: &'a str) -> anyhow::Result<()> {
        if self.levels.is_empty() {
            self.levels.push("");
        }
        if let Some(i) = v.get("il").and_then(Value::as_u64) {
            anyhow::ensure!(
                i as usize == self.levels.len(),
                "level indices out of order"
            );
            self.levels.push(line);
        } else if let Some(i) = v.get("ie").and_then(Value::as_u64) {
            anyhow::ensure!(
                i as usize == self.exprs.len(),
                "expression indices out of order"
            );
            self.exprs.push(line);
        }
        Ok(())
    }

    fn level(&self, i: u64) -> anyhow::Result<Value> {
        let line = self
            .levels
            .get(i as usize)
            .filter(|_| i > 0)
            .ok_or_else(|| anyhow::anyhow!("level {i} is not in the export"))?;
        Ok(serde_json::from_str(line)?)
    }

    fn expr(&self, i: u64) -> anyhow::Result<Value> {
        let line = self
            .exprs
            .get(i as usize)
            .ok_or_else(|| anyhow::anyhow!("expression {i} is not in the export"))?;
        Ok(serde_json::from_str(line)?)
    }
}

/// The fields of an expression entry that are expressions, by its kind. `sort` and `const` refer to
/// levels; `bvar`, `natVal` and `strVal` to nothing.
const EXPR_PARTS: [(&str, &[&str]); 9] = [
    ("app", &["fn", "arg"]),
    ("lam", &["type", "body"]),
    ("forallE", &["type", "body"]),
    ("letE", &["type", "value", "body"]),
    ("proj", &["struct"]),
    ("mdata", &["expr"]),
    ("bvar", &[]),
    ("natVal", &[]),
    ("strVal", &[]),
];

fn index(v: &Value) -> anyhow::Result<u64> {
    v.as_u64()
        .ok_or_else(|| anyhow::anyhow!("an index is not a number"))
}

/// The expressions and the levels an expression entry refers to.
fn parts(v: &Value) -> anyhow::Result<(Vec<u64>, Vec<u64>)> {
    if let Some(l) = v.get("sort") {
        return Ok((vec![], vec![index(l)?]));
    }
    if let Some(c) = v.get("const") {
        let us = c["us"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("const us is not an array"))?;
        return Ok((vec![], us.iter().map(index).collect::<Result<_, _>>()?));
    }
    for (kind, fields) in EXPR_PARTS {
        if let Some(x) = v.get(kind) {
            let exprs = fields
                .iter()
                .map(|f| index(&x[*f]))
                .collect::<Result<_, _>>()?;
            return Ok((exprs, vec![]));
        }
    }
    anyhow::bail!("unknown expression entry")
}

/// Rename the universe parameters of the theorem `decl` (its `thm` line) to `to`, in order, in its
/// type and its proof, for `lake comparator`, which compares them by name (ADR 0049). Existing
/// lines stay as they are: other declarations share them. The names, levels and expressions that
/// change are appended to `out` as new lines after the last of each (in `names` and `entries`),
/// and `decl` points at them. Parameters are matched by name, never by spelling, and each target
/// name is a one-part name. Nothing changes when the theorem already has these names.
pub(crate) fn rename_universes(
    decl: &mut Value,
    to: &[String],
    names: &mut Names,
    entries: &Entries<'_>,
    out: &mut Vec<String>,
) -> anyhow::Result<()> {
    let thm = decl
        .get_mut("thm")
        .ok_or_else(|| anyhow::anyhow!("the declaration is not a theorem"))?;
    let own: Vec<u64> = thm["levelParams"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("levelParams is not an array"))?
        .iter()
        .map(|n| index(n).and_then(|i| names.name_of(i)))
        .collect::<anyhow::Result<_>>()?;
    let spelled: Vec<&str> = own
        .iter()
        .map(|&n| names.spelled(n).unwrap_or(""))
        .collect();
    anyhow::ensure!(
        own.len() == to.len(),
        "the theorem has universe parameters {spelled:?}, the target {to:?}"
    );
    // A theorem that already has the target's names: one-part names spelled as the target spells
    // them.
    if own
        .iter()
        .zip(to)
        .all(|(&n, u)| names.one_part(n) == Some(u.as_str()))
    {
        return Ok(());
    }
    anyhow::ensure!(
        own.iter().collect::<BTreeSet<_>>().len() == own.len()
            && to.iter().collect::<BTreeSet<_>>().len() == to.len(),
        "a universe parameter is named twice"
    );
    // Only one plain part on either side (ADR 0049). QED's parser spells such a name like no
    // other; this reader is not asked to, because it tells names apart by their parts.
    for (&n, s) in own.iter().zip(&spelled) {
        anyhow::ensure!(
            names.one_part(n).is_some_and(plain_name),
            "the universe parameter {s:?} is not one plain name"
        );
    }
    if let Some(u) = to.iter().find(|u| !plain_name(u)) {
        anyhow::bail!("the universe parameter {u:?} is not one plain name");
    }
    let mut params = Vec::new();
    for u in to {
        params.push(names.child(0, u, out)?);
    }
    let rename: HashMap<u64, u64> = own.iter().copied().zip(params.iter().copied()).collect();
    // What the type and the proof reach.
    let roots = [index(&thm["type"])?, index(&thm["value"])?];
    let mut exprs: BTreeSet<u64> = BTreeSet::new();
    let mut levels: BTreeSet<u64> = BTreeSet::new();
    let mut stack: Vec<u64> = roots.to_vec();
    while let Some(e) = stack.pop() {
        if exprs.insert(e) {
            let (es, ls) = parts(&entries.expr(e)?)?;
            stack.extend(es);
            levels.extend(ls.into_iter().filter(|&l| l > 0));
        }
    }
    let mut stack: Vec<u64> = levels.iter().copied().collect();
    while let Some(l) = stack.pop() {
        let v = entries.level(l)?;
        for key in ["succ", "max", "imax"] {
            let below: Vec<u64> = match v.get(key) {
                Some(Value::Array(ab)) => ab.iter().map(index).collect::<Result<_, _>>()?,
                Some(a) => vec![index(a)?],
                None => continue,
            };
            for b in below.into_iter().filter(|&b| b > 0) {
                if levels.insert(b) {
                    stack.push(b);
                }
            }
        }
    }
    // New lines in index order, so each comes after the lines it refers to.
    let mut new_level: HashMap<u64, u64> = HashMap::new();
    let mut next_level = entries.levels.len().max(1) as u64;
    for &l in &levels {
        let mut v = entries.level(l)?;
        let mut changed = false;
        if let Some(n) = v.get("param") {
            let n = index(n)?;
            let Some(&to) = rename.get(&names.name_of(n)?) else {
                anyhow::bail!(
                    "the theorem mentions the universe parameter {}, which it does not declare",
                    names.spelled(n).unwrap_or("")
                );
            };
            v["param"] = json!(to);
            changed = true;
        }
        for key in ["succ", "max", "imax"] {
            match v.get_mut(key) {
                Some(Value::Array(ab)) => {
                    for x in ab.iter_mut() {
                        if let Some(&y) = new_level.get(&index(x)?) {
                            *x = json!(y);
                            changed = true;
                        }
                    }
                }
                Some(x) => {
                    if let Some(&y) = new_level.get(&index(x)?) {
                        *x = json!(y);
                        changed = true;
                    }
                }
                None => {}
            }
        }
        if changed {
            v["il"] = json!(next_level);
            out.push(v.to_string());
            new_level.insert(l, next_level);
            next_level += 1;
        }
    }
    let mut new_expr: HashMap<u64, u64> = HashMap::new();
    let mut next_expr = entries.exprs.len() as u64;
    for &e in &exprs {
        let mut v = entries.expr(e)?;
        let mut changed = false;
        let mut swap = |x: &mut Value, map: &HashMap<u64, u64>| -> anyhow::Result<()> {
            if let Some(&y) = map.get(&index(x)?) {
                *x = json!(y);
                changed = true;
            }
            Ok(())
        };
        if let Some(l) = v.get_mut("sort") {
            swap(l, &new_level)?;
        } else if let Some(Value::Array(us)) = v.get_mut("const").and_then(|c| c.get_mut("us")) {
            for u in us.iter_mut() {
                swap(u, &new_level)?;
            }
        } else {
            for (kind, fields) in EXPR_PARTS {
                if let Some(x) = v.get_mut(kind) {
                    for f in fields {
                        swap(&mut x[*f], &new_expr)?;
                    }
                    break;
                }
            }
        }
        if changed {
            v["ie"] = json!(next_expr);
            out.push(v.to_string());
            new_expr.insert(e, next_expr);
            next_expr += 1;
        }
    }
    let moved = |e: u64| new_expr.get(&e).copied().unwrap_or(e);
    thm["levelParams"] = json!(params);
    thm["type"] = json!(moved(roots[0]));
    thm["value"] = json!(moved(roots[1]));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_over_the_trial_bound_keeps_the_staged_path() {
        let oversized = Identity {
            sha256: String::new(),
            bytes: MAX_BYTES + 1,
        };
        assert_eq!(
            trial(Path::new("not-read"), &oversized, "S", "T", &[]).unwrap(),
            None
        );
    }

    #[test]
    fn derivation_matches_the_existing_rename_and_executes_only_after_checking() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("solution.ndjson");
        std::fs::write(&source, b"{\"in\":1,\"str\":{\"pre\":0,\"str\":\"S\"}}\n{\"thm\":{\"name\":1,\"all\":[1],\"type\":1,\"value\":1}}\n").unwrap();
        let legacy = tmp.path().join("legacy.ndjson");
        crate::pipeline::rename_for_comparator(&source, &legacy, "S", "Topic.T", &[]).unwrap();
        let original = Identity::of(&std::fs::read(&source).unwrap());
        let derived = derive(&source, &original, "S", "Topic.T", &[]).unwrap();
        let expected = Identity::of(&std::fs::read(&legacy).unwrap());
        assert_eq!(Identity::of(derived.as_bytes()), expected);
        let output = tmp.path().join("new.ndjson");
        derive_file(&source, &original, "S", "Topic.T", &[], &output, &expected).unwrap();
        assert_eq!(
            std::fs::read(&output).unwrap(),
            std::fs::read(&legacy).unwrap()
        );
        let other = Identity::of(b"different ordinary export");
        let unmade = tmp.path().join("unmade.ndjson");
        assert!(derive_file(&source, &other, "S", "Topic.T", &[], &unmade, &expected).is_err());
        assert!(!unmade.exists());
        assert!(derive_file(&source, &original, "S", "Topic.T", &[], &unmade, &other).is_err());
        assert!(!unmade.exists());
    }
    /// `t.{a, b}` of type `K.{a+1, imax b a} → Sort (max (a+1) b)` and proof `fun x => x`, and
    /// `Other.{a, b}`, which shares its type's lines.
    fn polymorphic(theorem: &str, a: &str, b: &str) -> String {
        format!(
            r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"K"}}}}
{{"in":2,"str":{{"pre":0,"str":"{a}"}}}}
{{"in":3,"str":{{"pre":0,"str":"{b}"}}}}
{{"in":4,"str":{{"pre":0,"str":"{theorem}"}}}}
{{"in":5,"str":{{"pre":0,"str":"x"}}}}
{{"in":6,"str":{{"pre":0,"str":"Other"}}}}
{{"il":1,"param":2}}
{{"il":2,"param":3}}
{{"il":3,"succ":1}}
{{"il":4,"max":[3,2]}}
{{"il":5,"imax":[2,1]}}
{{"ie":0,"sort":4}}
{{"axiom":{{"name":1,"levelParams":[2,3],"type":0,"isUnsafe":false}}}}
{{"ie":1,"const":{{"name":1,"us":[3,5]}}}}
{{"ie":2,"bvar":0}}
{{"ie":3,"forallE":{{"name":5,"type":1,"body":0,"binderInfo":"default"}}}}
{{"ie":4,"lam":{{"name":5,"type":1,"body":2,"binderInfo":"default"}}}}
{{"ie":5,"mdata":{{"expr":4,"data":{{}}}}}}
{{"thm":{{"name":4,"levelParams":[2,3],"type":3,"value":5,"all":[4]}}}}
{{"thm":{{"name":6,"levelParams":[2,3],"type":3,"value":4,"all":[6]}}}}
"#
        )
    }

    fn parsed(text: &str) -> crate::export::Export {
        crate::export::Export::parse(text.as_bytes(), crate::export::Limits::default()).unwrap()
    }

    /// `lake comparator` compares universe parameters by name, so its copy of a theorem takes the
    /// target's (ADR 0049), in its type and its proof. Lines other declarations share stay.
    #[test]
    fn the_comparators_copy_takes_the_targets_universe_names() {
        let target = parsed(&polymorphic("T", "u", "v"));
        let t = &target.consts[target.index_of("T").unwrap()];
        let uv = ["u".to_string(), "v".to_string()];
        for (a, b) in [("u_1", "u_2"), ("v", "u"), ("v", "w")] {
            let source = polymorphic("S", a, b);
            let copy = crate::pipeline::rename_for_comparator_text(&source, "S", "T", &uv).unwrap();
            let copy = parsed(&copy);
            let c = &copy.consts[copy.index_of("T").unwrap()];
            assert_eq!(c.level_params, uv, "{a} {b}");
            assert_eq!(copy.type_hash(c), target.type_hash(t), "{a} {b}");
            assert_eq!(copy.value_hash(c), target.value_hash(t), "{a} {b}");
            let before = parsed(&source);
            for name in ["K", "Other"] {
                let (x, y) = (before.index_of(name).unwrap(), copy.index_of(name).unwrap());
                assert_eq!(before.local_hash(x), copy.local_hash(y), "{name}");
            }
        }
        // The target's own names, or none: the copy is the one QED made before ADR 0049.
        let source = polymorphic("S", "u", "v");
        let renamed = crate::pipeline::rename_for_comparator_text(&source, "S", "T", &uv).unwrap();
        let plain = crate::pipeline::rename_for_comparator_text(&source, "S", "T", &[]).unwrap();
        assert_eq!(renamed, plain);
        // What the pair check rejects is not renamed either.
        let source = polymorphic("S", "u_1", "u_2");
        for bad in [
            vec!["u".to_string()],
            vec!["u".into(), "u".into()],
            vec!["u.v".into(), "w".into()],
            vec!["«u»".into(), "w".into()],
        ] {
            assert!(
                crate::pipeline::rename_for_comparator_text(&source, "S", "T", &bad).is_err(),
                "{bad:?}"
            );
        }
        for (a, b) in [("x.y", "v"), ("1a", "v")] {
            let unusual = polymorphic("S", a, b);
            let e =
                crate::pipeline::rename_for_comparator_text(&unusual, "S", "T", &uv).unwrap_err();
            assert!(e.to_string().contains("not one plain name"), "{a}: {e}");
        }
        let undeclared = source.replace(r#"{"il":2,"param":3}"#, r#"{"il":2,"param":5}"#);
        let e =
            crate::pipeline::rename_for_comparator_text(&undeclared, "S", "T", &uv).unwrap_err();
        assert!(e.to_string().contains("does not declare"), "{e}");
    }

    /// Lean names auxiliary declarations under the target (`T.match_1` for a `match` in its
    /// statement), so an honest solution's export holds the name `T`. The copy names the theorem
    /// with that entry. Only a declaration already named `T` stops the copy.
    #[test]
    fn the_copy_takes_the_targets_name_unless_something_declares_it() {
        let export = |also: &str| {
            format!(
                r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"T"}}}}
{{"in":2,"str":{{"pre":1,"str":"match_1"}}}}
{{"in":3,"str":{{"pre":0,"str":"S"}}}}
{{"ie":0,"sort":0}}
{{"axiom":{{"name":2,"levelParams":[],"type":0,"isUnsafe":false}}}}
{also}{{"ie":1,"const":{{"name":2,"us":[]}}}}
{{"thm":{{"name":3,"levelParams":[],"type":1,"value":1,"all":[3]}}}}
"#
            )
        };
        let copy = crate::pipeline::rename_for_comparator_text(&export(""), "S", "T", &[]).unwrap();
        assert!(!copy.contains(r#""in":4"#), "{copy}");
        let copy = parsed(&copy);
        let t = copy.index_of("T").unwrap();
        assert_eq!(copy.consts[t].kind, crate::export::Kind::Thm);
        assert!(copy.index_of("T.match_1").is_some());
        for declares in [
            r#"{"axiom":{"name":1,"levelParams":[],"type":0,"isUnsafe":false}}"#,
            r#"{"def":{"name":1,"levelParams":[],"type":0,"value":0,"hints":"opaque","safety":"safe","all":[1]}}"#,
            r#"{"inductive":{"types":[{"name":2,"levelParams":[],"type":0,"numParams":0,"numIndices":0,"numNested":0,"isRec":false,"isReflexive":false,"isUnsafe":false,"ctors":[1]}],"ctors":[{"name":1,"levelParams":[],"type":0,"induct":2,"cidx":0,"numParams":0,"numFields":0,"isUnsafe":false}],"recs":[]}}"#,
        ] {
            let e = crate::pipeline::rename_for_comparator_text(
                &export(&format!("{declares}\n")),
                "S",
                "T",
                &[],
            )
            .unwrap_err();
            assert!(
                e.to_string().contains("already declares T"),
                "{declares}: {e}"
            );
        }
    }

    /// The copy tells names apart by their parts, as Lean does. `«».u_1` (an empty part, then
    /// `u_1`) is not the declared `u_1`, and the entry `«».u` is not the target's `u`.
    #[test]
    fn the_copy_reads_names_by_their_parts() {
        let export = |value: u32| {
            format!(
                r#"{{"meta":{{"exporter":{{"name":"lean4export","version":"3.1.0"}},"format":{{"version":"3.1.0"}},"lean":{{"githash":"x","version":"4.33.1"}}}}}}
{{"in":1,"str":{{"pre":0,"str":"x"}}}}
{{"in":2,"str":{{"pre":0,"str":"u_1"}}}}
{{"in":3,"str":{{"pre":0,"str":"S"}}}}
{{"in":4,"str":{{"pre":0,"str":""}}}}
{{"in":5,"str":{{"pre":4,"str":"u_1"}}}}
{{"in":6,"str":{{"pre":4,"str":"u"}}}}
{{"il":1,"param":2}}
{{"il":2,"param":5}}
{{"ie":0,"sort":1}}
{{"ie":1,"forallE":{{"name":1,"type":0,"body":0,"binderInfo":"default"}}}}
{{"ie":2,"sort":2}}
{{"ie":3,"lam":{{"name":1,"type":2,"body":0,"binderInfo":"default"}}}}
{{"thm":{{"name":3,"levelParams":[2],"type":1,"value":{value},"all":[3]}}}}
"#
            )
        };
        let u = ["u".to_string()];
        let e = crate::pipeline::rename_for_comparator_text(&export(3), "S", "T", &u).unwrap_err();
        assert!(e.to_string().contains("does not declare"), "{e}");
        let copy =
            parsed(&crate::pipeline::rename_for_comparator_text(&export(0), "S", "T", &u).unwrap());
        let t = copy.index_of("T").unwrap();
        assert_eq!(copy.consts[t].level_params, u);
    }
}
