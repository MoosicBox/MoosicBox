//! Databases that the tests of the runner share.

#![allow(dead_code)]

use std::path::Path;

use switchy_database::Database;
use switchy_schema::{
    discovery::code::{CodeMigration, CodeMigrationSource},
    runner::MigrationRunner,
};

pub const TABLE: &str = "__switchy_migrations";

/// A migration that makes the table `t_<id>`.
pub fn creates(id: &str) -> CodeMigration<'static> {
    CodeMigration::new(
        id.to_string(),
        Box::new(format!("CREATE TABLE t_{id} (id INTEGER)")),
        Some(Box::new(format!("DROP TABLE t_{id}"))),
    )
}

pub fn runner_of(
    migrations: impl IntoIterator<Item = CodeMigration<'static>>,
) -> MigrationRunner<'static> {
    let mut source = CodeMigrationSource::new();
    for migration in migrations {
        source.add_migration(migration);
    }
    MigrationRunner::new(Box::new(source))
}

pub fn runner(ids: &[&str]) -> MigrationRunner<'static> {
    runner_of(ids.iter().map(|id| creates(id)))
}

pub async fn sqlite(directory: &Path) -> Box<dyn Database> {
    switchy_database_connection::init_sqlite_sqlx(Some(&directory.join("test.db")))
        .await
        .unwrap()
}

/// A database of its own on the server of `POSTGRES_TEST_URL`, if that's set.
pub async fn postgres(name: &str) -> Option<Box<dyn Database>> {
    let url = std::env::var("POSTGRES_TEST_URL").ok()?;
    let admin = open_postgres(&url, None).await;
    admin
        .exec_raw(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
        .await
        .unwrap();
    admin
        .exec_raw(&format!("CREATE DATABASE {name}"))
        .await
        .unwrap();
    Some(open_postgres(&url, Some(name)).await)
}

/// Another connection pool to the database that [`postgres`] made.
pub async fn postgres_again(name: &str) -> Box<dyn Database> {
    open_postgres(&std::env::var("POSTGRES_TEST_URL").unwrap(), Some(name)).await
}

async fn open_postgres(url: &str, name: Option<&str>) -> Box<dyn Database> {
    use switchy_database_connection::{Credentials, init_postgres_sqlx};

    let server = Credentials::from_url(url).unwrap();
    init_postgres_sqlx(Credentials::new(
        server.host().to_string(),
        server.port(),
        name.unwrap_or_else(|| server.name()).to_string(),
        server.user().to_string(),
        server.password().map(ToString::to_string),
    ))
    .await
    .unwrap()
}

pub async fn duckdb(directory: &Path) -> Box<dyn Database> {
    switchy_database_connection::init_duckdb(Some(&directory.join("test.duckdb"))).unwrap()
}

pub async fn turso(directory: &Path) -> Box<dyn Database> {
    switchy_database_connection::init_turso_local(Some(&directory.join("test.turso")))
        .await
        .unwrap()
}

/// Every kind of database there is here.
pub async fn databases(directory: &Path, name: &str) -> Vec<(&'static str, Box<dyn Database>)> {
    let mut databases = vec![
        ("sqlite", sqlite(directory).await),
        ("duckdb", duckdb(directory).await),
        ("turso", turso(directory).await),
    ];
    if let Some(db) = postgres(name).await {
        databases.push(("postgres", db));
    }
    databases
}

/// The IDs that are applied according to the runner, in the order of the source.
pub async fn applied(runner: &MigrationRunner<'_>, db: &dyn Database) -> Vec<String> {
    runner
        .list_migrations(db)
        .await
        .unwrap()
        .into_iter()
        .filter(|x| x.applied)
        .map(|x| x.id)
        .collect()
}
