//! Moving a run's files between the worker and the run's volume in the cluster.
//!
//! In Kubernetes the worker keeps a run's work directory and each step runs as a Job on a volume
//! of its own (`docs/verification.md`, "Kubernetes"). Files cross between the two only as archives
//! in this format, written and read by trusted code: the worker, and `qed-verify collect` in a
//! `collect` Job. An archive is a header line, entries, and an end line:
//!
//! ```text
//! {"format":"qed-archive/v1"}
//! {"kind":"dir","path":"exports"}
//! {"kind":"file","path":"exports/x.ndjson","size":5,"executable":false}
//! <the 5 bytes>{"sha256":"…"}
//! {"kind":"symlink","path":"a/l","target":"../b"}
//! {"kind":"other","path":"a/fifo"}
//! {"kind":"removed","path":"old"}
//! {"end":5}
//! ```
//!
//! Paths are relative, with `/` between normal components. Reading never follows a symbolic link,
//! never writes outside its root or the paths it is allowed, checks every file's SHA-256 and every
//! limit, and refuses an archive that stops before its end line. A FIFO, socket or device is listed
//! as `other` and never made.

use std::collections::BTreeMap;
use std::io::{BufRead, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const FORMAT: &str = "qed-archive/v1";
const MAX_LINE: u64 = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_file_bytes: u64,
    pub max_total_bytes: u64,
    pub max_entries: u64,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            max_file_bytes: 8 << 30,
            max_total_bytes: 8 << 30,
            max_entries: 1 << 22,
        }
    }
}

/// What a path holds, as an archive records it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, PartialOrd, Ord)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    Dir,
    File {
        size: u64,
        executable: bool,
        sha256: String,
    },
    Symlink {
        target: String,
    },
    Other,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Header {
    Dir {
        path: String,
    },
    File {
        path: String,
        size: u64,
        executable: bool,
    },
    Symlink {
        path: String,
        target: String,
    },
    Other {
        path: String,
    },
    Removed {
        path: String,
    },
}

#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    #[error("{0}")]
    Refused(String),
    #[error("{path}: {source}")]
    Io {
        path: String,
        source: std::io::Error,
    },
}

fn refused<T>(why: impl Into<String>) -> Result<T, TransferError> {
    Err(TransferError::Refused(why.into()))
}

fn io(path: impl AsRef<Path>) -> impl FnOnce(std::io::Error) -> TransferError {
    let path = path.as_ref().display().to_string();
    move |source| TransferError::Io { path, source }
}

/// Check a relative path: `/` between normal components, no `.`, `..`, empty part or NUL.
pub fn check_rel(rel: &str) -> Result<(), TransferError> {
    if rel.is_empty()
        || rel.len() > 4096
        || rel.contains('\0')
        || rel.starts_with('/')
        || rel
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == "..")
    {
        return refused(format!(
            "{rel:?} is not a relative path of normal components"
        ));
    }
    Ok(())
}

fn under(rel: &str, prefix: &str) -> bool {
    rel == prefix || (rel.starts_with(prefix) && rel.as_bytes().get(prefix.len()) == Some(&b'/'))
}

/// Every path at or under `rels` in `root`, with what it holds. Symbolic links are listed, never
/// followed. A path that does not exist is left out.
pub fn scan(root: &Path, rels: &[String]) -> Result<BTreeMap<String, Item>, TransferError> {
    let mut out = BTreeMap::new();
    for rel in rels {
        check_rel(rel)?;
        let mut stack = vec![rel.clone()];
        while let Some(r) = stack.pop() {
            let p = root.join(&r);
            let md = match std::fs::symlink_metadata(&p) {
                Ok(m) => m,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(io(&p)(e)),
            };
            let ft = md.file_type();
            let item = if ft.is_dir() {
                let mut names = Vec::new();
                for e in std::fs::read_dir(&p).map_err(io(&p))? {
                    let e = e.map_err(io(&p))?;
                    let Some(n) = e.file_name().to_str().map(String::from) else {
                        return refused(format!("{r}: a name in it is not UTF-8"));
                    };
                    names.push(format!("{r}/{n}"));
                }
                stack.extend(names);
                Item::Dir
            } else if ft.is_file() {
                Item::File {
                    size: md.len(),
                    executable: md.permissions().mode() & 0o111 != 0,
                    sha256: file_sha256(&p)?,
                }
            } else if ft.is_symlink() {
                let t = std::fs::read_link(&p).map_err(io(&p))?;
                let Some(t) = t.to_str() else {
                    return refused(format!("{r}: the link's target is not UTF-8"));
                };
                Item::Symlink {
                    target: t.to_string(),
                }
            } else {
                Item::Other
            };
            out.insert(r, item);
        }
    }
    Ok(out)
}

fn open_nofollow(p: &Path) -> Result<std::fs::File, TransferError> {
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(p)
        .map_err(io(p))
}

fn file_sha256(p: &Path) -> Result<String, TransferError> {
    let mut f = open_nofollow(p)?;
    let mut h = Sha256::new();
    std::io::copy(&mut f, &mut h).map_err(io(p))?;
    Ok(hex::encode(h.finalize()))
}

/// Write an archive of `items` (from [`scan`] of `root`) and of `removed` paths to `w`.
pub fn write_archive(
    root: &Path,
    items: &BTreeMap<String, Item>,
    removed: &[String],
    limits: &Limits,
    w: &mut impl Write,
) -> Result<u64, TransferError> {
    write_archive_clearing(root, &[], items, removed, limits, w)
}

/// [`write_archive`], with the `cleared` paths removed before any item is written: whatever is
/// there, the reader keeps only what the archive brings under them. For a volume whose contents
/// under a path the writer does not know (ADR 0053).
pub fn write_archive_clearing(
    root: &Path,
    cleared: &[String],
    items: &BTreeMap<String, Item>,
    removed: &[String],
    limits: &Limits,
    w: &mut impl Write,
) -> Result<u64, TransferError> {
    let line = |w: &mut dyn Write, v: &serde_json::Value| -> Result<(), TransferError> {
        w.write_all(v.to_string().as_bytes())
            .and_then(|_| w.write_all(b"\n"))
            .map_err(io("archive"))
    };
    let mut total = 0u64;
    let mut n = 0u64;
    line(w, &serde_json::json!({"format": FORMAT}))?;
    for path in cleared {
        check_rel(path)?;
        n += 1;
        line(
            w,
            &serde_json::to_value(Header::Removed { path: path.clone() })
                .map_err(|e| TransferError::Refused(e.to_string()))?,
        )?;
    }
    // BTreeMap order puts a directory before what is in it.
    for (path, item) in items {
        check_rel(path)?;
        n += 1;
        if n > limits.max_entries {
            return refused(format!("more than {} entries", limits.max_entries));
        }
        let header = match item {
            Item::Dir => Header::Dir { path: path.clone() },
            Item::Symlink { target } => Header::Symlink {
                path: path.clone(),
                target: target.clone(),
            },
            Item::Other => Header::Other { path: path.clone() },
            Item::File {
                size, executable, ..
            } => {
                if *size > limits.max_file_bytes {
                    return refused(format!(
                        "{path} is {size} bytes; a file may have at most {}",
                        limits.max_file_bytes
                    ));
                }
                total += size;
                if total > limits.max_total_bytes {
                    return refused(format!(
                        "the outputs are more than {} bytes",
                        limits.max_total_bytes
                    ));
                }
                Header::File {
                    path: path.clone(),
                    size: *size,
                    executable: *executable,
                }
            }
        };
        line(
            w,
            &serde_json::to_value(&header).map_err(|e| TransferError::Refused(e.to_string()))?,
        )?;
        if let Item::File { size, sha256, .. } = item {
            let p = root.join(path);
            let mut f = open_nofollow(&p)?.take(*size);
            let mut h = HashingWriter {
                inner: &mut *w,
                hash: Sha256::new(),
                n: 0,
            };
            std::io::copy(&mut f, &mut h).map_err(io(&p))?;
            if h.n != *size {
                return refused(format!("{path} changed while it was read"));
            }
            let got = hex::encode(h.hash.finalize());
            if &got != sha256 {
                return refused(format!("{path} changed while it was read"));
            }
            line(w, &serde_json::json!({"sha256": got}))?;
        }
    }
    for path in removed {
        check_rel(path)?;
        n += 1;
        line(
            w,
            &serde_json::to_value(Header::Removed { path: path.clone() })
                .map_err(|e| TransferError::Refused(e.to_string()))?,
        )?;
    }
    line(w, &serde_json::json!({"end": n}))?;
    Ok(total)
}

struct HashingWriter<'a, W: Write + ?Sized> {
    inner: &'a mut W,
    hash: Sha256,
    n: u64,
}

impl<W: Write + ?Sized> Write for HashingWriter<'_, W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let k = self.inner.write(buf)?;
        self.hash.update(&buf[..k]);
        self.n += k as u64;
        Ok(k)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

fn read_line(r: &mut impl BufRead) -> Result<serde_json::Value, TransferError> {
    let mut buf = Vec::new();
    r.by_ref()
        .take(MAX_LINE)
        .read_until(b'\n', &mut buf)
        .map_err(io("archive"))?;
    if buf.last() != Some(&b'\n') {
        return refused("the archive stops before its end line, or a line is too long");
    }
    serde_json::from_slice(&buf)
        .map_err(|e| TransferError::Refused(format!("a line of the archive is not JSON: {e}")))
}

/// Make sure every parent of `rel` under `root` is a real directory, creating the missing ones.
fn parents(root: &Path, rel: &str) -> Result<(), TransferError> {
    let mut p = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for part in &parts[..parts.len() - 1] {
        p.push(part);
        match std::fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_dir() => {}
            Ok(_) => return refused(format!("a parent of {rel} is not a directory")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir(&p).map_err(io(&p))?;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755))
                    .map_err(io(&p))?;
            }
            Err(e) => return Err(io(&p)(e)),
        }
    }
    Ok(())
}

/// Remove whatever is at `p` (a directory with what is in it), never following a link.
fn clear(p: &Path) -> Result<(), TransferError> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_dir() => std::fs::remove_dir_all(p).map_err(io(p)),
        Ok(_) => std::fs::remove_file(p).map_err(io(p)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io(p)(e)),
    }
}

/// Read an archive into `root`. When `allowed` is given, every path must be at or under one of
/// them. Returns what each path now holds (removed paths are left out).
pub fn read_archive(
    r: &mut impl BufRead,
    root: &Path,
    allowed: Option<&[String]>,
    limits: &Limits,
) -> Result<BTreeMap<String, Item>, TransferError> {
    let head = read_line(r)?;
    if head["format"] != FORMAT {
        return refused(format!("not a {FORMAT} archive"));
    }
    let mut out = BTreeMap::new();
    let mut n = 0u64;
    let mut total = 0u64;
    loop {
        let v = read_line(r)?;
        if let Some(end) = v.get("end") {
            if end.as_u64() != Some(n) {
                return refused("the archive's end line does not count its entries");
            }
            return Ok(out);
        }
        n += 1;
        if n > limits.max_entries {
            return refused(format!("more than {} entries", limits.max_entries));
        }
        let h: Header = serde_json::from_value(v)
            .map_err(|e| TransferError::Refused(format!("an entry of the archive: {e}")))?;
        let path = match &h {
            Header::Dir { path }
            | Header::File { path, .. }
            | Header::Symlink { path, .. }
            | Header::Other { path }
            | Header::Removed { path } => path.clone(),
        };
        check_rel(&path)?;
        if let Some(a) = allowed
            && !a.iter().any(|p| under(&path, p))
        {
            return refused(format!("{path} is outside the paths this step may write"));
        }
        let target = root.join(&path);
        match h {
            Header::Removed { .. } => {
                clear(&target)?;
                out.retain(|k, _| !under(k, &path));
                continue;
            }
            Header::Other { .. } => {
                out.insert(path, Item::Other);
                continue;
            }
            _ => {}
        }
        parents(root, &path)?;
        match h {
            Header::Dir { .. } => {
                match std::fs::symlink_metadata(&target) {
                    Ok(m) if m.file_type().is_dir() => {}
                    Ok(_) => {
                        clear(&target)?;
                        std::fs::create_dir(&target).map_err(io(&target))?;
                    }
                    Err(_) => std::fs::create_dir(&target).map_err(io(&target))?,
                }
                std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
                    .map_err(io(&target))?;
                out.insert(path, Item::Dir);
            }
            Header::Symlink { target: t, .. } => {
                if t.is_empty() || t.len() > 4096 || t.contains('\0') {
                    return refused(format!("{path}: the link's target is not usable"));
                }
                clear(&target)?;
                std::os::unix::fs::symlink(&t, &target).map_err(io(&target))?;
                out.insert(path, Item::Symlink { target: t });
            }
            Header::File {
                size, executable, ..
            } => {
                if size > limits.max_file_bytes {
                    return refused(format!("{path} is {size} bytes, over the limit"));
                }
                total += size;
                if total > limits.max_total_bytes {
                    return refused("the archive is over its size limit");
                }
                if std::fs::symlink_metadata(&target).is_ok_and(|m| m.file_type().is_dir()) {
                    return refused(format!("{path} is a directory here"));
                }
                clear(&target)?;
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .custom_flags(libc::O_NOFOLLOW)
                    .mode(if executable { 0o755 } else { 0o644 })
                    .open(&target)
                    .map_err(io(&target))?;
                let mut h = HashingWriter {
                    inner: &mut f,
                    hash: Sha256::new(),
                    n: 0,
                };
                std::io::copy(&mut r.by_ref().take(size), &mut h).map_err(io(&target))?;
                if h.n != size {
                    return refused("the archive stops inside a file");
                }
                let got = hex::encode(h.hash.finalize());
                let trailer = read_line(r)?;
                if trailer["sha256"] != got.as_str() {
                    return refused(format!(
                        "{path} does not have the SHA-256 the archive gives"
                    ));
                }
                out.insert(
                    path,
                    Item::File {
                        size,
                        executable,
                        sha256: got,
                    },
                );
            }
            Header::Other { .. } | Header::Removed { .. } => unreachable!("handled above"),
        }
    }
}

/// What the volume needs so that `paths` under it match `root`: the items that differ from
/// `volume`, and the paths the volume has that `root` no longer has.
pub fn diff(
    root_items: &BTreeMap<String, Item>,
    volume: &BTreeMap<String, Item>,
    paths: &[String],
) -> (BTreeMap<String, Item>, Vec<String>) {
    let mut send = BTreeMap::new();
    for (k, v) in root_items {
        if volume.get(k) != Some(v) {
            send.insert(k.clone(), v.clone());
        }
    }
    let mut removed: Vec<String> = volume
        .keys()
        .filter(|k| paths.iter().any(|p| under(k, p)) && !root_items.contains_key(*k))
        .cloned()
        .collect();
    // Only the topmost of the removed paths: removing a directory removes what is in it.
    removed.sort();
    let mut top: Vec<String> = Vec::new();
    for r in removed {
        if !top.iter().any(|t| under(&r, t)) {
            top.push(r);
        }
    }
    (send, top)
}

/// The relative path of `p` under `root`, when it is under it.
pub fn rel_under(root: &Path, p: &Path) -> Option<String> {
    let r = p.strip_prefix(root).ok()?;
    if r.as_os_str().is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for c in r.components() {
        match c {
            Component::Normal(s) => parts.push(s.to_str()?.to_string()),
            _ => return None,
        }
    }
    let s = parts.join("/");
    check_rel(&s).ok()?;
    Some(s)
}

/// Move `from` to `to` under `root`; `from` must be a regular file and `to`'s parents directories.
pub fn place(root: &Path, from: &str, to: &str) -> Result<(), TransferError> {
    check_rel(from)?;
    check_rel(to)?;
    let src: PathBuf = root.join(from);
    match std::fs::symlink_metadata(&src) {
        Ok(m) if m.file_type().is_file() => {}
        Ok(_) => return refused(format!("{from} is not a regular file")),
        Err(e) => return Err(io(&src)(e)),
    }
    parents(root, to)?;
    let dst = root.join(to);
    if std::fs::symlink_metadata(&dst).is_ok_and(|m| m.file_type().is_dir()) {
        return refused(format!("{to} is a directory"));
    }
    clear(&dst)?;
    std::fs::rename(&src, &dst).map_err(io(&dst))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        let r = d.path();
        std::fs::create_dir_all(r.join("a/b")).unwrap();
        std::fs::write(r.join("a/b/x.txt"), b"hello").unwrap();
        std::fs::write(r.join("a/run.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(r.join("a/run.sh"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        std::os::unix::fs::symlink("/etc/passwd", r.join("a/link")).unwrap();
        let c = std::ffi::CString::new(r.join("a/fifo").to_str().unwrap()).unwrap();
        // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o644) }, 0);
        std::fs::write(r.join("outside.txt"), b"not listed").unwrap();
        d
    }

    fn roundtrip(
        src: &Path,
        rels: &[String],
        allowed: Option<&[String]>,
    ) -> (
        tempfile::TempDir,
        Result<BTreeMap<String, Item>, TransferError>,
    ) {
        let items = scan(src, rels).unwrap();
        let mut buf = Vec::new();
        write_archive(src, &items, &[], &Limits::default(), &mut buf).unwrap();
        let dst = tempfile::tempdir().unwrap();
        let got = read_archive(&mut buf.as_slice(), dst.path(), allowed, &Limits::default());
        (dst, got)
    }

    #[test]
    fn a_tree_crosses_as_it_is_without_following_links() {
        let src = tree();
        let (dst, got) = roundtrip(src.path(), &["a".into()], None);
        let got = got.unwrap();
        assert_eq!(got, scan(src.path(), &["a".into()]).unwrap());
        let d = dst.path();
        assert_eq!(std::fs::read(d.join("a/b/x.txt")).unwrap(), b"hello");
        assert_eq!(
            std::fs::read_link(d.join("a/link")).unwrap(),
            Path::new("/etc/passwd")
        );
        assert_ne!(
            std::fs::metadata(d.join("a/run.sh"))
                .unwrap()
                .permissions()
                .mode()
                & 0o111,
            0
        );
        assert!(!d.join("a/fifo").exists(), "a FIFO is never made");
        assert_eq!(got["a/fifo"], Item::Other);
        assert!(!d.join("outside.txt").exists());
    }

    #[test]
    fn paths_outside_the_allowed_ones_are_refused() {
        let src = tree();
        let (_d, got) = roundtrip(src.path(), &["a".into()], Some(&["a/b".to_string()]));
        assert!(matches!(got, Err(TransferError::Refused(m)) if m.contains("outside")));
        let (_d, got) = roundtrip(src.path(), &["a/b".into()], Some(&["a/b".to_string()]));
        assert!(got.is_ok());
        // `a/bc` is not under `a/b`.
        assert!(!under("a/bc", "a/b"));
    }

    #[test]
    fn forged_archives_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let l = Limits::default();
        let read = |text: &[u8]| read_archive(&mut &text[..], d.path(), None, &l);
        for bad in [
            &b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"dir\",\"path\":\"../x\"}\n{\"end\":1}\n"[..],
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"dir\",\"path\":\"/etc\"}\n{\"end\":1}\n",
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"dir\",\"path\":\"a/./b\"}\n{\"end\":1}\n",
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"file\",\"path\":\"f\",\"size\":3,\"executable\":false}\nabc{\"sha256\":\"00\"}\n{\"end\":1}\n",
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"file\",\"path\":\"f\",\"size\":9,\"executable\":false}\nabc",
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"dir\",\"path\":\"a\"}\n",
            b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"dir\",\"path\":\"a\"}\n{\"end\":7}\n",
            b"{\"format\":\"tar\"}\n{\"end\":0}\n",
        ] {
            let r = read(bad);
            assert!(
                matches!(&r, Err(TransferError::Refused(m)) if !m.contains("not JSON")),
                "{}: {r:?}",
                String::from_utf8_lossy(bad)
            );
        }
        // A link may not lead a later file out of the root.
        let link = b"{\"format\":\"qed-archive/v1\"}\n{\"kind\":\"symlink\",\"path\":\"l\",\"target\":\"/tmp\"}\n{\"kind\":\"file\",\"path\":\"l/x\",\"size\":0,\"executable\":false}\n{\"sha256\":\"e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\"}\n{\"end\":2}\n";
        let r = read(link);
        assert!(
            matches!(&r, Err(TransferError::Refused(m)) if m.contains("not a directory")),
            "{r:?}"
        );
    }

    #[test]
    fn limits_hold_on_both_sides() {
        let src = tree();
        let items = scan(src.path(), &["a".into()]).unwrap();
        let small = Limits {
            max_file_bytes: 4,
            ..Limits::default()
        };
        assert!(write_archive(src.path(), &items, &[], &small, &mut Vec::new()).is_err());
        let mut buf = Vec::new();
        write_archive(src.path(), &items, &[], &Limits::default(), &mut buf).unwrap();
        let d = tempfile::tempdir().unwrap();
        assert!(read_archive(&mut buf.as_slice(), d.path(), None, &small).is_err());
    }

    #[test]
    fn a_clearing_archive_removes_what_was_there_before_it_writes() {
        let src = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(src.path().join("a")).unwrap();
        std::fs::write(src.path().join("a/new.txt"), b"new").unwrap();
        let items = scan(src.path(), &["a".into()]).unwrap();
        let mut buf = Vec::new();
        write_archive_clearing(
            src.path(),
            &["a".into()],
            &items,
            &[],
            &Limits::default(),
            &mut buf,
        )
        .unwrap();
        let dst = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dst.path().join("a/old")).unwrap();
        std::fs::write(dst.path().join("a/old/stale.txt"), b"stale").unwrap();
        std::fs::write(dst.path().join("a/new.txt"), b"stale").unwrap();
        let got = read_archive(
            &mut buf.as_slice(),
            dst.path(),
            Some(&["a".into()]),
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(got, items);
        assert_eq!(scan(dst.path(), &["a".into()]).unwrap(), items);
        assert_eq!(std::fs::read(dst.path().join("a/new.txt")).unwrap(), b"new");
    }

    #[test]
    fn a_diff_sends_changes_and_removes_what_is_gone() {
        let src = tree();
        let now = scan(src.path(), &["a".into()]).unwrap();
        let mut volume = now.clone();
        volume.remove("a/b/x.txt");
        volume.insert("a/gone".into(), Item::Dir);
        volume.insert("a/gone/f".into(), Item::Other);
        volume.insert("elsewhere".into(), Item::Dir);
        let (send, removed) = diff(&now, &volume, &["a".into()]);
        assert_eq!(send.keys().collect::<Vec<_>>(), vec!["a/b/x.txt"]);
        assert_eq!(removed, vec!["a/gone".to_string()]);

        // Applying it makes the volume match.
        let vol = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(vol.path().join("a/gone")).unwrap();
        let mut buf = Vec::new();
        let all = scan(src.path(), &["a".into()]).unwrap();
        write_archive(src.path(), &all, &removed, &Limits::default(), &mut buf).unwrap();
        let got = read_archive(&mut buf.as_slice(), vol.path(), None, &Limits::default()).unwrap();
        assert!(!vol.path().join("a/gone").exists());
        assert_eq!(got, all);
    }

    #[test]
    fn a_step_output_is_placed_without_following_links() {
        let d = tree();
        std::fs::create_dir_all(d.path().join(".qed/steps/1")).unwrap();
        std::fs::write(d.path().join(".qed/steps/1/stdout"), b"export").unwrap();
        place(d.path(), ".qed/steps/1/stdout", "exports/x.ndjson").unwrap();
        assert_eq!(
            std::fs::read(d.path().join("exports/x.ndjson")).unwrap(),
            b"export"
        );
        assert!(place(d.path(), "a/link", "exports/y").is_err());
        assert!(place(d.path(), "a/b/x.txt", "a/link/z").is_err());
        assert_eq!(
            rel_under(Path::new("/w/run"), Path::new("/w/run/a/b")).as_deref(),
            Some("a/b")
        );
        assert_eq!(rel_under(Path::new("/w/run"), Path::new("/w/other")), None);
        assert_eq!(rel_under(Path::new("/w/run"), Path::new("/w/run")), None);
    }
}
