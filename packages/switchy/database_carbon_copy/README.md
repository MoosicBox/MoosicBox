# Switchy Database Carbon Copy

Copy a database's tables, indexes and rows to another database through
`switchy_database`.

The source is read with `switchy_database`'s schema introspection and the
tables are recreated on the destination with its portable schema builders, so
the two databases can use different backends (for example `SQLite` to
`PostgreSQL`) as long as the column types and values carry over. Rows are
streamed out of the source, not loaded all at once.

## Installation

```toml
[dependencies]
switchy_database_carbon_copy = "0.5.0"
```

## Usage

```rust,no_run
use switchy_database::Database;
use switchy_database_carbon_copy::{CopyError, DatabaseCloner};

async fn copy(source: &dyn Database, destination: &dyn Database) -> Result<(), CopyError> {
    let report = DatabaseCloner::new()
        .include_tables(["users", "posts", "comments", "audit_logs"])
        .exclude_columns("users", ["password_hash", "email"])
        .schema_only_tables(["audit_logs"]) // create it, but copy no rows
        .copy(source, destination)
        .await?;

    for table in &report.tables {
        println!("{}: {} rows", table.name, table.rows);
    }
    Ok(())
}
```

### Options

* `include_tables` / `exclude_tables`: which tables to copy
* `include_columns` / `exclude_columns`: which columns of a table to copy, in
  both its schema and its rows
* `schema_only_tables`: create these tables without copying their rows
* `schema_only`: create every table, copy no rows
* `data_only`: copy rows into tables the destination already has

## What is copied

* Tables (not views), with their columns, types, nullability, defaults,
  auto-increment and primary keys
* Unique constraints and indexes, when every column they cover is copied
* Foreign keys, when both tables and every column they cover are copied
* Rows, in one destination transaction: if any row fails, none are kept
  (tables already created stay)

Tables are created and filled parents first, following their foreign keys,
and each table's rows are copied in primary key order.

## Limitations

* Foreign keys lose their `ON DELETE`/`ON UPDATE` actions.
* Auto-increment counters (such as `PostgreSQL` sequences) are not moved past
  the copied ids, so the next generated id may collide with a copied one.
* `SQLite` destinations check foreign keys when the copy commits, so rows can
  arrive in any order. Other destinations check each row as it is written, so
  a row that references a later row of its own table (or of a table in a
  reference cycle) fails the copy.
* Views, triggers and other database objects are not copied.
* The source and destination must be different databases.
