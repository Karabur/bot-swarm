//! Desktop UI state (window position/size/maximized, active skin, Settings section, and
//! skin-owned state) is saved on exit and restored on the next launch (`T6.2`).

use anyhow::Result;
use bs_desktop::ipc_commands::{require_main_skin_window, skin_activate_impl};
use bs_desktop::state::{
    AckTestExecutor, DesktopHostState, DEFAULT_SKIN_ID, WINDOW_POSITIONS_FILE,
};
use bs_desktop::trusted_ui::touchid_macos::MockBiometricVerifier;
use bs_desktop::trusted_ui::{SettingsSection, TRUSTED_WINDOW_SETTINGS};
use bs_desktop::ui_state::{
    ui_state_get_impl, ui_state_set_impl, WindowGeometry, MAX_SKIN_STATE_KEYS, UI_STATE_FILE,
};
use bs_storage::AppPaths;
use std::collections::BTreeMap;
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

fn install_bundled_skin(tmp: &TempDir, skin_id: &str) -> Result<()> {
    let dir = tmp
        .path()
        .join("bshome")
        .join("packages")
        .join("bundled")
        .join(skin_id);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(
        dir.join("manifest.toml"),
        format!(
            "id = \"{skin_id}\"\n\
             version = \"0.1.0\"\n\
             api_version = 1\n\
             kind = \"skin\"\n\
             name = \"Test Skin\"\n\
             entry = \"index.html\"\n\
             [window]\n\
             width = 900\n\
             height = 600\n"
        ),
    )?;
    std::fs::write(dir.join("index.html"), "<html></html>")?;
    Ok(())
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

    let file = tmp.path().join("bshome").join(UI_STATE_FILE);
    for _ in 0..50 {
        if file.is_file() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(file.is_file(), "UI state was not saved");
    drop(state);

    let restarted = new_state(&tmp).await?;
    assert_eq!(
        restarted.window_position("bundled.skin-iron-hud"),
        Some([120.5, 40.0])
    );
    Ok(())
}

#[tokio::test]
async fn window_size_maximized_active_skin_settings_and_skin_state_flush_on_exit_and_restore(
) -> Result<()> {
    let tmp = TempDir::new()?;
    install_bundled_skin(&tmp, "bundled.skin-classic-dashboard")?;
    install_bundled_skin(&tmp, "bundled.skin-rpg-islands")?;

    let state = new_state(&tmp).await?;
    assert_eq!(state.active_skin_id(), DEFAULT_SKIN_ID);

    // Switch skin, move & resize main window, then maximize (keeping unmaximized bounds).
    skin_activate_impl(&state, "bundled.skin-rpg-islands")?;
    state.remember_window_position("bundled.skin-rpg-islands", [210.0, 95.0]);
    state.remember_window_size("bundled.skin-rpg-islands", [1440.0, 900.0]);
    state.remember_window_size("bundled.skin-rpg-islands", [10.0, 10.0]); // ignored (too small)
    state.remember_window_maximized("bundled.skin-rpg-islands", true);

    // Settings window geometry and last section.
    state.remember_window_position(TRUSTED_WINDOW_SETTINGS, [300.0, 120.0]);
    state.remember_window_size(TRUSTED_WINDOW_SETTINGS, [1100.0, 760.0]);
    state.remember_settings_section(SettingsSection::Sandbox);

    // Skin-owned UI state entries (including explicit JSON `null` values and key removal).
    ui_state_set_impl(
        &state,
        BTreeMap::from([
            (
                "bs-dash-place".to_owned(),
                serde_json::json!({ "kind": "topic", "door": "bot", "botId": "bot_main", "projectId": "proj_acme", "sessionId": "sess_1" }),
            ),
            ("bs-dash-side".to_owned(), serde_json::Value::Null),
            ("stale-key".to_owned(), serde_json::json!(true)),
        ]),
        None,
    )?;
    ui_state_set_impl(&state, BTreeMap::new(), Some(vec!["stale-key".to_owned()]))?;

    // Synchronous exit flush writes immediately without waiting for the 1s debounce.
    state.flush_ui_state()?;
    drop(state);

    let restarted = new_state(&tmp).await?;
    assert_eq!(restarted.active_skin_id(), "bundled.skin-rpg-islands");
    assert_eq!(
        restarted.window_geometry("bundled.skin-rpg-islands"),
        Some(WindowGeometry {
            x: Some(210.0),
            y: Some(95.0),
            width: Some(1440.0),
            height: Some(900.0),
            maximized: true,
        })
    );
    assert_eq!(
        restarted.window_geometry(TRUSTED_WINDOW_SETTINGS),
        Some(WindowGeometry {
            x: Some(300.0),
            y: Some(120.0),
            width: Some(1100.0),
            height: Some(760.0),
            maximized: false,
        })
    );
    assert_eq!(restarted.settings_section(), Some(SettingsSection::Sandbox));
    let restored_skin_state = ui_state_get_impl(&restarted);
    assert_eq!(
        restored_skin_state.get("bs-dash-place"),
        Some(&serde_json::json!({
            "kind": "topic",
            "door": "bot",
            "botId": "bot_main",
            "projectId": "proj_acme",
            "sessionId": "sess_1"
        }))
    );
    assert_eq!(
        restored_skin_state.get("bs-dash-side"),
        Some(&serde_json::Value::Null)
    );
    assert!(!restored_skin_state.contains_key("stale-key"));
    Ok(())
}

#[tokio::test]
async fn migrates_legacy_window_positions_and_falls_back_from_missing_skin() -> Result<()> {
    let tmp = TempDir::new()?;
    let home = tmp.path().join("bshome");
    std::fs::create_dir_all(&home)?;
    std::fs::write(
        home.join(WINDOW_POSITIONS_FILE),
        r#"{ "bundled.skin-iron-hud": [42.0, 84.0] }"#,
    )?;
    std::fs::write(
        home.join(UI_STATE_FILE),
        r#"{ "active_skin_id": "nonexistent.skin" }"#,
    )?;

    let state = new_state(&tmp).await?;
    assert_eq!(state.active_skin_id(), DEFAULT_SKIN_ID);
    assert_eq!(
        state.window_position("bundled.skin-iron-hud"),
        Some([42.0, 84.0])
    );
    Ok(())
}

#[tokio::test]
async fn ui_state_validates_limits_and_caller_window() -> Result<()> {
    let tmp = TempDir::new()?;
    let state = new_state(&tmp).await?;

    // Only main-skin may invoke UI state commands.
    assert!(require_main_skin_window("main-skin").is_ok());
    assert!(require_main_skin_window(TRUSTED_WINDOW_SETTINGS).is_err());

    // Empty key is rejected.
    let err = ui_state_set_impl(
        &state,
        BTreeMap::from([(String::new(), serde_json::json!(1))]),
        None,
    )
    .unwrap_err();
    assert!(err.to_string().contains("UI state key"));

    // Exceeding MAX_SKIN_STATE_KEYS is rejected without mutating existing state.
    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_SKIN_STATE_KEYS {
        too_many.insert(format!("k{i}"), serde_json::json!(i));
    }
    assert!(ui_state_set_impl(&state, too_many, None).is_err());
    assert!(ui_state_get_impl(&state).is_empty());
    Ok(())
}
