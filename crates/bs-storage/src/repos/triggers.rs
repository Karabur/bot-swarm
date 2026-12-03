//! Repository for `trigger_cooldowns` and `trigger_deliveries` (review-3 R16).
//!
//! Cooldowns and delivery dedupe live in SQLite so a restart (or a crash loop) does not reset
//! them: an `app.started` trigger with a cooldown fires once per cooldown, and a webhook that the
//! provider sends again with the same delivery id does not start a second automation.

use crate::db::StorageDb;
use crate::error::Result;
use rusqlite::params;

/// Async repository for persisted trigger cooldowns and delivery dedupe.
#[derive(Debug, Clone)]
pub struct TriggersRepo {
    db: StorageDb,
}

impl TriggersRepo {
    pub fn new(db: StorageDb) -> Self {
        Self { db }
    }

    /// Records a fire of `trigger_key` at `now_ms` if its last fire is at least `cooldown_ms`
    /// ago (or in the future, after the clock moved back). Returns `true` if this call took the
    /// fire; `false` means the trigger is still cooling down. The check and the write are one
    /// statement, so two concurrent callers cannot both take it.
    pub async fn try_take_cooldown(
        &self,
        trigger_key: &str,
        now_ms: i64,
        cooldown_ms: i64,
    ) -> Result<bool> {
        let key = trigger_key.to_owned();
        self.db
            .write(move |conn| {
                let changed = conn.execute(
                    "INSERT INTO trigger_cooldowns (trigger_key, last_fired_ms) VALUES (?1, ?2)
                     ON CONFLICT(trigger_key) DO UPDATE SET last_fired_ms = excluded.last_fired_ms
                     WHERE trigger_cooldowns.last_fired_ms <= excluded.last_fired_ms - ?3
                        OR trigger_cooldowns.last_fired_ms > excluded.last_fired_ms",
                    params![key, now_ms, cooldown_ms],
                )?;
                Ok(changed > 0)
            })
            .await
    }

    /// Returns the last recorded fire of `trigger_key`, if any.
    pub async fn last_fired_ms(&self, trigger_key: &str) -> Result<Option<i64>> {
        let key = trigger_key.to_owned();
        self.db
            .read(move |conn| {
                use rusqlite::OptionalExtension;
                Ok(conn
                    .query_row(
                        "SELECT last_fired_ms FROM trigger_cooldowns WHERE trigger_key = ?1",
                        params![key],
                        |r| r.get(0),
                    )
                    .optional()?)
            })
            .await
    }

    /// Claims `delivery_key` at `now_ms`. Returns `true` if it was not seen within `ttl_ms`;
    /// `false` means it is a duplicate. Rows older than `ttl_ms` are pruned in the same
    /// transaction.
    pub async fn try_claim_delivery(
        &self,
        delivery_key: &str,
        now_ms: i64,
        ttl_ms: i64,
    ) -> Result<bool> {
        let key = delivery_key.to_owned();
        self.db
            .write(move |conn| {
                let tx = conn.transaction()?;
                tx.execute(
                    "DELETE FROM trigger_deliveries WHERE received_ms < ?1",
                    params![now_ms.saturating_sub(ttl_ms)],
                )?;
                let changed = tx.execute(
                    "INSERT INTO trigger_deliveries (delivery_key, received_ms) VALUES (?1, ?2)
                     ON CONFLICT(delivery_key) DO NOTHING",
                    params![key, now_ms],
                )?;
                tx.commit()?;
                Ok(changed > 0)
            })
            .await
    }

    /// Drops a delivery claim, so a later redelivery of it is dispatched again. Used when the
    /// dispatch failed.
    pub async fn release_delivery(&self, delivery_key: &str) -> Result<()> {
        let key = delivery_key.to_owned();
        self.db
            .write(move |conn| {
                conn.execute(
                    "DELETE FROM trigger_deliveries WHERE delivery_key = ?1",
                    params![key],
                )?;
                Ok(())
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use crate::db::StorageDb;
    use anyhow::Result;

    #[tokio::test]
    async fn cooldowns_and_deliveries_persist_and_expire() -> Result<()> {
        let dir = tempfile::TempDir::new()?;
        let path = dir.path().join("state.db");
        {
            let db = StorageDb::open_and_migrate(&path).await?;
            let repo = db.triggers();
            assert!(repo.try_take_cooldown("env:a", 1_000, 60_000).await?);
            assert!(!repo.try_take_cooldown("env:a", 30_000, 60_000).await?);
            assert!(repo.try_claim_delivery("int:a|gh:1", 1_000, 10_000).await?);
            assert!(!repo.try_claim_delivery("int:a|gh:1", 2_000, 10_000).await?);
        }

        // A new handle on the same file (a restart) keeps both.
        let db = StorageDb::open_and_migrate(&path).await?;
        let repo = db.triggers();
        assert!(!repo.try_take_cooldown("env:a", 40_000, 60_000).await?);
        assert_eq!(repo.last_fired_ms("env:a").await?, Some(1_000));
        assert!(repo.try_take_cooldown("env:a", 61_000, 60_000).await?);
        // A clock that moved back does not block the trigger.
        assert!(repo.try_take_cooldown("env:a", 5_000, 60_000).await?);

        assert!(!repo.try_claim_delivery("int:a|gh:1", 5_000, 10_000).await?);
        // After the TTL the row is pruned and the id is new again.
        assert!(
            repo.try_claim_delivery("int:a|gh:1", 12_000, 10_000)
                .await?
        );
        // A released claim can be taken again.
        repo.release_delivery("int:a|gh:1").await?;
        assert!(
            repo.try_claim_delivery("int:a|gh:1", 12_500, 10_000)
                .await?
        );
        Ok(())
    }
}
