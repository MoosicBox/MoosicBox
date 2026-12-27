//! Shared helpers for `SQLite`-family backends (rusqlite, sqlx-sqlite, Turso, libSQL).
//!
//! Everything here is backend-agnostic: SQL text for catalog queries and pure
//! functions mapping catalog values to the [`crate::schema`] introspection
//! types.

#![allow(dead_code)]

#[cfg(feature = "schema")]
use crate::schema::{DataType, DatabaseInfo, RelationKind, SchemaInfo};

/// Name of the default `SQLite` schema.
pub const SQLITE_DEFAULT_SCHEMA: &str = "main";

/// Name of the `SQLite` temporary schema.
pub const SQLITE_TEMP_SCHEMA: &str = "temp";

/// Lists attached databases: columns `seq`, `name`, `file`.
pub const SQLITE_LIST_SCHEMAS_SQL: &str = "PRAGMA database_list";

/// Quote an identifier for use in `SQLite` SQL (`"name"`, with embedded quotes doubled).
#[must_use]
pub fn quote_sqlite_identifier(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}

/// The catalog table for a schema (`sqlite_temp_schema` for `temp`).
#[must_use]
pub fn sqlite_catalog_table(schema: &str) -> String {
    if schema.eq_ignore_ascii_case(SQLITE_TEMP_SCHEMA) {
        // The temp catalog is only addressable by its own name
        "sqlite_temp_master".to_string()
    } else {
        format!("{}.sqlite_master", quote_sqlite_identifier(schema))
    }
}

/// SQL listing tables and views in `schema`: columns `name`, `type`.
///
/// Internal `sqlite_%` objects are excluded.
#[must_use]
pub fn sqlite_list_relations_sql(schema: &str) -> String {
    format!(
        "SELECT name, type FROM {} \
         WHERE type IN ('table', 'view') AND name NOT LIKE 'sqlite_%' \
         ORDER BY name",
        sqlite_catalog_table(schema)
    )
}

/// SQL counting `sqlite_stat1` tables in `schema` (column `stat1_count`; 1
/// once `ANALYZE` has run).
#[must_use]
pub fn sqlite_has_stat1_sql(schema: &str) -> String {
    format!(
        "SELECT count(*) AS stat1_count FROM {} WHERE type = 'table' AND name = 'sqlite_stat1'",
        sqlite_catalog_table(schema)
    )
}

/// SQL listing the tables of `schema` with the row count `ANALYZE` recorded:
/// columns `name`, `row_count` (NULL without a `sqlite_stat1` row). Every
/// `sqlite_stat1` row of a table starts with its row count; `ANALYZE` skips
/// tables that are empty.
#[must_use]
pub fn sqlite_relation_statistics_sql(schema: &str, has_stat1: bool) -> String {
    let rows = if has_stat1 {
        format!(
            "(SELECT max(CAST(s.stat AS INTEGER)) FROM {}.sqlite_stat1 s WHERE s.tbl = m.name)",
            quote_sqlite_identifier(schema)
        )
    } else {
        "NULL".to_string()
    };
    format!(
        "SELECT m.name, {rows} AS row_count FROM {} m \
         WHERE m.type = 'table' AND m.name NOT LIKE 'sqlite_%' ORDER BY m.name",
        sqlite_catalog_table(schema)
    )
}

/// A table's statistics from a [`sqlite_relation_statistics_sql`] row.
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_relation_statistics(
    schema: &str,
    name: String,
    rows: Option<i64>,
    has_stat1: bool,
) -> crate::schema::RelationStatistics {
    crate::schema::RelationStatistics {
        schema: Some(schema.to_string()),
        name,
        planner_rows: rows.and_then(|rows| u64::try_from(rows).ok()),
        ever_analyzed: Some(has_stat1),
        analyzable: true,
        ..crate::schema::RelationStatistics::default()
    }
}

/// SQL selecting `type` and `sql` for a named relation in `schema` (one `?` parameter: name).
#[must_use]
pub fn sqlite_relation_sql(schema: &str) -> String {
    format!(
        "SELECT type, sql FROM {} WHERE type IN ('table', 'view') AND name = ?",
        sqlite_catalog_table(schema)
    )
}

/// The catalog table for an optional schema (`sqlite_master` when `None`).
#[must_use]
pub fn sqlite_catalog_table_for(schema: Option<&str>) -> String {
    schema.map_or_else(|| "sqlite_master".to_string(), sqlite_catalog_table)
}

/// Build `PRAGMA [schema.]pragma("arg")`, quoting both identifiers.
///
/// With `schema` of `None` the pragma is unqualified, so `SQLite` applies its
/// normal name resolution (temp, main, then attached databases).
#[must_use]
pub fn sqlite_pragma_sql(schema: Option<&str>, pragma: &str, arg: &str) -> String {
    schema.map_or_else(
        || format!("PRAGMA {pragma}({})", quote_sqlite_identifier(arg)),
        |schema| {
            format!(
                "PRAGMA {}.{pragma}({})",
                quote_sqlite_identifier(schema),
                quote_sqlite_identifier(arg)
            )
        },
    )
}

/// Whether a `PRAGMA table_xinfo` `hidden` value (`1`) marks a hidden
/// virtual-table column, which `PRAGMA table_info` omits and introspection skips.
#[must_use]
pub const fn sqlite_hidden_is_virtual_table_column(hidden: i64) -> bool {
    hidden == 1
}

/// The generated-column kind of a `PRAGMA table_xinfo` `hidden` value
/// (`2` = virtual, `3` = stored; anything else is not generated).
#[cfg(feature = "schema")]
#[must_use]
pub const fn sqlite_hidden_generated_kind(hidden: i64) -> Option<crate::schema::GeneratedKind> {
    match hidden {
        2 => Some(crate::schema::GeneratedKind::Virtual),
        3 => Some(crate::schema::GeneratedKind::Stored),
        _ => None,
    }
}

/// Whether `column_name` is declared `PRIMARY KEY AUTOINCREMENT` in a `CREATE TABLE` statement.
#[must_use]
pub fn sqlite_sql_has_autoincrement(create_sql: &str, column_name: &str) -> bool {
    let normalized_sql = create_sql.to_uppercase();
    let normalized_column = column_name.to_uppercase();

    let Some(column_start) = normalized_sql.find(&normalized_column) else {
        return false;
    };
    let column_portion = &normalized_sql[column_start..];
    let Some(pk_pos) = column_portion.find("PRIMARY KEY") else {
        return false;
    };
    let after_pk = &column_portion[pk_pos + "PRIMARY KEY".len()..];
    let end_pos = after_pk
        .find(',')
        .unwrap_or_else(|| after_pk.find(')').unwrap_or(after_pk.len()));
    after_pk[..end_pos].contains("AUTOINCREMENT")
}

/// Parse a `PRAGMA table_info` `dflt_value` into a [`crate::DatabaseValue`] where possible.
#[must_use]
pub fn sqlite_parse_default_value(default_str: Option<&str>) -> Option<crate::DatabaseValue> {
    use crate::DatabaseValue;

    default_str.and_then(|s| {
        if s == "NULL" {
            Some(DatabaseValue::Null)
        } else if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
            Some(DatabaseValue::String(s[1..s.len() - 1].replace("''", "'")))
        } else if let Ok(num) = s.parse::<i64>() {
            Some(DatabaseValue::Int64(num))
        } else if let Ok(real) = s.parse::<f64>() {
            Some(DatabaseValue::Real64(real))
        } else if s.eq_ignore_ascii_case("FALSE") {
            Some(DatabaseValue::Bool(false))
        } else if s.eq_ignore_ascii_case("TRUE") {
            Some(DatabaseValue::Bool(true))
        } else {
            None
        }
    })
}

/// Render bytes as an `SQLite` blob literal (`X'0aff'`).
#[must_use]
pub fn sqlite_blob_literal(bytes: &[u8]) -> String {
    use std::fmt::Write as _;

    let mut literal = String::with_capacity(bytes.len() * 2 + 3);
    literal.push_str("X'");
    for byte in bytes {
        let _ = write!(literal, "{byte:02x}");
    }
    literal.push('\'');
    literal
}

/// Text representation used to store a value in `SQLite`, for the variants
/// that `SQLite` has no native storage class for.
///
/// * `Date` -> `YYYY-MM-DD`
/// * `Time` -> `HH:MM:SS[.fraction]`
/// * `DateTimeTz` -> RFC 3339
/// * `Json` -> serialized JSON text
/// * `Other` -> its text
///
/// Returns `None` for every other variant (including the `*Opt(None)` nulls).
#[must_use]
pub fn sqlite_text_for_value(value: &crate::DatabaseValue) -> Option<String> {
    use crate::DatabaseValue;

    match value {
        DatabaseValue::Date(date) | DatabaseValue::DateOpt(Some(date)) => {
            Some(date.format("%Y-%m-%d").to_string())
        }
        DatabaseValue::Time(time) | DatabaseValue::TimeOpt(Some(time)) => {
            Some(time.format("%H:%M:%S%.f").to_string())
        }
        DatabaseValue::DateTimeTz(dt) | DatabaseValue::DateTimeTzOpt(Some(dt)) => {
            Some(dt.to_rfc3339())
        }
        #[cfg(feature = "json")]
        DatabaseValue::Json(json) | DatabaseValue::JsonOpt(Some(json)) => Some(json.to_string()),
        // `SQLite` has no array type; arrays are stored as JSON text.
        DatabaseValue::Array(array) | DatabaseValue::ArrayOpt(Some(array)) => Some(array.to_json()),
        DatabaseValue::Other { text, .. } => Some(text.clone()),
        _ => None,
    }
}

/// Quote text as an `SQLite` string literal (`'it''s'`).
#[must_use]
pub fn sqlite_text_literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// Render a value as `SQLite` SQL, for statements that take no parameters (such as the
/// defaults of columns).
///
/// `Now` and `NowPlus` become an expression in parentheses that writes the time as
/// [`DatabaseValue::DateTime`](crate::DatabaseValue::DateTime)s are written. Not-a-number,
/// which `SQLite` cannot store, becomes `NULL`.
#[must_use]
pub fn sqlite_literal(value: &crate::DatabaseValue) -> String {
    use crate::DatabaseValue;

    match value {
        DatabaseValue::String(x) | DatabaseValue::StringOpt(Some(x)) => sqlite_text_literal(x),
        DatabaseValue::Bool(x) | DatabaseValue::BoolOpt(Some(x)) => i32::from(*x).to_string(),
        DatabaseValue::Int8(x) | DatabaseValue::Int8Opt(Some(x)) => x.to_string(),
        DatabaseValue::Int16(x) | DatabaseValue::Int16Opt(Some(x)) => x.to_string(),
        DatabaseValue::Int32(x) | DatabaseValue::Int32Opt(Some(x)) => x.to_string(),
        DatabaseValue::Int64(x) | DatabaseValue::Int64Opt(Some(x)) => x.to_string(),
        DatabaseValue::UInt8(x) | DatabaseValue::UInt8Opt(Some(x)) => x.to_string(),
        DatabaseValue::UInt16(x) | DatabaseValue::UInt16Opt(Some(x)) => x.to_string(),
        DatabaseValue::UInt32(x) | DatabaseValue::UInt32Opt(Some(x)) => x.to_string(),
        DatabaseValue::UInt64(x) | DatabaseValue::UInt64Opt(Some(x)) => x.to_string(),
        DatabaseValue::Real32(x) | DatabaseValue::Real32Opt(Some(x)) => {
            sqlite_real_literal(f64::from(*x), x)
        }
        DatabaseValue::Real64(x) | DatabaseValue::Real64Opt(Some(x)) => sqlite_real_literal(*x, x),
        #[cfg(feature = "decimal")]
        DatabaseValue::Decimal(x) | DatabaseValue::DecimalOpt(Some(x)) => {
            sqlite_text_literal(&x.to_string())
        }
        #[cfg(feature = "uuid")]
        DatabaseValue::Uuid(x) | DatabaseValue::UuidOpt(Some(x)) => {
            sqlite_text_literal(&x.to_string())
        }
        DatabaseValue::Now => "(strftime('%Y-%m-%dT%H:%M:%f', 'now'))".to_string(),
        DatabaseValue::NowPlus(interval) => format!(
            "(strftime('%Y-%m-%dT%H:%M:%f', datetime('now', {})))",
            format_sqlite_interval(interval)
                .iter()
                .map(|modifier| sqlite_text_literal(modifier))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        DatabaseValue::DateTime(x) => sqlite_text_literal(&x.and_utc().to_rfc3339()),
        DatabaseValue::Bytes(x) | DatabaseValue::BytesOpt(Some(x)) => sqlite_blob_literal(x),
        // What is left has a text form, or is null.
        other => sqlite_text_for_value(other)
            .map_or_else(|| "NULL".to_string(), |text| sqlite_text_literal(&text)),
    }
}

/// `value` as an `SQLite` number; `shortest` is the same number at its own precision.
fn sqlite_real_literal(value: f64, shortest: &impl std::fmt::Debug) -> String {
    if value.is_nan() {
        "NULL".to_string()
    } else if value.is_infinite() {
        // There is no word for infinity, but a number out of range is read as it.
        if value > 0.0 { "9e999" } else { "-9e999" }.to_string()
    } else {
        format!("{shortest:?}")
    }
}

/// The type a column of `data_type` is declared with in `CREATE TABLE`.
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_type_name(data_type: &DataType) -> String {
    match data_type {
        DataType::VarChar(size) => format!("VARCHAR({size})"),
        DataType::Char(size) => format!("CHAR({size})"),
        DataType::Text
        | DataType::Date
        | DataType::Time
        | DataType::DateTime
        | DataType::Timestamp
        | DataType::Json
        | DataType::Jsonb
        | DataType::Uuid
        | DataType::Xml
        | DataType::Array(..)
        | DataType::Inet
        | DataType::MacAddr
        | DataType::Decimal(..) => "TEXT".to_string(),
        DataType::Bool
        | DataType::TinyInt
        | DataType::SmallInt
        | DataType::Int
        | DataType::BigInt
        | DataType::TinyIntUnsigned
        | DataType::SmallIntUnsigned
        | DataType::IntUnsigned
        | DataType::BigIntUnsigned
        | DataType::Serial
        | DataType::BigSerial => "INTEGER".to_string(),
        DataType::Real | DataType::Double | DataType::Money => "REAL".to_string(),
        DataType::Blob | DataType::Binary(_) => "BLOB".to_string(),
        DataType::Custom(name) => name.clone(),
    }
}

/// Resolve an optional schema name to the effective `SQLite` schema.
#[must_use]
pub fn sqlite_schema_or_default(schema: Option<&str>) -> &str {
    schema.unwrap_or(SQLITE_DEFAULT_SCHEMA)
}

/// Build a [`SchemaInfo`] from a `PRAGMA database_list` name.
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_schema_info(name: &str) -> SchemaInfo {
    SchemaInfo {
        name: name.to_string(),
        is_default: name == SQLITE_DEFAULT_SCHEMA,
        is_system: name == SQLITE_TEMP_SCHEMA,
    }
}

/// Report `PRAGMA database_list` schemas as databases.
///
/// `SQLite` has no server-level database list: the attached database files are
/// the databases, with `main` current and `temp` a system database.
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_databases(schemas: Vec<SchemaInfo>) -> Vec<DatabaseInfo> {
    schemas
        .into_iter()
        .map(|schema| DatabaseInfo {
            name: schema.name,
            is_current: schema.is_default,
            is_system: schema.is_system,
        })
        .collect()
}

/// Map a `sqlite_master.type` value to a [`RelationKind`].
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_relation_kind(kind: &str, name: &str) -> RelationKind {
    if name.starts_with("sqlite_") {
        return RelationKind::SystemTable;
    }
    match kind {
        "table" => RelationKind::Table,
        "view" => RelationKind::View,
        other => RelationKind::Other(other.to_string()),
    }
}

/// Parse a parenthesized numeric argument list like `(10, 2)` from a type name.
fn type_args(native: &str) -> Vec<u32> {
    native
        .find('(')
        .and_then(|start| {
            native[start + 1..]
                .find(')')
                .map(|end| &native[start + 1..start + 1 + end])
        })
        .map_or_default(|args| {
            args.split(',')
                .filter_map(|arg| arg.trim().parse::<u32>().ok())
                .collect()
        })
}

/// Map a declared `SQLite` column type to a [`DataType`].
///
/// `SQLite` accepts arbitrary declared types; well-known names map to the
/// matching [`DataType`] variant and anything else to [`DataType::Custom`]
/// with the declared type preserved. This never fails.
#[cfg(feature = "schema")]
#[must_use]
pub fn sqlite_type_to_data_type(sqlite_type: &str) -> DataType {
    let trimmed = sqlite_type.trim();
    let upper = trimmed.to_ascii_uppercase();
    let base = upper.split('(').next().unwrap_or("").trim();
    let args = type_args(&upper);
    let first_arg = || args.first().and_then(|n| u16::try_from(*n).ok());

    match base {
        "INTEGER" | "BIGINT" | "INT8" | "UNSIGNED BIG INT" => DataType::BigInt,
        "INT" | "INT4" | "MEDIUMINT" => DataType::Int,
        "SMALLINT" | "INT2" => DataType::SmallInt,
        "TINYINT" => DataType::TinyInt,
        "TEXT" | "CLOB" => DataType::Text,
        "VARCHAR" | "CHARACTER VARYING" | "NVARCHAR" | "VARYING CHARACTER" => {
            first_arg().map_or(DataType::Text, DataType::VarChar)
        }
        "CHAR" | "CHARACTER" | "NCHAR" | "NATIVE CHARACTER" => {
            first_arg().map_or(DataType::Text, DataType::Char)
        }
        "REAL" | "DOUBLE" | "DOUBLE PRECISION" | "FLOAT" => DataType::Double,
        "NUMERIC" | "DECIMAL" => match args.as_slice() {
            [precision, scale] => match (u8::try_from(*precision), u8::try_from(*scale)) {
                (Ok(p), Ok(s)) => DataType::Decimal(p, s),
                _ => DataType::Custom(trimmed.to_string()),
            },
            [precision] => u8::try_from(*precision).map_or_else(
                |_| DataType::Custom(trimmed.to_string()),
                |p| DataType::Decimal(p, 0),
            ),
            _ => DataType::Custom(trimmed.to_string()),
        },
        "BLOB" => DataType::Blob,
        "BINARY" | "VARBINARY" => DataType::Binary(args.first().copied()),
        "BOOLEAN" | "BOOL" => DataType::Bool,
        "DATE" => DataType::Date,
        "TIME" => DataType::Time,
        "DATETIME" => DataType::DateTime,
        "TIMESTAMP" | "TIMESTAMPTZ" => DataType::Timestamp,
        "JSON" => DataType::Json,
        "JSONB" => DataType::Jsonb,
        "UUID" => DataType::Uuid,
        _ => DataType::Custom(trimmed.to_string()),
    }
}

#[cfg(all(test, feature = "schema"))]
mod tests {
    use super::*;

    #[test]
    fn maps_declared_types() {
        assert_eq!(sqlite_type_to_data_type("integer"), DataType::BigInt);
        assert_eq!(
            sqlite_type_to_data_type("VARCHAR(255)"),
            DataType::VarChar(255)
        );
        assert_eq!(sqlite_type_to_data_type("varchar"), DataType::Text);
        assert_eq!(sqlite_type_to_data_type("CHAR(3)"), DataType::Char(3));
        assert_eq!(
            sqlite_type_to_data_type("DECIMAL(10, 2)"),
            DataType::Decimal(10, 2)
        );
        assert_eq!(sqlite_type_to_data_type("blob"), DataType::Blob);
        assert_eq!(sqlite_type_to_data_type("TIME"), DataType::Time);
        assert_eq!(sqlite_type_to_data_type("uuid"), DataType::Uuid);
        assert_eq!(
            sqlite_type_to_data_type("my_custom thing"),
            DataType::Custom("my_custom thing".to_string())
        );
        assert_eq!(
            sqlite_type_to_data_type(""),
            DataType::Custom(String::new())
        );
    }

    #[test]
    fn literal_helpers() {
        use crate::DatabaseValue;

        assert_eq!(sqlite_blob_literal(&[0x0a, 0xff]), "X'0aff'");
        assert_eq!(sqlite_literal(&DatabaseValue::Bytes(vec![1, 2])), "X'0102'");
        let date = chrono::NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
        assert_eq!(
            sqlite_text_for_value(&DatabaseValue::Date(date)).as_deref(),
            Some("2024-02-29")
        );
        let time = chrono::NaiveTime::from_hms_milli_opt(1, 2, 3, 500).unwrap();
        assert_eq!(
            sqlite_text_for_value(&DatabaseValue::Time(time)).as_deref(),
            Some("01:02:03.500")
        );
        assert_eq!(
            sqlite_literal(&DatabaseValue::Other {
                type_name: "x".into(),
                text: "it's".into()
            }),
            "'it''s'"
        );
        for (value, literal) in [
            (DatabaseValue::DateOpt(None), "NULL"),
            (DatabaseValue::StringOpt(None), "NULL"),
            (DatabaseValue::String("it's".into()), "'it''s'"),
            (DatabaseValue::Bool(true), "1"),
            (DatabaseValue::Int64(i64::MIN), "-9223372036854775808"),
            (DatabaseValue::Real64(1.0), "1.0"),
            (DatabaseValue::Real32(0.1), "0.1"),
            (DatabaseValue::Real64(f64::NEG_INFINITY), "-9e999"),
            (DatabaseValue::Real64(f64::NAN), "NULL"),
            (DatabaseValue::Now, "(strftime('%Y-%m-%dT%H:%M:%f', 'now'))"),
        ] {
            assert_eq!(sqlite_literal(&value), literal, "{value:?}");
        }
        assert_eq!(
            sqlite_pragma_sql(Some("aux"), "table_info", "t"),
            "PRAGMA \"aux\".table_info(\"t\")"
        );
        assert_eq!(
            sqlite_pragma_sql(None, "index_list", "t"),
            "PRAGMA index_list(\"t\")"
        );
        assert!(sqlite_sql_has_autoincrement(
            "CREATE TABLE t (id INTEGER PRIMARY KEY AUTOINCREMENT, x TEXT)",
            "id"
        ));
        assert!(!sqlite_sql_has_autoincrement(
            "CREATE TABLE t (id INTEGER PRIMARY KEY, x TEXT)",
            "id"
        ));
        assert_eq!(
            sqlite_parse_default_value(Some("'a''b'")),
            Some(DatabaseValue::String("a'b".into()))
        );
    }

    #[test]
    fn table_xinfo_hidden_values() {
        use crate::schema::GeneratedKind;
        assert!(!sqlite_hidden_is_virtual_table_column(0));
        assert!(sqlite_hidden_is_virtual_table_column(1));
        assert_eq!(sqlite_hidden_generated_kind(0), None);
        assert_eq!(sqlite_hidden_generated_kind(1), None);
        assert_eq!(
            sqlite_hidden_generated_kind(2),
            Some(GeneratedKind::Virtual)
        );
        assert_eq!(sqlite_hidden_generated_kind(3), Some(GeneratedKind::Stored));
    }

    #[test]
    fn schema_helpers() {
        assert!(sqlite_schema_info("main").is_default);
        assert!(sqlite_schema_info("temp").is_system);
        assert!(!sqlite_schema_info("aux").is_default);
        assert_eq!(
            sqlite_databases(vec![sqlite_schema_info("main"), sqlite_schema_info("temp")]),
            vec![
                DatabaseInfo {
                    name: "main".to_string(),
                    is_current: true,
                    is_system: false,
                },
                DatabaseInfo {
                    name: "temp".to_string(),
                    is_current: false,
                    is_system: true,
                },
            ]
        );
        assert_eq!(sqlite_catalog_table("temp"), "sqlite_temp_master");
        assert_eq!(sqlite_catalog_table("a\"b"), "\"a\"\"b\".sqlite_master");
        assert_eq!(sqlite_relation_kind("view", "v"), RelationKind::View);
        assert_eq!(
            sqlite_relation_kind("table", "sqlite_sequence"),
            RelationKind::SystemTable
        );
    }
}

/// `SQLite` date modifiers (`+1 day`, `-2 hours`, ...) for an interval, for
/// `datetime('now', ...)`.
#[must_use]
pub fn format_sqlite_interval(interval: &crate::sql_interval::SqlInterval) -> Vec<String> {
    let mut modifiers = Vec::new();

    if interval.years != 0 {
        let sign = if interval.years >= 0 { "+" } else { "" };
        modifiers.push(format!(
            "{}{} year{}",
            sign,
            interval.years,
            if interval.years.abs() == 1 { "" } else { "s" }
        ));
    }
    if interval.months != 0 {
        let sign = if interval.months >= 0 { "+" } else { "" };
        modifiers.push(format!(
            "{}{} month{}",
            sign,
            interval.months,
            if interval.months.abs() == 1 { "" } else { "s" }
        ));
    }
    if interval.days != 0 {
        let sign = if interval.days >= 0 { "+" } else { "" };
        modifiers.push(format!(
            "{}{} day{}",
            sign,
            interval.days,
            if interval.days.abs() == 1 { "" } else { "s" }
        ));
    }
    if interval.hours != 0 {
        let sign = if interval.hours >= 0 { "+" } else { "" };
        modifiers.push(format!(
            "{}{} hour{}",
            sign,
            interval.hours,
            if interval.hours.abs() == 1 { "" } else { "s" }
        ));
    }
    if interval.minutes != 0 {
        let sign = if interval.minutes >= 0 { "+" } else { "" };
        modifiers.push(format!(
            "{}{} minute{}",
            sign,
            interval.minutes,
            if interval.minutes.abs() == 1 { "" } else { "s" }
        ));
    }

    if interval.seconds != 0 || interval.nanos != 0 {
        let sign = if interval.seconds >= 0 && interval.nanos == 0 {
            "+"
        } else if interval.seconds < 0 {
            ""
        } else {
            "+"
        };
        if interval.nanos == 0 {
            modifiers.push(format!(
                "{}{} second{}",
                sign,
                interval.seconds,
                if interval.seconds.abs() == 1 { "" } else { "s" }
            ));
        } else {
            #[allow(clippy::cast_precision_loss)]
            let fractional =
                interval.seconds as f64 + (f64::from(interval.nanos) / 1_000_000_000.0);
            modifiers.push(format!("{sign}{fractional} seconds"));
        }
    }

    if modifiers.is_empty() {
        vec!["0 seconds".to_string()]
    } else {
        modifiers
    }
}
