//! Database Abstraction Layer for Switchy Ecosystem
//!
//! This crate provides a unified interface for working with multiple database backends
//! including `SQLite` (rusqlite and sqlx), `PostgreSQL` (raw and sqlx), and `MySQL` (sqlx).
//!
//! ## Features
//!
//! * **Multiple Backend Support**: `SQLite`, `PostgreSQL`, `MySQL` with consistent APIs
//! * **Query Builder**: Type-safe query construction for common operations
//! * **Schema Management**: Create/alter tables, indexes with portable definitions
//! * **Schema Introspection**: Query existing database structure programmatically
//! * **Transaction Support**: Safe transaction handling across all backends
//! * **Connection Pooling**: Efficient connection management for concurrent operations
//!
//! ## Schema Introspection
//!
//! The schema introspection capabilities allow you to programmatically examine
//! your database structure. This is particularly useful for:
//!
//! * **Migration Systems**: Check if tables/columns exist before creating them
//! * **Dynamic Schema Validation**: Ensure your code matches the database structure
//! * **Database Documentation**: Generate schema documentation automatically
//! * **Cross-Backend Compatibility**: Handle backend differences transparently
//!
//! ### Core Introspection Methods
//!
//! ```rust,no_run
//! # #[cfg(feature = "schema")]
//! # {
//! # use switchy_database::{Database, DatabaseError};
//! # async fn example(db: &dyn Database) -> Result<(), DatabaseError> {
//! // Check if a table exists before creating it
//! if !db.table_exists("users").await? {
//!     // Create the table...
//! }
//!
//! // Check if a column exists before adding it
//! if !db.column_exists("users", "email").await? {
//!     // Add the column...
//! }
//!
//! // Get complete table information
//! if let Some(table_info) = db.get_table_info("users").await? {
//!     for (column_name, column_info) in &table_info.columns {
//!         println!("Column {}: {:?}", column_name, column_info.data_type);
//!     }
//! }
//!
//! // Get just the columns
//! let columns = db.get_table_columns("users").await?;
//! for column in columns {
//!     println!("Column: {} ({})", column.name,
//!              if column.nullable { "NULL" } else { "NOT NULL" });
//! }
//! # Ok(())
//! # }
//! # }
//! ```
//!
//! ### Backend-Specific Type Mappings
//!
//! Each database backend maps its native types to our common [`schema::DataType`] enum:
//!
//! | `DataType` | `SQLite` | `PostgreSQL` | `MySQL` |
//! |----------|--------|------------|-------|
//! | `Text` | `TEXT` | `TEXT` | `TEXT` |
//! | `VarChar(n)` | `VARCHAR(n)` | `VARCHAR(n)` | `VARCHAR(n)` |
//! | `Bool` | `BOOLEAN` | `BOOLEAN` | `BOOLEAN` |
//! | `Int` | `INTEGER` | `INTEGER` | `INT` |
//! | `BigInt` | `BIGINT` | `BIGINT` | `BIGINT` |
//! | `Real` | `REAL` | `REAL` | `FLOAT` |
//! | `Double` | `DOUBLE` | `DOUBLE PRECISION` | `DOUBLE` |
//! | `DateTime` | `DATETIME` | `TIMESTAMP` | `DATETIME` |
//! | `TinyIntUnsigned` | `INTEGER` | `SMALLINT` | `TINYINT UNSIGNED` |
//! | `SmallIntUnsigned` | `INTEGER` | `INTEGER` | `SMALLINT UNSIGNED` |
//! | `IntUnsigned` | `INTEGER` | `BIGINT` | `INT UNSIGNED` |
//! | `BigIntUnsigned` | `INTEGER` | `BIGINT` | `BIGINT UNSIGNED` |
//!
//! `PostgreSQL` and `SQLite` have no unsigned types, so unsigned columns use the
//! next wider signed type and keep their whole range, except `BigIntUnsigned`:
//! there, values above `i64::MAX` are rejected with an error instead of being
//! truncated ([`DatabaseError::UInt64Overflow`] on the `SQLx` backends; the
//! other drivers report it through their own error variant).
//!
//! `SQLite` stores dates, times, JSON, UUIDs and decimals as text. Converting a
//! value with `TryFrom` (for example `chrono::NaiveDate::try_from(value)`)
//! parses that text, so the same code reads these columns on every backend.
//!
//! ### Arrays
//!
//! [`schema::DataType::Array`] columns hold [`DatabaseArray`] values: one
//! dimension of `bool`, `i16`, `i32`, `i64`, `f32`, `f64` or `String`
//! elements. `PostgreSQL` stores them as native arrays (`INTEGER[]`,
//! `TEXT[]`, ...). Every other backend stores the array as JSON text
//! (`[1,2,3]`) in a text column (`MySQL` uses its `JSON` type).
//!
//! ```rust
//! use switchy_database::DatabaseValue;
//!
//! // Bind with `From<Vec<T>>`...
//! let value = DatabaseValue::from(vec![1i32, 2, 3]);
//! // ...and read either form back with `TryFrom`.
//! assert_eq!(Vec::<i64>::try_from(value).unwrap(), vec![1, 2, 3]);
//! let stored_as_text = DatabaseValue::String("[\"a\",\"b\"]".to_string());
//! assert_eq!(Vec::<String>::try_from(stored_as_text).unwrap(), vec!["a", "b"]);
//! ```
//!
//! The trade-off: only `PostgreSQL` can index arrays or filter on their
//! elements (`= ANY(...)`, `@>`, ...). Elsewhere the JSON text is opaque to the
//! database, so arrays are read and written whole. `NULL` elements and
//! multi-dimensional arrays aren't supported; `PostgreSQL` arrays like that
//! are read as [`DatabaseValue::Other`].
//!
//! ### Known Limitations
//!
//! Schema introspection has some limitations that vary by backend:
//!
//! * **Computed/Generated Columns**: Not currently supported for introspection
//! * **Complex Default Values**: Function calls and expressions may not be parsed correctly
//! * **Custom Types**: Types without a matching [`schema::DataType`] variant map to
//!   [`schema::DataType::Custom`]; [`schema::ColumnInfo::native_type`] always carries the
//!   database's exact type name
//! * **Views**: The table-oriented methods (`list_tables`, `get_table_info`, ...) only see
//!   tables in the default schema; use the relation methods below for views and other schemas
//! * **Triggers**: Trigger information is not included in table info
//!
//! ### Multi-Schema Relation Introspection
//!
//! * [`Database::list_schemas`] - enumerate schemas (`PostgreSQL` schemas, `MySQL`
//!   databases, `SQLite` attached databases, `DuckDB` schemas)
//! * [`Database::list_databases`] - enumerate the databases on the server
//!   (`PostgreSQL`/`MySQL` databases, `SQLite` attached databases, `DuckDB` catalogs)
//! * [`Database::list_relations`] - tables, views, materialized views and foreign tables
//!   in a schema, with comments and cheap row estimates where available
//! * [`Database::get_relation_info`] - columns, indexes and foreign keys of any relation
//! * [`Database::get_view_definition`] - the SQL text of a view
//!
//! ```rust,no_run
//! # #[cfg(feature = "schema")]
//! # {
//! # use switchy_database::{Database, DatabaseError, schema::RelationRef};
//! # async fn example(db: &dyn Database) -> Result<(), DatabaseError> {
//! for schema in db.list_schemas().await? {
//!     if schema.is_system {
//!         continue;
//!     }
//!     for relation in db.list_relations(Some(&schema.name)).await? {
//!         println!("{}.{} ({})", schema.name, relation.name, relation.kind);
//!     }
//! }
//! let info = db
//!     .get_relation_info(&RelationRef::with_schema("public", "users"))
//!     .await?;
//! # Ok(())
//! # }
//! # }
//! ```
//!
//! ### Common Pitfalls
//!
//! * **Case Sensitivity**: `PostgreSQL` folds unquoted identifiers to lowercase
//! * **Schema Awareness**: Table-oriented methods use the connection's default schema
//!   (`PostgreSQL` `current_schema()`); pass a [`schema::RelationRef`] to the relation
//!   methods to address other schemas
//! * **Auto-increment Detection**: Implementation varies significantly between backends
//! * **NULL vs NOT NULL**: `SQLite` PRIMARY KEY doesn't imply NOT NULL (unlike other DBs)
//!
//! ## Example: Migration-Safe Table Creation
//!
//!
//! ```rust,no_run
//! # #[cfg(feature = "schema")]
//! # {
//! use switchy_database::{Database, DatabaseError, schema::{create_table, Column, DataType}};
//!
//! async fn ensure_users_table(db: &dyn Database) -> Result<(), DatabaseError> {
//!     // Check if table exists first
//!     if db.table_exists("users").await? {
//!         // Table exists - check if we need to add columns
//!         if !db.column_exists("users", "email").await? {
//!             // Add email column - you'd use ALTER TABLE here
//!         }
//!         return Ok(());
//!     }
//!
//!     // Create the table from scratch
//!     create_table("users")
//!         .column(Column {
//!             name: "id".to_string(),
//!             nullable: false,
//!             auto_increment: true,
//!             data_type: DataType::BigInt,
//!             default: None,
//!         })
//!         .column(Column {
//!             name: "username".to_string(),
//!             nullable: false,
//!             auto_increment: false,
//!             data_type: DataType::VarChar(50),
//!             default: None,
//!         })
//!         .column(Column {
//!             name: "email".to_string(),
//!             nullable: true,
//!             auto_increment: false,
//!             data_type: DataType::VarChar(255),
//!             default: None,
//!         })
//!         .primary_key("id")
//!         .execute(db)
//!         .await
//! }
//! # }
//! ```

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

/// Portable array values (native on `PostgreSQL`, JSON text elsewhere)
pub mod array;
#[cfg(feature = "clickhouse")]
/// `ClickHouse` backend over the HTTP interface
pub mod clickhouse;
/// Database configuration and initialization
pub mod config;
#[cfg(feature = "duckdb")]
/// `DuckDB` database backend implementation
pub mod duckdb;
/// Trait for executing database operations
pub mod executable;
#[cfg(feature = "libsql")]
/// Remote `libSQL` backend (`sqld`, Turso Cloud) over Hrana over HTTP
pub mod libsql;
#[cfg(feature = "mssql")]
/// Microsoft SQL Server backend over TDS (`tiberius`)
pub mod mssql;
#[cfg(feature = "oracle")]
/// Oracle Database backend over ODPI-C (the `oracle` crate)
pub mod oracle;
#[cfg(feature = "postgres-raw")]
/// `PostgreSQL` database backend implementation
pub mod postgres;
#[cfg(feature = "postgres")]
/// Shared `PostgreSQL` catalog SQL and decoding helpers (raw and sqlx backends)
pub(crate) mod postgres_common;
/// Database profiles management for multi-database support
pub mod profiles;
#[cfg(feature = "sqlite-rusqlite")]
/// `SQLite` database backend using rusqlite
pub mod rusqlite;
#[cfg(feature = "simulator")]
/// Database simulator for testing
pub mod simulator;
#[cfg(all(
    feature = "schema",
    any(
        feature = "sqlite-rusqlite",
        feature = "sqlite-sqlx",
        feature = "turso"
    )
))]
mod sqlite_alter;

#[cfg(feature = "_sqlite")]
/// Shared helpers for `SQLite`-family backends
pub(crate) mod sqlite_common;
#[cfg(feature = "sqlx")]
/// Database backends using `SQLx` library
pub mod sqlx;
#[cfg(feature = "turso")]
/// Turso database backend
pub mod turso;

/// SQL query builder types and builders
pub mod query;
/// Query transformation helpers for backend-specific parameter placeholders.
pub mod query_transform;
/// SQL interval value type used by time arithmetic expressions.
pub mod sql_interval;
/// Streams of query result rows.
pub mod stream;
/// Builder helpers for SQL values like `NOW()` and interval expressions.
pub mod value_builders;

#[cfg(feature = "schema")]
/// Schema definition, DDL builders, and introspection model types.
pub mod schema;

/// `SQLite` transaction lock acquisition policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionMode {
    /// Acquire locks as statements require them.
    Deferred,
    /// Reserve write access before executing transaction helpers.
    Immediate,
    /// Reserve exclusive database access.
    Exclusive,
}

use std::{num::TryFromIntError, sync::Arc};

/// A connection-local `SQLite` observation for optimistic read invalidation.
///
/// Compare only samples from the same live connection. This is neither a durable
/// revision nor a snapshot; external commits may occur immediately after sampling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SqliteChangeObservation {
    /// `SQLite`'s `data_version`, detecting commits by other connections.
    pub data_version: u64,
    /// Changes on this connection, including changes later rolled back.
    pub total_changes: u64,
}

use async_trait::async_trait;
use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime};

pub use crate::array::{ArrayElementType, DatabaseArray};
use crate::sql_interval::SqlInterval;
use query::{
    DeleteStatement, InsertStatement, SelectQuery, UpdateStatement, UpsertMultiStatement,
    UpsertStatement,
};
use thiserror::Error;

/// Represents values that can be stored in or retrieved from a database
///
/// This enum provides a unified type for all database values, handling both
/// nullable and non-nullable variants of each type. It supports conversion
/// to and from Rust primitive types.
#[derive(Debug, Clone, PartialEq)]
pub enum DatabaseValue {
    /// SQL NULL value
    Null,
    /// Non-nullable string
    String(String),
    /// Nullable string
    StringOpt(Option<String>),
    /// Non-nullable boolean
    Bool(bool),
    /// Nullable boolean
    BoolOpt(Option<bool>),
    /// Non-nullable 8-bit signed integer
    Int8(i8),
    /// Nullable 8-bit signed integer
    Int8Opt(Option<i8>),
    /// Non-nullable 16-bit signed integer
    Int16(i16),
    /// Nullable 16-bit signed integer
    Int16Opt(Option<i16>),
    /// Non-nullable 32-bit signed integer
    Int32(i32),
    /// Nullable 32-bit signed integer
    Int32Opt(Option<i32>),
    /// Non-nullable 64-bit signed integer
    Int64(i64),
    /// Nullable 64-bit signed integer
    Int64Opt(Option<i64>),
    /// Non-nullable 8-bit unsigned integer
    UInt8(u8),
    /// Nullable 8-bit unsigned integer
    UInt8Opt(Option<u8>),
    /// Non-nullable 16-bit unsigned integer
    UInt16(u16),
    /// Nullable 16-bit unsigned integer
    UInt16Opt(Option<u16>),
    /// Non-nullable 32-bit unsigned integer
    UInt32(u32),
    /// Nullable 32-bit unsigned integer
    UInt32Opt(Option<u32>),
    /// Non-nullable 64-bit unsigned integer
    UInt64(u64),
    /// Nullable 64-bit unsigned integer
    UInt64Opt(Option<u64>),
    /// Non-nullable 64-bit floating point
    Real64(f64),
    /// Nullable 64-bit floating point
    Real64Opt(Option<f64>),
    /// Non-nullable 32-bit floating point
    Real32(f32),
    /// Nullable 32-bit floating point
    Real32Opt(Option<f32>),
    #[cfg(feature = "decimal")]
    /// Non-nullable decimal number (requires decimal feature)
    Decimal(rust_decimal::Decimal),
    #[cfg(feature = "decimal")]
    /// Nullable decimal number (requires decimal feature)
    DecimalOpt(Option<rust_decimal::Decimal>),
    #[cfg(feature = "uuid")]
    /// Non-nullable UUID (requires uuid feature)
    Uuid(uuid::Uuid),
    #[cfg(feature = "uuid")]
    /// Nullable UUID (requires uuid feature)
    UuidOpt(Option<uuid::Uuid>),
    /// Current timestamp plus an interval (generates SQL expression)
    NowPlus(SqlInterval),
    /// Current timestamp (generates SQL `NOW()` function)
    Now,
    /// Specific date/time value
    DateTime(NaiveDateTime),
    /// Non-nullable binary data (`BLOB`, `BYTEA`, `VARBINARY`, ...)
    Bytes(Vec<u8>),
    /// Nullable binary data
    BytesOpt(Option<Vec<u8>>),
    /// Non-nullable calendar date without time or time zone (`DATE`)
    Date(NaiveDate),
    /// Nullable calendar date
    DateOpt(Option<NaiveDate>),
    /// Non-nullable time of day without date or time zone (`TIME`)
    Time(NaiveTime),
    /// Nullable time of day
    TimeOpt(Option<NaiveTime>),
    /// Non-nullable date/time with an explicit UTC offset
    ///
    /// Backends that historically decode `TIMESTAMP WITH TIME ZONE` columns as
    /// [`DatabaseValue::DateTime`] (normalized to UTC) keep doing so for
    /// compatibility; this variant is produced where the driver reports a
    /// value with an offset that cannot be represented by an existing variant
    /// and can always be bound as a query parameter.
    DateTimeTz(DateTime<FixedOffset>),
    /// Nullable date/time with an explicit UTC offset
    DateTimeTzOpt(Option<DateTime<FixedOffset>>),
    #[cfg(feature = "json")]
    /// Non-nullable JSON document (requires `json` feature)
    Json(serde_json::Value),
    #[cfg(feature = "json")]
    /// Nullable JSON document (requires `json` feature)
    JsonOpt(Option<serde_json::Value>),
    /// Non-nullable array of typed elements
    ///
    /// Stored as a native array on `PostgreSQL` and as JSON text on every
    /// other backend; see [`DatabaseArray`].
    Array(DatabaseArray),
    /// Nullable array of typed elements
    ArrayOpt(Option<DatabaseArray>),
    /// Last-resort representation of a value whose native type has no
    /// dedicated variant.
    ///
    /// Row decoding never fails on unknown column types; instead the value is
    /// rendered as text (using the driver's text representation where
    /// available) and tagged with the database's native type name.
    Other {
        /// The database's native type name (e.g. `interval`, `int4[]`, `mood`)
        type_name: String,
        /// Text representation of the value
        text: String,
    },
}

impl DatabaseValue {
    /// Extracts a string reference if this value is a string type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) | Self::StringOpt(Some(value)) => Some(value),
            _ => None,
        }
    }

    /// Extracts an i8 value if this value is an `Int8` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_i8(&self) -> Option<i8> {
        match self {
            Self::Int8(value) | Self::Int8Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an i16 value if this value is an integer type (coerces i8 to i16)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_i16(&self) -> Option<i16> {
        match self {
            Self::Int8(value) | Self::Int8Opt(Some(value)) => Some(i16::from(*value)),
            Self::Int16(value) | Self::Int16Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an i32 value if this value is an integer type (coerces smaller integers to i32)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_i32(&self) -> Option<i32> {
        match self {
            Self::Int8(value) | Self::Int8Opt(Some(value)) => Some(i32::from(*value)),
            Self::Int16(value) | Self::Int16Opt(Some(value)) => Some(i32::from(*value)),
            Self::Int32(value) | Self::Int32Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an i64 value if this value is an integer type (coerces smaller integers to i64)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int8(value) | Self::Int8Opt(Some(value)) => Some(i64::from(*value)),
            Self::Int16(value) | Self::Int16Opt(Some(value)) => Some(i64::from(*value)),
            Self::Int32(value) | Self::Int32Opt(Some(value)) => Some(i64::from(*value)),
            Self::Int64(value) | Self::Int64Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// # Panics
    ///
    /// * If the value is an i64 and is negative
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::UInt8(value) | Self::UInt8Opt(Some(value)) => Some(u64::from(*value)),
            Self::UInt16(value) | Self::UInt16Opt(Some(value)) => Some(u64::from(*value)),
            Self::UInt32(value) | Self::UInt32Opt(Some(value)) => Some(u64::from(*value)),
            Self::UInt64(value) | Self::UInt64Opt(Some(value)) => Some(*value),
            Self::Int8(value) | Self::Int8Opt(Some(value)) => Some(
                #[allow(clippy::cast_sign_loss)]
                if *value >= 0 {
                    *value as u64
                } else {
                    panic!("DatabaseValue::as_u64: value is negative")
                },
            ),
            Self::Int16(value) | Self::Int16Opt(Some(value)) => Some(
                #[allow(clippy::cast_sign_loss)]
                if *value >= 0 {
                    *value as u64
                } else {
                    panic!("DatabaseValue::as_u64: value is negative")
                },
            ),
            Self::Int32(value) | Self::Int32Opt(Some(value)) => Some(
                #[allow(clippy::cast_sign_loss)]
                if *value >= 0 {
                    *value as u64
                } else {
                    panic!("DatabaseValue::as_u64: value is negative")
                },
            ),
            Self::Int64(value) | Self::Int64Opt(Some(value)) => Some(
                #[allow(clippy::cast_sign_loss)]
                if *value >= 0 {
                    *value as u64
                } else {
                    panic!("DatabaseValue::as_u64: value is negative")
                },
            ),
            _ => None,
        }
    }

    /// Extracts an f64 value if this value is a floating point type (coerces f32 to f64)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Real32(value) | Self::Real32Opt(Some(value)) => Some(f64::from(*value)),
            Self::Real64(value) | Self::Real64Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an f32 value if this value is a `Real32` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_f32(&self) -> Option<f32> {
        match self {
            Self::Real32(value) | Self::Real32Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `Decimal` value if this value is a decimal type or can be parsed as one
    #[cfg(feature = "decimal")]
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_decimal(&self) -> Option<rust_decimal::Decimal> {
        match self {
            Self::String(value) | Self::StringOpt(Some(value)) => {
                value.parse::<rust_decimal::Decimal>().ok()
            }
            Self::Decimal(value) | Self::DecimalOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `UUID` value if this value is a `UUID` type or can be parsed as one
    #[cfg(feature = "uuid")]
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_uuid(&self) -> Option<uuid::Uuid> {
        match self {
            Self::String(value) | Self::StringOpt(Some(value)) => value.parse::<uuid::Uuid>().ok(),
            Self::Uuid(value) | Self::UuidOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `NaiveDateTime` value if this value is a `DateTime` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_datetime(&self) -> Option<NaiveDateTime> {
        match self {
            Self::DateTime(value) => Some(*value),
            _ => None,
        }
    }

    /// Returns `true` if this value represents SQL `NULL`
    ///
    /// This includes [`DatabaseValue::Null`] and every `*Opt(None)` variant. The query builder
    /// renders exactly these values inline as `NULL` rather than binding them as parameters.
    #[must_use]
    pub const fn is_null(&self) -> bool {
        match self {
            Self::Null
            | Self::StringOpt(None)
            | Self::BoolOpt(None)
            | Self::Int8Opt(None)
            | Self::Int16Opt(None)
            | Self::Int32Opt(None)
            | Self::Int64Opt(None)
            | Self::UInt8Opt(None)
            | Self::UInt16Opt(None)
            | Self::UInt32Opt(None)
            | Self::UInt64Opt(None)
            | Self::Real64Opt(None)
            | Self::Real32Opt(None)
            | Self::BytesOpt(None)
            | Self::DateOpt(None)
            | Self::TimeOpt(None)
            | Self::DateTimeTzOpt(None)
            | Self::ArrayOpt(None) => true,
            #[cfg(feature = "decimal")]
            Self::DecimalOpt(None) => true,
            #[cfg(feature = "uuid")]
            Self::UuidOpt(None) => true,
            #[cfg(feature = "json")]
            Self::JsonOpt(None) => true,
            _ => false,
        }
    }

    /// Extracts a byte slice if this value is a `Bytes` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Bytes(value) | Self::BytesOpt(Some(value)) => Some(value),
            _ => None,
        }
    }

    /// Extracts a `NaiveDate` value if this value is a `Date` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_date(&self) -> Option<NaiveDate> {
        match self {
            Self::Date(value) | Self::DateOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a `NaiveTime` value if this value is a `Time` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_time(&self) -> Option<NaiveTime> {
        match self {
            Self::Time(value) | Self::TimeOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts an offset-aware date/time if this value is a `DateTimeTz` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_datetime_tz(&self) -> Option<DateTime<FixedOffset>> {
        match self {
            Self::DateTimeTz(value) | Self::DateTimeTzOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a JSON value reference if this value is a `Json` type
    #[cfg(feature = "json")]
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_json(&self) -> Option<&serde_json::Value> {
        match self {
            Self::Json(value) | Self::JsonOpt(Some(value)) => Some(value),
            _ => None,
        }
    }

    /// Extracts the array if this value is an `Array` type
    ///
    /// Backends without native arrays return the JSON text the array is
    /// stored as; use [`DatabaseArray::try_from_value`] or
    /// `Vec::<T>::try_from` to read either form.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_array(&self) -> Option<&DatabaseArray> {
        match self {
            Self::Array(value) | Self::ArrayOpt(Some(value)) => Some(value),
            _ => None,
        }
    }

    /// Extracts the native type name and text of an [`DatabaseValue::Other`] value
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_other(&self) -> Option<(&str, &str)> {
        match self {
            Self::Other { type_name, text } => Some((type_name, text)),
            _ => None,
        }
    }

    /// Extracts a boolean value if this value is a `Bool` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) | Self::BoolOpt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a u8 value if this value is a `UInt8` type
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_u8(&self) -> Option<u8> {
        match self {
            Self::UInt8(value) | Self::UInt8Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a u16 value if this value is an unsigned integer type (coerces u8 to u16)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_u16(&self) -> Option<u16> {
        match self {
            Self::UInt8(value) | Self::UInt8Opt(Some(value)) => Some(u16::from(*value)),
            Self::UInt16(value) | Self::UInt16Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }

    /// Extracts a u32 value if this value is an unsigned integer type (coerces smaller unsigned integers to u32)
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn as_u32(&self) -> Option<u32> {
        match self {
            Self::UInt8(value) | Self::UInt8Opt(Some(value)) => Some(u32::from(*value)),
            Self::UInt16(value) | Self::UInt16Opt(Some(value)) => Some(u32::from(*value)),
            Self::UInt32(value) | Self::UInt32Opt(Some(value)) => Some(*value),
            _ => None,
        }
    }
}

impl<T: Into<Self>> From<Option<T>> for DatabaseValue {
    fn from(val: Option<T>) -> Self {
        val.map_or(Self::Null, std::convert::Into::into)
    }
}

impl From<bool> for DatabaseValue {
    fn from(val: bool) -> Self {
        Self::Bool(val)
    }
}

impl From<&str> for DatabaseValue {
    fn from(val: &str) -> Self {
        Self::String(val.to_string())
    }
}

impl From<&String> for DatabaseValue {
    fn from(val: &String) -> Self {
        Self::String(val.clone())
    }
}

impl From<String> for DatabaseValue {
    fn from(val: String) -> Self {
        Self::String(val)
    }
}

impl From<f32> for DatabaseValue {
    fn from(val: f32) -> Self {
        Self::Real32(val)
    }
}

impl From<f64> for DatabaseValue {
    fn from(val: f64) -> Self {
        Self::Real64(val)
    }
}

#[cfg(feature = "decimal")]
impl From<rust_decimal::Decimal> for DatabaseValue {
    fn from(val: rust_decimal::Decimal) -> Self {
        Self::Decimal(val)
    }
}

impl From<Vec<u8>> for DatabaseValue {
    fn from(val: Vec<u8>) -> Self {
        Self::Bytes(val)
    }
}

impl From<&[u8]> for DatabaseValue {
    fn from(val: &[u8]) -> Self {
        Self::Bytes(val.to_vec())
    }
}

impl From<NaiveDate> for DatabaseValue {
    fn from(val: NaiveDate) -> Self {
        Self::Date(val)
    }
}

impl From<NaiveTime> for DatabaseValue {
    fn from(val: NaiveTime) -> Self {
        Self::Time(val)
    }
}

impl From<NaiveDateTime> for DatabaseValue {
    fn from(val: NaiveDateTime) -> Self {
        Self::DateTime(val)
    }
}

impl From<DateTime<FixedOffset>> for DatabaseValue {
    fn from(val: DateTime<FixedOffset>) -> Self {
        Self::DateTimeTz(val)
    }
}

impl From<DateTime<chrono::Utc>> for DatabaseValue {
    fn from(val: DateTime<chrono::Utc>) -> Self {
        Self::DateTimeTz(val.fixed_offset())
    }
}

#[cfg(feature = "json")]
impl From<serde_json::Value> for DatabaseValue {
    fn from(val: serde_json::Value) -> Self {
        Self::Json(val)
    }
}

impl From<i8> for DatabaseValue {
    fn from(val: i8) -> Self {
        Self::Int8(val)
    }
}

#[cfg(feature = "uuid")]
impl From<uuid::Uuid> for DatabaseValue {
    fn from(val: uuid::Uuid) -> Self {
        Self::Uuid(val)
    }
}

impl From<i16> for DatabaseValue {
    fn from(val: i16) -> Self {
        Self::Int16(val)
    }
}

impl From<i32> for DatabaseValue {
    fn from(val: i32) -> Self {
        Self::Int32(val)
    }
}

impl From<i64> for DatabaseValue {
    fn from(val: i64) -> Self {
        Self::Int64(val)
    }
}

impl From<isize> for DatabaseValue {
    fn from(val: isize) -> Self {
        Self::Int64(val as i64)
    }
}

impl From<u8> for DatabaseValue {
    fn from(val: u8) -> Self {
        Self::UInt8(val)
    }
}

impl From<u16> for DatabaseValue {
    fn from(val: u16) -> Self {
        Self::UInt16(val)
    }
}

impl From<u32> for DatabaseValue {
    fn from(val: u32) -> Self {
        Self::UInt32(val)
    }
}

impl From<u64> for DatabaseValue {
    fn from(val: u64) -> Self {
        Self::UInt64(val)
    }
}

impl From<usize> for DatabaseValue {
    fn from(val: usize) -> Self {
        Self::UInt64(val as u64)
    }
}

/// Trait for types that can be converted to a database ID value
pub trait AsId {
    /// Converts this value to a `DatabaseValue` representing an ID
    fn as_id(&self) -> DatabaseValue;
}

/// Error type for `DatabaseValue` type conversions
#[derive(Debug, Error)]
pub enum TryFromError {
    /// Failed to convert `DatabaseValue` to target type
    #[error("Could not convert to type '{0}'")]
    CouldNotConvert(String),
    /// Integer conversion overflow error
    #[error(transparent)]
    TryFromInt(#[from] TryFromIntError),
}

impl TryFrom<DatabaseValue> for u8 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => Ok(value),
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("u8".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for u16 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => Ok(value),
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("u16".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for u32 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => Ok(value),
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("u32".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for u64 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => Ok(value),
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("u64".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for i64 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => Ok(value),
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("i64".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for i8 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => Ok(value),
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("i8".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for i16 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => Ok(value),
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("i16".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for i32 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Int8(value) | DatabaseValue::Int8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int16(value) | DatabaseValue::Int16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::Int32(value) | DatabaseValue::Int32Opt(Some(value)) => Ok(value),
            DatabaseValue::Int64(value) | DatabaseValue::Int64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt8(value) | DatabaseValue::UInt8Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt16(value) | DatabaseValue::UInt16Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            DatabaseValue::UInt32(value) | DatabaseValue::UInt32Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::try_from(value)?)
            }
            _ => Err(TryFromError::CouldNotConvert("i32".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for f32 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Real32(value) | DatabaseValue::Real32Opt(Some(value)) => Ok(value),
            #[allow(clippy::cast_possible_truncation)]
            DatabaseValue::Real64(value) | DatabaseValue::Real64Opt(Some(value)) => {
                Ok(value as Self)
            }
            _ => Err(TryFromError::CouldNotConvert("f32".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for f64 {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Real64(value) | DatabaseValue::Real64Opt(Some(value)) => Ok(value),
            DatabaseValue::Real32(value) | DatabaseValue::Real32Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            _ => Err(TryFromError::CouldNotConvert("f64".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for bool {
    type Error = TryFromError;

    /// Integers convert as `0` = `false`, anything else = `true`, which is how
    /// backends without a boolean type (`SQLite`, `MySQL`, Oracle) store them.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Bool(value) | DatabaseValue::BoolOpt(Some(value)) => Ok(value),
            other => i64::try_from(other)
                .map(|value| value != 0)
                .map_err(|_| TryFromError::CouldNotConvert("bool".into())),
        }
    }
}

#[cfg(feature = "decimal")]
impl TryFrom<DatabaseValue> for rust_decimal::Decimal {
    type Error = TryFromError;

    /// Integers and decimal text (how `SQLite` stores `DECIMAL` columns)
    /// convert exactly; floating point values are not accepted.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Decimal(value) | DatabaseValue::DecimalOpt(Some(value)) => Ok(value),
            DatabaseValue::String(text) | DatabaseValue::StringOpt(Some(text)) => text
                .trim()
                .parse()
                .map_err(|_| TryFromError::CouldNotConvert("Decimal".into())),
            DatabaseValue::UInt64(value) | DatabaseValue::UInt64Opt(Some(value)) => {
                Ok(Self::from(value))
            }
            other => i64::try_from(other)
                .map(Self::from)
                .map_err(|_| TryFromError::CouldNotConvert("Decimal".into())),
        }
    }
}

#[cfg(feature = "uuid")]
impl TryFrom<DatabaseValue> for uuid::Uuid {
    type Error = TryFromError;

    /// Also parses UUID text, which is how backends without a UUID type store
    /// them.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        value
            .as_uuid()
            .ok_or_else(|| TryFromError::CouldNotConvert("Uuid".into()))
    }
}

impl TryFrom<DatabaseValue> for Vec<u8> {
    type Error = TryFromError;

    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Bytes(value) | DatabaseValue::BytesOpt(Some(value)) => Ok(value),
            _ => Err(TryFromError::CouldNotConvert("Vec<u8>".into())),
        }
    }
}

/// Text stored by backends without a native temporal type (`SQLite` and its
/// relatives, Oracle `TIME`).
fn text_value(value: &DatabaseValue) -> Option<&str> {
    match value {
        DatabaseValue::String(text) | DatabaseValue::StringOpt(Some(text)) => Some(text.trim()),
        _ => None,
    }
}

fn parse_date(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()
}

fn parse_time(text: &str) -> Option<NaiveTime> {
    NaiveTime::parse_from_str(text, "%H:%M:%S%.f")
        .or_else(|_| NaiveTime::parse_from_str(text, "%H:%M"))
        .ok()
}

fn parse_datetime_tz(text: &str) -> Option<DateTime<FixedOffset>> {
    DateTime::parse_from_rfc3339(text)
        .or_else(|_| DateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f%#z"))
        .ok()
}

fn parse_datetime(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(text, "%Y-%m-%dT%H:%M:%S%.f"))
        .ok()
        .or_else(|| parse_datetime_tz(text).map(|value| value.naive_utc()))
}

impl TryFrom<DatabaseValue> for NaiveDate {
    type Error = TryFromError;

    /// Also parses `YYYY-MM-DD` text, which is how `SQLite` stores dates.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Date(value) | DatabaseValue::DateOpt(Some(value)) => Ok(value),
            other => text_value(&other)
                .and_then(parse_date)
                .ok_or_else(|| TryFromError::CouldNotConvert("NaiveDate".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for NaiveTime {
    type Error = TryFromError;

    /// Also parses `HH:MM[:SS[.fraction]]` text, which is how `SQLite` and
    /// Oracle store times of day.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Time(value) | DatabaseValue::TimeOpt(Some(value)) => Ok(value),
            other => text_value(&other)
                .and_then(parse_time)
                .ok_or_else(|| TryFromError::CouldNotConvert("NaiveTime".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for NaiveDateTime {
    type Error = TryFromError;

    /// Offset-aware values convert to UTC. Also parses `YYYY-MM-DD HH:MM:SS`
    /// (with an optional `T` separator, fraction and offset) text, which is
    /// how `SQLite` stores date/times.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::DateTime(value) => Ok(value),
            DatabaseValue::DateTimeTz(value) | DatabaseValue::DateTimeTzOpt(Some(value)) => {
                Ok(value.naive_utc())
            }
            other => text_value(&other)
                .and_then(parse_datetime)
                .ok_or_else(|| TryFromError::CouldNotConvert("NaiveDateTime".into())),
        }
    }
}

impl TryFrom<DatabaseValue> for DateTime<FixedOffset> {
    type Error = TryFromError;

    /// Date/times without an offset are taken to be UTC. Also parses
    /// RFC 3339 text, which is how `SQLite` stores offset-aware values.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::DateTimeTz(value) | DatabaseValue::DateTimeTzOpt(Some(value)) => {
                Ok(value)
            }
            DatabaseValue::DateTime(value) => Ok(value.and_utc().fixed_offset()),
            other => text_value(&other)
                .and_then(|text| {
                    parse_datetime_tz(text).or_else(|| {
                        parse_datetime(text).map(|value| value.and_utc().fixed_offset())
                    })
                })
                .ok_or_else(|| TryFromError::CouldNotConvert("DateTime<FixedOffset>".into())),
        }
    }
}

#[cfg(feature = "json")]
impl TryFrom<DatabaseValue> for serde_json::Value {
    type Error = TryFromError;

    /// Also parses JSON text, which is how `SQLite` stores JSON columns.
    fn try_from(value: DatabaseValue) -> Result<Self, Self::Error> {
        match value {
            DatabaseValue::Json(value) | DatabaseValue::JsonOpt(Some(value)) => Ok(value),
            DatabaseValue::String(text) | DatabaseValue::StringOpt(Some(text)) => {
                serde_json::from_str(&text)
                    .map_err(|_| TryFromError::CouldNotConvert("serde_json::Value".into()))
            }
            _ => Err(TryFromError::CouldNotConvert("serde_json::Value".into())),
        }
    }
}

/// Metadata describing a single column of a raw query result set
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultColumn {
    /// Column name (or alias) as reported by the database
    pub name: String,
    /// Native type name reported by the driver, when available
    ///
    /// For `SQLite`-family backends this is the declared type of the source
    /// column and is `None` for expressions without a declared type.
    pub type_name: Option<String>,
}

/// An ordered, positional raw query result set with column metadata
///
/// Unlike [`Row`], values are stored positionally so duplicate column names
/// (e.g. from joins) are preserved. `columns` is populated even when the
/// query returns no rows on backends that can describe a statement.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct QueryResult {
    /// Result set columns in select-list order
    pub columns: Vec<ResultColumn>,
    /// Result rows; each row has exactly `columns.len()` values in column order
    pub rows: Vec<Vec<DatabaseValue>>,
}

impl QueryResult {
    /// Build a result from decoded [`Row`]s, deriving column names from the first row
    ///
    /// Column type names are unknown (`None`). When `rows` is empty the result
    /// has no columns.
    #[must_use]
    pub fn from_rows(rows: Vec<Row>) -> Self {
        let columns = rows.first().map_or_default(|row| {
            row.columns
                .iter()
                .map(|(name, _)| ResultColumn {
                    name: name.clone(),
                    type_name: None,
                })
                .collect()
        });
        let rows = rows
            .into_iter()
            .map(|row| row.columns.into_iter().map(|(_, value)| value).collect())
            .collect();
        Self { columns, rows }
    }

    /// Convert the positional result into name-keyed [`Row`]s
    #[must_use]
    pub fn into_rows(self) -> Vec<Row> {
        let names: Vec<String> = self.columns.into_iter().map(|c| c.name).collect();
        self.rows
            .into_iter()
            .map(|values| Row {
                columns: names.iter().cloned().zip(values).collect(),
            })
            .collect()
    }
}

/// Errors that can occur during database operations
#[derive(Debug, Error)]
pub enum DatabaseError {
    #[cfg(feature = "duckdb")]
    /// Error from `DuckDB` backend
    #[error(transparent)]
    DuckDb(duckdb::DuckDbDatabaseError),
    #[cfg(feature = "sqlite-rusqlite")]
    /// Error from rusqlite `SQLite` backend
    #[error(transparent)]
    Rusqlite(rusqlite::RusqliteDatabaseError),
    #[cfg(feature = "mysql-sqlx")]
    /// Error from sqlx `MySQL` backend
    #[error(transparent)]
    MysqlSqlx(sqlx::mysql::SqlxDatabaseError),
    #[cfg(feature = "sqlite-sqlx")]
    /// Error from sqlx `SQLite` backend
    #[error(transparent)]
    SqliteSqlx(sqlx::sqlite::SqlxDatabaseError),
    #[cfg(feature = "postgres-raw")]
    /// Error from raw `PostgreSQL` backend
    #[error(transparent)]
    Postgres(postgres::postgres::PostgresDatabaseError),
    #[cfg(feature = "postgres-sqlx")]
    /// Error from sqlx `PostgreSQL` backend
    #[error(transparent)]
    PostgresSqlx(sqlx::postgres::SqlxDatabaseError),
    #[cfg(feature = "turso")]
    /// Error from Turso backend
    #[error(transparent)]
    Turso(#[from] turso::TursoDatabaseError),
    #[cfg(feature = "libsql")]
    /// Error from the remote `libSQL` backend
    #[error(transparent)]
    Libsql(libsql::LibsqlDatabaseError),
    #[cfg(feature = "clickhouse")]
    /// Error from the `ClickHouse` backend
    #[error(transparent)]
    ClickHouse(clickhouse::ClickHouseDatabaseError),
    #[cfg(feature = "mssql")]
    /// Error from the SQL Server backend
    #[error(transparent)]
    Mssql(mssql::MssqlDatabaseError),
    #[cfg(feature = "oracle")]
    /// Error from the Oracle backend
    #[error(transparent)]
    Oracle(oracle::OracleDatabaseError),
    /// Database is busy acquiring a lock or an exclusive connection lease.
    #[error("Database is busy")]
    Busy,
    /// The checkpoint that a close runs did not complete, and the cause is unknown (Turso only).
    ///
    /// A lock of another connection is the usual cause, but the engine reports I/O errors, failed
    /// syncs and corruption in the same way. So this says nothing about the data: do not assume that
    /// commits are durable, or that the write-ahead log or the database file holds all of them.
    ///
    /// The connection is still open. Do not close it again: after a failed sync, a second
    /// checkpoint can truncate a log that holds the only durable copy of commits. For the same
    /// reason, dropping this connection is not enough while the process has another handle to the
    /// file. A new connection then shares the engine's state with that handle. Only after every
    /// handle to the file is dropped does the next open read the log from disk again.
    ///
    /// This is not the only error with that risk. The engine reports some failures of the same
    /// checkpoint as an error of its own, such as `CheckpointFailed`, and [`Database::close`] returns
    /// those as `DatabaseError::Turso`. Treat them in the same way.
    #[error("WAL checkpoint did not complete during close")]
    CheckpointIncomplete,
    /// Database operation conflicts with a lock on the same connection/shared cache.
    #[error("Database is locked")]
    Locked,
    /// Database connection has been closed.
    #[error("Database connection is closed")]
    ConnectionClosed,
    /// Query returned no rows when at least one was expected
    #[error("No row")]
    NoRow,
    #[cfg(feature = "schema")]
    /// Schema definition is invalid
    #[error("Invalid schema: {0}")]
    InvalidSchema(String),
    /// Attempted to start a transaction while already in one
    #[error("Already in transaction - nested transactions not supported")]
    AlreadyInTransaction,
    /// Transaction has already been committed
    #[error("Transaction already committed")]
    TransactionCommitted,
    /// Transaction has already been rolled back
    #[error("Transaction already rolled back")]
    TransactionRolledBack,
    /// A statement of the transaction was cancelled, so what the transaction did is unknown.
    /// It can only be rolled back.
    #[error("Transaction interrupted: one of its statements was cancelled, roll it back")]
    TransactionInterrupted,
    /// Transaction failed to start
    #[error("Transaction failed to start")]
    TransactionFailed,
    /// Operation returned unexpected result
    #[error("Unexpected result from operation")]
    UnexpectedResult,
    /// Database backend does not support this data type
    #[error("Unsupported data type: {0}")]
    UnsupportedDataType(String),
    /// Invalid savepoint name (contains invalid characters or empty)
    #[error("Invalid savepoint name: {0}")]
    InvalidSavepointName(String),
    /// Savepoint with this name already exists
    #[error("Savepoint already exists: {0}")]
    SavepointExists(String),
    /// Savepoint not found for rollback/release
    #[error("Savepoint not found: {0}")]
    SavepointNotFound(String),
    /// Raw SQL query execution failed
    #[error("Query failed: {0}")]
    QueryFailed(String),
    /// Foreign key constraint violation
    #[error("Foreign key violation: {0}")]
    ForeignKeyViolation(String),
    /// Invalid query syntax
    #[error("Invalid query: {0}")]
    InvalidQuery(String),
    /// Unsupported operation by backend
    #[error("Unsupported operation: {0}")]
    UnsupportedOperation(String),
    /// `UInt8` value overflow.
    ///
    /// No backend raises this any more: unsigned values are bound in a wider
    /// signed type, so every `u8` fits. Kept so existing matches still compile.
    #[error("UInt8 overflow: value {0} exceeds i8::MAX (127) for this database backend")]
    UInt8Overflow(u8),
    /// `UInt16` value overflow.
    ///
    /// No backend raises this any more: unsigned values are bound in a wider
    /// signed type, so every `u16` fits. Kept so existing matches still compile.
    #[error("UInt16 overflow: value {0} exceeds i16::MAX (32767) for this database backend")]
    UInt16Overflow(u16),
    /// `UInt32` value overflow.
    ///
    /// No backend raises this any more: unsigned values are bound in a wider
    /// signed type, so every `u32` fits. Kept so existing matches still compile.
    #[error("UInt32 overflow: value {0} exceeds i32::MAX (2147483647) for this database backend")]
    UInt32Overflow(u32),
    /// `UInt64` value overflow (value > `i64::MAX` on backends that store
    /// unsigned 64-bit integers as signed 64-bit integers)
    #[error(
        "UInt64 overflow: value {0} exceeds i64::MAX (9223372036854775807) for this database backend"
    )]
    UInt64Overflow(u64),
}

/// Convert a `u64` to the `i64` a signed 64-bit column stores, rejecting
/// values that don't fit instead of silently truncating them.
#[cfg(all(
    feature = "raw-sql",
    any(feature = "sqlite-sqlx", feature = "postgres-sqlx")
))]
pub(crate) fn u64_to_i64(value: u64) -> Result<i64, DatabaseError> {
    i64::try_from(value).map_err(|_| DatabaseError::UInt64Overflow(value))
}

/// Closed SQLite journal policies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqliteJournalMode {
    /// Delete the rollback journal after commit.
    Delete,
    /// Truncate the rollback journal after commit.
    Truncate,
    /// Retain the rollback journal header/file.
    Persist,
    /// Keep rollback data in memory.
    Memory,
    /// Use write-ahead logging.
    Wal,
    /// Disable rollback journaling for disposable data only.
    Off,
}

/// Backend-neutral database failure categories for recovery decisions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseErrorKind {
    /// A competing database operation owns the required lock.
    Busy,
    /// A table or shared-cache lock prevents the operation.
    Locked,
    /// A database constraint rejected the operation.
    Constraint,
    /// The database is corrupt or is not a database file.
    Corrupt,
}

impl DatabaseError {
    /// Classify a database failure without exposing driver types.
    ///
    /// [`Self::CheckpointIncomplete`] has no classification: its cause is unknown, and a caller that
    /// retries busy operations must not close the database again.
    #[allow(clippy::must_use_candidate)] // Option already carries must-use semantics.
    pub const fn classification(&self) -> Option<DatabaseErrorKind> {
        match self {
            Self::Busy => Some(DatabaseErrorKind::Busy),
            Self::Locked => Some(DatabaseErrorKind::Locked),
            Self::ForeignKeyViolation(_) => Some(DatabaseErrorKind::Constraint),
            #[cfg(feature = "sqlite-rusqlite")]
            Self::Rusqlite(rusqlite::RusqliteDatabaseError::Rusqlite(
                ::rusqlite::Error::SqliteFailure(error, _),
            )) => match error.code {
                ::rusqlite::ErrorCode::DatabaseBusy => Some(DatabaseErrorKind::Busy),
                ::rusqlite::ErrorCode::DatabaseLocked => Some(DatabaseErrorKind::Locked),
                ::rusqlite::ErrorCode::ConstraintViolation => Some(DatabaseErrorKind::Constraint),
                ::rusqlite::ErrorCode::DatabaseCorrupt | ::rusqlite::ErrorCode::NotADatabase => {
                    Some(DatabaseErrorKind::Corrupt)
                }
                _ => None,
            },
            #[cfg(feature = "libsql")]
            Self::Libsql(libsql::LibsqlDatabaseError::Server { kind, .. }) => *kind,
            #[cfg(feature = "mssql")]
            Self::Mssql(error) => error.kind(),
            #[cfg(feature = "oracle")]
            Self::Oracle(error) => error.kind(),
            _ => None,
        }
    }

    /// Checks if this error is a database connection error
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn is_connection_error(&self) -> bool {
        match &self {
            Self::ConnectionClosed => true,
            #[cfg(feature = "postgres-sqlx")]
            Self::PostgresSqlx(sqlx::postgres::SqlxDatabaseError::Sqlx(::sqlx::Error::Io(
                _io_err,
            ))) => true,
            #[cfg(feature = "mysql-sqlx")]
            Self::MysqlSqlx(sqlx::mysql::SqlxDatabaseError::Sqlx(::sqlx::Error::Io(_io_err))) => {
                true
            }
            #[cfg(feature = "sqlite-sqlx")]
            Self::SqliteSqlx(sqlx::sqlite::SqlxDatabaseError::Sqlx(::sqlx::Error::Io(_io_err))) => {
                true
            }
            #[cfg(feature = "postgres-raw")]
            Self::Postgres(postgres::postgres::PostgresDatabaseError::Postgres(pg_err)) => {
                pg_err.to_string().as_str() == "connection closed"
            }
            #[cfg(feature = "sqlite-rusqlite")]
            Self::Rusqlite(rusqlite::RusqliteDatabaseError::Rusqlite(
                ::rusqlite::Error::SqliteFailure(_, _),
            )) => true,
            #[cfg(feature = "libsql")]
            Self::Libsql(
                libsql::LibsqlDatabaseError::StreamExpired
                | libsql::LibsqlDatabaseError::StreamLost,
            ) => true,
            #[cfg(feature = "libsql")]
            Self::Libsql(libsql::LibsqlDatabaseError::Http(error)) => {
                error.is_connect() || error.is_timeout()
            }
            #[cfg(feature = "clickhouse")]
            Self::ClickHouse(clickhouse::ClickHouseDatabaseError::Http(error)) => {
                error.is_connect() || error.is_timeout()
            }
            #[cfg(feature = "mssql")]
            Self::Mssql(error) => error.is_connection_error(),
            #[cfg(feature = "oracle")]
            Self::Oracle(error) => error.is_connection_error(),
            _ => false,
        }
    }
}

/// Validate savepoint name follows SQL identifier rules
#[allow(unused)]
pub(crate) fn validate_savepoint_name(name: &str) -> Result<(), DatabaseError> {
    if name.is_empty() {
        return Err(DatabaseError::InvalidSavepointName(
            "Savepoint name cannot be empty".to_string(),
        ));
    }

    // Check for valid SQL identifier characters
    if !name.chars().all(|c| c.is_alphanumeric() || c == '_') {
        return Err(DatabaseError::InvalidSavepointName(format!(
            "Savepoint name '{name}' contains invalid characters"
        )));
    }

    // Check doesn't start with number
    if name.chars().next().is_some_and(char::is_numeric) {
        return Err(DatabaseError::InvalidSavepointName(format!(
            "Savepoint name '{name}' cannot start with a number"
        )));
    }

    Ok(())
}

/// Represents a row of data returned from a database query
///
/// Each row contains named columns with their associated values.
#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    /// Column name-value pairs in this row
    pub columns: Vec<(String, DatabaseValue)>,
}

impl Row {
    /// Gets the value of a column by name
    #[must_use]
    pub fn get(&self, column_name: &str) -> Option<DatabaseValue> {
        self.columns
            .iter()
            .find(|c| c.0 == column_name)
            .map(|c| c.1.clone())
    }

    /// Convenience method to get the "id" column value
    #[must_use]
    pub fn id(&self) -> Option<DatabaseValue> {
        self.get("id")
    }
}

/// Core database abstraction trait providing unified interface across database backends
///
/// This trait defines the complete API for database operations including querying,
/// inserting, updating, deleting, and schema management. It is implemented by all
/// database backends (`SQLite`, `PostgreSQL`, `MySQL`, Turso) to provide a consistent
/// interface regardless of the underlying database.
///
/// # Query Builders
///
/// The trait provides builder methods for constructing type-safe SQL queries:
/// * [`select`](Database::select) - Build SELECT queries
/// * [`insert`](Database::insert) - Build INSERT statements
/// * [`update`](Database::update) - Build UPDATE statements
/// * [`delete`](Database::delete) - Build DELETE statements
/// * [`upsert`](Database::upsert) - Build UPSERT statements
///
/// # Schema Operations
///
/// When the `schema` feature is enabled, the trait also provides schema management:
/// * [`create_table`](Database::create_table) - Create new tables
/// * [`drop_table`](Database::drop_table) - Drop tables
/// * [`create_index`](Database::create_index) - Create indexes
/// * [`drop_index`](Database::drop_index) - Drop indexes
/// * [`alter_table`](Database::alter_table) - Alter table structure
///
/// # Transactions
///
/// Use [`begin_transaction`](Database::begin_transaction) to create isolated
/// transaction contexts for atomic operations.
///
/// # Example
///
/// ```rust,ignore
/// use switchy_database::{Database, DatabaseError};
///
/// async fn example(db: &dyn Database) -> Result<(), DatabaseError> {
///     // Query with builder
///     let users = db.select("users")
///         .columns(&["id", "name"])
///         .execute(db)
///         .await?;
///
///     // Insert data
///     let row = db.insert("users")
///         .value("name", "Alice")
///         .execute(db)
///         .await?;
///
///     // Start transaction
///     let tx = db.begin_transaction().await?;
///     tx.update("users")
///         .value("active", true)
///         .execute(&*tx)
///         .await?;
///     tx.commit().await?;
///
///     Ok(())
/// }
/// ```
#[async_trait]
#[cfg_attr(
    not(feature = "raw-sql"),
    doc = r#"
Caller-supplied SQL is excluded without `raw-sql`:

```compile_fail
use switchy_database::Database;
async fn raw(db: &dyn Database) {
    db.exec_raw("DELETE FROM items").await.unwrap();
}
```

```compile_fail
use switchy_database::Database;
async fn raw(db: &dyn Database) {
    db.query_raw_params("SELECT ?", &[]).await.unwrap();
}
```

```compile_fail
use switchy_database::query::literal;
```

```compile_fail
use switchy_database::Executable;
fn require<T: Executable>(_: T) {}
require("DELETE FROM items");
```
"#
)]
pub trait Database: Send + Sync + std::fmt::Debug {
    /// Install a finite observation within an owned transaction.
    /// # Errors
    /// Rejects unsupported backends, invalid mappings and conflicting definitions.
    #[cfg(feature = "schema")]
    async fn install_write_observation(
        &self,
        _observation: &crate::schema::write_guard::WriteObservation,
    ) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "typed write observations".into(),
        ))
    }

    /// Verify an exact persistent observation without changing schema.
    /// # Errors
    /// Rejects unsupported backends, invalid definitions and storage failures.
    #[cfg(feature = "schema")]
    async fn verify_write_observation(
        &self,
        _observation: &crate::schema::write_guard::WriteObservation,
    ) -> Result<bool, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "typed write observations".into(),
        ))
    }

    /// Verify observations incrementally; each metadata read is bounded.
    /// # Errors
    /// Rejects unsupported backends, invalid definitions and storage failures.
    #[cfg(feature = "schema")]
    async fn verify_write_observations(
        &self,
        observations: &[crate::schema::write_guard::WriteObservation],
    ) -> Result<bool, DatabaseError> {
        for observation in observations {
            if !self.verify_write_observation(observation).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Install an exact finite write guard within an owned transaction.
    /// # Errors
    /// Rejects unsupported backends, invalid definitions and conflicting schema state.
    #[cfg(feature = "schema")]
    async fn install_write_guard(
        &self,
        _guard: &crate::schema::write_guard::WriteGuard,
    ) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "typed write guards".into(),
        ))
    }

    /// Verify the exact versioned definition of a persistent write guard.
    /// # Errors
    /// Rejects unsupported backends, invalid definitions and database failures.
    #[cfg(feature = "schema")]
    async fn verify_write_guard(
        &self,
        _guard: &crate::schema::write_guard::WriteGuard,
    ) -> Result<bool, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "typed write guards".into(),
        ))
    }

    /// Verify a set of exact persistent guards; backends may batch metadata reads.
    /// # Errors
    /// Rejects unsupported backends, invalid definitions and database failures.
    #[cfg(feature = "schema")]
    async fn verify_write_guards(
        &self,
        guards: &[crate::schema::write_guard::WriteGuard],
    ) -> Result<bool, DatabaseError> {
        for guard in guards {
            if !self.verify_write_guard(guard).await? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Creates a SELECT query builder for the specified table
    fn select<'a>(&self, table_name: &'a str) -> SelectQuery<'a> {
        query::select(table_name)
    }
    /// Creates an UPDATE statement builder for the specified table
    fn update<'a>(&self, table_name: &'a str) -> UpdateStatement<'a> {
        query::update(table_name)
    }
    /// Creates an INSERT statement builder for the specified table
    fn insert<'a>(&self, table_name: &'a str) -> InsertStatement<'a> {
        query::insert(table_name)
    }
    /// Creates an UPSERT statement builder for the specified table
    fn upsert<'a>(&self, table_name: &'a str) -> UpsertStatement<'a> {
        query::upsert(table_name)
    }
    /// Creates an UPSERT statement builder that returns first result for the specified table
    fn upsert_first<'a>(&self, table_name: &'a str) -> UpsertStatement<'a> {
        query::upsert(table_name)
    }
    /// Creates a multi-row UPSERT statement builder for the specified table
    fn upsert_multi<'a>(&self, table_name: &'a str) -> UpsertMultiStatement<'a> {
        query::upsert_multi(table_name)
    }
    /// Creates a DELETE statement builder for the specified table
    fn delete<'a>(&self, table_name: &'a str) -> DeleteStatement<'a> {
        query::delete(table_name)
    }

    #[cfg(feature = "schema")]
    /// Creates a CREATE TABLE statement builder for the specified table name
    fn create_table<'a>(&self, table_name: &'a str) -> schema::CreateTableStatement<'a> {
        schema::create_table(table_name)
    }

    #[cfg(feature = "schema")]
    /// Creates a DROP TABLE statement builder for the specified table name
    fn drop_table<'a>(&self, table_name: &'a str) -> schema::DropTableStatement<'a> {
        schema::drop_table(table_name)
    }

    #[cfg(feature = "schema")]
    /// Creates a CREATE INDEX statement builder for the specified index name
    fn create_index<'a>(&self, index_name: &'a str) -> schema::CreateIndexStatement<'a> {
        schema::create_index(index_name)
    }

    #[cfg(feature = "schema")]
    /// Creates a DROP INDEX statement builder for the specified index and table
    fn drop_index<'a>(
        &self,
        index_name: &'a str,
        table_name: &'a str,
    ) -> schema::DropIndexStatement<'a> {
        schema::drop_index(index_name, table_name)
    }

    #[cfg(feature = "schema")]
    /// Creates an ALTER TABLE statement builder for the specified table name
    fn alter_table<'a>(&self, table_name: &'a str) -> schema::AlterTableStatement<'a> {
        schema::alter_table(table_name)
    }

    /// Executes a SELECT query and returns all matching rows
    ///
    /// # Errors
    ///
    /// * If the query execution fails
    /// * If there are connection errors
    async fn query(&self, query: &SelectQuery<'_>) -> Result<Vec<Row>, DatabaseError>;

    /// Executes a SELECT query and returns the first matching row, if any
    ///
    /// # Errors
    ///
    /// * If the query execution fails
    /// * If there are connection errors
    async fn query_first(&self, query: &SelectQuery<'_>) -> Result<Option<Row>, DatabaseError>;

    /// Executes a SELECT query and streams its rows instead of collecting them
    ///
    /// Use this for result sets too large to hold in memory at once. Rows come
    /// in the same order [`query`](Self::query) would return them.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`SQLite` (sqlx), `PostgreSQL` (sqlx and raw)**: rows are read from the
    ///   database as the stream is polled. The stream holds its connection
    ///   until it ends or is dropped, so finish or drop it before running
    ///   other statements on the same handle.
    /// * **`SQLite` (rusqlite)**: the statement is stepped on its own thread,
    ///   which holds the connection and reads a few rows ahead of the
    ///   consumer. Dropping the stream interrupts the statement and releases
    ///   the connection before the drop returns.
    /// * **Every other backend**: the query runs on the first poll and its rows
    ///   are handed out one at a time, so memory use matches
    ///   [`query`](Self::query).
    ///
    /// # Errors
    ///
    /// The stream yields an error, then ends:
    ///
    /// * If the query execution fails
    /// * If there are connection errors
    /// * If a row cannot be decoded
    fn query_stream<'a>(&'a self, query: &'a SelectQuery<'a>) -> stream::RowStream<'a> {
        stream::collected(self.query(query))
    }

    /// Executes an UPDATE statement and returns all affected rows
    ///
    /// # Errors
    ///
    /// * If the update execution fails
    /// * If there are connection errors
    /// Execute an update without materializing returned payloads.
    ///
    /// # Errors
    /// Returns unsupported for backends without affected-row support, or an execution error.
    async fn exec_update_count(
        &self,
        _statement: &UpdateStatement<'_>,
    ) -> Result<u64, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "affected-row update".into(),
        ))
    }

    /// Execute a delete without materializing returned payloads.
    ///
    /// # Errors
    /// Returns unsupported for backends without affected-row support, or an execution error.
    async fn exec_delete_count(
        &self,
        _statement: &DeleteStatement<'_>,
    ) -> Result<u64, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "affected-row delete".into(),
        ))
    }

    async fn exec_update(&self, statement: &UpdateStatement<'_>)
    -> Result<Vec<Row>, DatabaseError>;

    /// Executes an UPDATE statement and returns the first affected row, if any
    ///
    /// # Errors
    ///
    /// * If the update execution fails
    /// * If there are connection errors
    async fn exec_update_first(
        &self,
        statement: &UpdateStatement<'_>,
    ) -> Result<Option<Row>, DatabaseError>;

    /// Executes an INSERT statement and returns the inserted row
    ///
    /// # Errors
    ///
    /// * If the insert execution fails
    /// * If there are connection errors
    /// * If no row was inserted
    async fn exec_insert(&self, statement: &InsertStatement<'_>) -> Result<Row, DatabaseError>;

    /// Executes an UPSERT statement and returns all affected rows
    ///
    /// # Errors
    ///
    /// * If the upsert execution fails
    /// * If there are connection errors
    async fn exec_upsert(&self, statement: &UpsertStatement<'_>)
    -> Result<Vec<Row>, DatabaseError>;

    /// Executes an UPSERT statement and returns the first affected row
    ///
    /// # Errors
    ///
    /// * If the upsert execution fails
    /// * If there are connection errors
    /// * If no row was affected
    async fn exec_upsert_first(
        &self,
        statement: &UpsertStatement<'_>,
    ) -> Result<Row, DatabaseError>;

    /// Executes a multi-row UPSERT statement and returns all affected rows
    ///
    /// # Errors
    ///
    /// * If the upsert execution fails
    /// * If there are connection errors
    async fn exec_upsert_multi(
        &self,
        statement: &UpsertMultiStatement<'_>,
    ) -> Result<Vec<Row>, DatabaseError>;

    /// Executes a DELETE statement and returns all deleted rows
    ///
    /// # Errors
    ///
    /// * If the delete execution fails
    /// * If there are connection errors
    async fn exec_delete(&self, statement: &DeleteStatement<'_>)
    -> Result<Vec<Row>, DatabaseError>;

    /// Executes a DELETE statement and returns the first deleted row, if any
    ///
    /// # Errors
    ///
    /// * If the delete execution fails
    /// * If there are connection errors
    async fn exec_delete_first(
        &self,
        statement: &DeleteStatement<'_>,
    ) -> Result<Option<Row>, DatabaseError>;

    /// Executes a raw SQL statement without returning results
    ///
    /// # Schema Modifications
    ///
    /// If you use `exec_raw` to execute schema-modifying statements (like `ALTER TABLE`,
    /// `CREATE TABLE`, `DROP TABLE`), you should call
    /// [`clear_connection_cache`](Self::clear_connection_cache) afterward to ensure
    /// subsequent queries see the updated schema:
    ///
    /// ```rust,ignore
    /// db.exec_raw("ALTER TABLE users ADD COLUMN bio TEXT").await?;
    /// db.clear_connection_cache().await;
    /// ```
    ///
    /// The typed schema methods ([`exec_alter_table`](Self::exec_alter_table),
    /// [`exec_create_table`](Self::exec_create_table), etc.) handle this automatically.
    ///
    /// # Errors
    ///
    /// * If the backend does not implement raw SQL (`DatabaseError::UnsupportedOperation`)
    /// * If the statement execution fails
    /// * If there are connection errors
    #[cfg(feature = "raw-sql")]
    async fn exec_raw(&self, _statement: &str) -> Result<(), DatabaseError> {
        // A default (like the `_params` variants) keeps wrapper databases that
        // gate raw SQL on their own feature compiling when another crate
        // enables `raw-sql` on this one.
        Err(DatabaseError::UnsupportedOperation(
            "exec_raw not implemented for this backend".to_string(),
        ))
    }

    /// Samples `SQLite` change counters on one persistent connection without writes.
    /// Callers must retain their own connection identity and exclude concurrent local
    /// operations when using the result as an optimistic publication fence.
    ///
    /// # Errors
    /// * Unsupported backends and multi-connection handles reject this operation.
    /// * Closed or exclusively leased connections return closed or busy errors.
    async fn sqlite_change_observation(&self) -> Result<SqliteChangeObservation, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "connection-affine SQLite change observation".into(),
        ))
    }

    /// Checks connection availability without changing database contents.
    ///
    /// # Errors
    /// Returns an execution error or unsupported for backends without this capability.
    async fn check_connection(&self) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "connection check".into(),
        ))
    }

    /// Runs `SQLite`'s full integrity check. Each returned row contains an `integrity_check`
    /// text value; `ok` is success, other values describe corruption.
    /// This explicit maintenance operation may scan the entire database.
    ///
    /// # Errors
    /// Returns an execution error or unsupported on other backends.
    async fn sqlite_integrity_check(&self) -> Result<Vec<Row>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite integrity check".into(),
        ))
    }

    /// Checks `SQLite` foreign keys, returning one row per violation (`table`, `rowid`,
    /// `parent`, `fkid`). An empty result means no violations.
    ///
    /// # Errors
    /// Returns an execution error or unsupported on other backends.
    async fn sqlite_foreign_key_check(&self) -> Result<Vec<Row>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite foreign key check".into(),
        ))
    }

    /// Requests a truncating `SQLite` WAL checkpoint. Returned `busy`, `log` and
    /// `checkpointed` columns preserve `SQLite`'s checkpoint outcome, including busy status.
    ///
    /// # Errors
    /// Returns an execution error or unsupported on other backends.
    async fn sqlite_checkpoint_truncate(&self) -> Result<Vec<Row>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite checkpoint".into(),
        ))
    }

    #[cfg(feature = "schema")]
    /// Install a structured persistent trigger guard.
    ///
    /// # Errors
    /// * Returns invalid schema, backend errors, or unsupported operation.
    async fn exec_create_trigger(
        &self,
        _statement: &schema::CreateTriggerStatement,
    ) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation("Typed triggers".into()))
    }

    #[cfg(feature = "schema")]
    /// Check whether an exact trigger name exists.
    ///
    /// # Errors
    /// * Returns backend errors or unsupported operation.
    async fn trigger_exists(&self, _name: &str) -> Result<bool, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "Trigger metadata".into(),
        ))
    }

    #[cfg(feature = "schema")]
    /// Drop an exact trigger name, optionally accepting its absence.
    ///
    /// # Errors
    /// * Returns backend errors or unsupported operation.
    async fn drop_trigger(&self, _name: &str, _if_exists: bool) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation("Drop trigger".into()))
    }

    #[cfg(feature = "schema")]
    /// Relax an INTEGER column's NOT NULL constraint on this exact SQLite connection.
    ///
    /// # Errors
    /// * Returns unsupported for other backends or multi-connection owners.
    /// * Returns schema/driver errors when safe reconstruction cannot preserve dependencies.
    async fn sqlite_relax_integer_nullability(
        &self,
        _table: &str,
        _column: &str,
    ) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite integer nullability".into(),
        ))
    }

    #[cfg(feature = "sqlite-test-fixtures")]
    /// Toggle CHECK enforcement for intentionally damaged SQLite fixtures.
    ///
    /// # Errors
    /// * Returns unsupported or backend configuration failures.
    async fn sqlite_ignore_check_constraints(&self, _ignore: bool) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite fixture CHECK enforcement".into(),
        ))
    }

    /// Defer foreign-key checks on an active SQLite transaction.
    ///
    /// # Errors
    /// * Rejects autocommit connections, unsupported backends or configuration failures.
    async fn sqlite_defer_foreign_keys(&self, _defer: bool) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite deferred foreign keys".into(),
        ))
    }

    /// Toggle foreign-key enforcement outside a transaction on the same owner connection.
    ///
    /// # Errors
    /// * Rejects active transactions, pooled owners or configuration failures.
    async fn sqlite_foreign_keys(&self, _enabled: bool) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite foreign-key enforcement".into(),
        ))
    }

    /// Observe transaction state on this exact SQLite connection.
    ///
    /// # Errors
    /// * Returns unsupported for pooled owners or other backends, or closed-connection errors.
    async fn sqlite_is_autocommit(&self) -> Result<bool, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite autocommit observation".into(),
        ))
    }

    /// Set an exact SQLite journal policy outside a transaction.
    ///
    /// # Errors
    /// * Rejects pooled owners, active transactions, unsuccessful mode changes or backend failures.
    async fn sqlite_journal_mode(&self, _mode: SqliteJournalMode) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite journal mode".into(),
        ))
    }

    /// Set the SQLite busy timeout on this exact connection.
    ///
    /// # Errors
    /// * Returns unsupported for pooled owners/other backends or configuration failures.
    async fn sqlite_set_busy_timeout(
        &self,
        _timeout: std::time::Duration,
    ) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite busy timeout".into(),
        ))
    }

    /// Execute a structured INSERT without decoding its returned rows.
    ///
    /// Constraint failures are preserved; triggers that ignore insertion return zero.
    ///
    /// # Errors
    /// * Returns unsupported or constraint/execution failures.
    async fn exec_insert_count(
        &self,
        _statement: &InsertStatement<'_>,
    ) -> Result<u64, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "INSERT row count".into(),
        ))
    }

    /// Execute a targeted conflict-ignoring INSERT atomically with an affected-row count.
    ///
    /// # Errors
    /// * Returns unsupported or constraint/execution failures.
    async fn exec_insert_conflict_count(
        &self,
        _statement: &query::InsertConflictStatement<'_>,
    ) -> Result<u64, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "Targeted INSERT conflict handling".into(),
        ))
    }

    /// Prepare a structured SELECT without stepping it or reading any rows.
    ///
    /// # Errors
    /// * Returns planner/preparation errors or unsupported operation.
    async fn validate_select(&self, _query: &SelectQuery<'_>) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "Prepare-only selection".into(),
        ))
    }

    /// Copy the main `SQLite` database using this handle's exact connection.
    ///
    /// A pooled handle must contain exactly one connection; a transaction uses its
    /// leased connection. The caller owns destination confinement and retention.
    /// No alternate source connection is opened to bypass a transaction or lock.
    ///
    /// # Errors
    /// * Returns unsupported for backends without online backup or pooled handles.
    /// * Returns driver errors for locking, active write transactions, or destination failures.
    async fn sqlite_backup_to(&self, _destination: &std::path::Path) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite online backup".into(),
        ))
    }

    /// Configures `SQLite` temporary storage in memory on this connection.
    /// Call before creating temporary objects and use a single-connection handle.
    ///
    /// # Errors
    /// Returns an execution error or unsupported on other backends.
    async fn sqlite_temp_store_memory(&self) -> Result<(), DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "SQLite temporary storage".into(),
        ))
    }

    /// Initiates graceful backend-specific connection shutdown.
    ///
    /// Implementations with stateful connections should override this method. Calling close more
    /// than once must be safe, and successful close makes later operations fail as closed.
    ///
    /// # Errors
    ///
    /// * If shutdown cannot be initiated
    fn trigger_close(&self) -> Result<(), DatabaseError> {
        Ok(())
    }

    /// Completes graceful backend-specific connection shutdown.
    ///
    /// Calling this method again after it succeeded must be safe, and later operations should fail
    /// with a closed-connection error. Backends may flush or checkpoint as part of their normal
    /// close semantics.
    ///
    /// On Turso, do not call it again after any error. [`DatabaseError::CheckpointIncomplete`] is one
    /// of them, but other errors of the checkpoint carry the same risk: a second checkpoint can
    /// truncate the only durable copy of commits. Drop every handle to the file instead.
    ///
    /// # Errors
    ///
    /// * If the close operation fails
    /// * [`DatabaseError::CheckpointIncomplete`] if the final checkpoint did not complete (Turso
    ///   only)
    async fn close(&self) -> Result<(), DatabaseError> {
        self.trigger_close()
    }

    #[cfg(feature = "schema")]
    /// Executes a CREATE TABLE statement
    ///
    /// # Errors
    ///
    /// * If the table creation fails
    /// * If the table already exists
    /// * If there are connection errors
    async fn exec_create_table(
        &self,
        statement: &schema::CreateTableStatement<'_>,
    ) -> Result<(), DatabaseError>;

    #[cfg(feature = "schema")]
    /// Executes a DROP TABLE statement
    ///
    /// # Errors
    ///
    /// * If the table drop fails
    /// * If the table doesn't exist
    /// * If there are connection errors
    async fn exec_drop_table(
        &self,
        statement: &schema::DropTableStatement<'_>,
    ) -> Result<(), DatabaseError>;

    #[cfg(feature = "schema")]
    /// Executes a CREATE INDEX statement
    ///
    /// # Errors
    ///
    /// * If the index creation fails
    /// * If the index already exists
    /// * If there are connection errors
    async fn exec_create_index(
        &self,
        statement: &schema::CreateIndexStatement<'_>,
    ) -> Result<(), DatabaseError>;

    #[cfg(feature = "schema")]
    /// Executes a DROP INDEX statement
    ///
    /// # Errors
    ///
    /// * If the index drop fails
    /// * If the index doesn't exist
    /// * If there are connection errors
    async fn exec_drop_index(
        &self,
        statement: &schema::DropIndexStatement<'_>,
    ) -> Result<(), DatabaseError>;

    #[cfg(feature = "schema")]
    /// Executes an ALTER TABLE statement
    ///
    /// # Errors
    ///
    /// * If the alter table operation fails
    /// * If the table doesn't exist
    /// * If there are connection errors
    async fn exec_alter_table(
        &self,
        statement: &schema::AlterTableStatement<'_>,
    ) -> Result<(), DatabaseError>;

    /// Check if a table exists in the database
    ///
    /// This method queries the appropriate system catalog for each database backend:
    /// - **SQLite**: Queries `sqlite_master` table for table existence
    /// - **PostgreSQL**: Queries the catalog for the connection's default schema (`current_schema()`)
    /// - **MySQL**: Queries `information_schema.tables` for current database
    ///
    /// # Backend-Specific Behavior
    ///
    /// - **PostgreSQL**: Only searches the default schema; use [`get_relation_info`](Self::get_relation_info) for others
    /// - **MySQL**: Uses `DATABASE()` function to limit to current database
    /// - **SQLite**: Searches all attached databases
    ///
    /// # Errors
    ///
    /// * If the database query fails
    #[cfg(feature = "schema")]
    async fn table_exists(&self, table_name: &str) -> Result<bool, DatabaseError>;

    /// Get a list of all table names in the database
    ///
    /// This method enumerates all user tables in the database, excluding system tables
    /// and other database objects like views, indexes, or sequences.
    ///
    /// # Backend-Specific Behavior
    ///
    /// - **`SQLite`**: Queries `sqlite_master` table, excludes tables starting with `sqlite_`
    /// - **`PostgreSQL`**: Queries tables in the default schema (`current_schema()`)
    /// - **`MySQL`**: Queries `information_schema.tables` for the current database
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * If there are permission issues accessing system catalogs
    #[cfg(feature = "schema")]
    async fn list_tables(&self) -> Result<Vec<String>, DatabaseError>;

    /// Get complete information about a table including columns, indexes, and foreign keys
    ///
    /// Returns `None` if the table doesn't exist. Provides comprehensive metadata including:
    /// - All column information with data types, constraints, and defaults
    /// - All indexes with column lists and uniqueness constraints
    /// - All foreign key relationships with referential actions
    ///
    /// # Data Type Mappings
    ///
    /// Each backend maps its native types to our common [`schema::DataType`] enum:
    ///
    /// | Common Type | SQLite | `PostgreSQL` | `MySQL` |
    /// |-------------|---------|------------|-------|
    /// | `BigInt` | `INTEGER` | `BIGINT`, `INT8` | `BIGINT` |
    /// | `Int` | - | `INTEGER`, `INT4` | `INT`, `INTEGER`, `MEDIUMINT` |
    /// | `SmallInt` | - | `SMALLINT`, `INT2` | `TINYINT`, `SMALLINT` |
    /// | `Text` | `TEXT` | `TEXT` | `TEXT`, `TINYTEXT`, `MEDIUMTEXT`, `LONGTEXT` |
    /// | `VarChar(n)` | - | `VARCHAR(n)` | `VARCHAR(n)`, `CHAR(n)` |
    /// | `Bool` | `BOOLEAN` | `BOOLEAN`, `BOOL` | `BOOLEAN`, `BOOL` |
    /// | `Real` | - | `REAL`, `FLOAT4` | `FLOAT` |
    /// | `Double` | `REAL` | `DOUBLE PRECISION`, `FLOAT8` | `DOUBLE`, `REAL` |
    /// | `DateTime` | - | `TIMESTAMP` (without time zone) | `DATETIME`, `TIMESTAMP`, `DATE`, `TIME` |
    /// | `Decimal(p,s)` | - | `NUMERIC`, `DECIMAL` | `DECIMAL`, `NUMERIC` |
    ///
    /// # Limitations
    ///
    /// - **Computed/Generated Columns**: Reported via [`schema::ColumnInfo::generated`],
    ///   with the expression in [`schema::ColumnInfo::generation_expression`]
    ///   where the backend's catalog reports it
    /// - **Complex Default Values**: Function calls and expressions may not parse correctly
    /// - **Custom Types**: Types without a matching variant map to [`schema::DataType::Custom`];
    ///   [`schema::ColumnInfo::native_type`] always has the exact native type name
    /// - **Views**: Only tables in the default schema; use [`get_relation_info`](Self::get_relation_info) for views and other schemas
    /// - **Auto-increment Detection**: Limited implementation (`SQLite` requires additional parsing)
    ///
    /// # Errors
    ///
    /// * If the database query fails
    #[cfg(feature = "schema")]
    async fn get_table_info(
        &self,
        table_name: &str,
    ) -> Result<Option<schema::TableInfo>, DatabaseError>;

    /// Get all columns for a table
    ///
    /// Returns an empty Vec if the table doesn't exist. This is a lighter-weight alternative
    /// to [`get_table_info`](Self::get_table_info) when you only need column information.
    ///
    /// # Column Information Provided
    ///
    /// Each [`schema::ColumnInfo`] includes:
    /// - **name**: Column name as stored in database
    /// - **`data_type`**: Mapped to common [`schema::DataType`] enum (see [`get_table_info`](Self::get_table_info) for mapping table)
    /// - **nullable**: Whether column allows NULL values
    /// - **`is_primary_key`**: Whether column is part of primary key
    /// - **`auto_increment`**: Whether column has auto-increment behavior (limited detection)
    /// - **`default_value`**: Parsed default value as [`DatabaseValue`] (where possible)
    /// - **`ordinal_position`**: 1-based position of column in table definition
    /// - **`native_type`**: Exact native type name
    /// - **`enum_values`**: Allowed labels for enum-typed columns (`PostgreSQL`, `MySQL`, `DuckDB`)
    /// - **`generated`**: Whether (and how) the column is a generated/computed column
    /// - **`default_text`**: The default as the server's catalog reports it
    /// - **`generation_expression`**, **`on_update`**, **`unsigned`**,
    ///   **`character_set`**, **`collation`**: Further column details where the
    ///   backend reports them (see [`schema::ColumnInfo`])
    ///
    /// # Backend-Specific Parsing
    ///
    /// - **`SQLite`**: Uses `PRAGMA table_xinfo()` (includes generated columns), limited
    ///   auto-increment detection
    /// - **`PostgreSQL`**: Queries `information_schema.columns` with type casting awareness
    /// - **`MySQL`**: Queries `information_schema.columns` with `EXTRA` field for auto-increment
    ///
    /// # Errors
    ///
    /// * If the database query fails
    #[cfg(feature = "schema")]
    async fn get_table_columns(
        &self,
        table_name: &str,
    ) -> Result<Vec<schema::ColumnInfo>, DatabaseError>;

    /// Check if a column exists in a table
    ///
    /// This is a convenience method that's more efficient than getting all columns
    /// when you only need to check for existence of a specific column.
    ///
    /// # Implementation Details
    ///
    /// - **`SQLite`**: Uses `PRAGMA table_xinfo()` and searches results
    /// - **`PostgreSQL`**: Queries `information_schema.columns` with column name filter
    /// - **`MySQL`**: Queries `information_schema.columns` with column name filter
    ///
    /// Returns `false` if either the table or column doesn't exist.
    ///
    /// # Errors
    ///
    /// * If the database query fails (but not if table/column doesn't exist)
    #[cfg(feature = "schema")]
    async fn column_exists(
        &self,
        table_name: &str,
        column_name: &str,
    ) -> Result<bool, DatabaseError>;

    /// List the schemas (namespaces) visible to the current connection
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_namespace`; `pg_catalog`, `information_schema` and
    ///   `pg_toast*`/`pg_temp*` are system schemas; the default is `current_schema()`
    /// * **`MySQL`**: `information_schema.schemata`; `mysql`, `sys`,
    ///   `performance_schema` and `information_schema` are system schemas; the
    ///   default is `DATABASE()`
    /// * **`SQLite`/Turso**: `PRAGMA database_list`; `main` is the default and
    ///   `temp` is reported as a system schema
    /// * **`DuckDB`**: `information_schema.schemata` of the current catalog
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot enumerate schemas
    #[cfg(feature = "schema")]
    async fn list_schemas(&self) -> Result<Vec<schema::SchemaInfo>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation("list_schemas".into()))
    }

    /// List the databases (catalogs) available on the server the connection
    /// is attached to, so a client can offer to open another one
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_database` rows that allow connections and are not
    ///   templates; the current database is `current_database()`; no database is
    ///   reported as a system database
    /// * **`MySQL`**: `information_schema.schemata`; the current database is
    ///   `DATABASE()`; `information_schema`, `mysql`, `performance_schema` and
    ///   `sys` are system databases
    /// * **`SQLite`/Turso**: `PRAGMA database_list` (attached database files);
    ///   `main` is current and `temp` is a system database
    /// * **`DuckDB`**: `duckdb_databases()`; internal catalogs (`system`, `temp`)
    ///   are system databases
    ///
    /// The default implementation returns `DatabaseError::UnsupportedOperation`,
    /// since there is no backend-independent way to enumerate databases.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot enumerate databases
    #[cfg(feature = "schema")]
    async fn list_databases(&self) -> Result<Vec<schema::DatabaseInfo>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation("list_databases".into()))
    }

    /// Planner statistics of the tables in a schema
    ///
    /// `schema` of `None` means the connection's default schema. Reads only
    /// catalog and activity statistics, never the tables themselves. Backends
    /// that track nothing useful return an empty list (the default), and so
    /// may transactions, so call this outside one.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    #[cfg(feature = "schema")]
    async fn list_relation_statistics(
        &self,
        _schema: Option<&str>,
    ) -> Result<Vec<schema::RelationStatistics>, DatabaseError> {
        Ok(Vec::new())
    }

    /// List tables, views and other relations in a schema
    ///
    /// `schema` of `None` means the connection's default schema. Includes
    /// tables, views, materialized views and foreign tables where the backend
    /// supports them. `estimated_rows` is populated from cheap catalog
    /// statistics only (never a `COUNT(*)`) and may be stale or `None`.
    ///
    /// The default implementation only supports the default schema and
    /// reports [`list_tables`](Self::list_tables) as plain tables.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot list the requested schema
    #[cfg(feature = "schema")]
    async fn list_relations(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<schema::RelationSummary>, DatabaseError> {
        if schema.is_some() {
            return Err(DatabaseError::UnsupportedOperation(
                "list_relations for a non-default schema".into(),
            ));
        }
        Ok(self
            .list_tables()
            .await?
            .into_iter()
            .map(|name| schema::RelationSummary {
                schema: None,
                name,
                kind: schema::RelationKind::Table,
                comment: None,
                estimated_rows: None,
            })
            .collect())
    }

    /// List functions and procedures: those in `schema`, or with `None` the
    /// ones visible by default (the search path, the current database, or all
    /// functions where the backend has no per-schema functions).
    ///
    /// Built-in functions are included where the backend's catalog lists them
    /// (`PostgreSQL`, `SQLite`, `DuckDB`); `MySQL` lists stored routines only.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot list routines
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_routines(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<schema::RoutineInfo>, DatabaseError> {
        let _ = schema;
        Err(DatabaseError::UnsupportedOperation("list_routines".into()))
    }

    /// List the triggers on tables and views in `schema`, or in the default
    /// schema with `None` (see [`schema::objects`] for what that is on each
    /// backend). Internal triggers (`PostgreSQL`'s constraint triggers) are
    /// left out.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_trigger`, with each trigger's definition
    /// * **`MySQL`/`MariaDB`**: `information_schema.TRIGGERS`
    /// * **`SQLite`**: `sqlite_master` of the attached database, with each
    ///   trigger's definition (timing and events are read from it)
    /// * **SQL Server**: DML triggers (`sys.triggers`), with definitions
    /// * **Oracle**: `ALL_TRIGGERS`, including schema and database triggers
    ///   (without a table)
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend has no
    ///   triggers it can list (`DuckDB`, `ClickHouse`, Turso)
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_triggers(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<schema::TriggerInfo>, DatabaseError> {
        let _ = schema;
        Err(DatabaseError::UnsupportedOperation("list_triggers".into()))
    }

    /// List the sequences in `schema`, or in the default schema with `None`.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_sequence`, with each sequence's type
    /// * **`MySQL`/`MariaDB`**: `MariaDB`'s (and `TiDB`'s) sequences, listed in
    ///   `information_schema.TABLES`; `MySQL` has none, so the list is empty
    /// * **`DuckDB`**: `duckdb_sequences()` of the current database
    /// * **SQL Server**: `sys.sequences`, with each sequence's type
    /// * **Oracle**: `ALL_SEQUENCES`
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend has no
    ///   sequences (`SQLite`, `ClickHouse`)
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_sequences(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<schema::SequenceInfo>, DatabaseError> {
        let _ = schema;
        Err(DatabaseError::UnsupportedOperation("list_sequences".into()))
    }

    /// List the user-defined types in `schema`, or in the default schema
    /// with `None`.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: enums, domains, ranges, standalone composite
    ///   types, and base types (extension types); not array types,
    ///   multiranges, or the row types of tables
    /// * **`DuckDB`**: `duckdb_types()` without built-in types
    /// * **SQL Server**: alias, table, and CLR types
    /// * **Oracle**: `ALL_TYPES` (object and collection types)
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend has no
    ///   user-defined types (`MySQL`, whose enums are column types, `SQLite`,
    ///   `ClickHouse`)
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_user_types(
        &self,
        schema: Option<&str>,
    ) -> Result<Vec<schema::UserTypeInfo>, DatabaseError> {
        let _ = schema;
        Err(DatabaseError::UnsupportedOperation(
            "list_user_types".into(),
        ))
    }

    /// List the roles and users the connection can see (server-wide, or
    /// the current database's on SQL Server).
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_roles`, with superuser and login flags; the
    ///   `pg_*` roles are built in
    /// * **`MySQL`/`MariaDB`**: the grantees in
    ///   `information_schema.USER_PRIVILEGES` (`'user'@'host'`); those with
    ///   `SUPER` are superusers
    /// * **SQL Server**: the database's principals (users and roles)
    /// * **Oracle**: the roles granted to the user, and `ALL_USERS`
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend has no roles
    ///   (`SQLite`, `DuckDB`)
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_roles(&self) -> Result<Vec<schema::RoleInfo>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation("list_roles".into()))
    }

    /// List foreign keys with every column of composite keys and the schema
    /// of both sides: the keys of one table and the keys that reference it
    /// ([`ForeignKeyScope::Relation`](schema::ForeignKeyScope::Relation)),
    /// or the keys from or to any table of a schema
    /// ([`ForeignKeyScope::Schema`](schema::ForeignKeyScope::Schema)).
    ///
    /// Keys are sorted by referencing schema, table and key name; a key from
    /// a table to itself is listed once. Referential actions are reported as
    /// their SQL keywords (`NO ACTION`, `CASCADE`, `SET NULL`, ...) where
    /// the backend reports them.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL`**: `pg_constraint`, across schemas
    /// * **`MySQL`**: `information_schema.KEY_COLUMN_USAGE`, across databases
    /// * **`SQLite`/libSQL**: `pragma_foreign_key_list`; keys never
    ///   leave their attached database, are named as
    ///   [`ForeignKeyInfo::name`](schema::ForeignKeyInfo::name) describes,
    ///   and keys referencing a primary key implicitly report its columns
    /// * **`DuckDB`**: `duckdb_constraints()`; keys reference tables of their
    ///   own schema, and referential actions aren't reported
    /// * **SQL Server**: `sys.foreign_keys`, across schemas
    /// * **Oracle**: `ALL_CONSTRAINTS`, across schemas (no `ON UPDATE` actions)
    /// * **`ClickHouse`**: no foreign keys; always empty
    /// * **Turso**: the default implementation below, with keys parsed from
    ///   table-level `FOREIGN KEY` clauses of the `CREATE TABLE` text
    ///   (column-level `REFERENCES` clauses aren't reported)
    ///
    /// The default implementation (used by Turso) reads the keys of every
    /// table of the scope's schema through
    /// [`list_relations`](Self::list_relations) and
    /// [`get_relation_info`](Self::get_relation_info), so it finds only the
    /// referencing keys of tables in the relation's own schema.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot list the scope's relations
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn list_foreign_keys(
        &self,
        scope: &schema::ForeignKeyScope,
    ) -> Result<Vec<schema::TableForeignKey>, DatabaseError> {
        let (schema, wanted) = match scope {
            schema::ForeignKeyScope::Relation(relation) => {
                (relation.schema.as_deref(), Some(relation))
            }
            schema::ForeignKeyScope::Schema(schema) => (schema.as_deref(), None),
        };
        let mut keys = Vec::new();
        for relation in self.list_relations(schema).await? {
            if relation.kind.is_view() {
                continue;
            }
            let Some(info) = self.get_relation_info(&relation.relation_ref()).await? else {
                continue;
            };
            let table = schema::RelationRef {
                schema: info.schema.clone().or(relation.schema),
                name: info.name,
            };
            for foreign_key in info.foreign_keys.into_values() {
                let key = schema::TableForeignKey {
                    table: table.clone(),
                    foreign_key,
                };
                let in_scope = wanted.is_none_or(|wanted| {
                    schema::foreign_keys_sql::same_relation(&key.table, wanted)
                        || schema::foreign_keys_sql::same_relation(&key.referenced(), wanted)
                });
                if in_scope {
                    keys.push(key);
                }
            }
        }
        keys.sort_by(|a, b| (&a.table, &a.foreign_key.name).cmp(&(&b.table, &b.foreign_key.name)));
        Ok(keys)
    }

    /// List the foreign keys of other tables (and of `relation` itself, for
    /// self-references) that reference `relation`, in any schema; a
    /// relation without a schema is in the connection's default schema.
    ///
    /// The default implementation keeps the referencing keys of
    /// [`list_foreign_keys`](Self::list_foreign_keys) for the relation.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot list foreign keys
    ///
    /// Available with the `schema` and `raw-sql` features.
    #[cfg(all(feature = "schema", feature = "raw-sql"))]
    async fn get_referencing_foreign_keys(
        &self,
        relation: &schema::RelationRef,
    ) -> Result<Vec<schema::TableForeignKey>, DatabaseError> {
        Ok(self
            .list_foreign_keys(&schema::ForeignKeyScope::Relation(relation.clone()))
            .await?
            .into_iter()
            .filter(|key| schema::foreign_keys_sql::same_relation(&key.referenced(), relation))
            .collect())
    }

    /// Get columns, indexes and foreign keys of a table or view in any schema
    ///
    /// Returns `None` if the relation doesn't exist. Views report their
    /// columns; indexes and foreign keys are empty for relations that can't
    /// have them.
    ///
    /// The default implementation only supports the default schema and
    /// delegates to [`get_table_info`](Self::get_table_info).
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot introspect the requested schema
    #[cfg(feature = "schema")]
    async fn get_relation_info(
        &self,
        relation: &schema::RelationRef,
    ) -> Result<Option<schema::TableInfo>, DatabaseError> {
        if relation.schema.is_some() {
            return Err(DatabaseError::UnsupportedOperation(
                "get_relation_info for a non-default schema".into(),
            ));
        }
        self.get_table_info(&relation.name).await
    }

    /// Get the SQL definition of a view or materialized view
    ///
    /// Returns `None` if the relation doesn't exist or isn't a view.
    ///
    /// # Errors
    ///
    /// * If the database query fails
    /// * `DatabaseError::UnsupportedOperation` if the backend cannot read view definitions
    #[cfg(feature = "schema")]
    async fn get_view_definition(
        &self,
        _relation: &schema::RelationRef,
    ) -> Result<Option<String>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "get_view_definition".into(),
        ))
    }

    /// Execute raw SQL query and return results
    /// Available on both Database and `DatabaseTransaction` traits for flexibility
    ///
    /// # Safety and Scope
    ///
    /// This method is intended for internal framework use only for performance optimization.
    /// Uses string interpolation for simplicity - parameterized queries added in Phase 15.1.5.
    ///
    /// # Backend Support
    ///
    /// Every backend implements this. The default returns
    /// `DatabaseError::UnsupportedOperation`, so wrappers that gate raw SQL behind
    /// their own feature still compile when another crate enables `raw-sql`.
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError::UnsupportedOperation` if not implemented
    /// * Returns `DatabaseError::QueryFailed` if query execution fails
    /// * Returns `DatabaseError::InvalidQuery` for malformed SQL
    #[cfg(feature = "raw-sql")]
    async fn query_raw(&self, _query: &str) -> Result<Vec<Row>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "query_raw not implemented for this backend".to_string(),
        ))
    }

    /// Execute raw SQL with parameters
    /// Parameters are safely bound, preventing SQL injection
    ///
    /// # Parameters Format
    ///
    /// Parameter syntax varies by backend implementation, not just database type:
    /// * rusqlite: Uses ? placeholders (e.g., "SELECT * FROM users WHERE id = ?")
    /// * sqlx-sqlite: Uses ? placeholders (e.g., "SELECT * FROM users WHERE id = ?")
    /// * `PostgreSQL` (both native and sqlx): Uses $1, $2 placeholders (e.g., "SELECT * FROM users WHERE id = $1")
    /// * `MySQL` (sqlx): Uses ? placeholders (e.g., "SELECT * FROM users WHERE id = ?")
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError::UnsupportedOperation` if not implemented
    /// * Returns `DatabaseError::QueryFailed` if execution fails
    /// * Returns `DatabaseError::InvalidQuery` for parameter count mismatch
    #[cfg(feature = "raw-sql")]
    async fn exec_raw_params(
        &self,
        _query: &str,
        _params: &[DatabaseValue],
    ) -> Result<u64, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "exec_raw_params not implemented for this backend".to_string(),
        ))
    }

    /// Query raw SQL with parameters and return results
    ///
    /// # Safety
    ///
    /// Parameters are safely bound by the database driver,
    /// preventing SQL injection attacks.
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError::UnsupportedOperation` if not implemented
    /// * Returns `DatabaseError::QueryFailed` if query fails
    /// * Returns `DatabaseError::InvalidQuery` for parameter count mismatch
    #[cfg(feature = "raw-sql")]
    async fn query_raw_params(
        &self,
        _query: &str,
        _params: &[DatabaseValue],
    ) -> Result<Vec<Row>, DatabaseError> {
        Err(DatabaseError::UnsupportedOperation(
            "query_raw_params not implemented for this backend".to_string(),
        ))
    }

    /// Query raw SQL with parameters and return a positional result set with column metadata
    ///
    /// Column order and duplicate column names are preserved. Backends that
    /// can describe statements populate [`QueryResult::columns`] (including
    /// native type names) even when no rows are returned.
    ///
    /// The default implementation is derived from
    /// [`query_raw_params`](Self::query_raw_params): column names come from the
    /// first row, type names are `None`, and columns are empty when no rows are
    /// returned.
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError::UnsupportedOperation` if not implemented
    /// * Returns `DatabaseError::QueryFailed` if query fails
    /// * Returns `DatabaseError::InvalidQuery` for parameter count mismatch
    #[cfg(feature = "raw-sql")]
    async fn query_raw_result(
        &self,
        query: &str,
        params: &[DatabaseValue],
    ) -> Result<QueryResult, DatabaseError> {
        Ok(QueryResult::from_rows(
            self.query_raw_params(query, params).await?,
        ))
    }

    /// Execute raw SQL with parameters and return every result set it
    /// produces, in order. A statement can return more than one: a batch of
    /// queries, a procedure, or SQL Server's `SET STATISTICS XML ON`, which
    /// adds each statement's actual plan as a set after the statement's own.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **SQL Server**: every result set of the statement
    /// * **Others**: the default implementation, which returns the one set
    ///   [`query_raw_result`](Self::query_raw_result) does
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError::UnsupportedOperation` if not implemented
    /// * Returns `DatabaseError::QueryFailed` if query fails
    /// * Returns `DatabaseError::InvalidQuery` for parameter count mismatch
    #[cfg(feature = "raw-sql")]
    async fn query_raw_results(
        &self,
        query: &str,
        params: &[DatabaseValue],
    ) -> Result<Vec<QueryResult>, DatabaseError> {
        Ok(vec![self.query_raw_result(query, params).await?])
    }

    /// Whether a transaction covers changes to the schema, so that rolling it
    /// back undoes them too
    ///
    /// Not on `MySQL` and Oracle, which commit before and after each of them, nor
    /// on `ClickHouse`, which has no transactions.
    fn has_transactional_ddl(&self) -> bool {
        true
    }

    /// Whether a column of unlimited text can be in an index or a key
    ///
    /// Not on `MySQL`, Oracle and SQL Server. Their columns need a length for that.
    fn can_index_text(&self) -> bool {
        true
    }

    /// Begin a database transaction
    ///
    /// # Errors
    ///
    /// * If transaction creation fails
    /// * If called on a `DatabaseTransaction` (nested transactions not supported)
    /// Begin a transaction with an explicit lock acquisition policy.
    ///
    /// # Errors
    /// Backends reject unsupported modes rather than silently weakening locking.
    async fn begin_transaction_with_mode(
        &self,
        mode: TransactionMode,
    ) -> Result<Box<dyn DatabaseTransaction>, DatabaseError> {
        match mode {
            TransactionMode::Deferred => self.begin_transaction().await,
            TransactionMode::Immediate | TransactionMode::Exclusive => Err(
                DatabaseError::UnsupportedOperation("transaction mode".into()),
            ),
        }
    }

    async fn begin_transaction(&self) -> Result<Box<dyn DatabaseTransaction>, DatabaseError>;

    /// Clears any cached database connections.
    ///
    /// Some database backends cache connections for performance. After schema-modifying
    /// operations (like `ALTER TABLE`, `CREATE TABLE`, `DROP TABLE`), the cached
    /// connection may have stale schema metadata that can cause query failures.
    ///
    /// The typed schema methods ([`exec_alter_table`](Self::exec_alter_table),
    /// [`exec_create_table`](Self::exec_create_table), etc.) automatically clear
    /// the connection cache after successful execution.
    ///
    /// # When to Call Manually
    ///
    /// Call this method after executing raw schema-modifying SQL via
    /// [`exec_raw`](Self::exec_raw):
    ///
    /// ```rust,ignore
    /// db.exec_raw("ALTER TABLE users ADD COLUMN bio TEXT").await?;
    /// db.clear_connection_cache().await;
    /// // Subsequent queries will now see the updated schema
    /// ```
    ///
    /// # Backend Support
    ///
    /// * **`SQLite` (sqlx)**: Clears the cached pooled connection
    /// * **`PostgreSQL` (sqlx)**: Clears the cached pooled connection
    /// * **`MySQL` (sqlx)**: No-op (doesn't cache individual connections)
    /// * **rusqlite**: No-op (uses connection pool rotation)
    ///
    /// The default implementation does nothing, which is correct for backends
    /// that don't cache connections in a way that causes stale schema issues.
    async fn clear_connection_cache(&self) {}

    /// Log in with `password` on connections opened from now on.
    ///
    /// Connections that are already open keep the session they logged in
    /// with; connections the pool opens later (to replace idle, expired or
    /// broken ones) use the new password. This rotates short-lived
    /// credentials, such as cloud IAM tokens or dynamically issued secrets,
    /// without reopening the database.
    ///
    /// # Backend-Specific Behavior
    ///
    /// * **`PostgreSQL` (sqlx)**: Replaces the pool's connect options
    /// * **`MySQL` (sqlx)**: Replaces the pool's connect options
    ///
    /// # Errors
    ///
    /// * [`DatabaseError::UnsupportedOperation`] if the backend can't change
    ///   the password of an open database (the default)
    async fn set_password(&self, password: &str) -> Result<(), DatabaseError> {
        let _ = password;
        Err(DatabaseError::UnsupportedOperation(
            "changing the password of an open database".into(),
        ))
    }
}

/// Savepoint within a transaction for nested transaction support
///
/// Savepoints allow creating nested transaction boundaries within a main transaction.
/// They enable partial rollback without losing the entire transaction, useful for
/// implementing complex business logic with conditional rollback points.
///
/// # Usage Example
///
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // Do some work
/// tx.insert("users").value("name", "Alice").execute(&*tx).await?;
///
/// // Create a savepoint before risky operation
/// let sp = tx.savepoint("before_risky_op").await?;
///
/// // Try risky operation
/// match risky_operation(&*tx).await {
///     Ok(_) => sp.release().await?, // Success: merge into transaction
///     Err(_) => sp.rollback_to().await?, // Error: rollback to savepoint
/// }
///
/// // Continue with transaction
/// tx.commit().await?;
/// ```
///
/// # Database Support
///
/// All supported databases (`SQLite`, `PostgreSQL`, `MySQL`) implement savepoints using
/// standard SQL commands:
/// - `SAVEPOINT name` - Create savepoint
/// - `RELEASE SAVEPOINT name` - Commit savepoint changes
/// - `ROLLBACK TO SAVEPOINT name` - Rollback to savepoint
#[async_trait]
pub trait Savepoint: Send + Sync {
    /// Release (commit) this savepoint, merging changes into parent transaction
    ///
    /// This consumes the savepoint and makes all changes since the savepoint
    /// permanent within the parent transaction. The parent transaction can
    /// still be rolled back.
    ///
    /// # Errors
    ///
    /// * If the savepoint was already released or rolled back
    /// * If the underlying database operation fails
    async fn release(self: Box<Self>) -> Result<(), DatabaseError>;

    /// Rollback to this savepoint, undoing all changes after it
    ///
    /// This consumes the savepoint and undoes all changes made since the
    /// savepoint was created. The transaction remains active and can continue.
    ///
    /// # Errors
    ///
    /// * If the savepoint was already released or rolled back
    /// * If the underlying database operation fails
    async fn rollback_to(self: Box<Self>) -> Result<(), DatabaseError>;

    /// Get the name of this savepoint
    fn name(&self) -> &str;
}

/// Database transaction trait that extends Database functionality
///
/// Transactions provide ACID properties for database operations. All Database trait
/// methods are available within transactions, plus commit/rollback operations.
///
/// # Transaction Architecture
///
/// Each database backend implements transactions using connection pooling for isolation:
/// - **SQLite**: Connection pool with shared in-memory databases for true concurrency
/// - **PostgreSQL**: deadpool-postgres or native sqlx pools with dedicated connections
/// - **MySQL**: Native sqlx pools with transaction-per-connection isolation
/// - **Database Simulator**: Simple delegation to underlying backend
///
/// This architecture provides:
/// - **Natural isolation** - Each transaction gets dedicated connection from pool
/// - **No deadlocks** - No manual locking or complex synchronization required
/// - **Concurrent transactions** - Multiple transactions can run simultaneously
/// - **Production ready** - Uses mature, battle-tested connection pooling libraries
///
/// # Usage Pattern - The Execute Pattern
///
/// The key pattern is using `execute(&*tx)` to run operations within a transaction:
///
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // The execute pattern: stmt.execute(&*tx).await?
/// tx.insert("users")
///     .value("name", "Alice")
///     .value("email", "alice@example.com")
///     .execute(&*tx)  // Execute on transaction, not original database
///     .await?;
///
/// tx.update("posts")
///     .set("author_id", user_id)
///     .where_eq("status", "draft")
///     .execute(&*tx)  // Same transaction ensures consistency
///     .await?;
///
/// // Commit consumes the transaction - prevents further use
/// tx.commit().await?;
/// // tx is no longer usable here - compile error if attempted!
/// ```
///
/// # Complete Transaction Lifecycle Example
///
/// ```rust,ignore
/// use switchy_database::{Database, DatabaseError};
///
/// async fn transfer_funds(
///     db: &dyn Database,
///     from_account: u64,
///     to_account: u64,
///     amount: i64
/// ) -> Result<(), DatabaseError> {
///     // Begin transaction for atomic transfer
///     let tx = db.begin_transaction().await?;
///
///     // Check source account balance
///     let balance_rows = tx.select("accounts")
///         .columns(&["balance"])
///         .where_eq("id", from_account)
///         .execute(&*tx)
///         .await?;
///
///     if balance_rows.is_empty() {
///         return tx.rollback().await;
///     }
///
///     let current_balance: i64 = balance_rows[0].get("balance")?.try_into()?;
///     if current_balance < amount {
///         // Insufficient funds - rollback transaction
///         return tx.rollback().await;
///     }
///
///     // Debit source account
///     tx.update("accounts")
///         .set("balance", current_balance - amount)
///         .where_eq("id", from_account)
///         .execute(&*tx)
///         .await?;
///
///     // Credit destination account
///     tx.update("accounts")
///         .set("balance", tx.select("accounts")
///             .columns(&["balance"])
///             .where_eq("id", to_account)
///             .execute(&*tx)
///             .await?[0]
///             .get("balance")?
///             .try_into::<i64>()? + amount)
///         .where_eq("id", to_account)
///         .execute(&*tx)
///         .await?;
///
///     // All operations succeeded - commit atomically
///     tx.commit().await?;
///     Ok(())
/// }
/// ```
///
/// # Error Handling Best Practices
///
/// Transactions do not have "poisoned" state - they remain usable after errors.
/// Users decide whether to continue operations or rollback after failures:
///
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // Attempt risky operation
/// let result = tx.insert("users")
///     .value("email", potentially_duplicate_email)
///     .execute(&*tx)
///     .await;
///
/// match result {
///     Ok(_) => {
///         // Success - continue with more operations
///         tx.update("user_stats")
///             .set("total_users", "total_users + 1")
///             .execute(&*tx)
///             .await?;
///
///         tx.commit().await?;
///     }
///     Err(DatabaseError::Constraint(_)) => {
///         // Expected error - rollback gracefully
///         tx.rollback().await?;
///     }
///     Err(e) => {
///         // Unexpected error - rollback and propagate
///         tx.rollback().await.ok(); // Don't mask original error
///         return Err(e);
///     }
/// }
/// ```
///
/// # Connection Pool Benefits and Behavior
///
/// The connection pool architecture provides several benefits:
///
/// - **Efficient Resource Usage**: Connections are reused across transactions
/// - **Concurrent Transactions**: Multiple transactions can run simultaneously without blocking
/// - **Automatic Cleanup**: Connections return to pool when transactions complete
/// - **Isolation Guarantees**: Each transaction gets dedicated connection ensuring isolation
/// - **Scalability**: Pool size can be tuned for optimal performance under load
///
/// Pool behavior varies by backend:
/// - **SQLite**: 5-connection pool with shared in-memory databases using URI syntax
/// - **PostgreSQL**: deadpool-postgres with configurable pool size and timeouts
/// - **MySQL**: Native sqlx pools with connection lifecycle management
/// - **`SqlX` backends**: Use native `pool.begin()` API for optimal transaction handling
///
/// # Manual Rollback Required
///
/// Transactions do NOT auto-rollback on drop. Users must explicitly call
/// `commit()` or `rollback()` to avoid leaking database connections.
///
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // Do work...
/// tx.insert("data").value("key", "value").execute(&*tx).await?;
///
/// // MUST explicitly commit or rollback - no auto-cleanup!
/// if success_condition {
///     tx.commit().await?;
/// } else {
///     tx.rollback().await?;
/// }
/// // Connection properly returned to pool
/// ```
///
/// # Common Pitfalls
///
/// ## Forgetting to Commit or Rollback
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
/// tx.insert("users").value("name", "Alice").execute(&*tx).await?;
/// // BUG: Transaction never committed or rolled back!
/// // This leaks a pooled connection until the function returns
/// ```
///
/// ## Using Database Instead of Transaction
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // BUG: This executes outside the transaction!
/// db.insert("users").value("name", "Alice").execute(db).await?;
/// //  ^^                                        ^^
/// // Should be tx                            Should be &*tx
///
/// tx.commit().await?; // Commits empty transaction
/// ```
///
/// ## Attempting to Use Transaction After Commit
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
/// tx.insert("users").value("name", "Alice").execute(&*tx).await?;
/// tx.commit().await?;
///
/// // COMPILE ERROR: tx was consumed by commit()
/// tx.insert("posts").value("title", "Hello").execute(&*tx).await?;
/// ```
///
/// ## Nested Transaction Attempts
/// ```rust,ignore
/// let tx = db.begin_transaction().await?;
///
/// // ERROR: DatabaseError::AlreadyInTransaction
/// let nested_tx = tx.begin_transaction().await?;
/// ```
///
/// ## Pool Exhaustion Scenarios
/// ```rust,ignore
/// // Creating many transactions without committing/rolling back
/// for i in 0..100 {
///     let tx = db.begin_transaction().await?; // Eventually fails when pool exhausted
///     // BUG: Never commit or rollback - connections accumulate
/// }
/// ```
///
/// # Migration Safety with Savepoints
///
/// Savepoints are useful for testing migrations safely in production:
///
/// ```rust,ignore
/// async fn safe_migration(db: &Database) -> Result<(), DatabaseError> {
///     let tx = db.begin_transaction().await?;
///
///     // Create savepoint before potentially dangerous schema change
///     let sp = tx.savepoint("before_migration").await?;
///
///     // Apply risky migration
///     tx.execute("ALTER TABLE users ADD COLUMN new_field TEXT")
///         .await?;
///
///     // Test the migration with sample data
///     match test_migration(&*tx).await {
///         Ok(_) => {
///             // Migration successful, keep changes
///             sp.release().await?;
///             tx.commit().await?;
///         }
///         Err(e) => {
///             // Migration failed, rollback to savepoint
///             sp.rollback_to().await?;
///
///             // Could try alternative migration approach
///             tx.execute("ALTER TABLE users ADD COLUMN new_field VARCHAR(255)")
///                 .await?;
///             tx.commit().await?;
///         }
///     }
///     Ok(())
/// }
/// ```
///
/// # Backend-Specific Behavior
///
/// ## PostgreSQL
/// - After any error in a transaction, `PostgreSQL` enters an "aborted" state
/// - No further operations (including savepoint creation) are allowed until rollback
/// - Best practice: Create savepoints BEFORE operations that might fail
/// - Example:
/// ```rust,ignore
/// // PostgreSQL - Create savepoint first
/// let sp = tx.savepoint("before_risky").await?;
/// match risky_operation(&*tx).await {
///     Err(_) => sp.rollback_to().await?, // Can recover
///     Ok(_) => sp.release().await?,
/// }
/// ```
///
/// ## `SQLite` & `MySQL`
/// - Allow savepoint creation after errors within a transaction
/// - More forgiving error recovery model
/// - Can create savepoints reactively after errors occur
///
/// ## Savepoint Name Restrictions
/// - All backends: Names must be alphanumeric with underscores only
/// - Cannot start with numbers
/// - No spaces or special characters allowed
/// - Maximum length varies by backend (typically 63-128 characters)
#[async_trait]
pub trait DatabaseTransaction: Database + Send + Sync {
    /// Commit the transaction, consuming it
    ///
    /// # Errors
    ///
    /// * If the commit operation fails
    /// * If the transaction was already committed or rolled back
    async fn commit(self: Box<Self>) -> Result<(), DatabaseError>;

    /// Rollback the transaction, consuming it
    ///
    /// # Errors
    ///
    /// * If the rollback operation fails
    /// * If the transaction was already committed or rolled back
    async fn rollback(self: Box<Self>) -> Result<(), DatabaseError>;

    /// Create a savepoint within this transaction
    ///
    /// # Errors
    ///
    /// * If the savepoint creation fails
    /// * If a savepoint with this name already exists
    /// * If the savepoint name is invalid
    async fn savepoint(&self, name: &str) -> Result<Box<dyn Savepoint>, DatabaseError>;

    /// CASCADE-specific methods (feature-gated)
    /// Find all tables that would be affected by CASCADE deletion of the specified table
    /// Returns a `DropPlan` which handles both simple and circular dependencies
    ///
    /// # Performance
    ///
    /// Time: O(d * f) where d = dependent tables, f = foreign keys per table
    /// Space: O(d) for visited set and results
    /// Note: Optimized for targeted discovery instead of analyzing all tables
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError` if dependency discovery fails
    #[cfg(feature = "cascade")]
    async fn find_cascade_targets(
        &self,
        table_name: &str,
    ) -> Result<crate::schema::DropPlan, DatabaseError>;

    /// Check if a table has any dependents (for RESTRICT validation)
    /// Returns immediately upon finding first dependent for efficiency
    ///
    /// # Performance
    ///
    /// Best case: O(1) - stops at first dependent found
    /// Worst case: O(n) - only when table has no dependents
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError` if introspection fails
    #[cfg(feature = "cascade")]
    async fn has_any_dependents(&self, table_name: &str) -> Result<bool, DatabaseError>;

    /// Get direct dependents of a table (one level only, no recursion)
    ///
    /// # Errors
    ///
    /// * Returns `DatabaseError` if table introspection fails
    #[cfg(feature = "cascade")]
    async fn get_direct_dependents(
        &self,
        table_name: &str,
    ) -> Result<std::collections::BTreeSet<String>, DatabaseError>;
}

/// Trait for converting types from database representations with database context
///
/// Similar to `TryFrom` but provides access to the database instance during conversion.
/// This is useful when converting database rows into domain objects that may need to
/// perform additional queries to load related data.
///
/// # Type Parameters
///
/// * `T` - The input type to convert from (typically a database row or value)
///
/// # Example
///
/// ```rust,ignore
/// use switchy_database::{TryFromDb, Database, DatabaseError, Row};
/// use std::sync::Arc;
///
/// struct User {
///     id: i64,
///     name: String,
/// }
///
/// #[async_trait]
/// impl TryFromDb<Row> for User {
///     type Error = DatabaseError;
///
///     async fn try_from_db(row: Row, db: Arc<Box<dyn Database>>) -> Result<Self, Self::Error> {
///         Ok(User {
///             id: row.get("id").unwrap().as_i64().unwrap(),
///             name: row.get("name").unwrap().as_str().unwrap().to_string(),
///         })
///     }
/// }
/// ```
#[async_trait]
pub trait TryFromDb<T>
where
    Self: Sized,
{
    /// The error type returned when conversion fails
    type Error;

    /// Attempts to convert from `T` to `Self` with database context
    ///
    /// # Errors
    ///
    /// * Returns `Self::Error` if conversion fails
    async fn try_from_db(value: T, db: Arc<Box<dyn Database>>) -> Result<Self, Self::Error>;
}

#[async_trait]
impl<T, U: Send + 'static> TryFromDb<Vec<U>> for Vec<T>
where
    T: TryFromDb<U> + Send,
{
    type Error = T::Error;

    async fn try_from_db(value: Vec<U>, db: Arc<Box<dyn Database>>) -> Result<Self, T::Error> {
        let mut converted = Self::with_capacity(value.len());

        for x in value {
            converted.push(T::try_from_db(x, db.clone()).await?);
        }

        Ok(converted)
    }
}

#[async_trait]
impl<T, U: Send + 'static> TryFromDb<Option<U>> for Option<T>
where
    T: TryFromDb<U>,
{
    type Error = T::Error;

    async fn try_from_db(value: Option<U>, db: Arc<Box<dyn Database>>) -> Result<Self, T::Error> {
        Ok(match value {
            Some(x) => Some(T::try_from_db(x, db).await?),
            None => None,
        })
    }
}

/// Trait for converting types into database representations with database context
///
/// This is the reciprocal of [`TryFromDb`], providing the ability to convert domain
/// objects into database representations while having access to the database instance.
/// Automatically implemented for all types that implement [`TryFromDb`].
///
/// # Type Parameters
///
/// * `T` - The output type to convert into (typically a database row or value)
///
/// # Example
///
/// ```rust,ignore
/// use switchy_database::{TryIntoDb, Database, DatabaseError};
/// use std::sync::Arc;
///
/// struct User {
///     id: i64,
///     name: String,
/// }
///
/// // Automatically available if User implements TryFromDb<Row>
/// async fn save_user(user: User, db: Arc<Box<dyn Database>>) -> Result<(), DatabaseError> {
///     // Convert user into database representation
///     let _row: Row = user.try_into_db(db).await?;
///     Ok(())
/// }
/// ```
#[async_trait]
pub trait TryIntoDb<T>
where
    Self: Sized,
{
    /// The error type returned when conversion fails
    type Error;

    /// Attempts to convert from `Self` to `T` with database context
    ///
    /// # Errors
    ///
    /// * Returns `Self::Error` if conversion fails
    async fn try_into_db(self, db: Arc<Box<dyn Database>>) -> Result<T, Self::Error>;
}

#[async_trait]
impl<T: Send, U> TryIntoDb<U> for T
where
    U: TryFromDb<T>,
{
    type Error = U::Error;

    async fn try_into_db(self, db: Arc<Box<dyn Database>>) -> Result<U, U::Error> {
        U::try_from_db(self, db).await
    }
}

// Re-export Executable trait
pub use executable::Executable;

#[cfg(test)]
mod tests {
    use super::*;

    mod validate_savepoint_name_tests {
        use super::*;

        #[test_log::test]
        fn test_empty_name_is_rejected() {
            let result = validate_savepoint_name("");
            assert!(result.is_err());
            match result {
                Err(DatabaseError::InvalidSavepointName(msg)) => {
                    assert!(msg.contains("empty"));
                }
                _ => panic!("Expected InvalidSavepointName error"),
            }
        }

        #[test_log::test]
        fn test_valid_alphanumeric_name() {
            assert!(validate_savepoint_name("sp1").is_ok());
            assert!(validate_savepoint_name("savepoint").is_ok());
            assert!(validate_savepoint_name("my_savepoint").is_ok());
            assert!(validate_savepoint_name("SP_123").is_ok());
        }

        #[test_log::test]
        fn test_invalid_characters_rejected() {
            let result = validate_savepoint_name("save-point");
            assert!(result.is_err());
            match result {
                Err(DatabaseError::InvalidSavepointName(msg)) => {
                    assert!(msg.contains("invalid characters"));
                }
                _ => panic!("Expected InvalidSavepointName error"),
            }

            assert!(validate_savepoint_name("save point").is_err());
            assert!(validate_savepoint_name("save.point").is_err());
            assert!(validate_savepoint_name("save@point").is_err());
        }

        #[test_log::test]
        fn test_name_starting_with_number_rejected() {
            let result = validate_savepoint_name("1savepoint");
            assert!(result.is_err());
            match result {
                Err(DatabaseError::InvalidSavepointName(msg)) => {
                    assert!(msg.contains("cannot start with a number"));
                }
                _ => panic!("Expected InvalidSavepointName error"),
            }

            assert!(validate_savepoint_name("123").is_err());
        }

        #[test_log::test]
        fn test_underscore_allowed_at_start() {
            assert!(validate_savepoint_name("_savepoint").is_ok());
            assert!(validate_savepoint_name("__sp").is_ok());
        }
    }

    mod row_tests {
        use super::*;

        fn create_test_row() -> Row {
            Row {
                columns: vec![
                    ("id".to_string(), DatabaseValue::Int64(42)),
                    (
                        "name".to_string(),
                        DatabaseValue::String("test".to_string()),
                    ),
                    ("count".to_string(), DatabaseValue::Int32Opt(Some(100))),
                ],
            }
        }

        #[test_log::test]
        fn test_get_existing_column() {
            let row = create_test_row();
            let value = row.get("name");
            assert!(value.is_some());
            assert_eq!(value.unwrap().as_str(), Some("test"));
        }

        #[test_log::test]
        fn test_get_nonexistent_column() {
            let row = create_test_row();
            assert!(row.get("nonexistent").is_none());
        }

        #[test_log::test]
        fn test_id_convenience_method() {
            let row = create_test_row();
            let id = row.id();
            assert!(id.is_some());
            assert_eq!(id.unwrap().as_i64(), Some(42));
        }

        #[test_log::test]
        fn test_id_returns_none_when_no_id_column() {
            let row = Row {
                columns: vec![(
                    "other".to_string(),
                    DatabaseValue::String("value".to_string()),
                )],
            };
            assert!(row.id().is_none());
        }
    }

    mod database_value_tests {
        use super::*;
        use crate::query::Expression;

        #[test_log::test]
        fn test_is_null_for_null() {
            let val = DatabaseValue::Null;
            assert!(Expression::is_null(&val));
        }

        #[test_log::test]
        fn test_is_null_for_opt_none_variants() {
            assert!(Expression::is_null(&DatabaseValue::BoolOpt(None)));
            assert!(Expression::is_null(&DatabaseValue::Real64Opt(None)));
            assert!(Expression::is_null(&DatabaseValue::Real32Opt(None)));
            assert!(Expression::is_null(&DatabaseValue::StringOpt(None)));
            assert!(Expression::is_null(&DatabaseValue::Int64Opt(None)));
            assert!(Expression::is_null(&DatabaseValue::UInt64Opt(None)));
        }

        #[test_log::test]
        fn test_is_null_for_opt_some_variants() {
            assert!(!Expression::is_null(&DatabaseValue::BoolOpt(Some(true))));
            assert!(!Expression::is_null(&DatabaseValue::Real64Opt(Some(1.0))));
            assert!(!DatabaseValue::StringOpt(Some("test".to_string())).is_null());
            assert!(!Expression::is_null(&DatabaseValue::Int64Opt(Some(42))));
        }

        #[test_log::test]
        fn test_is_null_for_non_null_values() {
            assert!(!Expression::is_null(&DatabaseValue::Bool(true)));
            assert!(!Expression::is_null(&DatabaseValue::String(
                "test".to_string()
            )));
            assert!(!Expression::is_null(&DatabaseValue::Int64(42)));
            assert!(!Expression::is_null(&DatabaseValue::Now));
        }

        #[test_log::test]
        fn test_as_str_for_string_variants() {
            assert_eq!(
                DatabaseValue::String("hello".to_string()).as_str(),
                Some("hello")
            );
            assert_eq!(
                DatabaseValue::StringOpt(Some("world".to_string())).as_str(),
                Some("world")
            );
            assert_eq!(DatabaseValue::StringOpt(None).as_str(), None);
        }

        #[test_log::test]
        fn test_as_str_for_non_string_values() {
            assert_eq!(DatabaseValue::Int64(42).as_str(), None);
            assert_eq!(DatabaseValue::Bool(true).as_str(), None);
            assert_eq!(DatabaseValue::Null.as_str(), None);
        }

        #[test_log::test]
        fn test_as_i64_coercion() {
            // Direct i64
            assert_eq!(DatabaseValue::Int64(100).as_i64(), Some(100));
            assert_eq!(DatabaseValue::Int64Opt(Some(200)).as_i64(), Some(200));

            // Coercion from smaller types
            assert_eq!(DatabaseValue::Int8(10).as_i64(), Some(10));
            assert_eq!(DatabaseValue::Int16(1000).as_i64(), Some(1000));
            assert_eq!(DatabaseValue::Int32(100_000).as_i64(), Some(100_000));

            // None for non-integer types
            assert_eq!(DatabaseValue::String("test".to_string()).as_i64(), None);
            assert_eq!(DatabaseValue::Real64(1.5).as_i64(), None);
        }

        #[test_log::test]
        fn test_as_u64_coercion_from_unsigned() {
            assert_eq!(DatabaseValue::UInt8(10).as_u64(), Some(10));
            assert_eq!(DatabaseValue::UInt16(1000).as_u64(), Some(1000));
            assert_eq!(DatabaseValue::UInt32(100_000).as_u64(), Some(100_000));
            assert_eq!(DatabaseValue::UInt64(1_000_000).as_u64(), Some(1_000_000));
        }

        #[test_log::test]
        fn test_as_u64_coercion_from_positive_signed() {
            assert_eq!(DatabaseValue::Int8(10).as_u64(), Some(10));
            assert_eq!(DatabaseValue::Int16(1000).as_u64(), Some(1000));
            assert_eq!(DatabaseValue::Int32(100_000).as_u64(), Some(100_000));
            assert_eq!(DatabaseValue::Int64(1_000_000).as_u64(), Some(1_000_000));
        }

        #[test_log::test]
        #[should_panic(expected = "value is negative")]
        fn test_as_u64_panics_on_negative_i8() {
            let _ = DatabaseValue::Int8(-1).as_u64();
        }

        #[test_log::test]
        #[should_panic(expected = "value is negative")]
        fn test_as_u64_panics_on_negative_i64() {
            let _ = DatabaseValue::Int64(-100).as_u64();
        }

        #[test_log::test]
        fn test_as_f64_coercion() {
            assert_eq!(DatabaseValue::Real64(1.5).as_f64(), Some(1.5));
            assert_eq!(DatabaseValue::Real64Opt(Some(2.5)).as_f64(), Some(2.5));

            // Coercion from f32
            let f32_val = DatabaseValue::Real32(1.5f32);
            assert!(f32_val.as_f64().is_some());
            assert!((f32_val.as_f64().unwrap() - 1.5).abs() < 0.0001);
        }

        #[test_log::test]
        fn test_as_bool() {
            assert_eq!(DatabaseValue::Bool(true).as_bool(), Some(true));
            assert_eq!(DatabaseValue::Bool(false).as_bool(), Some(false));
            assert_eq!(DatabaseValue::BoolOpt(Some(true)).as_bool(), Some(true));
            assert_eq!(DatabaseValue::BoolOpt(None).as_bool(), None);
            assert_eq!(DatabaseValue::Int64(1).as_bool(), None);
        }

        #[test_log::test]
        fn test_as_datetime() {
            {
                use chrono::NaiveDate;

                let dt = NaiveDate::from_ymd_opt(2024, 1, 15)
                    .unwrap()
                    .and_hms_opt(10, 30, 0)
                    .unwrap();
                let val = DatabaseValue::DateTime(dt);
                assert_eq!(val.as_datetime(), Some(dt));

                // Non-datetime values return None
                assert_eq!(
                    DatabaseValue::String("2024-01-15".to_string()).as_datetime(),
                    None
                );
            }
        }

        #[test_log::test]
        fn test_as_i8_extraction() {
            // Direct Int8
            assert_eq!(DatabaseValue::Int8(42).as_i8(), Some(42));
            assert_eq!(DatabaseValue::Int8(-100).as_i8(), Some(-100));
            assert_eq!(DatabaseValue::Int8Opt(Some(10)).as_i8(), Some(10));
            assert_eq!(DatabaseValue::Int8Opt(None).as_i8(), None);

            // Non-i8 types return None
            assert_eq!(DatabaseValue::Int16(100).as_i8(), None);
            assert_eq!(DatabaseValue::Int32(100).as_i8(), None);
            assert_eq!(DatabaseValue::String("test".to_string()).as_i8(), None);
        }

        #[test_log::test]
        fn test_as_i16_coercion() {
            // Direct Int16
            assert_eq!(DatabaseValue::Int16(1000).as_i16(), Some(1000));
            assert_eq!(DatabaseValue::Int16(-500).as_i16(), Some(-500));
            assert_eq!(DatabaseValue::Int16Opt(Some(200)).as_i16(), Some(200));
            assert_eq!(DatabaseValue::Int16Opt(None).as_i16(), None);

            // Coercion from Int8
            assert_eq!(DatabaseValue::Int8(50).as_i16(), Some(50));
            assert_eq!(DatabaseValue::Int8(-50).as_i16(), Some(-50));
            assert_eq!(DatabaseValue::Int8Opt(Some(10)).as_i16(), Some(10));

            // Non-integer types return None
            assert_eq!(DatabaseValue::Int32(100).as_i16(), None);
            assert_eq!(DatabaseValue::String("test".to_string()).as_i16(), None);
        }

        #[test_log::test]
        fn test_as_i32_coercion() {
            // Direct Int32
            assert_eq!(DatabaseValue::Int32(50_000).as_i32(), Some(50_000));
            assert_eq!(DatabaseValue::Int32(-25_000).as_i32(), Some(-25_000));
            assert_eq!(DatabaseValue::Int32Opt(Some(123)).as_i32(), Some(123));
            assert_eq!(DatabaseValue::Int32Opt(None).as_i32(), None);

            // Coercion from smaller types
            assert_eq!(DatabaseValue::Int8(100).as_i32(), Some(100));
            assert_eq!(DatabaseValue::Int8Opt(Some(-50)).as_i32(), Some(-50));
            assert_eq!(DatabaseValue::Int16(5000).as_i32(), Some(5000));
            assert_eq!(DatabaseValue::Int16Opt(Some(-1000)).as_i32(), Some(-1000));

            // Non-integer types return None
            assert_eq!(DatabaseValue::Int64(100).as_i32(), None);
            assert_eq!(DatabaseValue::Real64(1.5).as_i32(), None);
        }

        #[test_log::test]
        fn test_as_u8_extraction() {
            // Direct UInt8
            assert_eq!(DatabaseValue::UInt8(200).as_u8(), Some(200));
            assert_eq!(DatabaseValue::UInt8Opt(Some(50)).as_u8(), Some(50));
            assert_eq!(DatabaseValue::UInt8Opt(None).as_u8(), None);

            // Non-u8 types return None
            assert_eq!(DatabaseValue::UInt16(100).as_u8(), None);
            assert_eq!(DatabaseValue::UInt32(100).as_u8(), None);
            assert_eq!(DatabaseValue::Int8(10).as_u8(), None);
        }

        #[test_log::test]
        fn test_as_u16_coercion() {
            // Direct UInt16
            assert_eq!(DatabaseValue::UInt16(50_000).as_u16(), Some(50_000));
            assert_eq!(DatabaseValue::UInt16Opt(Some(1000)).as_u16(), Some(1000));
            assert_eq!(DatabaseValue::UInt16Opt(None).as_u16(), None);

            // Coercion from UInt8
            assert_eq!(DatabaseValue::UInt8(200).as_u16(), Some(200));
            assert_eq!(DatabaseValue::UInt8Opt(Some(100)).as_u16(), Some(100));

            // Non-unsigned types return None
            assert_eq!(DatabaseValue::UInt32(100).as_u16(), None);
            assert_eq!(DatabaseValue::Int16(100).as_u16(), None);
        }

        #[test_log::test]
        fn test_as_u32_coercion() {
            // Direct UInt32
            assert_eq!(DatabaseValue::UInt32(1_000_000).as_u32(), Some(1_000_000));
            assert_eq!(DatabaseValue::UInt32Opt(Some(500)).as_u32(), Some(500));
            assert_eq!(DatabaseValue::UInt32Opt(None).as_u32(), None);

            // Coercion from smaller types
            assert_eq!(DatabaseValue::UInt8(255).as_u32(), Some(255));
            assert_eq!(DatabaseValue::UInt8Opt(Some(100)).as_u32(), Some(100));
            assert_eq!(DatabaseValue::UInt16(60_000).as_u32(), Some(60_000));
            assert_eq!(DatabaseValue::UInt16Opt(Some(5000)).as_u32(), Some(5000));

            // Non-unsigned types return None
            assert_eq!(DatabaseValue::UInt64(100).as_u32(), None);
            assert_eq!(DatabaseValue::Int32(100).as_u32(), None);
        }

        #[test_log::test]
        fn test_as_f32_extraction() {
            // Direct Real32
            let val = DatabaseValue::Real32(12.375f32);
            let result = val.as_f32().unwrap();
            assert!((result - 12.375).abs() < 0.001);

            assert_eq!(
                DatabaseValue::Real32Opt(Some(2.5f32)).as_f32(),
                Some(2.5f32)
            );
            assert_eq!(DatabaseValue::Real32Opt(None).as_f32(), None);

            // Non-f32 types return None (Real64 does not coerce to f32 via as_f32)
            assert_eq!(DatabaseValue::Real64(1.5).as_f32(), None);
            assert_eq!(DatabaseValue::Int32(100).as_f32(), None);
            assert_eq!(DatabaseValue::String("12.375".to_string()).as_f32(), None);
        }

        #[test_log::test]
        fn test_is_null_for_real32_opt_variants() {
            // Real32Opt(None) should be null
            assert!(Expression::is_null(&DatabaseValue::Real32Opt(None)));
            // Real32Opt(Some) should NOT be null
            assert!(!DatabaseValue::Real32Opt(Some(1.5f32)).is_null());
        }
    }

    mod try_from_database_value_tests {
        use super::*;

        // u8 TryFrom tests
        #[test_log::test]
        fn test_try_from_u8_overflow_from_u16() {
            // u16 value that exceeds u8::MAX
            let val = DatabaseValue::UInt16(300);
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u8_overflow_from_u32() {
            let val = DatabaseValue::UInt32(1000);
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u8_overflow_from_u64() {
            let val = DatabaseValue::UInt64(1_000_000);
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u8_negative_i8_fails() {
            let val = DatabaseValue::Int8(-1);
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u8_negative_i64_fails() {
            let val = DatabaseValue::Int64(-100);
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u8_unsupported_type() {
            let val = DatabaseValue::String("not a number".to_string());
            let result: Result<u8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::CouldNotConvert(_))));
        }

        // u16 TryFrom tests
        #[test_log::test]
        fn test_try_from_u16_success_coercion_from_u8() {
            let val = DatabaseValue::UInt8(200);
            let result: u16 = val.try_into().unwrap();
            assert_eq!(result, 200);
        }

        #[test_log::test]
        fn test_try_from_u16_overflow_from_u32() {
            let val = DatabaseValue::UInt32(100_000);
            let result: Result<u16, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u16_negative_fails() {
            let val = DatabaseValue::Int16(-500);
            let result: Result<u16, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        // u32 TryFrom tests
        #[test_log::test]
        fn test_try_from_u32_overflow_from_u64() {
            let val = DatabaseValue::UInt64(u64::MAX);
            let result: Result<u32, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u32_negative_i32_fails() {
            let val = DatabaseValue::Int32(-1);
            let result: Result<u32, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        // u64 TryFrom tests
        #[test_log::test]
        fn test_try_from_u64_negative_i64_fails() {
            let val = DatabaseValue::Int64(-1);
            let result: Result<u64, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_u64_success_from_positive_i64() {
            let val = DatabaseValue::Int64(1_000_000);
            let result: u64 = val.try_into().unwrap();
            assert_eq!(result, 1_000_000);
        }

        // i8 TryFrom tests
        #[test_log::test]
        fn test_try_from_i8_overflow_from_i16() {
            let val = DatabaseValue::Int16(200); // > i8::MAX (127)
            let result: Result<i8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_i8_underflow_from_i16() {
            let val = DatabaseValue::Int16(-200); // < i8::MIN (-128)
            let result: Result<i8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_i8_overflow_from_u64() {
            let val = DatabaseValue::UInt64(1000);
            let result: Result<i8, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        // i16 TryFrom tests
        #[test_log::test]
        fn test_try_from_i16_success_from_i8() {
            let val = DatabaseValue::Int8(-50);
            let result: i16 = val.try_into().unwrap();
            assert_eq!(result, -50);
        }

        #[test_log::test]
        fn test_try_from_i16_overflow_from_i32() {
            let val = DatabaseValue::Int32(50_000); // > i16::MAX (32767)
            let result: Result<i16, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        // i32 TryFrom tests
        #[test_log::test]
        fn test_try_from_i32_overflow_from_i64() {
            let val = DatabaseValue::Int64(i64::MAX);
            let result: Result<i32, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_i32_overflow_from_u64() {
            let val = DatabaseValue::UInt64(u64::MAX);
            let result: Result<i32, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        // i64 TryFrom tests
        #[test_log::test]
        fn test_try_from_i64_overflow_from_u64() {
            let val = DatabaseValue::UInt64(u64::MAX); // > i64::MAX
            let result: Result<i64, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::TryFromInt(_))));
        }

        #[test_log::test]
        fn test_try_from_i64_success_from_i32_coercion() {
            let val = DatabaseValue::Int32(-100_000);
            let result: i64 = val.try_into().unwrap();
            assert_eq!(result, -100_000);
        }

        // f32 TryFrom tests
        #[test_log::test]
        fn test_try_from_f32_truncation_from_f64() {
            let val = DatabaseValue::Real64(1.5);
            let result: f32 = val.try_into().unwrap();
            assert!((result - 1.5).abs() < 0.0001);
        }

        #[test_log::test]
        fn test_try_from_f32_unsupported_type() {
            let val = DatabaseValue::Int64(42);
            let result: Result<f32, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::CouldNotConvert(_))));
        }

        // f64 TryFrom tests
        #[test_log::test]
        fn test_try_from_f64_coercion_from_f32() {
            let val = DatabaseValue::Real32(2.5f32);
            let result: f64 = val.try_into().unwrap();
            assert!((result - 2.5).abs() < 0.0001);
        }

        #[test_log::test]
        fn test_try_from_f64_unsupported_type() {
            let val = DatabaseValue::String("not a float".to_string());
            let result: Result<f64, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::CouldNotConvert(_))));
        }

        // Opt variants in TryFrom tests
        #[test_log::test]
        fn test_try_from_u64_opt_some() {
            let val = DatabaseValue::UInt64Opt(Some(500));
            let result: u64 = val.try_into().unwrap();
            assert_eq!(result, 500);
        }

        #[test_log::test]
        fn test_try_from_u64_opt_none_fails() {
            let val = DatabaseValue::UInt64Opt(None);
            let result: Result<u64, _> = val.try_into();
            assert!(matches!(result, Err(TryFromError::CouldNotConvert(_))));
        }

        #[test_log::test]
        fn test_try_from_i64_opt_some() {
            let val = DatabaseValue::Int64Opt(Some(-999));
            let result: i64 = val.try_into().unwrap();
            assert_eq!(result, -999);
        }

        #[test_log::test]
        fn test_try_from_f64_opt_some() {
            let val = DatabaseValue::Real64Opt(Some(std::f64::consts::PI));
            let result: f64 = val.try_into().unwrap();
            assert!((result - std::f64::consts::PI).abs() < 0.00001);
        }

        #[test_log::test]
        fn signed_targets_accept_unsigned_values() {
            assert_eq!(
                i64::try_from(DatabaseValue::UInt32(u32::MAX)).unwrap(),
                4_294_967_295
            );
            assert_eq!(
                i32::try_from(DatabaseValue::UInt16(u16::MAX)).unwrap(),
                65_535
            );
            assert_eq!(
                i16::try_from(DatabaseValue::UInt8Opt(Some(255))).unwrap(),
                255
            );
            assert_eq!(i8::try_from(DatabaseValue::UInt8(127)).unwrap(), 127);
            assert!(matches!(
                i8::try_from(DatabaseValue::UInt8(128)),
                Err(TryFromError::TryFromInt(_))
            ));
            assert!(matches!(
                i32::try_from(DatabaseValue::UInt32(u32::MAX)),
                Err(TryFromError::TryFromInt(_))
            ));
        }

        #[test_log::test]
        fn bool_accepts_integers() {
            assert!(bool::try_from(DatabaseValue::Bool(true)).unwrap());
            assert!(bool::try_from(DatabaseValue::Int64(1)).unwrap());
            assert!(!bool::try_from(DatabaseValue::Int32(0)).unwrap());
            assert!(bool::try_from(DatabaseValue::String("true".into())).is_err());
            assert!(bool::try_from(DatabaseValue::BoolOpt(None)).is_err());
        }

        #[test_log::test]
        fn temporal_values_parse_from_text() {
            let date = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
            let time = NaiveTime::from_hms_micro_opt(13, 45, 7, 250_000).unwrap();
            let datetime = date.and_time(time);

            assert_eq!(
                NaiveDate::try_from(DatabaseValue::String("2024-02-29".into())).unwrap(),
                date
            );
            assert!(NaiveDate::try_from(DatabaseValue::String("2024-02-30".into())).is_err());

            assert_eq!(
                NaiveTime::try_from(DatabaseValue::String("13:45:07.25".into())).unwrap(),
                time
            );
            assert_eq!(
                NaiveTime::try_from(DatabaseValue::String("13:45".into())).unwrap(),
                NaiveTime::from_hms_opt(13, 45, 0).unwrap()
            );

            for text in [
                "2024-02-29 13:45:07.25",
                "2024-02-29T13:45:07.250",
                "2024-02-29T15:45:07.25+02:00",
            ] {
                assert_eq!(
                    NaiveDateTime::try_from(DatabaseValue::String(text.into())).unwrap(),
                    datetime,
                    "{text}"
                );
            }
            assert_eq!(
                NaiveDateTime::try_from(DatabaseValue::DateTime(datetime)).unwrap(),
                datetime
            );

            let offset = FixedOffset::east_opt(2 * 3600).unwrap();
            let tz = datetime.and_utc().with_timezone(&offset);
            assert_eq!(
                NaiveDateTime::try_from(DatabaseValue::DateTimeTz(tz)).unwrap(),
                datetime
            );
            assert_eq!(
                DateTime::<FixedOffset>::try_from(DatabaseValue::String(tz.to_rfc3339())).unwrap(),
                tz
            );
            assert_eq!(
                DateTime::<FixedOffset>::try_from(DatabaseValue::String(
                    "2024-02-29 15:45:07.25+02".into()
                ))
                .unwrap(),
                tz
            );
            assert_eq!(
                DateTime::<FixedOffset>::try_from(DatabaseValue::DateTime(datetime)).unwrap(),
                datetime.and_utc().fixed_offset()
            );
            assert!(NaiveDateTime::try_from(DatabaseValue::String("yesterday".into())).is_err());
        }

        #[cfg(feature = "decimal")]
        #[test_log::test]
        fn decimal_accepts_text_and_integers() {
            assert_eq!(
                rust_decimal::Decimal::try_from(DatabaseValue::String("12.340".into())).unwrap(),
                "12.340".parse::<rust_decimal::Decimal>().unwrap()
            );
            assert_eq!(
                rust_decimal::Decimal::try_from(DatabaseValue::UInt64(u64::MAX)).unwrap(),
                rust_decimal::Decimal::from(u64::MAX)
            );
            assert_eq!(
                rust_decimal::Decimal::try_from(DatabaseValue::Int32(-7)).unwrap(),
                rust_decimal::Decimal::from(-7)
            );
            assert!(rust_decimal::Decimal::try_from(DatabaseValue::Real64(1.5)).is_err());
        }

        #[cfg(feature = "uuid")]
        #[test_log::test]
        fn uuid_parses_text() {
            let id = uuid::Uuid::from_u128(0x0123_4567_89ab_cdef_0123_4567_89ab_cdef);
            assert_eq!(
                uuid::Uuid::try_from(DatabaseValue::String(id.to_string())).unwrap(),
                id
            );
            assert!(uuid::Uuid::try_from(DatabaseValue::String("nope".into())).is_err());
        }

        #[cfg(feature = "json")]
        #[test_log::test]
        fn json_parses_text() {
            assert_eq!(
                serde_json::Value::try_from(DatabaseValue::String(r#"{"a":[1,2]}"#.into()))
                    .unwrap(),
                serde_json::json!({"a": [1, 2]})
            );
            assert!(serde_json::Value::try_from(DatabaseValue::String("{".into())).is_err());
        }
    }

    mod new_value_variant_tests {
        use super::*;

        #[test_log::test]
        fn is_null_covers_all_null_like_variants() {
            assert!(DatabaseValue::Null.is_null());
            assert!(DatabaseValue::BytesOpt(None).is_null());
            assert!(DatabaseValue::DateOpt(None).is_null());
            assert!(DatabaseValue::TimeOpt(None).is_null());
            assert!(DatabaseValue::DateTimeTzOpt(None).is_null());
            assert!(DatabaseValue::Int16Opt(None).is_null());
            assert!(!DatabaseValue::Bytes(vec![]).is_null());
            assert!(!DatabaseValue::String(String::new()).is_null());
            assert!(
                !DatabaseValue::Other {
                    type_name: "interval".into(),
                    text: "1 day".into(),
                }
                .is_null()
            );
        }

        #[test_log::test]
        fn accessors_and_conversions_round_trip() {
            let date = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
            let time = NaiveTime::from_hms_micro_opt(13, 14, 15, 123_456).unwrap();
            let tz = DateTime::parse_from_rfc3339("2024-02-29T13:14:15+05:30").unwrap();

            let bytes: DatabaseValue = vec![0_u8, 1, 255].into();
            assert_eq!(bytes.as_bytes(), Some(&[0_u8, 1, 255][..]));
            assert_eq!(Vec::<u8>::try_from(bytes).unwrap(), vec![0, 1, 255]);
            assert_eq!(DatabaseValue::from(&b"ab"[..]).as_bytes(), Some(&b"ab"[..]));

            assert_eq!(DatabaseValue::from(date).as_date(), Some(date));
            assert_eq!(DatabaseValue::DateOpt(Some(date)).as_date(), Some(date));
            assert_eq!(
                NaiveDate::try_from(DatabaseValue::Date(date)).unwrap(),
                date
            );

            assert_eq!(DatabaseValue::from(time).as_time(), Some(time));
            assert_eq!(
                NaiveTime::try_from(DatabaseValue::Time(time)).unwrap(),
                time
            );

            assert_eq!(DatabaseValue::from(tz).as_datetime_tz(), Some(tz));
            assert_eq!(
                DateTime::<FixedOffset>::try_from(DatabaseValue::DateTimeTzOpt(Some(tz))).unwrap(),
                tz
            );
            let utc = tz.with_timezone(&chrono::Utc);
            assert_eq!(DatabaseValue::from(utc).as_datetime_tz(), Some(tz));

            let other = DatabaseValue::Other {
                type_name: "int4[]".into(),
                text: "{1,2}".into(),
            };
            assert_eq!(other.as_other(), Some(("int4[]", "{1,2}")));
            assert_eq!(other.as_str(), None);
            assert!(NaiveDate::try_from(other).is_err());
        }

        #[cfg(feature = "json")]
        #[test_log::test]
        fn json_accessors() {
            let value = serde_json::json!({"a": [1, 2]});
            let db_value = DatabaseValue::from(value.clone());
            assert_eq!(db_value.as_json(), Some(&value));
            assert!(DatabaseValue::JsonOpt(None).is_null());
            assert_eq!(serde_json::Value::try_from(db_value).unwrap(), value);
        }

        #[test_log::test]
        fn array_accessors() {
            let db_value = DatabaseValue::from(vec![1i64, 2]);
            assert_eq!(db_value.as_array(), Some(&DatabaseArray::Int64(vec![1, 2])));
            assert!(!db_value.is_null());
            assert!(DatabaseValue::ArrayOpt(None).is_null());
            assert_eq!(DatabaseValue::String("[1,2]".into()).as_array(), None);
        }

        #[cfg(feature = "json")]
        #[test_log::test]
        fn arrays_read_from_json_values() {
            let value = DatabaseValue::from(serde_json::json!(["a", "b"]));
            assert_eq!(Vec::<String>::try_from(value).unwrap(), vec!["a", "b"]);
        }

        #[test_log::test]
        fn query_result_preserves_order_and_duplicates() {
            let rows = vec![Row {
                columns: vec![
                    ("a".to_string(), DatabaseValue::Int64(1)),
                    ("a".to_string(), DatabaseValue::Int64(2)),
                ],
            }];
            let result = QueryResult::from_rows(rows.clone());
            assert_eq!(
                result.columns,
                vec![
                    ResultColumn {
                        name: "a".into(),
                        type_name: None,
                    },
                    ResultColumn {
                        name: "a".into(),
                        type_name: None,
                    },
                ]
            );
            assert_eq!(
                result.rows,
                vec![vec![DatabaseValue::Int64(1), DatabaseValue::Int64(2)]]
            );
            assert_eq!(result.into_rows(), rows);
            assert_eq!(QueryResult::from_rows(vec![]), QueryResult::default());
        }
    }
}
