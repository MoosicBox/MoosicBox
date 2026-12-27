//! # Checksum Database
//!
//! This module provides [`ChecksumDatabase`], a mock database implementation that
//! computes checksums instead of executing SQL operations. This is used for
//! migration content validation.
//!
//! ## Purpose
//!
//! The checksum database enables the migration system to:
//!
//! * Generate reproducible checksums for migrations
//! * Detect if migration content has changed since last application
//! * Validate migration integrity without executing SQL
//!
//! ## Usage
//!
//! ```rust
//! # #[cfg(feature = "raw-sql")]
//! # {
//! use switchy_schema::ChecksumDatabase;
//! use switchy_database::Database;
//!
//! # async fn example() -> switchy_schema::Result<()> {
//! let db = ChecksumDatabase::new();
//!
//! // Execute database operations (no actual SQL runs)
//! db.exec_raw("CREATE TABLE users (id INTEGER PRIMARY KEY)").await?;
//! db.exec_raw("INSERT INTO users (id) VALUES (1)").await?;
//!
//! // Get the checksum of all operations
//! let checksum = db.finalize().await;
//! assert_eq!(checksum.len(), 32); // SHA-256 produces 32 bytes
//! # Ok(())
//! # }
//! # }
//! ```
//!
//! ## Determinism
//!
//! The checksum database produces deterministic results - the same sequence
//! of operations will always produce the same checksum. This is critical for
//! migration validation.
//!
//! That's why queries find no rows, and looks at the schema find no tables, whatever
//! the migration did before: a migration that depends on what it finds is checked
//! for what it does to an empty database.

#![allow(clippy::items_after_test_module)]

use crate::digest::Digest;
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};
use switchy_async::sync::Mutex;
use switchy_database::query::{
    DeleteStatement, Expression, ExpressionType, InsertStatement, SelectQuery, UpdateStatement,
    UpsertMultiStatement, UpsertStatement,
};
use switchy_database::{
    Database, DatabaseError, DatabaseTransaction, DatabaseValue, Row, Savepoint,
};

#[derive(Debug)]
struct ChecksumSavepoint {
    name: String,
    hasher: Arc<Mutex<Sha256>>,
    transaction_depth: Arc<AtomicUsize>,
    released: Arc<AtomicBool>,
    rolled_back: Arc<AtomicBool>,
}

#[async_trait]
impl Savepoint for ChecksumSavepoint {
    async fn release(self: Box<Self>) -> Result<(), DatabaseError> {
        // Check if already released
        if self.released.swap(true, Ordering::SeqCst) {
            return Err(DatabaseError::InvalidSavepointName(format!(
                "Savepoint '{}' already released",
                self.name
            )));
        }

        // Check if already rolled back
        if self.rolled_back.load(Ordering::SeqCst) {
            return Err(DatabaseError::InvalidSavepointName(format!(
                "Savepoint '{}' already rolled back",
                self.name
            )));
        }

        // Update checksum
        let depth = self.transaction_depth.load(Ordering::SeqCst);
        let mut hasher = self.hasher.lock().await;
        if depth > 1 {
            hasher.update(format!("D{depth}:").as_bytes());
        }
        hasher.update(b"RELEASE_SAVEPOINT:");
        hasher.update(self.name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        Ok(())
    }

    async fn rollback_to(self: Box<Self>) -> Result<(), DatabaseError> {
        // Check if already rolled back
        if self.rolled_back.swap(true, Ordering::SeqCst) {
            return Err(DatabaseError::InvalidSavepointName(format!(
                "Savepoint '{}' already rolled back",
                self.name
            )));
        }

        // Check if already released
        if self.released.load(Ordering::SeqCst) {
            return Err(DatabaseError::InvalidSavepointName(format!(
                "Savepoint '{}' already released",
                self.name
            )));
        }

        // Update checksum
        let depth = self.transaction_depth.load(Ordering::SeqCst);
        let mut hasher = self.hasher.lock().await;
        if depth > 1 {
            hasher.update(format!("D{depth}:").as_bytes());
        }
        hasher.update(b"ROLLBACK_TO_SAVEPOINT:");
        hasher.update(self.name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        Ok(())
    }

    fn name(&self) -> &str {
        &self.name
    }
}

/// A database implementation that calculates checksums instead of executing SQL
///
/// This type implements the `Database` trait but instead of executing database
/// operations, it computes a SHA-256 checksum of all operations in a deterministic
/// way. This is used by the migration system to:
///
/// * Generate checksums for migration validation
/// * Detect if migration content has changed
/// * Ensure migration reproducibility
///
/// # Examples
///
/// ```
/// # #[cfg(feature = "raw-sql")]
/// # {
/// use switchy_schema::ChecksumDatabase;
/// use switchy_database::Database;
///
/// # async fn example() -> switchy_schema::Result<()> {
/// let db = ChecksumDatabase::new();
///
/// // Perform database operations
/// db.exec_raw("CREATE TABLE users (id INTEGER PRIMARY KEY)").await?;
///
/// // Get the checksum
/// let checksum = db.finalize().await;
/// assert_eq!(checksum.len(), 32); // SHA-256 produces 32 bytes
/// # Ok(())
/// # }
/// # }
/// ```
#[derive(Debug)]
pub struct ChecksumDatabase {
    hasher: Arc<Mutex<Sha256>>,
    transaction_depth: Arc<AtomicUsize>,
}

impl Default for ChecksumDatabase {
    fn default() -> Self {
        Self::new()
    }
}

impl ChecksumDatabase {
    /// Create a new checksum database with a fresh hasher
    #[must_use]
    pub fn new() -> Self {
        Self {
            hasher: Arc::new(Mutex::new(Sha256::new())),
            transaction_depth: Arc::new(AtomicUsize::new(0)),
        }
    }

    const fn with_hasher(hasher: Arc<Mutex<Sha256>>, transaction_depth: Arc<AtomicUsize>) -> Self {
        Self {
            hasher,
            transaction_depth,
        }
    }

    /// Digest a look at the schema, which is always that of an empty database
    async fn inspect(&self, operation: &str, names: &[&str]) {
        let mut hasher = self.hasher.lock().await;
        hasher.update(operation.as_bytes());
        for name in names {
            hasher.update(b":");
            hasher.update(name.as_bytes());
        }
        hasher.update(b";");
    }

    /// Finalize the checksum and return the computed hash
    ///
    /// This consumes the `ChecksumDatabase` and returns the final SHA-256 hash
    /// as a 32-byte `Bytes` value. The hash represents all database operations
    /// that were performed on this instance.
    #[must_use]
    pub async fn finalize(self) -> bytes::Bytes {
        match Arc::try_unwrap(self.hasher) {
            Ok(mutex) => {
                let hasher = mutex.into_inner();
                bytes::Bytes::from(hasher.finalize().to_vec())
            }
            Err(arc) => {
                let hasher = arc.lock().await;
                let cloned = hasher.clone();
                drop(hasher);
                bytes::Bytes::from(cloned.finalize().to_vec())
            }
        }
    }
}

#[async_trait]
impl Database for ChecksumDatabase {
    // Query builders use default implementations
    // fn select, update, insert, etc. return query builders

    async fn query(
        &self,
        query: &switchy_database::query::SelectQuery<'_>,
    ) -> Result<Vec<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"QUERY:");
        query.update_digest(&mut hasher);
        drop(hasher);
        Ok(vec![])
    }

    async fn query_first(
        &self,
        query: &switchy_database::query::SelectQuery<'_>,
    ) -> Result<Option<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"QUERY_FIRST:");
        query.update_digest(&mut hasher);
        drop(hasher);
        Ok(None)
    }

    async fn exec_update(
        &self,
        statement: &switchy_database::query::UpdateStatement<'_>,
    ) -> Result<Vec<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"UPDATE:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(vec![])
    }

    async fn exec_update_first(
        &self,
        statement: &switchy_database::query::UpdateStatement<'_>,
    ) -> Result<Option<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"UPDATE_FIRST:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(None)
    }

    async fn exec_insert(
        &self,
        statement: &switchy_database::query::InsertStatement<'_>,
    ) -> Result<Row, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"INSERT:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(Row { columns: vec![] }) // Empty row using known struct layout
    }

    async fn exec_upsert(
        &self,
        statement: &switchy_database::query::UpsertStatement<'_>,
    ) -> Result<Vec<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"UPSERT:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(vec![])
    }

    async fn exec_upsert_first(
        &self,
        statement: &switchy_database::query::UpsertStatement<'_>,
    ) -> Result<Row, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"UPSERT_FIRST:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(Row { columns: vec![] })
    }

    async fn exec_upsert_multi(
        &self,
        statement: &switchy_database::query::UpsertMultiStatement<'_>,
    ) -> Result<Vec<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"UPSERT_MULTI:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(vec![])
    }

    async fn exec_delete(
        &self,
        statement: &switchy_database::query::DeleteStatement<'_>,
    ) -> Result<Vec<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"DELETE:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(vec![])
    }

    async fn exec_delete_first(
        &self,
        statement: &switchy_database::query::DeleteStatement<'_>,
    ) -> Result<Option<Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"DELETE_FIRST:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(None)
    }

    #[cfg(feature = "raw-sql")]
    async fn exec_raw(&self, statement: &str) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"EXEC_RAW:");
        hasher.update(statement.as_bytes());
        drop(hasher);
        Ok(())
    }

    fn trigger_close(&self) -> Result<(), DatabaseError> {
        Ok(())
    }

    async fn close(&self) -> Result<(), DatabaseError> {
        Ok(())
    }

    async fn exec_create_table(
        &self,
        statement: &switchy_database::schema::CreateTableStatement<'_>,
    ) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"CREATE_TABLE:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(())
    }

    async fn exec_drop_table(
        &self,
        statement: &switchy_database::schema::DropTableStatement<'_>,
    ) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"DROP_TABLE:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(())
    }

    async fn exec_create_index(
        &self,
        statement: &switchy_database::schema::CreateIndexStatement<'_>,
    ) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"CREATE_INDEX:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(())
    }

    async fn exec_drop_index(
        &self,
        statement: &switchy_database::schema::DropIndexStatement<'_>,
    ) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"DROP_INDEX:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(())
    }

    async fn exec_alter_table(
        &self,
        statement: &switchy_database::schema::AlterTableStatement<'_>,
    ) -> Result<(), DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"ALTER_TABLE:");
        statement.update_digest(&mut hasher);
        drop(hasher);
        Ok(())
    }

    async fn table_exists(&self, table_name: &str) -> Result<bool, DatabaseError> {
        self.inspect("TABLE_EXISTS", &[table_name]).await;
        Ok(false)
    }

    async fn get_table_info(
        &self,
        table_name: &str,
    ) -> Result<Option<switchy_database::schema::TableInfo>, DatabaseError> {
        self.inspect("GET_TABLE_INFO", &[table_name]).await;
        Ok(None)
    }

    async fn get_table_columns(
        &self,
        table_name: &str,
    ) -> Result<Vec<switchy_database::schema::ColumnInfo>, DatabaseError> {
        self.inspect("GET_TABLE_COLUMNS", &[table_name]).await;
        Ok(vec![])
    }

    async fn column_exists(
        &self,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool, DatabaseError> {
        self.inspect("COLUMN_EXISTS", &[table_name, column_name])
            .await;
        Ok(false)
    }

    async fn list_tables(&self) -> Result<Vec<String>, DatabaseError> {
        self.inspect("LIST_TABLES", &[]).await;
        Ok(vec![])
    }

    #[cfg(feature = "raw-sql")]
    async fn query_raw(&self, query: &str) -> Result<Vec<switchy_database::Row>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"QUERY_RAW:");
        hasher.update(query.as_bytes());
        drop(hasher);
        Ok(vec![])
    }

    async fn begin_transaction(&self) -> Result<Box<dyn DatabaseTransaction>, DatabaseError> {
        let depth = self.transaction_depth.fetch_add(1, Ordering::SeqCst);
        let mut hasher = self.hasher.lock().await;
        if depth > 0 {
            hasher.update(format!("D{}:", depth + 1).as_bytes());
        }
        hasher.update(b"BEGIN_TRANSACTION:");
        drop(hasher);

        let tx = Self::with_hasher(self.hasher.clone(), self.transaction_depth.clone());
        Ok(Box::new(tx))
    }

    #[cfg(feature = "raw-sql")]
    async fn exec_raw_params(
        &self,
        query: &str,
        params: &[switchy_database::DatabaseValue],
    ) -> Result<u64, switchy_database::DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"EXEC_RAW_PARAMS:");
        hasher.update(query.as_bytes());
        hasher.update(b":");
        for param in params {
            hasher.update(format!("{param:?}").as_bytes());
            hasher.update(b",");
        }
        drop(hasher);
        Ok(0)
    }

    #[cfg(feature = "raw-sql")]
    async fn query_raw_params(
        &self,
        query: &str,
        params: &[switchy_database::DatabaseValue],
    ) -> Result<Vec<switchy_database::Row>, switchy_database::DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"QUERY_RAW_PARAMS:");
        hasher.update(query.as_bytes());
        hasher.update(b":");
        for param in params {
            hasher.update(format!("{param:?}").as_bytes());
            hasher.update(b",");
        }
        drop(hasher);
        Ok(vec![])
    }
}

#[async_trait]
impl DatabaseTransaction for ChecksumDatabase {
    async fn commit(self: Box<Self>) -> Result<(), DatabaseError> {
        self.transaction_depth.fetch_sub(1, Ordering::SeqCst);
        self.hasher.lock().await.update(b"COMMIT:");
        Ok(())
    }

    async fn rollback(self: Box<Self>) -> Result<(), DatabaseError> {
        self.transaction_depth.fetch_sub(1, Ordering::SeqCst);
        self.hasher.lock().await.update(b"ROLLBACK:");
        Ok(())
    }

    async fn savepoint(&self, name: &str) -> Result<Box<dyn Savepoint>, DatabaseError> {
        // Validate name
        if name.is_empty() {
            return Err(DatabaseError::InvalidSavepointName(
                "Savepoint name cannot be empty".to_string(),
            ));
        }

        // Update checksum
        let depth = self.transaction_depth.load(Ordering::SeqCst);
        let mut hasher = self.hasher.lock().await;
        if depth > 1 {
            hasher.update(format!("D{depth}:").as_bytes());
        }
        hasher.update(b"SAVEPOINT:");
        hasher.update(name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        // Create savepoint
        Ok(Box::new(ChecksumSavepoint {
            name: name.to_string(),
            hasher: self.hasher.clone(),
            transaction_depth: self.transaction_depth.clone(),
            released: Arc::new(AtomicBool::new(false)),
            rolled_back: Arc::new(AtomicBool::new(false)),
        }))
    }

    /// CASCADE target discovery (checksum tracking)
    async fn find_cascade_targets(
        &self,
        table_name: &str,
    ) -> Result<switchy_database::schema::DropPlan, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"FIND_CASCADE_TARGETS:");
        hasher.update(table_name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        // Return deterministic result for checksum consistency
        Ok(switchy_database::schema::DropPlan::Simple(vec![
            table_name.to_string(),
        ]))
    }

    /// Dependency check (checksum tracking)
    async fn has_any_dependents(&self, table_name: &str) -> Result<bool, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"HAS_ANY_DEPENDENTS:");
        hasher.update(table_name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        // Return deterministic result for checksum consistency
        Ok(false)
    }

    /// Direct dependents (checksum tracking)
    async fn get_direct_dependents(
        &self,
        table_name: &str,
    ) -> Result<std::collections::BTreeSet<String>, DatabaseError> {
        let mut hasher = self.hasher.lock().await;
        hasher.update(b"GET_DIRECT_DEPENDENTS:");
        hasher.update(table_name.as_bytes());
        hasher.update(b":");
        drop(hasher);

        // Return deterministic empty result for checksum consistency
        Ok(std::collections::BTreeSet::new())
    }
}

/// Calculate a SHA-256 hash of the given content
///
/// This is a convenience function for computing checksums of string content.
/// It returns a 32-byte hash that can be used for content validation.
///
/// # Examples
///
/// ```
/// use switchy_schema::calculate_hash;
///
/// let hash1 = calculate_hash("SELECT * FROM users");
/// let hash2 = calculate_hash("SELECT * FROM users");
/// let hash3 = calculate_hash("SELECT * FROM posts");
///
/// assert_eq!(hash1, hash2); // Same content produces same hash
/// assert_ne!(hash1, hash3); // Different content produces different hash
/// assert_eq!(hash1.len(), 32); // SHA-256 produces 32 bytes
/// ```
#[must_use]
pub fn calculate_hash(content: &str) -> bytes::Bytes {
    use sha2::{Digest as _, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    bytes::Bytes::from(hasher.finalize().to_vec())
}

#[cfg(test)]
#[allow(clippy::items_after_test_module)]
mod tests {
    use super::*;
    use switchy_database::DatabaseValue;

    #[test]
    fn typed_expression_checksums_preserve_operands_and_limits() {
        use switchy_database::query::{bounded_text, qualified_column, where_gt_expression};
        let digest = |expression: &dyn switchy_database::query::Expression| {
            let mut hasher = Sha256::new();
            expression.expression_type().update_digest(&mut hasher);
            hasher.finalize()
        };
        let first = where_gt_expression(qualified_column("runs", "id"), 7);
        let same = where_gt_expression(qualified_column("runs", "id"), 7);
        let changed_column = where_gt_expression(qualified_column("runs", "other"), 7);
        let changed_value = where_gt_expression(qualified_column("runs", "id"), 8);
        assert_eq!(digest(&first), digest(&same));
        assert_ne!(digest(&first), digest(&changed_column));
        assert_ne!(digest(&first), digest(&changed_value));
        let small = bounded_text(qualified_column("runs", "payload"), 10, DatabaseValue::Null);
        let large = bounded_text(qualified_column("runs", "payload"), 20, DatabaseValue::Null);
        assert_ne!(digest(&small), digest(&large));
    }

    #[switchy_async::test]
    async fn test_same_operations_produce_identical_checksums() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Perform identical operations on both
        db1.exec_create_table(&db1.create_table("test"))
            .await
            .unwrap();
        db2.exec_create_table(&db2.create_table("test"))
            .await
            .unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_eq!(
            checksum1, checksum2,
            "Same operations should produce identical checksums"
        );
    }

    #[switchy_async::test]
    async fn test_different_operations_produce_different_checksums() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Perform different operations
        db1.exec_create_table(&db1.create_table("test1"))
            .await
            .unwrap();
        db2.exec_create_table(&db2.create_table("test2"))
            .await
            .unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Different operations should produce different checksums"
        );
    }

    #[switchy_async::test]
    async fn test_transaction_patterns_produce_different_checksums() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Transaction with commit
        let tx1 = db1.begin_transaction().await.unwrap();
        tx1.commit().await.unwrap();

        // Transaction with rollback
        let tx2 = db2.begin_transaction().await.unwrap();
        tx2.rollback().await.unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Commit vs rollback should produce different checksums"
        );
    }

    #[switchy_async::test]
    async fn test_graceful_finalize_with_multiple_arc_references() {
        let db = ChecksumDatabase::new();

        // Create multiple references to the hasher
        let hasher_ref = db.hasher.clone();

        // This should not panic even with multiple Arc references
        let checksum = db.finalize().await;

        assert_eq!(checksum.len(), 32, "Checksum should be exactly 32 bytes");

        // Verify the reference is still valid
        let _guard = hasher_ref.lock().await;
    }

    #[switchy_async::test]
    async fn test_shared_hasher_between_parent_and_transaction() {
        let db = ChecksumDatabase::new();

        // Perform operation on parent
        db.exec_create_table(&db.create_table("parent"))
            .await
            .unwrap();

        // Begin transaction and perform operation
        let tx = db.begin_transaction().await.unwrap();
        tx.exec_create_table(&db.create_table("transaction"))
            .await
            .unwrap();
        tx.commit().await.unwrap();

        // Perform another operation on parent
        db.exec_create_table(&db.create_table("parent2"))
            .await
            .unwrap();

        let checksum = db.finalize().await;

        // Create another database with the same sequence of operations
        let db2 = ChecksumDatabase::new();
        db2.exec_create_table(&db2.create_table("parent"))
            .await
            .unwrap();

        let tx2 = db2.begin_transaction().await.unwrap();
        tx2.exec_create_table(&db2.create_table("transaction"))
            .await
            .unwrap();
        tx2.commit().await.unwrap();

        db2.exec_create_table(&db2.create_table("parent2"))
            .await
            .unwrap();

        let checksum2 = db2.finalize().await;

        assert_eq!(
            checksum, checksum2,
            "Parent and transaction operations should produce consistent checksums"
        );
    }

    #[switchy_async::test]
    async fn test_same_operations_with_without_transactions_differ() {
        // Without transaction
        let db1 = ChecksumDatabase::new();
        db1.exec_insert(&db1.insert("test").value("id", 1))
            .await
            .unwrap();
        let checksum1 = db1.finalize().await;

        // With transaction
        let db2 = ChecksumDatabase::new();
        let tx = db2.begin_transaction().await.unwrap();
        let insert = db2.insert("test").value("id", 1);
        tx.exec_insert(&insert).await.unwrap();
        tx.commit().await.unwrap();
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Transaction wrapper should affect checksum - same operations should produce different hashes"
        );

        // Verify both are valid 32-byte checksums
        assert_eq!(checksum1.len(), 32);
        assert_eq!(checksum2.len(), 32);

        // Test rollback produces different checksum than commit
        let db3 = ChecksumDatabase::new();
        let tx = db3.begin_transaction().await.unwrap();
        let insert = db3.insert("test").value("id", 1);
        tx.exec_insert(&insert).await.unwrap();
        tx.rollback().await.unwrap();
        let checksum3 = db3.finalize().await;

        assert_ne!(
            checksum2, checksum3,
            "Commit vs rollback should produce different checksums"
        );
        assert_ne!(
            checksum1, checksum3,
            "Direct operation vs transaction rollback should produce different checksums"
        );
    }

    #[test]
    fn not_like_digest_distinguishes_column_and_pattern() {
        use sha2::{Digest as _, Sha256};
        use switchy_database::query::{Expression as _, where_not_like};

        let digest = |column: &str, pattern: &str| {
            let expression = where_not_like(column, pattern);
            let mut hasher = Sha256::new();
            expression.expression_type().update_digest(&mut hasher);
            hasher.finalize()
        };
        assert_eq!(digest("name", "sqlite_%"), digest("name", "sqlite_%"));
        assert_ne!(digest("name", "sqlite_%"), digest("type", "sqlite_%"));
        assert_ne!(digest("name", "sqlite_%"), digest("name", "other_%"));
    }

    #[test]
    fn test_database_value_digest_coverage() {
        use sha2::{Digest as _, Sha256};

        let mut hasher = Sha256::new();

        // Test all DatabaseValue variants
        DatabaseValue::Null.update_digest(&mut hasher);
        DatabaseValue::String("test".to_string()).update_digest(&mut hasher);
        DatabaseValue::StringOpt(Some("test".to_string())).update_digest(&mut hasher);
        DatabaseValue::StringOpt(None).update_digest(&mut hasher);
        DatabaseValue::Bool(true).update_digest(&mut hasher);
        DatabaseValue::BoolOpt(Some(false)).update_digest(&mut hasher);
        DatabaseValue::BoolOpt(None).update_digest(&mut hasher);
        DatabaseValue::Int64(42).update_digest(&mut hasher);
        DatabaseValue::Int64Opt(Some(42)).update_digest(&mut hasher);
        DatabaseValue::Int64Opt(None).update_digest(&mut hasher);
        DatabaseValue::UInt64(42u64).update_digest(&mut hasher);
        DatabaseValue::UInt64Opt(Some(42u64)).update_digest(&mut hasher);
        DatabaseValue::UInt64Opt(None).update_digest(&mut hasher);
        DatabaseValue::Real64(std::f64::consts::PI).update_digest(&mut hasher);
        DatabaseValue::Real64Opt(Some(std::f64::consts::PI)).update_digest(&mut hasher);
        DatabaseValue::Real64Opt(None).update_digest(&mut hasher);
        DatabaseValue::Real32(std::f32::consts::PI).update_digest(&mut hasher);
        DatabaseValue::Real32Opt(Some(std::f32::consts::PI)).update_digest(&mut hasher);
        DatabaseValue::Real32Opt(None).update_digest(&mut hasher);
        DatabaseValue::Now.update_digest(&mut hasher);
        DatabaseValue::now()
            .plus_days(1)
            .build()
            .update_digest(&mut hasher);

        let checksum = hasher.finalize();

        // Verify we got a valid checksum
        assert_eq!(checksum.len(), 32, "Checksum should be 32 bytes");
    }

    #[test]
    fn test_calculate_hash_function() {
        let hash1 = calculate_hash("test content");
        let hash2 = calculate_hash("test content");
        let hash3 = calculate_hash("different content");

        assert_eq!(hash1, hash2, "Same content should produce same hash");
        assert_ne!(
            hash1, hash3,
            "Different content should produce different hash"
        );
        assert_eq!(hash1.len(), 32, "Hash should be 32 bytes");
    }

    #[switchy_async::test]
    async fn test_all_database_methods_implemented() {
        let db = ChecksumDatabase::new();

        // Test basic query methods
        let query = db.select("test_table");
        db.query(&query).await.unwrap();
        db.query_first(&query).await.unwrap();

        // Test update methods
        let update = db.update("test_table");
        db.exec_update(&update).await.unwrap();
        db.exec_update_first(&update).await.unwrap();

        // Test insert methods
        let insert = db.insert("test_table");
        let row = db.exec_insert(&insert).await.unwrap();
        assert_eq!(row.columns.len(), 0, "Insert should return empty row");

        // Test upsert methods
        let upsert = db.upsert("test_table");
        db.exec_upsert(&upsert).await.unwrap();
        let row = db.exec_upsert_first(&upsert).await.unwrap();
        assert_eq!(row.columns.len(), 0, "Upsert should return empty row");

        let upsert_multi = db.upsert_multi("test_table");
        db.exec_upsert_multi(&upsert_multi).await.unwrap();

        // Test delete methods
        let delete = db.delete("test_table");
        db.exec_delete(&delete).await.unwrap();
        db.exec_delete_first(&delete).await.unwrap();

        // Test raw execution
        #[cfg(feature = "raw-sql")]
        db.exec_raw("SELECT 1").await.unwrap();

        // Test close methods
        db.trigger_close().unwrap();
        db.close().await.unwrap();

        // Test schema methods
        let create_table = db.create_table("test_table");
        db.exec_create_table(&create_table).await.unwrap();

        let drop_table = db.drop_table("test_table");
        db.exec_drop_table(&drop_table).await.unwrap();

        let create_index = db.create_index("test_index");
        db.exec_create_index(&create_index).await.unwrap();

        let drop_index = db.drop_index("test_index", "test_table");
        db.exec_drop_index(&drop_index).await.unwrap();

        let alter_table = db.alter_table("test_table");
        db.exec_alter_table(&alter_table).await.unwrap();

        // Test transaction
        let tx = db.begin_transaction().await.unwrap();
        tx.commit().await.unwrap();

        let checksum = db.finalize().await;
        assert_eq!(checksum.len(), 32, "Checksum should be 32 bytes");
    }

    #[switchy_async::test]
    async fn looks_at_the_schema_are_part_of_the_checksum() {
        async fn checksum(table: &str, column: &str) -> bytes::Bytes {
            let db = ChecksumDatabase::new();
            assert!(!db.table_exists(table).await.unwrap());
            assert!(!db.column_exists(table, column).await.unwrap());
            assert!(db.get_table_info(table).await.unwrap().is_none());
            assert_eq!(db.get_table_columns(table).await.unwrap().len(), 0);
            assert_eq!(db.list_tables().await.unwrap().len(), 0);
            db.finalize().await
        }

        let first = checksum("songs", "title").await;
        assert_eq!(first, checksum("songs", "title").await);
        assert_ne!(first, checksum("songs", "size").await);
        assert_ne!(first, checksum("albums", "title").await);
    }

    #[switchy_async::test]
    async fn test_row_construction() {
        let db = ChecksumDatabase::new();
        let insert = db.insert("test_table");
        let row = db.exec_insert(&insert).await.unwrap();

        // Verify Row construction works as expected
        assert_eq!(row.columns.len(), 0);
        assert_eq!(row.columns, vec![]);
    }

    #[switchy_async::test]
    async fn test_transaction_digest_updates() {
        let db = ChecksumDatabase::new();

        // Capture initial state
        let initial_db = ChecksumDatabase::new();
        let initial_checksum = initial_db.finalize().await;

        // Begin transaction (should update digest)
        let tx = db.begin_transaction().await.unwrap();

        // Commit (should update digest differently than rollback)
        tx.commit().await.unwrap();

        let final_checksum = db.finalize().await;

        assert_ne!(
            initial_checksum, final_checksum,
            "Transaction operations should change checksum"
        );
    }

    #[switchy_async::test]
    async fn test_nested_transactions_produce_different_checksums() {
        let db1 = ChecksumDatabase::new();
        let tx1 = db1.begin_transaction().await.unwrap();
        tx1.commit().await.unwrap();
        let checksum1 = db1.finalize().await;

        let db2 = ChecksumDatabase::new();
        let tx1 = db2.begin_transaction().await.unwrap();
        let tx2 = tx1.begin_transaction().await.unwrap();
        tx2.commit().await.unwrap();
        tx1.commit().await.unwrap();
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Single vs nested transactions should produce different checksums"
        );
    }

    #[switchy_async::test]
    async fn test_savepoint_creation_updates_checksum() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // One database creates a savepoint, the other doesn't
        let tx1 = db1.begin_transaction().await.unwrap();
        let _sp1 = tx1.savepoint("test_sp").await.unwrap();
        tx1.commit().await.unwrap();

        let tx2 = db2.begin_transaction().await.unwrap();
        tx2.commit().await.unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Savepoint creation should update checksum"
        );
    }

    #[switchy_async::test]
    async fn test_savepoint_release_vs_rollback_different_checksums() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Database 1: create savepoint and release
        let tx1 = db1.begin_transaction().await.unwrap();
        let sp1 = tx1.savepoint("test_sp").await.unwrap();
        sp1.release().await.unwrap();
        tx1.commit().await.unwrap();

        // Database 2: create savepoint and rollback
        let tx2 = db2.begin_transaction().await.unwrap();
        let sp2 = tx2.savepoint("test_sp").await.unwrap();
        sp2.rollback_to().await.unwrap();
        tx2.commit().await.unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Savepoint release vs rollback should produce different checksums"
        );
    }

    #[switchy_async::test]
    async fn test_multiple_savepoints_different_names() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Database 1: create savepoint with name "sp1"
        let tx1 = db1.begin_transaction().await.unwrap();
        let sp1 = tx1.savepoint("sp1").await.unwrap();
        sp1.release().await.unwrap();
        tx1.commit().await.unwrap();

        // Database 2: create savepoint with name "sp2"
        let tx2 = db2.begin_transaction().await.unwrap();
        let sp2 = tx2.savepoint("sp2").await.unwrap();
        sp2.release().await.unwrap();
        tx2.commit().await.unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Different savepoint names should produce different checksums"
        );
    }

    #[switchy_async::test]
    async fn test_savepoint_double_release_error() {
        let db = ChecksumDatabase::new();
        let tx = db.begin_transaction().await.unwrap();
        let sp = tx.savepoint("test_sp").await.unwrap();

        // First release should succeed
        sp.release().await.unwrap();

        // Second release should fail - but we can't test this because savepoint is consumed
        // This test verifies the structure compiles and basic usage works
        tx.commit().await.unwrap();
        let _ = db.finalize().await;
    }

    #[switchy_async::test]
    async fn test_savepoint_nested_transactions() {
        let db1 = ChecksumDatabase::new();
        let db2 = ChecksumDatabase::new();

        // Database 1: nested transaction with savepoint
        let tx1_outer = db1.begin_transaction().await.unwrap();
        let tx1_inner = tx1_outer.begin_transaction().await.unwrap();
        let sp1 = tx1_inner.savepoint("nested_sp").await.unwrap();
        sp1.release().await.unwrap();
        tx1_inner.commit().await.unwrap();
        tx1_outer.commit().await.unwrap();

        // Database 2: single transaction with savepoint
        let tx2 = db2.begin_transaction().await.unwrap();
        let sp2 = tx2.savepoint("nested_sp").await.unwrap();
        sp2.release().await.unwrap();
        tx2.commit().await.unwrap();

        let checksum1 = db1.finalize().await;
        let checksum2 = db2.finalize().await;

        assert_ne!(
            checksum1, checksum2,
            "Nested vs single transaction savepoints should produce different checksums"
        );
    }
}

// Digest implementations for database types
impl Digest for DatabaseValue {
    #[allow(clippy::too_many_lines)]
    fn update_digest(&self, hasher: &mut Sha256) {
        match self {
            Self::Null => hasher.update(b"NULL"),
            Self::String(s) => {
                hasher.update(b"STR:");
                hasher.update(s.as_bytes());
            }
            Self::StringOpt(opt) => {
                hasher.update(b"STROPT:");
                if let Some(s) = opt {
                    hasher.update(s.as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Bool(b) => {
                hasher.update(b"BOOL:");
                hasher.update([u8::from(*b)]);
            }
            Self::BoolOpt(opt) => {
                hasher.update(b"BOOLOPT:");
                if let Some(b) = opt {
                    hasher.update([u8::from(*b)]);
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Int8(n) => {
                hasher.update(b"INT8:");
                hasher.update(n.to_le_bytes());
            }
            Self::Int8Opt(opt) => {
                hasher.update(b"INT8OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::UInt8(n) => {
                hasher.update(b"UINT8:");
                hasher.update(n.to_le_bytes());
            }
            Self::UInt8Opt(opt) => {
                hasher.update(b"UINT8OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Int16(n) => {
                hasher.update(b"INT16:");
                hasher.update(n.to_le_bytes());
            }
            Self::Int16Opt(opt) => {
                hasher.update(b"INT16OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::UInt16(n) => {
                hasher.update(b"UINT16:");
                hasher.update(n.to_le_bytes());
            }
            Self::UInt16Opt(opt) => {
                hasher.update(b"UINT16OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Int32(n) => {
                hasher.update(b"INT32:");
                hasher.update(n.to_le_bytes());
            }
            Self::Int32Opt(opt) => {
                hasher.update(b"INT32OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::UInt32(n) => {
                hasher.update(b"UINT32:");
                hasher.update(n.to_le_bytes());
            }
            Self::UInt32Opt(opt) => {
                hasher.update(b"UINT32OPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Int64(n) => {
                hasher.update(b"NUM:");
                hasher.update(n.to_le_bytes());
            }
            Self::Int64Opt(opt) => {
                hasher.update(b"NUMOPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::UInt64(n) => {
                hasher.update(b"UNUM:");
                hasher.update(n.to_le_bytes());
            }
            Self::UInt64Opt(opt) => {
                hasher.update(b"UNUMOPT:");
                if let Some(n) = opt {
                    hasher.update(n.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Real64(r) => {
                hasher.update(b"REAL:");
                hasher.update(r.to_le_bytes());
            }
            Self::Real64Opt(opt) => {
                hasher.update(b"REALOPT:");
                if let Some(r) = opt {
                    hasher.update(r.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Real32(r) => {
                hasher.update(b"REAL32:");
                hasher.update(r.to_le_bytes());
            }
            Self::Real32Opt(opt) => {
                hasher.update(b"REAL32OPT:");
                if let Some(r) = opt {
                    hasher.update(r.to_le_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Now => hasher.update(b"NOW"),
            Self::NowPlus(interval) => {
                hasher.update(b"NOWPLUS:");
                // Hash the interval components for deterministic hashing
                hasher.update(interval.years.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.months.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.days.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.hours.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.minutes.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.seconds.to_le_bytes());
                hasher.update(b",");
                hasher.update(interval.nanos.to_le_bytes());
            }
            Self::DateTime(dt) => {
                hasher.update(b"DT:");
                hasher.update(dt.to_string().as_bytes());
            }
            #[cfg(feature = "decimal")]
            Self::Decimal(d) => {
                hasher.update(b"DECIMAL:");
                hasher.update(d.to_string().as_bytes());
            }
            #[cfg(feature = "decimal")]
            Self::DecimalOpt(opt) => {
                hasher.update(b"DECIMALOPT:");
                if let Some(r) = opt {
                    hasher.update(r.to_string().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            #[cfg(feature = "uuid")]
            Self::Uuid(d) => {
                hasher.update(b"UUID:");
                hasher.update(d.to_string().as_bytes());
            }
            #[cfg(feature = "uuid")]
            Self::UuidOpt(opt) => {
                hasher.update(b"UUIDOPT:");
                if let Some(r) = opt {
                    hasher.update(r.to_string().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Bytes(bytes) => {
                hasher.update(b"BYTES:");
                hasher.update(bytes);
            }
            Self::BytesOpt(opt) => {
                hasher.update(b"BYTESOPT:");
                if let Some(bytes) = opt {
                    hasher.update(bytes);
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Date(d) => {
                hasher.update(b"DATE:");
                hasher.update(d.to_string().as_bytes());
            }
            Self::DateOpt(opt) => {
                hasher.update(b"DATEOPT:");
                if let Some(d) = opt {
                    hasher.update(d.to_string().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Time(t) => {
                hasher.update(b"TIME:");
                hasher.update(t.to_string().as_bytes());
            }
            Self::TimeOpt(opt) => {
                hasher.update(b"TIMEOPT:");
                if let Some(t) = opt {
                    hasher.update(t.to_string().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::DateTimeTz(dt) => {
                hasher.update(b"DTTZ:");
                hasher.update(dt.to_rfc3339().as_bytes());
            }
            Self::DateTimeTzOpt(opt) => {
                hasher.update(b"DTTZOPT:");
                if let Some(dt) = opt {
                    hasher.update(dt.to_rfc3339().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            Self::Other { type_name, text } => {
                hasher.update(b"OTHER:");
                hasher.update(type_name.as_bytes());
                hasher.update(b":");
                hasher.update(text.as_bytes());
            }
            Self::Array(array) => {
                hasher.update(b"ARRAY:");
                hasher.update(format!("{:?}:", array.element_type()).as_bytes());
                hasher.update(array.to_json().as_bytes());
            }
            Self::ArrayOpt(opt) => {
                hasher.update(b"ARRAYOPT:");
                if let Some(array) = opt {
                    hasher.update(format!("{:?}:", array.element_type()).as_bytes());
                    hasher.update(array.to_json().as_bytes());
                } else {
                    hasher.update(b"NONE");
                }
            }
            // Feature-gated variants (e.g. `json`) enabled through feature unification
            #[allow(unreachable_patterns)]
            other => {
                hasher.update(b"DEBUG:");
                hasher.update(format!("{other:?}").as_bytes());
            }
        }
    }
}

// Digest implementation for ExpressionType enum
#[cfg(test)]
mod qualified_column_tests {
    use super::*;
    use switchy_database::query::qualified_column;

    #[test]
    fn byte_length_digest_preserves_operand_and_operation() {
        use switchy_database::query::{Expression, byte_length, identifier};

        let digest = |expression: &dyn Expression| {
            let mut hasher = Sha256::new();
            expression.expression_type().update_digest(&mut hasher);
            hasher.finalize()
        };
        assert_eq!(
            digest(&byte_length(identifier("payload"))),
            digest(&byte_length(identifier("payload")))
        );
        assert_ne!(
            digest(&byte_length(identifier("payload"))),
            digest(&byte_length(identifier("other")))
        );
        assert_ne!(
            digest(&byte_length(identifier("payload"))),
            digest(&identifier("payload"))
        );
        assert_ne!(
            digest(&byte_length(qualified_column("a", "value"))),
            digest(&byte_length(qualified_column("b", "value")))
        );
    }

    #[test]
    fn qualified_digest_preserves_component_boundaries() {
        let digest = |table: &str, column: &str| {
            let expression = qualified_column(table, column);
            let mut hasher = Sha256::new();
            expression.expression_type().update_digest(&mut hasher);
            hasher.finalize()
        };
        assert_eq!(digest("items", "value"), digest("items", "value"));
        assert_ne!(digest("a", "bc"), digest("ab", "c"));
        assert_ne!(digest("表", "列"), digest("列", "表"));
    }
}

impl Digest for ExpressionType<'_> {
    #[allow(clippy::too_many_lines, clippy::cognitive_complexity)]
    fn update_digest(&self, hasher: &mut Sha256) {
        match self {
            ExpressionType::GtExpression(expr) => {
                hasher.update(b"GT_EXPRESSION:");
                expr.left.expression_type().update_digest(hasher);
                expr.right.expression_type().update_digest(hasher);
            }
            ExpressionType::EqExpression(expr) => {
                hasher.update(b"EQ_EXPRESSION:");
                expr.left.expression_type().update_digest(hasher);
                expr.right.expression_type().update_digest(hasher);
            }
            ExpressionType::NotEqExpression(expr) => {
                hasher.update(b"NOT_EQ_EXPRESSION:");
                expr.left.expression_type().update_digest(hasher);
                expr.right.expression_type().update_digest(hasher);
            }
            ExpressionType::Add(expr) => {
                hasher.update(b"ADD:");
                expr.left.expression_type().update_digest(hasher);
                expr.right.expression_type().update_digest(hasher);
            }
            ExpressionType::StorageType(expr) => {
                hasher.update(b"STORAGE_TYPE:");
                expr.expression.expression_type().update_digest(hasher);
            }
            ExpressionType::StorageCast(expr) => {
                hasher.update(b"STORAGE_CAST:");
                hasher.update(match expr.target {
                    switchy_database::query::StorageCastTarget::Blob => b"BLOB".as_slice(),
                    switchy_database::query::StorageCastTarget::Text => b"TEXT".as_slice(),
                });
                expr.expression.expression_type().update_digest(hasher);
            }
            ExpressionType::ZeroBlob(expr) => {
                hasher.update(b"ZERO_BLOB:");
                hasher.update(expr.length.to_le_bytes());
            }
            ExpressionType::BoundedText(expr) => {
                hasher.update(b"BOUNDED_TEXT:");
                expr.expression.expression_type().update_digest(hasher);
                hasher.update(expr.max_bytes.to_le_bytes());
                expr.fallback.update_digest(hasher);
            }
            ExpressionType::JsonTypeIs(expr) => {
                hasher.update(b"JSON_TYPE_IS:");
                expr.expression.expression_type().update_digest(hasher);
                let path = expr.path.member_name();
                hasher.update((path.len() as u64).to_le_bytes());
                hasher.update(path.as_bytes());
                hasher.update(format!("{:?}", expr.kind).as_bytes());
            }
            ExpressionType::SchemaPredicate(expr) => {
                hasher.update(b"SCHEMA_PREDICATE:");
                let predicate = expr.canonical_sqlite();
                hasher.update((predicate.len() as u64).to_le_bytes());
                hasher.update(predicate.as_bytes());
            }
            ExpressionType::Eq(expr) => {
                hasher.update(b"EQ:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Gt(expr) => {
                hasher.update(b"GT:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Lt(expr) => {
                hasher.update(b"LT:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Gte(expr) => {
                hasher.update(b"GTE:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Lte(expr) => {
                hasher.update(b"LTE:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::NotEq(expr) => {
                hasher.update(b"NOTEQ:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::In(expr) => {
                hasher.update(b"IN:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::NotIn(expr) => {
                hasher.update(b"NOTIN:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::NotLike(expr) => {
                hasher.update(b"NOTLIKE:");
                hasher.update(expr.left.value.as_bytes());
                expr.right.update_digest(hasher);
            }
            ExpressionType::InList(expr) => {
                hasher.update(b"INLIST:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Or(expr) => {
                hasher.update(b"OR:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::And(expr) => {
                hasher.update(b"AND:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Join(expr) => {
                hasher.update(b"JOIN:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Sort(expr) => {
                hasher.update(b"SORT:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            #[cfg(feature = "raw-sql")]
            ExpressionType::Literal(expr) => {
                hasher.update(b"LITERAL:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::Max(expr) => {
                hasher.update(b"MAX:");
                match expr.expression.expression_type() {
                    ExpressionType::Identifier(identifier) => {
                        hasher.update(b"IDENTIFIER:");
                        hasher.update((identifier.value.len() as u64).to_le_bytes());
                        hasher.update(identifier.value.as_bytes());
                    }
                    operand => operand.update_digest(hasher),
                }
            }
            ExpressionType::Count(expr) => {
                hasher.update(b"COUNT:");
                if let Some(expression) = &expr.expression {
                    match expression.expression_type() {
                        ExpressionType::Identifier(identifier) => {
                            hasher.update(b"IDENTIFIER:");
                            hasher.update((identifier.value.len() as u64).to_le_bytes());
                            hasher.update(identifier.value.as_bytes());
                        }
                        operand => operand.update_digest(hasher),
                    }
                } else {
                    hasher.update(b"ALL_ROWS:");
                }
            }
            ExpressionType::Min(expr) => {
                hasher.update(b"MIN:");
                match expr.expression.expression_type() {
                    ExpressionType::Identifier(identifier) => {
                        hasher.update(b"IDENTIFIER:");
                        hasher.update((identifier.value.len() as u64).to_le_bytes());
                        hasher.update(identifier.value.as_bytes());
                    }
                    operand => operand.update_digest(hasher),
                }
            }
            ExpressionType::ByteLength(expr) => {
                hasher.update(b"BYTE_LENGTH:");
                match expr.expression.expression_type() {
                    ExpressionType::Identifier(identifier) => {
                        hasher.update(b"IDENTIFIER:");
                        hasher.update((identifier.value.len() as u64).to_le_bytes());
                        hasher.update(identifier.value.as_bytes());
                    }
                    operand => operand.update_digest(hasher),
                }
            }
            ExpressionType::Coalesce(expr) => {
                hasher.update(b"COALESCE:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::QualifiedColumn(expr) => {
                hasher.update(b"QUALIFIED_COLUMN:");
                for component in [&expr.table, &expr.column] {
                    hasher.update((component.len() as u64).to_le_bytes());
                    hasher.update(component.as_bytes());
                }
            }
            ExpressionType::Identifier(expr) => {
                hasher.update(b"IDENTIFIER:");
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
            ExpressionType::SelectQuery(query) => {
                hasher.update(b"SUBQUERY:");
                query.update_digest(hasher);
            }
            ExpressionType::DatabaseValue(value) => {
                hasher.update(b"VALUE:");
                value.update_digest(hasher);
            }
            // Another crate can enable `switchy_database/raw-sql` without this
            // crate's `raw-sql`, adding `Literal`. This crate never builds one
            // then, so a fixed tag keeps digests total without inspecting it.
            #[cfg(not(feature = "raw-sql"))]
            #[allow(unreachable_patterns)]
            _ => hasher.update(b"UNSUPPORTED_EXPRESSION"),
        }
    }
}

impl Digest for SelectQuery<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"SELECT:");

        if self.distinct {
            hasher.update(b"DISTINCT");
        }

        // Sort columns for deterministic order
        let mut columns: Vec<_> = self.columns.iter().collect();
        columns.sort();

        for col in columns {
            hasher.update(b"COLUMN:");
            hasher.update(col.as_bytes());
        }

        hasher.update(b"FROM:");
        hasher.update(self.table_name.as_bytes());

        if let Some(filters) = &self.filters {
            hasher.update(b"WHERE:");
            // Sort filters for deterministic order
            let mut sorted_filters: Vec<_> = filters.iter().collect();
            sorted_filters.sort_by_key(|f| format!("{f:?}"));
            for filter in sorted_filters {
                hasher.update(b"FILTER:");
                if let Some(values) = filter.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }

        if let Some(joins) = &self.joins {
            hasher.update(b"JOINS:");
            // Sort joins for deterministic order
            let mut sorted_joins: Vec<_> = joins.iter().collect();
            sorted_joins.sort_by_key(|j| format!("{j:?}"));
            for join in sorted_joins {
                hasher.update(b"JOIN:");
                hasher.update(format!("{join:?}").as_bytes());
            }
        }

        if let Some(sorts) = &self.sorts {
            hasher.update(b"ORDERBY:");
            // Sort order by clauses for deterministic order
            let mut sorted_order: Vec<_> = sorts.iter().collect();
            sorted_order.sort_by_key(|o| format!("{o:?}"));
            for order in sorted_order {
                hasher.update(b"ORDER:");
                hasher.update(format!("{order:?}").as_bytes());
            }
        }

        if let Some(limit) = &self.limit {
            hasher.update(b"LIMIT:");
            hasher.update(limit.to_le_bytes());
        }
    }
}

impl Digest for UpdateStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"UPDATE:");
        hasher.update(self.table_name.as_bytes());

        hasher.update(b"SET:");
        // Sort values for deterministic order
        let mut sorted_values: BTreeMap<&str, _> = BTreeMap::new();
        for (k, v) in &self.values {
            sorted_values.insert(k, v);
        }
        for (key, value) in sorted_values {
            hasher.update(b"SETCLAUSE:");
            hasher.update(key.as_bytes());
            hasher.update(b"=");
            if let Some(values) = value.values() {
                for val in values {
                    val.update_digest(hasher);
                }
            }
        }

        if let Some(filters) = &self.filters {
            hasher.update(b"WHERE:");
            let mut sorted_filters: Vec<_> = filters.iter().collect();
            sorted_filters.sort_by_key(|f| format!("{f:?}"));
            for filter in sorted_filters {
                hasher.update(b"FILTER:");
                if let Some(values) = filter.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }

        if let Some(unique) = &self.unique {
            hasher.update(b"UNIQUE:");
            let mut sorted_unique: Vec<_> = unique.iter().collect();
            sorted_unique.sort();
            for col in sorted_unique {
                hasher.update(col.as_bytes());
            }
        }

        if let Some(limit) = &self.limit {
            hasher.update(b"LIMIT:");
            hasher.update(limit.to_le_bytes());
        }
    }
}

impl Digest for InsertStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"INSERT:");
        hasher.update(self.table_name.as_bytes());

        hasher.update(b"VALUES:");
        // Sort values for deterministic order
        let mut sorted_values: BTreeMap<&str, _> = BTreeMap::new();
        for (k, v) in &self.values {
            sorted_values.insert(k, v);
        }
        for (key, value) in sorted_values {
            hasher.update(key.as_bytes());
            hasher.update(b"=");
            if let Some(values) = value.values() {
                for val in values {
                    val.update_digest(hasher);
                }
            }
        }
    }
}

impl Digest for UpsertStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"UPSERT:");
        hasher.update(self.table_name.as_bytes());

        hasher.update(b"VALUES:");
        // Sort values for deterministic order
        let mut sorted_values: BTreeMap<&str, _> = BTreeMap::new();
        for (k, v) in &self.values {
            sorted_values.insert(k, v);
        }
        for (key, value) in sorted_values {
            hasher.update(key.as_bytes());
            hasher.update(b"=");
            if let Some(values) = value.values() {
                for val in values {
                    val.update_digest(hasher);
                }
            }
        }

        if let Some(filters) = &self.filters {
            hasher.update(b"WHERE:");
            let mut sorted_filters: Vec<_> = filters.iter().collect();
            sorted_filters.sort_by_key(|f| format!("{f:?}"));
            for filter in sorted_filters {
                hasher.update(b"FILTER:");
                if let Some(values) = filter.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }

        if let Some(unique) = &self.unique {
            hasher.update(b"UNIQUE:");
            let mut sorted_unique: Vec<_> = unique.iter().collect();
            sorted_unique.sort();
            for col in sorted_unique {
                hasher.update(col.as_bytes());
            }
        }

        if let Some(limit) = &self.limit {
            hasher.update(b"LIMIT:");
            hasher.update(limit.to_le_bytes());
        }
    }
}

impl Digest for UpsertMultiStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"UPSERT_MULTI:");
        hasher.update(self.table_name.as_bytes());

        // Process multiple value sets with deterministic ordering
        hasher.update(b"VALUES:");
        for values in &self.values {
            hasher.update(b"VALUESET:");
            let mut sorted_values: BTreeMap<&str, _> = BTreeMap::new();
            for (k, v) in values {
                sorted_values.insert(k, v);
            }
            for (key, value) in sorted_values {
                hasher.update(key.as_bytes());
                hasher.update(b"=");
                if let Some(values) = value.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }

        if let Some(unique) = &self.unique {
            hasher.update(b"UNIQUE:");
            for expr in unique {
                if let Some(values) = expr.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }
    }
}

impl Digest for DeleteStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"DELETE:");
        hasher.update(self.table_name.as_bytes());

        if let Some(filters) = &self.filters {
            hasher.update(b"WHERE:");
            let mut sorted_filters: Vec<_> = filters.iter().collect();
            sorted_filters.sort_by_key(|f| format!("{f:?}"));
            for filter in sorted_filters {
                hasher.update(b"FILTER:");
                if let Some(values) = filter.values() {
                    for val in values {
                        val.update_digest(hasher);
                    }
                }
            }
        }

        if let Some(limit) = &self.limit {
            hasher.update(b"LIMIT:");
            hasher.update(limit.to_le_bytes());
        }
    }
}

impl Digest for switchy_database::schema::CreateTableStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"CREATE_TABLE:");
        hasher.update(self.table_name.as_bytes());

        if self.if_not_exists {
            hasher.update(b"IFNOTEXISTS");
        }

        // Sort columns for deterministic order
        hasher.update(b"COLUMNS:");
        let mut sorted_columns: BTreeMap<String, _> = BTreeMap::new();
        for col in &self.columns {
            sorted_columns.insert(col.name.clone(), col);
        }
        for (name, column) in sorted_columns {
            hasher.update(b"COLUMN:");
            hasher.update(name.as_bytes());
            hasher.update(b"TYPE:");
            hasher.update(format!("{:?}", column.data_type).as_bytes());
            if !column.nullable {
                hasher.update(b"NOTNULL");
            }
            if column.auto_increment {
                hasher.update(b"AUTOINCREMENT");
            }
            if let Some(default) = &column.default {
                hasher.update(b"DEFAULT:");
                default.update_digest(hasher);
            }
        }

        if let Some(primary_key) = &self.primary_key {
            hasher.update(b"PRIMARYKEY:");
            hasher.update(primary_key.as_bytes());
        }

        hasher.update(b"FOREIGNKEYS:");
        let mut sorted_fks: Vec<_> = self.foreign_keys.iter().collect();
        sorted_fks.sort();
        for (col, ref_col) in sorted_fks {
            hasher.update(b"FK:");
            hasher.update(col.as_bytes());
            hasher.update(b"->");
            hasher.update(ref_col.as_bytes());
        }
    }
}

impl Digest for switchy_database::schema::DropTableStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"DROP_TABLE:");
        hasher.update(self.table_name.as_bytes());
        if self.if_exists {
            hasher.update(b"IFEXISTS");
        }
    }
}

impl Digest for switchy_database::schema::CreateIndexStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"CREATE_INDEX:");
        hasher.update(self.index_name.as_bytes());
        hasher.update(b"ON:");
        hasher.update(self.table_name.as_bytes());

        hasher.update(b"COLUMNS:");
        // Sort columns for deterministic order
        let mut sorted_columns: Vec<_> = self.columns.iter().collect();
        sorted_columns.sort();
        for col in sorted_columns {
            hasher.update(col.as_bytes());
            hasher.update(b",");
        }

        if self.unique {
            hasher.update(b"UNIQUE");
        }

        if self.if_not_exists {
            hasher.update(b"IFNOTEXISTS");
        }
    }
}

impl Digest for switchy_database::schema::DropIndexStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"DROP_INDEX:");
        hasher.update(self.index_name.as_bytes());
        hasher.update(b"ON:");
        hasher.update(self.table_name.as_bytes());
        if self.if_exists {
            hasher.update(b"IFEXISTS");
        }
    }
}

impl Digest for switchy_database::schema::AlterTableStatement<'_> {
    fn update_digest(&self, hasher: &mut Sha256) {
        hasher.update(b"ALTER_TABLE:");
        hasher.update(self.table_name.as_bytes());

        // Process operations with deterministic ordering
        hasher.update(b"OPERATIONS:");
        // Sort operations for deterministic order
        let mut sorted_operations: Vec<_> = self.operations.iter().collect();
        sorted_operations.sort_by_key(|op| format!("{op:?}"));
        for operation in sorted_operations {
            hasher.update(b"OPERATION:");
            hasher.update(format!("{operation:?}").as_bytes());
        }
    }
}
