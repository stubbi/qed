use super::*;
use std::os::unix::fs::PermissionsExt;

#[test]
fn kube_mounts_use_exact_read_only_dependency_root() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let work = temp.path().canonicalize()?;
    let root = work.join("verified-deps");
    let scratch = work.join("scratch");
    std::fs::create_dir(&root)?;
    std::fs::create_dir(&scratch)?;
    std::fs::write(root.join("A.olean"), b"test")?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))?;
    let cmd = Command {
        cwd: scratch.clone(),
        ro: vec![root.clone()],
        rw: vec![scratch],
        ..Command::default()
    };
    let mounts = crate::kube::spec::mounts(&work, &cmd)?;
    assert_eq!(
        mounts
            .iter()
            .filter(|m| m.path == root && !m.writable && m.sub == "verified-deps")
            .count(),
        1
    );
    assert!(
        crate::kube::spec::mounts(
            &work,
            &Command {
                rw: vec![work.clone()],
                ..cmd.clone()
            }
        )
        .is_err()
    );
    assert!(
        crate::kube::spec::mounts(
            &work,
            &Command {
                ro: vec![root.join("A.olean")],
                ..cmd
            }
        )
        .is_err()
    );
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[test]
fn ordinary_dependency_archive_round_trips_only_the_read_mount() -> anyhow::Result<()> {
    use qed_verify::transfer::{self, Item, Limits};
    let source = tempfile::tempdir()?;
    let work = source.path().canonicalize()?;
    let root = work.join("verified-deps");
    std::fs::create_dir_all(root.join("Pilot"))?;
    let bytes = b"ordinary fixture bytes";
    std::fs::write(root.join("Pilot/A.olean"), bytes)?;
    std::fs::set_permissions(
        root.join("Pilot/A.olean"),
        std::fs::Permissions::from_mode(0o444),
    )?;
    std::fs::set_permissions(root.join("Pilot"), std::fs::Permissions::from_mode(0o555))?;
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o555))?;
    let scratch = work.join("scratch");
    std::fs::create_dir(&scratch)?;
    std::fs::write(scratch.join("unrelated"), b"not included")?;
    let cmd = Command {
        cwd: scratch.clone(),
        ro: vec![root.clone()],
        rw: vec![scratch],
        ..Command::default()
    };
    let mounts = crate::kube::spec::mounts(&work, &cmd)?;
    let rels: Vec<String> = mounts
        .iter()
        .filter(|mount| !mount.writable)
        .map(|mount| mount.sub.clone())
        .collect();
    assert_eq!(rels, vec!["verified-deps"]);
    let items = transfer::scan(&work, &rels)?;
    assert_eq!(
        items["verified-deps/Pilot/A.olean"],
        Item::File {
            size: bytes.len() as u64,
            executable: false,
            sha256: qed_core::sha256_hex(bytes)
        }
    );
    let mut archive = Vec::new();
    transfer::write_archive(&work, &items, &[], &Limits::default(), &mut archive)?;
    let destination = tempfile::tempdir()?;
    let got = transfer::read_archive(
        &mut archive.as_slice(),
        destination.path(),
        Some(&rels),
        &Limits::default(),
    )?;
    assert_eq!(got, items);
    assert_eq!(
        std::fs::read(destination.path().join("verified-deps/Pilot/A.olean"))?,
        bytes
    );
    assert!(!destination.path().join("scratch").exists());
    // The wire archive records file hash and executable bit, not read-only mode. The step's
    // read-only PVC subPath mount is what protects its collected copy.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))?;
    std::fs::set_permissions(root.join("Pilot"), std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}
