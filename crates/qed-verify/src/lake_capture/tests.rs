use super::*;

#[test]
fn aggregate_bound_counts_reads_of_each_copy() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let path = root.join("ordinary.bin");
    std::fs::write(&path, b"five!").unwrap();
    let mut budget = Budget::new(9);
    assert_eq!(
        read_exact(&path, &root, 5, &mut budget, None)
            .unwrap()
            .bytes,
        5
    );
    assert!(read_exact(&path, &root, 5, &mut budget, None).is_err());
    assert_eq!(budget.remaining, 4);
}

#[test]
fn capture_has_one_budget_for_mapping_both_archive_copies_and_all_producer_files() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let project = root.join("project");
    let cache = root.join("cache");
    let mapping = root.join("map.jsonl");
    let raw = b"\"2026-03-17\"\n[\"801e5b1d352b3449\",\"f3895c3972c02ecd.ltar\"]\n";
    std::fs::write(&mapping, raw).unwrap();
    for path in [
        project.join(".lake/build/ir/Base.ltar"),
        cache.join("artifacts/f3895c3972c02ecd.ltar"),
        project.join(".lake/build/lib/lean/Base.olean"),
        project.join(".lake/build/lib/lean/Base.ilean"),
        project.join(".lake/build/lib/lean/Base.trace"),
        project.join(".lake/build/ir/Base.c"),
    ] {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"x").unwrap();
    }
    let modules = vec!["Base".into()];
    let digest = "1".repeat(64);
    let capture = |budget: &mut Budget| {
        capture_with_budget(&project, &cache, &mapping, &modules, &digest, budget)
    };
    let mut exact = Budget::new(raw.len() as u64 + 6);
    assert!(capture(&mut exact).is_ok());
    assert_eq!(exact.remaining, 0);
    let mut short = Budget::new(raw.len() as u64 + 5);
    assert!(capture(&mut short).is_err());
}
