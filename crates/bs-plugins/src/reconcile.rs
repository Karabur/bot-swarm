//! Non-blocking upgrade reconciliation, Override Graduation, and `diffy` 3-way merge (`T5.6`, `FR-U12`, `FR-S12`).

use crate::error::{PluginError, Result};
use crate::overlay::{
    collect_relative_files, compute_dir_tree_hash, compute_upstream_content_hash, OverlayResolver,
    PackageLayer,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Upgrade reconciliation status for a package with an active `packages/local/<id>/` override.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UpgradeStatus {
    /// No local override exists, or local override sits cleanly on top of current bundled rev.
    UpToDate,
    /// Local override matches the new bundled release (or a known upstream patch hash) and
    /// can be retired back to official `bundled/` with 1 click.
    GraduationReady {
        package_id: String,
        local_hash: String,
        bundled_hash: String,
    },
    /// Both `bundled/` and `local/` diverged from `base_upstream_rev`; `local/` stays active
    /// while 3-way merge preview is available.
    MergeRequired {
        package_id: String,
        base_rev: Option<String>,
        local_hash: String,
        bundled_hash: String,
    },
    /// Package exists only in `packages/local/` with no `bundled/` counterpart.
    LocalOnly { package_id: String },
}

/// Per-file outcome of a 3-way text merge via `diffy::merge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FileMergeResult {
    Clean {
        path: String,
        merged_content: String,
    },
    Conflict {
        path: String,
        merged_with_markers: String,
    },
    Binary {
        path: String,
    },
}

/// Preview of a 3-way merge across all files in a forked package.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreeWayMergePreview {
    pub package_id: String,
    pub has_conflicts: bool,
    pub files: Vec<FileMergeResult>,
}

/// Non-blocking startup/upgrade check for a package in `OverlayResolver`.
pub fn check_upgrade_status(
    resolver: &OverlayResolver,
    package_id: &str,
    known_upstream_patch_hashes: &[String],
) -> Result<UpgradeStatus> {
    let Some(local) = resolver.resolve_in_layer(PackageLayer::Local, package_id)? else {
        return Ok(UpgradeStatus::UpToDate);
    };
    let Some(bundled) = resolver.resolve_in_layer(PackageLayer::Bundled, package_id)? else {
        return Ok(UpgradeStatus::LocalOnly {
            package_id: package_id.to_owned(),
        });
    };

    let local_raw_hash = compute_dir_tree_hash(&local.path)?;
    let bundled_raw_hash = compute_dir_tree_hash(&bundled.path)?;
    let local_content_hash = compute_upstream_content_hash(&local.path)?;
    let bundled_content_hash = compute_upstream_content_hash(&bundled.path)?;

    let matches_known_patch = known_upstream_patch_hashes.iter().any(|h| {
        let bare = h.strip_prefix("sha256:").unwrap_or(h);
        bare == local_content_hash || bare == local_raw_hash
    });

    if local_content_hash == bundled_content_hash || matches_known_patch {
        return Ok(UpgradeStatus::GraduationReady {
            package_id: package_id.to_owned(),
            local_hash: local_content_hash,
            bundled_hash: bundled_content_hash,
        });
    }

    let bundled_rev = format!("sha256:{bundled_raw_hash}");
    if local.manifest.base_upstream_rev.as_deref() == Some(bundled_rev.as_str()) {
        return Ok(UpgradeStatus::UpToDate);
    }

    Ok(UpgradeStatus::MergeRequired {
        package_id: package_id.to_owned(),
        base_rev: local.manifest.base_upstream_rev,
        local_hash: local_content_hash,
        bundled_hash: bundled_content_hash,
    })
}

/// Retires `packages/local/<package_id>/` back to the official `bundled/` package upon graduation.
///
/// Only a [`UpgradeStatus::GraduationReady`] override is retired: one whose content is
/// already in `bundled/`, so nothing of the user's work is lost. Any other status is refused.
/// Callers should snapshot the override first so the retire can be undone.
pub fn retire_local_override(resolver: &OverlayResolver, package_id: &str) -> Result<()> {
    crate::manifest::validate_package_id(package_id)?;
    let local_path = resolver.local_dir.join(package_id);
    if !local_path.exists() {
        return Err(PluginError::PackageNotFound(package_id.to_owned()));
    }
    match check_upgrade_status(resolver, package_id, &[])? {
        UpgradeStatus::GraduationReady { .. } => {}
        UpgradeStatus::LocalOnly { .. } => {
            return Err(PluginError::PackageNotFound(format!(
                "cannot retire `{package_id}` without a bundled counterpart"
            )));
        }
        other => {
            return Err(PluginError::PermissionDenied(format!(
                "the local override of `{package_id}` differs from the bundled package \
                 ({other:?}); only an override that graduated can be retired"
            )));
        }
    }
    // Rename aside first, so the override is either fully there or fully gone.
    let retired = resolver.local_dir.join(format!(
        ".retired-{package_id}-{}",
        ulid::Ulid::new().to_string().to_lowercase()
    ));
    fs::rename(&local_path, &retired)?;
    if let Err(err) = fs::remove_dir_all(&retired) {
        tracing::warn!(path = %retired.display(), error = %err, "could not remove the retired override");
    }
    Ok(())
}

/// Runs a non-destructive 3-way merge preview between `base_dir` (original fork base),
/// `local_dir` (user/AI edits), and `bundled_dir` (new upstream release) via `diffy::merge`.
pub fn preview_three_way_merge(
    package_id: &str,
    base_dir: &Path,
    local_dir: &Path,
    bundled_dir: &Path,
) -> Result<ThreeWayMergePreview> {
    let mut rel_paths = BTreeSet::new();
    for dir in [base_dir, local_dir, bundled_dir] {
        if dir.is_dir() {
            for (rel, _) in collect_relative_files(dir)? {
                rel_paths.insert(rel);
            }
        }
    }

    let mut files = Vec::with_capacity(rel_paths.len());
    let mut has_conflicts = false;

    for rel in rel_paths {
        let base_bytes = read_optional_bytes(&base_dir.join(&rel))?;
        let local_bytes = read_optional_bytes(&local_dir.join(&rel))?;
        let bundled_bytes = read_optional_bytes(&bundled_dir.join(&rel))?;

        let base_text = bytes_to_utf8_opt(&base_bytes);
        let local_text = bytes_to_utf8_opt(&local_bytes);
        let bundled_text = bytes_to_utf8_opt(&bundled_bytes);

        match (base_text, local_text, bundled_text) {
            (Some(b), Some(l), Some(u)) => match diffy::merge(&b, &l, &u) {
                Ok(merged) => files.push(FileMergeResult::Clean {
                    path: rel,
                    merged_content: merged,
                }),
                Err(conflict) => {
                    has_conflicts = true;
                    files.push(FileMergeResult::Conflict {
                        path: rel,
                        merged_with_markers: conflict,
                    });
                }
            },
            _ => files.push(FileMergeResult::Binary { path: rel }),
        }
    }

    Ok(ThreeWayMergePreview {
        package_id: package_id.to_owned(),
        has_conflicts,
        files,
    })
}

fn read_optional_bytes(path: &Path) -> Result<Option<Vec<u8>>> {
    if path.is_file() {
        Ok(Some(fs::read(path)?))
    } else {
        Ok(None)
    }
}

fn bytes_to_utf8_opt(bytes: &Option<Vec<u8>>) -> Option<String> {
    match bytes {
        None => Some(String::new()),
        Some(b) => std::str::from_utf8(b).ok().map(ToOwned::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::Result;
    use tempfile::TempDir;

    fn write_sample(dir: &Path, id: &str, code: &str) -> Result<()> {
        fs::create_dir_all(dir)?;
        fs::write(
            dir.join("manifest.toml"),
            format!("id = \"{id}\"\nkind = \"plugin\"\nversion = \"1.0.0\"\napi_version = 1\n"),
        )?;
        fs::write(dir.join("plugin.ts"), code)?;
        Ok(())
    }

    #[test]
    fn detects_override_graduation_when_upstream_matches_local() -> Result<()> {
        let tmp = TempDir::new()?;
        let resolver = OverlayResolver::new(
            tmp.path().join("local"),
            tmp.path().join("installed"),
            tmp.path().join("bundled"),
        );

        write_sample(&resolver.bundled_dir.join("hud"), "hud", "const x = 1;\n")?;
        let local_dir = resolver.fork_to_local("hud")?;

        // Local applies a fix
        fs::write(local_dir.join("plugin.ts"), "const x = 2;\n")?;
        let status_before = check_upgrade_status(&resolver, "hud", &[])?;
        assert!(matches!(status_before, UpgradeStatus::UpToDate));

        // Upstream ships the exact same fix in bundled/
        write_sample(&resolver.bundled_dir.join("hud"), "hud", "const x = 2;\n")?;
        let status_after = check_upgrade_status(&resolver, "hud", &[])?;
        assert!(
            matches!(status_after, UpgradeStatus::GraduationReady { .. }),
            "expected GraduationReady, got {status_after:?}"
        );

        retire_local_override(&resolver, "hud")?;
        assert!(!local_dir.exists());
        Ok(())
    }

    /// review-3 P6: an override with the user's own changes is never retired.
    #[test]
    fn retire_refuses_an_override_that_has_not_graduated() -> Result<()> {
        let tmp = TempDir::new()?;
        let resolver = OverlayResolver::new(
            tmp.path().join("local"),
            tmp.path().join("installed"),
            tmp.path().join("bundled"),
        );
        write_sample(&resolver.bundled_dir.join("hud"), "hud", "const x = 1;\n")?;
        let local_dir = resolver.fork_to_local("hud")?;
        fs::write(local_dir.join("plugin.ts"), "const x = 2;\n")?;
        // Upstream moved on differently: a merge is required.
        write_sample(&resolver.bundled_dir.join("hud"), "hud", "const x = 3;\n")?;
        assert!(retire_local_override(&resolver, "hud").is_err());
        assert_eq!(
            fs::read_to_string(local_dir.join("plugin.ts"))?,
            "const x = 2;\n"
        );

        // A local-only package has nothing to fall back to.
        write_sample(&resolver.local_dir.join("solo"), "solo", "const s = 1;\n")?;
        assert!(retire_local_override(&resolver, "solo").is_err());
        assert!(resolver.local_dir.join("solo").is_dir());
        Ok(())
    }

    #[test]
    fn diffy_three_way_merge_handles_clean_and_conflict_cases() -> Result<()> {
        let tmp = TempDir::new()?;
        let base = tmp.path().join("base");
        let local = tmp.path().join("local");
        let bundled = tmp.path().join("bundled");

        // Clean non-overlapping merge on separate lines
        write_sample(&base, "skin", "line1\nline2\nline3\nline4\n")?;
        write_sample(&local, "skin", "line1-local\nline2\nline3\nline4\n")?;
        write_sample(&bundled, "skin", "line1\nline2\nline3\nline4-upstream\n")?;

        let clean_preview = preview_three_way_merge("skin", &base, &local, &bundled)?;
        assert!(!clean_preview.has_conflicts);
        let plugin_res = clean_preview
            .files
            .iter()
            .find(|f| matches!(f, FileMergeResult::Clean { path, .. } if path == "plugin.ts"))
            .expect("plugin.ts merged cleanly");
        if let FileMergeResult::Clean { merged_content, .. } = plugin_res {
            assert!(merged_content.contains("line1-local"));
            assert!(merged_content.contains("line4-upstream"));
        }

        // Overlapping conflict on the same line
        fs::write(
            local.join("plugin.ts"),
            "line1-local\nline2\nline3\nline4\n",
        )?;
        fs::write(
            bundled.join("plugin.ts"),
            "line1-upstream\nline2\nline3\nline4\n",
        )?;
        let conflict_preview = preview_three_way_merge("skin", &base, &local, &bundled)?;
        assert!(conflict_preview.has_conflicts);
        assert!(conflict_preview.files.iter().any(|f| matches!(
            f,
            FileMergeResult::Conflict { path, merged_with_markers }
                if path == "plugin.ts" && merged_with_markers.contains("<<<<<<<")
        )));
        Ok(())
    }
}
