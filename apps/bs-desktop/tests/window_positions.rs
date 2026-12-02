//! A skin window's position is saved when it moves and used again after a restart (`T6.2`).

use anyhow::Result;
use bs_desktop::state::{AckTestExecutor, DesktopHostState, WINDOW_POSITIONS_FILE};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_storage::AppPaths;
use std::sync::Arc;
use std::time::Duration;
use tempfile::TempDir;

async fn new_state(tmp: &TempDir) -> Result<DesktopHostState> {
    let paths = AppPaths::new(tmp.path().join("bshome"));
    let sdk_dir = tmp.path().join("sdk-dist");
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
async fn a_moved_window_position_survives_a_restart() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;
    assert_eq!(state.window_position("bundled.skin-iron-hud"), None);

    // A drag sends many moves; the last one counts and the file is written once.
    for x in 0..20 {
        state.remember_window_position("bundled.skin-iron-hud", [f64::from(x), 40.0]);
    }
    state.remember_window_position("bundled.skin-iron-hud", [120.5, 40.0]);
    state.remember_window_position("bundled.skin-iron-hud", [f64::NAN, 1.0]);
    assert_eq!(
        state.window_position("bundled.skin-iron-hud"),
        Some([120.5, 40.0])
    );

    let file = tmp.path().join("bshome").join(WINDOW_POSITIONS_FILE);
    for _ in 0..50 {
        if file.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(file.is_file(), "positions were not saved");
    drop(state);

    let restarted = new_state(&tmp).await?;
    assert_eq!(
        restarted.window_position("bundled.skin-iron-hud"),
        Some([120.5, 40.0])
    );
    Ok(())
}
