//! Database schema management and introspection types
//!
//! This module provides types and functionality for both creating and inspecting database schemas.
//! It includes both schema construction (creating tables, indexes) and schema introspection
//! (discovering existing database structure).
//!
//! # Schema Creation
//!
//! Use the builder patterns to create database schema elements:
//!
//! ```rust,no_run
//! use switchy_database::schema::{create_table, Column, DataType};
//! use switchy_database::{Database, DatabaseValue};
//!
//! # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
//! // Create a users table
//! create_table("users")
//!     .column(Column {
//!         name: "id".to_string(),
//!         nullable: false,
//!         auto_increment: true,
//!         data_type: DataType::BigInt,
//!         default: None,
//!     })
//!     .column(Column {
//!         name: "email".to_string(),
//!         nullable: false,
//!         auto_increment: false,
//!         data_type: DataType::VarChar(255),
//!         default: None,
//!     })
//!     .column(Column {
//!         name: "created_at".to_string(),
//!         nullable: false,
//!         auto_increment: false,
//!         data_type: DataType::DateTime,
//!         default: Some(DatabaseValue::Now),
//!     })
//!     .primary_key("id")
//!     .execute(db)
//!     .await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Schema Introspection
//!
//! Discover existing database structure using the introspection types:
//!
//! ```rust,no_run
//! use switchy_database::Database;
//!
//! # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
//! // Check if table exists before creating
//! if !db.table_exists("users").await? {
//!     // Create table (see creation example above)
//! }
//!
//! // Get complete table information
//! if let Some(table_info) = db.get_table_info("users").await? {
//!     println!("Table: {}", table_info.name);
//!
//!     // Inspect columns
//!     for (col_name, col_info) in &table_info.columns {
//!         println!("  Column: {} {:?} {}",
//!             col_name,
//!             col_info.data_type,
//!             if col_info.nullable { "NULL" } else { "NOT NULL" }
//!         );
//!
//!         if col_info.is_primary_key {
//!             println!("    (Primary Key)");
//!         }
//!
//!         if let Some(default) = &col_info.default_value {
//!             println!("    Default: {:?}", default);
//!         }
//!     }
//!
//!     // Inspect indexes
//!     for (idx_name, idx_info) in &table_info.indexes {
//!         println!("  Index: {} on {:?} {}",
//!             idx_name,
//!             idx_info.columns,
//!             if idx_info.unique { "(UNIQUE)" } else { "" }
//!         );
//!     }
//!
//!     // Inspect foreign keys
//!     for (fk_name, fk_info) in &table_info.foreign_keys {
//!         println!("  FK: {}.{} -> {}.{}",
//!             table_info.name, fk_info.column,
//!             fk_info.referenced_table, fk_info.referenced_column
//!         );
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! # Migration-Safe Schema Operations
//!
//! Combine introspection with schema creation for safe migrations:
//!
//! ```rust,no_run
//! use switchy_database::schema::{create_table, Column, DataType};
//! use switchy_database::{Database, DatabaseValue};
//!
//! # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
//! // Safe migration: add column if it doesn't exist
//! if db.table_exists("users").await? {
//!     if !db.column_exists("users", "last_login").await? {
//!         // In real code, you'd use ALTER TABLE here
//!         // This example shows the introspection pattern
//!         println!("Need to add last_login column");
//!     }
//! } else {
//!     // Table doesn't exist - create it
//!     create_table("users")
//!         .column(Column {
//!             name: "id".to_string(),
//!             nullable: false,
//!             auto_increment: true,
//!             data_type: DataType::BigInt,
//!             default: None,
//!         })
//!         .column(Column {
//!             name: "last_login".to_string(),
//!             nullable: true,
//!             auto_increment: false,
//!             data_type: DataType::DateTime,
//!             default: None,
//!         })
//!         .primary_key("id")
//!         .execute(db)
//!         .await?;
//! }
//!
//! // Validate schema matches expectations
//! let columns = db.get_table_columns("users").await?;
//! let id_column = columns.iter().find(|c| c.name == "id")
//!     .expect("users table should have id column");
//!
//! assert!(id_column.is_primary_key, "id should be primary key");
//! assert!(!id_column.nullable, "id should be NOT NULL");
//! # Ok(())
//! # }
//! ```
//!
//! # Working with Different Data Types
//!
//! The [`DataType`](crate::schema::DataType) enum provides a common representation across database backends:
//!
//! ```rust,no_run
//! use switchy_database::schema::{DataType, Column};
//! use switchy_database::DatabaseValue;
//!
//! // Text types
//! let short_string = Column {
//!     name: "code".to_string(),
//!     data_type: DataType::VarChar(10), // Fixed-width string
//!     nullable: false,
//!     auto_increment: false,
//!     default: None,
//! };
//!
//! let long_text = Column {
//!     name: "description".to_string(),
//!     data_type: DataType::Text, // Variable-length text
//!     nullable: true,
//!     auto_increment: false,
//!     default: Some(DatabaseValue::String("".to_string())),
//! };
//!
//! // Numeric types
//! let counter = Column {
//!     name: "count".to_string(),
//!     data_type: DataType::Int, // 32-bit integer
//!     nullable: false,
//!     auto_increment: false,
//!     default: Some(DatabaseValue::Int64(0)),
//! };
//!
//! let big_id = Column {
//!     name: "big_id".to_string(),
//!     data_type: DataType::BigInt, // 64-bit integer
//!     nullable: false,
//!     auto_increment: true,
//!     default: None,
//! };
//!
//! let price = Column {
//!     name: "price".to_string(),
//!     data_type: DataType::Decimal(10, 2), // DECIMAL(10,2) for currency
//!     nullable: false,
//!     auto_increment: false,
//!     default: Some(DatabaseValue::Real64(0.0)),
//! };
//!
//! // Boolean and date types
//! let active = Column {
//!     name: "active".to_string(),
//!     data_type: DataType::Bool,
//!     nullable: false,
//!     auto_increment: false,
//!     default: Some(DatabaseValue::Bool(true)),
//! };
//!
//! let created_at = Column {
//!     name: "created_at".to_string(),
//!     data_type: DataType::DateTime,
//!     nullable: false,
//!     auto_increment: false,
//!     default: Some(DatabaseValue::Now), // Use current timestamp
//! };
//! ```

mod expression;
pub mod foreign_keys_sql;
mod trigger;
pub mod write_guard;

pub mod objects;

pub use expression::{SchemaComparison, SchemaExpression};
pub use objects::{
    RoleInfo, SequenceInfo, TriggerInfo, UserTypeInfo, UserTypeKind, roles_from_rows, roles_sql,
    sequences_from_rows, sequences_sql, triggers_from_rows, triggers_sql, user_types_from_rows,
    user_types_sql,
};
pub use trigger::{CreateTriggerStatement, TriggerAction, TriggerEvent, create_trigger};

use std::collections::BTreeMap;

use crate::{Database, DatabaseError, DatabaseValue};

/// Represents common database column data types
///
/// This enum provides a unified representation of column types across different
/// database backends (`SQLite`, `PostgreSQL`, `MySQL`). Each variant maps to appropriate
/// native types for each backend.
///
/// ## Cross-Database Type Mapping
///
/// | `DataType` | `SQLite` | `PostgreSQL` | `MySQL` |
/// |------------|---------|------------|-------|
/// | `Text` | `TEXT` | `TEXT` | `TEXT` |
/// | `VarChar(n)` | `VARCHAR(n)` | `VARCHAR(n)` | `VARCHAR(n)` |
/// | `Int` | `INTEGER` | `INTEGER` | `INT` |
/// | `BigInt` | `INTEGER` | `BIGINT` | `BIGINT` |
/// | `Real` | `REAL` | `REAL` | `FLOAT` |
/// | `Double` | `REAL` | `DOUBLE PRECISION` | `DOUBLE` |
/// | `Bool` | `INTEGER` (0/1) | `BOOLEAN` | `BOOLEAN` |
/// | `DateTime` | `TEXT` (ISO8601) | `TIMESTAMP` | `DATETIME` |
/// | `Uuid` | `TEXT` | `UUID` | `CHAR(36)` |
/// | `Json` | `TEXT` | `JSON` | `JSON` |
///
/// ## Examples
///
/// ```rust
/// use switchy_database::schema::{DataType, Column};
/// use switchy_database::DatabaseValue;
///
/// // Text types
/// let short_code = Column {
///     name: "code".to_string(),
///     data_type: DataType::VarChar(10),
///     nullable: false,
///     auto_increment: false,
///     default: None,
/// };
///
/// let description = Column {
///     name: "description".to_string(),
///     data_type: DataType::Text,
///     nullable: true,
///     auto_increment: false,
///     default: None,
/// };
///
/// // Numeric types
/// let id = Column {
///     name: "id".to_string(),
///     data_type: DataType::BigInt,
///     nullable: false,
///     auto_increment: true,
///     default: None,
/// };
///
/// let price = Column {
///     name: "price".to_string(),
///     data_type: DataType::Decimal(10, 2),
///     nullable: false,
///     auto_increment: false,
///     default: Some(DatabaseValue::Real64(0.0)),
/// };
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DataType {
    // Text types
    /// Variable-length text without size limit
    Text,
    /// Variable-length string with maximum length
    VarChar(u16),
    /// Fixed-length string with padding
    Char(u16),

    // Integer types
    /// 8-bit signed integer (-128 to 127)
    TinyInt,
    /// 16-bit signed integer (-32,768 to 32,767)
    SmallInt,
    /// 32-bit signed integer (-2,147,483,648 to 2,147,483,647)
    Int,
    /// 64-bit signed integer
    BigInt,
    /// Auto-incrementing integer (`PostgreSQL` `SERIAL`)
    Serial,
    /// Auto-incrementing 64-bit integer (`PostgreSQL` `BIGSERIAL`)
    BigSerial,

    // Unsigned integer types
    //
    // Backends with native unsigned integers (`MySQL`, `DuckDB`, `ClickHouse`) use
    // them. The others store the value in the next wider signed type so the
    // whole unsigned range fits (`TINYINT UNSIGNED` -> `SMALLINT`, and so on).
    /// 8-bit unsigned integer (0 to 255)
    TinyIntUnsigned,
    /// 16-bit unsigned integer (0 to 65,535)
    SmallIntUnsigned,
    /// 32-bit unsigned integer (0 to 4,294,967,295)
    IntUnsigned,
    /// 64-bit unsigned integer (0 to 18,446,744,073,709,551,615)
    ///
    /// The full range is only available on backends with a native unsigned
    /// 64-bit type (`MySQL`, `DuckDB`, `ClickHouse`) or a wide decimal type (SQL
    /// Server, Oracle). `PostgreSQL` and the `SQLite` family store it as a
    /// signed 64-bit integer, so values above `i64::MAX` are rejected when
    /// bound instead of being silently truncated.
    BigIntUnsigned,

    // Floating point types
    /// Single-precision floating point (32-bit)
    Real,
    /// Double-precision floating point (64-bit)
    Double,
    /// Fixed-precision decimal with precision and scale
    Decimal(u8, u8),
    /// Monetary type for currency values
    Money,

    // Boolean type
    /// Boolean true/false value
    Bool,

    // Date/Time types
    /// Date without time component
    Date,
    /// Time without date component
    Time,
    /// Date and time combined
    DateTime,
    /// Timestamp (may have different timezone behavior than `DateTime`)
    Timestamp,

    // Binary types
    Blob,                // Binary data
    Binary(Option<u32>), // Binary with optional length

    // JSON types
    Json,  // JSON column type
    Jsonb, // PostgreSQL binary JSON

    // Specialized types
    Uuid, // UUID type
    Xml,  // XML type
    /// Array of the given element type, holding [`crate::DatabaseArray`]
    /// values: a native array on `PostgreSQL` (`INTEGER[]`, `TEXT[]`, ...),
    /// JSON text on every other backend (`MySQL` uses its `JSON` type)
    Array(Box<Self>),
    Inet,    // IP address
    MacAddr, // MAC address

    // Fallback for database-specific types
    Custom(String), // For types we don't explicitly handle
}

/// Represents a database column definition
///
/// This struct defines all properties of a database column including its name,
/// data type, constraints, and default value. Used when creating tables via
/// [`CreateTableStatement`].
///
/// ## Fields
///
/// * `name` - Column name (must be valid SQL identifier)
/// * `nullable` - Whether column allows NULL values
/// * `auto_increment` - Whether column auto-increments (typically for primary keys)
/// * `data_type` - Column data type from [`DataType`] enum
/// * `default` - Optional default value for the column
///
/// ## Examples
///
/// ```rust
/// use switchy_database::schema::{Column, DataType};
/// use switchy_database::DatabaseValue;
///
/// // Auto-incrementing ID column
/// let id_column = Column {
///     name: "id".to_string(),
///     nullable: false,
///     auto_increment: true,
///     data_type: DataType::BigInt,
///     default: None,
/// };
///
/// // Nullable email column with VARCHAR type
/// let email_column = Column {
///     name: "email".to_string(),
///     nullable: true,
///     auto_increment: false,
///     data_type: DataType::VarChar(255),
///     default: None,
/// };
///
/// // Timestamp column with NOW() default
/// let created_column = Column {
///     name: "created_at".to_string(),
///     nullable: false,
///     auto_increment: false,
///     data_type: DataType::DateTime,
///     default: Some(DatabaseValue::Now),
/// };
/// ```
#[derive(Debug, Clone)]
pub struct Column {
    pub name: String,
    pub nullable: bool,
    pub auto_increment: bool,
    pub data_type: DataType,
    pub default: Option<DatabaseValue>,
}

/// Builder for CREATE TABLE SQL statements
///
/// Provides a fluent API for constructing table creation statements with columns,
/// primary keys, and foreign key constraints. Use [`create_table`] to construct.
///
/// ## Examples
///
/// ```rust,no_run
/// use switchy_database::schema::{create_table, Column, DataType};
/// use switchy_database::{Database, DatabaseValue};
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// create_table("users")
///     .column(Column {
///         name: "id".to_string(),
///         nullable: false,
///         auto_increment: true,
///         data_type: DataType::BigInt,
///         default: None,
///     })
///     .column(Column {
///         name: "username".to_string(),
///         nullable: false,
///         auto_increment: false,
///         data_type: DataType::VarChar(50),
///         default: None,
///     })
///     .primary_key("id")
///     .execute(db)
///     .await?;
/// # Ok(())
/// # }
/// ```
pub struct CreateTableStatement<'a> {
    pub table_name: &'a str,
    pub if_not_exists: bool,
    pub columns: Vec<Column>,
    pub primary_key: Option<&'a str>,
    pub foreign_keys: Vec<(&'a str, &'a str)>,
    /// Structured table constraints.
    pub constraints: Vec<TableConstraint>,
}

/// Portable table constraints with no SQL-fragment inputs.
#[derive(Debug, Clone)]
pub enum TableConstraint {
    /// A typed persistent CHECK predicate.
    Check(SchemaExpression),
    /// Require a column to equal an integer (NULL retains SQL CHECK semantics).
    IntegerEquals { column: String, value: i64 },
    /// Require a combination of columns to be unique.
    Unique(Vec<String>),
    /// Require an ordered combination of columns to be the primary key.
    PrimaryKey(Vec<String>),
    /// A composite reference preserving column order.
    CompositeForeignKey {
        columns: Vec<String>,
        table: String,
        referenced_columns: Vec<String>,
    },
    /// Reference exact columns in another table.
    ForeignKey {
        column: String,
        table: String,
        referenced_column: String,
    },
}

impl TableConstraint {
    #[cfg(any(
        feature = "sqlite-rusqlite",
        feature = "sqlite-sqlx",
        feature = "postgres-sqlx",
        feature = "postgres-raw",
        feature = "mysql-sqlx",
        feature = "turso",
        feature = "libsql",
        feature = "mssql",
        feature = "oracle",
        feature = "duckdb"
    ))]
    pub(crate) fn render(&self, quote: char) -> Result<String, DatabaseError> {
        let identifier = |name: &str| {
            format!(
                "{quote}{}{quote}",
                name.replace(quote, &format!("{quote}{quote}"))
            )
        };
        Ok(match self {
            Self::CompositeForeignKey {
                columns,
                table,
                referenced_columns,
            } => {
                if columns.is_empty() || columns.len() != referenced_columns.len() {
                    return Err(DatabaseError::InvalidSchema(
                        "Composite foreign key column count mismatch".into(),
                    ));
                }
                format!(
                    "FOREIGN KEY ({}) REFERENCES {} ({})",
                    columns
                        .iter()
                        .map(|name| identifier(name))
                        .collect::<Vec<_>>()
                        .join(", "),
                    identifier(table),
                    referenced_columns
                        .iter()
                        .map(|name| identifier(name))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
            Self::Check(predicate) => format!("CHECK ({})", predicate.render(quote)?),
            Self::ForeignKey {
                column,
                table,
                referenced_column,
            } => format!(
                "FOREIGN KEY ({}) REFERENCES {} ({})",
                identifier(column),
                identifier(table),
                identifier(referenced_column)
            ),
            Self::IntegerEquals { column, value } => {
                format!("CHECK ({} = {value})", identifier(column))
            }
            Self::PrimaryKey(columns) => format!(
                "PRIMARY KEY ({})",
                columns
                    .iter()
                    .map(|name| identifier(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            Self::Unique(columns) => format!(
                "UNIQUE ({})",
                columns
                    .iter()
                    .map(|name| identifier(name))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })
    }
}

/// Creates a new CREATE TABLE statement builder
///
/// # Examples
///
/// ```rust,no_run
/// use switchy_database::schema::{create_table, Column, DataType};
/// use switchy_database::Database;
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// let stmt = create_table("users")
///     .if_not_exists(true)
///     .column(Column {
///         name: "id".to_string(),
///         nullable: false,
///         auto_increment: true,
///         data_type: DataType::BigInt,
///         default: None,
///     });
/// # Ok(())
/// # }
/// ```
#[must_use]
pub const fn create_table(table_name: &str) -> CreateTableStatement<'_> {
    CreateTableStatement {
        table_name,
        if_not_exists: false,
        columns: vec![],
        primary_key: None,
        foreign_keys: vec![],
        constraints: vec![],
    }
}

impl<'a> CreateTableStatement<'a> {
    /// Reference an ordered set of columns in another exact table.
    #[must_use]
    pub fn composite_foreign_key(
        mut self,
        columns: impl IntoIterator<Item = impl Into<String>>,
        table: impl Into<String>,
        referenced_columns: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.constraints.push(TableConstraint::CompositeForeignKey {
            columns: columns.into_iter().map(Into::into).collect(),
            table: table.into(),
            referenced_columns: referenced_columns.into_iter().map(Into::into).collect(),
        });
        self
    }
    /// Require a typed persistent CHECK predicate.
    #[must_use]
    pub fn check(mut self, predicate: SchemaExpression) -> Self {
        self.constraints.push(TableConstraint::Check(predicate));
        self
    }
    /// Require a column to equal an integer; combine with NOT NULL to reject NULL.
    #[must_use]
    pub fn check_integer_equals(mut self, column: impl Into<String>, value: i64) -> Self {
        self.constraints.push(TableConstraint::IntegerEquals {
            column: column.into(),
            value,
        });
        self
    }

    /// Add a composite UNIQUE constraint. Column names are quoted as exact identifiers.
    #[must_use]
    pub fn unique_columns(mut self, columns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.constraints.push(TableConstraint::Unique(
            columns.into_iter().map(Into::into).collect(),
        ));
        self
    }

    /// Add a foreign key referencing an exact column in an exact table.
    #[must_use]
    pub fn foreign_key_column(
        mut self,
        column: impl Into<String>,
        table: impl Into<String>,
        referenced_column: impl Into<String>,
    ) -> Self {
        self.constraints.push(TableConstraint::ForeignKey {
            column: column.into(),
            table: table.into(),
            referenced_column: referenced_column.into(),
        });
        self
    }

    /// Sets an ordered composite primary key using exact column identifiers.
    #[must_use]
    pub fn primary_key_columns(
        mut self,
        columns: impl IntoIterator<Item = impl Into<String>>,
    ) -> Self {
        self.constraints.push(TableConstraint::PrimaryKey(
            columns.into_iter().map(Into::into).collect(),
        ));
        self
    }

    /// Sets the IF NOT EXISTS clause for the CREATE TABLE statement
    #[must_use]
    pub const fn if_not_exists(mut self, if_not_exists: bool) -> Self {
        self.if_not_exists = if_not_exists;
        self
    }

    /// Adds a single column to the table definition
    #[must_use]
    pub fn column(mut self, column: Column) -> Self {
        self.columns.push(column);
        self
    }

    /// Adds multiple columns to the table definition
    #[must_use]
    pub fn columns(mut self, columns: Vec<Column>) -> Self {
        self.columns.extend(columns);
        self
    }

    /// Sets the primary key column for the table.
    ///
    /// Without `raw-sql`, this is one exact column identifier, not a comma-
    /// separated list or SQL expression.
    #[must_use]
    pub const fn primary_key(mut self, primary_key: &'a str) -> Self {
        self.primary_key = Some(primary_key);
        self
    }

    /// Adds a foreign key referencing the target table's primary key.
    ///
    /// Without `raw-sql`, both strings are exact identifiers: `(local_column,
    /// referenced_table)`. Dots and parentheses are literal name characters,
    /// not qualification or a referenced-column clause. With `raw-sql`, the
    /// legacy backend SQL-fragment interpretation is retained.
    #[must_use]
    pub fn foreign_key(mut self, foreign_key: (&'a str, &'a str)) -> Self {
        self.foreign_keys.push(foreign_key);
        self
    }

    /// Sets all foreign key constraints using the semantics of [`Self::foreign_key`].
    #[must_use]
    pub fn foreign_keys(mut self, foreign_keys: Vec<(&'a str, &'a str)>) -> Self {
        self.foreign_keys = foreign_keys;
        self
    }

    /// # Errors
    ///
    /// Will return `Err` if the `exec_create_table` execution failed.
    pub async fn execute(self, db: &dyn Database) -> Result<(), DatabaseError> {
        db.exec_create_table(&self).await
    }
}

/// Specifies the behavior when dropping database objects that have dependencies.
///
/// # Examples
///
/// ```rust
/// use switchy_database::schema::{drop_table, DropBehavior};
///
/// // Explicitly fail if dependencies exist
/// let stmt = drop_table("users").restrict();
///
/// // Drop all dependent objects recursively
/// let stmt = drop_table("users").cascade();
///
/// // Use database default behavior
/// let stmt = drop_table("users"); // Default behavior
/// ```
#[cfg(feature = "cascade")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropBehavior {
    /// Use the database backend's default behavior.
    /// - `PostgreSQL`: RESTRICT (fails on dependencies)
    /// - `MySQL`: Varies (depends on `foreign_key_checks` setting)
    /// - `SQLite`: Allows drop (unless `PRAGMA foreign_keys=ON`)
    Default,

    /// Drop all dependent objects recursively.
    /// All backends use manual dependency discovery for consistent behavior.
    Cascade,

    /// Fail if any dependencies exist.
    /// - `PostgreSQL`: Uses native RESTRICT for performance
    /// - `MySQL`/`SQLite`: Uses manual dependency checking
    Restrict,
}

/// Builder for DROP TABLE SQL statements
///
/// Provides a fluent API for dropping database tables with optional IF EXISTS and
/// CASCADE/RESTRICT behaviors. Use [`drop_table`] to construct.
///
/// ## Examples
///
/// ```rust,no_run
/// use switchy_database::schema::drop_table;
/// use switchy_database::Database;
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// // Drop a table, failing if it doesn't exist
/// drop_table("old_users")
///     .execute(db)
///     .await?;
///
/// // Drop with IF EXISTS to avoid errors
/// drop_table("maybe_exists")
///     .if_exists(true)
///     .execute(db)
///     .await?;
/// # Ok(())
/// # }
/// ```
///
/// ## CASCADE/RESTRICT Behavior
///
/// When the `cascade` feature is enabled:
///
/// ```rust,ignore
/// // Fail if table has dependencies
/// drop_table("users").restrict().execute(db).await?;
///
/// // Drop all dependent objects recursively
/// drop_table("users").cascade().execute(db).await?;
/// ```
pub struct DropTableStatement<'a> {
    pub table_name: &'a str,
    pub if_exists: bool,
    #[cfg(feature = "cascade")]
    pub behavior: DropBehavior,
}

/// Creates a new DROP TABLE statement builder
///
/// # Examples
///
/// ```rust
/// use switchy_database::schema::drop_table;
///
/// let stmt = drop_table("old_table")
///     .if_exists(true);
/// ```
#[must_use]
#[allow(clippy::missing_const_for_fn)] // Cannot be const due to conditional compilation
pub fn drop_table(table_name: &str) -> DropTableStatement<'_> {
    DropTableStatement {
        table_name,
        if_exists: false,
        #[cfg(feature = "cascade")]
        behavior: DropBehavior::Default,
    }
}

impl DropTableStatement<'_> {
    /// Sets the IF EXISTS clause for the DROP TABLE statement
    #[must_use]
    pub const fn if_exists(mut self, if_exists: bool) -> Self {
        self.if_exists = if_exists;
        self
    }

    /// Sets CASCADE behavior to drop all dependent objects recursively
    #[cfg(feature = "cascade")]
    #[must_use]
    pub const fn cascade(mut self) -> Self {
        self.behavior = DropBehavior::Cascade;
        self
    }

    /// Sets RESTRICT behavior to fail if any dependencies exist
    #[cfg(feature = "cascade")]
    #[must_use]
    pub const fn restrict(mut self) -> Self {
        self.behavior = DropBehavior::Restrict;
        self
    }

    /// # Errors
    ///
    /// Will return `Err` if the `exec_drop_table` execution failed.
    pub async fn execute(self, db: &dyn Database) -> Result<(), DatabaseError> {
        // Simple delegation to database-specific implementations
        db.exec_drop_table(&self).await
    }
}

/// Builder for CREATE INDEX SQL statements
///
/// Provides a fluent API for creating database indexes with optional uniqueness
/// constraints. Use [`create_index`] to construct.
///
/// ## Examples
///
/// ```rust,no_run
/// use switchy_database::schema::create_index;
/// use switchy_database::Database;
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// // Create a simple index
/// create_index("idx_email")
///     .table("users")
///     .column("email")
///     .execute(db)
///     .await?;
///
/// // Create a unique index on multiple columns
/// create_index("idx_username_email")
///     .table("users")
///     .columns(vec!["username", "email"])
///     .unique(true)
///     .execute(db)
///     .await?;
/// # Ok(())
/// # }
/// ```
pub struct CreateIndexStatement<'a> {
    /// Ordered key components; empty retains legacy column order.
    pub ordered_columns: Vec<(&'a str, crate::query::SortDirection)>,
    pub index_name: &'a str,
    /// Optional typed partial-index predicate.
    pub predicate: Option<SchemaExpression>,
    pub table_name: &'a str,
    pub columns: Vec<&'a str>,
    pub unique: bool,
    pub if_not_exists: bool,
}

/// Creates a new CREATE INDEX statement builder
///
/// # Examples
///
/// ```rust
/// use switchy_database::schema::create_index;
///
/// let stmt = create_index("idx_user_email")
///     .table("users")
///     .column("email")
///     .unique(true);
/// ```
#[must_use]
pub const fn create_index(index_name: &str) -> CreateIndexStatement<'_> {
    CreateIndexStatement {
        ordered_columns: Vec::new(),
        index_name,
        predicate: None,
        table_name: "",
        columns: vec![],
        unique: false,
        if_not_exists: false,
    }
}

impl<'a> CreateIndexStatement<'a> {
    /// Append an exact index column with explicit ordering.
    #[must_use]
    pub fn column_ordered(mut self, name: &'a str, direction: crate::query::SortDirection) -> Self {
        self.ordered_columns.push((name, direction));
        self
    }
    /// Restrict this index to rows matching a typed predicate.
    #[must_use]
    pub fn predicate(mut self, predicate: SchemaExpression) -> Self {
        self.predicate = Some(predicate);
        self
    }
    /// Sets the table name for the index
    #[must_use]
    pub const fn table(mut self, table_name: &'a str) -> Self {
        self.table_name = table_name;
        self
    }

    /// Adds a single column to the index
    #[must_use]
    pub fn column(mut self, column: &'a str) -> Self {
        self.columns.push(column);
        self
    }

    /// Sets all columns for the index
    #[must_use]
    pub fn columns(mut self, columns: Vec<&'a str>) -> Self {
        self.columns = columns;
        self
    }

    /// Sets whether the index should enforce uniqueness
    #[must_use]
    pub const fn unique(mut self, unique: bool) -> Self {
        self.unique = unique;
        self
    }

    /// Set whether to use IF NOT EXISTS clause
    ///
    /// # Database Compatibility
    ///
    /// * **`SQLite`**: Full support
    /// * **`PostgreSQL`**: Full support
    /// * **`MySQL`**: Requires `MySQL` 8.0.29 or later. Will produce a syntax error on older versions.
    ///
    /// # Example
    ///
    /// ```rust
    /// # use switchy_database::schema::create_index;
    /// let stmt = create_index("idx_name")
    ///     .table("users")
    ///     .column("email")
    ///     .if_not_exists(true);  // MySQL 8.0.29+ required for this
    /// ```
    #[must_use]
    pub const fn if_not_exists(mut self, if_not_exists: bool) -> Self {
        self.if_not_exists = if_not_exists;
        self
    }

    /// # Errors
    ///
    /// Will return `Err` if the `exec_create_index` execution failed.
    pub async fn execute(self, db: &dyn Database) -> Result<(), DatabaseError> {
        db.exec_create_index(&self).await
    }
}

/// Builder for DROP INDEX SQL statements
///
/// Provides a fluent API for dropping database indexes. Use [`drop_index`] to construct.
///
/// ## Examples
///
/// ```rust,no_run
/// use switchy_database::schema::drop_index;
/// use switchy_database::Database;
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// drop_index("idx_email", "users")
///     .if_exists()
///     .execute(db)
///     .await?;
/// # Ok(())
/// # }
/// ```
pub struct DropIndexStatement<'a> {
    pub index_name: &'a str,
    pub table_name: &'a str,
    pub if_exists: bool,
}

/// Creates a new DROP INDEX statement builder
///
/// # Arguments
///
/// * `index_name` - Name of the index to drop
/// * `table_name` - Name of the table containing the index
///
/// # Examples
///
/// ```rust
/// use switchy_database::schema::drop_index;
///
/// let stmt = drop_index("idx_user_email", "users")
///     .if_exists();
/// ```
#[must_use]
pub const fn drop_index<'a>(index_name: &'a str, table_name: &'a str) -> DropIndexStatement<'a> {
    DropIndexStatement {
        index_name,
        table_name,
        if_exists: false,
    }
}

impl DropIndexStatement<'_> {
    /// Sets the IF EXISTS clause to avoid errors if the index doesn't exist
    #[must_use]
    pub const fn if_exists(mut self) -> Self {
        self.if_exists = true;
        self
    }

    /// Execute the drop index statement against the provided database.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the `exec_drop_index` execution failed.
    pub async fn execute(self, db: &dyn Database) -> Result<(), DatabaseError> {
        db.exec_drop_index(&self).await
    }
}

/// Represents operations that can be performed in an ALTER TABLE statement
///
/// This enum defines the various table modification operations supported by the
/// database abstraction layer, including adding, dropping, renaming, and modifying columns.
///
/// ## Variants
///
/// * `AddColumn` - Add a new column to the table
/// * `DropColumn` - Remove an existing column (with optional CASCADE/RESTRICT behavior)
/// * `RenameColumn` - Rename an existing column
/// * `ModifyColumn` - Change column data type, nullability, or default value
///
/// ## Examples
///
/// ```rust
/// use switchy_database::schema::{AlterOperation, DataType};
/// use switchy_database::DatabaseValue;
///
/// // Add a new column
/// let add_op = AlterOperation::AddColumn {
///     name: "email".to_string(),
///     data_type: DataType::VarChar(255),
///     nullable: true,
///     default: None,
/// };
///
/// // Rename a column
/// let rename_op = AlterOperation::RenameColumn {
///     old_name: "name".to_string(),
///     new_name: "full_name".to_string(),
/// };
/// ```
#[derive(Debug, Clone)]
pub enum AlterOperation {
    AddColumn {
        name: String,
        data_type: DataType,
        nullable: bool,
        default: Option<DatabaseValue>,
    },
    DropColumn {
        name: String,
        #[cfg(feature = "cascade")]
        behavior: DropBehavior,
    },
    RenameColumn {
        old_name: String,
        new_name: String,
    },
    ModifyColumn {
        name: String,
        new_data_type: DataType,
        new_nullable: Option<bool>,
        new_default: Option<DatabaseValue>,
    },
}

/// Builder for ALTER TABLE SQL statements
///
/// Provides a fluent API for modifying existing database tables including adding,
/// dropping, renaming, and modifying columns. Use [`alter_table`] to construct.
///
/// ## Backend-Specific Notes
///
/// * **`SQLite`**: Limited ALTER TABLE support. Modifying a column makes the table again, with its
///   rows, constraints, indexes, triggers and column order. See
///   [`modify_column`](Self::modify_column).
/// * **Transactions**: All operations are wrapped in transactions for atomicity.
///
/// ## Examples
///
/// ```rust,no_run
/// use switchy_database::schema::{alter_table, DataType};
/// use switchy_database::{Database, DatabaseValue};
///
/// # async fn example(db: &dyn Database) -> Result<(), switchy_database::DatabaseError> {
/// // Add a column
/// alter_table("users")
///     .add_column(
///         "phone".to_string(),
///         DataType::VarChar(20),
///         true,
///         None
///     )
///     .execute(db)
///     .await?;
///
/// // Rename a column
/// alter_table("users")
///     .rename_column("name".to_string(), "full_name".to_string())
///     .execute(db)
///     .await?;
/// # Ok(())
/// # }
/// ```
pub struct AlterTableStatement<'a> {
    /// Typed predicates attached to newly added columns.
    pub column_checks: BTreeMap<String, SchemaExpression>,
    pub table_name: &'a str,
    pub operations: Vec<AlterOperation>,
}

/// Creates a new ALTER TABLE statement builder
///
/// # Examples
///
/// ```rust
/// use switchy_database::schema::{alter_table, DataType};
///
/// let stmt = alter_table("users")
///     .add_column("email".to_string(), DataType::VarChar(255), true, None);
/// ```
#[must_use]
pub const fn alter_table(table_name: &str) -> AlterTableStatement<'_> {
    AlterTableStatement {
        column_checks: BTreeMap::new(),
        table_name,
        operations: vec![],
    }
}

impl AlterTableStatement<'_> {
    /// Add a column with a persistent CHECK predicate.
    #[must_use]
    pub fn add_column_check(
        mut self,
        name: String,
        data_type: DataType,
        nullable: bool,
        default: Option<DatabaseValue>,
        predicate: SchemaExpression,
    ) -> Self {
        self.column_checks.insert(name.clone(), predicate);
        self.add_column(name, data_type, nullable, default)
    }
    /// Adds a new column to the table
    #[must_use]
    pub fn add_column(
        mut self,
        name: String,
        data_type: DataType,
        nullable: bool,
        default: Option<DatabaseValue>,
    ) -> Self {
        self.operations.push(AlterOperation::AddColumn {
            name,
            data_type,
            nullable,
            default,
        });
        self
    }

    /// Removes a column from the table
    #[must_use]
    pub fn drop_column(mut self, name: String) -> Self {
        self.operations.push(AlterOperation::DropColumn {
            name,
            #[cfg(feature = "cascade")]
            behavior: DropBehavior::Default,
        });
        self
    }

    /// Removes a column and all dependent objects recursively
    #[cfg(feature = "cascade")]
    #[must_use]
    pub fn drop_column_cascade(mut self, name: String) -> Self {
        self.operations.push(AlterOperation::DropColumn {
            name,
            behavior: DropBehavior::Cascade,
        });
        self
    }

    /// Removes a column, failing if any dependencies exist
    #[cfg(feature = "cascade")]
    #[must_use]
    pub fn drop_column_restrict(mut self, name: String) -> Self {
        self.operations.push(AlterOperation::DropColumn {
            name,
            behavior: DropBehavior::Restrict,
        });
        self
    }

    /// Renames an existing column
    #[must_use]
    pub fn rename_column(mut self, old_name: String, new_name: String) -> Self {
        self.operations
            .push(AlterOperation::RenameColumn { old_name, new_name });
        self
    }

    /// Modifies a column's data type, nullability, or default value
    ///
    /// # `SQLite`
    ///
    /// With rusqlite, sqlx and Turso:
    ///
    /// * `None` for the nullability or the default leaves what the column has.
    /// * **Not in every transaction**: the table is made again with foreign keys off, which
    ///   `SQLite` cannot do in a transaction. Within one,
    ///   [`UnsupportedOperation`](DatabaseError::UnsupportedOperation) is returned if foreign keys
    ///   are enforced and any refers to the table. Run it outside of a transaction, or turn
    ///   foreign keys off before the transaction begins.
    /// * Values are converted if the new type is stored differently, such as text to numbers. The
    ///   change is refused if any would become another value: `'abc'`, `'1.5'` or an empty text as
    ///   an integer, or an integer that a floating-point number cannot hold. If both types are
    ///   stored alike, such as `BOOLEAN` and `INTEGER`, or the new one is [`DataType::Custom`],
    ///   the values stay as they are.
    /// * The change is also refused if a row breaks a constraint of the new definition, whatever its
    ///   `ON CONFLICT` clauses say, or a foreign key from or to the table, and if a null key would
    ///   become a number, as in `INTEGER PRIMARY KEY`.
    /// * Temporary tables cannot be changed, nor a table while a temporary one of the same name
    ///   hides it, or hides a table whose triggers name it.
    /// * A change that is refused or fails leaves everything as it was. If the future is dropped
    ///   within a transaction, roll that back, as the change may be half done.
    #[must_use]
    pub fn modify_column(
        mut self,
        name: String,
        new_data_type: DataType,
        new_nullable: Option<bool>,
        new_default: Option<DatabaseValue>,
    ) -> Self {
        self.operations.push(AlterOperation::ModifyColumn {
            name,
            new_data_type,
            new_nullable,
            new_default,
        });
        self
    }

    /// Execute the alter table statement against the provided database.
    ///
    /// # Errors
    ///
    /// Will return `Err` if the `exec_alter_table` execution failed.
    ///
    /// # Notes
    ///
    /// * **Transaction Safety**: All operations are wrapped in transactions for atomicity.
    pub async fn execute(self, db: &dyn Database) -> Result<(), DatabaseError> {
        db.exec_alter_table(&self).await
    }
}

// Table introspection types for Phase 16 (Table Introspection API)

/// Information about a single column in a database table
// Each flag is an independent catalog fact about the column, not a state.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq)]
pub struct ColumnInfo {
    /// Column name
    pub name: String,
    /// Column data type
    pub data_type: DataType,
    /// Whether the column allows NULL values
    pub nullable: bool,
    /// Whether this column is part of the primary key
    pub is_primary_key: bool,
    /// Whether the column has auto-increment/serial behavior
    pub auto_increment: bool,
    /// Default value for the column
    pub default_value: Option<DatabaseValue>,
    /// Position/ordinal of the column in the table (1-based)
    pub ordinal_position: u32,
    /// The database's exact native type name for this column
    ///
    /// Examples: `timestamp with time zone`, `integer[]`, `jsonb`,
    /// `varchar(255)`, `bigint unsigned` or the name of a user-defined enum.
    /// Use this for display or for types that map to [`DataType::Custom`].
    pub native_type: String,
    /// Allowed labels when the column's type is an enumeration, in declaration order
    ///
    /// `None` when the column is not an enum type (including arrays of enums
    /// and `MySQL` `SET` columns) or when the backend has no enum types.
    ///
    /// * `PostgreSQL`: user-defined `ENUM` types in any schema, ordered by `enumsortorder`
    /// * `MySQL`/`MariaDB`: labels parsed from `COLUMN_TYPE` (`enum('a','b')`)
    /// * `DuckDB`: labels parsed from the `ENUM('a', 'b')` type (named or inline)
    /// * `SQLite`/Turso: always `None` (no enum types)
    pub enum_values: Option<Vec<String>>,
    /// `Some` when the column is a generated (computed) column whose value is
    /// derived from an expression and cannot be written directly
    ///
    /// Identity/auto-increment columns are reported via
    /// [`auto_increment`](Self::auto_increment), not as generated. For
    /// generated columns [`default_value`](Self::default_value) is `None`
    /// (the generation expression is not a default).
    ///
    /// * `PostgreSQL`: `pg_attribute.attgenerated` (`s` = stored, `v` = virtual)
    /// * `MySQL`/`MariaDB`: `EXTRA` is `VIRTUAL GENERATED` or `STORED GENERATED`
    ///   (`PERSISTENT GENERATED` on `MariaDB`); `DEFAULT_GENERATED` expression
    ///   defaults are not generated columns
    /// * `SQLite`/Turso: `PRAGMA table_xinfo` `hidden` is `2` (virtual) or `3` (stored)
    /// * `DuckDB`: `GENERATED ALWAYS AS` in the table's stored `CREATE TABLE` SQL
    ///   (`DuckDB` only supports virtual generated columns)
    pub generated: Option<GeneratedKind>,
    /// The column's default exactly as the server's catalog reports it,
    /// before any parsing into [`default_value`](Self::default_value)
    ///
    /// `None` when the column has no default, and for generated columns
    /// (see [`generation_expression`](Self::generation_expression)).
    /// Most backends report SQL text that can be written back after
    /// `DEFAULT`:
    ///
    /// * `PostgreSQL`: `pg_get_expr` of the default (`'a'::text`,
    ///   `nextval('t_id_seq'::regclass)`); identity columns have none
    /// * `MySQL`/`MariaDB`: `information_schema.COLUMNS.COLUMN_DEFAULT`.
    ///   `MariaDB` reports SQL (`'a'`, `current_timestamp()`, and `NULL` for
    ///   an explicit `DEFAULT NULL`); `MySQL` reports literals unquoted (`a`)
    ///   and expression defaults bare, marked `DEFAULT_GENERATED` in `EXTRA`
    /// * `SQLite`/Turso/libSQL: `PRAGMA table_xinfo` `dflt_value`
    /// * `DuckDB`: `information_schema.columns.column_default`
    /// * SQL Server: the default constraint's definition (`((0))`)
    /// * Oracle: `DATA_DEFAULT` (surrounding whitespace removed); identity
    ///   columns have none
    /// * `ClickHouse`: `default_expression` of a `DEFAULT` column
    pub default_text: Option<String>,
    /// The expression of a generated column, as the server's catalog
    /// reports it, where the backend exposes it
    ///
    /// * `PostgreSQL`: `pg_get_expr` of the generation expression
    /// * `MySQL`/`MariaDB`: `information_schema.COLUMNS.GENERATION_EXPRESSION`
    /// * `DuckDB`: `information_schema.columns.column_default`
    /// * SQL Server: `sys.computed_columns.definition`
    /// * Oracle: `DATA_DEFAULT` of a virtual column
    /// * `ClickHouse`: `default_expression` of a `MATERIALIZED` or `ALIAS` column
    /// * `SQLite`/Turso/libSQL: always `None` (the catalog doesn't report it)
    pub generation_expression: Option<String>,
    /// The expression the column is set to whenever its row is updated
    /// (`MySQL`/`MariaDB` `ON UPDATE CURRENT_TIMESTAMP`, from `EXTRA`);
    /// `None` elsewhere
    pub on_update: Option<String>,
    /// Whether a numeric column is `UNSIGNED` (`MySQL`/`MariaDB`); `false`
    /// elsewhere
    pub unsigned: bool,
    /// The character set of a string column (`MySQL`/`MariaDB`
    /// `CHARACTER_SET_NAME`); `None` elsewhere
    pub character_set: Option<String>,
    /// The collation of a string column (`MySQL`/`MariaDB`
    /// `COLLATION_NAME`); `None` elsewhere
    pub collation: Option<String>,
}

/// How a generated (computed) column's value is materialized
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GeneratedKind {
    /// Computed when read; not stored on disk
    Virtual,
    /// Computed when written and stored like a regular column
    Stored,
}

/// Parse the labels of a quoted enum type string such as `enum('a','b''c')`
/// (`MySQL`/`MariaDB` `COLUMN_TYPE`) or `ENUM('a', 'b')` (`DuckDB`).
///
/// The keyword is matched case-insensitively and the string must end with the
/// closing parenthesis, so arrays of enums (`ENUM('a')[]`) and other types
/// return `None`. Doubled quotes (`''`) unescape to a single quote; when
/// `backslash_escapes` is true, `MySQL`-style backslash escapes (`\\`, `\n`,
/// `\r`, `\t`, `\0`, `\Z`, `\'`) are decoded as well.
#[cfg(any(feature = "mysql-sqlx", feature = "duckdb"))]
#[must_use]
pub(crate) fn parse_enum_type_labels(
    type_str: &str,
    backslash_escapes: bool,
) -> Option<Vec<String>> {
    let trimmed = type_str.trim();
    let open = trimmed.find('(')?;
    if !trimmed[..open].trim().eq_ignore_ascii_case("enum") {
        return None;
    }
    let body = trimmed[open + 1..].strip_suffix(')')?;

    let mut labels = Vec::new();
    let mut chars = body.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next() {
            None => break,
            Some('\'') => {}
            Some(_) => return None,
        }
        let mut label = String::new();
        loop {
            match chars.next()? {
                '\'' if chars.peek() == Some(&'\'') => {
                    chars.next();
                    label.push('\'');
                }
                '\'' => break,
                '\\' if backslash_escapes => label.push(match chars.next()? {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    '0' => '\0',
                    'Z' => '\u{1a}',
                    other => other,
                }),
                c => label.push(c),
            }
        }
        labels.push(label);
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        match chars.next() {
            None => break,
            Some(',') => {}
            Some(_) => return None,
        }
    }
    Some(labels)
}

/// Information about a database index
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexInfo {
    /// Index name
    pub name: String,
    /// Whether this is a unique index
    pub unique: bool,
    /// Ordered list of column names in the index
    pub columns: Vec<String>,
    /// Whether this is a primary key index
    pub is_primary: bool,
}

/// Information about a foreign key constraint
///
/// Every column of a composite key is reported, in key order, in
/// [`columns`](Self::columns) and [`referenced_columns`](Self::referenced_columns);
/// [`column`](Self::column) and [`referenced_column`](Self::referenced_column)
/// repeat the first pair.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignKeyInfo {
    /// Foreign key constraint name
    ///
    /// `SQLite` keys are unnamed; they are named
    /// `{table}_{column}_{referenced_table}_{referenced_column}` after their
    /// first column pair.
    pub name: String,
    /// The first referencing column (`columns[0]`)
    pub column: String,
    /// Referencing columns in the current table, in key order
    pub columns: Vec<String>,
    /// Schema of the referenced table, where the backend reports it
    pub referenced_schema: Option<String>,
    /// Referenced table name
    pub referenced_table: String,
    /// The first referenced column (`referenced_columns[0]`)
    pub referenced_column: String,
    /// Referenced columns, paired with [`columns`](Self::columns)
    pub referenced_columns: Vec<String>,
    /// Action to take on UPDATE (CASCADE, RESTRICT, SET NULL, etc.)
    pub on_update: Option<String>,
    /// Action to take on DELETE (CASCADE, RESTRICT, SET NULL, etc.)
    pub on_delete: Option<String>,
}

impl ForeignKeyInfo {
    /// An empty key named `name` referencing `referenced_table`, without
    /// columns, referential actions or a referenced schema; add its columns
    /// with [`push_pair`](Self::push_pair)
    #[must_use]
    pub fn new(name: impl Into<String>, referenced_table: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            column: String::new(),
            columns: Vec::new(),
            referenced_schema: None,
            referenced_table: referenced_table.into(),
            referenced_column: String::new(),
            referenced_columns: Vec::new(),
            on_update: None,
            on_delete: None,
        }
    }

    /// Append the next column pair of a (composite) key; the first pair also
    /// sets [`column`](Self::column) and [`referenced_column`](Self::referenced_column)
    pub fn push_pair(&mut self, column: impl Into<String>, referenced_column: impl Into<String>) {
        let (column, referenced_column) = (column.into(), referenced_column.into());
        if self.columns.is_empty() {
            self.column.clone_from(&column);
            self.referenced_column.clone_from(&referenced_column);
        }
        self.columns.push(column);
        self.referenced_columns.push(referenced_column);
    }

    /// `(referencing column, referenced column)` pairs, in key order
    pub fn pairs(&self) -> impl Iterator<Item = (&str, &str)> {
        self.columns
            .iter()
            .map(String::as_str)
            .zip(self.referenced_columns.iter().map(String::as_str))
    }
}

/// Which foreign keys [`Database::list_foreign_keys`](crate::Database::list_foreign_keys) lists
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ForeignKeyScope {
    /// Keys of one table and keys of any table (in any schema) that
    /// reference it; a relation without a schema is in the connection's
    /// default schema
    Relation(RelationRef),
    /// Keys of every table of a schema (`None`: the connection's default
    /// schema) and keys of any table that reference one of them
    Schema(Option<String>),
}

/// A foreign key together with the table that holds it, returned by
/// [`Database::list_foreign_keys`](crate::Database::list_foreign_keys)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TableForeignKey {
    /// The referencing table, with its schema where the backend reports it
    pub table: RelationRef,
    /// The key, with every column pair and the referenced table's schema
    pub foreign_key: ForeignKeyInfo,
}

impl TableForeignKey {
    /// The referenced table, with its schema where the backend reports it
    #[must_use]
    pub fn referenced(&self) -> RelationRef {
        RelationRef {
            schema: self.foreign_key.referenced_schema.clone(),
            name: self.foreign_key.referenced_table.clone(),
        }
    }
}

/// Complete information about a database table or view
#[derive(Debug, Clone, PartialEq)]
pub struct TableInfo {
    /// Table name
    pub name: String,
    /// Schema containing the relation
    ///
    /// Backends report the resolved schema name where known (e.g. `public`,
    /// `main`, the current `MySQL` database); `None` when unknown.
    pub schema: Option<String>,
    /// Kind of relation (table, view, ...)
    pub kind: RelationKind,
    /// Relation comment, where the backend supports comments
    pub comment: Option<String>,
    /// All columns in the table, indexed by column name for fast lookup
    pub columns: BTreeMap<String, ColumnInfo>,
    /// All indexes on the table, indexed by index name
    pub indexes: BTreeMap<String, IndexInfo>,
    /// All foreign key constraints, indexed by constraint name
    pub foreign_keys: BTreeMap<String, ForeignKeyInfo>,
}

/// Information about a schema (namespace) in the database
///
/// `PostgreSQL` schemas, `MySQL` databases, `SQLite` attached databases and
/// `DuckDB` schemas are all reported as schemas.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SchemaInfo {
    /// Schema name
    pub name: String,
    /// Whether this is the connection's default schema (used when no schema is given)
    pub is_default: bool,
    /// Whether this is a system/catalog schema (e.g. `pg_catalog`, `information_schema`)
    pub is_system: bool,
}

/// Information about a database (catalog) on the server the connection is attached to
///
/// Returned by [`Database::list_databases`](crate::Database::list_databases).
/// `PostgreSQL` and `MySQL` report the databases of the server, `SQLite`/Turso
/// report the attached database files (`PRAGMA database_list`), and `DuckDB`
/// reports its attached catalogs.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DatabaseInfo {
    /// Database name
    pub name: String,
    /// Whether this is the database the connection is currently using
    pub is_current: bool,
    /// Whether this is a system/internal database (e.g. `MySQL`'s `mysql`,
    /// `SQLite`'s `temp`, `DuckDB`'s `system`)
    pub is_system: bool,
}

/// A reference to a relation (table, view, ...), optionally schema-qualified
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelationRef {
    /// Schema containing the relation; `None` means the connection's default schema
    pub schema: Option<String>,
    /// Relation name
    pub name: String,
}

impl RelationRef {
    /// Reference a relation in the connection's default schema
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            schema: None,
            name: name.into(),
        }
    }

    /// Reference a relation in a specific schema
    #[must_use]
    pub fn with_schema(schema: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            schema: Some(schema.into()),
            name: name.into(),
        }
    }
}

impl From<&str> for RelationRef {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl std::fmt::Display for RelationRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(schema) = &self.schema {
            write!(f, "{schema}.")?;
        }
        f.write_str(&self.name)
    }
}

/// The kind of a database relation
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
#[non_exhaustive]
pub enum RelationKind {
    /// An ordinary table
    #[default]
    Table,
    /// A (non-materialized) view
    View,
    /// A materialized view (`PostgreSQL`)
    MaterializedView,
    /// A foreign table (`PostgreSQL` FDW)
    ForeignTable,
    /// A system/catalog table
    SystemTable,
    /// Any other backend-specific relation kind, with its native name
    Other(String),
}

impl RelationKind {
    /// Whether this relation is a view or materialized view
    #[must_use]
    pub const fn is_view(&self) -> bool {
        matches!(self, Self::View | Self::MaterializedView)
    }
}

impl std::fmt::Display for RelationKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Table => "table",
            Self::View => "view",
            Self::MaterializedView => "materialized view",
            Self::ForeignTable => "foreign table",
            Self::SystemTable => "system table",
            Self::Other(kind) => kind,
        })
    }
}

/// Summary of a relation returned by [`Database::list_relations`]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationSummary {
    /// Schema containing the relation, where known
    pub schema: Option<String>,
    /// Relation name
    pub name: String,
    /// Kind of relation
    pub kind: RelationKind,
    /// Relation comment, where the backend supports comments
    pub comment: Option<String>,
    /// Approximate row count from catalog statistics (never an exact `COUNT(*)`)
    pub estimated_rows: Option<u64>,
}

impl RelationSummary {
    /// A [`RelationRef`] identifying this relation
    #[must_use]
    pub fn relation_ref(&self) -> RelationRef {
        RelationRef {
            schema: self.schema.clone(),
            name: self.name.clone(),
        }
    }
}

/// Planner statistics of a relation, returned by
/// [`Database::list_relation_statistics`](crate::Database::list_relation_statistics)
///
/// Every field is optional: backends report what they track. Nothing here
/// comes from scanning the relation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelationStatistics {
    /// Schema containing the relation, where known
    pub schema: Option<String>,
    /// Relation name
    pub name: String,
    /// Row count the planner statistics hold; `None` when they were never
    /// gathered
    pub planner_rows: Option<u64>,
    /// Live rows counted by the server's activity statistics, which are
    /// kept up to date on every write (and can be reset, say after a crash)
    pub live_rows: Option<u64>,
    /// Whether planner statistics were ever gathered; backends that only
    /// know this for the whole database (`SQLite`) report that
    pub ever_analyzed: Option<bool>,
    /// When planner statistics were last gathered, manually or
    /// automatically (Unix seconds)
    pub last_analyzed_unix: Option<i64>,
    /// Rows inserted, updated or deleted since planner statistics were last
    /// gathered
    pub modified_since_analyze: Option<u64>,
    /// Size of the relation's data on disk, in bytes
    pub size_bytes: Option<u64>,
    /// Whether gathering statistics for this relation on its own is
    /// meaningful (`false` for, say, a partitioned parent whose data lives
    /// in its partitions)
    pub analyzable: bool,
}

/// Kind of routine returned by [`Database::list_routines`](crate::Database::list_routines)
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum RoutineKind {
    /// A scalar function
    Function,
    /// An aggregate function
    Aggregate,
    /// A window function
    Window,
    /// A stored procedure
    Procedure,
    /// A scalar macro: a function defined by an expression that is expanded
    /// at the call site (`DuckDB` `CREATE MACRO name(params) AS expr`)
    Macro,
    /// A table macro: a macro whose body is a query returning a table
    /// (`DuckDB` `CREATE MACRO name(params) AS TABLE query`)
    TableMacro,
    /// A backend-specific kind, by its catalog name
    Other(String),
}

impl RoutineKind {
    /// Interpret a catalog kind code or name (`f`/`s`/`scalar`, `a`, `w`,
    /// `p`, `FUNCTION`, `PROCEDURE`, `macro`, `table_macro`, ...)
    #[must_use]
    pub fn from_catalog(kind: &str) -> Self {
        match kind.to_ascii_lowercase().as_str() {
            "f" | "s" | "scalar" | "function" => Self::Function,
            "a" | "aggregate" => Self::Aggregate,
            "w" | "window" => Self::Window,
            "p" | "procedure" => Self::Procedure,
            "macro" => Self::Macro,
            "table_macro" => Self::TableMacro,
            _ => Self::Other(kind.to_string()),
        }
    }

    /// Whether this is a [`Macro`](Self::Macro) or [`TableMacro`](Self::TableMacro)
    #[must_use]
    pub const fn is_macro(&self) -> bool {
        matches!(self, Self::Macro | Self::TableMacro)
    }
}

/// A function or procedure returned by
/// [`Database::list_routines`](crate::Database::list_routines)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutineInfo {
    /// Schema containing the routine, where the backend has schemas
    pub schema: Option<String>,
    /// Routine name
    pub name: String,
    /// Kind of routine
    pub kind: RoutineKind,
    /// Argument list as the database renders it (`a integer, b text`), where
    /// available
    pub arguments: Option<String>,
    /// Result type as the database renders it, where available
    pub result: Option<String>,
    /// Whether the database provides it (rather than a user)
    pub builtin: bool,
}

/// Catalog SQL for [`Database::list_routines`](crate::Database::list_routines),
/// returning `schema, name, kind, arguments, result, builtin` as text, with
/// `builtin` as `'true'` or `'false'`
pub mod routines_sql {
    fn literal(value: &str) -> String {
        format!("'{}'", value.replace('\'', "''"))
    }

    /// `PostgreSQL`: `pg_proc`, for `schema` or every schema on the search
    /// path (including `pg_catalog`), without internal and trigger functions
    ///
    /// The return types are matched by `pg_type` name rather than by
    /// `regtype` casts, which wire-compatible servers such as `CockroachDB`
    /// can't resolve for `internal`.
    #[must_use]
    pub fn postgres(schema: Option<&str>) -> String {
        let filter = schema.map_or_else(
            || "n.nspname = ANY (pg_catalog.current_schemas(true))".to_string(),
            |schema| format!("n.nspname = {}", literal(schema)),
        );
        format!(
            "SELECT n.nspname::text, p.proname::text, p.prokind::text, \
             pg_catalog.pg_get_function_identity_arguments(p.oid)::text, \
             pg_catalog.pg_get_function_result(p.oid)::text, \
             CASE WHEN n.nspname IN ('pg_catalog', 'information_schema') \
             THEN 'true' ELSE 'false' END \
             FROM pg_catalog.pg_proc p \
             JOIN pg_catalog.pg_namespace n ON n.oid = p.pronamespace \
             WHERE {filter} \
             AND NOT EXISTS (SELECT 1 FROM pg_catalog.pg_type t \
             JOIN pg_catalog.pg_namespace tn ON tn.oid = t.typnamespace \
             WHERE t.oid = p.prorettype AND tn.nspname = 'pg_catalog' \
             AND t.typname IN ('internal', 'trigger')) \
             ORDER BY 2"
        )
    }

    /// `MySQL`/`MariaDB`: stored routines in `schema` or the current database
    /// (built-in functions are not listed in the catalog)
    #[must_use]
    pub fn mysql(schema: Option<&str>) -> String {
        let database = schema.map_or_else(|| "DATABASE()".to_string(), literal);
        format!(
            "SELECT r.ROUTINE_SCHEMA, r.ROUTINE_NAME, r.ROUTINE_TYPE, \
             (SELECT GROUP_CONCAT(CONCAT(a.PARAMETER_NAME, ' ', a.DTD_IDENTIFIER) \
             ORDER BY a.ORDINAL_POSITION SEPARATOR ', ') \
             FROM information_schema.PARAMETERS a \
             WHERE a.SPECIFIC_SCHEMA = r.ROUTINE_SCHEMA AND a.SPECIFIC_NAME = r.SPECIFIC_NAME \
             AND a.ORDINAL_POSITION > 0), \
             r.DTD_IDENTIFIER, 'false' \
             FROM information_schema.ROUTINES r \
             WHERE r.ROUTINE_SCHEMA = {database} ORDER BY r.ROUTINE_NAME"
        )
    }

    /// `SQLite`: every function the connection knows (`pragma_function_list`;
    /// `SQLite` functions are not per schema)
    #[must_use]
    pub fn sqlite() -> String {
        "SELECT DISTINCT NULL, name, type, NULL, NULL, \
         CASE builtin WHEN 1 THEN 'true' ELSE 'false' END \
         FROM pragma_function_list ORDER BY name"
            .to_string()
    }

    /// `DuckDB`: scalar, aggregate, macro, and table macro functions
    /// (`duckdb_functions()`)
    #[must_use]
    pub fn duckdb(schema: Option<&str>) -> String {
        let filter = schema.map_or_else(String::new, |schema| {
            format!(" AND schema_name = {}", literal(schema))
        });
        format!(
            "SELECT DISTINCT schema_name, function_name, function_type, \
             array_to_string(parameters, ', '), return_type, \
             CASE WHEN internal THEN 'true' ELSE 'false' END \
             FROM duckdb_functions() \
             WHERE function_type IN ('scalar', 'aggregate', 'macro', 'table_macro'){filter} \
             ORDER BY function_name"
        )
    }
}

/// Map rows of a [`routines_sql`] query to [`RoutineInfo`]s, skipping rows
/// without a name
#[must_use]
pub fn routines_from_rows(rows: &[Vec<crate::DatabaseValue>]) -> Vec<RoutineInfo> {
    fn text(value: Option<&crate::DatabaseValue>) -> Option<String> {
        use crate::DatabaseValue as V;
        match value? {
            V::String(text) | V::StringOpt(Some(text)) | V::Other { text, .. } => {
                Some(text.clone())
            }
            V::Bytes(bytes) | V::BytesOpt(Some(bytes)) => {
                Some(String::from_utf8_lossy(bytes).into_owned())
            }
            _ => None,
        }
    }
    rows.iter()
        .filter_map(|row| {
            Some(RoutineInfo {
                schema: text(row.first()).filter(|schema| !schema.is_empty()),
                name: text(row.get(1))?,
                kind: RoutineKind::from_catalog(&text(row.get(2)).unwrap_or_default()),
                arguments: text(row.get(3)),
                result: text(row.get(4)).filter(|result| !result.is_empty()),
                builtin: text(row.get(5)).is_some_and(|builtin| builtin == "true"),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routine_kind_from_catalog() {
        for (code, kind) in [
            ("f", RoutineKind::Function),
            ("scalar", RoutineKind::Function),
            ("FUNCTION", RoutineKind::Function),
            ("a", RoutineKind::Aggregate),
            ("w", RoutineKind::Window),
            ("PROCEDURE", RoutineKind::Procedure),
            ("macro", RoutineKind::Macro),
            ("table_macro", RoutineKind::TableMacro),
            ("TABLE_MACRO", RoutineKind::TableMacro),
            ("table", RoutineKind::Other("table".to_string())),
        ] {
            assert_eq!(RoutineKind::from_catalog(code), kind, "{code}");
        }
        assert!(RoutineKind::Macro.is_macro());
        assert!(RoutineKind::TableMacro.is_macro());
        assert!(!RoutineKind::Function.is_macro());
    }

    #[cfg(any(feature = "mysql-sqlx", feature = "duckdb"))]
    #[test]
    fn parses_enum_type_labels() {
        let labels = |values: &[&str]| Some(values.iter().map(ToString::to_string).collect());
        assert_eq!(
            parse_enum_type_labels("ENUM('sad', 'ha''ppy')", false),
            labels(&["sad", "ha'ppy"])
        );
        assert_eq!(
            parse_enum_type_labels("enum('a,b','(c)')", false),
            labels(&["a,b", "(c)"])
        );
        assert_eq!(
            parse_enum_type_labels(r"ENUM('back\slash')", false),
            labels(&[r"back\slash"])
        );
        assert_eq!(
            parse_enum_type_labels(r"enum('back\\slash','tab\t')", true),
            labels(&[r"back\slash", "tab\t"])
        );
        assert_eq!(parse_enum_type_labels("ENUM()", false), labels(&[]));
        assert_eq!(parse_enum_type_labels("ENUM('a')[]", false), None);
        assert_eq!(parse_enum_type_labels("SET('a')", false), None);
        assert_eq!(parse_enum_type_labels("VARCHAR", false), None);
        assert_eq!(parse_enum_type_labels("ENUM('a' 'b')", false), None);
        assert_eq!(parse_enum_type_labels("ENUM(a)", false), None);
    }

    #[test]
    fn relation_ref_constructors_and_display() {
        let plain = RelationRef::new("users");
        assert_eq!(plain.schema, None);
        assert_eq!(plain.to_string(), "users");
        let qualified = RelationRef::with_schema("app", "users");
        assert_eq!(qualified.schema.as_deref(), Some("app"));
        assert_eq!(qualified.to_string(), "app.users");
        assert_eq!(RelationRef::from("users"), plain);
    }

    #[test]
    fn relation_kind_display_and_view_detection() {
        assert_eq!(
            RelationKind::MaterializedView.to_string(),
            "materialized view"
        );
        assert_eq!(
            RelationKind::Other("sequence".into()).to_string(),
            "sequence"
        );
        assert!(RelationKind::View.is_view());
        assert!(RelationKind::MaterializedView.is_view());
        assert!(!RelationKind::Table.is_view());
        assert_eq!(RelationKind::default(), RelationKind::Table);
    }

    #[test]
    fn test_drop_table_builder_default() {
        let statement = drop_table("test_table");
        assert_eq!(statement.table_name, "test_table");
        assert!(!statement.if_exists);
    }

    #[test]
    fn test_drop_table_builder_with_if_exists() {
        let statement = drop_table("test_table").if_exists(true);
        assert_eq!(statement.table_name, "test_table");
        assert!(statement.if_exists);
    }

    #[test]
    fn test_drop_table_builder_chain() {
        let statement = drop_table("users").if_exists(true);

        assert_eq!(statement.table_name, "users");
        assert!(statement.if_exists);
    }

    #[test]
    fn test_drop_table_builder_if_exists_false() {
        let statement = drop_table("test_table").if_exists(true).if_exists(false);

        assert_eq!(statement.table_name, "test_table");
        assert!(!statement.if_exists);
    }

    // CreateIndexStatement tests
    #[test]
    fn test_create_index_builder_default() {
        let statement = create_index("test_index");
        assert_eq!(statement.index_name, "test_index");
        assert_eq!(statement.table_name, "");
        assert_eq!(statement.columns, [] as [String; 0]);
        assert!(!statement.unique);
        assert!(!statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_single_column() {
        let statement = create_index("idx_name").table("users").column("name");

        assert_eq!(statement.index_name, "idx_name");
        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.columns, vec!["name"]);
        assert!(!statement.unique);
        assert!(!statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_multi_column() {
        let statement = create_index("idx_multi")
            .table("users")
            .columns(vec!["first_name", "last_name"]);

        assert_eq!(statement.index_name, "idx_multi");
        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.columns, vec!["first_name", "last_name"]);
        assert!(!statement.unique);
        assert!(!statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_unique() {
        let statement = create_index("idx_email")
            .table("users")
            .column("email")
            .unique(true);

        assert_eq!(statement.index_name, "idx_email");
        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.columns, vec!["email"]);
        assert!(statement.unique);
        assert!(!statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_if_not_exists() {
        let statement = create_index("idx_test")
            .table("test")
            .column("col")
            .if_not_exists(true);

        assert_eq!(statement.index_name, "idx_test");
        assert_eq!(statement.table_name, "test");
        assert_eq!(statement.columns, vec!["col"]);
        assert!(!statement.unique);
        assert!(statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_method_chaining() {
        let statement = create_index("idx_complex")
            .table("products")
            .column("category_id")
            .column("price")
            .unique(true)
            .if_not_exists(true);

        assert_eq!(statement.index_name, "idx_complex");
        assert_eq!(statement.table_name, "products");
        assert_eq!(statement.columns, vec!["category_id", "price"]);
        assert!(statement.unique);
        assert!(statement.if_not_exists);
    }

    #[test]
    fn test_create_index_builder_columns_overwrite() {
        let statement = create_index("idx_test")
            .table("test")
            .column("col1")
            .column("col2")
            .columns(vec!["col3", "col4"]); // This should overwrite

        assert_eq!(statement.index_name, "idx_test");
        assert_eq!(statement.table_name, "test");
        assert_eq!(statement.columns, vec!["col3", "col4"]);
        assert!(!statement.unique);
        assert!(!statement.if_not_exists);
    }

    // DropIndexStatement tests
    #[test]
    fn test_drop_index_builder_default() {
        let statement = drop_index("test_index", "test_table");
        assert_eq!(statement.index_name, "test_index");
        assert_eq!(statement.table_name, "test_table");
        assert!(!statement.if_exists);
    }

    #[test]
    fn test_drop_index_builder_with_if_exists() {
        let statement = drop_index("idx_email", "users").if_exists();
        assert_eq!(statement.index_name, "idx_email");
        assert_eq!(statement.table_name, "users");
        assert!(statement.if_exists);
    }

    #[test]
    fn test_drop_index_builder_if_exists_chaining() {
        let statement = drop_index("idx_complex", "products").if_exists();

        assert_eq!(statement.index_name, "idx_complex");
        assert_eq!(statement.table_name, "products");
        assert!(statement.if_exists);
    }

    // AlterTableStatement tests
    #[test]
    fn test_alter_table_builder_default() {
        let statement = alter_table("test_table");
        assert_eq!(statement.table_name, "test_table");
        assert!(statement.operations.is_empty());
    }

    #[test]
    fn test_alter_table_add_column() {
        let statement = alter_table("users").add_column(
            "email".to_string(),
            DataType::VarChar(255),
            false,
            None,
        );

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::AddColumn {
                name,
                data_type,
                nullable,
                default,
            } => {
                assert_eq!(name, "email");
                assert!(matches!(data_type, DataType::VarChar(255)));
                assert!(!nullable);
                assert!(default.is_none());
            }
            _ => panic!("Expected AddColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_add_column_with_default() {
        let statement = alter_table("users").add_column(
            "active".to_string(),
            DataType::Bool,
            true,
            Some(DatabaseValue::Bool(true)),
        );

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::AddColumn {
                name,
                data_type,
                nullable,
                default,
            } => {
                assert_eq!(name, "active");
                assert!(matches!(data_type, DataType::Bool));
                assert!(nullable);
                assert!(matches!(default, Some(DatabaseValue::Bool(true))));
            }
            _ => panic!("Expected AddColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_drop_column() {
        let statement = alter_table("users").drop_column("old_column".to_string());

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::DropColumn {
                name,
                #[cfg(feature = "cascade")]
                behavior,
            } => {
                assert_eq!(name, "old_column");
                #[cfg(feature = "cascade")]
                assert_eq!(*behavior, DropBehavior::Default);
            }
            _ => panic!("Expected DropColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_rename_column() {
        let statement =
            alter_table("users").rename_column("old_name".to_string(), "new_name".to_string());

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::RenameColumn { old_name, new_name } => {
                assert_eq!(old_name, "old_name");
                assert_eq!(new_name, "new_name");
            }
            _ => panic!("Expected RenameColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_modify_column() {
        let statement = alter_table("users").modify_column(
            "age".to_string(),
            DataType::Int,
            Some(false),
            Some(DatabaseValue::Int64(0)),
        );

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::ModifyColumn {
                name,
                new_data_type,
                new_nullable,
                new_default,
            } => {
                assert_eq!(name, "age");
                assert!(matches!(new_data_type, DataType::Int));
                assert_eq!(new_nullable, &Some(false));
                assert!(matches!(new_default, Some(DatabaseValue::Int64(0))));
            }
            _ => panic!("Expected ModifyColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_modify_column_partial() {
        let statement =
            alter_table("users").modify_column("name".to_string(), DataType::Text, None, None);

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::ModifyColumn {
                name,
                new_data_type,
                new_nullable,
                new_default,
            } => {
                assert_eq!(name, "name");
                assert!(matches!(new_data_type, DataType::Text));
                assert_eq!(new_nullable, &None);
                assert_eq!(new_default, &None);
            }
            _ => panic!("Expected ModifyColumn operation"),
        }
    }

    #[test]
    fn test_alter_table_multiple_operations() {
        let statement = alter_table("users")
            .add_column("email".to_string(), DataType::VarChar(255), false, None)
            .drop_column("old_field".to_string())
            .rename_column("first_name".to_string(), "given_name".to_string())
            .modify_column("age".to_string(), DataType::SmallInt, Some(true), None);

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 4);

        // Check AddColumn operation
        match &statement.operations[0] {
            AlterOperation::AddColumn {
                name,
                data_type,
                nullable,
                default,
            } => {
                assert_eq!(name, "email");
                assert!(matches!(data_type, DataType::VarChar(255)));
                assert!(!nullable);
                assert!(default.is_none());
            }
            _ => panic!("Expected AddColumn operation at index 0"),
        }

        // Check DropColumn operation
        match &statement.operations[1] {
            AlterOperation::DropColumn {
                name,
                #[cfg(feature = "cascade")]
                behavior,
            } => {
                assert_eq!(name, "old_field");
                #[cfg(feature = "cascade")]
                assert_eq!(*behavior, DropBehavior::Default);
            }
            _ => panic!("Expected DropColumn operation at index 1"),
        }

        // Check RenameColumn operation
        match &statement.operations[2] {
            AlterOperation::RenameColumn { old_name, new_name } => {
                assert_eq!(old_name, "first_name");
                assert_eq!(new_name, "given_name");
            }
            _ => panic!("Expected RenameColumn operation at index 2"),
        }

        // Check ModifyColumn operation
        match &statement.operations[3] {
            AlterOperation::ModifyColumn {
                name,
                new_data_type,
                new_nullable,
                new_default,
            } => {
                assert_eq!(name, "age");
                assert!(matches!(new_data_type, DataType::SmallInt));
                assert_eq!(new_nullable, &Some(true));
                assert_eq!(new_default, &None);
            }
            _ => panic!("Expected ModifyColumn operation at index 3"),
        }
    }

    #[test]
    fn test_alter_table_builder_chaining() {
        let statement = alter_table("products")
            .add_column("sku".to_string(), DataType::VarChar(50), false, None)
            .add_column(
                "created_at".to_string(),
                DataType::DateTime,
                false,
                Some(DatabaseValue::Now),
            );

        assert_eq!(statement.table_name, "products");
        assert_eq!(statement.operations.len(), 2);

        // Both operations should be AddColumn
        for (i, operation) in statement.operations.iter().enumerate() {
            match operation {
                AlterOperation::AddColumn { .. } => {
                    // Expected
                }
                _ => panic!("Expected AddColumn operation at index {i}"),
            }
        }
    }

    #[test]
    fn test_alter_operation_clone() {
        let operation = AlterOperation::AddColumn {
            name: "test_col".to_string(),
            data_type: DataType::Int,
            nullable: true,
            default: Some(DatabaseValue::Int64(42)),
        };

        let cloned = operation.clone();
        match (&operation, &cloned) {
            (
                AlterOperation::AddColumn {
                    name: n1,
                    data_type: d1,
                    nullable: null1,
                    default: def1,
                },
                AlterOperation::AddColumn {
                    name: n2,
                    data_type: d2,
                    nullable: null2,
                    default: def2,
                },
            ) => {
                assert_eq!(n1, n2);
                assert!(matches!((d1, d2), (DataType::Int, DataType::Int)));
                assert_eq!(null1, null2);
                assert!(matches!(
                    (def1, def2),
                    (
                        Some(DatabaseValue::Int64(42)),
                        Some(DatabaseValue::Int64(42))
                    )
                ));
            }
            _ => panic!("Clone should match original"),
        }
    }

    #[test]
    #[cfg(feature = "cascade")]
    fn test_drop_column_cascade() {
        let statement = alter_table("users").drop_column_cascade("old_column".to_string());

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::DropColumn { name, behavior } => {
                assert_eq!(name, "old_column");
                assert_eq!(*behavior, DropBehavior::Cascade);
            }
            _ => panic!("Expected DropColumn operation with CASCADE behavior"),
        }
    }

    #[test]
    #[cfg(feature = "cascade")]
    fn test_drop_column_restrict() {
        let statement = alter_table("users").drop_column_restrict("old_column".to_string());

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 1);
        match &statement.operations[0] {
            AlterOperation::DropColumn { name, behavior } => {
                assert_eq!(name, "old_column");
                assert_eq!(*behavior, DropBehavior::Restrict);
            }
            _ => panic!("Expected DropColumn operation with RESTRICT behavior"),
        }
    }

    #[test]
    #[cfg(feature = "cascade")]
    fn test_multiple_drop_column_behaviors() {
        let statement = alter_table("users")
            .drop_column("default_col".to_string())
            .drop_column_cascade("cascade_col".to_string())
            .drop_column_restrict("restrict_col".to_string());

        assert_eq!(statement.table_name, "users");
        assert_eq!(statement.operations.len(), 3);

        // Check default behavior
        match &statement.operations[0] {
            AlterOperation::DropColumn { name, behavior } => {
                assert_eq!(name, "default_col");
                assert_eq!(*behavior, DropBehavior::Default);
            }
            _ => panic!("Expected DropColumn operation with Default behavior"),
        }

        // Check CASCADE behavior
        match &statement.operations[1] {
            AlterOperation::DropColumn { name, behavior } => {
                assert_eq!(name, "cascade_col");
                assert_eq!(*behavior, DropBehavior::Cascade);
            }
            _ => panic!("Expected DropColumn operation with CASCADE behavior"),
        }

        // Check RESTRICT behavior
        match &statement.operations[2] {
            AlterOperation::DropColumn { name, behavior } => {
                assert_eq!(name, "restrict_col");
                assert_eq!(*behavior, DropBehavior::Restrict);
            }
            _ => panic!("Expected DropColumn operation with RESTRICT behavior"),
        }
    }
}

// Dependency management for CASCADE and RESTRICT operations
#[cfg(feature = "schema")]
/// Dependency graph analysis for `CASCADE`/`RESTRICT` drop planning.
pub mod dependencies;

#[cfg(feature = "schema")]
pub use dependencies::{
    ColumnDependencies, CycleError, DependencyGraph, DropPlan, get_column_dependencies,
};

#[cfg(feature = "auto-reverse")]
/// Automatic reverse-operation generation for schema statements.
pub mod auto_reversible;

#[cfg(feature = "auto-reverse")]
pub use auto_reversible::AutoReversible;
