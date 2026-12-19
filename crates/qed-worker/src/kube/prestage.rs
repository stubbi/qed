//! Preconditions for the fixed pair staging batches.

use std::collections::BTreeMap;
use std::path::Path;

use qed_verify::transfer::{self, Item, TransferError};

/// Snapshot the ordinary inputs, or a batch of inputs and fresh directories. For a batch,
/// check only the prospective output directory's existence and emptiness; do not read any
/// files in it. If a prerequisite is unavailable, the normal step-local copies take over.
pub(super) fn snapshot(
    root: &Path,
    paths: &[String],
    fresh_dirs: &[String],
) -> Result<Option<BTreeMap<String, Item>>, TransferError> {
    if fresh_dirs.is_empty() {
        return transfer::scan(root, paths).map(Some);
    }
    let mut fresh = BTreeMap::new();
    for path in fresh_dirs {
        transfer::check_rel(path)?;
        let dir = root.join(path);
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir())
            || !std::fs::read_dir(&dir).is_ok_and(|mut entries| entries.next().is_none())
        {
            return Ok(None);
        }
        fresh.insert(path.clone(), Item::Dir);
    }
    let reads: Vec<String> = paths
        .iter()
        .filter(|p| !fresh_dirs.contains(p))
        .cloned()
        .collect();
    let Ok(mut now) = transfer::scan(root, &reads) else {
        return Ok(None);
    };
    now.extend(fresh);
    Ok(Some(now))
}

pub(super) const READER_ROOTS: &[&str] = &["scratch", "comparator", "exports"];

/// Optional reader preparation may copy only completed ordinary input trees. If a root is
/// missing or cannot be scanned as expected, the normal step-local copies keep their checks.
pub(super) fn reader_snapshot(root: &Path, paths: &[String]) -> Option<BTreeMap<String, Item>> {
    if !paths
        .iter()
        .map(String::as_str)
        .eq(READER_ROOTS.iter().copied())
    {
        return None;
    }
    let now = transfer::scan(root, paths).ok()?;
    (paths.iter().all(|path| now.get(path) == Some(&Item::Dir))
        && matches!(
            now.get("comparator/comparator.json"),
            Some(Item::File { .. })
        )
        && now
            .values()
            .all(|item| matches!(item, Item::Dir | Item::File { .. })))
    .then_some(now)
}

/// Input readers mount the common exports directory. Stage-out records the explicit child paths,
/// not their implicit parent directory. Include that directory record in the shared batch if all
/// export content is unchanged. If any export data differs (including a legacy renamed export),
/// leave the whole exports tree to the readers' ordinary checked staging instead.
pub(super) fn reader_diff(
    now: &BTreeMap<String, Item>,
    on_volume: &BTreeMap<String, Item>,
    paths: &[String],
) -> (BTreeMap<String, Item>, Vec<String>) {
    let (mut send, mut removed) = transfer::diff(now, on_volume, paths);
    let exports = |p: &str| p == "exports" || p.starts_with("exports/");
    let changed = on_volume
        .get("exports")
        .is_some_and(|item| *item != Item::Dir)
        || send
            .iter()
            .any(|(path, item)| exports(path) && (path != "exports" || *item != Item::Dir))
        || removed.iter().any(|path| exports(path));
    if changed {
        send.retain(|path, _| !exports(path));
        removed.retain(|path| !exports(path));
    }
    (send, removed)
}

/// The batch must never copy a step's existing outputs, even if a later trusted caller would
/// normally stage those outputs. Allow only fresh, empty directories. Run this against the
/// very snapshot that would become the archive, while the batch holds the path claims and the
/// copy-in lock.
pub(super) fn can_prepare(
    now: &BTreeMap<String, Item>,
    on_volume: &BTreeMap<String, Item>,
    fresh_dirs: &[String],
) -> bool {
    fresh_dirs.iter().all(|dir| {
        let under = |path: &str| {
            path.strip_prefix(dir.as_str())
                .is_some_and(|suffix| suffix.starts_with('/'))
        };
        now.get(dir) == Some(&Item::Dir)
            && !now.keys().any(|p| under(p))
            && !on_volume.keys().any(|p| p == dir || under(p))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qed_verify::transfer::{self, Limits};
    use std::collections::BTreeMap;

    #[test]
    fn reader_batch_snapshots_only_prepared_roots_or_defers_to_ordinary_staging() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("scratch")).unwrap();
        std::fs::write(root.path().join("scratch/kernel.json"), "{}").unwrap();
        let paths = READER_ROOTS
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>();
        assert!(reader_snapshot(root.path(), &paths).is_none());
        std::fs::create_dir_all(root.path().join("comparator/tmp")).unwrap();
        std::fs::write(root.path().join("comparator/comparator.json"), "{}").unwrap();
        assert!(reader_snapshot(root.path(), &paths).is_none());
        std::fs::create_dir(root.path().join("exports")).unwrap();
        std::fs::write(root.path().join("exports/solution.ndjson"), "export").unwrap();
        let snap = reader_snapshot(root.path(), &paths).unwrap();
        assert!(reader_snapshot(root.path(), &["exports".to_string()]).is_none());
        assert!(snap.contains_key("scratch/kernel.json"));
        assert!(snap.contains_key("comparator/comparator.json"));
        assert!(snap.contains_key("comparator/tmp"));
        assert_eq!(snap.get("exports"), Some(&Item::Dir));
        assert!(snap.contains_key("exports/solution.ndjson"));
    }

    #[test]
    fn reader_batch_repairs_common_parent_metadata_without_copying_changed_exports() {
        let root = tempfile::tempdir().unwrap();
        for path in ["scratch", "comparator", "exports/describe-solution"] {
            std::fs::create_dir_all(root.path().join(path)).unwrap();
        }
        for (path, data) in [
            ("scratch/kernel.json", "{}"),
            ("comparator/comparator.json", "{}"),
            ("exports/challenge.ndjson", "challenge"),
            ("exports/solution.ndjson", "solution"),
            ("exports/describe-solution/statement", "description"),
        ] {
            std::fs::write(root.path().join(path), data).unwrap();
        }
        let paths = READER_ROOTS
            .iter()
            .map(|p| p.to_string())
            .collect::<Vec<_>>();
        let volume = transfer::scan(
            root.path(),
            &[
                "exports/challenge.ndjson".into(),
                "exports/solution.ndjson".into(),
                "exports/describe-solution".into(),
            ],
        )
        .unwrap();
        assert!(!volume.contains_key("exports"));
        let snap = reader_snapshot(root.path(), &paths).unwrap();
        let (send, removed) = reader_diff(&snap, &volume, &paths);
        assert!(removed.is_empty());
        assert_eq!(send.get("exports"), Some(&Item::Dir));
        assert!(!send.keys().any(|p| p.starts_with("exports/")));
        assert!(
            send.contains_key("scratch/kernel.json")
                && send.contains_key("comparator/comparator.json")
        );

        // The verifier pin may no longer qualify local derivation. Normal step staging owns
        // the newly renamed file and any other actual change; the batch still copies configs.
        std::fs::write(
            root.path().join("exports/solution-as-target.ndjson"),
            "renamed solution",
        )
        .unwrap();
        let snap = reader_snapshot(root.path(), &paths).unwrap();
        let (send, removed) = reader_diff(&snap, &volume, &paths);
        assert!(removed.is_empty() && !send.keys().any(|p| p.starts_with("exports")));
        assert!(send.contains_key("scratch/kernel.json"));
        let ordinary = transfer::scan(root.path(), &["exports".into()]).unwrap();
        let (send, _) = transfer::diff(&ordinary, &volume, &["exports".into()]);
        assert!(send.contains_key("exports/solution-as-target.ndjson"));

        std::fs::remove_file(root.path().join("exports/solution-as-target.ndjson")).unwrap();
        std::fs::remove_file(root.path().join("exports/challenge.ndjson")).unwrap();
        let snap = reader_snapshot(root.path(), &paths).unwrap();
        let (send, removed) = reader_diff(&snap, &volume, &paths);
        assert!(removed.is_empty() && !send.keys().any(|p| p.starts_with("exports")));
    }

    #[test]
    fn only_fresh_empty_directories_can_be_prepared() {
        let root = tempfile::tempdir().unwrap();
        let paths = vec![
            "sealed/challenge".to_string(),
            "in/solution".to_string(),
            "build/solution".to_string(),
            "exports/describe-challenge".to_string(),
        ];
        for path in &paths {
            std::fs::create_dir_all(root.path().join(path)).unwrap();
        }
        std::fs::write(
            root.path().join("sealed/challenge/Statement.olean"),
            b"compiled",
        )
        .unwrap();
        std::fs::write(
            root.path().join("in/solution/Solution.lean"),
            b"theorem t : True := True.intro",
        )
        .unwrap();
        let volume = BTreeMap::new();
        let fresh = &paths[2..];
        let now = snapshot(root.path(), &paths, fresh).unwrap().unwrap();
        assert!(can_prepare(&now, &volume, fresh));
        let (items, removed) = transfer::diff(&now, &volume, &paths);
        assert_eq!(items.len(), 6);
        assert!(removed.is_empty());
        let mut archive = Vec::new();
        transfer::write_archive(
            root.path(),
            &items,
            &removed,
            &Limits::default(),
            &mut archive,
        )
        .unwrap();
        let destination = tempfile::tempdir().unwrap();
        let copied = transfer::read_archive(
            &mut std::io::Cursor::new(archive),
            destination.path(),
            None,
            &Limits::default(),
        )
        .unwrap();
        assert_eq!(copied, now);
        assert!(transfer::diff(&now, &copied, &paths).0.is_empty());
        assert!(
            !can_prepare(&now, &copied, fresh),
            "existing volume directories"
        );
        std::fs::write(root.path().join("build/solution/out.olean"), b"compiled").unwrap();
        let now = transfer::scan(root.path(), &paths).unwrap();
        assert!(!can_prepare(&now, &volume, fresh), "output no longer empty");
        assert!(snapshot(root.path(), &paths, fresh).unwrap().is_none());
        std::fs::remove_dir_all(root.path().join("build/solution")).unwrap();
        let now = transfer::scan(root.path(), &paths).unwrap();
        assert!(
            !can_prepare(&now, &volume, fresh),
            "output directory absent"
        );
        assert!(snapshot(root.path(), &paths, fresh).unwrap().is_none());
    }
}
