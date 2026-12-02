//! Build script: Tauri codegen plus the embedded `BOT_SWARM_BUILD_ID` used by live update.
//!
//! `./run.sh` passes `BOT_SWARM_BUILD_ID` explicitly, so the embedded ID always equals the
//! name of the versioned install directory. Plain `cargo build` falls back to
//! `<version>+<git sha>[-dirty]-<UTC timestamp>` computed here.

use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=BOT_SWARM_BUILD_ID");
    let build_id = std::env::var("BOT_SWARM_BUILD_ID")
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(fallback_build_id);
    println!("cargo:rustc-env=BOT_SWARM_BUILD_ID={build_id}");

    tauri_build::build();
}

fn fallback_build_id() -> String {
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".to_owned());
    let sha = command_stdout("git", &["rev-parse", "--short", "HEAD"])
        .unwrap_or_else(|| "nogit".to_owned());
    let dirty =
        command_stdout("git", &["status", "--porcelain"]).is_some_and(|out| !out.is_empty());
    let timestamp = command_stdout("date", &["-u", "+%Y%m%dT%H%M%SZ"])
        .unwrap_or_else(|| "00000000T000000Z".to_owned());
    let dirty_suffix = if dirty { "-dirty" } else { "" };
    format!("{version}+{sha}{dirty_suffix}-{timestamp}")
}

fn command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let output = Command::new(program).args(args).output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}
