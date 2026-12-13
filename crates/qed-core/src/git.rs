//! Git objects as QED's trusted side reads them. It hashes every object itself and follows only an
//! id that names an object hashing to it, so what it reads from a commit cannot differ from what
//! the commit's id names. Nothing here runs git. Publication uses it to confirm that a public
//! repository holds a batch item's files at a commit (ADR 0045).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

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
    let mut h = Sha1::new();
    h.update(format!("{kind} {}\0", content.len()).as_bytes());
    h.update(content);
    hex::encode(h.finalize())
}

/// The id of a file with these bytes.
pub fn blob_id(content: &[u8]) -> String {
    object_id("blob", content)
}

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
    /// More files or deeper trees than QED reads.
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

/// The trees of `git cat-file --batch` output: `<id> <type> <size>\n<content>\n` for each object,
/// `<id> missing\n` for one git lacks. Each object must hash to its id, and only trees are kept.
/// At most `max_bytes` of content are read.
pub fn read_trees(out: &[u8], max_bytes: usize) -> Result<HashMap<String, Vec<u8>>, ObjectError> {
    let mut trees = HashMap::new();
    let mut rest = out;
    let mut total = 0usize;
    while !rest.is_empty() {
        let end = rest
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(|| ObjectError::Batch("a header has no end".into()))?;
        let header = std::str::from_utf8(&rest[..end])
            .map_err(|_| ObjectError::Batch("a header is not text".into()))?;
        rest = &rest[end + 1..];
        let parts: Vec<&str> = header.split(' ').collect();
        match parts.as_slice() {
            [_, "missing"] => continue,
            [id, kind, size] if is_object_id(id) => {
                let size: usize = size
                    .parse()
                    .map_err(|_| ObjectError::Batch(format!("{id} has no size")))?;
                total = total.saturating_add(size);
                if total > max_bytes {
                    return Err(ObjectError::TooLarge(format!(
                        "its trees exceed {max_bytes} bytes"
                    )));
                }
                if rest.len() < size + 1 || rest[size] != b'\n' {
                    return Err(ObjectError::Batch(format!("{id} is cut short")));
                }
                let content = &rest[..size];
                rest = &rest[size + 1..];
                if object_id(kind, content) != *id {
                    return Err(ObjectError::Mismatch((*id).to_string()));
                }
                if *kind == "tree" {
                    trees.insert((*id).to_string(), content.to_vec());
                }
            }
            _ => return Err(ObjectError::Batch(format!("unexpected header {header:?}"))),
        }
    }
    Ok(trees)
}

/// One entry of a tree object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeEntry {
    /// The mode git writes, read as octal: `0o40000` a tree, `0o100644` or `0o100755` a file,
    /// `0o120000` a symbolic link, `0o160000` a submodule.
    pub mode: u32,
    pub name: Vec<u8>,
    pub id: String,
}

/// The entries of a tree object: `<mode> <name>\0` and the 20 bytes of the id, one after another.
pub fn parse_tree(content: &[u8]) -> Result<Vec<TreeEntry>, ObjectError> {
    let mut out = Vec::new();
    let mut rest = content;
    while !rest.is_empty() {
        let space = rest
            .iter()
            .position(|b| *b == b' ')
            .ok_or_else(|| ObjectError::Tree("an entry has no mode".into()))?;
        let mode = std::str::from_utf8(&rest[..space])
            .ok()
            .filter(|m| !m.is_empty() && m.len() <= 6)
            .and_then(|m| u32::from_str_radix(m, 8).ok())
            .ok_or_else(|| ObjectError::Tree("an entry's mode is not octal".into()))?;
        rest = &rest[space + 1..];
        let nul = rest
            .iter()
            .position(|b| *b == 0)
            .ok_or_else(|| ObjectError::Tree("an entry's name has no end".into()))?;
        let name = rest[..nul].to_vec();
        rest = &rest[nul + 1..];
        if rest.len() < 20 {
            return Err(ObjectError::Tree("an entry's id is cut short".into()));
        }
        out.push(TreeEntry {
            mode,
            name,
            id: hex::encode(&rest[..20]),
        });
        rest = &rest[20..];
    }
    Ok(out)
}

/// What a commit's trees hold, by path from the repository's root.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Every regular file and its blob id.
    pub files: BTreeMap<String, String>,
    /// Symbolic links: never read as files.
    pub links: BTreeSet<String>,
    /// Submodules: commits of another repository, never read.
    pub submodules: BTreeSet<String>,
    /// Entries whose names QED does not read as a path part: not UTF-8, empty, `.`, `..` or
    /// containing `/` or `\`.
    pub unsafe_names: usize,
}

/// The most levels of directories QED follows.
const MAX_DEPTH: usize = 64;

/// Walk the trees from `root`. Every tree the walk reaches must be in `trees`, which
/// [`read_trees`] filled with objects that hash to their ids, so the walk lists exactly what the
/// root tree's id names. At most `max_files` entries are read.
pub fn walk(
    root: &str,
    trees: &HashMap<String, Vec<u8>>,
    max_files: usize,
) -> Result<Snapshot, ObjectError> {
    let mut snapshot = Snapshot::default();
    let mut entries = 0usize;
    let mut stack: Vec<(String, String, usize)> = vec![(String::new(), root.to_string(), 0)];
    while let Some((dir, id, depth)) = stack.pop() {
        let content = trees.get(&id).ok_or_else(|| {
            ObjectError::MissingTree(if dir.is_empty() {
                "/".into()
            } else {
                dir.clone()
            })
        })?;
        let mut seen = BTreeSet::new();
        for entry in parse_tree(content)? {
            entries += 1;
            if entries > max_files {
                return Err(ObjectError::TooLarge(format!(
                    "it has more than {max_files} entries"
                )));
            }
            if !seen.insert(entry.name.clone()) {
                return Err(ObjectError::Tree(format!("{dir:?} names an entry twice")));
            }
            let Some(name) = std::str::from_utf8(&entry.name)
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
            match entry.mode {
                0o40000 => {
                    if depth + 1 > MAX_DEPTH {
                        return Err(ObjectError::TooLarge(format!(
                            "{path} is deeper than {MAX_DEPTH} directories"
                        )));
                    }
                    stack.push((path, entry.id, depth + 1));
                }
                0o100644 | 0o100755 | 0o100664 => {
                    snapshot.files.insert(path, entry.id);
                }
                0o120000 => {
                    snapshot.links.insert(path);
                }
                0o160000 => {
                    snapshot.submodules.insert(path);
                }
                other => {
                    return Err(ObjectError::Tree(format!(
                        "{path} has the unknown mode {other:o}"
                    )));
                }
            }
        }
    }
    Ok(snapshot)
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
        let trees = read_trees(&batch(&[("tree", &root), ("tree", &sub)]), 1 << 20).unwrap();
        let snap = walk(&root_id, &trees, 100).unwrap();
        assert_eq!(snap.files["proofs/x.lean"], proof);
        assert!(snap.files.contains_key("LICENSE"));
        assert!(snap.links.contains("link.lean") && !snap.files.contains_key("link.lean"));
        assert!(snap.submodules.contains("vendored"));
        // A tree the root names but the objects lack is an error, never an empty directory.
        let only_root = read_trees(&batch(&[("tree", &root)]), 1 << 20).unwrap();
        assert_eq!(
            walk(&root_id, &only_root, 100),
            Err(ObjectError::MissingTree("proofs".into()))
        );
        assert!(matches!(
            walk(&root_id, &trees, 2),
            Err(ObjectError::TooLarge(_))
        ));
    }

    #[test]
    fn an_object_under_another_id_is_refused() {
        let real = tree(&[("100644", "x.lean", &blob_id(b"a"))]);
        let forged = tree(&[("100644", "x.lean", &blob_id(b"b"))]);
        let mut out = format!("{} tree {}\n", object_id("tree", &real), forged.len()).into_bytes();
        out.extend_from_slice(&forged);
        out.push(b'\n');
        assert!(matches!(
            read_trees(&out, 1 << 20),
            Err(ObjectError::Mismatch(_))
        ));
        assert!(matches!(
            read_trees(&out[..out.len() - 3], 1 << 20),
            Err(ObjectError::Batch(_))
        ));
        assert!(matches!(
            read_trees(&batch(&[("tree", &real)]), 4),
            Err(ObjectError::TooLarge(_))
        ));
        let missing = format!("{} missing\n", "c".repeat(40));
        assert!(read_trees(missing.as_bytes(), 10).unwrap().is_empty());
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
        let trees = read_trees(&batch(&[("tree", &root)]), 1 << 20).unwrap();
        let snap = walk(&object_id("tree", &root), &trees, 10).unwrap();
        assert_eq!((snap.files.len(), snap.unsafe_names), (0, 2));
        let twice = tree(&[("100644", "a.lean", &id), ("100644", "a.lean", &id)]);
        let trees = read_trees(&batch(&[("tree", &twice)]), 1 << 20).unwrap();
        assert!(matches!(
            walk(&object_id("tree", &twice), &trees, 10),
            Err(ObjectError::Tree(_))
        ));
    }
}
