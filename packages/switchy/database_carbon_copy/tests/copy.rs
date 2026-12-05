use std::sync::Arc;

use pretty_assertions::assert_eq;
use switchy_database::{
    Database, DatabaseError, DatabaseValue, Row,
    query::SortDirection,
    rusqlite::RusqliteDatabase,
    schema::{Column, DataType},
    sqlx::sqlite::SqliteSqlxDatabase,
};
use switchy_database_carbon_copy::{CopiedTable, CopyError, DatabaseCloner};

fn rusqlite() -> Box<dyn Database> {
    Box::new(RusqliteDatabase::new(vec![Arc::new(
        switchy_async::sync::Mutex::new(rusqlite::Connection::open_in_memory().unwrap()),
    )]))
}

async fn sqlx() -> Box<dyn Database> {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    Box::new(SqliteSqlxDatabase::new(Arc::new(
        switchy_async::sync::Mutex::new(pool),
    )))
}

fn column(name: &str, data_type: DataType, nullable: bool) -> Column {
    Column {
        name: name.into(),
        nullable,
        auto_increment: false,
        data_type,
        default: None,
    }
}

/// A small music library: `albums` sorts before the `artists` it references,
/// and `artists` references itself.
async fn seed(db: &dyn Database) {
    db.create_table("artists")
        .column(Column {
            auto_increment: true,
            ..column("id", DataType::BigInt, false)
        })
        .column(column("name", DataType::Text, false))
        .column(column("password", DataType::Text, true))
        .column(column("influence_id", DataType::BigInt, true))
        .primary_key("id")
        .unique_columns(["name"])
        .foreign_key_column("influence_id", "artists", "id")
        .execute(db)
        .await
        .unwrap();
    db.create_table("albums")
        .column(column("id", DataType::BigInt, false))
        .column(column("artist_id", DataType::BigInt, false))
        .column(column("title", DataType::Text, false))
        .column(Column {
            default: Some(DatabaseValue::Int64(0)),
            ..column("plays", DataType::BigInt, false)
        })
        .primary_key("id")
        .foreign_key_column("artist_id", "artists", "id")
        .execute(db)
        .await
        .unwrap();
    db.create_index("albums_title")
        .table("albums")
        .column("title")
        .execute(db)
        .await
        .unwrap();
    db.create_table("audit_log")
        .column(column("message", DataType::Text, false))
        .execute(db)
        .await
        .unwrap();

    // Rows referencing artists inserted after them.
    db.insert("artists")
        .value("id", 2)
        .value("name", "The Beatles")
        .value("password", "secret")
        .value("influence_id", DatabaseValue::Null)
        .execute(db)
        .await
        .unwrap();
    db.insert("artists")
        .value("id", 1)
        .value("name", "Oasis")
        .value("password", "hunter2")
        .value("influence_id", 2)
        .execute(db)
        .await
        .unwrap();
    for (id, artist, title) in [
        (1, 2, "Abbey Road"),
        (2, 2, "Revolver"),
        (3, 1, "Definitely Maybe"),
    ] {
        db.insert("albums")
            .value("id", id)
            .value("artist_id", artist)
            .value("title", title)
            .value("plays", id * 10)
            .execute(db)
            .await
            .unwrap();
    }
    db.insert("audit_log")
        .value("message", "seeded")
        .execute(db)
        .await
        .unwrap();
}

async fn rows(db: &dyn Database, table: &str) -> Vec<Row> {
    db.select(table)
        .sort("rowid", SortDirection::Asc)
        .execute(db)
        .await
        .unwrap()
}

#[test_log::test(tokio::test)]
async fn copies_every_table_and_row() {
    for (name, source) in [("rusqlite", rusqlite()), ("sqlx", sqlx().await)] {
        seed(&*source).await;
        let destination = rusqlite();

        let report = DatabaseCloner::new()
            .copy(&*source, &*destination)
            .await
            .unwrap();

        assert_eq!(
            report.tables,
            vec![
                CopiedTable {
                    name: "artists".into(),
                    created: true,
                    rows: 2
                },
                CopiedTable {
                    name: "audit_log".into(),
                    created: true,
                    rows: 1
                },
                CopiedTable {
                    name: "albums".into(),
                    created: true,
                    rows: 3
                },
            ],
            "{name}"
        );
        for table in ["artists", "albums", "audit_log"] {
            assert_eq!(
                rows(&*destination, table).await,
                rows(&*source, table).await,
                "{name}: {table}"
            );
            let source_info = source.get_table_info(table).await.unwrap().unwrap();
            let destination_info = destination.get_table_info(table).await.unwrap().unwrap();
            // The backends report referential actions differently, so
            // compare what the keys connect.
            let keys = |info: &switchy_database::schema::TableInfo| {
                info.foreign_keys
                    .values()
                    .map(|key| {
                        (
                            key.columns.clone(),
                            key.referenced_table.clone(),
                            key.referenced_columns.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                keys(&destination_info),
                keys(&source_info),
                "{name}: {table}"
            );
            assert_eq!(
                destination_info.indexes.len(),
                source_info.indexes.len(),
                "{name}: {table}"
            );
        }
    }
}

#[test_log::test(tokio::test)]
async fn the_copy_keeps_constraints_and_defaults() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();
    DatabaseCloner::new()
        .copy(&*source, &*destination)
        .await
        .unwrap();

    // The unique name.
    let duplicate = destination
        .insert("artists")
        .value("id", 3)
        .value("name", "Oasis")
        .execute(&*destination)
        .await;
    assert!(duplicate.is_err());

    // The default and the auto-increment id.
    let row = destination
        .insert("artists")
        .value("name", "Blur")
        .execute(&*destination)
        .await
        .unwrap();
    assert_eq!(row.get("id"), Some(DatabaseValue::Int64(3)));
    let album = destination
        .insert("albums")
        .value("id", 4)
        .value("artist_id", 3)
        .value("title", "Parklife")
        .execute(&*destination)
        .await
        .unwrap();
    assert_eq!(album.get("plays"), Some(DatabaseValue::Int64(0)));
}

#[test_log::test(tokio::test)]
async fn filters_tables_columns_and_rows() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();

    let report = DatabaseCloner::new()
        .include_tables(["artists", "audit_log"])
        .exclude_columns("artists", ["password"])
        .schema_only_tables(["audit_log"])
        .copy(&*source, &*destination)
        .await
        .unwrap();

    assert_eq!(
        report
            .tables
            .iter()
            .map(|x| (x.name.as_str(), x.rows))
            .collect::<Vec<_>>(),
        vec![("artists", 2), ("audit_log", 0)]
    );
    let mut tables = destination.list_tables().await.unwrap();
    tables.sort();
    assert_eq!(tables, vec!["artists", "audit_log"]);
    assert!(
        !destination
            .column_exists("artists", "password")
            .await
            .unwrap()
    );
    let artists = rows(&*destination, "artists").await;
    assert_eq!(
        artists[0]
            .columns
            .iter()
            .map(|x| x.0.as_str())
            .collect::<Vec<_>>(),
        vec!["id", "name", "influence_id"]
    );
    assert!(rows(&*destination, "audit_log").await.is_empty());
}

#[test_log::test(tokio::test)]
async fn leaves_out_foreign_keys_to_tables_it_does_not_copy() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();

    DatabaseCloner::new()
        .exclude_tables(["artists"])
        .copy(&*source, &*destination)
        .await
        .unwrap();

    let albums = destination.get_table_info("albums").await.unwrap().unwrap();
    assert!(albums.foreign_keys.is_empty());
    assert_eq!(rows(&*destination, "albums").await.len(), 3);
}

#[test_log::test(tokio::test)]
async fn include_columns_keeps_only_those() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();

    DatabaseCloner::new()
        .include_tables(["audit_log", "albums"])
        .include_columns("albums", ["id", "title"])
        .copy(&*source, &*destination)
        .await
        .unwrap();

    let albums = rows(&*destination, "albums").await;
    assert_eq!(
        albums[2].columns,
        vec![
            ("id".to_string(), DatabaseValue::Int64(3)),
            (
                "title".to_string(),
                DatabaseValue::String("Definitely Maybe".into())
            ),
        ]
    );
}

#[test_log::test(tokio::test)]
async fn schema_only_and_data_only() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();

    DatabaseCloner::new()
        .schema_only()
        .copy(&*source, &*destination)
        .await
        .unwrap();
    assert!(rows(&*destination, "albums").await.is_empty());

    let report = DatabaseCloner::new()
        .data_only()
        .copy(&*source, &*destination)
        .await
        .unwrap();
    assert!(report.tables.iter().all(|x| !x.created));
    assert_eq!(
        rows(&*destination, "albums").await,
        rows(&*source, "albums").await
    );
}

#[test_log::test(tokio::test)]
async fn a_failed_row_copy_leaves_no_rows_behind() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();
    DatabaseCloner::new()
        .schema_only()
        .copy(&*source, &*destination)
        .await
        .unwrap();
    // A row that's already there makes the copy of `albums` fail after
    // `artists` and `audit_log` were copied.
    destination
        .insert("audit_log")
        .value("message", "existing")
        .execute(&*destination)
        .await
        .unwrap();
    destination
        .insert("artists")
        .value("id", 9)
        .value("name", "Already here")
        .execute(&*destination)
        .await
        .unwrap();
    destination
        .insert("albums")
        .value("id", 3)
        .value("artist_id", 9)
        .value("title", "Already here")
        .execute(&*destination)
        .await
        .unwrap();

    let result = DatabaseCloner::new()
        .data_only()
        .copy(&*source, &*destination)
        .await;
    assert!(matches!(result, Err(CopyError::Database(_))), "{result:?}");
    assert_eq!(rows(&*destination, "artists").await.len(), 1);
    assert_eq!(rows(&*destination, "audit_log").await.len(), 1);
}

#[test_log::test(tokio::test)]
async fn rejects_unknown_tables_and_empty_column_sets() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();

    let result = DatabaseCloner::new()
        .include_tables(["missing"])
        .copy(&*source, &*destination)
        .await;
    assert!(matches!(result, Err(CopyError::UnknownTable(name)) if name == "missing"));

    let result = DatabaseCloner::new()
        .exclude_columns("audit_log", ["message"])
        .copy(&*source, &*destination)
        .await;
    assert!(matches!(result, Err(CopyError::NoColumns(name)) if name == "audit_log"));
    assert!(destination.list_tables().await.unwrap().is_empty());
}

#[test_log::test(tokio::test)]
async fn refuses_to_overwrite_an_existing_table() {
    let source = rusqlite();
    seed(&*source).await;
    let destination = rusqlite();
    destination
        .create_table("artists")
        .column(column("id", DataType::BigInt, false))
        .execute(&*destination)
        .await
        .unwrap();

    let result = DatabaseCloner::new().copy(&*source, &*destination).await;
    assert!(
        matches!(result, Err(CopyError::Database(DatabaseError::Rusqlite(_)))),
        "{result:?}"
    );
}

#[test_log::test(tokio::test)]
async fn copies_into_a_destination_that_enforces_foreign_keys() {
    let source = rusqlite();
    seed(&*source).await;
    // sqlx turns SQLite's foreign key checks on. Artist 1 references artist
    // 2, which is copied after it, so the checks must wait for the commit.
    let destination = sqlx().await;

    DatabaseCloner::new()
        .copy(&*source, &*destination)
        .await
        .unwrap();

    for table in ["artists", "albums", "audit_log"] {
        assert_eq!(
            rows(&*destination, table).await,
            rows(&*source, table).await,
            "{table}"
        );
    }
    let orphan = destination
        .insert("albums")
        .value("id", 9)
        .value("artist_id", 99)
        .value("title", "Nobody's")
        .execute(&*destination)
        .await;
    assert!(orphan.is_err(), "foreign keys aren't enforced: {orphan:?}");
}

#[test_log::test(tokio::test)]
async fn a_text_primary_key_is_not_copied_as_an_extra_unique_constraint() {
    let source = rusqlite();
    source
        .create_table("tags")
        .column(column("name", DataType::Text, false))
        .column(column("color", DataType::Text, true))
        .primary_key("name")
        .unique_columns(["color"])
        .execute(&*source)
        .await
        .unwrap();
    let destination = rusqlite();

    DatabaseCloner::new()
        .copy(&*source, &*destination)
        .await
        .unwrap();

    let indexes = |info: switchy_database::schema::TableInfo| {
        let mut indexes = info
            .indexes
            .into_values()
            .map(|index| (index.columns, index.unique, index.is_primary))
            .collect::<Vec<_>>();
        indexes.sort();
        indexes
    };
    assert_eq!(
        indexes(destination.get_table_info("tags").await.unwrap().unwrap()),
        indexes(source.get_table_info("tags").await.unwrap().unwrap()),
    );
}
