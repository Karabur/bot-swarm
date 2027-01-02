//! Integration tests for desktop `project_files_*` IPC commands:
//! multi-mount listing, Markdown/text/image/binary reading, local vs remote search scoping,
//! shared note writing, and per-project + global recent files persistence.

use anyhow::Result;
use bs_desktop::ipc_commands::project_save_manifest_impl;
use bs_desktop::project_files_commands::{
    project_files_list_impl, project_files_mounts_impl, project_files_read_impl,
    project_files_recent_impl, project_files_record_recent_impl, project_files_resolve_impl,
    project_files_search_impl, project_files_write_note_impl, FileContentKind,
};
use bs_desktop::state::AckTestExecutor;
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::DesktopHostState;
use bs_proto::{ContextMountSpec, ProjectId, ProjectManifest};
use bs_storage::AppPaths;
use std::sync::Arc;
use tempfile::TempDir;

// Minimal valid 1x1 PNG bytes.
const TINY_PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
    0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
    0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
    0x44, 0xae, 0x42, 0x60, 0x82,
];

async fn test_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("home"));
    let sdk_dir = tmp.path().join("sdk");
    std::fs::create_dir_all(&sdk_dir)?;
    Ok(DesktopHostState::init_with_deps(
        paths,
        sdk_dir,
        Arc::new(AckTestExecutor),
        Arc::new(MockBiometricVerifier::allow()),
    )
    .await?)
}

#[tokio::test]
async fn project_files_browses_multiple_mounts_reads_formats_and_tracks_recent() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = test_state(&tmp).await?;

    let docs_dir = tmp.path().join("product-docs");
    let code_dir = tmp.path().join("billing-app");
    std::fs::create_dir_all(docs_dir.join("specs"))?;
    std::fs::create_dir_all(code_dir.join("src"))?;
    std::fs::write(
        docs_dir.join("specs/roadmap.md"),
        "# Roadmap\nShip in-app file navigation.\n",
    )?;
    std::fs::write(docs_dir.join("diagram.png"), TINY_PNG)?;
    std::fs::write(docs_dir.join("archive.bin"), [0x00, 0x01, 0x02, 0xff])?;
    std::fs::write(
        code_dir.join("src/lib.rs"),
        "pub fn billing() -> u64 { 42 }\n",
    )?;

    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            project_id: ProjectId::new("proj_alpha"),
            name: "Alpha".to_owned(),
            icon: None,
            bots: Vec::new(),
            context: vec![
                ContextMountSpec::LocalDir {
                    path: docs_dir.clone(),
                    label: Some("Product Docs".to_owned()),
                },
                ContextMountSpec::LocalDir {
                    path: code_dir.clone(),
                    label: None,
                },
                ContextMountSpec::GoogleDrive {
                    folder_id: "folder_specs".to_owned(),
                    credential: "gdrive_oauth".to_owned(),
                    cache_mirror: false,
                },
            ],
        },
    )
    .await?;

    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            project_id: ProjectId::new("proj_beta"),
            name: "Beta".to_owned(),
            icon: None,
            bots: Vec::new(),
            context: Vec::new(),
        },
    )
    .await?;

    // 1. Mounts list configured resources first with friendly labels, then Shared Notes.
    let mounts = project_files_mounts_impl(&state, "proj_alpha".to_owned()).await?;
    assert!(!mounts.pending_config_trust);
    let labels: Vec<&str> = mounts.mounts.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(
        labels,
        vec![
            "Product Docs",
            "billing-app",
            "Google Drive",
            "Shared Notes"
        ]
    );
    assert!(mounts.mounts[0].root_path.is_some());
    assert!(!mounts.mounts[0].remote);
    assert!(mounts.mounts[2].remote);
    assert!(mounts.mounts[3].writable);
    assert!(mounts.mounts[3].root_path.is_none());

    // 2. Listing a folder returns sorted directories first, then files, with real insert_paths.
    let root_list = project_files_list_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir".to_owned(),
        None,
    )
    .await?;
    assert!(root_list.items[0].is_dir);
    assert_eq!(root_list.items[0].name, "specs");

    let specs_list = project_files_list_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir".to_owned(),
        Some("specs".to_owned()),
    )
    .await?;
    assert_eq!(specs_list.items.len(), 1);
    assert_eq!(specs_list.items[0].name, "roadmap.md");
    assert_eq!(
        specs_list.items[0].insert_path,
        std::fs::canonicalize(docs_dir.join("specs/roadmap.md"))?
            .to_string_lossy()
            .into_owned()
    );

    // 3. Reading Markdown, code, PNG image, and binary files detects each kind cleanly.
    let md = project_files_read_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir".to_owned(),
        "local://local_dir/specs/roadmap.md".to_owned(),
        None,
        Some(true),
    )
    .await?;
    assert_eq!(md.content_kind, FileContentKind::Markdown);
    assert_eq!(md.mime_type, "text/markdown");
    assert!(md.content.contains("# Roadmap"));

    let img = project_files_read_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir".to_owned(),
        "local://local_dir/diagram.png".to_owned(),
        None,
        Some(true),
    )
    .await?;
    assert_eq!(img.content_kind, FileContentKind::Image);
    assert_eq!(img.mime_type, "image/png");
    assert!(img
        .data_url
        .as_deref()
        .is_some_and(|u| u.starts_with("data:image/png;base64,")));

    let bin = project_files_read_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir".to_owned(),
        "local://local_dir/archive.bin".to_owned(),
        None,
        Some(false),
    )
    .await?;
    assert_eq!(bin.content_kind, FileContentKind::Binary);
    assert!(bin.content.is_empty());

    // 4. Local-only search finds hits across both local folders and reports skipped_remote = true.
    let search = project_files_search_impl(
        &state,
        "proj_alpha".to_owned(),
        "billing".to_owned(),
        None,
        Some(false),
        Some(20),
    )
    .await?;
    assert!(search.skipped_remote);
    assert!(search.hits.iter().any(|h| h.name == "lib.rs"));

    // 5. Writing a Shared Note works, returns Markdown, and records it in recent files.
    let note = project_files_write_note_impl(
        &state,
        "proj_beta".to_owned(),
        "decisions/adr-01.md".to_owned(),
        "# ADR 01\nUse SQLite.\n".to_owned(),
    )
    .await?;
    assert_eq!(note.content_kind, FileContentKind::Markdown);
    assert!(note.writable);
    assert_eq!(
        note.insert_path,
        "local://project_context/decisions/adr-01.md"
    );

    // 6. Recent files support both per-project and global queries.
    project_files_record_recent_impl(
        &state,
        "proj_alpha".to_owned(),
        "local_dir_2".to_owned(),
        "local://local_dir_2/src/lib.rs".to_owned(),
        "lib.rs".to_owned(),
        "src/lib.rs".to_owned(),
        std::fs::canonicalize(code_dir.join("src/lib.rs"))?
            .to_string_lossy()
            .into_owned(),
        "local_dir".to_owned(),
    )
    .await?;

    let alpha_recent =
        project_files_recent_impl(&state, Some("proj_alpha".to_owned()), Some(10)).await?;
    assert_eq!(alpha_recent.len(), 3);
    assert_eq!(alpha_recent[0].name, "lib.rs");

    let global_recent = project_files_recent_impl(&state, None, Some(10)).await?;
    assert_eq!(global_recent.len(), 4);
    assert!(global_recent
        .iter()
        .any(|r| r.project_id == ProjectId::new("proj_beta")));
    Ok(())
}

#[tokio::test]
async fn project_files_resolve_matches_real_project_files_and_rejects_escapes() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = test_state(&tmp).await?;

    let game_dir = tmp.path().join("my-game");
    std::fs::create_dir_all(game_dir.join("docs/concept"))?;
    std::fs::create_dir_all(game_dir.join("src"))?;
    let png1 = game_dir.join("docs/concept/demo1_plain_forest_key_v2.png");
    let png2 = game_dir.join("docs/concept/demo2_cliff_fortress_key_v2.png");
    let main_rs = game_dir.join("src/main.rs");
    std::fs::write(&png1, TINY_PNG)?;
    std::fs::write(&png2, TINY_PNG)?;
    std::fs::write(&main_rs, "fn main() {\n    println!(\"hi\");\n}\n")?;

    // File outside the project + symlink escaping the mount must never resolve.
    let outside = tmp.path().join("outside.png");
    std::fs::write(&outside, TINY_PNG)?;
    std::os::unix::fs::symlink(&outside, game_dir.join("docs/escape.png"))?;

    project_save_manifest_impl(
        &state,
        None,
        ProjectManifest {
            project_id: ProjectId::new("proj_game"),
            name: "Game".to_owned(),
            icon: None,
            bots: Vec::new(),
            context: vec![ContextMountSpec::LocalDir {
                path: game_dir.clone(),
                label: None,
            }],
        },
    )
    .await?;

    let abs_png1 = std::fs::canonicalize(&png1)?.to_string_lossy().into_owned();
    let abs_outside = std::fs::canonicalize(&outside)?
        .to_string_lossy()
        .into_owned();

    let resolved = project_files_resolve_impl(
        &state,
        "proj_game".to_owned(),
        vec![
            "docs/concept/demo1_plain_forest_key_v2.png".to_owned(),
            "./docs/concept/demo2_cliff_fortress_key_v2.png".to_owned(),
            "src/main.rs:2".to_owned(),
            "src/main.rs#L2-L3".to_owned(),
            abs_png1.clone(),
            "local://local_dir/src/main.rs".to_owned(),
            // Non-existent, directory, traversal, symlink escape, and outside paths must not match.
            "docs/concept/missing.png".to_owned(),
            "docs/concept".to_owned(),
            "../outside.png".to_owned(),
            "docs/escape.png".to_owned(),
            abs_outside,
        ],
    )
    .await?;

    let queries: Vec<&str> = resolved.iter().map(|r| r.query.as_str()).collect();
    assert_eq!(
        queries,
        vec![
            "docs/concept/demo1_plain_forest_key_v2.png",
            "./docs/concept/demo2_cliff_fortress_key_v2.png",
            "src/main.rs:2",
            "src/main.rs#L2-L3",
            abs_png1.as_str(),
            "local://local_dir/src/main.rs",
        ]
    );
    assert_eq!(
        resolved[0].uri,
        "local://local_dir/docs/concept/demo1_plain_forest_key_v2.png"
    );
    assert_eq!(resolved[0].name, "demo1_plain_forest_key_v2.png");
    assert_eq!(resolved[0].line, None);
    assert_eq!(resolved[2].line, Some(2));
    assert_eq!(resolved[3].line, Some(2));
    assert_eq!(resolved[4].display_path, "docs/concept/demo1_plain_forest_key_v2.png");
    Ok(())
}
