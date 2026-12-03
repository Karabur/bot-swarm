//! 3-layer package overlay resolver (`local/` > `installed/` > `bundled/`) and deterministic tree hashing (`T5.4`, `FR-U12`).

use crate::error::{PluginError, Result};
use crate::manifest::{validate_package_id, ExtensionManifest};
use bs_storage::AppPaths;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// Overlay priority layer (Priority 1 = `Local` > Priority 2 = `Installed` > Priority 3 = `Bundled`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PackageLayer {
    Local = 1,
    Installed = 2,
    Bundled = 3,
}

impl PackageLayer {
    /// Numeric priority (`1` is highest).
    pub fn priority(self) -> u8 {
        self as u8
    }
}

/// Active package resolved from the highest-priority overlay layer.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPackage {
    pub id: String,
    pub layer: PackageLayer,
    pub path: PathBuf,
    pub manifest: ExtensionManifest,
}

/// Resolves packages across `local/`, `installed/`, and `bundled/` directories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OverlayResolver {
    pub local_dir: PathBuf,
    pub installed_dir: PathBuf,
    pub bundled_dir: PathBuf,
}

impl OverlayResolver {
    /// Creates an [`OverlayResolver`] from explicit layer directories.
    pub fn new(
        local_dir: impl Into<PathBuf>,
        installed_dir: impl Into<PathBuf>,
        bundled_dir: impl Into<PathBuf>,
    ) -> Self {
        Self {
            local_dir: local_dir.into(),
            installed_dir: installed_dir.into(),
            bundled_dir: bundled_dir.into(),
        }
    }

    /// Creates an [`OverlayResolver`] rooted at `paths` (`~/.bot-swarm/packages/*`).
    pub fn from_app_paths(paths: &AppPaths) -> Self {
        Self {
            local_dir: paths.packages_local_dir(),
            installed_dir: paths.packages_installed_dir(),
            bundled_dir: paths.packages_bundled_dir(),
        }
    }

    /// Scans all 3 layers and returns the highest-priority [`ResolvedPackage`] per package ID.
    pub fn resolve_all(&self) -> Result<Vec<ResolvedPackage>> {
        let mut by_id: BTreeMap<String, ResolvedPackage> = BTreeMap::new();
        // Scan lowest priority to highest so higher layers override lower ones.
        for (layer, dir) in [
            (PackageLayer::Bundled, &self.bundled_dir),
            (PackageLayer::Installed, &self.installed_dir),
            (PackageLayer::Local, &self.local_dir),
        ] {
            if !dir.is_dir() {
                continue;
            }
            for entry in fs::read_dir(dir)? {
                let entry = entry?;
                let pkg_dir = entry.path();
                if !pkg_dir.is_dir() {
                    continue;
                }
                let manifest_path = pkg_dir.join("manifest.toml");
                if !manifest_path.is_file() {
                    continue;
                }
                let manifest = ExtensionManifest::from_file(&manifest_path)?;
                by_id.insert(
                    manifest.id.clone(),
                    ResolvedPackage {
                        id: manifest.id.clone(),
                        layer,
                        path: pkg_dir,
                        manifest,
                    },
                );
            }
        }
        Ok(by_id.into_values().collect())
    }

    /// Resolves a single package by ID (`local` > `installed` > `bundled`).
    pub fn resolve(&self, package_id: &str) -> Result<Option<ResolvedPackage>> {
        validate_package_id(package_id)?;
        for (layer, dir) in [
            (PackageLayer::Local, &self.local_dir),
            (PackageLayer::Installed, &self.installed_dir),
            (PackageLayer::Bundled, &self.bundled_dir),
        ] {
            if let Some(pkg) = self.load_from_layer_dir(dir, layer, package_id)? {
                return Ok(Some(pkg));
            }
        }
        Ok(None)
    }

    /// Loads a package specifically from one layer (ignoring higher/lower overrides).
    pub fn resolve_in_layer(
        &self,
        layer: PackageLayer,
        package_id: &str,
    ) -> Result<Option<ResolvedPackage>> {
        validate_package_id(package_id)?;
        let dir = match layer {
            PackageLayer::Local => &self.local_dir,
            PackageLayer::Installed => &self.installed_dir,
            PackageLayer::Bundled => &self.bundled_dir,
        };
        self.load_from_layer_dir(dir, layer, package_id)
    }

    fn load_from_layer_dir(
        &self,
        layer_dir: &Path,
        layer: PackageLayer,
        package_id: &str,
    ) -> Result<Option<ResolvedPackage>> {
        let direct = layer_dir.join(package_id);
        if direct.is_dir() && direct.join("manifest.toml").is_file() {
            let manifest = ExtensionManifest::from_file(&direct.join("manifest.toml"))?;
            if manifest.id == package_id {
                return Ok(Some(ResolvedPackage {
                    id: manifest.id.clone(),
                    layer,
                    path: direct,
                    manifest,
                }));
            }
        }
        if !layer_dir.is_dir() {
            return Ok(None);
        }
        for entry in fs::read_dir(layer_dir)? {
            let entry = entry?;
            let path = entry.path();
            if path.is_dir() && path.join("manifest.toml").is_file() {
                let manifest = ExtensionManifest::from_file(&path.join("manifest.toml"))?;
                if manifest.id == package_id {
                    return Ok(Some(ResolvedPackage {
                        id: manifest.id.clone(),
                        layer,
                        path,
                        manifest,
                    }));
                }
            }
        }
        Ok(None)
    }

    /// Copies the active `installed/` or `bundled/` package into `packages/local/<id>/`
    /// and records `base_upstream_rev = "sha256:<tree_hash>"` inside `manifest.toml`.
    pub fn fork_to_local(&self, package_id: &str) -> Result<PathBuf> {
        validate_package_id(package_id)?;
        let local_target = self.local_dir.join(package_id);
        if local_target.is_dir() && local_target.join("manifest.toml").is_file() {
            return Ok(local_target);
        }

        let source = self
            .resolve_in_layer(PackageLayer::Installed, package_id)?
            .or(self.resolve_in_layer(PackageLayer::Bundled, package_id)?)
            .ok_or_else(|| PluginError::PackageNotFound(package_id.to_owned()))?;

        let tree_hash = compute_dir_tree_hash(&source.path)?;
        fs::create_dir_all(&self.local_dir)?;
        copy_dir_recursive(&source.path, &local_target)?;

        let mut forked_manifest = source.manifest;
        forked_manifest.base_upstream_rev = Some(format!("sha256:{tree_hash}"));
        let toml_out = forked_manifest.to_toml_string()?;
        fs::write(local_target.join("manifest.toml"), toml_out)?;

        Ok(local_target)
    }
}

/// Most directory levels below a package root that [`collect_relative_files`] walks.
pub const MAX_PACKAGE_DIR_DEPTH: usize = 64;

/// Collects all regular files under `root` sorted by normalized `/` relative path.
///
/// Symbolic links are skipped, never followed (a link could point outside the package or
/// back at a parent directory). Each directory is visited once (by device and inode), and
/// nesting deeper than [`MAX_PACKAGE_DIR_DEPTH`] is an error. `.git` and `.DS_Store` are
/// skipped. This listing feeds package copies, tree hashes, zip export and upstream PRs.
pub fn collect_relative_files(root: &Path) -> Result<Vec<(String, PathBuf)>> {
    let mut out = Vec::new();
    if !root.is_dir() {
        return Ok(out);
    }
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((cur, depth)) = stack.pop() {
        if !visited.insert(dir_identity(&cur)?) {
            continue;
        }
        let mut entries: Vec<PathBuf> = fs::read_dir(&cur)?
            .filter_map(|e| e.ok().map(|de| de.path()))
            .collect();
        entries.sort();

        for path in entries {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if name == ".git" || name == ".DS_Store" {
                continue;
            }
            let meta = fs::symlink_metadata(&path)?;
            let file_type = meta.file_type();
            if file_type.is_symlink() {
                tracing::warn!(path = %path.display(), "skipping a symbolic link in a package");
                continue;
            }
            if file_type.is_dir() {
                if depth + 1 > MAX_PACKAGE_DIR_DEPTH {
                    return Err(PluginError::ManifestValidation(format!(
                        "the package nests directories deeper than {MAX_PACKAGE_DIR_DEPTH} levels"
                    )));
                }
                stack.push((path, depth + 1));
            } else if file_type.is_file() {
                let rel = path
                    .strip_prefix(root)
                    .map_err(|e| PluginError::ManifestValidation(e.to_string()))?;
                let rel_str = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join("/");
                out.push((rel_str, path));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// Identifies a directory: device and inode on Unix, the canonical path elsewhere.
#[cfg(unix)]
fn dir_identity(dir: &Path) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::metadata(dir)?;
    Ok((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn dir_identity(dir: &Path) -> Result<PathBuf> {
    Ok(fs::canonicalize(dir)?)
}

/// Recursively copies directory contents from `src` to `dst`.
pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for (rel, src_file) in collect_relative_files(src)? {
        let target = dst.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(&src_file, &target)?;
    }
    Ok(())
}

/// Computes a deterministic SHA-256 hex digest over all files in `dir`.
pub fn compute_dir_tree_hash(dir: &Path) -> Result<String> {
    let files = collect_relative_files(dir)?;
    let mut hasher = Sha256::new();
    for (rel, full_path) in files {
        let bytes = fs::read(&full_path)?;
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

/// Computes a deterministic SHA-256 hex digest ignoring `manifest.toml`'s `base_upstream_rev`
/// field so forked-but-identical or graduated overrides match upstream `bundled/` trees.
pub fn compute_upstream_content_hash(dir: &Path) -> Result<String> {
    let files = collect_relative_files(dir)?;
    let mut hasher = Sha256::new();
    for (rel, full_path) in files {
        let bytes = if rel == "manifest.toml" {
            let mut manifest = ExtensionManifest::from_file(&full_path)?;
            manifest.base_upstream_rev = None;
            manifest.to_toml_string()?.into_bytes()
        } else {
            fs::read(&full_path)?
        };
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(&bytes);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    fn write_pkg(root: &Path, id: &str, version: &str, body: &str) -> Result<PathBuf> {
        let dir = root.join(id);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("manifest.toml"),
            format!(
                "id = \"{id}\"\nkind = \"plugin\"\nversion = \"{version}\"\napi_version = 1\nentry = \"plugin.ts\"\n"
            ),
        )?;
        fs::write(dir.join("plugin.ts"), body)?;
        Ok(dir)
    }

    #[cfg(unix)]
    #[test]
    fn collect_relative_files_skips_symlinks_and_survives_cycles() -> Result<()> {
        let tmp = TempDir::new()?;
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside)?;
        fs::write(outside.join("secret.txt"), "do not copy")?;

        let pkg = tmp.path().join("pkg");
        fs::create_dir_all(pkg.join("sub"))?;
        fs::write(pkg.join("manifest.toml"), "id = \"p\"")?;
        fs::write(pkg.join("sub/a.txt"), "a")?;
        std::os::unix::fs::symlink(outside.join("secret.txt"), pkg.join("leak.txt"))?;
        std::os::unix::fs::symlink(&outside, pkg.join("leak_dir"))?;
        std::os::unix::fs::symlink(&pkg, pkg.join("sub/loop"))?;

        let files: Vec<String> = collect_relative_files(&pkg)?
            .into_iter()
            .map(|(rel, _)| rel)
            .collect();
        assert_eq!(
            files,
            vec!["manifest.toml".to_owned(), "sub/a.txt".to_owned()]
        );

        // A copy carries no link and nothing from outside.
        let copy = tmp.path().join("copy");
        copy_dir_recursive(&pkg, &copy)?;
        assert!(!copy.join("leak.txt").exists());
        assert!(!copy.join("leak_dir").exists());
        assert!(copy.join("sub/a.txt").is_file());
        Ok(())
    }

    #[test]
    fn collect_relative_files_limits_nesting() -> Result<()> {
        let tmp = TempDir::new()?;
        let mut deep = tmp.path().join("pkg");
        for _ in 0..=MAX_PACKAGE_DIR_DEPTH {
            deep = deep.join("d");
        }
        fs::create_dir_all(&deep)?;
        fs::write(deep.join("f.txt"), "x")?;
        assert!(collect_relative_files(&tmp.path().join("pkg")).is_err());
        Ok(())
    }

    #[test]
    fn resolves_local_over_installed_over_bundled_and_forks() -> Result<()> {
        let tmp = TempDir::new()?;
        let resolver = OverlayResolver::new(
            tmp.path().join("local"),
            tmp.path().join("installed"),
            tmp.path().join("bundled"),
        );

        write_pkg(&resolver.bundled_dir, "alpha", "1.0.0", "const v = 1;")?;
        write_pkg(&resolver.bundled_dir, "beta", "1.0.0", "const b = 1;")?;
        write_pkg(&resolver.installed_dir, "alpha", "1.1.0", "const v = 2;")?;

        // Priority 2 (`installed`) beats Priority 3 (`bundled`)
        let alpha = resolver.resolve("alpha")?.expect("alpha exists");
        assert_eq!(alpha.layer, PackageLayer::Installed);
        assert_eq!(alpha.manifest.version, semver::Version::new(1, 1, 0));

        // Fork beta from bundled -> local
        let forked_path = resolver.fork_to_local("beta")?;
        assert!(forked_path.starts_with(&resolver.local_dir));
        let beta = resolver.resolve("beta")?.expect("beta exists");
        assert_eq!(beta.layer, PackageLayer::Local);
        assert!(beta
            .manifest
            .base_upstream_rev
            .as_deref()
            .is_some_and(|r| r.starts_with("sha256:")));

        let all = resolver.resolve_all()?;
        assert_eq!(all.len(), 2);
        Ok(())
    }
}
