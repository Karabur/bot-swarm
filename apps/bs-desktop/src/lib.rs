//! Bot Swarm desktop host library (`bs-desktop`).
//!
//! All subsystems (`state`, `skin_protocol`, `ipc_commands`, `hit_test`, `window_manager`,
//! `tray`, and `trusted_ui`) are cleanly decoupled so they can be thoroughly tested without
//! opening an OS GUI window.

pub mod access_commands;
pub mod approval_inbox;
pub mod browser_commands;
pub mod chat_attachments;
pub mod chat_commands;
pub mod crew_commands;
pub mod error;
pub mod hit_test;
pub mod integration_commands;
pub mod ipc_commands;
pub mod live_update;
pub mod logging;
pub mod mcp_commands;
pub mod model_commands;
pub mod onboarding;
pub mod project_files_commands;
pub mod self_update_commands;
pub mod settings_commands;
pub mod skin_protocol;
pub mod ssh_keys_commands;
pub mod state;
pub mod telegram_commands;
pub mod tray;
pub mod trusted_ui;
pub mod ui_state;
pub mod upstream_pr_commands;
pub mod window_manager;
pub mod workflow_approval_commands;

pub use error::{DesktopError, Result};
pub use state::{DesktopHostState, DEFAULT_SKIN_ID};

use crate::skin_protocol::{error_to_http_response, resolve_skin_request_for_window};
use crate::window_manager::{
    clamp_main_window_if_needed, open_or_recreate_main_skin_window, EVENT_WORLD_DELTA,
    EVENT_WORLD_RESYNC,
};
use bs_plugins::overlay::replace_dir_with_copy;
use bs_proto::WorldDelta;
use bs_storage::{AppPaths, HomeLock, StorageError};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager, WindowEvent};

/// Resolves the default `packages/skin-sdk/dist` directory relative to the `.app/Contents/Resources`
/// bundle, the crate manifest directory, or `./dist`.
pub fn resolve_default_sdk_dist_dir() -> PathBuf {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(macos_dir) = exe_path.parent() {
            let bundled_sdk = macos_dir.join("..").join("Resources").join("skin-sdk");
            if bundled_sdk.is_dir() {
                return bundled_sdk;
            }
        }
    }
    let manifest_sdk = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("packages")
        .join("skin-sdk")
        .join("dist");
    if manifest_sdk.is_dir() {
        return manifest_sdk;
    }
    PathBuf::from("packages/skin-sdk/dist")
}

/// Resolves the bundled packages directory (`Contents/Resources/bundled` inside `.app`,
/// or `packages/bundled` in workspace/dev builds).
pub fn resolve_default_bundled_dir() -> Option<PathBuf> {
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(macos_dir) = exe_path.parent() {
            let res_bundled = macos_dir.join("..").join("Resources").join("bundled");
            if res_bundled.is_dir() {
                return Some(res_bundled);
            }
        }
    }
    let manifest_bundled = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("packages")
        .join("bundled");
    if manifest_bundled.is_dir() {
        return Some(manifest_bundled);
    }
    None
}

fn sync_bundled_packages(src_bundled: &Path, dst_bundled: &Path) {
    let Ok(entries) = fs::read_dir(src_bundled) else {
        return;
    };
    let _ = fs::create_dir_all(dst_bundled);
    for entry in entries.flatten() {
        let src_pkg = entry.path();
        if !src_pkg.is_dir() {
            continue;
        }
        let manifest_path = src_pkg.join("manifest.toml");
        if !manifest_path.is_file() {
            continue;
        }
        let dir_name = bs_plugins::ExtensionManifest::from_file(&manifest_path)
            .ok()
            .map(|m| m.id)
            .or_else(|| entry.file_name().to_str().map(ToOwned::to_owned));
        if let Some(target_name) = dir_name {
            // Swapped in by rename: no stale or partial files from an earlier version.
            if let Err(err) = replace_dir_with_copy(&src_pkg, dst_bundled, &target_name) {
                tracing::warn!(package = %target_name, error = %err, "could not update a bundled package");
            }
        }
    }
}

/// File name of the first-run sample workflow in `~/.bot-swarm/workflows/`.
pub const FIRST_RUN_SAMPLE_WORKFLOW_FILE: &str = "code-review.yaml";

/// First-run sample workflow. Must parse with [`bs_plugins::WorkflowSpec::from_yaml`].
pub const FIRST_RUN_SAMPLE_WORKFLOW_YAML: &str = r#"id: code-review
name: Automated Branch Review
description: Inspect diffs, run tests, and summarize findings.
inputs:
  - name: prompt
    label: Focus
    kind: prompt
    required: false
    description: Optional area to focus the review on.
steps:
  - type: agent_prompt
    id: analyze
    title: Analyze repository changes
    harness_or_bot: bot_main
    prompt_template: "Summarize the current changes and their risks. {{inputs.prompt}}"
    output_var: analysis
  - type: agent_prompt
    id: verify
    title: Run verification checks
    harness_or_bot: bot_reviewer
    prompt_template: "Verify test coverage and edge cases for these changes: {{vars.analysis}}"
"#;

/// The invalid sample written by earlier builds (top-level `title`, untyped steps). If a user
/// still has this exact file, it is replaced with [`FIRST_RUN_SAMPLE_WORKFLOW_YAML`].
pub const LEGACY_INVALID_SAMPLE_WORKFLOW_YAML: &str = "id: code-review\ntitle: Automated Branch Review\ndescription: Inspect diffs, run tests, and summarize findings.\nsteps:\n  - id: analyze\n    label: Analyze repository changes\n    bot: bot_main\n    prompt: Summarize current changes and risks.\n  - id: verify\n    label: Run verification checks\n    depends_on: [analyze]\n    bot: bot_reviewer\n    prompt: Verify test coverage and edge cases.\n";

/// Global shortcut that opens the trusted Command Palette from any app (`T6.4`). Not `Cmd+K`:
/// a global `Cmd+K` would take that key from every other app.
pub const PALETTE_SHORTCUT_LABEL: &str = "Cmd+Shift+Space";

/// Registers [`PALETTE_SHORTCUT_LABEL`]. Only Rust uses the plugin; no web page can call it.
fn register_palette_shortcut(app: &tauri::AppHandle) {
    use tauri_plugin_global_shortcut::{
        Code, GlobalShortcutExt, Modifiers, Shortcut, ShortcutState,
    };
    let palette = Shortcut::new(Some(Modifiers::SUPER | Modifiers::SHIFT), Code::Space);
    let plugin = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(move |app, shortcut, event| {
            if shortcut == &palette && event.state() == ShortcutState::Pressed {
                if let Err(err) = trusted_ui::palette_window::open_or_focus_palette_window(app) {
                    tracing::warn!(error = %err, "could not open the Command Palette");
                }
            }
        })
        .build();
    if let Err(err) = app.plugin(plugin) {
        tracing::warn!(error = %err, "global shortcut plugin did not start");
        return;
    }
    if let Err(err) = app.global_shortcut().register(palette) {
        // Another app may own the shortcut; the tray item still opens the palette.
        tracing::warn!(error = %err, shortcut = PALETTE_SHORTCUT_LABEL, "could not register the palette shortcut");
    }
}

/// Builds and launches the Tauri v2 macOS desktop daemon (`FR-U1`, `T6.1`–`T6.4`).
pub fn run_desktop_app() -> anyhow::Result<()> {
    let paths = AppPaths::default_home()?;
    // Another copy owns this home, for example one started from the Dock while a restart
    // after an update runs. This copy ends quietly. Without this check it fails later, in the
    // setup hook, and macOS reports a crash. The probe drops the lock at once; the state takes
    // it again below.
    if let Err(err @ StorageError::HomeLocked { .. }) = HomeLock::acquire(paths.home_dir()) {
        tracing::warn!(error = %err, "another Bot Swarm runs; this copy exits");
        return Ok(());
    }
    let sdk_dist_dir = resolve_default_sdk_dist_dir();

    tauri::Builder::default()
        .register_asynchronous_uri_scheme_protocol("skin", |ctx, request, responder| {
            if request.method() == http::Method::OPTIONS {
                let preflight = http::Response::builder()
                    .status(http::StatusCode::NO_CONTENT)
                    .header(http::header::ACCESS_CONTROL_ALLOW_ORIGIN, "*")
                    .header(
                        http::header::ACCESS_CONTROL_ALLOW_METHODS,
                        "GET, HEAD, OPTIONS",
                    )
                    .header(http::header::ACCESS_CONTROL_ALLOW_HEADERS, "*")
                    .body(Vec::new())
                    .unwrap_or_else(|_| http::Response::new(Vec::new()));
                responder.respond(preflight);
                return;
            }
            let uri = request.uri().to_string();
            let window_label = ctx.webview_label().to_owned();
            let app = ctx.app_handle().clone();
            tauri::async_runtime::spawn(async move {
                let state = app.state::<DesktopHostState>();
                let active_dir = state.active_skin_dir();
                let sdk_dir = state.sdk_dist_dir.clone();
                let resp = match resolve_skin_request_for_window(
                    &uri,
                    &window_label,
                    &active_dir,
                    &sdk_dir,
                ) {
                    Ok(asset) => asset.into_http_response(),
                    Err(err) => error_to_http_response(&err),
                };
                responder.respond(resp);
            });
        })
        .invoke_handler(tauri::generate_handler![
            approval_inbox::approvals_state,
            access_commands::access_requests_pending,
            ipc_commands::world_get_snapshot,
            ipc_commands::chat_send_message,
            ipc_commands::group_chat_post,
            ipc_commands::chat_history,
            ipc_commands::chat_list,
            ipc_commands::default_workdir,
            ipc_commands::chat_finish,
            ipc_commands::chat_resume,
            ipc_commands::chat_rename,
            crew_commands::crew_settings_get,
            crew_commands::crew_set_order,
            crew_commands::crew_set_face,
            crew_commands::crew_search_messages,
            ipc_commands::chat_attachment_get,
            ipc_commands::chat_image_get,
            chat_commands::chat_commands_list,
            chat_commands::chat_command_run,
            ipc_commands::group_chat_history,
            ipc_commands::session_spawn_task,
            ipc_commands::session_steer,
            ipc_commands::session_cancel,
            ipc_commands::worktree_get_diff,
            ipc_commands::worktree_merge,
            ipc_commands::worktree_discard,
            ipc_commands::catalog_list,
            ipc_commands::catalog_launch,
            ipc_commands::bot_read_workspace,
            ipc_commands::bot_save_workspace,
            ipc_commands::bot_memory_forget,
            model_commands::bot_model_options,
            model_commands::bot_set_model,
            model_commands::providers_models_status,
            model_commands::providers_refresh_models,
            ipc_commands::project_read_manifest,
            ipc_commands::project_save_manifest,
            ipc_commands::project_attach_bot,
            ipc_commands::project_detach_bot,
            ipc_commands::project_set_icon,
            ipc_commands::project_delete,
            project_files_commands::project_files_mounts,
            project_files_commands::project_files_list,
            project_files_commands::project_files_read,
            project_files_commands::project_files_search,
            project_files_commands::project_files_recent,
            project_files_commands::project_files_record_recent,
            project_files_commands::project_files_write_note,
            project_files_commands::project_files_resolve,
            ipc_commands::bot_list_all,
            ipc_commands::plugin_get_settings,
            ipc_commands::plugin_save_settings,
            ipc_commands::skin_set_hit_regions,
            ipc_commands::skin_window_start_drag,
            ipc_commands::skin_window_hide,
            ipc_commands::skin_list_available,
            ipc_commands::skin_activate,
            ui_state::ui_state_get,
            ui_state::ui_state_set,
            ipc_commands::package_list_all,
            ipc_commands::package_import_zip,
            ipc_commands::package_review,
            ipc_commands::package_import_git,
            ipc_commands::package_export_zip,
            ipc_commands::package_rollback,
            ipc_commands::package_graduate_override,
            upstream_pr_commands::package_submit_upstream_pr,
            upstream_pr_commands::package_upstream_pr_status,
            upstream_pr_commands::upstream_prs_pending,
            upstream_pr_commands::upstream_pr_resolve,
            self_update_commands::self_update_list,
            self_update_commands::self_update_resolve,
            ipc_commands::approval_list_pending,
            ipc_commands::approval_resolve,
            ipc_commands::config_trust_list_pending,
            ipc_commands::config_trust_resolve,
            ipc_commands::audit_log_query,
            ipc_commands::providers_status,
            ipc_commands::providers_begin_sign_in,
            ipc_commands::providers_submit_input,
            ipc_commands::providers_cancel,
            ipc_commands::providers_sign_out,
            ipc_commands::providers_open_url,
            ipc_commands::open_external_url,
            ipc_commands::providers_open_window,
            ipc_commands::palette_hide,
            settings_commands::settings_open_window,
            settings_commands::sandbox_settings_get,
            settings_commands::sandbox_deny_add,
            settings_commands::sandbox_deny_remove,
            settings_commands::sandbox_check_path,
            settings_commands::sandbox_tree_children,
            settings_commands::sandbox_set_cli_mode,
            ssh_keys_commands::ssh_keys_list,
            ssh_keys_commands::ssh_keys_generate,
            ssh_keys_commands::ssh_keys_delete,
            access_commands::access_view,
            access_commands::access_resolve,
            access_commands::access_grant_add,
            access_commands::access_grant_revoke,
            access_commands::bot_grants_list,
            access_commands::bot_grant_take_back,
            access_commands::security_settings_get,
            access_commands::security_settings_set,
            access_commands::github_tokens_list,
            access_commands::github_token_set,
            access_commands::github_token_delete,
            access_commands::user_ssh_keys_list,
            access_commands::extension_secrets_list,
            access_commands::extension_secret_set,
            access_commands::extension_secret_delete,
            access_commands::bot_secrets_list,
            access_commands::bot_secret_set,
            access_commands::bot_secret_delete,
            integration_commands::integrations_view,
            integration_commands::integrations_set_webhooks,
            integration_commands::integrations_hook_add,
            integration_commands::integrations_hook_remove,
            integration_commands::integrations_set_slack,
            integration_commands::integrations_slack_token,
            workflow_approval_commands::workflow_approvals_list,
            workflow_approval_commands::workflow_approval_resolve,
            browser_commands::browser_settings_view,
            browser_commands::browser_runtime_install,
            browser_commands::browser_settings_save,
            browser_commands::browser_profile_delete,
            browser_commands::browser_provider_connect_1password,
            browser_commands::browser_provider_disconnect,
            browser_commands::browser_provider_sync,
            browser_commands::browser_secret_upsert,
            browser_commands::browser_secret_reveal,
            browser_commands::browser_secret_delete,
            browser_commands::browser_takeovers_pending,
            browser_commands::browser_takeover_open,
            browser_commands::browser_takeover_cancel,
            browser_commands::browser_takeover_state,
            browser_commands::browser_takeover_input,
            browser_commands::browser_takeover_finish,
            browser_commands::browser_live_state,
            browser_commands::browser_live_take_control,
            browser_commands::browser_live_release_control,
            browser_commands::browser_live_input,
            browser_commands::browser_live_resume,
            browser_commands::browser_live_stop,
            mcp_commands::mcp_settings_view,
            mcp_commands::mcp_server_upsert,
            mcp_commands::mcp_server_delete,
            mcp_commands::mcp_server_set_enabled,
            mcp_commands::mcp_server_set_auth,
            mcp_commands::mcp_server_revoke_auth,
            mcp_commands::mcp_server_start_oauth,
            mcp_commands::mcp_server_inspect_actions,
            mcp_commands::mcp_requests_pending,
            mcp_commands::mcp_request_resolve,
            mcp_commands::mcp_request_start_oauth,
            telegram_commands::telegram_settings_view,
            telegram_commands::telegram_set_enabled,
            telegram_commands::telegram_bot_connect,
            telegram_commands::telegram_bot_disconnect,
            telegram_commands::telegram_bot_set_enabled,
            telegram_commands::telegram_project_link_group,
            telegram_commands::telegram_project_unlink_group,
            telegram_commands::telegram_project_set_options,
            telegram_commands::telegram_start_group_link,
            telegram_commands::telegram_start_user_pair,
            telegram_commands::telegram_open_url,
            telegram_commands::telegram_export_project_invite,
            telegram_commands::telegram_user_upsert,
            telegram_commands::telegram_user_delete,
            telegram_commands::telegram_user_set_project_access,
            telegram_commands::telegram_user_set_bot_access,
            telegram_commands::telegram_approve_seen_user,
            onboarding::onboarding_status,
            onboarding::onboarding_choose_harness,
            onboarding::onboarding_dismiss,
        ])
        .on_window_event(|window, event| {
            if window.label() == trusted_ui::TRUSTED_WINDOW_BROWSER_TAKEOVER {
                if let WindowEvent::CloseRequested { api, .. } = event {
                    // Never destroy the takeover window while a tab is locked in `Owner::User`:
                    // hide the window and cleanly cancel the active takeover so the Bot unblocks.
                    api.prevent_close();
                    let _ = window.hide();
                    let _ = window.app_handle().emit_to(
                        tauri::EventTarget::webview_window(
                            trusted_ui::TRUSTED_WINDOW_BROWSER_TAKEOVER,
                        ),
                        browser_commands::EVENT_TAKEOVER_ACTIVE,
                        Option::<String>::None,
                    );
                    let app = window.app_handle().clone();
                    tauri::async_runtime::spawn(async move {
                        let req_id = app
                            .try_state::<browser_commands::TakeoverWindowTracker>()
                            .and_then(|t| {
                                let id = t.active();
                                t.set_active(None);
                                id
                            });
                        if let (Some(req_id), Some(state)) =
                            (req_id, app.try_state::<DesktopHostState>())
                        {
                            if let Some(browser) = &state.browser {
                                let _ = browser
                                    .finish_takeover(
                                        &req_id,
                                        true,
                                        Some("Takeover window closed".to_owned()),
                                        "trusted_window:core-browser-takeover",
                                    )
                                    .await;
                            }
                        }
                    });
                }
                return;
            }
            if window.label() == "main-skin" {
                match event {
                    WindowEvent::CloseRequested { api, .. } => {
                        // Keep Rust daemon & tray alive when closing the main skin window (`FR-U1`).
                        let app = window.app_handle();
                        if let (Some(wv), Some(state)) = (
                            app.get_webview_window("main-skin"),
                            app.try_state::<DesktopHostState>(),
                        ) {
                            let skin_id = state.active_skin_id();
                            let prev = state.window_geometry(&skin_id);
                            if let Some(geom) =
                                ui_state::capture_window_geometry(&wv, prev.as_ref())
                            {
                                state.set_window_geometry_in_memory(&skin_id, geom);
                            }
                            let _ = state.flush_ui_state();
                        }
                        api.prevent_close();
                        let _ = window.hide();
                    }
                    WindowEvent::Moved(position) => {
                        if window.is_minimized().unwrap_or(false) {
                            return;
                        }
                        let app = window.app_handle();
                        if let Some(state) = app.try_state::<DesktopHostState>() {
                            let skin_id = state.active_skin_id();
                            if window.is_maximized().unwrap_or(false) {
                                state.remember_window_maximized(&skin_id, true);
                            } else {
                                let scale = window.scale_factor().unwrap_or(1.0);
                                let logical = position.to_logical::<f64>(scale);
                                state.remember_window_position(&skin_id, [logical.x, logical.y]);
                            }
                        }
                    }
                    WindowEvent::Resized(size) => {
                        if window.is_minimized().unwrap_or(false)
                            || size.width == 0
                            || size.height == 0
                        {
                            return;
                        }
                        let app = window.app_handle();
                        if let Some(state) = app.try_state::<DesktopHostState>() {
                            let skin_id = state.active_skin_id();
                            if window.is_maximized().unwrap_or(false) {
                                state.remember_window_maximized(&skin_id, true);
                            } else {
                                let scale = window.scale_factor().unwrap_or(1.0);
                                let logical = size.to_logical::<f64>(scale);
                                state.remember_window_size(
                                    &skin_id,
                                    [logical.width, logical.height],
                                );
                            }
                        }
                    }
                    WindowEvent::ScaleFactorChanged { .. } => {
                        if let Some(wv) = window.app_handle().get_webview_window("main-skin") {
                            clamp_main_window_if_needed(&wv);
                        }
                    }
                    _ => {}
                }
                return;
            }
            if window.label() == trusted_ui::TRUSTED_WINDOW_SETTINGS {
                let app = window.app_handle();
                match event {
                    WindowEvent::Moved(position) => {
                        if window.is_minimized().unwrap_or(false) {
                            return;
                        }
                        if let Some(state) = app.try_state::<DesktopHostState>() {
                            if window.is_maximized().unwrap_or(false) {
                                state.remember_window_maximized(
                                    trusted_ui::TRUSTED_WINDOW_SETTINGS,
                                    true,
                                );
                            } else {
                                let scale = window.scale_factor().unwrap_or(1.0);
                                let logical = position.to_logical::<f64>(scale);
                                state.remember_window_position(
                                    trusted_ui::TRUSTED_WINDOW_SETTINGS,
                                    [logical.x, logical.y],
                                );
                            }
                        }
                    }
                    WindowEvent::Resized(size) => {
                        if window.is_minimized().unwrap_or(false)
                            || size.width == 0
                            || size.height == 0
                        {
                            return;
                        }
                        if let Some(state) = app.try_state::<DesktopHostState>() {
                            if window.is_maximized().unwrap_or(false) {
                                state.remember_window_maximized(
                                    trusted_ui::TRUSTED_WINDOW_SETTINGS,
                                    true,
                                );
                            } else {
                                let scale = window.scale_factor().unwrap_or(1.0);
                                let logical = size.to_logical::<f64>(scale);
                                state.remember_window_size(
                                    trusted_ui::TRUSTED_WINDOW_SETTINGS,
                                    [logical.width, logical.height],
                                );
                            }
                        }
                    }
                    WindowEvent::CloseRequested { .. } => {
                        if let (Some(wv), Some(state)) = (
                            app.get_webview_window(trusted_ui::TRUSTED_WINDOW_SETTINGS),
                            app.try_state::<DesktopHostState>(),
                        ) {
                            let prev = state.window_geometry(trusted_ui::TRUSTED_WINDOW_SETTINGS);
                            if let Some(geom) =
                                ui_state::capture_window_geometry(&wv, prev.as_ref())
                            {
                                state.set_window_geometry_in_memory(
                                    trusted_ui::TRUSTED_WINDOW_SETTINGS,
                                    geom,
                                );
                            }
                            if let Some(section) = wv
                                .url()
                                .ok()
                                .as_ref()
                                .and_then(trusted_ui::SettingsSection::from_url)
                            {
                                state.set_settings_section_in_memory(section);
                            }
                            let _ = state.flush_ui_state();
                        }
                    }
                    _ => {}
                }
            }
        })
        .setup(move |app| {
            if let Some(src_bundled) = resolve_default_bundled_dir() {
                sync_bundled_packages(&src_bundled, &paths.packages_bundled_dir());
            }
            let host_state = tauri::async_runtime::block_on(async {
                let state = DesktopHostState::init(paths.clone(), sdk_dist_dir.clone()).await?;
                let choices = onboarding::harness_choices(&state).await;
                onboarding::bootstrap_first_run_workspace(&state, &choices).await;
                Ok::<_, DesktopError>(state)
            })?;
            // A first run that the user has not finished: open the welcome view (review-3 U21).
            let show_welcome = onboarding::read_record(&host_state).is_some_and(|r| !r.completed);

            let mut delta_rx = host_state.world_hub.subscribe();
            let hit_test_state = std::sync::Arc::clone(&host_state.hit_test_state);
            let active_skin_id = host_state.active_skin_id();
            let manifest = host_state
                .resolve_skin_manifest(&active_skin_id)
                .ok()
                .flatten();

            app.manage(host_state);
            app.manage(approval_inbox::ApprovalInboxState::default());
            app.manage(browser_commands::TakeoverWindowTracker::default());

            let app_handle = app.handle().clone();
            {
                let state = app_handle.state::<DesktopHostState>();
                tray::setup_system_tray(&app_handle, state.inner())?;
            }
            register_palette_shortcut(&app_handle);
            if show_welcome {
                if let Err(err) =
                    trusted_ui::providers_window::open_or_focus_providers_window(&app_handle)
                {
                    tracing::warn!(error = %err, "could not open the welcome view");
                }
            }
            // Before the live-update watcher: a self-update that was installed before this
            // start is confirmed here, and the restart helper waits for that.
            self_update_commands::start(&app_handle);
            live_update::start(&app_handle);
            // The tray and the skin learn what waits for a decision. No window opens for it
            // (docs/ux-rules.md).
            approval_inbox::spawn_approval_inbox_watcher(&app_handle);
            // Forward live sandboxed browser state and render frames to the main skin window.
            browser_commands::spawn_browser_live_forwarders(&app_handle);
            // Reload available models from installed CLIs and signed-in APIs in the background
            // on startup so newly released models show up without blocking window creation.
            {
                let state = app_handle.state::<DesktopHostState>();
                let catalog = std::sync::Arc::clone(&state.model_catalog);
                let providers = std::sync::Arc::clone(&state.providers);
                let models_app = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    let status = catalog.refresh_all(&providers, true).await;
                    tracing::info!(
                        providers = status.providers.len(),
                        "reloaded available models on startup"
                    );
                    model_commands::emit_models_updated(&models_app, &status);
                });
            }

            let _poller =
                hit_test::spawn_cursor_hit_test_poller(app_handle.clone(), hit_test_state.clone());

            // Skins slow their animations on battery (`NFR-S3`). The power source comes from the
            // Periodic snapshots of state.db (review-3 F3); settings in <home>/storage.toml.
            {
                let state = app_handle.state::<DesktopHostState>();
                let policy = bs_storage::StoragePolicy::load_or_default(state.paths.home_dir());
                tauri::async_runtime::spawn(bs_storage::run_maintenance_loop(
                    state.db.clone(),
                    policy,
                ));
            }

            // OS event monitor of the trigger host.
            {
                let mut os_rx = app_handle
                    .state::<DesktopHostState>()
                    .triggers
                    .subscribe_os_events();
                let throttle_app = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    #[cfg(target_os = "macos")]
                    let mut on_battery = bs_core::triggers::macos_events::current_power_event()
                        == Some(bs_core::EnvEvent::PowerOnBattery);
                    #[cfg(not(target_os = "macos"))]
                    let mut on_battery = false;
                    // The skin registers its listener after it loads; the first value goes out
                    // after a short wait, then on every change of the target rate.
                    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    let mut last_fps: Option<u8> = None;
                    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(5));
                    loop {
                        tokio::select! {
                            event = os_rx.recv() => match event {
                                Ok(bs_core::EnvEvent::PowerOnBattery) => on_battery = true,
                                Ok(bs_core::EnvEvent::PowerAcConnected) => on_battery = false,
                                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                            },
                            _ = ticker.tick() => {}
                        }
                        let occluded = window_manager::main_skin_occluded(&throttle_app);
                        let idle = window_manager::user_idle_secs();
                        let fps = window_manager::compute_target_fps(on_battery, occluded, idle);
                        if last_fps != Some(fps) {
                            last_fps = Some(fps);
                            window_manager::emit_power_throttle(
                                &throttle_app,
                                on_battery,
                                occluded,
                                idle,
                            );
                        }
                    }
                });
            }

            // After an approved package change: reload the skin window when its skin changed,
            // and tell the skin about every changed skin package (`T5.5`).
            {
                let mut reload_rx = app_handle
                    .state::<DesktopHostState>()
                    .approval_gate
                    .subscribe_reloads();
                let reload_app = app_handle.clone();
                tauri::async_runtime::spawn(async move {
                    loop {
                        let notification = match reload_rx.recv().await {
                            Ok(notification) => notification,
                            Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                            Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                        };
                        window_manager::handle_package_reload(&reload_app, &notification);
                    }
                });
            }

            // Forward live WorldDelta events to the active skin.
            let delta_app = app_handle.clone();
            tauri::async_runtime::spawn(async move {
                let mut tray_status = None;
                loop {
                    let delta = match delta_rx.recv().await {
                        Ok(delta) => delta,
                        // A burst of deltas outran the forwarder and some were lost. Take a new
                        // snapshot and subscription together and send the snapshot, so the skin
                        // does not keep stale entities (review-3 R21).
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "world delta forwarder lagged; resyncing skin");
                            let state = delta_app.state::<DesktopHostState>();
                            let (snapshot, fresh_rx) = state.world_hub.snapshot_and_subscribe();
                            delta_rx = fresh_rx;
                            tray::refresh_tray_status(&delta_app, &mut tray_status);
                            if let Some(win) = delta_app.get_webview_window("main-skin") {
                                let _ = win.emit(EVENT_WORLD_RESYNC, &snapshot);
                            }
                            continue;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    };
                    // The tray follows the aggregate status without the WebView.
                    if matches!(
                        delta,
                        WorldDelta::EntityUpserted { .. } | WorldDelta::EntityRemoved { .. }
                    ) {
                        tray::refresh_tray_status(&delta_app, &mut tray_status);
                    }
                    if let Some(win) = delta_app.get_webview_window("main-skin") {
                        let _ = win.emit(EVENT_WORLD_DELTA, &delta);
                    }
                }
            });

            if let Err(err) = open_or_recreate_main_skin_window(
                &app_handle,
                manifest.as_ref(),
                &hit_test_state,
                None,
            ) {
                tracing::warn!(error = %err, "initial main-skin window creation deferred");
            }

            Ok(())
        })
        .build(tauri::generate_context!())?
        .run(|app, event| match event {
            // Save live window bounds and skin UI state before Tauri tears windows down (Cmd+Q,
            // Dock Quit, app menu Quit, tray Quit).
            tauri::RunEvent::ExitRequested { .. } => {
                ui_state::save_ui_state_on_exit(app);
            }
            // Every exit path (Quit, restart to update, the app menu) ends here. Flush UI state
            // and seal/shut down running sandboxed browser profiles before killing remaining
            // process groups.
            tauri::RunEvent::Exit => {
                ui_state::save_ui_state_on_exit(app);
                if let Some(state) = app.try_state::<DesktopHostState>() {
                    let mcp_servers = std::sync::Arc::clone(&state.mcp_servers);
                    let telegram = std::sync::Arc::clone(&state.telegram);
                    let browser = state.browser.clone();
                    tauri::async_runtime::block_on(async move {
                        telegram.shutdown().await;
                        let _ = tokio::time::timeout(
                            std::time::Duration::from_secs(4),
                            mcp_servers.shutdown_all(),
                        )
                        .await;
                        if let Some(browser) = browser {
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_secs(6),
                                browser.shutdown_all(),
                            )
                            .await;
                        }
                    });
                }
                bs_sandbox::kill_all_process_groups();
            }
            // A click on the Dock icon brings back the closed (hidden) main window, as it was
            // (review-3 U19).
            #[cfg(target_os = "macos")]
            tauri::RunEvent::Reopen { .. } => {
                if let Err(err) = window_manager::show_main_window(app) {
                    tracing::warn!(error = %err, "could not show the main window on reopen");
                }
            }
            _ => {}
        });

    Ok(())
}
