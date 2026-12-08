//! Preconditions for batching the first two steps of a pair run.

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
