//! Trusted commands of the Access & Security page of Settings for integration triggers (`T4.3`):
//! the webhook listener, webhook hooks and their signing secrets, and Slack Socket Mode.
//!
//! Only that page of the Core-owned Settings window may call them. Secrets go to the secret store and are
//! never returned.

use std::sync::Arc;

use bs_runtime::integrations::{
    add_webhook_hook, load_integration_settings, remove_webhook_hook, save_integration_settings,
    set_slack_app_token, IntegrationsView,
};
use tauri::{State, WebviewWindow};
use zeroize::Zeroizing;

use crate::access_commands::ensure_trusted_access_caller;
use crate::error::{DesktopError, Result};
use crate::state::DesktopHostState;
use crate::trusted_ui::caller_label;

/// Audit actor for changes made on the Access & Security page.
const ACTOR: &str = "user";

fn store_of(state: &DesktopHostState) -> Arc<dyn bs_vault::SecretStore> {
    Arc::clone(state.providers.store())
}

async fn view_after_apply(state: &DesktopHostState) -> IntegrationsView {
    state.integrations.apply().await;
    state.integrations.view().await
}

pub async fn integrations_view_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    Ok(state.integrations.view().await)
}

pub async fn integrations_set_webhooks_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    enabled: bool,
    bind: String,
    port: u16,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    let mut settings = load_integration_settings(&state.db).await;
    settings.webhooks.enabled = enabled;
    settings.webhooks.bind = bind;
    settings.webhooks.port = port;
    save_integration_settings(&state.db, ACTOR, settings)
        .await
        .map_err(DesktopError::Access)?;
    Ok(view_after_apply(state).await)
}

pub async fn integrations_hook_add_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    connector: &str,
    hook_id: &str,
    secret: Zeroizing<String>,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    add_webhook_hook(
        &state.db,
        store_of(state),
        ACTOR,
        connector,
        hook_id,
        secret,
    )
    .await
    .map_err(DesktopError::Access)?;
    Ok(view_after_apply(state).await)
}

pub async fn integrations_hook_remove_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    connector: &str,
    hook_id: &str,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    remove_webhook_hook(&state.db, store_of(state), ACTOR, connector, hook_id)
        .await
        .map_err(DesktopError::Access)?;
    Ok(view_after_apply(state).await)
}

pub async fn integrations_set_slack_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    enabled: bool,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    let mut settings = load_integration_settings(&state.db).await;
    settings.slack.enabled = enabled;
    save_integration_settings(&state.db, ACTOR, settings)
        .await
        .map_err(DesktopError::Access)?;
    Ok(view_after_apply(state).await)
}

/// Stores the Slack app-level token, or deletes it with `None`, and reconnects.
pub async fn integrations_slack_token_impl(
    state: &DesktopHostState,
    caller_window_label: &str,
    token: Option<Zeroizing<String>>,
) -> Result<IntegrationsView> {
    ensure_trusted_access_caller(caller_window_label)?;
    set_slack_app_token(&state.db, store_of(state), ACTOR, token)
        .await
        .map_err(DesktopError::Access)?;
    state.integrations.reconnect_slack().await;
    Ok(state.integrations.view().await)
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_view(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
) -> Result<IntegrationsView> {
    integrations_view_impl(state.inner(), &caller_label(&window)).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_set_webhooks(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    enabled: bool,
    bind: String,
    port: u16,
) -> Result<IntegrationsView> {
    integrations_set_webhooks_impl(state.inner(), &caller_label(&window), enabled, bind, port).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_hook_add(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    connector: String,
    hook_id: String,
    secret: String,
) -> Result<IntegrationsView> {
    integrations_hook_add_impl(
        state.inner(),
        &caller_label(&window),
        &connector,
        &hook_id,
        Zeroizing::new(secret),
    )
    .await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_hook_remove(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    connector: String,
    hook_id: String,
) -> Result<IntegrationsView> {
    integrations_hook_remove_impl(state.inner(), &caller_label(&window), &connector, &hook_id).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_set_slack(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    enabled: bool,
) -> Result<IntegrationsView> {
    integrations_set_slack_impl(state.inner(), &caller_label(&window), enabled).await
}

#[tauri::command(rename_all = "snake_case")]
pub async fn integrations_slack_token(
    window: WebviewWindow,
    state: State<'_, DesktopHostState>,
    token: Option<String>,
) -> Result<IntegrationsView> {
    integrations_slack_token_impl(
        state.inner(),
        &caller_label(&window),
        token.map(Zeroizing::new),
    )
    .await
}
