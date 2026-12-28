//! # Transactions
//!
//! Changes that belong together are made in one transaction: a new one, or that of
//! the caller, who then decides about all of them.

use switchy_database::{Database, DatabaseError, DatabaseTransaction};

use crate::Result;

/// The transaction that some changes are made in.
pub enum Transaction<'a> {
    /// One for these changes alone.
    Own(Box<dyn DatabaseTransaction>),
    /// The one that the caller began, and commits or rolls back.
    Callers(&'a dyn Database),
}

impl<'a> Transaction<'a> {
    /// Begin a transaction, unless `db` is one already.
    ///
    /// # Errors
    ///
    /// * If the database fails to begin it
    pub async fn begin(db: &'a dyn Database) -> std::result::Result<Self, DatabaseError> {
        match db.begin_transaction().await {
            Ok(transaction) => Ok(Self::Own(transaction)),
            Err(DatabaseError::AlreadyInTransaction) => Ok(Self::Callers(db)),
            Err(e) => Err(e),
        }
    }

    /// What to make the changes with.
    pub fn db(&self) -> &dyn Database {
        match self {
            Self::Own(transaction) => &**transaction,
            Self::Callers(db) => *db,
        }
    }

    /// Commit an own transaction, or roll it back when what was done in it failed.
    ///
    /// # Errors
    ///
    /// * If what was done in it failed
    /// * If the commit fails
    pub async fn finish(self, result: Result<()>) -> Result<()> {
        let Self::Own(transaction) = self else {
            return result;
        };
        match result {
            Ok(()) => Ok(transaction.commit().await?),
            Err(e) => {
                if let Err(rollback) = transaction.rollback().await {
                    log::error!("Failed to roll back a transaction: {rollback:?}");
                }
                Err(e)
            }
        }
    }
}

/// Whether `db` is a transaction that the caller began, and that covers all changes.
///
/// It doesn't where changes to the schema commit it.
pub async fn is_callers(db: &dyn Database) -> bool {
    if !db.has_transactional_ddl() {
        return false;
    }
    match db.begin_transaction().await {
        Ok(transaction) => {
            if let Err(e) = transaction.rollback().await {
                log::error!("Failed to roll back an empty transaction: {e:?}");
            }
            false
        }
        Err(e) => matches!(e, DatabaseError::AlreadyInTransaction),
    }
}
