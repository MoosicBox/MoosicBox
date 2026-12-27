//! Changing a column's type, nullability or default in `SQLite` (rusqlite, sqlx and Turso).
//!
//! `SQLite` has no statement for it. The table is made again with the changed definition, by the
//! procedure of <https://www.sqlite.org/lang_altertable.html>, "Making Other Kinds Of Table
//! Schema Changes": foreign keys are off from before the transaction until after it, or dropping
//! the old table would delete the rows of tables that refer to it.
//!
//! The definition is changed in the text of the `CREATE TABLE` statement, token by token, so
//! everything that was not asked to change stays as it was written.

use std::{cmp::Reverse, collections::BTreeSet, ops::Range};

use async_trait::async_trait;

use crate::{
    DatabaseError, DatabaseValue,
    schema::DataType,
    sqlite_common::{
        quote_sqlite_identifier as quote, sqlite_literal, sqlite_text_literal, sqlite_type_name,
    },
};

/// What to change of a column.
pub struct ColumnChange<'a> {
    pub column: &'a str,
    pub data_type: &'a DataType,
    /// Whether the column may be null. `None` leaves it as it is.
    pub nullable: Option<bool>,
    /// `None` leaves the default as it is.
    pub default: Option<&'a DatabaseValue>,
}

/// One connection, which runs every statement of a change.
#[async_trait]
pub trait AlterConnection: Send {
    /// Whether the connection is in a transaction that the caller began.
    fn in_transaction(&self) -> Result<bool, DatabaseError>;

    /// Called with `true` before foreign keys are turned off, and with `false` once they are on
    /// again. Whoever owns the connection must [`settle`] it before handing it on in between, as
    /// when this change's future is dropped.
    fn set_foreign_keys_suspended(&mut self, suspended: bool);

    async fn execute(&mut self, sql: &str) -> Result<(), DatabaseError>;

    async fn query(&mut self, sql: &str) -> Result<Vec<Vec<DatabaseValue>>, DatabaseError>;
}

/// Change a column of `table`, keeping its rows and everything that belongs to it.
///
/// It is changed as a whole or not at all, also within a transaction of the caller.
///
/// # Errors
///
/// * If there is no such table or column, or the table is virtual
/// * If another table (or the table itself) refers to this one, foreign keys are enforced and the
///   connection is in a transaction. Foreign keys cannot be turned off there, and without that
///   the rows that refer to this table would be deleted or refused.
/// * If the connection has a temporary table or view with the name of this table, or of one whose
///   index or trigger would have to be made again
/// * If rows do not fit the changed definition, have a value or an empty key that it would change
///   into another, or break a foreign key with it
/// * If a statement fails
pub async fn change_column<C: AlterConnection>(
    connection: &mut C,
    table: &str,
    change: &ColumnChange<'_>,
) -> Result<(), DatabaseError> {
    let enforced = foreign_keys_enforced(connection).await?;

    if connection.in_transaction()? {
        if enforced
            && foreign_keys(connection, table)
                .await?
                .iter()
                .any(|key| key.parent.eq_ignore_ascii_case(table))
        {
            return Err(DatabaseError::UnsupportedOperation(format!(
                "Changing column '{}' of '{table}' in a transaction: other rows refer to the \
                 table, and SQLite cannot turn foreign keys off in a transaction. Change it \
                 outside of one, or turn foreign keys off before it begins",
                change.column
            )));
        }
        return atomically(
            connection,
            table,
            change,
            false,
            [
                "SAVEPOINT switchy_change_column",
                "RELEASE switchy_change_column",
                "ROLLBACK TO switchy_change_column",
            ],
        )
        .await;
    }

    if enforced {
        connection.set_foreign_keys_suspended(true);
        connection.execute("PRAGMA foreign_keys=OFF").await?;
    }
    // Immediate, as it reads before it writes: another writer in between would fail it.
    let result = atomically(
        connection,
        table,
        change,
        enforced,
        ["BEGIN IMMEDIATE", "COMMIT", "ROLLBACK"],
    )
    .await;
    if enforced {
        // If this fails, they stay suspended for the connection's owner to deal with.
        return result.and(restore_foreign_keys(connection).await);
    }
    result
}

/// Undo what a change left behind that was dropped halfway: its transaction, and foreign keys
/// that are off.
///
/// # Errors
///
/// * If foreign keys are still off. The connection must not be used again then.
#[cfg(any(feature = "sqlite-sqlx", feature = "turso"))]
pub async fn settle<C: AlterConnection>(connection: &mut C) -> Result<(), DatabaseError> {
    if let Err(e) = connection.execute("ROLLBACK").await {
        log::debug!("Nothing to roll back of a dropped change: {e}");
    }
    restore_foreign_keys(connection).await
}

async fn restore_foreign_keys<C: AlterConnection>(connection: &mut C) -> Result<(), DatabaseError> {
    connection.execute("PRAGMA foreign_keys=ON").await?;
    // In a transaction that would not end, `SQLite` ignores it.
    if !foreign_keys_enforced(connection).await? {
        return Err(DatabaseError::UnexpectedResult);
    }
    connection.set_foreign_keys_suspended(false);
    Ok(())
}

async fn foreign_keys_enforced<C: AlterConnection>(
    connection: &mut C,
) -> Result<bool, DatabaseError> {
    Ok(connection
        .query("PRAGMA foreign_keys")
        .await?
        .first()
        .is_some_and(|row| integer(row, 0) == 1))
}

/// Make the table again between `begin` and `commit`, or `rollback`.
async fn atomically<C: AlterConnection>(
    connection: &mut C,
    table: &str,
    change: &ColumnChange<'_>,
    check_foreign_keys: bool,
    [begin, commit, rollback]: [&str; 3],
) -> Result<(), DatabaseError> {
    connection.execute(begin).await?;
    let mut result = rebuild(connection, table, change).await;
    if result.is_ok() && check_foreign_keys {
        result = verify_foreign_keys(connection, table).await;
    }
    if result.is_ok() {
        result = connection.execute(commit).await;
    }
    if result.is_err() {
        // The first error is the one to report. Some errors have already rolled back.
        if let Err(e) = connection.execute(rollback).await {
            log::debug!("Rolling back the change of '{table}' failed: {e}");
        } else if rollback.starts_with("ROLLBACK TO") {
            // The savepoint is still there, and has to go too.
            connection.execute(commit).await?;
        }
    }
    result
}

/// An entry of the schema.
struct SchemaObject {
    temporary: bool,
    kind: String,
    name: String,
    table: String,
    sql: String,
}

impl SchemaObject {
    fn drop_sql(&self) -> String {
        format!(
            "DROP {} {}.{}",
            self.kind,
            if self.temporary { "temp" } else { "main" },
            quote(&self.name)
        )
    }

    /// The statement that makes it again. `SQLite` keeps no `TEMP` in it.
    fn create_sql(&self) -> String {
        if self.temporary && self.sql.starts_with("CREATE ") {
            self.sql.replacen("CREATE ", "CREATE TEMP ", 1)
        } else {
            self.sql.clone()
        }
    }
}

/// Everything in the schema but automatic indexes, in the order it was made.
async fn schema_objects<C: AlterConnection>(
    connection: &mut C,
) -> Result<Vec<SchemaObject>, DatabaseError> {
    let mut objects = vec![];
    for (temporary, catalog) in [(false, "sqlite_master"), (true, "sqlite_temp_master")] {
        let rows = connection
            .query(&format!(
                "SELECT type, name, tbl_name, sql FROM {catalog} WHERE sql IS NOT NULL ORDER BY rowid"
            ))
            .await?;
        objects.extend(rows.iter().map(|row| SchemaObject {
            temporary,
            kind: text(row, 0),
            name: text(row, 1),
            table: text(row, 2),
            sql: text(row, 3),
        }));
    }
    Ok(objects)
}

async fn rebuild<C: AlterConnection>(
    connection: &mut C,
    table: &str,
    change: &ColumnChange<'_>,
) -> Result<(), DatabaseError> {
    let objects = schema_objects(connection).await?;
    let original = objects
        .iter()
        .find(|x| !x.temporary && x.kind == "table" && x.name.eq_ignore_ascii_case(table))
        .ok_or_else(|| DatabaseError::InvalidSchema(format!("There is no table '{table}'")))?;
    let table = original.name.as_str();
    // One of these is free, as there is one more than there are names taken.
    let new_table = (0..=objects.len())
        .map(|i| format!("switchy_new_{i}_{table}"))
        .find(|name| !objects.iter().any(|x| x.name.eq_ignore_ascii_case(name)))
        .unwrap_or_default();
    let definition = change_definition(&original.sql, table, &new_table, change)?;
    let dependents = dependents(&objects, table)?;
    refuse_hidden_tables(&objects, table, &dependents)?;

    connection.execute(&definition.sql).await?;
    copy_rows(connection, table, &new_table, change, &definition).await?;
    if definition.autoincrement {
        // Ids of deleted rows must not be given out again.
        let new_name = sqlite_text_literal(&new_table);
        connection
            .execute(&format!(
                "DELETE FROM main.sqlite_sequence WHERE name = {new_name}"
            ))
            .await?;
        connection
            .execute(&format!(
                "INSERT INTO main.sqlite_sequence (name, seq) \
                 SELECT {new_name}, seq FROM main.sqlite_sequence WHERE name = {}",
                sqlite_text_literal(table)
            ))
            .await?;
    }

    // The table takes its indexes and triggers with it. `SQLite` also refuses to rename a table
    // while a view or trigger names one that is gone, so those that do go as well.
    for object in dependents.iter().rev().filter(|x| x.kind != "index") {
        connection.execute(&object.drop_sql()).await?;
    }
    connection
        .execute(&format!("DROP TABLE main.{}", quote(table)))
        .await?;
    connection
        .execute(&format!(
            "ALTER TABLE main.{} RENAME TO {}",
            quote(&new_table),
            quote(table)
        ))
        .await?;
    for object in dependents {
        connection.execute(&object.create_sql()).await?;
    }
    Ok(())
}

/// Fail if a temporary table or view hides `table`, or a table that one of `dependents` belongs
/// to. The statements that make indexes and triggers again name no schema, so those would end up
/// on the temporary one.
fn refuse_hidden_tables(
    objects: &[SchemaObject],
    table: &str,
    dependents: &[&SchemaObject],
) -> Result<(), DatabaseError> {
    let exists = |name: &str, temporary: bool| {
        objects.iter().any(|x| {
            x.temporary == temporary
                && matches!(x.kind.as_str(), "table" | "view")
                && x.name.eq_ignore_ascii_case(name)
        })
    };
    let hidden = std::iter::once(table)
        .chain(
            dependents
                .iter()
                .filter(|x| x.kind != "view")
                .map(|x| x.table.as_str()),
        )
        .find(|name| exists(name, true) && exists(name, false));
    hidden.map_or(Ok(()), |name| {
        Err(DatabaseError::UnsupportedOperation(format!(
            "Changing a column of '{table}' while a temporary table or view hides '{name}'"
        )))
    })
}

/// What `SQLite` prefers to store in a column, by the type it is declared with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Affinity {
    Integer,
    Real,
    Numeric,
    Text,
    Blob,
}

impl Affinity {
    /// The rules of <https://www.sqlite.org/datatype3.html#determination_of_column_affinity>.
    fn of(data_type: &str, strict: bool) -> Self {
        let data_type = data_type.to_ascii_uppercase();
        let has = |words: &[&str]| words.iter().any(|word| data_type.contains(word));
        if has(&["INT"]) {
            Self::Integer
        } else if has(&["CHAR", "CLOB", "TEXT"]) {
            Self::Text
        } else if data_type.is_empty() || has(&["BLOB"]) || (strict && data_type == "ANY") {
            Self::Blob
        } else if has(&["REAL", "FLOA", "DOUB"]) {
            Self::Real
        } else {
            Self::Numeric
        }
    }
}

/// Copy the rows of `table` to `new_table`.
///
/// # Errors
///
/// * If a row does not fit
/// * If a value of the changed column is not the same one in its new type, as `'abc'` for a number
/// * If a row without a key would get one
async fn copy_rows<C: AlterConnection>(
    connection: &mut C,
    table: &str,
    new_table: &str,
    change: &ColumnChange<'_>,
    definition: &Definition,
) -> Result<(), DatabaseError> {
    let columns = connection
        .query(&format!("PRAGMA main.table_xinfo({})", quote(table)))
        .await?;
    let is_changed = |column: &[DatabaseValue]| text(column, 1).eq_ignore_ascii_case(change.column);
    // Generated columns are computed again.
    let is_generated = |column: &[DatabaseValue]| integer(column, 6) != 0;
    let rowid = ["rowid", "_rowid_", "oid"].into_iter().find(|rowid| {
        !definition.without_rowid
            && !columns
                .iter()
                .any(|x| text(x, 1).eq_ignore_ascii_case(rowid))
    });
    let changed = columns
        .iter()
        .find(|x| is_changed(x) && !is_generated(x))
        .map(Vec::as_slice);
    let conversion = changed.and_then(|x| definition.conversion(&text(x, 2), change.data_type));

    let mut targets = vec![];
    let mut sources = vec![];
    // Rows without an integer key are known by their rowid alone, as in full-text indexes. It
    // comes first, as a key of the table's own wins over it.
    if let Some(rowid) = rowid {
        targets.push(rowid.to_string());
        sources.push(rowid.to_string());
    }
    for column in columns.iter().filter(|x| !is_generated(x)) {
        let quoted = quote(&text(column, 1));
        // The column itself turns text into numbers, and leaves what is none. Between text and
        // blobs it leaves everything.
        sources.push(match conversion {
            Some(Affinity::Text) if is_changed(column) => format!("CAST({quoted} AS TEXT)"),
            Some(Affinity::Blob) if is_changed(column) => format!("CAST({quoted} AS BLOB)"),
            _ => quoted.clone(),
        });
        targets.push(quoted);
    }
    let (old, new) = (quote(table), quote(new_table));
    // ABORT wins over the table's own ON CONFLICT clauses, which could leave rows out.
    connection
        .execute(&format!(
            "INSERT OR ABORT INTO main.{new} ({}) SELECT {} FROM main.{old}",
            targets.join(", "),
            sources.join(", "),
        ))
        .await?;

    let Some(changed) = changed else {
        return Ok(());
    };
    if integer(changed, 5) > 0 {
        let column = quote(&text(changed, 1));
        // As INTEGER PRIMARY KEY, a key that is null becomes a number.
        let numbered = connection
            .query(&format!(
                "SELECT 1 WHERE EXISTS (SELECT 1 FROM main.{old} WHERE {column} IS NULL) \
                 AND NOT EXISTS (SELECT 1 FROM main.{new} WHERE {column} IS NULL)"
            ))
            .await?;
        if !numbered.is_empty() {
            return Err(DatabaseError::QueryFailed(format!(
                "Rows of '{table}' have no '{}', and would get one as {}",
                change.column, definition.data_type
            )));
        }
    }
    let Some(conversion) = conversion else {
        return Ok(());
    };

    let lost = connection
        .query(&unconverted_sql(
            table, new_table, &columns, changed, rowid, conversion,
        ))
        .await?;
    if !lost.is_empty() {
        return Err(DatabaseError::QueryFailed(format!(
            "Column '{}' of '{table}' has values that do not convert to {}",
            change.column, definition.data_type
        )));
    }
    Ok(())
}

/// A query for whether a value of the column `changed` is not the same one in `new_table`.
fn unconverted_sql(
    table: &str,
    new_table: &str,
    columns: &[Vec<DatabaseValue>],
    changed: &[DatabaseValue],
    rowid: Option<&str>,
    conversion: Affinity,
) -> String {
    let column = quote(&text(changed, 1));
    // The row is found by its rowid, or by the other columns of the key if this one is part of
    // it. Where neither tells rows apart, the value has to be in some row, which is as good, as
    // the same values are converted alike.
    let mut same = vec![];
    if let Some(rowid) = rowid.filter(|_| integer(changed, 5) == 0) {
        same.push(format!("n.{rowid} = o.{rowid}"));
    } else {
        same.extend(
            columns
                .iter()
                .filter(|x| integer(x, 5) > 0 && integer(x, 0) != integer(changed, 0))
                .map(|x| quote(&text(x, 1)))
                .map(|key| format!("n.{key} IS o.{key}")),
        );
    }
    same.push(match conversion {
        Affinity::Integer | Affinity::Numeric => {
            format!("typeof(n.{column}) = 'integer' AND n.{column} = o.{column}")
        }
        Affinity::Real => format!("typeof(n.{column}) = 'real' AND n.{column} = o.{column}"),
        // Numbers have to be the same when read back.
        Affinity::Text | Affinity::Blob => format!(
            "n.{column} = CAST(o.{column} AS {}) AND (typeof(o.{column}) IN ('text', 'blob') \
             OR CAST(CAST(n.{column} AS TEXT) AS NUMERIC) = o.{column})",
            if conversion == Affinity::Text {
                "TEXT"
            } else {
                "BLOB"
            }
        ),
    });
    format!(
        "SELECT 1 FROM main.{} o WHERE o.{column} IS NOT NULL AND NOT EXISTS \
         (SELECT 1 FROM main.{} n WHERE {}) LIMIT 1",
        quote(table),
        quote(new_table),
        same.join(" AND ")
    )
}

/// The indexes, views and triggers to make again with `table`, in an order they can be made in:
/// its own indexes and triggers, and the views and triggers that name it or such a view.
fn dependents<'a>(
    objects: &'a [SchemaObject],
    table: &str,
) -> Result<Vec<&'a SchemaObject>, DatabaseError> {
    let mut names = BTreeSet::from([table.to_ascii_lowercase()]);
    loop {
        let before = names.len();
        for view in objects.iter().filter(|x| x.kind == "view") {
            if mentions(&view.sql, &names)? {
                names.insert(view.name.to_ascii_lowercase());
            }
        }
        if names.len() == before {
            break;
        }
    }

    let mut dependents = vec![];
    for kind in ["index", "view", "trigger"] {
        for object in objects.iter().filter(|x| x.kind == kind) {
            let depends = match kind {
                "index" => !object.temporary && object.table.eq_ignore_ascii_case(table),
                "view" => names.contains(&object.name.to_ascii_lowercase()),
                _ => mentions(&object.sql, &names)?,
            };
            if depends {
                dependents.push(object);
            }
        }
    }
    Ok(dependents)
}

/// Whether `sql` has one of `names` (in lower case) in it, whatever it means there.
fn mentions(sql: &str, names: &BTreeSet<String>) -> Result<bool, DatabaseError> {
    Ok(tokenize(sql)?.iter().any(|token| {
        token
            .name()
            .is_some_and(|name| names.contains(&name.to_ascii_lowercase()))
    }))
}

/// A foreign key, with the columns it is made of.
struct ForeignKey {
    child: String,
    id: i64,
    parent: String,
    /// Columns of the child and the parent. Without the latter it refers to the primary key.
    columns: Vec<(String, Option<String>)>,
}

/// The foreign keys from and to `table`.
async fn foreign_keys<C: AlterConnection>(
    connection: &mut C,
    table: &str,
) -> Result<Vec<ForeignKey>, DatabaseError> {
    let tables = connection
        .query("SELECT name FROM sqlite_master WHERE type = 'table'")
        .await?;
    let mut keys: Vec<ForeignKey> = vec![];
    // Not `pragma_foreign_key_list(name)`: Turso fails on names with quotes in them there.
    for child in tables.iter().map(|row| text(row, 0)) {
        let rows = connection
            .query(&format!("PRAGMA main.foreign_key_list({})", quote(&child)))
            .await?;
        for row in &rows {
            let (id, parent) = (integer(row, 0), text(row, 2));
            if !child.eq_ignore_ascii_case(table) && !parent.eq_ignore_ascii_case(table) {
                continue;
            }
            let columns = (text(row, 3), Some(text(row, 4)).filter(|x| !x.is_empty()));
            match keys.last_mut() {
                Some(key) if key.child == child && key.id == id => key.columns.push(columns),
                _ => keys.push(ForeignKey {
                    child: child.clone(),
                    id,
                    parent,
                    columns: vec![columns],
                }),
            }
        }
    }
    Ok(keys)
}

/// Fail if a row refers to one that is not there, through a foreign key from or to `table`.
///
/// This asks what `PRAGMA foreign_key_check` does, which Turso accepts but does not do.
async fn verify_foreign_keys<C: AlterConnection>(
    connection: &mut C,
    table: &str,
) -> Result<(), DatabaseError> {
    for key in foreign_keys(connection, table).await? {
        let mut primary_key = connection
            .query(&format!("PRAGMA main.table_xinfo({})", quote(&key.parent)))
            .await?;
        if primary_key.is_empty() {
            // It refers to a table that was never there.
            continue;
        }
        primary_key.retain(|column| integer(column, 5) > 0);
        primary_key.sort_by_key(|column| integer(column, 5));

        let mut set = vec![];
        let mut equal = vec![];
        for (i, (child, parent)) in key.columns.iter().enumerate() {
            let parent = parent
                .clone()
                .or_else(|| primary_key.get(i).map(|column| text(column, 1)))
                .unwrap_or_default();
            set.push(format!("c.{} IS NOT NULL", quote(child)));
            // The parent's type and collation decide, so the child's column gives up its own.
            equal.push(format!("p.{} = +c.{}", quote(&parent), quote(child)));
        }
        let broken = connection
            .query(&format!(
                "SELECT 1 FROM main.{} c WHERE {} AND NOT EXISTS \
                 (SELECT 1 FROM main.{} p WHERE {}) LIMIT 1",
                quote(&key.child),
                set.join(" AND "),
                quote(&key.parent),
                equal.join(" AND ")
            ))
            .await?;
        if !broken.is_empty() {
            return Err(DatabaseError::ForeignKeyViolation(format!(
                "With the changed column, rows of '{}' refer to rows that are not in '{}'",
                key.child, key.parent
            )));
        }
    }
    Ok(())
}

fn text(row: &[DatabaseValue], index: usize) -> String {
    match row.get(index) {
        Some(DatabaseValue::String(text)) => text.clone(),
        _ => String::new(),
    }
}

fn integer(row: &[DatabaseValue], index: usize) -> i64 {
    match row.get(index) {
        Some(DatabaseValue::Int64(value)) => *value,
        _ => 0,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TokenKind {
    /// A keyword or an unquoted name.
    Word,
    /// A quoted name, or a string, which `SQLite` also takes for a name.
    Quoted,
    /// A number, a blob or one character of anything else.
    Other,
}

/// A token of `sql`, by its bytes there.
#[derive(Debug, Clone)]
struct Token<'a> {
    kind: TokenKind,
    text: &'a str,
    range: Range<usize>,
}

impl Token<'_> {
    fn is(&self, word: &str) -> bool {
        self.kind != TokenKind::Quoted && self.text.eq_ignore_ascii_case(word)
    }

    /// What it names, if it can be a name.
    fn name(&self) -> Option<String> {
        match self.kind {
            TokenKind::Word => Some(self.text.to_string()),
            TokenKind::Quoted => {
                let inner = &self.text[1..self.text.len() - 1];
                let end = &self.text[self.text.len() - 1..];
                Some(if end == "]" {
                    inner.to_string()
                } else {
                    inner.replace(&end.repeat(2), end)
                })
            }
            TokenKind::Other => None,
        }
    }

    fn names(&self, name: &str) -> bool {
        self.name().is_some_and(|x| x.eq_ignore_ascii_case(name))
    }
}

/// Split `sql` as `SQLite` does, without spaces and comments.
fn tokenize(sql: &str) -> Result<Vec<Token<'_>>, DatabaseError> {
    let bytes = sql.as_bytes();
    let is_word = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'$' | 0x80..);
    let unfinished =
        || DatabaseError::InvalidSchema(format!("Unfinished quote or comment in: {sql}"));
    // Where the quote that begins at `start` ends. Two of its kind stand for one.
    let quote_end = |start: usize| {
        let close = if bytes[start] == b'[' {
            b']'
        } else {
            bytes[start]
        };
        let mut at = start + 1;
        loop {
            at += bytes[at..].iter().position(|x| *x == close)? + 1;
            if close == b']' || bytes.get(at) != Some(&close) {
                return Some(at);
            }
            at += 1;
        }
    };

    let mut tokens = vec![];
    let mut start = 0;
    while let Some(&byte) = bytes.get(start) {
        let rest = &bytes[start..];
        if byte.is_ascii_whitespace() {
            start += 1;
            continue;
        }
        if rest.starts_with(b"--") {
            start += rest.iter().position(|x| *x == b'\n').unwrap_or(rest.len());
            continue;
        }
        if rest.starts_with(b"/*") {
            // `SQLite` lets the end of the text end a comment.
            start += sql[start + 2..].find("*/").map_or(rest.len(), |x| x + 4);
            continue;
        }
        let (kind, end) = match byte {
            b'\'' | b'"' | b'`' | b'[' => {
                (TokenKind::Quoted, quote_end(start).ok_or_else(unfinished)?)
            }
            b'x' | b'X' if rest.get(1) == Some(&b'\'') => (
                TokenKind::Other,
                quote_end(start + 1).ok_or_else(unfinished)?,
            ),
            b'0'..=b'9' | b'.' if byte != b'.' || rest.get(1).is_some_and(u8::is_ascii_digit) => {
                let hex = rest.len() > 1 && rest[1].eq_ignore_ascii_case(&b'x');
                let mut end = start + 1;
                while bytes.get(end).is_some_and(|x| {
                    is_word(x)
                        || *x == b'.'
                        || (matches!(x, b'+' | b'-')
                            && !hex
                            && bytes[end - 1].eq_ignore_ascii_case(&b'e'))
                }) {
                    end += 1;
                }
                (TokenKind::Other, end)
            }
            _ if is_word(&byte) => {
                let length = rest.iter().take_while(|x| is_word(x)).count();
                (TokenKind::Word, start + length)
            }
            _ => (TokenKind::Other, start + 1),
        };
        tokens.push(Token {
            kind,
            text: &sql[start..end],
            range: start..end,
        });
        start = end;
    }
    Ok(tokens)
}

/// A changed `CREATE TABLE` statement, and what else there is to know of the table.
#[derive(Debug)]
struct Definition {
    sql: String,
    /// The changed column's new type.
    data_type: String,
    autoincrement: bool,
    strict: bool,
    without_rowid: bool,
}

impl Definition {
    /// What to convert the values of the changed column to, which was declared as `old_type`.
    ///
    /// `None` if they are stored alike, or the type is [`DataType::Custom`], which may stand for
    /// anything. The values are copied as they are then.
    fn conversion(&self, old_type: &str, data_type: &DataType) -> Option<Affinity> {
        let old = Affinity::of(old_type, self.strict);
        let new = Affinity::of(&self.data_type, self.strict);
        let alike = old == new || (old, new) == (Affinity::Numeric, Affinity::Integer);
        (!alike && !matches!(data_type, DataType::Custom(_))).then_some(new)
    }
}

/// Change a column in the statement that made `table`, and make it create `new_table`.
fn change_definition(
    sql: &str,
    table: &str,
    new_table: &str,
    change: &ColumnChange<'_>,
) -> Result<Definition, DatabaseError> {
    let unreadable = || {
        DatabaseError::InvalidSchema(format!("Cannot change the definition of '{table}': {sql}"))
    };

    let tokens = tokenize(sql)?;
    let is = |i: usize, word: &str| tokens.get(i).is_some_and(|x| x.is(word));

    // CREATE [TEMP] TABLE [IF NOT EXISTS] [schema.]name
    let mut at = 1;
    if is(at, "TEMP") || is(at, "TEMPORARY") {
        at += 1;
    }
    if is(at, "VIRTUAL") {
        return Err(DatabaseError::UnsupportedOperation(format!(
            "Changing a column of the virtual table '{table}'"
        )));
    }
    if !is(0, "CREATE") || !is(at, "TABLE") {
        return Err(unreadable());
    }
    at += 1;
    if is(at, "IF") {
        at += 3;
    }
    let name = tokens.get(at).ok_or_else(unreadable)?.range.start;
    if is(at + 1, ".") {
        at += 2;
    }
    let name = name..tokens.get(at).ok_or_else(unreadable)?.range.end;
    let open = at + 1;
    if !is(open, "(") {
        return Err(unreadable());
    }
    let close = group_end(&tokens, open) - 1;
    if !is(close, ")") {
        return Err(unreadable());
    }
    let body = &tokens[open + 1..close];
    let options = &tokens[close + 1..];
    let strict = options.iter().any(|x| x.is("STRICT"));

    let column = columns(body)
        .into_iter()
        .find(|column| column[0].names(change.column))
        .ok_or_else(|| {
            DatabaseError::InvalidSchema(format!(
                "There is no column '{}' in '{table}'",
                change.column
            ))
        })?;

    let data_type = match change.data_type {
        // A strict table knows no lengths.
        DataType::VarChar(_) | DataType::Char(_) if strict => "TEXT".to_string(),
        data_type => sqlite_type_name(data_type),
    };
    let type_length = type_length(column);

    let mut edits = vec![(name, quote(new_table))];
    change_column_definition(column, type_length, &data_type, change, &mut edits);
    remove_qualifiers(body, table, &mut edits);

    Ok(Definition {
        sql: apply(sql, edits),
        data_type,
        autoincrement: body.iter().any(|x| x.is("AUTOINCREMENT")),
        strict,
        without_rowid: options.iter().any(|x| x.is("WITHOUT")),
    })
}

/// The index after the group in parentheses that begins at `open`.
fn group_end(tokens: &[Token<'_>], open: usize) -> usize {
    let mut depth = 0_usize;
    for (i, token) in tokens.iter().enumerate().skip(open) {
        if token.is("(") {
            depth += 1;
        } else if token.is(")") {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
    }
    tokens.len()
}

/// The definitions of the columns in the parentheses of a `CREATE TABLE` statement.
fn columns<'a, 'b>(body: &'a [Token<'b>]) -> Vec<&'a [Token<'b>]> {
    let mut parts = vec![];
    let mut start = 0;
    let mut at = 0;
    while at < body.len() {
        if body[at].is("(") {
            at = group_end(body, at);
        } else {
            if body[at].is(",") {
                parts.push(&body[start..at]);
                start = at + 1;
            }
            at += 1;
        }
    }
    parts.push(&body[start..]);
    parts
        .into_iter()
        .take_while(|part| {
            // None of these can be a column's name without quotes.
            part.first().is_some_and(|x| {
                !["CONSTRAINT", "PRIMARY", "UNIQUE", "CHECK", "FOREIGN"]
                    .iter()
                    .any(|word| x.is(word))
            })
        })
        .collect()
}

/// How many tokens after its name are the type of a column.
fn type_length(column: &[Token<'_>]) -> usize {
    let mut at = 1;
    while let Some(token) = column.get(at) {
        let constraint = [
            "CONSTRAINT",
            "PRIMARY",
            "NOT",
            "NULL",
            "UNIQUE",
            "CHECK",
            "DEFAULT",
            "COLLATE",
            "REFERENCES",
            "AS",
        ]
        .iter()
        .any(|word| token.is(word))
            || (token.is("GENERATED") && column.get(at + 1).is_some_and(|x| x.is("ALWAYS")));
        if constraint || token.name().is_none() {
            break;
        }
        at += 1;
    }
    if at > 1 && column.get(at).is_some_and(|x| x.is("(")) {
        at = group_end(column, at);
    }
    at - 1
}

/// Add the edits that `change` makes to the definition of a column.
fn change_column_definition(
    column: &[Token<'_>],
    type_length: usize,
    data_type: &str,
    change: &ColumnChange<'_>,
    edits: &mut Vec<(Range<usize>, String)>,
) {
    let is = |i: usize, word: &str| column.get(i).is_some_and(|x| x.is(word));
    let default = change.default.map(sqlite_literal);
    let mut has_not_null = false;
    let mut has_default = false;

    let mut at = type_length + 1;
    // Where the name of the constraint at `at` begins, if it has one.
    let mut named = None;
    while at < column.len() {
        let start = named.take().unwrap_or(at);
        let not_null = is(at, "NOT") && is(at + 1, "NULL");
        if is(at, "CONSTRAINT") {
            named = Some(at);
            at += 2;
        } else if not_null || is(at, "NULL") {
            at += if not_null { 2 } else { 1 };
            if is(at, "ON") && is(at + 1, "CONFLICT") {
                at += 3;
            }
            has_not_null |= not_null;
            // Either says the opposite of what is asked for.
            if change.nullable == Some(not_null) {
                edits.push((
                    column[start].range.start..column[at.min(column.len()) - 1].range.end,
                    String::new(),
                ));
            }
        } else if is(at, "DEFAULT") {
            let value = at + 1;
            at = if is(value, "(") {
                group_end(column, value)
            } else if is(value, "+") || is(value, "-") {
                value + 2
            } else {
                value + 1
            }
            .min(column.len());
            has_default = true;
            if let Some(default) = &default {
                edits.push((
                    column[value.min(at - 1)].range.start..column[at - 1].range.end,
                    default.clone(),
                ));
            }
        } else if is(at, "(") {
            at = group_end(column, at);
        } else if ["COLLATE", "REFERENCES", "SET", "MATCH"]
            .iter()
            .any(|word| is(at, word))
        {
            // What follows is a name, or as in ON DELETE SET NULL no constraint of its own.
            at += 2;
        } else {
            at += 1;
        }
    }

    let mut new = data_type.to_string();
    if change.nullable == Some(false) && !has_not_null {
        new.push_str(" NOT NULL");
    }
    if let Some(default) = default
        && !has_default
    {
        new.push_str(" DEFAULT ");
        new.push_str(&default);
    }
    let name = column[0].range.end;
    edits.push(if type_length == 0 {
        (name..name, format!(" {new}"))
    } else {
        (column[1].range.start..column[type_length].range.end, new)
    });
}

/// Add the edits that turn `table.column` into `column`, as in `CHECK (albums.year > 0)`. The
/// table has another name while it is made, and expressions in it can name no other table.
fn remove_qualifiers(body: &[Token<'_>], table: &str, edits: &mut Vec<(Range<usize>, String)>) {
    for (i, tokens) in body.windows(3).enumerate() {
        let after_dot = i > 0 && body[i - 1].is(".");
        if tokens[0].names(table) && tokens[1].is(".") && tokens[2].name().is_some() && !after_dot {
            edits.push((tokens[0].range.start..tokens[2].range.start, String::new()));
        }
    }
}

/// Replace each range of `sql`, except those within one that is replaced already.
fn apply(sql: &str, mut edits: Vec<(Range<usize>, String)>) -> String {
    // What is only added comes before what is replaced in the same place.
    edits.sort_by_key(|(range, _)| (range.start, !range.is_empty(), Reverse(range.end)));
    let mut result = String::with_capacity(sql.len());
    let mut at = 0;
    for (range, text) in edits {
        if range.start < at {
            continue;
        }
        push_apart(&mut result, &sql[at..range.start]);
        push_apart(&mut result, &text);
        at = range.end;
    }
    push_apart(&mut result, &sql[at..]);
    result
}

/// Append `text`, with a space where it would otherwise continue the word before it.
fn push_apart(result: &mut String, text: &str) {
    let is_word = |x: char| x.is_alphanumeric() || x == '_';
    if result.ends_with(is_word) && text.starts_with(is_word) {
        result.push(' ');
    }
    result.push_str(text);
}
