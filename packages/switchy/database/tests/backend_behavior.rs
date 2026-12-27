//! One set of behavior tests that runs on every backend, with as small a pool as it works with, so
//! that whatever a test leaves behind on a connection reaches the next statement.
//!
//! The tests on `PostgreSQL` and `MySQL` need a server, which `POSTGRES_TEST_URL` and
//! `MYSQL_TEST_URL` name. They are ignored unless asked for (`--include-ignored`, or
//! `--run-ignored all` with nextest), and fail if the server isn't there.

#![cfg(feature = "schema")]

use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
};

use switchy_database::{
    Database, DatabaseError, DatabaseTransaction, DatabaseValue, Row,
    query::{FilterableQuery as _, SortDirection, identifier},
    schema::{Column, ColumnInfo, DataType, create_table},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)]
enum Backend {
    Postgres,
    Mysql,
    Rusqlite,
    Sqlite,
    Turso,
    DuckDb,
}

const TRICKY_TEXT: &str = r#"it's a \ "quoted" ''text'' $1 ? 'x"#;

fn column(
    name: &str,
    data_type: DataType,
    nullable: bool,
    default: Option<DatabaseValue>,
) -> Column {
    Column {
        name: name.to_string(),
        nullable,
        auto_increment: false,
        data_type,
        default,
    }
}

async fn drop_table(db: &dyn Database, table: &str) {
    db.drop_table(table)
        .if_exists(true)
        .execute(db)
        .await
        .unwrap();
}

/// Creates a table with the rows `(1, "a", 10)`, `(2, "b", 10)`, `(3, "c", 20)`.
async fn create_items(db: &dyn Database, table: &str) {
    drop_table(db, table).await;
    create_table(table)
        .column(column("id", DataType::BigInt, false, None))
        .column(column("name", DataType::VarChar(100), true, None))
        .column(column("amount", DataType::BigInt, false, None))
        .primary_key("id")
        .execute(db)
        .await
        .unwrap();
    for (id, name, amount) in [(1_i64, "a", 10_i64), (2, "b", 10), (3, "c", 20)] {
        let row = insert(db, table, id, name, amount).await.unwrap();
        assert_eq!(item(&row), (id, name.to_string(), amount));
    }
}

async fn insert(
    db: &dyn Database,
    table: &str,
    id: i64,
    name: &str,
    amount: i64,
) -> Result<Row, DatabaseError> {
    db.insert(table)
        .value("id", id)
        .value("name", name)
        .value("amount", amount)
        .execute(db)
        .await
}

/// Inserts a row that has its defaults in all columns but the `id`.
async fn insert_defaults(db: &dyn Database, table: &str, id: i64) -> Row {
    db.insert(table).value("id", id).execute(db).await.unwrap()
}

async fn delete_one(db: &dyn Database, table: &str, id: i64) {
    let rows = db
        .delete(table)
        .where_eq("id", id)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
}

fn int(row: &Row, column: &str) -> i64 {
    match row.get(column).unwrap() {
        DatabaseValue::Int64(x) => x,
        DatabaseValue::Int32(x) => x.into(),
        other => panic!("{column} is no number: {other:?}"),
    }
}

fn text(row: &Row, column: &str) -> String {
    match row.get(column).unwrap() {
        DatabaseValue::String(x) => x,
        other => panic!("{column} is no text: {other:?}"),
    }
}

fn item(row: &Row) -> (i64, String, i64) {
    (int(row, "id"), text(row, "name"), int(row, "amount"))
}

async fn items(db: &dyn Database, table: &str) -> Vec<(i64, String, i64)> {
    db.select(table)
        .sort("id", SortDirection::Asc)
        .execute(db)
        .await
        .unwrap()
        .iter()
        .map(item)
        .collect()
}

fn owned(items: &[(i64, &str, i64)]) -> Vec<(i64, String, i64)> {
    items
        .iter()
        .map(|(id, name, amount)| (*id, (*name).to_string(), *amount))
        .collect()
}

fn sorted_items(rows: &[Row]) -> Vec<(i64, String, i64)> {
    let mut items = rows.iter().map(item).collect::<Vec<_>>();
    items.sort();
    items
}

async fn updates(db: &dyn Database, table: &str) {
    create_items(db, table).await;

    let rows = db
        .update(table)
        .value("name", "x")
        .where_eq("amount", 10_i64)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(sorted_items(&rows), owned(&[(1, "x", 10), (2, "x", 10)]));

    let rows = db
        .update(table)
        .value("name", "limited")
        .where_eq("amount", 10_i64)
        .limit(1)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    let limited = items(db, table)
        .await
        .into_iter()
        .filter(|(_, name, _)| name == "limited")
        .collect::<Vec<_>>();
    assert_eq!(limited, sorted_items(&rows));

    let row = db
        .update(table)
        .value("name", "first")
        .where_eq("id", 3_i64)
        .execute_first(db)
        .await
        .unwrap()
        .expect("the updated row");
    assert_eq!(item(&row), (3, "first".to_string(), 20));

    let row = db
        .update(table)
        .value("name", "first and limited")
        .where_eq("amount", 10_i64)
        .limit(1)
        .execute_first(db)
        .await
        .unwrap()
        .expect("the updated row");
    let limited = items(db, table)
        .await
        .into_iter()
        .filter(|(_, name, _)| name == "first and limited")
        .collect::<Vec<_>>();
    assert_eq!(limited, [item(&row)]);

    let missing = db
        .update(table)
        .value("name", "nobody")
        .where_eq("id", 99_i64)
        .execute_first(db)
        .await
        .unwrap();
    assert!(missing.is_none());

    // The same query again, for which longer text needs another plan
    let row = db
        .update(table)
        .value("name", TRICKY_TEXT)
        .where_eq("id", 1_i64)
        .execute_first(db)
        .await
        .unwrap()
        .expect("the updated row");
    assert_eq!(items(db, table).await[0], item(&row));
    assert_eq!(text(&row, "name"), TRICKY_TEXT);

    // The key itself
    let row = db
        .update(table)
        .value("id", 30_i64)
        .where_eq("id", 3_i64)
        .execute_first(db)
        .await
        .unwrap()
        .expect("the updated row");
    assert_eq!(item(&row), (30, "first".to_string(), 20));
}

async fn deletes(db: &dyn Database, table: &str) {
    create_items(db, table).await;

    let rows = db
        .delete(table)
        .where_eq("amount", 10_i64)
        .where_not_eq("name", "z")
        .limit(1)
        .execute(db)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(int(&rows[0], "amount"), 10);
    let left = items(db, table).await;
    assert_eq!(left.len(), 2);
    assert!(!left.contains(&item(&rows[0])));

    let row = db
        .delete(table)
        .where_eq("amount", 10_i64)
        .execute_first(db)
        .await
        .unwrap()
        .expect("the deleted row");
    assert_eq!(int(&row, "amount"), 10);
    assert_eq!(items(db, table).await, owned(&[(3, "c", 20)]));

    let rows = db
        .delete(table)
        .where_eq("id", 99_i64)
        .limit(5)
        .execute(db)
        .await
        .unwrap();
    assert!(rows.is_empty());

    let rows = db.delete(table).limit(5).execute(db).await.unwrap();
    assert_eq!(sorted_items(&rows), owned(&[(3, "c", 20)]));
}

async fn upserts(db: &dyn Database, table: &str) {
    create_items(db, table).await;

    let upsert = |id: i64, name: &'static str| {
        db.upsert(table)
            .value("id", id)
            .value("name", name)
            .value("amount", 5_i64)
            .where_eq("id", id)
    };
    let row = upsert(1, "changed").execute_first(db).await.unwrap();
    assert_eq!(item(&row), (1, "changed".to_string(), 5));
    let row = upsert(4, "new").execute_first(db).await.unwrap();
    assert_eq!(item(&row), (4, "new".to_string(), 5));
    let rows = upsert(4, "newer").execute(db).await.unwrap();
    assert_eq!(sorted_items(&rows), owned(&[(4, "newer", 5)]));

    // New and changed rows at once. No backend promises the order they come back in.
    let value = |id: i64, name: Option<&str>, amount: i64| {
        vec![
            ("id", DatabaseValue::Int64(id)),
            ("name", DatabaseValue::StringOpt(name.map(str::to_string))),
            ("amount", DatabaseValue::Int64(amount)),
        ]
    };
    let mut rows = db
        .upsert_multi(table)
        .unique(vec![Box::new(identifier("id"))])
        .values(vec![
            value(6, Some("six"), 6),
            value(2, Some(TRICKY_TEXT), 7),
            value(5, None, 8),
        ])
        .execute(db)
        .await
        .unwrap();
    rows.sort_by_key(|row| int(row, "id"));
    assert_eq!(
        rows.iter().map(|row| int(row, "id")).collect::<Vec<_>>(),
        [2, 5, 6]
    );
    assert_eq!(text(&rows[0], "name"), TRICKY_TEXT);
    assert_eq!(rows[1].get("name"), Some(DatabaseValue::Null));

    let amounts = db
        .select(table)
        .sort("id", SortDirection::Asc)
        .execute(db)
        .await
        .unwrap()
        .iter()
        .map(|row| (int(row, "id"), int(row, "amount")))
        .collect::<Vec<_>>();
    assert_eq!(amounts, [(1, 5), (2, 7), (3, 20), (4, 5), (5, 8), (6, 6)]);
}

async fn column_info(db: &dyn Database, table: &str, name: &str) -> ColumnInfo {
    db.get_table_columns(table)
        .await
        .unwrap()
        .into_iter()
        .find(|column| column.name == name)
        .unwrap_or_else(|| panic!("{table} has no column {name}"))
}

async fn schema_changes(db: &dyn Database, table: &str, backend: Backend) {
    let seven = DatabaseValue::Int32(7);
    drop_table(db, table).await;
    create_table(table)
        .column(column("id", DataType::BigInt, false, None))
        .column(column(
            "name",
            DataType::VarChar(50),
            false,
            Some("it's".into()),
        ))
        .column(column("amount", DataType::Int, true, Some(seven)))
        .primary_key("id")
        .execute(db)
        .await
        .unwrap();
    insert_defaults(db, table, 1).await;

    // Another type alone keeps NOT NULL and the default
    db.alter_table(table)
        .modify_column("name".to_string(), DataType::VarChar(100), None, None)
        .modify_column("amount".to_string(), DataType::BigInt, None, None)
        .execute(db)
        .await
        .unwrap();
    assert!(!column_info(db, table, "name").await.nullable);
    assert!(column_info(db, table, "amount").await.nullable);
    let row = insert_defaults(db, table, 2).await;
    assert_eq!(item(&row), (2, "it's".to_string(), 7));
    db.insert(table)
        .value("id", 3_i64)
        .value("name", DatabaseValue::Null)
        .execute(db)
        .await
        .expect_err("the name may still not be NULL");

    // What the change names is changed
    db.alter_table(table)
        .modify_column(
            "name".to_string(),
            DataType::Text,
            Some(true),
            Some(TRICKY_TEXT.into()),
        )
        .execute(db)
        .await
        .unwrap();
    assert!(column_info(db, table, "name").await.nullable);
    let row = insert_defaults(db, table, 3).await;
    assert_eq!(text(&row, "name"), TRICKY_TEXT);

    db.alter_table(table)
        .add_column(
            "extra".to_string(),
            DataType::Int,
            true,
            Some(DatabaseValue::Int32(-3)),
        )
        .rename_column("name".to_string(), "title".to_string())
        .execute(db)
        .await
        .unwrap();
    let row = db
        .select(table)
        .where_eq("id", 1_i64)
        .execute_first(db)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(int(&row, "extra"), -3);
    assert_eq!(text(&row, "title"), "it's");

    db.alter_table(table)
        .drop_column("extra".to_string())
        .execute(db)
        .await
        .unwrap();
    assert!(!db.column_exists(table, "extra").await.unwrap());

    // Even if the old default doesn't fit the new type
    if matches!(backend, Backend::Postgres | Backend::Mysql) {
        db.delete(table).execute(db).await.unwrap();
        db.alter_table(table)
            .modify_column(
                "title".to_string(),
                DataType::Int,
                None,
                Some(DatabaseValue::Int32(4)),
            )
            .execute(db)
            .await
            .unwrap();
        assert_eq!(int(&insert_defaults(db, table, 1).await, "title"), 4);
    }
}

async fn text_defaults(db: &dyn Database, table: &str) {
    let default = || Some(TRICKY_TEXT.into());
    drop_table(db, table).await;
    create_table(table)
        .column(column("id", DataType::BigInt, false, None))
        .column(column(
            "short_text",
            DataType::VarChar(100),
            true,
            default(),
        ))
        .column(column("long_text", DataType::Text, true, default()))
        .primary_key("id")
        .execute(db)
        .await
        .unwrap();
    db.alter_table(table)
        .add_column(
            "short_added".to_string(),
            DataType::VarChar(100),
            true,
            default(),
        )
        .add_column(
            "long_added".to_string(),
            DataType::Text,
            true,
            Some(DatabaseValue::StringOpt(Some(TRICKY_TEXT.to_string()))),
        )
        .execute(db)
        .await
        .unwrap();
    let row = insert_defaults(db, table, 1).await;
    for name in ["short_text", "long_text", "short_added", "long_added"] {
        assert_eq!(text(&row, name), TRICKY_TEXT, "{name}");
    }
}

/// The value as text, whichever variant the backend has for it.
fn plain(value: &DatabaseValue) -> String {
    match value {
        value if value.is_null() => "NULL".to_string(),
        DatabaseValue::Bool(x) => u8::from(*x).to_string(),
        DatabaseValue::Int8(x) => x.to_string(),
        DatabaseValue::Int16(x) => x.to_string(),
        DatabaseValue::Int32(x) => x.to_string(),
        DatabaseValue::Int64(x) => x.to_string(),
        DatabaseValue::UInt8(x) => x.to_string(),
        DatabaseValue::UInt16(x) => x.to_string(),
        DatabaseValue::UInt32(x) => x.to_string(),
        DatabaseValue::UInt64(x) => x.to_string(),
        DatabaseValue::Real32(x) => format!("{x:e}"),
        DatabaseValue::Real64(x) => format!("{x:e}"),
        DatabaseValue::String(x) => x.clone(),
        DatabaseValue::Bytes(x) => format!("{x:?}"),
        DatabaseValue::Date(x) => x.to_string(),
        DatabaseValue::Time(x) => x.to_string(),
        DatabaseValue::DateTime(x) => x.to_string(),
        DatabaseValue::DateTimeTz(x) => x.naive_utc().to_string(),
        #[cfg(feature = "decimal")]
        DatabaseValue::Decimal(x) => x.normalize().to_string(),
        #[cfg(feature = "uuid")]
        DatabaseValue::Uuid(x) => x.to_string(),
        #[cfg(feature = "json")]
        DatabaseValue::Json(x) => x.to_string(),
        other => format!("{other:?}"),
    }
}

/// Every kind of column, with the `NULL` of its values and values at the ends of its range.
fn all_values() -> Vec<(DataType, DatabaseValue, Vec<DatabaseValue>)> {
    use DatabaseValue as V;

    let date = chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    let time = chrono::NaiveTime::from_hms_opt(23, 59, 58).unwrap();
    vec![
        (
            DataType::Bool,
            V::BoolOpt(None),
            vec![V::Bool(true), V::Bool(false)],
        ),
        (
            DataType::TinyInt,
            V::Int8Opt(None),
            vec![V::Int8(i8::MIN), V::Int8(i8::MAX)],
        ),
        (
            DataType::SmallInt,
            V::Int16Opt(None),
            vec![V::Int16(i16::MIN), V::Int16(i16::MAX)],
        ),
        (
            DataType::Int,
            V::Int32Opt(None),
            vec![V::Int32(i32::MIN), V::Int32(i32::MAX)],
        ),
        (
            DataType::BigInt,
            V::Int64Opt(None),
            vec![V::Int64(i64::MIN), V::Int64(i64::MAX)],
        ),
        (
            DataType::TinyIntUnsigned,
            V::UInt8Opt(None),
            vec![V::UInt8(u8::MAX)],
        ),
        (
            DataType::SmallIntUnsigned,
            V::UInt16Opt(None),
            vec![V::UInt16(u16::MAX)],
        ),
        (
            DataType::IntUnsigned,
            V::UInt32Opt(None),
            vec![V::UInt32(u32::MAX)],
        ),
        (
            DataType::BigIntUnsigned,
            V::UInt64Opt(None),
            vec![V::UInt64(i64::MAX.unsigned_abs())],
        ),
        (
            DataType::Real,
            V::Real32Opt(None),
            vec![V::Real32(-1.5), V::Real32(1024.25)],
        ),
        (
            DataType::Double,
            V::Real64Opt(None),
            vec![V::Real64(0.1), V::Real64(-1.0e300)],
        ),
        (
            DataType::Text,
            V::StringOpt(None),
            vec![
                V::String(String::new()),
                V::String(TRICKY_TEXT.to_string()),
                V::String("日本語 🎵 é".to_string()),
            ],
        ),
        (
            DataType::Blob,
            V::BytesOpt(None),
            vec![V::Bytes(vec![]), V::Bytes(vec![0, 255, 39, 92])],
        ),
        (DataType::Date, V::DateOpt(None), vec![V::Date(date)]),
        (DataType::Time, V::TimeOpt(None), vec![V::Time(time)]),
        (
            DataType::Timestamp,
            V::Null,
            vec![V::DateTime(date.and_time(time))],
        ),
        #[cfg(feature = "decimal")]
        (
            DataType::Decimal(20, 4),
            V::DecimalOpt(None),
            vec![V::Decimal("-1234567890123.4567".parse().unwrap())],
        ),
        #[cfg(feature = "uuid")]
        (
            DataType::Uuid,
            V::UuidOpt(None),
            vec![V::Uuid(uuid::Uuid::from_u128(u128::MAX / 3))],
        ),
        #[cfg(feature = "json")]
        (
            DataType::Json,
            V::JsonOpt(None),
            vec![V::Json(serde_json::json!({"a": ["it's", 1, null]}))],
        ),
    ]
}

/// Writes and reads each value, by itself and as the default of a column. All that differs is
/// reported at once.
async fn values(db: &dyn Database, table: &str, backend: Backend) {
    let mut failures = vec![];
    for (data_type, null, values) in all_values() {
        // Its typed queries refuse to read them
        if backend == Backend::Rusqlite && matches!(data_type, DataType::Blob) {
            continue;
        }
        let what = format!("{data_type:?}");
        drop_table(db, table).await;
        if let Err(e) = create_table(table)
            .column(column("id", DataType::BigInt, false, None))
            .column(column("v", data_type.clone(), true, None))
            .primary_key("id")
            .execute(db)
            .await
        {
            failures.push(format!("{what}: {e}"));
            continue;
        }
        let written = [DatabaseValue::Null, null]
            .into_iter()
            .chain(values.clone());
        for (id, value) in (1_i64..).zip(written) {
            let expected = plain(&value);
            let inserted = db
                .insert(table)
                .value("id", id)
                .value("v", value.clone())
                .execute(db)
                .await;
            if !matches!(&inserted, Ok(row) if plain(&row.get("v").unwrap()) == expected) {
                failures.push(format!("{what} {value:?} inserted: {inserted:?}"));
                continue;
            }
            let updated = db
                .update(table)
                .value("v", value.clone())
                .where_eq("id", id)
                .execute_first(db)
                .await;
            if !matches!(&updated, Ok(Some(row)) if plain(&row.get("v").unwrap()) == expected) {
                failures.push(format!("{what} {value:?} updated: {updated:?}"));
            }
        }
        // SQLite has defaults of these as another text than values, and an added decimal column
        // as a float
        if matches!(
            backend,
            Backend::Rusqlite | Backend::Sqlite | Backend::Turso
        ) && matches!(data_type, DataType::Timestamp | DataType::Decimal(..))
        {
            continue;
        }
        for default in values {
            let expected = plain(&default);
            drop_table(db, table).await;
            let created = create_table(table)
                .column(column("id", DataType::BigInt, false, None))
                .column(column("v", data_type.clone(), true, Some(default.clone())))
                .primary_key("id")
                .execute(db)
                .await;
            if let Err(e) = created {
                failures.push(format!("{what} default {default:?} in CREATE: {e}"));
                continue;
            }
            let row = insert_defaults(db, table, 1).await;
            if plain(&row.get("v").unwrap()) != expected {
                failures.push(format!("{what} default {default:?} in CREATE: {row:?}"));
            }
            let added = db
                .alter_table(table)
                .add_column(
                    "w".to_string(),
                    data_type.clone(),
                    true,
                    Some(default.clone()),
                )
                .execute(db)
                .await;
            if let Err(e) = added {
                failures.push(format!("{what} default {default:?} in ADD: {e}"));
                continue;
            }
            let row = insert_defaults(db, table, 2).await;
            if plain(&row.get("w").unwrap()) != expected {
                failures.push(format!("{what} default {default:?} in ADD: {row:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

/// Numbers above `i64::MAX` are kept or refused, but never changed.
async fn big_numbers(db: &dyn Database, table: &str, backend: Backend) {
    drop_table(db, table).await;
    create_table(table)
        .column(column("id", DataType::BigInt, false, None))
        .column(column("v", DataType::BigIntUnsigned, true, None))
        .primary_key("id")
        .execute(db)
        .await
        .unwrap();
    let inserted = db
        .insert(table)
        .value("id", 1_i64)
        .value("v", DatabaseValue::UInt64(u64::MAX))
        .execute(db)
        .await;
    if backend == Backend::Mysql {
        assert_eq!(
            inserted.unwrap().get("v"),
            Some(DatabaseValue::UInt64(u64::MAX))
        );
        let found = db
            .select(table)
            .where_eq("v", u64::MAX)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(found.len(), 1);
    } else if let Ok(row) = inserted {
        assert_eq!(plain(&row.get("v").unwrap()), u64::MAX.to_string());
    }
}

/// The same queries before and after raw SQL changes the table.
#[cfg(feature = "raw-sql")]
async fn raw_schema_changes(db: &dyn Database, table: &str, backend: Backend) {
    async fn change(db: &dyn Database, table: &str, id: i64) {
        insert(db, table, id, "before", 0).await.unwrap();
        db.select(table).execute(db).await.unwrap();
        db.exec_raw(&format!("ALTER TABLE {table} ADD COLUMN extra INTEGER"))
            .await
            .unwrap();
        let row = insert(db, table, id + 1, "between", 0).await.unwrap();
        assert_eq!(row.get("extra"), Some(DatabaseValue::Null));
        let rows = db.select(table).execute(db).await.unwrap();
        assert_eq!(rows[0].columns.len(), 4);
        db.exec_raw(&format!("ALTER TABLE {table} DROP COLUMN extra"))
            .await
            .unwrap();
        insert(db, table, id + 2, "after", 0).await.unwrap();
        let rows = db.select(table).execute(db).await.unwrap();
        assert_eq!(rows[0].columns.len(), 3);
    }

    create_items(db, table).await;
    change(db, table, 10).await;
    // Which commits the transaction on MySQL
    if backend == Backend::Mysql {
        return;
    }
    let tx = db.begin_transaction().await.unwrap();
    change(&*tx, table, 20).await;
    tx.commit().await.unwrap();
}

/// `NOW()` can't be bound, so the parameters after it are counted anew.
#[cfg(feature = "raw-sql")]
async fn raw_parameters(db: &dyn Database, table: &str, backend: Backend) {
    drop_table(db, table).await;
    let mut create = create_table(table).column(column("t", DataType::Timestamp, true, None));
    for number in 2..=12 {
        create = create.column(column(&format!("c{number}"), DataType::BigInt, true, None));
    }
    create.execute(db).await.unwrap();

    let mut params = vec![DatabaseValue::Now];
    params.extend((2..=12).map(DatabaseValue::Int64));
    params[4] = DatabaseValue::Int64Opt(None);
    let placeholders = (1..=12)
        .map(|number| match backend {
            Backend::Postgres => format!("${number}"),
            _ => "?".to_string(),
        })
        .collect::<Vec<_>>()
        .join(", ");
    db.exec_raw_params(
        &format!("INSERT INTO {table} VALUES ({placeholders})"),
        &params,
    )
    .await
    .unwrap();

    let row = db.select(table).execute_first(db).await.unwrap().unwrap();
    assert!(!row.get("t").unwrap().is_null());
    for (index, value) in params.iter().enumerate().skip(1) {
        let read = row.get(&format!("c{}", index + 1)).unwrap();
        assert_eq!(plain(&read), plain(value));
    }

    // The placeholders may come in any order and more than once, and are none in a text
    if backend == Backend::Postgres {
        let rows = db
            .query_raw_params(
                &format!(
                    "SELECT '$1' AS literal FROM {table}
                    WHERE c12 = $3 AND c10 = $2 AND t <= $1 AND c10 = $2"
                ),
                &[
                    DatabaseValue::Now,
                    DatabaseValue::Int64(10),
                    DatabaseValue::Int64(12),
                ],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(text(&rows[0], "literal"), "$1");

        // An apostrophe in a comment begins no text
        let rows = db
            .query_raw_params(
                &format!(
                    "SELECT 'x' AS literal FROM {table} -- don't
                    WHERE t <= $1 /* isn't
                    one */ AND c10 = $2 AND 'x' = 'x'"
                ),
                &[DatabaseValue::Now, DatabaseValue::Int64(10)],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
    }
}

/// Checks that an abandoned transaction left nothing on the only connection: its insert is
/// gone, and what is written next stays.
async fn assert_abandoned(db: &dyn Database, table: &str, what: &str) {
    // The typed insert below begins a transaction on MySQL, which commits the abandoned one if
    // that is still open. A raw one becomes part of it.
    #[cfg(feature = "raw-sql")]
    assert_not_in_transaction(db, table, what).await;
    insert(db, table, 4, "after", 1)
        .await
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    // Would undo the insert if the abandoned transaction were still open
    let tx = db
        .begin_transaction()
        .await
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    tx.rollback().await.unwrap();
    assert_eq!(
        items(db, table).await,
        owned(&[(1, "a", 10), (2, "b", 10), (3, "c", 20), (4, "after", 1)]),
        "{what}"
    );
    delete_one(db, table, 4).await;
}

/// Checks that a raw statement is committed by itself, as no transaction is open that a `ROLLBACK`
/// could undo it with.
#[cfg(feature = "raw-sql")]
async fn assert_not_in_transaction(db: &dyn Database, table: &str, what: &str) {
    db.exec_raw(&format!("INSERT INTO {table} VALUES (99, 'raw', 0)"))
        .await
        .unwrap_or_else(|e| panic!("{what}: {e}"));
    // An error on most, as there is nothing to roll back
    let _ = db.exec_raw("ROLLBACK").await;
    let rows = db.select(table).where_eq("id", 99_i64).execute(db).await;
    assert_eq!(rows.unwrap().len(), 1, "{what}: a transaction was open");
    db.exec_raw(&format!("DELETE FROM {table} WHERE id = 99"))
        .await
        .unwrap();
}

async fn dropped_transactions(db: &dyn Database, table: &str) {
    async fn returns_early(db: &dyn Database, table: &str) -> Result<(), DatabaseError> {
        let tx = db.begin_transaction().await?;
        insert(&*tx, table, 100, "lost", 0).await?;
        insert(&*tx, table, 100, "a second time", 0).await?;
        tx.commit().await
    }

    create_items(db, table).await;

    let tx = db.begin_transaction().await.unwrap();
    insert(&*tx, table, 100, "lost", 0).await.unwrap();
    drop(tx);
    assert_abandoned(db, table, "dropped").await;

    drop(db.begin_transaction().await.unwrap());
    assert_abandoned(db, table, "dropped without a statement").await;

    returns_early(db, table).await.unwrap_err();
    assert_abandoned(db, table, "after an early return").await;

    let panics = async {
        let tx = db.begin_transaction().await.unwrap();
        insert(&*tx, table, 100, "lost", 0).await.unwrap();
        panic!("on purpose");
    };
    let panicked = futures::FutureExt::catch_unwind(std::panic::AssertUnwindSafe(panics)).await;
    assert!(panicked.is_err());
    assert_abandoned(db, table, "after a panic").await;

    let tx = db.begin_transaction().await.unwrap();
    insert(&*tx, table, 5, "kept", 0).await.unwrap();
    tx.commit().await.unwrap();
    delete_one(db, table, 5).await;
    assert_abandoned(db, table, "after a commit").await;
}

/// Polls `future` no more than `polls` times, and drops it then.
async fn cancelled<F: Future>(future: F, polls: usize) -> Option<F::Output> {
    let mut future = pin!(future);
    let mut left = polls;
    poll_fn(|cx| {
        left -= 1;
        match future.as_mut().poll(cx) {
            Poll::Ready(output) => Poll::Ready(Some(output)),
            Poll::Pending if left == 0 => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// Cancels a transaction at each point where it waits, from its `BEGIN` on.
async fn cancelled_transactions(db: &dyn Database, table: &str) {
    create_items(db, table).await;

    // Often, as the server may answer the `BEGIN` before it is waited for
    #[cfg(feature = "raw-sql")]
    for polls in (1..=5).cycle().take(50) {
        drop(cancelled(db.begin_transaction(), polls).await);
        assert_not_in_transaction(db, table, "cancelled in BEGIN").await;
    }

    for polls in 1..500 {
        let transaction = async {
            let tx = db.begin_transaction().await.unwrap();
            insert(&*tx, table, 100, "lost", 0).await.unwrap();
            delete_one(&*tx, table, 1).await;
            tx
        };
        let finished = cancelled(transaction, polls).await.is_some();
        assert_abandoned(db, table, &format!("cancelled after {polls} polls")).await;
        if finished {
            return;
        }
    }
    panic!("the transaction never finished");
}

/// Cancels a transaction while the server still runs its statement.
#[cfg(all(
    feature = "raw-sql",
    any(
        feature = "mysql-sqlx",
        feature = "postgres-raw",
        feature = "postgres-sqlx"
    )
))]
async fn cancelled_statement(db: &dyn Database, table: &str, slow: &str) {
    create_items(db, table).await;
    let transaction = async {
        let tx = db.begin_transaction().await.unwrap();
        insert(&*tx, table, 100, "lost", 0).await.unwrap();
        tx.query_raw(slow).await.unwrap();
        tx.commit().await.unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_millis(300), transaction)
        .await
        .expect_err("the statement takes longer");
    assert_abandoned(db, table, "cancelled in a statement").await;
}

/// Cancels each kind of statement at each point where it waits, outside of a transaction. It has
/// run then or not, but leaves no transaction open.
#[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
async fn cancelled_writes(db: &dyn Database, table: &str, (): ()) {
    for kind in [
        "insert",
        "update",
        "delete",
        "upsert",
        "upsert first",
        "upsert multi",
    ] {
        create_items(db, table).await;
        let mut finished = false;
        // Once to the end, so that all is prepared. sqlx can lose a connection that is cancelled in
        // the middle of the answer to a `PREPARE`.
        for polls in [usize::MAX].into_iter().chain(1..500) {
            let write = async {
                match kind {
                    "insert" => drop(insert(db, table, 4, "new", 0).await.unwrap()),
                    "update" => drop(
                        db.update(table)
                            .value("amount", 30_i64)
                            .where_eq("id", 1_i64)
                            .execute(db)
                            .await
                            .unwrap(),
                    ),
                    "delete" => {
                        db.delete(table)
                            .where_eq("id", 4_i64)
                            .execute(db)
                            .await
                            .unwrap();
                    }
                    "upsert multi" => drop(
                        db.upsert_multi(table)
                            .unique(vec![identifier("id").into()])
                            .values(vec![vec![("id", 4_i64), ("amount", 40_i64)]])
                            .execute(db)
                            .await
                            .unwrap(),
                    ),
                    _ => {
                        let upsert = db
                            .upsert(table)
                            .value("id", 4_i64)
                            .value("amount", 40_i64)
                            .where_eq("id", 4_i64);
                        if kind == "upsert" {
                            upsert.execute(db).await.unwrap();
                        } else {
                            upsert.execute_first(db).await.unwrap();
                        }
                    }
                }
            };
            finished = cancelled(write, polls).await.is_some();
            let what = format!("{kind} cancelled after {polls} polls");
            assert_not_in_transaction(db, table, &what).await;
            if finished && polls != usize::MAX {
                break;
            }
            db.exec_raw(&format!("DELETE FROM {table} WHERE id = 4"))
                .await
                .unwrap();
        }
        assert!(finished, "{kind} never finished");
    }
}

/// Cancels a statement inside of a transaction, and goes on with the transaction. It can't be known
/// what it holds, so it refuses all statements and its commit, and nothing of it is kept.
#[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
async fn interrupted_transactions(db: &dyn Database, table: &str, (): ()) {
    async fn assert_interrupted(
        db: &dyn Database,
        tx: Box<dyn DatabaseTransaction>,
        table: &str,
        what: &str,
    ) {
        let raw = format!("INSERT INTO {table} VALUES (101, 'autocommitted', 0)");
        let errors = [
            tx.exec_raw(&raw).await.unwrap_err(),
            tx.exec_raw_params(&raw, &[]).await.unwrap_err(),
            tx.query_raw("SELECT 1").await.unwrap_err(),
            tx.query_raw_params("SELECT 1", &[]).await.unwrap_err(),
            insert(&*tx, table, 101, "autocommitted", 0)
                .await
                .unwrap_err(),
            tx.select(table).execute(&*tx).await.unwrap_err(),
            tx.savepoint("one").await.err().unwrap(),
            tx.commit().await.unwrap_err(),
        ];
        for error in errors {
            assert!(
                matches!(error, DatabaseError::TransactionInterrupted),
                "{what}: {error:?}"
            );
        }
        assert_abandoned(db, table, what).await;
    }

    create_items(db, table).await;

    let tx = db.begin_transaction().await.unwrap();
    insert(&*tx, table, 100, "lost", 0).await.unwrap();
    let slow = format!("INSERT INTO {table} SELECT 102, 'slow', SLEEP(2)");
    tokio::time::timeout(std::time::Duration::from_millis(300), tx.exec_raw(&slow))
        .await
        .expect_err("the statement takes longer");
    assert_interrupted(db, tx, table, "a raw statement").await;

    for polls in 1..500 {
        let tx = db.begin_transaction().await.unwrap();
        tx.exec_raw(&format!("INSERT INTO {table} VALUES (100, 'lost', 0)"))
            .await
            .unwrap();
        // A failed statement interrupts nothing
        insert(&*tx, table, 100, "again", 0).await.unwrap_err();
        let finished = cancelled(insert(&*tx, table, 103, "typed", 0), polls)
            .await
            .is_some();
        if finished {
            tx.commit().await.unwrap();
            assert_eq!(items(db, table).await.len(), 5);
            break;
        }
        // It can still be rolled back
        if polls % 2 == 0 {
            tx.rollback().await.unwrap();
            assert_abandoned(db, table, "rolled back").await;
        } else {
            let what = format!("a typed statement cancelled after {polls} polls");
            assert_interrupted(db, tx, table, &what).await;
        }
    }
    assert_eq!(items(db, table).await.len(), 5, "the insert never finished");
}

/// A transaction that added a column is undone. Queries that ran in it have the old columns then.
async fn undone_schema_changes(db: &dyn Database, table: &str, backend: Backend) {
    async fn change(tx: &dyn Database, table: &str) {
        tx.alter_table(table)
            .add_column("extra".to_string(), DataType::BigInt, true, None)
            .execute(tx)
            .await
            .unwrap();
        assert_columns(tx, table, 4, "changed").await;
    }

    async fn assert_columns(tx: &dyn Database, table: &str, count: usize, what: &str) {
        let row = insert(tx, table, 100, "new", 0).await.unwrap();
        assert_eq!(row.columns.len(), count, "{what}");
        let rows = tx.select(table).execute(tx).await.unwrap();
        assert_eq!(rows[0].columns.len(), count, "{what}");
        delete_one(tx, table, 100).await;
    }

    async fn assert_undone(db: &dyn Database, table: &str, what: &str) {
        let tx = db.begin_transaction().await.unwrap();
        assert_columns(&*tx, table, 3, what).await;
        tx.rollback().await.unwrap();
        assert_columns(db, table, 3, what).await;
    }

    // A changed table commits the transaction there
    if backend == Backend::Mysql {
        return;
    }
    create_items(db, table).await;

    let tx = db.begin_transaction().await.unwrap();
    change(&*tx, table).await;
    tx.rollback().await.unwrap();
    assert_undone(db, table, "rolled back").await;

    let tx = db.begin_transaction().await.unwrap();
    change(&*tx, table).await;
    drop(tx);
    assert_undone(db, table, "dropped").await;

    // PostgreSQL refuses all but the end of a failed transaction
    let tx = db.begin_transaction().await.unwrap();
    change(&*tx, table).await;
    insert(&*tx, table, 1, "exists", 0).await.unwrap_err();
    tx.rollback().await.unwrap();
    assert_undone(db, table, "failed and rolled back").await;

    if matches!(backend, Backend::DuckDb | Backend::Turso) {
        return; // Without savepoints
    }
    let tx = db.begin_transaction().await.unwrap();
    let savepoint = tx.savepoint("one").await.unwrap();
    change(&*tx, table).await;
    savepoint.rollback_to().await.unwrap();
    assert_columns(&*tx, table, 3, "to the savepoint").await;
    tx.commit().await.unwrap();
    assert_undone(db, table, "rolled back to a savepoint").await;
}

/// Nothing is greater or less than a null, whatever its type, and only nulls equal it.
async fn null_filters(db: &dyn Database, table: &str) {
    use DatabaseValue as V;

    create_items(db, table).await;
    let all = items(db, table).await;
    for null in [
        V::Null,
        V::Int32Opt(None),
        V::Int64Opt(None),
        V::Real64Opt(None),
        V::BoolOpt(None),
    ] {
        let what = format!("{null:?}");
        for operator in [">", ">=", "<", "<="] {
            macro_rules! compared {
                ($query:expr) => {
                    match operator {
                        ">" => $query.where_gt("amount", null.clone()),
                        ">=" => $query.where_gte("amount", null.clone()),
                        "<" => $query.where_lt("amount", null.clone()),
                        _ => $query.where_lte("amount", null.clone()),
                    }
                    .execute(db)
                    .await
                    .unwrap_or_else(|e| panic!("{operator} {what}: {e}"))
                };
            }
            assert_eq!(compared!(db.select(table)), [], "{operator} {what}");
            assert_eq!(
                compared!(db.update(table).value("amount", 1_i64)),
                [],
                "{operator} {what}"
            );
            assert_eq!(compared!(db.delete(table)), [], "{operator} {what}");
        }
        assert_eq!(items(db, table).await, all, "{what}");

        db.insert(table)
            .value("id", 4_i64)
            .value("name", V::Null)
            .value("amount", 5_i64)
            .execute(db)
            .await
            .unwrap();
        let updated = db
            .update(table)
            .value("amount", 6_i64)
            .where_eq("name", null.clone())
            .execute(db)
            .await
            .unwrap();
        assert_eq!(updated.len(), 1, "{what}");
        assert_eq!(int(&updated[0], "amount"), 6, "{what}");
        let deleted = db
            .delete(table)
            .where_eq("name", null)
            .execute(db)
            .await
            .unwrap();
        assert_eq!(deleted.len(), 1, "{what}");
        assert_eq!(items(db, table).await, all, "{what}");
    }
}

/// Tables that `MySQL` says nothing or too little about.
#[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
async fn unusual_tables(db: &dyn Database, table: &str, (): ()) {
    drop_table(db, table).await;
    db.exec_raw(&format!("CREATE TABLE {table} (name TEXT, amount INT)"))
        .await
        .unwrap();
    db.exec_raw(&format!("INSERT INTO {table} VALUES ('a', 1)"))
        .await
        .unwrap();
    let update = db.update(table).value("amount", 2_i64);
    let error = update.execute_first(db).await.unwrap_err().to_string();
    assert!(error.contains("neither a primary key nor"), "{error}");
    let rows = db.select(table).execute(db).await.unwrap();
    assert_eq!(int(&rows[0], "amount"), 1);

    // Its columns aren't in `information_schema`
    drop_table(db, table).await;
    db.exec_raw(&format!(
        "CREATE TEMPORARY TABLE {table} (id INT PRIMARY KEY, amount INT)"
    ))
    .await
    .unwrap();
    db.alter_table(table)
        .modify_column(
            "amount".to_string(),
            DataType::BigInt,
            Some(false),
            Some(DatabaseValue::Int64(7)),
        )
        .execute(db)
        .await
        .unwrap();
    let row = insert_defaults(db, table, 1).await;
    assert_eq!(int(&row, "amount"), 7);
}

async fn savepoints(db: &dyn Database, table: &str, backend: Backend) {
    create_items(db, table).await;
    let tx: Box<dyn DatabaseTransaction> = db.begin_transaction().await.unwrap();
    if backend == Backend::DuckDb {
        assert!(tx.savepoint("one").await.is_err());
        return;
    }
    let one = tx.savepoint("one").await.unwrap();
    insert(&*tx, table, 100, "undone", 0).await.unwrap();
    insert(&*tx, table, 100, "again", 0).await.unwrap_err();
    one.rollback_to().await.unwrap();
    let two = tx.savepoint("two").await.unwrap();
    insert(&*tx, table, 4, "kept", 0).await.unwrap();
    two.release().await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        items(db, table).await,
        owned(&[(1, "a", 10), (2, "b", 10), (3, "c", 20), (4, "kept", 0)])
    );
    delete_one(db, table, 4).await;

    // A savepoint may outlive its transaction
    let tx = db.begin_transaction().await.unwrap();
    insert(&*tx, table, 100, "lost", 0).await.unwrap();
    let savepoint = tx.savepoint("three").await.unwrap();
    drop(tx);
    drop(savepoint);
    assert_abandoned(db, table, "dropped before its savepoint").await;
}

/// The module `$name` with each test on the database that `$open` gives.
macro_rules! backend {
    ($name:ident, $backend:expr, $open:expr $(, #[$ignore:meta])?) => {
        mod $name {
            use super::*;

            backend!(@tests $name, $backend, $open, [$(#[$ignore])?],
                updates(),
                deletes(),
                upserts(),
                schema_changes(BACKEND),
                text_defaults(),
                values(BACKEND),
                big_numbers(BACKEND),
                dropped_transactions(),
                cancelled_transactions(),
                undone_schema_changes(BACKEND),
                null_filters(),
            );
            #[cfg(feature = "raw-sql")]
            backend!(@tests $name, $backend, $open, [$(#[$ignore])?],
                raw_schema_changes(BACKEND),
                raw_parameters(BACKEND),
            );
        }
    };
    (@tests $name:ident, $backend:expr, $open:expr, $ignore:tt,
        $($test:ident($($arg:ident)?),)*) => {
        $(backend!(@test $name, $backend, $open, $ignore, $test($($arg)?));)*
    };
    (@test $name:ident, $backend:expr, $open:expr, [$($ignore:tt)*],
        $test:ident($($arg:ident)?)) => {
        #[test_log::test(switchy_async::test(no_simulator))]
        $($ignore)*
        async fn $test() {
            #[allow(unused)]
            const BACKEND: Backend = $backend;
            let db = $open.await;
            let table = concat!("bb_", stringify!($name), "_", stringify!($test));
            super::$test(&db, table $(, $arg)?).await;
        }
    };
}

/// One test function on several backends, for what not all of them can do.
macro_rules! tests {
    ($run:ident: $($(#[$meta:meta])* $test:ident, $open:expr, $arg:expr;)*) => {
        $($(#[$meta])*
        #[test_log::test(switchy_async::test(no_simulator))]
        async fn $test() {
            $run(&$open.await, concat!("bb_", stringify!($test)), $arg).await;
        })*
    };
}

#[cfg(any(feature = "postgres-raw", feature = "postgres-sqlx"))]
fn postgres_url() -> String {
    std::env::var("POSTGRES_TEST_URL").expect("POSTGRES_TEST_URL names the server to test on")
}

#[cfg(feature = "postgres-raw")]
async fn open_postgres_raw() -> switchy_database::postgres::postgres::PostgresDatabase {
    let mut config = deadpool_postgres::Config::new();
    config.url = Some(postgres_url());
    config.options = Some("-c TimeZone=UTC".to_string());
    config.pool = Some(deadpool_postgres::PoolConfig::new(1));
    let pool = config
        .create_pool(
            Some(deadpool_postgres::Runtime::Tokio1),
            tokio_postgres::NoTls,
        )
        .unwrap();
    switchy_database::postgres::postgres::PostgresDatabase::new(pool)
}

#[cfg(feature = "postgres-raw")]
backend!(
    postgres_raw,
    Backend::Postgres,
    open_postgres_raw(),
    #[ignore = "needs the server POSTGRES_TEST_URL"]
);

#[cfg(feature = "postgres-sqlx")]
async fn open_postgres_sqlx() -> switchy_database::sqlx::postgres::PostgresSqlxDatabase {
    // One connection is kept for all that isn't in a transaction
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&postgres_url())
        .await
        .unwrap();
    switchy_database::sqlx::postgres::PostgresSqlxDatabase::new(std::sync::Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))
}

#[cfg(feature = "postgres-sqlx")]
backend!(
    postgres_sqlx,
    Backend::Postgres,
    open_postgres_sqlx(),
    #[ignore = "needs the server POSTGRES_TEST_URL"]
);

#[cfg(feature = "mysql-sqlx")]
async fn open_mysql_sqlx() -> switchy_database::sqlx::mysql::MySqlSqlxDatabase {
    let url = std::env::var("MYSQL_TEST_URL").expect("MYSQL_TEST_URL names the server to test on");
    let pool = sqlx::mysql::MySqlPoolOptions::new()
        .max_connections(1)
        // A check that is cancelled closes the connection, with all that was prepared on it
        .test_before_acquire(false)
        .connect(&url)
        .await
        .unwrap();
    switchy_database::sqlx::mysql::MySqlSqlxDatabase::new(std::sync::Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))
}

#[cfg(feature = "mysql-sqlx")]
backend!(
    mysql_sqlx,
    Backend::Mysql,
    open_mysql_sqlx(),
    #[ignore = "needs the server MYSQL_TEST_URL"]
);

#[cfg(feature = "sqlite-rusqlite")]
async fn open_rusqlite() -> switchy_database::rusqlite::RusqliteDatabase {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    switchy_database::rusqlite::RusqliteDatabase::new(vec![std::sync::Arc::new(
        switchy_async::sync::Mutex::new(connection),
    )])
}

#[cfg(feature = "sqlite-rusqlite")]
backend!(sqlite_rusqlite, Backend::Rusqlite, open_rusqlite());

#[cfg(feature = "sqlite-sqlx")]
async fn open_sqlite_sqlx() -> switchy_database::sqlx::sqlite::SqliteSqlxDatabase {
    static OPENED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = OPENED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // One connection is kept for all that isn't in a transaction
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect(&format!(
            "sqlite:file:backend_behavior_{number}?mode=memory&cache=shared"
        ))
        .await
        .unwrap();
    switchy_database::sqlx::sqlite::SqliteSqlxDatabase::new(std::sync::Arc::new(
        switchy_async::sync::Mutex::new(pool),
    ))
}

#[cfg(feature = "sqlite-sqlx")]
backend!(sqlite_sqlx, Backend::Sqlite, open_sqlite_sqlx());

#[cfg(feature = "turso")]
async fn open_turso() -> switchy_database::turso::TursoDatabase {
    switchy_database::turso::TursoDatabase::new(":memory:")
        .await
        .unwrap()
}

#[cfg(feature = "turso")]
backend!(turso, Backend::Turso, open_turso());

#[cfg(feature = "duckdb")]
async fn open_duckdb() -> switchy_database::duckdb::DuckDbDatabase {
    let connection = ::duckdb::Connection::open_in_memory().unwrap();
    switchy_database::duckdb::DuckDbDatabase::new(vec![std::sync::Arc::new(
        switchy_async::sync::Mutex::new(connection),
    )])
}

#[cfg(feature = "duckdb")]
backend!(duckdb, Backend::DuckDb, open_duckdb());

/// All statements share a connection with the transaction.
#[cfg(feature = "duckdb")]
async fn open_duckdb_shared() -> switchy_database::duckdb::DuckDbDatabase {
    use switchy_database::duckdb::{DuckDbConfig, DuckDbDatabase};

    let connection = std::sync::Arc::new(switchy_async::sync::Mutex::new(
        ::duckdb::Connection::open_in_memory().unwrap(),
    ));
    DuckDbDatabase::new_with_config(
        vec![connection.clone(), connection],
        DuckDbConfig::default(),
    )
}

#[cfg(feature = "duckdb")]
backend!(duckdb_shared, Backend::DuckDb, open_duckdb_shared());

// Not Turso, which has no savepoints here
tests! { savepoints:
    #[cfg(feature = "postgres-raw")]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    savepoints_postgres_raw, open_postgres_raw(), Backend::Postgres;
    #[cfg(feature = "postgres-sqlx")]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    savepoints_postgres_sqlx, open_postgres_sqlx(), Backend::Postgres;
    #[cfg(feature = "mysql-sqlx")]
    #[ignore = "needs the server MYSQL_TEST_URL"]
    savepoints_mysql_sqlx, open_mysql_sqlx(), Backend::Mysql;
    #[cfg(feature = "sqlite-rusqlite")]
    savepoints_sqlite_rusqlite, open_rusqlite(), Backend::Rusqlite;
    #[cfg(feature = "sqlite-sqlx")]
    savepoints_sqlite_sqlx, open_sqlite_sqlx(), Backend::Sqlite;
    #[cfg(feature = "duckdb")]
    savepoints_duckdb, open_duckdb(), Backend::DuckDb;
}

tests! { cancelled_statement:
    #[cfg(all(feature = "raw-sql", feature = "postgres-raw"))]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    cancelled_statement_postgres_raw, open_postgres_raw(), "SELECT pg_sleep(2)";
    #[cfg(all(feature = "raw-sql", feature = "postgres-sqlx"))]
    #[ignore = "needs the server POSTGRES_TEST_URL"]
    cancelled_statement_postgres_sqlx, open_postgres_sqlx(), "SELECT pg_sleep(2)";
    #[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
    #[ignore = "needs the server MYSQL_TEST_URL"]
    cancelled_statement_mysql_sqlx, open_mysql_sqlx(), "SELECT SLEEP(2)";
}

tests! { cancelled_writes:
    #[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
    #[ignore = "needs the server MYSQL_TEST_URL"]
    cancelled_writes_mysql_sqlx, open_mysql_sqlx(), ();
}

tests! { interrupted_transactions:
    #[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
    #[ignore = "needs the server MYSQL_TEST_URL"]
    interrupted_transactions_mysql_sqlx, open_mysql_sqlx(), ();
}

tests! { unusual_tables:
    #[cfg(all(feature = "raw-sql", feature = "mysql-sqlx"))]
    #[ignore = "needs the server MYSQL_TEST_URL"]
    unusual_tables_mysql_sqlx, open_mysql_sqlx(), ();
}
