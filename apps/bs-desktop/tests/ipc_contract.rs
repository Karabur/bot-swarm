//! The IPC contract between the desktop host and its WebViews (skins, the Skin SDK and the
//! trusted Core pages).
//!
//! Casing convention (review-3 U1): every `#[tauri::command]` takes snake_case argument names,
//! so the keys a page sends are the Rust parameter names, byte for byte. Tauri's default would
//! expect camelCase, and a mix of the two made most SDK calls fail with "missing key".

use std::fs;
use std::path::{Path, PathBuf};

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_sources() -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![src_dir()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|e| e == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

#[test]
fn every_command_uses_snake_case_argument_names() {
    let mut offenders = Vec::new();
    let mut seen = 0usize;
    for path in rust_sources() {
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if !trimmed.starts_with("#[tauri::command") {
                continue;
            }
            seen += 1;
            if trimmed != r#"#[tauri::command(rename_all = "snake_case")]"# {
                offenders.push(format!("{}:{}: {trimmed}", path.display(), idx + 1));
            }
        }
    }
    assert!(
        seen > 0,
        "no #[tauri::command] found under {}",
        src_dir().display()
    );
    assert!(
        offenders.is_empty(),
        "every command must use #[tauri::command(rename_all = \"snake_case\")]:\n{}",
        offenders.join("\n")
    );
}

/// `bot_save_workspace` takes the raw `bot.toml` the SDK editor sends (review-3 U2).
#[test]
fn bot_save_accepts_raw_bot_toml_or_a_parsed_manifest() -> anyhow::Result<()> {
    use bs_desktop::ipc_commands::resolve_bot_manifest_arg;

    let raw = "name = \"Helper\"\nharness = \"claude\"\nmax_concurrent_sessions = 2\n";
    let parsed = resolve_bot_manifest_arg(None, Some(raw.to_owned()))?;
    assert_eq!(parsed.name, "Helper");
    assert_eq!(parsed.max_concurrent_sessions, 2);

    let again = resolve_bot_manifest_arg(Some(parsed.clone()), None)?;
    assert_eq!(again.name, parsed.name);

    let bad = resolve_bot_manifest_arg(None, Some("name = ".to_owned()));
    assert!(
        bad.is_err_and(|e| e.to_string().contains("bot.toml is not valid")),
        "invalid TOML must be refused with a clear error"
    );
    assert!(resolve_bot_manifest_arg(None, None).is_err());
    assert!(resolve_bot_manifest_arg(Some(parsed), Some(raw.to_owned())).is_err());
    Ok(())
}
