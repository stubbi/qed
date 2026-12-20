//! Binding a pinned library to the admitted verifier, shared by the worker and kernel pods.

use super::Environment;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Library-only metadata. Kernel profiles, reference tables and executable
/// paths always come from the currently admitted verifier, not the library
/// image, so updating the verifier cannot leave an older verdict policy active.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LibraryImage {
    schema: String,
    id: String,
    pub toolchain: String,
    lean_githash: String,
    packages: BTreeMap<String, String>,
    lean_path: Vec<PathBuf>,
    packages_dir: Option<PathBuf>,
}

fn library_dir(root: &Path, relative: &Path) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        !relative.as_os_str().is_empty()
            && relative
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_))),
        "library path {} must be relative to its image",
        relative.display()
    );
    let path = root.join(relative);
    anyhow::ensure!(
        path.canonicalize()?.starts_with(root.canonicalize()?),
        "library path {} leaves its image",
        path.display()
    );
    drop(std::fs::read_dir(&path)?);
    Ok(path)
}

impl LibraryImage {
    /// Read only the library descriptor of the named image.
    pub fn read(root: &Path, id: &str) -> anyhow::Result<Self> {
        let library: Self = serde_json::from_slice(&std::fs::read(root.join("library.json"))?)?;
        anyhow::ensure!(
            library.schema == "qed.library/v1" && library.id == id,
            "environment volume {id} has the wrong descriptor"
        );
        anyhow::ensure!(
            !library.lean_path.is_empty() && !library.packages.is_empty(),
            "environment {id} must contain a pinned compiled library"
        );
        anyhow::ensure!(
            library.packages.values().all(|rev| rev.len() == 40
                && rev
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())),
            "environment {id} contains an unpinned package"
        );
        Ok(library)
    }

    /// The caller sets the image reference from the actual mount. No path in the library
    /// supplies a command, kernel profile, reference table or toolchain.
    pub fn bind(
        self,
        root: PathBuf,
        core: &Environment,
        lean_githash: &str,
    ) -> anyhow::Result<Environment> {
        anyhow::ensure!(
            core.toolchain == self.toolchain && core.packages.is_empty(),
            "library {} needs its core verifier",
            self.id
        );
        anyhow::ensure!(
            !lean_githash.is_empty() && lean_githash == self.lean_githash,
            "environment {} was built with a different Lean build",
            self.id
        );
        let mut env = core.clone();
        (env.kernel_profile, env.kernels) = core.library_profile()?;
        env.id = self.id;
        env.lean_path = self
            .lean_path
            .iter()
            .map(|p| library_dir(&root, p))
            .collect::<anyhow::Result<_>>()?;
        env.packages_dir = self
            .packages_dir
            .as_ref()
            .map(|p| library_dir(&root, p))
            .transpose()?;
        env.check_one_dir_per_root()?;
        env.read_only.push(root);
        env.packages = self.packages;
        env.roots = env.module_roots(&[])?.into_iter().collect();
        Ok(env)
    }
}
