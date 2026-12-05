#![cfg(all(
    feature = "schema",
    feature = "sqlite-rusqlite",
    feature = "sqlite-sqlx"
))]

use std::sync::Arc;

use futures::{StreamExt as _, TryStreamExt as _};
use pretty_assertions::assert_eq;
use switchy_database::{
    Database, DatabaseError, DatabaseValue,
    query::{FilterableQuery as _, SortDirection},
    rusqlite::RusqliteDatabase,
    schema::{Column, DataType},
    sqlx::sqlite::SqliteSqlxDatabase,
};

const ROWS: i64 = 1_000;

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

async fn databases() -> Vec<(&'static str, Box<dyn Database>)> {
    let databases = vec![("rusqlite", rusqlite()), ("sqlx", sqlx().await)];
    for (_, db) in &databases {
        seed(&**db).await;
    }
    databases
}

async fn seed(db: &dyn Database) {
    let column = |name: &str, data_type| Column {
        name: name.into(),
        data_type,
        nullable: false,
        auto_increment: false,
        default: None,
    };
    db.create_table("items")
        .column(column("id", DataType::BigInt))
        .column(column("name", DataType::Text))
        .primary_key("id")
        .execute(db)
        .await
        .unwrap();
    let tx = db.begin_transaction().await.unwrap();
    for id in 0..ROWS {
        tx.insert("items")
            .value("id", id)
            .value("name", format!("item {id}"))
            .execute(&*tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
}

#[test_log::test(tokio::test)]
async fn streams_the_same_rows_as_query() {
    for (name, db) in databases().await {
        let query = db
            .select("items")
            .where_gte("id", 10)
            .sort("id", SortDirection::Desc);
        let collected = db.query(&query).await.unwrap();
        let streamed = db
            .query_stream(&query)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            streamed.len(),
            usize::try_from(ROWS - 10).unwrap(),
            "{name}"
        );
        assert_eq!(streamed, collected, "{name}");
    }
}

#[test_log::test(tokio::test)]
async fn execute_stream_owns_its_query() {
    for (name, db) in databases().await {
        let mut rows = db
            .select("items")
            .columns(&["name"])
            .where_lt("id", 3)
            .sort("id", SortDirection::Asc)
            .execute_stream(&*db);
        let mut names = vec![];
        while let Some(row) = rows.next().await {
            names.push(row.unwrap().get("name").unwrap());
        }
        assert_eq!(
            names,
            ["item 0", "item 1", "item 2"]
                .map(|x| DatabaseValue::String(x.into()))
                .to_vec(),
            "{name}"
        );
    }
}

#[test_log::test(tokio::test)]
async fn dropping_a_stream_early_frees_the_connection() {
    for (name, db) in databases().await {
        let query = db.select("items").sort("id", SortDirection::Asc);
        let first = db
            .query_stream(&query)
            .take(2)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(first[1].get("id"), Some(DatabaseValue::Int64(1)), "{name}");

        // The connection the stream held is usable again.
        db.insert("items")
            .value("id", ROWS)
            .value("name", "late")
            .execute(&*db)
            .await
            .unwrap();
        let count = db.query_stream(&query).count().await;
        assert_eq!(count, usize::try_from(ROWS + 1).unwrap(), "{name}");
    }
}

#[test_log::test(tokio::test)]
async fn streams_inside_a_transaction() {
    for (name, db) in databases().await {
        let tx = db.begin_transaction().await.unwrap();
        tx.delete("items")
            .where_gte("id", 5)
            .execute(&*tx)
            .await
            .unwrap();
        let ids = tx
            .select("items")
            .sort("id", SortDirection::Asc)
            .execute_stream(&*tx)
            .map_ok(|row| row.get("id").unwrap())
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            ids,
            (0..5).map(DatabaseValue::Int64).collect::<Vec<_>>(),
            "{name}"
        );
        tx.rollback().await.unwrap();
    }
}

#[test_log::test(tokio::test)]
async fn a_failing_query_yields_its_error_and_ends() {
    for (name, db) in databases().await {
        let query = db.select("missing");
        let mut rows = db.query_stream(&query);
        assert!(
            matches!(rows.next().await, Some(Err(_))),
            "{name}: expected an error"
        );
        assert!(rows.next().await.is_none(), "{name}");
    }
}

#[test_log::test(tokio::test)]
async fn sqlx_rejects_sqlite_only_selection_policy() {
    let db = sqlx().await;
    seed(&*db).await;
    let query = db.select("items").indexed_by("sqlite_autoindex_items_1");
    let result = db.query_stream(&query).try_collect::<Vec<_>>().await;
    assert!(matches!(
        result,
        Err(DatabaseError::UnsupportedOperation(_))
    ));
}
