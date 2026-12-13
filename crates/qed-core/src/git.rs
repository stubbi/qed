//! Git objects as QED's trusted side reads them. It hashes every object itself and follows only an
//! id that names an object hashing to it, so what it reads from a commit cannot differ from what
//! the commit's id names. Nothing here runs git. Publication uses it to confirm that a public
//! repository holds a batch item's files at a commit (ADR 0045).
//!
//! What it reads is bounded ([`LIMITS`]) so that the worker, which runs it, stays within its
//! memory: the tree bytes, the entries followed, each path's length, and the paths it keeps.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::io::{BufRead, Read};

use sha1::{Digest, Sha1};

/// Whether `s` is a git object id as QED stores it: 40 lowercase hexadecimal digits.
pub fn is_object_id(s: &str) -> bool {
    s.len() == 40
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// The id git gives an object of `kind` (`blob`, `tree`, `commit`) with `content`: the SHA-1 of
/// `<kind> <length>\0` followed by the content.
pub fn object_id(kind: &str, content: &[u8]) -> String {
    hex::encode(raw_object_id(kind, content))
}

fn raw_object_id(kind: &str, content: &[u8]) -> [u8; 20] {
    let mut h = Sha1::new();
    h.update(format!("{kind} {}\0", content.len()).as_bytes());
    h.update(content);
    h.finalize().into()
}

/// The id of a file with these bytes.
pub fn blob_id(content: &[u8]) -> String {
    object_id("blob", content)
}

fn parse_id(s: &str) -> Option<[u8; 20]> {
    if !is_object_id(s) {
        return None;
    }
    let mut id = [0u8; 20];
    hex::decode_to_slice(s, &mut id).ok()?;
    Some(id)
}

/// How much of a commit's trees the trusted side reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Bytes of the object list that holds the trees, headers included.
    pub tree_bytes: usize,
    /// Tree entries followed, of every kind.
    pub entries: usize,
    /// The longest path, in bytes.
    pub path_bytes: usize,
    /// Paths kept, and their bytes together; directories waiting to be read count too.
    pub kept_paths: usize,
    pub kept_path_bytes: usize,
}

/// The bounds of a publication source check. Left to Solve's commit of 13 Dec 2026 has 8.9 MB of
/// trees and 149,729 files, 68,362 of them proofs; these bounds are about seven times that. The
/// worker runs with 1536 MiB, and a walk at these bounds peaks well below that (the tests measure
/// it).
pub const LIMITS: Limits = Limits {
    tree_bytes: 64 << 20,
    entries: 2_000_000,
    path_bytes: 4096,
    kept_paths: 1_000_000,
    kept_path_bytes: 64 << 20,
};

/// Why a set of objects does not describe the commit it should.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ObjectError {
    /// The commit object does not hash to the commit asked for.
    CommitMismatch,
    /// The commit object's first line names no tree.
    NoTree,
    /// The batch output cannot be read as `git cat-file --batch` writes it.
    Batch(String),
    /// An object does not hash to the id it was given under.
    Mismatch(String),
    /// A tree the walk reached is not among the objects.
    MissingTree(String),
    /// A tree object cannot be read.
    Tree(String),
    /// More than [`Limits`] allow.
    TooLarge(String),
}

impl fmt::Display for ObjectError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CommitMismatch => write!(f, "the commit object does not hash to the commit"),
            Self::NoTree => write!(f, "the commit object names no tree"),
            Self::Batch(why) => write!(f, "the object list cannot be read: {why}"),
            Self::Mismatch(id) => write!(f, "object {id} does not hash to its id"),
            Self::MissingTree(path) => write!(f, "the tree of {path} is missing"),
            Self::Tree(why) => write!(f, "a tree object cannot be read: {why}"),
            Self::TooLarge(why) => write!(f, "the commit is larger than QED reads: {why}"),
        }
    }
}

impl std::error::Error for ObjectError {}

/// The root tree of `commit`, read from its object `content` after checking that the object hashes
/// to `commit`. Git writes `tree <id>` as the first line of every commit object.
pub fn commit_tree(commit: &str, content: &[u8]) -> Result<String, ObjectError> {
    if object_id("commit", content) != commit {
        return Err(ObjectError::CommitMismatch);
    }
    let line = content.split(|b| *b == b'\n').next().unwrap_or_default();
    let tree = line
        .strip_prefix(b"tree ")
        .and_then(|t| std::str::from_utf8(t).ok())
        .filter(|t| is_object_id(t))
        .ok_or(ObjectError::NoTree)?;
    Ok(tree.to_string())
}

/// Tree objects by id, each of which hashes to its id.
#[derive(Debug, Default)]
pub struct Trees(HashMap<[u8; 20], Vec<u8>>);

impl Trees {
    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The longest header `git cat-file --batch` writes: an id, a type and a size.
const MAX_HEADER: u64 = 128;

/// The trees of `git cat-file --batch` output, read from `out` as it streams: `<id> <type>
/// <size>\n<content>\n` for each object, `<id> missing\n` for one git lacks. Each object must hash
/// to its id, and only trees are kept, once each. At most `max_bytes` are read, headers included.
pub fn read_trees<R: BufRead>(mut out: R, max_bytes: usize) -> Result<Trees, ObjectError> {
    let io = |e: std::io::Error| ObjectError::Batch(e.to_string());
    let mut trees = HashMap::new();
    let mut total = 0usize;
    let mut header = Vec::new();
    loop {
        header.clear();
        if (&mut out)
            .take(MAX_HEADER)
            .read_until(b'\n', &mut header)
            .map_err(io)?
            == 0
        {
            return Ok(Trees(trees));
        }
        total = total.saturating_add(header.len());
        if total > max_bytes {
            return Err(ObjectError::TooLarge(format!(
                "its trees exceed {max_bytes} bytes"
            )));
        }
        if header.pop() != Some(b'\n') {
            return Err(ObjectError::Batch("a header has no end".into()));
        }
        let header = std::str::from_utf8(&header)
            .map_err(|_| ObjectError::Batch("a header is not text".into()))?;
        let parts: Vec<&str> = header.split(' ').collect();
        let (id, kind, size) = match parts.as_slice() {
            [id, "missing"] if is_object_id(id) => continue,
            [id, kind, size] => match (parse_id(id), size.parse::<usize>()) {
                (Some(raw), Ok(size)) => (raw, *kind, size),
                _ => return Err(ObjectError::Batch(format!("unexpected header {header:?}"))),
            },
            _ => return Err(ObjectError::Batch(format!("unexpected header {header:?}"))),
        };
        total = total.saturating_add(size).saturating_add(1);
        if total > max_bytes {
            return Err(ObjectError::TooLarge(format!(
                "its trees exceed {max_bytes} bytes"
            )));
        }
        let mut content = vec![0u8; size];
        let mut end = [0u8; 1];
        if out.read_exact(&mut content).is_err()
            || out.read_exact(&mut end).is_err()
            || end != *b"\n"
        {
            return Err(ObjectError::Batch(format!(
                "{} is cut short",
                hex::encode(id)
            )));
        }
        if raw_object_id(kind, &content) != id {
            return Err(ObjectError::Mismatch(hex::encode(id)));
        }
        if kind == "tree" {
            trees.entry(id).or_insert(content);
        }
    }
}

/// One entry of a tree object, borrowed from its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TreeEntry<'a> {
    /// The mode git writes, read as octal: `0o40000` a tree, `0o100644` or `0o100755` a file,
    /// `0o120000` a symbolic link, `0o160000` a submodule.
    pub mode: u32,
    pub name: &'a [u8],
    pub id: [u8; 20],
}

/// The entries of a tree object: `<mode> <name>\0` and the 20 bytes of the id, one after another.
pub fn parse_tree(content: &[u8]) -> impl Iterator<Item = Result<TreeEntry<'_>, ObjectError>> {
    let mut rest = content;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let entry = (|| {
            let space = rest
                .iter()
                .position(|b| *b == b' ')
                .ok_or_else(|| ObjectError::Tree("an entry has no mode".into()))?;
            let mode = std::str::from_utf8(&rest[..space])
                .ok()
                .filter(|m| !m.is_empty() && m.len() <= 6)
                .and_then(|m| u32::from_str_radix(m, 8).ok())
                .ok_or_else(|| ObjectError::Tree("an entry's mode is not octal".into()))?;
            let after = &rest[space + 1..];
            let nul = after
                .iter()
                .position(|b| *b == 0)
                .ok_or_else(|| ObjectError::Tree("an entry's name has no end".into()))?;
            let (name, after) = (&after[..nul], &after[nul + 1..]);
            let id: [u8; 20] = after
                .get(..20)
                .and_then(|id| id.try_into().ok())
                .ok_or_else(|| ObjectError::Tree("an entry's id is cut short".into()))?;
            rest = &after[20..];
            Ok(TreeEntry { mode, name, id })
        })();
        if entry.is_err() {
            rest = &[];
        }
        Some(entry)
    })
}

/// What a commit's trees hold, by path from the repository's root: the paths the walk was asked to
/// keep, and counts of the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Each kept regular file and its blob id.
    pub files: BTreeMap<String, String>,
    /// Kept paths that are symbolic links: never read as files.
    pub links: BTreeSet<String>,
    /// Kept paths that are submodules: commits of another repository, never read.
    pub submodules: BTreeSet<String>,
    /// Regular files not kept.
    pub other_files: usize,
    /// Links and submodules not kept.
    pub other_entries: usize,
    /// Entries whose names QED does not read as a path part: not UTF-8, empty, `.`, `..` or
    /// containing `/` or `\`.
    pub unsafe_names: usize,
}

impl Snapshot {
    /// Every regular file of the commit, kept or not.
    pub fn file_count(&self) -> usize {
        self.files.len() + self.other_files
    }
}

/// The most levels of directories QED follows.
const MAX_DEPTH: usize = 64;

/// Walk the trees from `root`, keeping the paths `keep` names. Every tree the walk reaches must be
/// in `trees`, which [`read_trees`] filled with objects that hash to their ids, so the walk lists
/// exactly what the root tree's id names. A tree's bytes are dropped once its last path was read.
/// Anything past `limits` is [`ObjectError::TooLarge`].
pub fn walk(
    root: &str,
    trees: Trees,
    limits: &Limits,
    keep: &dyn Fn(&str) -> bool,
) -> Result<Snapshot, ObjectError> {
    let mut trees = trees.0;
    let root_id =
        parse_id(root).ok_or_else(|| ObjectError::Tree("the root id is invalid".into()))?;
    let mut named = visits(root_id, &trees, limits)?;
    let too_large = |why: String| Err(ObjectError::TooLarge(why));
    let mut snapshot = Snapshot::default();
    let mut entries = 0usize;
    // Kept paths and directories waiting on the stack, and their bytes.
    let (mut kept, mut kept_bytes) = (0usize, 0usize);
    let mut stack: Vec<(String, [u8; 20], usize)> = vec![(String::new(), root_id, 0)];
    while let Some((dir, id, depth)) = stack.pop() {
        kept -= usize::from(!dir.is_empty());
        kept_bytes -= dir.len();
        let missing = || {
            ObjectError::MissingTree(if dir.is_empty() {
                "/".into()
            } else {
                dir.clone()
            })
        };
        let left = named.get_mut(&id).map(|n| {
            *n = n.saturating_sub(1);
            *n
        });
        let owned;
        let content: &[u8] = if left == Some(0) {
            owned = trees.remove(&id).ok_or_else(missing)?;
            &owned
        } else {
            trees.get(&id).ok_or_else(missing)?
        };
        let mut seen = BTreeSet::new();
        for entry in parse_tree(content) {
            let entry = entry?;
            entries += 1;
            if entries > limits.entries {
                return too_large(format!("it has more than {} entries", limits.entries));
            }
            if !seen.insert(entry.name) {
                return Err(ObjectError::Tree(format!("{dir:?} names an entry twice")));
            }
            let Some(name) = std::str::from_utf8(entry.name)
                .ok()
                .filter(|n| !n.is_empty() && *n != "." && *n != ".." && !n.contains(['/', '\\']))
            else {
                snapshot.unsafe_names += 1;
                continue;
            };
            let path = if dir.is_empty() {
                name.to_string()
            } else {
                format!("{dir}/{name}")
            };
            if path.len() > limits.path_bytes {
                return too_large(format!("a path is longer than {} bytes", limits.path_bytes));
            }
            let kind = match entry.mode {
                0o40000 => {
                    if depth + 1 > MAX_DEPTH {
                        return too_large(format!("{path} is deeper than {MAX_DEPTH} directories"));
                    }
                    None
                }
                0o100644 | 0o100755 | 0o100664 => Some(Kind::File),
                0o120000 => Some(Kind::Link),
                0o160000 => Some(Kind::Submodule),
                other => {
                    return Err(ObjectError::Tree(format!(
                        "{path} has the unknown mode {other:o}"
                    )));
                }
            };
            let keep_it = kind.is_none() || keep(&path);
            if !keep_it {
                match kind {
                    Some(Kind::File) => snapshot.other_files += 1,
                    _ => snapshot.other_entries += 1,
                }
                continue;
            }
            kept += 1;
            kept_bytes += path.len();
            if kept > limits.kept_paths || kept_bytes > limits.kept_path_bytes {
                return too_large(format!(
                    "it has more than {} paths QED keeps, or more than {} bytes of them",
                    limits.kept_paths, limits.kept_path_bytes
                ));
            }
            match kind {
                None => stack.push((path, entry.id, depth + 1)),
                Some(Kind::File) => {
                    snapshot.files.insert(path, hex::encode(entry.id));
                }
                Some(Kind::Link) => {
                    snapshot.links.insert(path);
                }
                Some(Kind::Submodule) => {
                    snapshot.submodules.insert(path);
                }
            }
        }
    }
    Ok(snapshot)
}

enum Kind {
    File,
    Link,
    Submodule,
}

/// How many times [`walk`] reads each tree: once for every path to it, so that a tree two
/// directories hold, and every tree inside it, is read under each. Counted by the same walk without
/// paths, within the same bounds on entries and depth; a tree it cannot find is left for the walk
/// to report.
fn visits(
    root: [u8; 20],
    trees: &HashMap<[u8; 20], Vec<u8>>,
    limits: &Limits,
) -> Result<HashMap<[u8; 20], usize>, ObjectError> {
    let mut visits: HashMap<[u8; 20], usize> = HashMap::new();
    let mut entries = 0usize;
    let mut stack = vec![(root, 0usize)];
    while let Some((id, depth)) = stack.pop() {
        *visits.entry(id).or_default() += 1;
        let Some(content) = trees.get(&id) else {
            continue;
        };
        for entry in parse_tree(content) {
            let entry = entry?;
            entries += 1;
            if entries > limits.entries {
                return Err(ObjectError::TooLarge(format!(
                    "it has more than {} entries",
                    limits.entries
                )));
            }
            if entry.mode == 0o40000 && depth < MAX_DEPTH {
                stack.push((entry.id, depth + 1));
            }
        }
    }
    Ok(visits)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(entries: &[(&str, &str, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (mode, name, id) in entries {
            out.extend_from_slice(format!("{mode} {name}\0").as_bytes());
            out.extend_from_slice(&hex::decode(id).unwrap());
        }
        out
    }

    fn batch(objects: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (kind, content) in objects {
            out.extend_from_slice(
                format!("{} {kind} {}\n", object_id(kind, content), content.len()).as_bytes(),
            );
            out.extend_from_slice(content);
            out.push(b'\n');
        }
        out
    }

    fn all(_: &str) -> bool {
        true
    }

    fn lean(path: &str) -> bool {
        path.ends_with(".lean")
    }

    #[test]
    fn object_ids_are_those_git_computes() {
        // `printf 'hello\n' | git hash-object --stdin`, and git's empty tree.
        assert_eq!(
            blob_id(b"hello\n"),
            "ce013625030ba8dba906f756967f9e9ca394464a"
        );
        assert_eq!(
            object_id("tree", b""),
            "4b825dc642cb6eb9a060e54bf8d69288fbee4904"
        );
        assert!(is_object_id(&blob_id(b"")));
        assert!(!is_object_id(&"A".repeat(40)));
    }

    #[test]
    fn a_walk_lists_what_the_root_names_and_nothing_else() {
        let proof = blob_id(b"theorem t : True := trivial\n");
        let sub = tree(&[("100644", "x.lean", &proof)]);
        let sub_id = object_id("tree", &sub);
        let root = tree(&[
            ("100644", "LICENSE", &blob_id(b"MIT")),
            ("40000", "proofs", &sub_id),
            ("120000", "link.lean", &blob_id(b"proofs/x.lean")),
            ("160000", "vendored", &"a".repeat(40)),
        ]);
        let root_id = object_id("tree", &root);
        let objects = batch(&[("tree", &root), ("tree", &sub)]);
        let snap = walk(
            &root_id,
            read_trees(&objects[..], 1 << 20).unwrap(),
            &LIMITS,
            &all,
        )
        .unwrap();
        assert_eq!(snap.files["proofs/x.lean"], proof);
        assert!(snap.files.contains_key("LICENSE"));
        assert!(snap.links.contains("link.lean") && !snap.files.contains_key("link.lean"));
        assert!(snap.submodules.contains("vendored"));
        // A tree the root names but the objects lack is an error, never an empty directory.
        let only_root = batch(&[("tree", &root)]);
        assert_eq!(
            walk(
                &root_id,
                read_trees(&only_root[..], 1 << 20).unwrap(),
                &LIMITS,
                &all
            ),
            Err(ObjectError::MissingTree("proofs".into()))
        );
        let few = Limits {
            entries: 2,
            ..LIMITS
        };
        assert!(matches!(
            walk(
                &root_id,
                read_trees(&objects[..], 1 << 20).unwrap(),
                &few,
                &all
            ),
            Err(ObjectError::TooLarge(_))
        ));
    }

    #[test]
    fn a_walk_keeps_only_what_it_is_asked_to_and_counts_the_rest() {
        let id = blob_id(b"x");
        let sub = tree(&[
            ("100644", "a.lean", &id),
            ("100644", "b.txt", &id),
            ("120000", "c.lean", &id),
            ("120000", "d", &id),
        ]);
        let root = tree(&[
            ("100644", "README", &id),
            ("40000", "p", &object_id("tree", &sub)),
        ]);
        let objects = batch(&[("tree", &root), ("tree", &sub)]);
        let snap = walk(
            &object_id("tree", &root),
            read_trees(&objects[..], 1 << 20).unwrap(),
            &LIMITS,
            &lean,
        )
        .unwrap();
        assert_eq!(snap.files.keys().collect::<Vec<_>>(), ["p/a.lean"]);
        assert_eq!(snap.links.iter().collect::<Vec<_>>(), ["p/c.lean"]);
        assert_eq!((snap.other_files, snap.other_entries), (2, 1));
        assert_eq!(snap.file_count(), 3);
    }

    /// Two directories that hold the same tree are both read, though the tree's bytes are kept
    /// only until the last of them.
    #[test]
    fn a_tree_held_by_two_directories_is_read_for_both() {
        let id = blob_id(b"x");
        let sub = tree(&[("100644", "a.lean", &id)]);
        let sub_id = object_id("tree", &sub);
        let root = tree(&[("40000", "one", &sub_id), ("40000", "two", &sub_id)]);
        let objects = batch(&[("tree", &root), ("tree", &sub), ("tree", &sub)]);
        let trees = read_trees(&objects[..], 1 << 20).unwrap();
        assert_eq!(trees.len(), 2);
        let snap = walk(&object_id("tree", &root), trees, &LIMITS, &lean).unwrap();
        assert_eq!(
            snap.files.keys().collect::<Vec<_>>(),
            ["one/a.lean", "two/a.lean"]
        );
    }

    /// A tree held by two directories that holds a tree of its own: the walk reads the inner tree
    /// under both paths.
    #[test]
    fn a_shared_tree_with_a_subdirectory_is_read_under_every_path() {
        let id = blob_id(b"x");
        let inner = tree(&[("100644", "a.lean", &id)]);
        let shared = tree(&[("40000", "sub", &object_id("tree", &inner))]);
        let shared_id = object_id("tree", &shared);
        let root = tree(&[("40000", "one", &shared_id), ("40000", "two", &shared_id)]);
        let objects = batch(&[("tree", &root), ("tree", &shared), ("tree", &inner)]);
        let snap = walk(
            &object_id("tree", &root),
            read_trees(&objects[..], 1 << 20).unwrap(),
            &LIMITS,
            &lean,
        )
        .unwrap();
        assert_eq!(
            snap.files.keys().collect::<Vec<_>>(),
            ["one/sub/a.lean", "two/sub/a.lean"]
        );
    }

    /// Each bound refuses one more than it allows and accepts exactly as much.
    #[test]
    fn each_bound_holds_at_its_value() {
        let id = blob_id(b"x");
        let name = "n".repeat(100);
        let sub = tree(&[("100644", &format!("{name}.lean"), &id)]);
        let sub_id = object_id("tree", &sub);
        let root = tree(&[("40000", &name, &sub_id), ("100644", "README", &id)]);
        let objects = batch(&[("tree", &root), ("tree", &sub)]);
        let bytes = objects.len();
        let path = format!("{name}/{name}.lean").len();
        let read = |n: usize| read_trees(&objects[..], n);
        assert!(read(bytes).is_ok());
        assert!(matches!(read(bytes - 1), Err(ObjectError::TooLarge(_))));
        let run = |limits: Limits| {
            walk(
                &object_id("tree", &root),
                read(bytes).unwrap(),
                &limits,
                &lean,
            )
        };
        // Three entries. At most one path is kept at a time: the directory while it waits, then
        // the proof.
        for (at, over) in [
            (
                Limits {
                    entries: 3,
                    ..LIMITS
                },
                Limits {
                    entries: 2,
                    ..LIMITS
                },
            ),
            (
                Limits {
                    path_bytes: path,
                    ..LIMITS
                },
                Limits {
                    path_bytes: path - 1,
                    ..LIMITS
                },
            ),
            (
                Limits {
                    kept_paths: 1,
                    ..LIMITS
                },
                Limits {
                    kept_paths: 0,
                    ..LIMITS
                },
            ),
            (
                Limits {
                    kept_path_bytes: path,
                    ..LIMITS
                },
                Limits {
                    kept_path_bytes: path - 1,
                    ..LIMITS
                },
            ),
        ] {
            assert_eq!(run(at).unwrap().files.len(), 1, "{at:?}");
            assert!(
                matches!(run(over), Err(ObjectError::TooLarge(_))),
                "{over:?}"
            );
        }
    }

    #[test]
    fn an_object_under_another_id_is_refused() {
        let real = tree(&[("100644", "x.lean", &blob_id(b"a"))]);
        let forged = tree(&[("100644", "x.lean", &blob_id(b"b"))]);
        let mut out = format!("{} tree {}\n", object_id("tree", &real), forged.len()).into_bytes();
        out.extend_from_slice(&forged);
        out.push(b'\n');
        assert!(matches!(
            read_trees(&out[..], 1 << 20),
            Err(ObjectError::Mismatch(_))
        ));
        assert!(matches!(
            read_trees(&out[..out.len() - 3], 1 << 20),
            Err(ObjectError::Batch(_))
        ));
        assert!(matches!(
            read_trees(&batch(&[("tree", &real)])[..], 4),
            Err(ObjectError::TooLarge(_))
        ));
        let missing = format!("{} missing\n", "c".repeat(40));
        assert!(
            read_trees(missing.as_bytes(), missing.len())
                .unwrap()
                .is_empty()
        );
        let endless = "c".repeat(4096);
        assert!(matches!(
            read_trees(endless.as_bytes(), 1 << 20),
            Err(ObjectError::Batch(_))
        ));
        assert!(matches!(
            read_trees(missing.repeat(3).as_bytes(), 2 * missing.len()),
            Err(ObjectError::TooLarge(_))
        ));
    }

    #[test]
    fn a_commit_names_its_tree_only_when_it_hashes_to_its_id() {
        let root = object_id("tree", b"");
        let content = format!("tree {root}\nauthor a <a> 0 +0000\ncommitter a <a> 0 +0000\n\nm\n");
        let id = object_id("commit", content.as_bytes());
        assert_eq!(commit_tree(&id, content.as_bytes()), Ok(root));
        assert_eq!(
            commit_tree(&"0".repeat(40), content.as_bytes()),
            Err(ObjectError::CommitMismatch)
        );
        let headless = "author a <a> 0 +0000\n\nm\n";
        assert_eq!(
            commit_tree(
                &object_id("commit", headless.as_bytes()),
                headless.as_bytes()
            ),
            Err(ObjectError::NoTree)
        );
    }

    #[test]
    fn unsafe_and_repeated_names_are_never_paths() {
        let id = blob_id(b"x");
        let root = tree(&[("100644", "..", &id), ("100644", "a\\b.lean", &id)]);
        let objects = batch(&[("tree", &root)]);
        let snap = walk(
            &object_id("tree", &root),
            read_trees(&objects[..], 1 << 20).unwrap(),
            &LIMITS,
            &all,
        )
        .unwrap();
        assert_eq!((snap.files.len(), snap.unsafe_names), (0, 2));
        let twice = tree(&[("100644", "a.lean", &id), ("100644", "a.lean", &id)]);
        let objects = batch(&[("tree", &twice)]);
        assert!(matches!(
            walk(
                &object_id("tree", &twice),
                read_trees(&objects[..], 1 << 20).unwrap(),
                &LIMITS,
                &all
            ),
            Err(ObjectError::Tree(_))
        ));
    }

    /// The trees of a commit at the bounds of [`LIMITS`]: `files` proofs under directories of
    /// 1,000 each, with names long enough to reach about `tree_bytes`.
    pub(crate) fn trees_at_the_bounds(files: usize, name_len: usize) -> (String, Vec<u8>) {
        let id = blob_id(b"x");
        let mut out = Vec::new();
        let mut root_entries = Vec::new();
        for d in 0..files.div_ceil(1000) {
            let entries: Vec<(String, &str)> = (0..1000.min(files - d * 1000))
                .map(|i| (format!("{i:0>width$}.lean", width = name_len - 5), "100644"))
                .collect();
            let content = tree(
                &entries
                    .iter()
                    .map(|(n, m)| (*m, n.as_str(), id.as_str()))
                    .collect::<Vec<_>>(),
            );
            let dir = format!("d{d:05}");
            root_entries.push((dir, object_id("tree", &content)));
            out.extend(batch(&[("tree", &content)]));
        }
        let root = tree(
            &root_entries
                .iter()
                .map(|(n, i)| ("40000", n.as_str(), i.as_str()))
                .collect::<Vec<_>>(),
        );
        out.extend(batch(&[("tree", &root)]));
        (object_id("tree", &root), out)
    }

    /// The walk at the production bounds: the most paths QED keeps, about the most tree bytes it
    /// reads. Run alone with `/usr/bin/time -v` to measure its peak memory:
    /// `cargo test -p qed-core --lib git::tests::a_walk_at_the_bounds -- --ignored`.
    #[test]
    #[ignore = "a measurement: about 64 MiB of trees"]
    fn a_walk_at_the_bounds() {
        // 999,000 proofs of 36-byte names make about 61 MiB of trees and 43 MB of paths.
        let (root, objects) = trees_at_the_bounds(LIMITS.kept_paths - 1000, 36);
        assert!(objects.len() < LIMITS.tree_bytes + (1 << 20));
        let trees = read_trees(&objects[..], LIMITS.tree_bytes).unwrap();
        drop(objects);
        let snap = walk(&root, trees, &LIMITS, &lean).unwrap();
        assert_eq!(snap.files.len(), LIMITS.kept_paths - 1000);
    }
}
