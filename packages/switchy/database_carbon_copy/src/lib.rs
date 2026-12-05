#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Copy a database's tables, indexes and rows to another database.
//!
//! [`DatabaseCloner`] reads the source through `switchy_database`'s schema
//! introspection, creates the same tables on the destination with its
//! portable schema builders, and streams each table's rows across, so the
//! two databases can use different backends (for example `SQLite` to
//! `PostgreSQL`) as long as the column types and values carry over.
//!
//! ```rust,no_run
//! use switchy_database::Database;
//! use switchy_database_carbon_copy::{CopyError, DatabaseCloner};
//!
//! # async fn example(source: &dyn Database, destination: &dyn Database) -> Result<(), CopyError> {
//! let report = DatabaseCloner::new()
//!     .include_tables(["users", "posts", "comments", "audit_logs"])
//!     .exclude_columns("users", ["password_hash", "email"])
//!     .schema_only_tables(["audit_logs"])
//!     .copy(source, destination)
//!     .await?;
//! for table in &report.tables {
//!     println!("{}: {} rows", table.name, table.rows);
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # What is copied
//!
//! * Tables (not views), with their columns, types, nullability, defaults,
//!   auto-increment and primary keys
//! * Unique constraints and indexes, when every column they cover is copied
//! * Foreign keys, when both tables and every column they cover are copied;
//!   their `ON DELETE`/`ON UPDATE` actions are not carried over
//! * Rows, in one destination transaction, so a failed copy leaves no rows
//!   behind (tables already created stay)
//!
//! Tables are created and filled parents first, following their foreign
//! keys, and each table's rows are copied in primary key order. `SQLite`
//! destinations check foreign keys when the copy commits; other backends
//! check each row as it is written. Auto-increment counters (for example
//! `PostgreSQL` sequences) are not moved past the copied ids.

use std::collections::{BTreeMap, BTreeSet};

use futures::StreamExt as _;
use switchy_database::{
    Database, DatabaseError,
    query::SortDirection,
    schema::{Column, ColumnInfo, IndexInfo, TableInfo},
};
use thiserror::Error;

/// Errors from [`DatabaseCloner::copy`]
#[derive(Debug, Error)]
pub enum CopyError {
    /// A database operation on the source or destination failed
    #[error(transparent)]
    Database(#[from] DatabaseError),
    /// A table named in [`DatabaseCloner::include_tables`] doesn't exist in the source
    #[error("Table '{0}' does not exist in the source database")]
    UnknownTable(String),
    /// Column filters left a table with no columns to copy
    #[error("No columns of table '{0}' are left to copy")]
    NoColumns(String),
}

/// What [`DatabaseCloner::copy`] copied
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CopyReport {
    /// The copied tables, in the order they were created and filled
    pub tables: Vec<CopiedTable>,
}

/// One table [`DatabaseCloner::copy`] copied
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiedTable {
    /// Table name
    pub name: String,
    /// Whether the table was created on the destination
    pub created: bool,
    /// How many rows were copied
    pub rows: u64,
}

/// Copies a database's schema and rows to another database.
///
/// By default every table, column and row is copied, and the destination
/// must not already have the tables. Narrow it down with the builder
/// methods, then call [`copy`](Self::copy).
#[derive(Debug, Clone)]
pub struct DatabaseCloner {
    include_tables: Option<BTreeSet<String>>,
    exclude_tables: BTreeSet<String>,
    include_columns: BTreeMap<String, BTreeSet<String>>,
    exclude_columns: BTreeMap<String, BTreeSet<String>>,
    schema_only_tables: BTreeSet<String>,
    copy_schema: bool,
    copy_rows: bool,
}

impl Default for DatabaseCloner {
    fn default() -> Self {
        Self::new()
    }
}

impl DatabaseCloner {
    /// A cloner that copies every table, column and row.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            include_tables: None,
            exclude_tables: BTreeSet::new(),
            include_columns: BTreeMap::new(),
            exclude_columns: BTreeMap::new(),
            schema_only_tables: BTreeSet::new(),
            copy_schema: true,
            copy_rows: true,
        }
    }

    /// Copy only these tables (and none of the others).
    ///
    /// Calling it again adds to the list.
    #[must_use]
    pub fn include_tables(mut self, tables: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.include_tables
            .get_or_insert_with(BTreeSet::new)
            .extend(tables.into_iter().map(Into::into));
        self
    }

    /// Leave these tables out.
    #[must_use]
    pub fn exclude_tables(mut self, tables: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.exclude_tables
            .extend(tables.into_iter().map(Into::into));
        self
    }

    /// Copy only these columns of `table`, in both its schema and its rows.
    #[must_use]
    pub fn include_columns(
        mut self,
        table: impl Into<String>,
        columns: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.include_columns
            .entry(table.into())
            .or_default()
            .extend(columns.into_iter().map(Into::into));
        self
    }

    /// Leave these columns of `table` out of both its schema and its rows.
    ///
    /// A left-out column that is `NOT NULL` without a default can't be left
    /// out of the rows of a destination table that already has it.
    #[must_use]
    pub fn exclude_columns(
        mut self,
        table: impl Into<String>,
        columns: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.exclude_columns
            .entry(table.into())
            .or_default()
            .extend(columns.into_iter().map(Into::into));
        self
    }

    /// Create these tables but don't copy their rows.
    #[must_use]
    pub fn schema_only_tables(
        mut self,
        tables: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.schema_only_tables
            .extend(tables.into_iter().map(Into::into));
        self
    }

    /// Create the tables but copy no rows at all.
    #[must_use]
    pub const fn schema_only(mut self) -> Self {
        self.copy_rows = false;
        self
    }

    /// Copy rows into tables the destination already has, without creating
    /// any.
    #[must_use]
    pub const fn data_only(mut self) -> Self {
        self.copy_schema = false;
        self
    }

    /// Copies the selected tables from `source` to `destination`.
    ///
    /// `source` and `destination` must be different databases. Rows are
    /// streamed out of `source` and written to `destination` in one
    /// transaction.
    ///
    /// # Errors
    ///
    /// * [`CopyError::UnknownTable`] if an included table doesn't exist in `source`
    /// * [`CopyError::NoColumns`] if the column filters leave a table empty
    /// * [`CopyError::Database`] if reading `source` fails, if a table already
    ///   exists in `destination` (unless [`data_only`](Self::data_only)), or if
    ///   `destination` rejects a table, index or row (for example a value its
    ///   column type can't hold)
    pub async fn copy(
        &self,
        source: &dyn Database,
        destination: &dyn Database,
    ) -> Result<CopyReport, CopyError> {
        let tables = self.read_tables(source).await?;
        let order = creation_order(&tables);

        if self.copy_schema {
            for name in &order {
                create_table(destination, &tables[name], &tables).await?;
            }
        }

        let mut report = CopyReport::default();
        let mut rows = BTreeMap::new();
        if self.copy_rows {
            let transaction = destination.begin_transaction().await?;
            match copy_rows(source, &*transaction, &order, &tables).await {
                Ok(copied) => {
                    transaction.commit().await?;
                    rows = copied;
                }
                Err(error) => {
                    if let Err(rollback) = transaction.rollback().await {
                        log::warn!("Failed to roll back the copied rows: {rollback}");
                    }
                    return Err(error);
                }
            }
        }

        for name in order {
            report.tables.push(CopiedTable {
                rows: rows.get(&name).copied().unwrap_or(0),
                created: self.copy_schema,
                name,
            });
        }
        Ok(report)
    }

    /// Reads the selected tables' schemas, narrowed to their copied columns.
    async fn read_tables(
        &self,
        source: &dyn Database,
    ) -> Result<BTreeMap<String, Table>, CopyError> {
        let existing = source.list_tables().await?;
        if let Some(included) = &self.include_tables
            && let Some(missing) = included.iter().find(|name| !existing.contains(name))
        {
            return Err(CopyError::UnknownTable(missing.clone()));
        }

        let mut tables = BTreeMap::new();
        for name in existing {
            if !self.is_table_selected(&name) {
                continue;
            }
            let info = source
                .get_table_info(&name)
                .await?
                .ok_or_else(|| CopyError::UnknownTable(name.clone()))?;
            let mut columns = info
                .columns
                .values()
                .filter(|column| self.is_column_selected(&name, &column.name))
                .cloned()
                .collect::<Vec<_>>();
            if columns.is_empty() {
                return Err(CopyError::NoColumns(name));
            }
            columns.sort_by_key(|column| column.ordinal_position);
            let copy_rows = !self.schema_only_tables.contains(&name);
            tables.insert(
                name,
                Table {
                    info,
                    columns,
                    copy_rows,
                },
            );
        }
        Ok(tables)
    }

    fn is_table_selected(&self, table: &str) -> bool {
        self.include_tables
            .as_ref()
            .is_none_or(|included| included.contains(table))
            && !self.exclude_tables.contains(table)
    }

    fn is_column_selected(&self, table: &str, column: &str) -> bool {
        self.include_columns
            .get(table)
            .is_none_or(|included| included.contains(column))
            && self
                .exclude_columns
                .get(table)
                .is_none_or(|excluded| !excluded.contains(column))
    }
}

/// Streams each table's rows from `source` into `destination`, returning
/// how many rows each table got.
async fn copy_rows(
    source: &dyn Database,
    destination: &dyn Database,
    order: &[String],
    tables: &BTreeMap<String, Table>,
) -> Result<BTreeMap<String, u64>, CopyError> {
    // Rows of a table that references itself may come out of the source
    // before the rows they reference.
    match destination.sqlite_defer_foreign_keys(true).await {
        Ok(()) | Err(DatabaseError::UnsupportedOperation(_)) => {}
        Err(error) => return Err(error.into()),
    }

    let mut counts = BTreeMap::new();
    for name in order {
        let table = &tables[name];
        if !table.copy_rows {
            continue;
        }
        let columns = table.column_names();
        // In key order, so rows usually come after the rows of the same table
        // they reference, and the copy is the same every time.
        let query = table
            .primary_key()
            .into_iter()
            .flatten()
            .fold(source.select(name).columns(&columns), |query, column| {
                query.sort(column, SortDirection::Asc)
            });
        let mut rows = query.execute_stream(source);
        let mut count = 0_u64;
        while let Some(row) = rows.next().await {
            let row = row?;
            let mut insert = destination.insert(name);
            for (column, value) in row.columns {
                let Some(column) = columns.iter().find(|x| **x == column) else {
                    continue;
                };
                insert = insert.value(column, value);
            }
            insert.execute(destination).await?;
            count += 1;
        }
        log::debug!("Copied {count} rows of '{name}'");
        counts.insert(name.clone(), count);
    }
    Ok(counts)
}

/// A source table and the columns of it being copied, in table order
#[derive(Debug)]
struct Table {
    info: TableInfo,
    columns: Vec<ColumnInfo>,
    copy_rows: bool,
}

impl Table {
    fn column_names(&self) -> Vec<&str> {
        self.columns.iter().map(|x| x.name.as_str()).collect()
    }

    fn has_columns<'a>(&self, columns: impl IntoIterator<Item = &'a String>) -> bool {
        columns
            .into_iter()
            .all(|column| self.columns.iter().any(|x| &x.name == column))
    }

    /// The primary key's columns, in key order, if all of them are copied.
    fn primary_key(&self) -> Option<Vec<String>> {
        let key = self
            .info
            .indexes
            .values()
            .find(|index| index.is_primary)
            .map(|index| index.columns.clone())
            .filter(|columns| !columns.is_empty())
            .unwrap_or_else(|| {
                let mut columns = self
                    .info
                    .columns
                    .values()
                    .filter(|column| column.is_primary_key)
                    .collect::<Vec<_>>();
                columns.sort_by_key(|column| column.ordinal_position);
                columns.into_iter().map(|x| x.name.clone()).collect()
            });
        (!key.is_empty() && self.has_columns(&key)).then_some(key)
    }

    /// Indexes (other than the primary key) whose columns are all copied.
    fn indexes(&self) -> impl Iterator<Item = &IndexInfo> {
        self.info
            .indexes
            .values()
            .filter(|index| !index.is_primary && self.has_columns(&index.columns))
    }
}

/// `SQLite` names the indexes behind `UNIQUE` constraints itself, and doesn't
/// let anyone else use those names.
fn is_constraint_index(index: &IndexInfo) -> bool {
    index.unique && index.name.starts_with("sqlite_autoindex_")
}

/// Orders tables so each comes after the tables its foreign keys reference.
///
/// Tables in a reference cycle keep name order.
fn creation_order(tables: &BTreeMap<String, Table>) -> Vec<String> {
    let mut order = Vec::with_capacity(tables.len());
    let mut placed = BTreeSet::new();
    while order.len() < tables.len() {
        let ready = tables
            .iter()
            .filter(|(name, _)| !placed.contains(*name))
            .filter(|(name, table)| {
                table.info.foreign_keys.values().all(|key| {
                    key.referenced_table == **name
                        || placed.contains(&key.referenced_table)
                        || !tables.contains_key(&key.referenced_table)
                })
            })
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        if ready.is_empty() {
            // A cycle: place the rest as they are.
            order.extend(
                tables
                    .keys()
                    .filter(|name| !placed.contains(*name))
                    .cloned(),
            );
            break;
        }
        placed.extend(ready.iter().cloned());
        order.extend(ready);
    }
    order
}

/// Creates `table` and its indexes on `destination`.
async fn create_table(
    destination: &dyn Database,
    table: &Table,
    tables: &BTreeMap<String, Table>,
) -> Result<(), CopyError> {
    let name = table.info.name.as_str();
    let mut statement = destination.create_table(name).columns(
        table
            .columns
            .iter()
            .map(|column| Column {
                name: column.name.clone(),
                nullable: column.nullable,
                auto_increment: column.auto_increment,
                data_type: column.data_type.clone(),
                default: column.default_value.clone(),
            })
            .collect(),
    );

    let primary_key = table.primary_key();
    statement = match primary_key.as_deref() {
        Some([column]) => statement.primary_key(column),
        Some(columns) => statement.primary_key_columns(columns.iter().cloned()),
        None => statement,
    };

    for index in table.indexes().filter(|index| is_constraint_index(index)) {
        statement = statement.unique_columns(index.columns.iter().cloned());
    }

    for key in table.info.foreign_keys.values() {
        let Some(referenced) = tables.get(&key.referenced_table) else {
            log::debug!(
                "Leaving out foreign key '{}' of '{name}': '{}' isn't copied",
                key.name,
                key.referenced_table
            );
            continue;
        };
        if !table.has_columns(&key.columns) || !referenced.has_columns(&key.referenced_columns) {
            log::debug!(
                "Leaving out foreign key '{}' of '{name}': some of its columns aren't copied",
                key.name
            );
            continue;
        }
        statement = if key.columns.len() == 1 {
            statement.foreign_key_column(
                key.column.clone(),
                key.referenced_table.clone(),
                key.referenced_column.clone(),
            )
        } else {
            statement.composite_foreign_key(
                key.columns.iter().cloned(),
                key.referenced_table.clone(),
                key.referenced_columns.iter().cloned(),
            )
        };
    }

    statement.execute(destination).await?;

    for index in table.indexes().filter(|index| !is_constraint_index(index)) {
        destination
            .create_index(&index.name)
            .table(name)
            .columns(index.columns.iter().map(String::as_str).collect())
            .unique(index.unique)
            .execute(destination)
            .await?;
    }

    Ok(())
}
