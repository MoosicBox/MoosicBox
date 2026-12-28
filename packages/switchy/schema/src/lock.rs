//! # Migration Lock
//!
//! Keeps two runners from changing the same database at once, wherever they are.
//!
//! The lock is a row of its own table, `<migration table>_lock`, which names its
//! owner. The owner renews it before each migration. One that crashed doesn't, so
//! others take the lock over after [`LockConfig::stale_after`].
//!
//! Taking it over from an owner that's only slow does no harm:
//!
//! * A migration in a transaction renews the lock in that same transaction, so the
//!   database lets nobody take it over before the migration is done.
//! * One outside of a transaction is recorded as in progress for as long as it
//!   runs, and then the lock is only taken over by who accepts a dirty state.
//! * Whoever lost the lock notices before the next migration, and stops.
//!
//! In a transaction that the caller began, there's no such row. Nobody else could see
//! it before the transaction is done, and the database itself keeps two of them from
//! changing the same things.

use std::{
    sync::atomic::{AtomicI64, Ordering},
    time::Duration,
};

use switchy_async::time::{Instant, sleep, timeout};
use switchy_database::{
    Database, DatabaseError, DatabaseValue,
    query::FilterableQuery,
    schema::{Column, DataType},
};

use crate::{
    MigrationError, Result, migration::MigrationStatus, transaction::is_callers,
    version::VersionTracker,
};

/// The ID of the only row.
const ID: i64 = 1;

/// How long to wait between two attempts.
const POLL_INTERVAL: Duration = Duration::from_millis(100);

/// How often the database may fail before it's seen that somebody has the lock.
///
/// Those that create the table or the row at the same time fail once or twice.
const MAX_FAILURES: usize = 10;

/// How long to wait for another migration runner
///
/// # Examples
///
/// ```rust
/// use std::time::Duration;
/// use switchy_schema::lock::LockConfig;
///
/// let config = LockConfig {
///     timeout: Duration::from_secs(300),
///     ..LockConfig::default()
/// };
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockConfig {
    /// How long to wait for the lock before giving up with an error (60 seconds by
    /// default)
    pub timeout: Duration,
    /// How long the owner can go without a sign of life before the lock is taken
    /// over (10 seconds by default)
    pub stale_after: Duration,
}

impl Default for LockConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_mins(1),
            stale_after: Duration::from_secs(10),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Holder {
    owner: String,
    renewals: i64,
}

/// The lock while this runner has it.
pub(crate) struct MigrationLock {
    table: String,
    owner: String,
    renewals: AtomicI64,
    is_callers_transaction: bool,
}

impl MigrationLock {
    /// Wait for the lock and take it.
    ///
    /// # Errors
    ///
    /// * If another runner still has it after the time limit
    /// * If it can only be taken over from a runner that left a migration in
    ///   progress, and `allow_dirty` is false
    /// * If the database fails
    pub async fn acquire(
        db: &dyn Database,
        tracker: &VersionTracker,
        config: &LockConfig,
        allow_dirty: bool,
    ) -> Result<Self> {
        let lock = Self {
            table: format!("{}_lock", tracker.table_name()),
            owner: format!(
                "{} (process {})",
                switchy_uuid::new_v4_string(),
                std::process::id()
            ),
            renewals: AtomicI64::new(0),
            is_callers_transaction: is_callers(db).await,
        };
        if lock.is_callers_transaction {
            return Ok(lock);
        }
        let started = Instant::now();
        let mut seen: Option<(Holder, Instant)> = None;
        let mut failures = 0;
        let mut takeover_from = None;
        let mut takeover_error = None;

        loop {
            let left = config.timeout.saturating_sub(started.elapsed());
            // Without a limit, a database that blocks could keep us here for longer
            let attempt = timeout(left.max(POLL_INTERVAL), lock.try_acquire(db)).await;
            let mut error = None;
            match attempt {
                Ok(Ok(None)) => return Ok(lock),
                Ok(Ok(Some(holder))) => match &seen {
                    Some((last, since)) if *last == holder => {
                        if since.elapsed() >= config.stale_after {
                            if !allow_dirty {
                                let migrations = in_progress(db, tracker).await?;
                                if !migrations.is_empty() {
                                    return Err(MigrationError::DirtyState {
                                        migrations,
                                        owner: Some(holder.owner),
                                    });
                                }
                            }
                            if takeover_from.as_ref() != Some(&holder.owner) {
                                log::warn!(
                                    "Trying to take over the migration lock from {}",
                                    holder.owner
                                );
                                takeover_from = Some(holder.owner.clone());
                            }
                            let takeover = lock.take_over(db, &holder);
                            match timeout(left.max(POLL_INTERVAL), takeover).await {
                                Ok(Ok(())) | Err(_) => {}
                                Ok(Err(e)) => takeover_error = Some(e),
                            }
                        }
                    }
                    last => {
                        if last.is_none() {
                            log::info!("Waiting for the migration runner {}", holder.owner);
                        }
                        seen = Some((holder, Instant::now()));
                    }
                },
                Ok(Err(e)) => error = Some(e),
                Err(_) => {}
            }

            if let Some(error) = error {
                log::debug!("Failed to get the migration lock: {error:?}");
                failures += 1;
                if seen.is_none() && failures >= MAX_FAILURES {
                    return Err(error.into());
                }
            }

            if started.elapsed() >= config.timeout {
                if let Some(error) = takeover_error {
                    log::warn!("Failed to take over the migration lock: {error:?}");
                }
                return Err(MigrationError::Locked {
                    owner: seen.map_or_else(|| "unknown".to_string(), |(x, _)| x.owner),
                });
            }
            sleep(POLL_INTERVAL).await;
        }
    }

    /// Whether a transaction of the caller stands for the lock.
    pub const fn is_callers_transaction(&self) -> bool {
        self.is_callers_transaction
    }

    /// Take the lock if it's free, or return who has it.
    async fn try_acquire(
        &self,
        db: &dyn Database,
    ) -> std::result::Result<Option<Holder>, DatabaseError> {
        if !db.table_exists(&self.table).await? {
            self.create_table(db).await?;
        }
        if self.holder(db).await?.is_none() {
            // Only one of those who try at the same time can add the row
            db.insert(&self.table)
                .value("id", ID)
                .value("owner", self.owner.as_str())
                .value("renewals", 0_i64)
                .execute(db)
                .await?;
        }
        Ok(self.holder(db).await?.filter(|x| x.owner != self.owner))
    }

    async fn take_over(
        &self,
        db: &dyn Database,
        holder: &Holder,
    ) -> std::result::Result<(), DatabaseError> {
        // Nothing happens if the holder renewed it, or somebody else was faster
        db.update(&self.table)
            .value("owner", self.owner.as_str())
            .value("renewals", 0_i64)
            .where_eq("id", ID)
            .where_eq("owner", holder.owner.as_str())
            .where_eq("renewals", holder.renewals)
            .execute(db)
            .await?;
        Ok(())
    }

    async fn holder(
        &self,
        db: &dyn Database,
    ) -> std::result::Result<Option<Holder>, DatabaseError> {
        let rows = db
            .select(&self.table)
            .columns(&["owner", "renewals"])
            .where_eq("id", ID)
            .execute(db)
            .await?;
        Ok(rows.first().and_then(|row| {
            Some(Holder {
                owner: row.get("owner")?.as_str()?.to_string(),
                renewals: row.get("renewals")?.as_i64()?,
            })
        }))
    }

    async fn create_table(&self, db: &dyn Database) -> std::result::Result<(), DatabaseError> {
        let column = |name: &str, data_type| Column {
            name: name.to_string(),
            nullable: false,
            auto_increment: false,
            data_type,
            default: None::<DatabaseValue>,
        };
        db.create_table(&self.table)
            .if_not_exists(true)
            .column(column("id", DataType::BigInt))
            .column(column("owner", DataType::VarChar(255)))
            .column(column("renewals", DataType::BigInt))
            .primary_key("id")
            .execute(db)
            .await
    }

    /// Show that this runner still works, and make sure that it has the lock.
    ///
    /// In a transaction, nobody can take the lock over until it's done.
    ///
    /// # Errors
    ///
    /// * If another runner took the lock over
    /// * If the database fails
    pub async fn renew(&self, db: &dyn Database) -> Result<()> {
        if self.is_callers_transaction {
            return Ok(());
        }
        let renewals = self.renewals.fetch_add(1, Ordering::SeqCst) + 1;
        db.update(&self.table)
            .value("renewals", renewals)
            .where_eq("id", ID)
            .where_eq("owner", self.owner.as_str())
            .execute(db)
            .await?;
        match self.holder(db).await? {
            Some(holder) if holder.owner == self.owner => Ok(()),
            _ => Err(MigrationError::LockLost),
        }
    }

    /// Let the next runner have the lock.
    pub async fn release(self, db: &dyn Database) {
        if self.is_callers_transaction {
            return;
        }
        let result = db
            .delete(&self.table)
            .where_eq("id", ID)
            .where_eq("owner", self.owner.as_str())
            .execute(db)
            .await;
        if let Err(e) = result {
            log::warn!("Failed to release the migration lock, others wait until it's stale: {e:?}");
        }
    }
}

async fn in_progress(db: &dyn Database, tracker: &VersionTracker) -> Result<Vec<String>> {
    tracker
        .get_applied_migration_ids(db, MigrationStatus::InProgress)
        .await
}
