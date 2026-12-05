//! Database connection initialization and credential management.
//!
//! This crate provides a unified interface for initializing database connections
//! across multiple database backends, including `SQLite` (via rusqlite or sqlx),
//! `PostgreSQL` (via tokio-postgres or sqlx), and Turso. It supports various TLS
//! configurations and credential management through environment variables, URLs,
//! or AWS SSM parameters.
//!
//! # Features
//!
//! * Multiple database backends: `SQLite`, `PostgreSQL`, `Turso`
//! * TLS support for `PostgreSQL`: `OpenSSL`, native-tls, or no TLS
//! * Flexible credential management from URLs or environment
//! * Connection pooling with configurable pool sizes
//! * Feature-gated compilation for minimal dependencies
//!
//! # Examples
//!
//! ```rust,no_run
//! # use switchy_database_connection::{Credentials, init};
//! # async fn example() -> Result<(), Box<dyn std::error::Error>> {
//! // Parse credentials from a database URL
//! let creds = Credentials::from_url("postgres://user:pass@localhost:5432/mydb")?;
//!
//! // Initialize a database connection (parameters vary by feature)
//! # #[cfg(any(feature = "_sqlite", feature = "duckdb"))]
//! let db = init(None, Some(creds)).await?;
//! # #[cfg(not(any(feature = "_sqlite", feature = "duckdb")))]
//! # let db = init(Some(creds)).await?;
//! # Ok(())
//! # }
//! ```
//!
//! # Feature Flags
//!
//! The crate uses feature flags to control which database backend is compiled:
//!
//! * `sqlite-rusqlite` - `SQLite` via rusqlite
//! * `sqlite-sqlx` - `SQLite` via sqlx
//! * `postgres-raw` - `PostgreSQL` via tokio-postgres
//! * `postgres-sqlx` - `PostgreSQL` via sqlx
//! * `postgres-native-tls` - `PostgreSQL` with native-tls
//! * `postgres-openssl` - `PostgreSQL` with `OpenSSL`
//! * `turso` - Turso database support
//! * `creds` - AWS SSM credential retrieval
//! * `simulator` - Test database simulator

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use switchy_database::Database;
use thiserror::Error;

#[cfg(feature = "creds")]
pub mod creds;

mod connect;
pub mod target;

pub use connect::init_with_options;
pub use target::{
    AccessMode, ConnectOptions, ConnectionTarget, ConnectionUrlError, MssqlEncrypt, SslMode,
    TlsFiles,
};

/// Create a database connection builder.
#[must_use]
pub const fn builder() -> DatabaseConnectionBuilder {
    DatabaseConnectionBuilder::new()
}

/// Entry point for backend-specific database connection builders.
#[derive(Debug, Clone, Copy, Default)]
pub struct DatabaseConnectionBuilder;

impl DatabaseConnectionBuilder {
    /// Create a new database connection builder.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Build a Turso database connection.
    #[cfg(feature = "turso")]
    #[must_use]
    pub const fn turso(self) -> TursoConnectionBuilder {
        TursoConnectionBuilder::new()
    }
}

/// Builder for Turso database connections.
#[cfg(feature = "turso")]
#[derive(Debug, Clone, Default)]
pub struct TursoConnectionBuilder {
    path: Option<std::path::PathBuf>,
    busy_timeout: Option<std::time::Duration>,
    multiprocess_wal: bool,
    max_connections: Option<std::num::NonZeroUsize>,
}

#[cfg(feature = "turso")]
impl TursoConnectionBuilder {
    /// Create a new Turso connection builder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            path: None,
            busy_timeout: None,
            multiprocess_wal: false,
            max_connections: None,
        }
    }

    /// Use a file-backed local database at `path`.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Use a file-backed local database at `path`.
    pub fn path(&mut self, path: impl Into<std::path::PathBuf>) -> &mut Self {
        self.path = Some(path.into());
        self
    }

    /// Use an in-memory database.
    #[must_use]
    pub fn with_in_memory(mut self) -> Self {
        self.path = None;
        self
    }

    /// Use an in-memory database.
    pub fn in_memory(&mut self) -> &mut Self {
        self.path = None;
        self
    }

    /// Set the maximum accumulated busy wait timeout.
    #[must_use]
    pub const fn with_busy_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.busy_timeout = Some(timeout);
        self
    }

    /// Set the maximum accumulated busy wait timeout.
    pub const fn busy_timeout(&mut self, timeout: std::time::Duration) -> &mut Self {
        self.busy_timeout = Some(timeout);
        self
    }

    /// Enable or disable experimental multi-process WAL support.
    #[must_use]
    pub const fn with_multiprocess_wal(mut self, enabled: bool) -> Self {
        self.multiprocess_wal = enabled;
        self
    }

    /// Enable or disable experimental multi-process WAL support.
    pub const fn multiprocess_wal(&mut self, enabled: bool) -> &mut Self {
        self.multiprocess_wal = enabled;
        self
    }

    /// Set the maximum number of pooled connections (defaults to 1).
    ///
    /// See [`switchy_database::turso::TursoDatabaseConfig::max_connections`].
    #[must_use]
    pub const fn with_max_connections(mut self, max: std::num::NonZeroUsize) -> Self {
        self.max_connections = Some(max);
        self
    }

    /// Set the maximum number of pooled connections (defaults to 1).
    ///
    /// See [`switchy_database::turso::TursoDatabaseConfig::max_connections`].
    pub const fn max_connections(&mut self, max: std::num::NonZeroUsize) -> &mut Self {
        self.max_connections = Some(max);
        self
    }

    /// Build the configured database connection.
    ///
    /// # Errors
    ///
    /// * Propagates [`InitTursoError::Turso`] when opening or configuring the local Turso
    ///   database fails
    pub async fn build(self) -> Result<Box<dyn Database>, InitTursoError> {
        let db_path = self.path.map_or_else(
            || ":memory:".to_string(),
            |path| path.to_string_lossy().to_string(),
        );
        let db = switchy_database::turso::TursoDatabase::new_with_config(
            &db_path,
            switchy_database::turso::TursoDatabaseConfig {
                busy_timeout: self.busy_timeout,
                multiprocess_wal: self.multiprocess_wal,
                max_connections: self.max_connections,
            },
        )
        .await?;
        Ok(Box::new(db))
    }
}

/// Database connection credentials
///
/// Contains host, database name, username, and optional password
/// for establishing database connections.
///
/// The `Debug` representation redacts the password.
#[derive(Clone, PartialEq, Eq)]
pub struct Credentials {
    host: String,
    port: Option<u16>,
    name: String,
    user: String,
    password: Option<String>,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credentials")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("name", &self.name)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// Errors that can occur when parsing database credentials from a URL
#[derive(Debug, Error)]
pub enum CredentialsParseError {
    /// URL is malformed (no `://` separator, invalid port or percent-encoding)
    #[error("Invalid URL format")]
    InvalidUrl,
    /// Host component is missing or empty in the URL
    #[error("Missing host")]
    MissingHost,
    /// Database name component is missing or empty in the URL
    #[error("Missing database name")]
    MissingDatabase,
    /// Username component is missing or empty in the URL
    #[error("Missing username")]
    MissingUsername,
    /// URL scheme is not supported (must be postgres, postgresql, mysql, or mariadb)
    #[error("Unsupported scheme: {0}")]
    UnsupportedScheme(String),
}

impl Credentials {
    /// Creates new database credentials
    #[must_use]
    pub const fn new(
        host: String,
        port: Option<u16>,
        name: String,
        user: String,
        password: Option<String>,
    ) -> Self {
        Self {
            host,
            port,
            name,
            user,
            password,
        }
    }

    /// Parse credentials from a database URL
    ///
    /// Supports formats like:
    /// * `postgres://user:pass@host:port/dbname` (also `postgresql://`)
    /// * `mysql://user:pass@host:port/dbname` (also `mariadb://`)
    ///
    /// User, password, host and database name are percent-decoded. Unlike
    /// [`ConnectionTarget::from_url`], a user, host and database name are
    /// required and query parameters are ignored.
    ///
    /// # Errors
    ///
    /// * [`CredentialsParseError::InvalidUrl`] when `url` does not contain `://`, or has an
    ///   invalid port or percent-encoding
    /// * [`CredentialsParseError::MissingDatabase`] when the database path segment is absent or empty
    /// * [`CredentialsParseError::MissingUsername`] when the username segment is absent or empty
    /// * [`CredentialsParseError::MissingHost`] when the host segment is absent or empty
    /// * [`CredentialsParseError::UnsupportedScheme`] when the URL scheme is not one of `postgres`,
    ///   `postgresql`, `mysql`, or `mariadb`
    ///
    /// # Examples
    ///
    /// ```rust
    /// use switchy_database_connection::Credentials;
    ///
    /// let creds = Credentials::from_url("postgres://user:secret@localhost:5432/moosicbox")
    ///     .expect("URL should parse");
    ///
    /// assert_eq!(creds.host(), "localhost");
    /// assert_eq!(creds.port(), Some(5432));
    /// assert_eq!(creds.name(), "moosicbox");
    /// assert_eq!(creds.user(), "user");
    /// assert_eq!(creds.password(), Some("secret"));
    /// ```
    pub fn from_url(url: &str) -> Result<Self, CredentialsParseError> {
        let url = url.trim();

        let scheme_end = url.find("://").ok_or(CredentialsParseError::InvalidUrl)?;
        let scheme = &url[..scheme_end];

        match scheme.to_ascii_lowercase().as_str() {
            "postgres" | "postgresql" | "mysql" | "mariadb" => {
                let parts = target::parse_network(&url[scheme_end + 1..])
                    .map_err(|_| CredentialsParseError::InvalidUrl)?;

                if parts.user.is_empty() {
                    return Err(CredentialsParseError::MissingUsername);
                }
                if parts.host.is_empty() {
                    return Err(CredentialsParseError::MissingHost);
                }
                if parts.database.is_empty() {
                    return Err(CredentialsParseError::MissingDatabase);
                }

                Ok(Self::new(
                    parts.host,
                    parts.port,
                    parts.database,
                    parts.user,
                    parts.password,
                ))
            }
            _ => Err(CredentialsParseError::UnsupportedScheme(scheme.to_string())),
        }
    }

    /// Returns the database host
    #[must_use]
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Returns the database port, if present
    #[allow(clippy::must_use_candidate)]
    pub const fn port(&self) -> Option<u16> {
        self.port
    }

    /// Returns the database name
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the username
    #[must_use]
    pub fn user(&self) -> &str {
        &self.user
    }

    /// Returns the password, if present
    #[allow(clippy::must_use_candidate)]
    pub fn password(&self) -> Option<&str> {
        self.password.as_deref()
    }
}

/// Errors that can occur when initializing a database connection
#[derive(Debug, Error)]
pub enum InitDbError {
    /// Error initializing `SQLite` via rusqlite
    #[cfg(feature = "sqlite-rusqlite")]
    #[error(transparent)]
    InitSqlite(#[from] InitSqliteRusqliteError),
    /// Error initializing `PostgreSQL` connection
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    InitPostgres(#[from] InitPostgresError),
    /// Error initializing generic database connection
    #[cfg(feature = "postgres")]
    #[error(transparent)]
    InitDatabase(#[from] InitDatabaseError),
    /// Error initializing `SQLite` via sqlx
    #[cfg(any(
        feature = "sqlite-sqlx",
        all(
            feature = "sqlx",
            not(feature = "postgres"),
            not(feature = "postgres-sqlx"),
            not(feature = "sqlite-rusqlite")
        )
    ))]
    #[error(transparent)]
    InitSqliteSqlxDatabase(#[from] InitSqliteSqlxDatabaseError),
    /// Error initializing Turso database
    #[cfg(feature = "turso")]
    #[error(transparent)]
    InitTurso(#[from] InitTursoError),
    /// Error initializing `DuckDB` database
    #[cfg(feature = "duckdb")]
    #[error(transparent)]
    InitDuckDb(#[from] InitDuckDbError),
    /// Error connecting to a remote `libSQL` server
    #[cfg(feature = "libsql")]
    #[error(transparent)]
    InitLibsql(#[from] switchy_database::libsql::LibsqlDatabaseError),
    /// Error connecting to a `ClickHouse` server
    #[cfg(feature = "clickhouse")]
    #[error(transparent)]
    InitClickHouse(#[from] switchy_database::clickhouse::ClickHouseDatabaseError),
    /// Error connecting to a SQL Server
    #[cfg(feature = "mssql")]
    #[error(transparent)]
    InitMssql(#[from] switchy_database::mssql::MssqlDatabaseError),
    /// Error connecting to an Oracle database
    #[cfg(feature = "oracle")]
    #[error(transparent)]
    InitOracle(#[from] switchy_database::oracle::OracleDatabaseError),
    /// Error initializing `MySQL` via sqlx
    #[cfg(feature = "mysql-sqlx")]
    #[error(transparent)]
    InitMySql(#[from] InitMySqlSqlxError),
    /// Credentials were required but not provided
    #[error("Credentials are required")]
    CredentialsRequired,
    /// The target's database driver is not compiled into this build
    #[error("No {driver} driver is enabled; enable one of these crate features: {features}")]
    DriverNotEnabled {
        /// Driver family of the requested target (e.g. `postgres`)
        driver: &'static str,
        /// Crate features that would provide the driver
        features: &'static str,
    },
    /// A requested connection option cannot be applied by the selected backend
    #[error("Unsupported connection option: {0}")]
    UnsupportedOption(String),
    /// A TLS certificate or key file could not be read
    #[error("Failed to read TLS file {}: {source}", path.display())]
    TlsFile {
        /// Path of the certificate or key file
        path: std::path::PathBuf,
        /// Underlying IO error
        source: std::io::Error,
    },
    /// Generic database error
    #[error(transparent)]
    Database(#[from] switchy_database::DatabaseError),
}

/// Initializes a database connection based on active feature flags.
///
/// This function selects the appropriate database backend based on compile-time
/// features (e.g., `sqlite-rusqlite`, `postgres-raw`, `turso`) and returns a
/// boxed trait object implementing the `Database` interface.
///
/// # Panics
///
/// * If invalid features are specified for the crate
///
/// # Errors
///
/// * [`InitDbError::CredentialsRequired`] when a credentials-based backend is active and `creds` is `None`
/// * `InitDbError::InitSqlite` when `sqlite-rusqlite` initialization fails (when enabled)
/// * `InitDbError::InitPostgres` when `postgres` backend initialization fails (when enabled)
/// * `InitDbError::InitDatabase` when sqlx/raw `PostgreSQL` initialization fails (when enabled)
/// * `InitDbError::InitSqliteSqlxDatabase` when `sqlite-sqlx` initialization fails (when enabled)
/// * `InitDbError::InitTurso` when `turso` initialization fails (when enabled)
/// * `InitDbError::InitDuckDb` when `duckdb` initialization fails (when enabled)
/// * [`InitDbError::Database`] when simulator or backend database wrapping fails
///
/// # Examples
///
/// ```rust,no_run
/// use switchy_database_connection::{init, Credentials};
///
/// # async fn example() -> Result<(), switchy_database_connection::InitDbError> {
/// let creds = Credentials::from_url("postgres://user:pass@localhost:5432/moosicbox")
///     .expect("URL should parse");
///
/// # #[cfg(any(feature = "_sqlite", feature = "duckdb"))]
/// let _db = init(None, Some(creds)).await?;
/// # #[cfg(not(any(feature = "_sqlite", feature = "duckdb")))]
/// # let _db = init(Some(creds)).await?;
/// # Ok(())
/// # }
/// ```
#[allow(clippy::branches_sharing_code, clippy::unused_async)]
pub async fn init(
    #[cfg(any(feature = "_sqlite", feature = "duckdb"))]
    #[allow(unused)]
    path: Option<&std::path::Path>,
    #[allow(unused)] creds: Option<Credentials>,
) -> Result<Box<dyn Database>, InitDbError> {
    #[cfg(feature = "simulator")]
    {
        // Convert Path to string for the simulator
        #[cfg(any(feature = "_sqlite", feature = "duckdb"))]
        let path_str = path.as_ref().map(|p| p.to_string_lossy().to_string());
        Ok(Box::new(
            switchy_database::simulator::SimulationDatabase::new_for_path(
                #[cfg(any(feature = "_sqlite", feature = "duckdb"))]
                path_str.as_deref(),
                #[cfg(not(any(feature = "_sqlite", feature = "duckdb")))]
                None,
            )
            .unwrap(),
        ))
    }

    #[cfg(not(feature = "simulator"))]
    {
        if cfg!(all(
            feature = "postgres-native-tls",
            feature = "postgres-raw"
        )) {
            #[cfg(all(feature = "postgres-native-tls", feature = "postgres-raw"))]
            return Ok(init_postgres_raw_native_tls(
                creds.ok_or(InitDbError::CredentialsRequired)?,
            )
            .await?);
            #[cfg(not(all(feature = "postgres-native-tls", feature = "postgres-raw")))]
            panic!("Invalid database features")
        } else if cfg!(all(feature = "postgres-openssl", feature = "postgres-raw")) {
            #[cfg(all(feature = "postgres-openssl", feature = "postgres-raw"))]
            return Ok(
                init_postgres_raw_openssl(creds.ok_or(InitDbError::CredentialsRequired)?).await?,
            );
            #[cfg(not(all(feature = "postgres-openssl", feature = "postgres-raw")))]
            panic!("Invalid database features")
        } else if cfg!(feature = "postgres-raw") {
            #[cfg(feature = "postgres-raw")]
            return Ok(
                init_postgres_raw_no_tls(creds.ok_or(InitDbError::CredentialsRequired)?).await?,
            );
            #[cfg(not(feature = "postgres-raw"))]
            panic!("Invalid database features")
        } else if cfg!(feature = "postgres-sqlx") {
            #[cfg(feature = "postgres-sqlx")]
            return Ok(init_postgres_sqlx(creds.ok_or(InitDbError::CredentialsRequired)?).await?);
            #[cfg(not(feature = "postgres-sqlx"))]
            panic!("Invalid database features")
        } else if cfg!(feature = "turso") {
            #[cfg(feature = "turso")]
            return Ok(init_turso_local(path).await?);
            #[cfg(not(feature = "turso"))]
            panic!("Invalid database features")
        } else if cfg!(feature = "duckdb") {
            #[cfg(feature = "duckdb")]
            return Ok(init_duckdb(path)?);
            #[cfg(not(feature = "duckdb"))]
            panic!("Invalid database features")
        } else if cfg!(feature = "sqlite-rusqlite") {
            #[cfg(feature = "sqlite-rusqlite")]
            return Ok(init_sqlite_rusqlite(path)?);
            #[cfg(not(feature = "sqlite-rusqlite"))]
            panic!("Invalid database features")
        } else if cfg!(feature = "sqlite-sqlx") {
            #[cfg(all(
                not(feature = "postgres"),
                feature = "_sqlite",
                feature = "sqlite-sqlx"
            ))]
            return Ok(init_sqlite_sqlx(path).await?);
            #[cfg(not(all(
                not(feature = "postgres"),
                feature = "_sqlite",
                feature = "sqlite-sqlx"
            )))]
            panic!("Invalid database features")
        }
        panic!("Invalid database features")
    }
}

/// Initializes a non-SQLite database connection based on active feature flags.
///
/// This function is similar to `init` but specifically for non-SQLite backends
/// (e.g., `PostgreSQL`). It selects the appropriate database based on compile-time
/// features and returns a boxed trait object implementing the `Database` interface.
///
/// # Panics
///
/// * If invalid features are specified for the crate
///
/// # Errors
///
/// * [`InitDbError::CredentialsRequired`] when a credentials-based backend is active and `creds` is `None`
/// * `InitDbError::InitPostgres` when `postgres` backend initialization fails (when enabled)
/// * `InitDbError::InitDatabase` when sqlx/raw `PostgreSQL` initialization fails (when enabled)
///
/// # Examples
///
/// ```rust,no_run
/// use switchy_database_connection::{init_default_non_sqlite, Credentials};
///
/// # async fn example() -> Result<(), switchy_database_connection::InitDbError> {
/// let creds = Credentials::from_url("postgres://user:pass@localhost:5432/moosicbox")
///     .expect("URL should parse");
///
/// let _db = init_default_non_sqlite(Some(creds)).await?;
/// # Ok(())
/// # }
/// ```
#[allow(clippy::branches_sharing_code, clippy::unused_async)]
pub async fn init_default_non_sqlite(
    #[allow(unused)] creds: Option<Credentials>,
) -> Result<Box<dyn Database>, InitDbError> {
    if cfg!(all(
        feature = "postgres-native-tls",
        feature = "postgres-raw"
    )) {
        #[cfg(all(feature = "postgres-native-tls", feature = "postgres-raw"))]
        return Ok(
            init_postgres_raw_native_tls(creds.ok_or(InitDbError::CredentialsRequired)?).await?,
        );
        #[cfg(not(all(feature = "postgres-native-tls", feature = "postgres-raw")))]
        panic!("Invalid database features")
    } else if cfg!(all(feature = "postgres-openssl", feature = "postgres-raw")) {
        #[cfg(all(feature = "postgres-openssl", feature = "postgres-raw"))]
        return Ok(
            init_postgres_raw_openssl(creds.ok_or(InitDbError::CredentialsRequired)?).await?,
        );
        #[cfg(not(all(feature = "postgres-openssl", feature = "postgres-raw")))]
        panic!("Invalid database features")
    } else if cfg!(feature = "postgres-raw") {
        #[cfg(feature = "postgres-raw")]
        return Ok(init_postgres_raw_no_tls(creds.ok_or(InitDbError::CredentialsRequired)?).await?);
        #[cfg(not(feature = "postgres-raw"))]
        panic!("Invalid database features")
    } else if cfg!(feature = "postgres-sqlx") {
        #[cfg(feature = "postgres-sqlx")]
        return Ok(init_postgres_sqlx(creds.ok_or(InitDbError::CredentialsRequired)?).await?);
        #[cfg(not(feature = "postgres-sqlx"))]
        panic!("Invalid database features")
    }

    panic!("Invalid database features")
}

/// Errors that can occur when initializing a `SQLite` connection via `rusqlite`
#[cfg(feature = "sqlite-rusqlite")]
#[derive(Debug, Error)]
pub enum InitSqliteRusqliteError {
    /// Rusqlite database error
    #[error(transparent)]
    Sqlite(#[from] ::rusqlite::Error),
}

/// Errors that can occur when initializing a `DuckDB` connection
#[cfg(feature = "duckdb")]
#[derive(Debug, Error)]
pub enum InitDuckDbError {
    /// `DuckDB` database error
    #[error(transparent)]
    DuckDb(#[from] ::duckdb::Error),
    /// Invalid `DuckDB` option in environment variable
    #[error("Invalid DuckDB configuration: {0}")]
    InvalidConfig(String),
}

#[cfg(feature = "duckdb")]
fn parse_duckdb_mode(value: &str) -> Result<switchy_database::duckdb::DuckDbMode, InitDuckDbError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "deterministic" => Ok(switchy_database::duckdb::DuckDbMode::Deterministic),
        "pooled" => Ok(switchy_database::duckdb::DuckDbMode::Pooled),
        _ => Err(InitDuckDbError::InvalidConfig(format!(
            "SWITCHY_DUCKDB_MODE must be 'deterministic' or 'pooled' (got '{value}')"
        ))),
    }
}

#[cfg(feature = "duckdb")]
fn parse_duckdb_consistency(
    value: &str,
) -> Result<switchy_database::duckdb::DuckDbConsistency, InitDuckDbError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "strict" => Ok(switchy_database::duckdb::DuckDbConsistency::Strict),
        "relaxed" => Ok(switchy_database::duckdb::DuckDbConsistency::Relaxed),
        _ => Err(InitDuckDbError::InvalidConfig(format!(
            "SWITCHY_DUCKDB_CONSISTENCY must be 'strict' or 'relaxed' (got '{value}')"
        ))),
    }
}

#[cfg(feature = "duckdb")]
fn duckdb_config_from_env() -> Result<switchy_database::duckdb::DuckDbConfig, InitDuckDbError> {
    let mut config = switchy_database::duckdb::DuckDbConfig::default();

    if let Ok(mode) = std::env::var("SWITCHY_DUCKDB_MODE") {
        config.mode = parse_duckdb_mode(&mode)?;
    }

    if let Ok(consistency) = std::env::var("SWITCHY_DUCKDB_CONSISTENCY") {
        config.consistency = parse_duckdb_consistency(&consistency)?;
    }

    Ok(config)
}

/// Initializes a `DuckDB` database connection.
///
/// Creates a connection pool with 5 connections. If no path is provided,
/// creates an in-memory database.
///
/// # Errors
///
/// * Propagates [`InitDuckDbError::InvalidConfig`] when `SWITCHY_DUCKDB_MODE` or
///   `SWITCHY_DUCKDB_CONSISTENCY` is set to an unsupported value
/// * Propagates [`InitDuckDbError::DuckDb`] when opening one of the `DuckDB` connections fails
#[cfg(feature = "duckdb")]
pub fn init_duckdb(
    db_location: Option<&std::path::Path>,
) -> Result<Box<dyn Database>, InitDuckDbError> {
    init_duckdb_with_options(db_location, duckdb_config_from_env()?)
}

/// Initializes a `DuckDB` database connection with explicit backend options.
///
/// # Errors
///
/// * Propagates [`InitDuckDbError::DuckDb`] when opening one of the `DuckDB` connections fails
#[cfg(feature = "duckdb")]
pub fn init_duckdb_with_options(
    db_location: Option<&std::path::Path>,
    config: switchy_database::duckdb::DuckDbConfig,
) -> Result<Box<dyn Database>, InitDuckDbError> {
    open_duckdb(db_location, false, config, 5)
}

/// Open `pool_size` `DuckDB` connections (shared in deterministic mode).
#[cfg(feature = "duckdb")]
fn open_duckdb(
    db_location: Option<&std::path::Path>,
    read_only: bool,
    config: switchy_database::duckdb::DuckDbConfig,
    pool_size: usize,
) -> Result<Box<dyn Database>, InitDuckDbError> {
    use std::sync::Arc;

    use switchy_async::sync::Mutex;
    use switchy_database::duckdb::DuckDbMode;

    let open = || -> Result<::duckdb::Connection, InitDuckDbError> {
        Ok(match db_location {
            Some(path) if read_only => {
                let flags =
                    ::duckdb::Config::default().access_mode(::duckdb::AccessMode::ReadOnly)?;
                ::duckdb::Connection::open_with_flags(path, flags)?
            }
            Some(path) => ::duckdb::Connection::open(path)?,
            None if read_only => {
                return Err(InitDuckDbError::InvalidConfig(
                    "an in-memory DuckDB database cannot be opened read-only".to_string(),
                ));
            }
            None => ::duckdb::Connection::open_in_memory()?,
        })
    };

    let pool_size = pool_size.max(1);
    let connections = match config.mode {
        DuckDbMode::Deterministic => {
            let shared = Arc::new(Mutex::new(open()?));
            (0..pool_size).map(|_| Arc::clone(&shared)).collect()
        }
        DuckDbMode::Pooled => (0..pool_size)
            .map(|_| open().map(|conn| Arc::new(Mutex::new(conn))))
            .collect::<Result<Vec<_>, _>>()?,
    };

    Ok(Box::new(
        switchy_database::duckdb::DuckDbDatabase::new_with_config(connections, config),
    ))
}

/// Initializes a read-only `DuckDB` database connection.
///
/// Creates a connection pool with 5 connections opened in read-only mode.
///
/// # Errors
///
/// * Propagates [`InitDuckDbError::InvalidConfig`] when `SWITCHY_DUCKDB_MODE` or
///   `SWITCHY_DUCKDB_CONSISTENCY` is set to an unsupported value
/// * Propagates [`InitDuckDbError::DuckDb`] when opening one of the read-only `DuckDB` connections fails
///
#[cfg(feature = "duckdb")]
pub fn init_duckdb_read_only(
    db_location: &std::path::Path,
) -> Result<Box<dyn Database>, InitDuckDbError> {
    init_duckdb_read_only_with_options(db_location, duckdb_config_from_env()?)
}

/// Initializes a read-only `DuckDB` database connection with explicit backend options.
///
/// # Errors
///
/// * Propagates [`InitDuckDbError::DuckDb`] when opening one of the read-only `DuckDB` connections fails
///
#[cfg(feature = "duckdb")]
pub fn init_duckdb_read_only_with_options(
    db_location: &std::path::Path,
    config: switchy_database::duckdb::DuckDbConfig,
) -> Result<Box<dyn Database>, InitDuckDbError> {
    open_duckdb(Some(db_location), true, config, 5)
}

/// Initializes a `SQLite` database connection using rusqlite.
///
/// Creates a connection pool with 5 connections. If no path is provided,
/// creates an in-memory database with a unique identifier.
///
/// # Errors
///
/// * Propagates [`InitSqliteRusqliteError::Sqlite`] when opening or configuring a `rusqlite` connection fails
///
/// # Panics
///
/// * If the `simulator` db connection fails to be initialized
#[cfg(feature = "sqlite-rusqlite")]
#[allow(unused, unreachable_code)]
pub fn init_sqlite_rusqlite(
    db_location: Option<&std::path::Path>,
) -> Result<Box<dyn Database>, InitSqliteRusqliteError> {
    #[cfg(feature = "simulator")]
    {
        // Convert Path to string for the simulator
        let path_str = db_location
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        return Ok(Box::new(
            switchy_database::simulator::SimulationDatabase::new_for_path(path_str.as_deref())
                .unwrap(),
        ));
    }

    let db_url = db_location.map_or_else(
        || unique_memory_db_uri("rusqlite"),
        |p| p.to_string_lossy().into_owned(),
    );

    let mut connections = Vec::new();
    for _ in 0..5 {
        let conn = ::rusqlite::Connection::open(&db_url)?;
        conn.busy_timeout(std::time::Duration::from_millis(10))?;

        connections.push(std::sync::Arc::new(switchy_async::sync::Mutex::new(conn)));
    }

    Ok(Box::new(switchy_database::rusqlite::RusqliteDatabase::new(
        connections,
    )))
}

/// A unique shared-cache in-memory `SQLite` URI, so every pooled connection sees the same
/// private database.
#[cfg(any(feature = "sqlite-rusqlite", feature = "sqlite-sqlx"))]
fn unique_memory_db_uri(prefix: &str) -> String {
    use std::sync::atomic::AtomicU64;

    static ID: AtomicU64 = AtomicU64::new(0);

    let id = ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());

    format!("file:{prefix}_memdb_{id}_{timestamp}:?mode=memory&cache=shared&uri=true")
}

/// How a typed `SQLite` opener may access storage.
#[cfg(feature = "sqlite-rusqlite")]
#[derive(Debug, Clone, Copy)]
pub enum SqliteAccess {
    /// Existing database only; never create or write.
    ReadOnly,
    /// Existing writable database only.
    ReadWrite,
    /// Create a writable database if missing.
    ReadWriteCreate,
}

/// Explicit `SQLite` opening policy. Paths are not interpreted as URIs unless opted in.
#[cfg(feature = "sqlite-rusqlite")]
#[derive(Debug, Clone)]
pub struct SqliteOpenOptions {
    /// Storage access policy.
    pub access: SqliteAccess,
    /// Interpret the filename as a `SQLite` URI.
    pub allow_uri: bool,
    /// Time spent waiting for `SQLite` locks.
    pub busy_timeout: std::time::Duration,
    /// Enforce foreign key constraints on every opened connection.
    pub foreign_keys: bool,
    /// Number of independently leased connections (must be nonzero).
    pub connections: std::num::NonZeroUsize,
}

/// Open `SQLite` with explicit access and connection-local settings.
///
/// # Errors
/// Returns driver errors for invalid paths, permissions, unsupported URI options or settings.
#[cfg(feature = "sqlite-rusqlite")]
pub fn open_sqlite_rusqlite(
    path: &std::path::Path,
    options: &SqliteOpenOptions,
) -> Result<switchy_database::rusqlite::RusqliteDatabase, InitSqliteRusqliteError> {
    open_sqlite_rusqlite_with_policy(path, options, false)
}

/// Open a private disposable `SQLite` spool with a bounded 1 MiB page cache.
///
/// Journaling and synchronization are disabled, temporary storage is file-backed,
/// and memory mapping is prohibited on every connection. This policy is only suitable for reconstructible temporary
/// data, never canonical storage. The caller owns removal after closing the database.
///
/// # Errors
/// Returns driver errors when opening or configuring any connection fails.
#[cfg(feature = "sqlite-rusqlite")]
pub fn open_sqlite_rusqlite_spool(
    path: &std::path::Path,
) -> Result<switchy_database::rusqlite::RusqliteDatabase, InitSqliteRusqliteError> {
    open_sqlite_rusqlite_with_policy(
        path,
        &SqliteOpenOptions {
            access: SqliteAccess::ReadWriteCreate,
            allow_uri: false,
            busy_timeout: std::time::Duration::ZERO,
            foreign_keys: false,
            connections: std::num::NonZeroUsize::MIN,
        },
        true,
    )
}

/// Initialize a private disposable `SQLite` database with file-backed temporary storage.
///
/// Uses the same bounded, non-durable policy as [`open_sqlite_rusqlite_spool`].
/// Never use this initializer for canonical data.
///
/// # Errors
/// * Returns driver errors when opening or configuring the connection fails.
#[cfg(feature = "sqlite-rusqlite")]
pub fn init_sqlite_disposable(
    path: &std::path::Path,
) -> Result<switchy_database::rusqlite::RusqliteDatabase, InitSqliteRusqliteError> {
    open_sqlite_rusqlite_spool(path)
}

#[cfg(feature = "sqlite-rusqlite")]
fn configure_sqlite_disposable(
    connection: &::rusqlite::Connection,
) -> Result<(), ::rusqlite::Error> {
    connection.pragma_update(None, "journal_mode", "OFF")?;
    connection.pragma_update(None, "synchronous", "OFF")?;
    connection.pragma_update(None, "cache_size", -1024)?;
    connection.pragma_update(None, "mmap_size", 0)?;
    connection.pragma_update(None, "temp_store", "FILE")?;
    Ok(())
}

#[cfg(feature = "sqlite-rusqlite")]
fn open_sqlite_rusqlite_with_policy(
    path: &std::path::Path,
    options: &SqliteOpenOptions,
    disposable: bool,
) -> Result<switchy_database::rusqlite::RusqliteDatabase, InitSqliteRusqliteError> {
    use ::rusqlite::OpenFlags;
    let mut flags = match options.access {
        SqliteAccess::ReadOnly => OpenFlags::SQLITE_OPEN_READ_ONLY,
        SqliteAccess::ReadWrite => OpenFlags::SQLITE_OPEN_READ_WRITE,
        SqliteAccess::ReadWriteCreate => {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        }
    };
    if options.allow_uri {
        flags |= OpenFlags::SQLITE_OPEN_URI;
    }
    let mut connections = Vec::with_capacity(options.connections.get());
    for _ in 0..options.connections.get() {
        let connection = ::rusqlite::Connection::open_with_flags(path, flags)?;
        connection.busy_timeout(options.busy_timeout)?;
        connection.pragma_update(None, "foreign_keys", options.foreign_keys)?;
        if disposable {
            configure_sqlite_disposable(&connection)?;
        }
        connections.push(std::sync::Arc::new(switchy_async::sync::Mutex::new(
            connection,
        )));
    }
    Ok(switchy_database::rusqlite::RusqliteDatabase::new(
        connections,
    ))
}

/// Errors that can occur when initializing a `PostgreSQL` connection
#[cfg(feature = "postgres")]
#[derive(Debug, Error)]
pub enum InitPostgresError {
    /// Tokio-postgres connection error
    #[cfg(feature = "postgres-raw")]
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    /// Sqlx `PostgreSQL` error
    #[cfg(feature = "postgres-sqlx")]
    #[error(transparent)]
    PostgresSqlx(#[from] sqlx::Error),
}

/// Errors that can occur when initializing a `SQLite` connection via `sqlx`
#[cfg(any(
    feature = "sqlite-sqlx",
    all(
        feature = "sqlx",
        not(feature = "postgres"),
        not(feature = "postgres-sqlx"),
        not(feature = "sqlite-rusqlite")
    )
))]
#[derive(Debug, Error)]
pub enum InitSqliteSqlxDatabaseError {
    /// Sqlx `SQLite` error
    #[error(transparent)]
    SqliteSqlx(#[from] sqlx::Error),
}

/// Initializes a `SQLite` database connection using sqlx.
///
/// Creates a connection pool with 5 connections. If no path is provided,
/// creates an in-memory database with a unique identifier.
///
/// # Errors
///
/// * Propagates [`InitSqliteSqlxDatabaseError::SqliteSqlx`] when creating the sqlx `SQLite` pool fails
///
/// # Panics
///
/// * If the `simulator` db connection fails to be initialized
#[cfg(feature = "sqlite-sqlx")]
#[allow(unused, unreachable_code)]
pub async fn init_sqlite_sqlx(
    db_location: Option<&std::path::Path>,
) -> Result<Box<dyn Database>, InitSqliteSqlxDatabaseError> {
    use std::sync::Arc;

    use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
    use switchy_database::sqlx::sqlite::SqliteSqlxDatabase;

    const CONNECTION_POOL_SIZE: u8 = 5;

    #[cfg(feature = "simulator")]
    {
        // Convert Path to string for the simulator
        let path_str = db_location
            .as_ref()
            .map(|p| p.to_string_lossy().to_string());
        return Ok(Box::new(
            switchy_database::simulator::SimulationDatabase::new_for_path(path_str.as_deref())
                .unwrap(),
        ));
    }

    let connect_options = SqliteConnectOptions::new();
    let mut connect_options = if let Some(db_location) = db_location {
        connect_options
            .filename(db_location)
            .create_if_missing(true)
    } else {
        connect_options.filename(unique_memory_db_uri("sqlx"))
    };

    let pool = SqlitePoolOptions::new()
        .max_connections(CONNECTION_POOL_SIZE.into())
        .connect_with(connect_options)
        .await?;

    Ok(Box::new(SqliteSqlxDatabase::new(Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))))
}

/// Errors that can occur when initializing a Turso database connection
#[cfg(feature = "turso")]
#[derive(Debug, Error)]
pub enum InitTursoError {
    /// Turso database error
    #[error(transparent)]
    Turso(#[from] switchy_database::turso::TursoDatabaseError),
}

/// Initializes a local Turso database connection.
///
/// If no path is provided, creates an in-memory database using `:memory:`.
///
/// # Errors
///
/// * Propagates [`InitTursoError::Turso`] when opening the local Turso database fails
#[cfg(feature = "turso")]
pub async fn init_turso_local(
    path: Option<&std::path::Path>,
) -> Result<Box<dyn Database>, InitTursoError> {
    let mut builder = builder().turso();
    if let Some(path) = path {
        builder.path(path);
    } else {
        builder.in_memory();
    }
    builder.build().await
}

/// Errors that can occur during database initialization
#[cfg(feature = "postgres")]
#[derive(Debug, Error)]
pub enum InitDatabaseError {
    /// `OpenSSL` error during TLS setup
    #[cfg(all(feature = "postgres-openssl", feature = "postgres-raw"))]
    #[error(transparent)]
    OpenSsl(#[from] openssl::error::ErrorStack),
    /// Native-tls error during TLS setup
    #[cfg(all(feature = "postgres-native-tls", feature = "postgres-raw"))]
    #[error(transparent)]
    NativeTls(#[from] native_tls::Error),
    /// Tokio-postgres connection error
    #[cfg(feature = "postgres-raw")]
    #[error(transparent)]
    Postgres(#[from] tokio_postgres::Error),
    /// Sqlx `PostgreSQL` error
    #[cfg(feature = "postgres-sqlx")]
    #[error(transparent)]
    PostgresSqlx(#[from] sqlx::Error),
    /// Deadpool connection pool build error
    #[cfg(feature = "postgres-raw")]
    #[error(transparent)]
    DeadpoolBuildError(#[from] deadpool_postgres::BuildError),
    /// Invalid connection options provided
    #[error("Invalid Connection Options")]
    InvalidConnectionOptions,
}

/// Initializes a `PostgreSQL` database connection using sqlx.
///
/// Creates a connection pool with 5 connections using the provided credentials.
///
/// # Errors
///
/// * Propagates [`InitDatabaseError::PostgresSqlx`] when creating the sqlx `PostgreSQL` pool fails
#[cfg(feature = "postgres-sqlx")]
#[allow(unused)]
pub async fn init_postgres_sqlx(
    creds: Credentials,
) -> Result<Box<dyn Database>, InitDatabaseError> {
    use std::sync::Arc;

    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use switchy_database::sqlx::postgres::PostgresSqlxDatabase;

    let connect_options = PgConnectOptions::new();
    let mut connect_options = connect_options
        .host(&creds.host)
        .database(&creds.name)
        .username(&creds.user);

    if let Some(port) = creds.port {
        connect_options = connect_options.port(port);
    }

    if let Some(db_password) = &creds.password {
        connect_options = connect_options.password(db_password);
    }

    let pool = PgPoolOptions::new()
        .max_connections(5)
        .connect_with(connect_options)
        .await?;

    Ok(Box::new(PostgresSqlxDatabase::new(Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))))
}

/// Errors that can occur when initializing a `MySQL` connection via `sqlx`
#[cfg(feature = "mysql-sqlx")]
#[derive(Debug, Error)]
pub enum InitMySqlSqlxError {
    /// Sqlx `MySQL` error
    #[error(transparent)]
    MySqlSqlx(#[from] sqlx::Error),
}

/// Initializes a `MySQL` database connection using sqlx.
///
/// Creates a connection pool with 5 connections using the provided credentials.
///
/// # Errors
///
/// * Propagates [`InitMySqlSqlxError::MySqlSqlx`] when creating the sqlx `MySQL` pool fails
#[cfg(feature = "mysql-sqlx")]
#[allow(unused)]
pub async fn init_mysql_sqlx(creds: Credentials) -> Result<Box<dyn Database>, InitMySqlSqlxError> {
    use std::sync::Arc;

    use sqlx::mysql::{MySqlConnectOptions, MySqlPoolOptions};
    use switchy_database::sqlx::mysql::MySqlSqlxDatabase;

    let connect_options = MySqlConnectOptions::new()
        .host(&creds.host)
        .database(&creds.name)
        .username(&creds.user);

    let connect_options = if let Some(port) = creds.port {
        connect_options.port(port)
    } else {
        connect_options
    };

    let connect_options = if let Some(db_password) = &creds.password {
        connect_options.password(db_password)
    } else {
        connect_options
    };

    let pool = MySqlPoolOptions::new()
        .max_connections(5)
        .connect_with(connect_options)
        .await?;

    Ok(Box::new(MySqlSqlxDatabase::new(Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))))
}

/// Initializes a `PostgreSQL` database connection using tokio-postgres with native-tls.
///
/// Creates a connection pool with 5 connections. For localhost connections,
/// accepts invalid hostnames to support self-signed certificates.
///
/// # Errors
///
/// * Propagates [`InitDatabaseError::NativeTls`] when building the native TLS connector fails
/// * Propagates [`InitDatabaseError::Postgres`] when configuring the `PostgreSQL` manager fails
/// * Propagates [`InitDatabaseError::DeadpoolBuildError`] when building the connection pool fails
#[cfg(all(feature = "postgres-native-tls", feature = "postgres-raw"))]
#[allow(unused, clippy::unused_async)]
pub async fn init_postgres_raw_native_tls(
    creds: Credentials,
) -> Result<Box<dyn Database>, InitDatabaseError> {
    use deadpool_postgres::{ManagerConfig, RecyclingMethod};
    use postgres_native_tls::MakeTlsConnector;
    use switchy_database::postgres::postgres::PostgresDatabase;

    let mut config = tokio_postgres::Config::new();
    config
        .host(&creds.host)
        .dbname(&creds.name)
        .user(&creds.user)
        // Match sqlx, which always starts sessions in UTC.
        .options("-c TimeZone=UTC");

    if let Some(port) = creds.port {
        config.port(port);
    }

    if let Some(db_password) = &creds.password {
        config.password(db_password);
    }

    let mut builder = native_tls::TlsConnector::builder();

    match creds.host.to_lowercase().as_str() {
        "localhost" | "127.0.0.1" | "0.0.0.0" => {
            builder.danger_accept_invalid_hostnames(true);
        }
        _ => {}
    }

    let connector = MakeTlsConnector::new(builder.build()?);

    let manager_config = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let manager = deadpool_postgres::Manager::from_config(config, connector, manager_config);
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(5)
        .build()?;

    Ok(Box::new(PostgresDatabase::new(pool)))
}

/// Initializes a `PostgreSQL` database connection using tokio-postgres with `OpenSSL`.
///
/// Creates a connection pool with 5 connections. For localhost connections,
/// disables certificate verification to support self-signed certificates.
///
/// # Errors
///
/// * Propagates [`InitDatabaseError::OpenSsl`] when building the OpenSSL TLS connector fails
/// * Propagates [`InitDatabaseError::Postgres`] when configuring the `PostgreSQL` manager fails
/// * Propagates [`InitDatabaseError::DeadpoolBuildError`] when building the connection pool fails
#[cfg(all(feature = "postgres-openssl", feature = "postgres-raw"))]
#[allow(unused, clippy::unused_async)]
pub async fn init_postgres_raw_openssl(
    creds: Credentials,
) -> Result<Box<dyn Database>, InitDatabaseError> {
    use deadpool_postgres::{ManagerConfig, RecyclingMethod};
    use openssl::ssl::{SslConnector, SslMethod, SslVerifyMode};
    use postgres_openssl::MakeTlsConnector;
    use switchy_database::postgres::postgres::PostgresDatabase;

    let mut config = tokio_postgres::Config::new();
    config
        .host(&creds.host)
        .dbname(&creds.name)
        .user(&creds.user)
        // Match sqlx, which always starts sessions in UTC.
        .options("-c TimeZone=UTC");

    if let Some(port) = creds.port {
        config.port(port);
    }

    if let Some(db_password) = &creds.password {
        config.password(db_password);
    }

    let mut builder = SslConnector::builder(SslMethod::tls())?;

    match creds.host.to_lowercase().as_str() {
        "localhost" | "127.0.0.1" | "0.0.0.0" => {
            builder.set_verify(SslVerifyMode::NONE);
        }
        _ => {}
    }

    let connector = MakeTlsConnector::new(builder.build());

    let manager_config = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let manager = deadpool_postgres::Manager::from_config(config, connector, manager_config);
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(5)
        .build()?;

    Ok(Box::new(PostgresDatabase::new(pool)))
}

/// Initializes a `PostgreSQL` database connection using tokio-postgres without TLS.
///
/// Creates a connection pool with 5 connections using the provided credentials.
///
/// # Errors
///
/// * Propagates [`InitDatabaseError::Postgres`] when configuring the `PostgreSQL` manager fails
/// * Propagates [`InitDatabaseError::DeadpoolBuildError`] when building the connection pool fails
#[cfg(feature = "postgres-raw")]
#[allow(unused, clippy::unused_async)]
pub async fn init_postgres_raw_no_tls(
    creds: Credentials,
) -> Result<Box<dyn Database>, InitDatabaseError> {
    use deadpool_postgres::{ManagerConfig, RecyclingMethod};
    use switchy_database::postgres::postgres::PostgresDatabase;

    let mut config = tokio_postgres::Config::new();
    config
        .host(&creds.host)
        .dbname(&creds.name)
        .user(&creds.user)
        // Match sqlx, which always starts sessions in UTC.
        .options("-c TimeZone=UTC");

    if let Some(port) = creds.port {
        config.port(port);
    }

    if let Some(db_password) = &creds.password {
        config.password(db_password);
    }

    let connector = tokio_postgres::NoTls;

    let manager_config = ManagerConfig {
        recycling_method: RecyclingMethod::Fast,
    };
    let manager = deadpool_postgres::Manager::from_config(config, connector, manager_config);
    let pool = deadpool_postgres::Pool::builder(manager)
        .max_size(5)
        .build()?;

    Ok(Box::new(PostgresDatabase::new(pool)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "sqlite-rusqlite")]
    #[test]
    fn disposable_policy_overrides_memory_temp_storage() {
        let connection = ::rusqlite::Connection::open_in_memory().unwrap();
        connection
            .pragma_update(None, "temp_store", "MEMORY")
            .unwrap();
        configure_sqlite_disposable(&connection).unwrap();
        for (setting, expected) in [
            ("temp_store", 1_i64),
            ("cache_size", -1024),
            ("synchronous", 0),
        ] {
            let actual: i64 = connection
                .pragma_query_value(None, setting, |row| row.get(0))
                .unwrap();
            assert_eq!(actual, expected, "{setting}");
        }
        let journal: String = connection
            .pragma_query_value(None, "journal_mode", |row| row.get(0))
            .unwrap();
        assert_eq!(journal, "off");
    }

    #[test_log::test]
    fn test_credentials_from_url_postgres_with_password() {
        let url = "postgres://user:pass123@localhost:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "localhost");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), Some("pass123"));
    }

    #[test_log::test]
    fn test_credentials_from_url_postgres_without_password() {
        let url = "postgres://user@localhost:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "localhost");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), None);
    }

    #[test_log::test]
    fn test_credentials_from_url_postgresql_scheme() {
        let url = "postgresql://user:pass@host:1234/database";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "host");
        assert_eq!(creds.port(), Some(1234));
        assert_eq!(creds.name(), "database");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), Some("pass"));
    }

    #[test_log::test]
    fn test_credentials_from_url_mysql_scheme() {
        let url = "mysql://dbuser:dbpass@dbhost:3306/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "dbhost");
        assert_eq!(creds.port(), Some(3306));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "dbuser");
        assert_eq!(creds.password(), Some("dbpass"));
    }

    #[test_log::test]
    fn test_credentials_from_url_with_special_chars_in_password() {
        let url = "postgres://user:p@ss:w0rd!@localhost:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "localhost");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), Some("p@ss:w0rd!"));
    }

    #[test_log::test]
    fn test_credentials_from_url_with_trailing_whitespace() {
        let url = "  postgres://user:pass@localhost:5432/mydb  ";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "localhost");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), Some("pass"));
    }

    #[test_log::test]
    fn test_credentials_from_url_invalid_no_scheme_separator() {
        let url = "postgresuser:pass@localhost:5432/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(result, Err(CredentialsParseError::InvalidUrl)));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_database() {
        let url = "postgres://user:pass@localhost:5432/";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::MissingDatabase)
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_database_no_slash() {
        let url = "postgres://user:pass@localhost:5432";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::MissingDatabase)
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_host() {
        let url = "postgres://user:pass@/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(result, Err(CredentialsParseError::MissingHost)));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_username() {
        let url = "postgres://@localhost:5432/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::MissingUsername)
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_username_with_password() {
        let url = "postgres://:pass@localhost:5432/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::MissingUsername)
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_missing_auth() {
        let url = "postgres://localhost:5432/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::MissingUsername)
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_unsupported_scheme() {
        let url = "mongodb://user:pass@localhost:27017/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::UnsupportedScheme(_))
        ));

        if let Err(CredentialsParseError::UnsupportedScheme(scheme)) = result {
            assert_eq!(scheme, "mongodb");
        }
    }

    #[test_log::test]
    fn test_credentials_from_url_sqlite_scheme_unsupported() {
        let url = "sqlite:///path/to/db.sqlite";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::UnsupportedScheme(_))
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_http_scheme_unsupported() {
        let url = "http://user:pass@localhost/mydb";
        let result = Credentials::from_url(url);

        assert!(matches!(
            result,
            Err(CredentialsParseError::UnsupportedScheme(_))
        ));
    }

    #[test_log::test]
    fn test_credentials_from_url_complex_host_with_domain() {
        let url = "postgres://user:pass@db.example.com:5432/production";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "db.example.com");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "production");
        assert_eq!(creds.user(), "user");
        assert_eq!(creds.password(), Some("pass"));
    }

    #[test_log::test]
    fn test_credentials_from_url_ipv4_host() {
        let url = "postgres://user:pass@192.168.1.100:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "192.168.1.100");
        assert_eq!(creds.port(), Some(5432));
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
    }

    #[test_log::test]
    fn test_credentials_from_url_localhost_without_port() {
        let url = "postgres://user:pass@localhost/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.host(), "localhost");
        assert_eq!(creds.port(), None);
        assert_eq!(creds.name(), "mydb");
        assert_eq!(creds.user(), "user");
    }

    #[test_log::test]
    fn test_credentials_from_url_database_with_underscore() {
        let url = "postgres://user:pass@localhost:5432/my_database_name";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.name(), "my_database_name");
    }

    #[test_log::test]
    fn test_credentials_from_url_username_with_underscore() {
        let url = "postgres://db_user:pass@localhost:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.user(), "db_user");
    }

    #[test_log::test]
    fn test_credentials_from_url_empty_password() {
        let url = "postgres://user:@localhost:5432/mydb";
        let creds = Credentials::from_url(url).expect("Failed to parse URL");

        assert_eq!(creds.password(), Some(""));
    }

    #[cfg(feature = "duckdb")]
    #[test_log::test]
    fn test_parse_duckdb_mode_values() {
        assert_eq!(
            parse_duckdb_mode("deterministic").expect("mode should parse"),
            switchy_database::duckdb::DuckDbMode::Deterministic
        );
        assert_eq!(
            parse_duckdb_mode("pooled").expect("mode should parse"),
            switchy_database::duckdb::DuckDbMode::Pooled
        );
        assert_eq!(
            parse_duckdb_mode("POOLED").expect("mode should parse case-insensitively"),
            switchy_database::duckdb::DuckDbMode::Pooled
        );
    }

    #[cfg(feature = "duckdb")]
    #[test_log::test]
    fn test_parse_duckdb_mode_invalid() {
        let result = parse_duckdb_mode("fast");
        assert!(matches!(result, Err(InitDuckDbError::InvalidConfig(_))));
    }

    #[cfg(feature = "duckdb")]
    #[test_log::test]
    fn test_parse_duckdb_consistency_values() {
        assert_eq!(
            parse_duckdb_consistency("strict").expect("consistency should parse"),
            switchy_database::duckdb::DuckDbConsistency::Strict
        );
        assert_eq!(
            parse_duckdb_consistency("relaxed").expect("consistency should parse"),
            switchy_database::duckdb::DuckDbConsistency::Relaxed
        );
        assert_eq!(
            parse_duckdb_consistency("RELAXED")
                .expect("consistency should parse case-insensitively"),
            switchy_database::duckdb::DuckDbConsistency::Relaxed
        );
    }

    #[cfg(feature = "duckdb")]
    #[test_log::test]
    fn test_parse_duckdb_consistency_invalid() {
        let result = parse_duckdb_consistency("eventual");
        assert!(matches!(result, Err(InitDuckDbError::InvalidConfig(_))));
    }
}
