//! Safe `.zip` package importer (zip-slip blocked) and exporter (`T5.4`, `FR-U12`).

use crate::error::{PluginError, Result};
use crate::manifest::ExtensionManifest;
use crate::overlay::{collect_relative_files, copy_dir_recursive};
use std::fs::{self, File};
use std::io::{Cursor, Read, Seek, Write};
use std::path::{Component, Path, PathBuf};
use ulid::Ulid;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

pub(crate) struct TempStagingDir {
    path: PathBuf,
}

impl TempStagingDir {
    pub(crate) fn new(prefix: &str) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!(
            "{prefix}_{}",
            Ulid::new().to_string().to_lowercase()
        ));
        fs::create_dir_all(&dir)?;
        Ok(Self { path: dir })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempStagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Validates a zip entry path to block absolute paths, drive prefixes, and `..` traversal.
pub fn validate_zip_entry_name(raw_name: &str) -> Result<PathBuf> {
    if raw_name.is_empty() || raw_name.contains('\0') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    if raw_name.starts_with('/') || raw_name.starts_with('\\') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    // Reject backslashes that might smuggle `..\` on mixed platforms
    if raw_name.contains('\\') {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }

    let path = Path::new(raw_name);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(PluginError::InvalidZipPath(raw_name.to_owned()));
    }
    Ok(clean)
}

/// Imports a `.zip` package into `installed_dir/<manifest.id>/` after blocking any
/// zip-slip traversal entries and validating `manifest.toml`.
pub fn import_zip(zip_path: &Path, installed_dir: &Path) -> Result<ExtensionManifest> {
    let file = File::open(zip_path)?;
    let staging = TempStagingDir::new("bs_import")?;
    extract_zip_reader_safely(file, staging.path())?;

    let pkg_root = locate_manifest_root(staging.path())?;
    let manifest = ExtensionManifest::from_file(&pkg_root.join("manifest.toml"))?;

    fs::create_dir_all(installed_dir)?;
    let target_dir = installed_dir.join(&manifest.id);
    if target_dir.exists() {
        fs::remove_dir_all(&target_dir)?;
    }
    copy_dir_recursive(&pkg_root, &target_dir)?;

    Ok(manifest)
}

/// Exports a package directory to a `.zip` archive after validating `manifest.toml`.
pub fn export_zip(package_dir: &Path, out_zip_path: &Path) -> Result<()> {
    let _manifest = ExtensionManifest::from_file(&package_dir.join("manifest.toml"))?;
    if let Some(parent) = out_zip_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let bytes = zip_dir_to_bytes(package_dir)?;
    fs::write(out_zip_path, bytes)?;
    Ok(())
}

/// Serializes all files inside `dir` deterministically into an in-memory `.zip` archive.
pub fn zip_dir_to_bytes(dir: &Path) -> Result<Vec<u8>> {
    let files = collect_relative_files(dir)?;
    let mut cursor = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut cursor);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for (rel, full_path) in files {
            writer.start_file(&rel, options)?;
            let content = fs::read(&full_path)?;
            writer.write_all(&content)?;
        }
        writer.finish()?;
    }
    Ok(cursor.into_inner())
}

/// Safely extracts an in-memory `.zip` archive into `dest_dir` (blocking zip-slip).
pub fn extract_zip_bytes_safely(bytes: &[u8], dest_dir: &Path) -> Result<()> {
    extract_zip_reader_safely(Cursor::new(bytes), dest_dir)
}

fn extract_zip_reader_safely<R: Read + Seek>(reader: R, dest_dir: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(reader)?;
    fs::create_dir_all(dest_dir)?;

    // First pass: validate EVERY entry path before writing anything to disk.
    for idx in 0..archive.len() {
        let entry = archive.by_index(idx)?;
        let name = entry.name().to_owned();
        if entry.is_dir() {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() {
                validate_zip_entry_name(trimmed)?;
            }
        } else {
            validate_zip_entry_name(&name)?;
        }
    }

    for idx in 0..archive.len() {
        let mut entry = archive.by_index(idx)?;
        let name = entry.name().to_owned();
        if entry.is_dir() {
            let trimmed = name.trim_end_matches('/');
            if !trimmed.is_empty() {
                let rel = validate_zip_entry_name(trimmed)?;
                fs::create_dir_all(dest_dir.join(rel))?;
            }
            continue;
        }
        let rel = validate_zip_entry_name(&name)?;
        let out_path = dest_dir.join(&rel);
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut buf = Vec::new();
        entry.read_to_end(&mut buf)?;
        fs::write(&out_path, &buf)?;
    }

    Ok(())
}

fn locate_manifest_root(staging_dir: &Path) -> Result<PathBuf> {
    if staging_dir.join("manifest.toml").is_file() {
        return Ok(staging_dir.to_path_buf());
    }
    let mut subdirs = Vec::new();
    for entry in fs::read_dir(staging_dir)? {
        let entry = entry?;
        if entry.path().is_dir() {
            subdirs.push(entry.path());
        }
    }
    if subdirs.len() == 1 && subdirs[0].join("manifest.toml").is_file() {
        return Ok(subdirs.remove(0));
    }
    Err(PluginError::ManifestParse(
        "zip archive missing manifest.toml at root".to_owned(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    #[test]
    fn rejects_zip_slip_traversal_entries() -> Result<()> {
        let tmp = TempDir::new()?;
        let evil_zip = tmp.path().join("evil.zip");
        {
            let file = File::create(&evil_zip)?;
            let mut zw = ZipWriter::new(file);
            let opts = SimpleFileOptions::default();
            zw.start_file("../../etc/passwd", opts)?;
            zw.write_all(b"pwned")?;
            zw.finish()?;
        }

        let installed = tmp.path().join("installed");
        let err = import_zip(&evil_zip, &installed);
        assert!(
            matches!(err, Err(PluginError::InvalidZipPath(_))),
            "expected InvalidZipPath, got {err:?}"
        );
        assert!(!tmp.path().join("etc").exists());

        // Also verify absolute path rejection
        let abs_zip = tmp.path().join("abs.zip");
        {
            let file = File::create(&abs_zip)?;
            let mut zw = ZipWriter::new(file);
            zw.start_file("/tmp/evil.txt", SimpleFileOptions::default())?;
            zw.write_all(b"x")?;
            zw.finish()?;
        }
        assert!(matches!(
            import_zip(&abs_zip, &installed),
            Err(PluginError::InvalidZipPath(_))
        ));
        Ok(())
    }

    #[test]
    fn export_and_import_round_trip_valid_package() -> Result<()> {
        let tmp = TempDir::new()?;
        let src = tmp.path().join("src_pkg");
        fs::create_dir_all(&src)?;
        fs::write(
            src.join("manifest.toml"),
            "id = \"shared-skin\"\nkind = \"skin\"\nversion = \"0.2.0\"\napi_version = 1\n",
        )?;
        fs::write(src.join("index.html"), "<h1>Hi</h1>")?;

        let archive_path = tmp.path().join("shared-skin.zip");
        export_zip(&src, &archive_path)?;

        let installed = tmp.path().join("installed");
        let manifest = import_zip(&archive_path, &installed)?;
        assert_eq!(manifest.id, "shared-skin");
        assert_eq!(
            fs::read_to_string(installed.join("shared-skin/index.html"))?,
            "<h1>Hi</h1>"
        );
        Ok(())
    }
}
