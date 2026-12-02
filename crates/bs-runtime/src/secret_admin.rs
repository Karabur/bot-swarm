//! Trusted management of Bot secrets, shared by the desktop window and the headless commands.
//!
//! A Bot secret has a value in the secret store (`bot.<name>`) and a sink policy in `state.db`
//! (the hosts it may be sent to). Only Core code reached from a trusted UI calls these
//! functions; no MCP tool or agent can.

use std::sync::Arc;

use bs_storage::{bot_secret_vault_name, StorageDb, VaultSecretRecord};
use bs_vault::SecretStore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// One Bot secret as the trusted UI shows it. Never the value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotSecretView {
    pub name: String,
    pub allowed_domains: Vec<String>,
    pub require_per_use_approval: bool,
    pub note: String,
    /// `false` when the metadata exists but the store has no value (for example the vault was
    /// replaced).
    pub stored: bool,
    pub updated_at_ms: i64,
}

/// What the user changes. `value: None` keeps the stored value.
#[derive(Debug, Clone, Default)]
pub struct BotSecretInput {
    pub name: String,
    pub allowed_domains: Vec<String>,
    pub require_per_use_approval: bool,
    pub note: String,
    pub value: Option<Zeroizing<String>>,
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| format!("the secret store task failed: {e}"))?
}

/// All Bot secrets, sorted by name.
pub async fn list_bot_secrets(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
) -> Result<Vec<BotSecretView>, String> {
    let records = db.vault_secrets().list().await.map_err(|e| e.to_string())?;
    let names = blocking(move || store.list_secret_names().map_err(|e| e.to_string())).await?;
    Ok(records
        .into_iter()
        .map(|record| BotSecretView {
            stored: names.contains(&record.vault_name()),
            name: record.name,
            allowed_domains: record.allowed_domains,
            require_per_use_approval: record.require_per_use_approval,
            note: record.note,
            updated_at_ms: record.updated_at_ms,
        })
        .collect())
}

/// Creates or changes a Bot secret. A new secret needs a value and at least one host.
pub async fn set_bot_secret(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
    input: BotSecretInput,
    actor: &str,
) -> Result<BotSecretView, String> {
    let name = input.name.trim().to_owned();
    bs_storage::validate_bot_secret_name(&name).map_err(|e| e.to_string())?;
    let domains: Vec<String> = input
        .allowed_domains
        .iter()
        .map(|d| d.trim())
        .filter(|d| !d.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if domains.is_empty() {
        return Err("Add at least one host that may receive the secret.".to_owned());
    }
    for domain in &domains {
        bs_storage::normalize_secret_domain(domain).map_err(|e| e.to_string())?;
    }
    let existing = db
        .vault_secrets()
        .get(&name)
        .await
        .map_err(|e| e.to_string())?;
    let vault_name = bot_secret_vault_name(&name);
    match input.value {
        Some(value) if !value.trim().is_empty() => {
            let writer = Arc::clone(&store);
            let key = vault_name.clone();
            blocking(move || writer.put_secret(&key, value).map_err(|e| e.to_string())).await?;
        }
        Some(_) => return Err("The secret value is empty.".to_owned()),
        None if existing.is_none() => {
            return Err("A new secret needs a value.".to_owned());
        }
        None => {}
    }
    let record = db
        .vault_secrets()
        .upsert(
            &VaultSecretRecord {
                name: name.clone(),
                allowed_domains: domains,
                require_per_use_approval: input.require_per_use_approval,
                note: input.note,
                ..VaultSecretRecord::default()
            },
            actor,
        )
        .await
        .map_err(|e| e.to_string())?;
    let reader = Arc::clone(&store);
    let stored = blocking(move || {
        reader
            .list_secret_names()
            .map(|names| names.contains(&vault_name))
            .map_err(|e| e.to_string())
    })
    .await?;
    Ok(BotSecretView {
        name: record.name,
        allowed_domains: record.allowed_domains,
        require_per_use_approval: record.require_per_use_approval,
        note: record.note,
        stored,
        updated_at_ms: record.updated_at_ms,
    })
}

/// Deletes a Bot secret: its value and its metadata. Returns `false` if neither existed.
pub async fn delete_bot_secret(
    db: &StorageDb,
    store: Arc<dyn SecretStore>,
    name: &str,
    actor: &str,
) -> Result<bool, String> {
    let name = name.trim().to_owned();
    bs_storage::validate_bot_secret_name(&name).map_err(|e| e.to_string())?;
    let vault_name = bot_secret_vault_name(&name);
    let had_value = blocking(move || {
        if !store
            .list_secret_names()
            .map_err(|e| e.to_string())?
            .contains(&vault_name)
        {
            return Ok(false);
        }
        store
            .delete_secret(&vault_name)
            .map_err(|e| e.to_string())?;
        Ok(true)
    })
    .await?;
    let had_record = db
        .vault_secrets()
        .delete(&name, actor)
        .await
        .map_err(|e| e.to_string())?;
    Ok(had_value || had_record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use bs_vault::InMemorySecretStore;

    #[tokio::test]
    async fn set_list_change_and_delete() -> anyhow::Result<()> {
        let db = StorageDb::open_in_memory().await?;
        let store: Arc<dyn SecretStore> = Arc::new(InMemorySecretStore::new());

        let missing_value = set_bot_secret(
            &db,
            Arc::clone(&store),
            BotSecretInput {
                name: "stripe".to_owned(),
                allowed_domains: vec!["api.stripe.com".to_owned()],
                ..BotSecretInput::default()
            },
            "user",
        )
        .await;
        assert!(missing_value.is_err());

        let view = set_bot_secret(
            &db,
            Arc::clone(&store),
            BotSecretInput {
                name: "stripe".to_owned(),
                allowed_domains: vec!["https://API.stripe.com/".to_owned()],
                value: Some(Zeroizing::new("sk_live_123456".to_owned())),
                ..BotSecretInput::default()
            },
            "user",
        )
        .await
        .map_err(anyhow::Error::msg)?;
        assert!(view.stored);
        assert_eq!(view.allowed_domains, vec!["api.stripe.com".to_owned()]);
        assert_eq!(store.get_secret("bot.stripe")?.as_str(), "sk_live_123456");

        // Changing the hosts keeps the value.
        set_bot_secret(
            &db,
            Arc::clone(&store),
            BotSecretInput {
                name: "stripe".to_owned(),
                allowed_domains: vec!["api.stripe.com".to_owned(), "files.stripe.com".to_owned()],
                ..BotSecretInput::default()
            },
            "user",
        )
        .await
        .map_err(anyhow::Error::msg)?;
        let listed = list_bot_secrets(&db, Arc::clone(&store))
            .await
            .map_err(anyhow::Error::msg)?;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].allowed_domains.len(), 2);
        assert!(listed[0].stored);

        assert!(delete_bot_secret(&db, Arc::clone(&store), "stripe", "user")
            .await
            .map_err(anyhow::Error::msg)?);
        assert!(store.get_secret("bot.stripe").is_err());
        assert!(list_bot_secrets(&db, store)
            .await
            .map_err(anyhow::Error::msg)?
            .is_empty());
        Ok(())
    }
}
