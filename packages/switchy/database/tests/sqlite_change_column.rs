//! Changing a column in `SQLite` keeps the rows of other tables and everything else that belongs
//! to the table. Every backend runs the same tests.
#![cfg(all(feature = "schema", feature = "raw-sql"))]

use std::sync::Arc;

use switchy_database::{
    Database, DatabaseError, DatabaseTransaction, DatabaseValue,
    schema::{DataType, alter_table},
};

async fn run(db: &dyn Database, statements: &[&str]) {
    for sql in statements {
        db.exec_raw(sql)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
}

/// The values of the rows of `sql`, as `a|b`.
async fn rows(db: &dyn Database, sql: &str) -> Vec<String> {
    // sqlx asks the pool, whose only connection the database may still hold
    db.clear_connection_cache().await;
    db.query_raw(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .into_iter()
        .map(|row| {
            row.columns
                .into_iter()
                .map(|(_, value)| match value {
                    DatabaseValue::Null => "NULL".to_string(),
                    DatabaseValue::String(x) => x,
                    DatabaseValue::Int64(x) => x.to_string(),
                    DatabaseValue::Real64(x) => format!("{x:?}"),
                    other => format!("{other:?}"),
                })
                .collect::<Vec<_>>()
                .join("|")
        })
        .collect()
}

async fn begin(db: &dyn Database) -> Box<dyn DatabaseTransaction> {
    db.clear_connection_cache().await;
    db.begin_transaction().await.unwrap()
}

async fn change(
    db: &dyn Database,
    table: &str,
    column: &str,
    data_type: DataType,
    nullable: Option<bool>,
    default: Option<DatabaseValue>,
) -> Result<(), DatabaseError> {
    alter_table(table)
        .modify_column(column.to_string(), data_type, nullable, default)
        .execute(db)
        .await
}

/// The statement that made `table`, without the spaces that Turso adds.
async fn definition(db: &dyn Database, table: &str) -> String {
    let sql = rows(
        db,
        &format!("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = '{table}'"),
    )
    .await;
    sql[0]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .replace(" (", "(")
        .replace("- ", "-")
}

/// Both connections of `db` enforce foreign keys, are in no transaction and see no leftovers.
async fn assert_settled(db: &dyn Database) {
    // The second one cannot be the first, which is in use. Neither could begin if it had not
    // ended what it did before.
    let connections = [begin(db).await, begin(db).await];
    for tx in &connections {
        assert_eq!(rows(&**tx, "PRAGMA foreign_keys").await, ["1"]);
        let left = rows(
            &**tx,
            "SELECT name FROM sqlite_master WHERE name LIKE '%switchy_new%'",
        )
        .await;
        assert_eq!(left, Vec::<String>::new());
    }
    for tx in connections {
        tx.rollback().await.unwrap();
    }
}

const PARENT_AND_CHILDREN: &[&str] = &[
    "CREATE TABLE artists (id INTEGER PRIMARY KEY, title TEXT, year TEXT UNIQUE)",
    "CREATE TABLE albums (id INTEGER PRIMARY KEY, \
     artist INTEGER NOT NULL REFERENCES artists(id) ON DELETE CASCADE)",
    "CREATE TABLE tracks (id INTEGER PRIMARY KEY, \
     artist INTEGER REFERENCES artists ON DELETE SET NULL)",
    "INSERT INTO artists VALUES (1, 'a', '1990'), (2, 'b', '2000')",
    "INSERT INTO albums VALUES (10, 1), (11, 1), (12, 2)",
    "INSERT INTO tracks VALUES (20, 1), (21, NULL)",
];

async fn keeps_rows_that_refer_to_the_table(db: &dyn Database) {
    run(db, PARENT_AND_CHILDREN).await;
    for (column, data_type) in [
        ("year", DataType::BigInt),
        ("title", DataType::VarChar(9)),
        ("id", DataType::BigInt),
    ] {
        change(db, "artists", column, data_type, None, None)
            .await
            .unwrap();
        assert_eq!(
            rows(db, "SELECT id, artist FROM albums ORDER BY id").await,
            ["10|1", "11|1", "12|2"]
        );
        assert_eq!(
            rows(db, "SELECT id, artist FROM tracks ORDER BY id").await,
            ["20|1", "21|NULL"]
        );
        assert_settled(db).await;
    }
    assert_eq!(
        rows(db, "SELECT id, title, year FROM artists ORDER BY id").await,
        ["1|a|1990", "2|b|2000"]
    );

    // The keys still work
    assert!(
        db.exec_raw("INSERT INTO albums VALUES (13, 99)")
            .await
            .is_err()
    );
    run(db, &["DELETE FROM artists WHERE id = 1"]).await;
    assert_eq!(rows(db, "SELECT id FROM albums").await, ["12"]);
}

async fn keeps_a_table_that_refers_to_itself(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE folders (id INTEGER PRIMARY KEY, name TEXT, \
             parent INTEGER REFERENCES folders(id) ON DELETE CASCADE)",
            "INSERT INTO folders VALUES (1, '1', NULL), (2, '2', 1), (3, '3', 2)",
        ],
    )
    .await;
    change(db, "folders", "name", DataType::BigInt, None, None)
        .await
        .unwrap();
    assert_eq!(
        rows(db, "SELECT id, name, parent FROM folders ORDER BY id").await,
        ["1|1|NULL", "2|2|1", "3|3|2"]
    );
    run(db, &["DELETE FROM folders WHERE id = 1"]).await;
    assert_eq!(rows(db, "SELECT count(*) FROM folders").await, ["0"]);
}

async fn in_a_transaction(db: &dyn Database) {
    run(db, PARENT_AND_CHILDREN).await;

    // Foreign keys can't be turned off here, so the rows of `albums` would go
    let tx = begin(db).await;
    let error = change(&*tx, "artists", "year", DataType::BigInt, None, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, DatabaseError::UnsupportedOperation(x) if x.contains("transaction")),
        "{error}"
    );
    // Nothing refers to this one
    change(&*tx, "tracks", "artist", DataType::BigInt, Some(true), None)
        .await
        .unwrap();
    // One that fails leaves the rest of the transaction as it was
    change(
        &*tx,
        "tracks",
        "artist",
        DataType::BigInt,
        Some(false),
        None,
    )
    .await
    .unwrap_err();
    tx.exec_raw("INSERT INTO tracks VALUES (22, 2)")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        rows(db, "SELECT id, artist FROM tracks ORDER BY id").await,
        ["20|1", "21|NULL", "22|2"]
    );
    assert_eq!(rows(db, "SELECT count(*) FROM albums").await, ["3"]);

    let tx = begin(db).await;
    change(&*tx, "tracks", "artist", DataType::Text, None, None)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert!(definition(db, "tracks").await.contains("artist INTEGER"));
    assert_settled(db).await;
}

/// Names that contain each other, are the table's, or need quotes.
async fn names(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE item (user_id TEXT, id TEXT, item TEXT DEFAULT 'item id TEXT', \
             item_id TEXT, \"id TEXT\" TEXT, CHECK (item.id <> 'item'))",
            "INSERT INTO item VALUES ('1', '2', '3', '4', '5')",
            "CREATE TABLE \"my \"\"order\"\"\" (\"select\" TEXT, [group] TEXT, `a``b` TEXT, \
             \"primary\" TEXT UNIQUE)",
            "INSERT INTO \"my \"\"order\"\"\" VALUES ('1', '2', '3', '4')",
        ],
    )
    .await;

    change(db, "item", "id", DataType::BigInt, None, None)
        .await
        .unwrap();
    // The names of tables and columns have no case
    change(db, "ITEM", "Item", DataType::BigInt, None, None)
        .await
        .unwrap();
    let info = db.get_table_info("item").await.unwrap().unwrap();
    for (name, data_type) in [
        ("user_id", DataType::Text),
        ("id", DataType::BigInt),
        ("item", DataType::BigInt),
        ("item_id", DataType::Text),
        ("id TEXT", DataType::Text),
    ] {
        assert_eq!(info.columns[name].data_type, data_type, "{name}");
    }
    assert_eq!(
        rows(db, "SELECT user_id, id, item, item_id FROM item").await,
        ["1|2|3|4"]
    );
    run(db, &["INSERT INTO item (id) VALUES (7)"]).await;
    assert_eq!(
        rows(db, "SELECT item FROM item WHERE id = 7").await,
        ["item id TEXT"]
    );
    db.exec_raw("INSERT INTO item (id) VALUES ('item')")
        .await
        .unwrap_err();

    let order = "my \"order\"";
    for column in ["select", "group", "a`b", "primary"] {
        change(db, order, column, DataType::BigInt, Some(false), None)
            .await
            .unwrap();
    }
    assert_eq!(
        rows(db, "SELECT * FROM \"my \"\"order\"\"\"").await,
        ["1|2|3|4"]
    );
    let sql = definition(db, order).await;
    assert_eq!(sql.matches("INTEGER NOT NULL").count(), 4, "{sql}");
    assert!(sql.contains("UNIQUE"), "{sql}");
}

/// What the changed column and its neighbours are declared with stays.
async fn constraints(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE owners (id INTEGER PRIMARY KEY)",
            "INSERT INTO owners VALUES (1)",
            "CREATE TABLE things (\
             id INTEGER PRIMARY KEY AUTOINCREMENT, \
             code TEXT NOT NULL COLLATE NOCASE UNIQUE CHECK (length(code) < 9 AND code <> 'a,b') \
             DEFAULT 'it''s', \
             owner INTEGER DEFAULT 1 REFERENCES owners(id) ON DELETE SET NULL ON UPDATE CASCADE, \
             amount DECIMAL(10, 2) DEFAULT -1.5 CONSTRAINT positive CHECK (amount > -2), \
             UNIQUE (owner, amount))",
            "INSERT INTO things (id, code) VALUES (1, 'x')",
            "INSERT INTO things (id, code, amount) VALUES (9, 'y', 3)",
            "DELETE FROM things WHERE id = 9",
        ],
    )
    .await;

    for (column, data_type) in [
        ("code", DataType::VarChar(20)),
        ("owner", DataType::BigInt),
        ("amount", DataType::Double),
        ("id", DataType::BigInt),
    ] {
        change(db, "things", column, data_type, None, None)
            .await
            .unwrap();
    }

    let sql = definition(db, "things").await;
    for part in [
        "VARCHAR(20) NOT NULL COLLATE NOCASE UNIQUE CHECK",
        "DEFAULT 'it''s'",
        "REFERENCES owners(id) ON DELETE SET NULL ON UPDATE CASCADE",
        "DEFAULT -1.5 CONSTRAINT positive CHECK",
        "UNIQUE(owner, amount)",
    ] {
        assert!(sql.contains(part), "{part} in {sql}");
    }

    // Neither the ids of deleted rows nor the defaults are lost
    run(db, &["INSERT INTO things (amount) VALUES (7)"]).await;
    assert_eq!(
        rows(db, "SELECT id, code, owner, amount FROM things ORDER BY id").await,
        ["1|x|1|-1.5", "10|it's|1|7.0"]
    );
    for refused in [
        "INSERT INTO things (code, amount) VALUES ('X', 8)",
        "INSERT INTO things (code, amount) VALUES ('123456789', 8)",
        "INSERT INTO things (code, amount) VALUES (NULL, 8)",
        "INSERT INTO things (code, amount) VALUES ('z', -9)",
        "INSERT INTO things (code, owner) VALUES ('z', 5)",
        "INSERT INTO things (code, amount) VALUES ('z', 7)",
    ] {
        assert!(db.exec_raw(refused).await.is_err(), "{refused}");
    }
    run(db, &["DELETE FROM owners"]).await;
    assert_eq!(
        rows(db, "SELECT DISTINCT owner FROM things").await,
        ["NULL"]
    );
}

async fn nullability_and_defaults(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT CONSTRAINT needed NOT NULL ON CONFLICT ABORT DEFAULT ('x' || 'y'), b)",
            "INSERT INTO t VALUES (1, 'q', '5')",
        ],
    )
    .await;
    change(
        db,
        "t",
        "a",
        DataType::Text,
        Some(true),
        Some(DatabaseValue::String("it's".into())),
    )
    .await
    .unwrap();
    change(
        db,
        "t",
        "b",
        DataType::BigInt,
        Some(false),
        Some(DatabaseValue::Int64(-3)),
    )
    .await
    .unwrap();
    run(
        db,
        &[
            "INSERT INTO t (id) VALUES (2)",
            "INSERT INTO t (id, a) VALUES (3, NULL)",
        ],
    )
    .await;
    assert_eq!(
        rows(db, "SELECT id, a, b FROM t ORDER BY id").await,
        ["1|q|5", "2|it's|-3", "3|NULL|-3"]
    );
    db.exec_raw("INSERT INTO t (id, b) VALUES (4, NULL)")
        .await
        .unwrap_err();
}

/// Indexes, triggers and views come back, also those of other tables that name this one.
async fn indexes_triggers_and_views(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE songs (id INTEGER PRIMARY KEY, name TEXT, plays TEXT)",
            "CREATE TABLE log (line TEXT)",
            "CREATE VIEW names AS SELECT id, name, plays FROM songs",
            "CREATE VIEW loud AS SELECT upper(name) AS name FROM names",
            "CREATE VIEW lines AS SELECT line FROM log",
            "CREATE INDEX songs_plays ON songs (plays) WHERE plays IS NOT NULL",
            "CREATE UNIQUE INDEX songs_name ON songs (name COLLATE NOCASE)",
            "CREATE TRIGGER songs_added AFTER INSERT ON songs \
             BEGIN INSERT INTO log VALUES ('added ' || new.name); END",
            "CREATE TRIGGER songs_deleted AFTER DELETE ON songs \
             BEGIN INSERT INTO log VALUES ('deleted ' || old.name); END",
            "CREATE TRIGGER log_counts AFTER INSERT ON log WHEN new.line LIKE 'play %' \
             BEGIN UPDATE songs SET plays = plays + 1 WHERE name = substr(new.line, 6); END",
            "INSERT INTO songs VALUES (1, 'one', '4')",
        ],
    )
    .await;
    let names = "SELECT type, name, tbl_name FROM sqlite_master ORDER BY type, name";
    let before = rows(db, names).await;

    change(db, "songs", "plays", DataType::BigInt, None, None)
        .await
        .unwrap();

    assert_eq!(rows(db, names).await, before);
    // Copying and dropping fired nothing
    assert_eq!(rows(db, "SELECT line FROM lines").await, ["added one"]);
    run(
        db,
        &[
            "INSERT INTO songs VALUES (2, 'two', 0)",
            "INSERT INTO log VALUES ('play one')",
            "DELETE FROM songs WHERE id = 2",
        ],
    )
    .await;
    assert_eq!(
        rows(db, "SELECT line FROM log").await,
        ["added one", "added two", "play one", "deleted two"]
    );
    assert_eq!(rows(db, "SELECT plays FROM names").await, ["5"]);
    assert_eq!(rows(db, "SELECT name FROM loud").await, ["ONE"]);
    db.exec_raw("INSERT INTO songs VALUES (3, 'ONE', 0)")
        .await
        .unwrap_err();
}

/// Rows without an integer key keep their rowid, which others may know them by.
async fn keeps_rowids(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE words (word TEXT PRIMARY KEY, oid TEXT)",
            "INSERT INTO words (rowid, word, oid) VALUES (5, 'a', '1'), (9, 'b', '2')",
        ],
    )
    .await;
    change(db, "words", "oid", DataType::BigInt, None, None)
        .await
        .unwrap();
    assert_eq!(
        rows(db, "SELECT rowid AS r, word, oid FROM words ORDER BY word").await,
        ["5|a|1", "9|b|2"]
    );
}

async fn strict_tables(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE s (id INTEGER PRIMARY KEY, a TEXT) STRICT",
            "INSERT INTO s VALUES (1, '7')",
        ],
    )
    .await;
    change(db, "s", "a", DataType::VarChar(5), Some(false), None)
        .await
        .unwrap();
    change(db, "s", "a", DataType::BigInt, None, None)
        .await
        .unwrap();
    assert!(definition(db, "s").await.ends_with(") STRICT"));
    assert_eq!(rows(db, "SELECT a + 1 AS a FROM s").await, ["8"]);
    db.exec_raw("INSERT INTO s VALUES (2, 'text')")
        .await
        .unwrap_err();
}

/// A change that fails halfway changes nothing.
async fn failures(db: &dyn Database) {
    run(db, PARENT_AND_CHILDREN).await;
    run(
        db,
        &[
            "CREATE VIEW titles AS SELECT title FROM artists",
            "CREATE TABLE codes (code TEXT PRIMARY KEY)",
            "CREATE TABLE uses (code TEXT REFERENCES codes(code) ON DELETE CASCADE)",
            "INSERT INTO codes VALUES ('01'), ('2')",
            "INSERT INTO uses VALUES ('01'), ('2')",
            "UPDATE artists SET title = NULL WHERE id = 2",
        ],
    )
    .await;
    let schema = "SELECT type, name, sql FROM sqlite_master ORDER BY type, name";
    let before = rows(db, schema).await;

    // A row has no title
    change(db, "artists", "title", DataType::Text, Some(false), None)
        .await
        .unwrap_err();
    // '01' becomes 1, which is not the code '01'
    let error = change(db, "uses", "code", DataType::BigInt, None, None)
        .await
        .unwrap_err();
    assert!(
        matches!(error, DatabaseError::ForeignKeyViolation(_)),
        "{error}"
    );
    for (table, column) in [
        ("artists", "nothing"),
        ("nothing", "id"),
        ("titles", "title"),
    ] {
        let error = change(db, table, column, DataType::Text, None, None)
            .await
            .unwrap_err();
        assert!(matches!(error, DatabaseError::InvalidSchema(_)), "{error}");
    }

    assert_eq!(rows(db, schema).await, before);
    assert_eq!(rows(db, "SELECT count(*) FROM albums").await, ["3"]);
    assert_eq!(rows(db, "SELECT code FROM uses").await, ["01", "2"]);
    assert_settled(db).await;
}

/// The table's own ON CONFLICT clauses do not decide what happens to its rows.
async fn conflict_clauses(db: &dyn Database) {
    for clause in ["REPLACE", "IGNORE", "ROLLBACK"] {
        let table = format!("codes_{}", clause.to_lowercase());
        run(
            db,
            &[
                &format!(
                    "CREATE TABLE {table} (id INTEGER PRIMARY KEY, \
                     code TEXT UNIQUE ON CONFLICT {clause})"
                ),
                &format!("INSERT INTO {table} VALUES (1, '1'), (2, '01'), (3, '7')"),
            ],
        )
        .await;
        let content = format!("SELECT id, code FROM {table} ORDER BY id");

        // Both are 1
        let tx = begin(db).await;
        tx.exec_raw(&format!("INSERT INTO {table} VALUES (4, '8')"))
            .await
            .unwrap();
        let error = change(&*tx, &table, "code", DataType::BigInt, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("UNIQUE"), "{clause}: {error}");
        tx.commit().await.unwrap();
        assert_eq!(rows(db, &content).await, ["1|1", "2|01", "3|7", "4|8"]);
        change(db, &table, "code", DataType::BigInt, None, None)
            .await
            .unwrap_err();
        assert_eq!(rows(db, &content).await, ["1|1", "2|01", "3|7", "4|8"]);

        run(db, &[&format!("DELETE FROM {table} WHERE id = 2")]).await;
        change(db, &table, "code", DataType::BigInt, None, None)
            .await
            .unwrap();
        assert_eq!(rows(db, &content).await, ["1|1", "3|7", "4|8"]);
        let sql = definition(db, &table).await;
        assert!(sql.contains(&format!("ON CONFLICT {clause}")), "{sql}");
    }
}

/// Values convert to the same value, or the change is refused.
async fn conversions(db: &dyn Database) {
    let (text, integer, real, blob) = (
        DataType::Text,
        DataType::BigInt,
        DataType::Double,
        DataType::Blob,
    );
    for (declared, value, data_type, expected) in [
        // To numbers
        ("TEXT", "'7'", &integer, Some("integer 7")),
        ("TEXT", "'-1e2'", &integer, Some("integer -100")),
        ("TEXT", "'1.5'", &real, Some("real 1.5")),
        ("REAL", "2.0", &integer, Some("integer 2")),
        ("INTEGER", "2", &real, Some("real 2.0")),
        ("TEXT", "'abc'", &integer, None),
        ("TEXT", "'7 songs'", &integer, None),
        ("TEXT", "''", &integer, None),
        ("TEXT", "'true'", &DataType::Bool, None),
        ("TEXT", "'1.5'", &integer, None),
        ("TEXT", "'9223372036854775808'", &integer, None),
        ("REAL", "1.5", &integer, None),
        ("INTEGER", "9007199254740993", &real, None),
        ("BLOB", "x'37'", &integer, None),
        // To text and blobs
        ("INTEGER", "7", &text, Some("text 7")),
        ("REAL", "1.5", &DataType::Decimal(5, 2), Some("text 1.5")),
        ("REAL", "9e999", &text, None),
        ("BLOB", "x'6162'", &text, Some("text ab")),
        ("TEXT", "'ab'", &blob, Some("blob ab")),
        // The same affinity, so whatever is there stays
        ("BOOLEAN", "'true'", &DataType::Bool, Some("text true")),
        ("INT", "1.5", &DataType::Int, Some("real 1.5")),
        ("INT", "'abc'", &integer, Some("text abc")),
        ("VARCHAR(3)", "x'61'", &text, Some("blob a")),
        // It may stand for anything
        (
            "TEXT",
            "'2024-01-01'",
            &DataType::Custom("DATETIME".to_string()),
            Some("text 2024-01-01"),
        ),
    ] {
        // Found by its rowid, or as the key
        for key in ["", "PRIMARY KEY"] {
            let case = format!("{declared} {key} {value} to {data_type:?}");
            run(
                db,
                &[
                    "DROP TABLE IF EXISTS c",
                    &format!("CREATE TABLE c (v {declared} {key})"),
                    &format!("INSERT INTO c VALUES ({value})"),
                ],
            )
            .await;
            let content = "SELECT typeof(v) || ' ' || CAST(v AS TEXT) AS v FROM c";
            let before = rows(db, content).await;
            let result = change(db, "c", "v", data_type.clone(), None, None).await;
            // INTEGER PRIMARY KEY takes nothing but integers
            let integer_key = !key.is_empty()
                && matches!(data_type, DataType::BigInt | DataType::Int | DataType::Bool);
            if let Some(expected) = expected.filter(|x| !integer_key || x.starts_with("integer")) {
                result.unwrap_or_else(|e| panic!("{case}: {e}"));
                assert_eq!(rows(db, content).await, [expected], "{case}");
                continue;
            }
            result.expect_err(&case);
            assert_eq!(rows(db, content).await, before, "{case}");
        }
    }

    // Among other rows, with nulls, and only the nullability changes
    run(
        db,
        &[
            "CREATE TABLE d (a INT, b BOOLEAN, c TEXT, PRIMARY KEY (c, a))",
            "INSERT INTO d VALUES (1, 1.5, '1'), (1, 'true', '2'), (2, NULL, 'x'), (3, 0, NULL)",
        ],
    )
    .await;
    change(db, "d", "c", DataType::BigInt, None, None)
        .await
        .unwrap_err();
    run(db, &["UPDATE d SET c = 2 WHERE c = 'x'"]).await;
    change(db, "d", "c", DataType::BigInt, None, None)
        .await
        .unwrap();
    change(db, "d", "a", DataType::Int, Some(false), None)
        .await
        .unwrap();
    change(db, "d", "b", DataType::Bool, Some(true), None)
        .await
        .unwrap();
    assert_eq!(
        rows(db, "SELECT a, b, c FROM d ORDER BY rowid").await,
        ["1|1.5|1", "1|true|2", "2|NULL|2", "3|0|NULL"]
    );
}

/// As `INTEGER PRIMARY KEY`, a null key would become a new number.
async fn null_keys(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE k (id INT PRIMARY KEY, a TEXT)",
            "INSERT INTO k VALUES (NULL, 'x'), (5, 'y')",
        ],
    )
    .await;
    change(db, "k", "id", DataType::BigInt, None, None)
        .await
        .unwrap_err();
    assert_eq!(
        rows(db, "SELECT id, a FROM k ORDER BY a").await,
        ["NULL|x", "5|y"]
    );
    run(db, &["DELETE FROM k WHERE id IS NULL"]).await;
    change(db, "k", "id", DataType::BigInt, None, None)
        .await
        .unwrap();
    assert_eq!(rows(db, "SELECT id, a FROM k").await, ["5|y"]);
}

/// Temporary tables are on one connection, so all of this is in a transaction.
async fn temporary_tables(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE things (id INTEGER PRIMARY KEY AUTOINCREMENT, a TEXT)",
            "CREATE TABLE log (line TEXT)",
            "CREATE INDEX things_a ON things (a)",
            "CREATE TRIGGER logged AFTER INSERT ON log \
             BEGIN UPDATE things SET a = a + 1; END",
            "INSERT INTO things VALUES (1, '1'), (9, '9')",
            "DELETE FROM things WHERE id = 9",
        ],
    )
    .await;
    let tx = begin(db).await;
    let schema = "SELECT type, name, sql FROM sqlite_master ORDER BY type, name";
    let before = rows(&*tx, schema).await;

    for hidden in ["things", "log"] {
        run(&*tx, &[&format!("CREATE TEMP TABLE {hidden} (a, line)")]).await;
        let error = change(&*tx, "things", "a", DataType::BigInt, None, None)
            .await
            .unwrap_err();
        assert!(
            matches!(&error, DatabaseError::UnsupportedOperation(x) if x.contains(hidden)),
            "{error}"
        );
        assert_eq!(rows(&*tx, schema).await, before);
        run(&*tx, &[&format!("DROP TABLE temp.{hidden}")]).await;
    }

    // One that counts too has a counter of its own
    run(
        &*tx,
        &[
            "CREATE TEMP TABLE counted (id INTEGER PRIMARY KEY AUTOINCREMENT, a)",
            "INSERT INTO counted (a) VALUES (1)",
        ],
    )
    .await;
    change(&*tx, "things", "a", DataType::BigInt, None, None)
        .await
        .unwrap();
    run(&*tx, &["INSERT INTO things (a) VALUES (2)"]).await;
    assert_eq!(
        rows(&*tx, "SELECT id, a FROM things ORDER BY id").await,
        ["1|1", "10|2"]
    );
    assert_eq!(
        rows(
            &*tx,
            "SELECT name FROM main.sqlite_master WHERE name IN ('things_a', 'logged') ORDER BY name"
        )
        .await,
        ["logged", "things_a"]
    );

    let error = change(&*tx, "counted", "a", DataType::Text, None, None)
        .await
        .unwrap_err();
    assert!(matches!(error, DatabaseError::InvalidSchema(_)), "{error}");
    tx.rollback().await.unwrap();
}

async fn text_defaults(db: &dyn Database) {
    use switchy_database::schema::Column;

    let text = "it's; -- \"x\"";
    let column = |name: &str| Column {
        name: name.to_string(),
        nullable: true,
        auto_increment: false,
        data_type: DataType::Text,
        default: Some(DatabaseValue::String(text.to_string())),
    };
    db.create_table("defaults")
        .column(Column {
            data_type: DataType::BigInt,
            default: None,
            ..column("id")
        })
        .column(column("created"))
        .column(Column {
            default: None,
            ..column("changed")
        })
        .execute(db)
        .await
        .unwrap();
    alter_table("defaults")
        .add_column(
            "added".to_string(),
            DataType::Text,
            false,
            Some(DatabaseValue::String(text.to_string())),
        )
        .modify_column(
            "changed".to_string(),
            DataType::Text,
            None,
            Some(DatabaseValue::StringOpt(Some(text.to_string()))),
        )
        .execute(db)
        .await
        .unwrap();
    run(db, &["INSERT INTO defaults (id) VALUES (1)"]).await;
    assert_eq!(
        rows(db, "SELECT created, changed, added FROM defaults").await,
        [format!("{text}|{text}|{text}")]
    );
}

macro_rules! tests {
    ($db:ident, $($name:ident),* $(,)?) => {
        $(
            #[tokio::test]
            async fn $name() {
                let directory = tempfile::tempdir().unwrap();
                let db = $db(&directory.path().join("test.db")).await;
                super::$name(&db).await;
            }
        )*
    };
}

macro_rules! all_tests {
    ($db:ident) => {
        tests!(
            $db,
            keeps_rows_that_refer_to_the_table,
            keeps_a_table_that_refers_to_itself,
            in_a_transaction,
            names,
            constraints,
            nullability_and_defaults,
            indexes_triggers_and_views,
            keeps_rowids,
            strict_tables,
            failures,
            conflict_clauses,
            conversions,
            null_keys,
            temporary_tables,
            text_defaults,
        );
    };
}

/// What Turso has only as an experiment.
#[cfg(any(feature = "sqlite-rusqlite", feature = "sqlite-sqlx"))]
macro_rules! sqlite_tests {
    ($db:ident) => {
        tests!(
            $db,
            generated_columns_and_without_rowid,
            temporary_triggers_and_views,
        );
    };
}

#[cfg(any(feature = "sqlite-rusqlite", feature = "sqlite-sqlx"))]
async fn generated_columns_and_without_rowid(db: &dyn Database) {
    run(
        db,
        &[
            "CREATE TABLE g (a TEXT, b INT GENERATED ALWAYS AS (a + 1) STORED, \
             c TEXT AS (a || '!'), PRIMARY KEY (a)) WITHOUT ROWID, STRICT",
            "INSERT INTO g VALUES ('1')",
        ],
    )
    .await;
    change(db, "g", "a", DataType::BigInt, Some(false), None)
        .await
        .unwrap();
    change(db, "g", "b", DataType::Double, None, None)
        .await
        .unwrap();
    assert_eq!(rows(db, "SELECT a, b, c FROM g").await, ["1|2.0|1!"]);
    let sql = definition(db, "g").await;
    for part in [
        "REAL GENERATED ALWAYS AS",
        "STORED",
        "WITHOUT ROWID, STRICT",
    ] {
        assert!(sql.contains(part), "{part} in {sql}");
    }
}

#[cfg(any(feature = "sqlite-rusqlite", feature = "sqlite-sqlx"))]
async fn temporary_triggers_and_views(db: &dyn Database) {
    // They are on one connection, so all of this is in a transaction
    let tx = begin(db).await;
    run(
        &*tx,
        &[
            "CREATE TABLE t (id INTEGER PRIMARY KEY, a TEXT)",
            "CREATE TEMP TABLE seen (id)",
            "CREATE TEMP VIEW v AS SELECT a FROM main.t",
            "CREATE TEMP TRIGGER watch AFTER INSERT ON main.t \
             BEGIN INSERT INTO seen VALUES (new.id); END",
        ],
    )
    .await;
    change(&*tx, "t", "a", DataType::BigInt, None, None)
        .await
        .unwrap();
    run(&*tx, &["INSERT INTO t VALUES (3, 4)"]).await;
    assert_eq!(rows(&*tx, "SELECT id FROM seen").await, ["3"]);
    assert_eq!(rows(&*tx, "SELECT a FROM v").await, ["4"]);
    tx.rollback().await.unwrap();
}

/// Two connections to one file. A change never waits here, so its future cannot be dropped
/// halfway.
#[cfg(feature = "sqlite-rusqlite")]
mod rusqlite_backend {
    use std::path::Path;

    use super::Arc;

    async fn db(path: &Path) -> switchy_database::rusqlite::RusqliteDatabase {
        let open = || {
            let connection = rusqlite::Connection::open(path).unwrap();
            connection
                .pragma_update(None, "foreign_keys", true)
                .unwrap();
            Arc::new(switchy_async::sync::Mutex::new(connection))
        };
        switchy_database::rusqlite::RusqliteDatabase::new(vec![open(), open()])
    }

    all_tests!(db);
    sqlite_tests!(db);

    #[tokio::test]
    async fn changes_end_at_the_first_poll() {
        use futures::FutureExt as _;

        let directory = tempfile::tempdir().unwrap();
        let db = db(&directory.path().join("test.db")).await;
        super::run(&db, super::PARENT_AND_CHILDREN).await;
        super::change(&db, "artists", "year", super::DataType::BigInt, None, None)
            .now_or_never()
            .unwrap()
            .unwrap();
    }
}

#[cfg(feature = "sqlite-sqlx")]
mod sqlx_backend {
    use std::{
        path::Path,
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    use super::{Arc, DataType, Database, DatabaseError};

    async fn db(path: &Path) -> switchy_database::sqlx::sqlite::SqliteSqlxDatabase {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(2)
            .acquire_timeout(Duration::from_secs(5))
            .connect_with(
                sqlx::sqlite::SqliteConnectOptions::new()
                    .filename(path)
                    .create_if_missing(true)
                    .foreign_keys(true)
                    .busy_timeout(Duration::from_millis(1)),
            )
            .await
            .unwrap();
        switchy_database::sqlx::sqlite::SqliteSqlxDatabase::new(Arc::new(
            switchy_async::sync::Mutex::new(pool),
        ))
    }

    all_tests!(db);
    sqlite_tests!(db);
    /// A change to `artists`, on which other tables depend.
    fn start_change(
        db: &dyn Database,
        data_type: DataType,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<(), DatabaseError>> + Send + '_>> {
        Box::pin(async move { super::change(db, "artists", "title", data_type, None, None).await })
    }

    /// Poll `future` up to `polls` times. Whether it ended.
    async fn poll_times(
        future: &mut (impl Future<Output = Result<(), DatabaseError>> + Unpin),
        polls: usize,
    ) -> bool {
        let mut left = polls;
        std::future::poll_fn(|cx| {
            if left == 0 {
                return std::task::Poll::Ready(false);
            }
            left -= 1;
            std::pin::Pin::new(&mut *future).poll(cx).map(|result| {
                result.unwrap();
                true
            })
        })
        .await
    }

    /// Whether a change is in the middle of its transaction: the other connection cannot write.
    async fn is_halfway(db: &dyn Database) -> bool {
        // Not `begin`, as the database has to keep the connection of the change
        let tx = db.begin_transaction().await.unwrap();
        let result = tx.exec_raw("DELETE FROM tracks WHERE id < 0").await;
        tx.rollback().await.unwrap();
        if let Err(e) = &result {
            let text = e.to_string();
            assert!(text.contains("locked") || text.contains("busy"), "{e}");
        }
        result.is_err()
    }

    /// A change whose future is dropped, after any number of polls, happened as a whole or not at
    /// all, and the connection is as before.
    #[tokio::test]
    async fn dropped_futures() {
        let directory = tempfile::tempdir().unwrap();
        let db = db(&directory.path().join("test.db")).await;
        super::run(&db, super::PARENT_AND_CHILDREN).await;
        // How often a change waits depends on how fast SQLite answers
        let (mut halfway, mut polls) = (0, 0);
        while halfway < 20 {
            // So that the change need not wait for one, which would keep others from the pool
            drop(db.get_connection().await.unwrap());
            let data_type = if polls % 2 == 0 {
                DataType::VarChar(9)
            } else {
                DataType::Text
            };
            let mut future = start_change(&db, data_type);
            let finished = poll_times(&mut future, polls).await;
            if !finished && is_halfway(&db).await {
                halfway += 1;
            }
            drop(future);
            super::assert_settled(&db).await;
            assert_eq!(
                super::rows(&db, "SELECT count(*) FROM albums").await,
                ["3"],
                "{polls}"
            );
            polls = if finished { 0 } else { polls + 1 };
        }
    }

    /// A database in memory is gone with its connection, so that has to get back to the pool also
    /// if the database no longer keeps it.
    #[tokio::test]
    async fn dropped_in_memory_without_a_kept_connection() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_secs(5))
            .connect("sqlite::memory:")
            .await
            .unwrap();
        let db = switchy_database::sqlx::sqlite::SqliteSqlxDatabase::new(Arc::new(
            switchy_async::sync::Mutex::new(pool),
        ));
        super::run(&db, super::PARENT_AND_CHILDREN).await;
        let mut polls = 0;
        for _ in 0..200 {
            drop(db.get_connection().await.unwrap());
            let mut future = start_change(&db, DataType::VarChar(9));
            let finished = poll_times(&mut future, polls).await;
            db.clear_connection_cache().await;
            drop(future);
            for (sql, expected) in [
                ("SELECT count(*) FROM albums", "3"),
                ("PRAGMA foreign_keys", "1"),
            ] {
                assert_eq!(super::rows(&db, sql).await, [expected], "{polls}");
            }
            polls = if finished { 0 } else { polls + 1 };
        }
    }

    /// The caller's runtime may be gone when a future is dropped.
    #[test]
    fn dropped_outside_of_a_runtime() {
        let directory = tempfile::tempdir().unwrap();
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let db = runtime.block_on(db(&directory.path().join("test.db")));
        runtime.block_on(super::run(&db, super::PARENT_AND_CHILDREN));
        let mut polls = 1;
        loop {
            runtime.block_on(db.get_connection()).unwrap();
            let mut future = start_change(&db, DataType::VarChar(9));
            let (finished, halfway) = runtime.block_on(async {
                let finished = poll_times(&mut future, polls).await;
                (finished, !finished && is_halfway(&db).await)
            });
            polls = if finished { 1 } else { polls + 1 };
            drop(future);
            runtime.block_on(async {
                // The one the change was on, as the database still keeps it
                let kept = db.get_connection().await.unwrap();
                let enforced: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                    .fetch_one(&mut **kept.lock().await)
                    .await
                    .unwrap();
                assert_eq!(enforced, 1);
                drop(kept);
                super::assert_settled(&db).await;
            });
            if halfway {
                break;
            }
        }
    }

    /// If foreign keys cannot be turned on again, nobody writes on that connection any more.
    #[tokio::test]
    async fn closes_a_connection_that_does_not_settle() {
        let directory = tempfile::tempdir().unwrap();
        let db = db(&directory.path().join("test.db")).await;
        super::run(&db, super::PARENT_AND_CHILDREN).await;
        let mut polls = 1;
        let broken = loop {
            // The one that the change will be on, with a switch to make it fail
            let connection = db.get_connection().await.unwrap();
            let interrupted = Arc::new(AtomicBool::new(false));
            let switch = interrupted.clone();
            connection
                .lock()
                .await
                .lock_handle()
                .await
                .unwrap()
                .set_progress_handler(1, move || !switch.load(Ordering::SeqCst));

            let mut future = start_change(&db, DataType::VarChar(9));
            let finished = poll_times(&mut future, polls).await;
            if !finished && is_halfway(&db).await {
                interrupted.store(true, Ordering::SeqCst);
                break connection;
            }
            polls = if finished { 1 } else { polls + 1 };
        };

        // One who has it already gets errors
        let insert = "INSERT INTO albums VALUES (13, 2)";
        sqlx::query(insert)
            .execute(&mut **broken.lock().await)
            .await
            .unwrap_err();
        let other = db.get_connection().await.unwrap();
        assert!(!Arc::ptr_eq(&broken, &other));
        drop((broken, other));
        super::assert_settled(&db).await;
        super::run(&db, &[insert]).await;
        assert_eq!(super::rows(&db, "SELECT count(*) FROM albums").await, ["4"]);
    }
}

#[cfg(feature = "turso")]
mod turso_backend {
    use std::path::Path;

    async fn db(path: &Path) -> switchy_database::turso::TursoDatabase {
        let db = switchy_database::turso::TursoDatabase::builder()
            .with_path(path.to_str().unwrap())
            .with_max_connections(2.try_into().unwrap())
            .with_busy_timeout(std::time::Duration::from_millis(1))
            .build()
            .await
            .unwrap();
        // Off unless asked for, on each connection
        let connections = [super::begin(&db).await, super::begin(&db).await];
        for tx in connections {
            super::run(&*tx, &["PRAGMA foreign_keys = ON"]).await;
            tx.commit().await.unwrap();
        }
        db
    }

    all_tests!(db);
}
