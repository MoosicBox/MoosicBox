//! # Migration Discovery
//!
//! This module contains different strategies for discovering and loading migrations.
//! Each discovery method has different trade-offs in terms of flexibility, performance,
//! and deployment considerations.
//!
//! ## Available Discovery Methods
//!
//! * **[`embedded`]**: Migrations compiled into the binary (recommended for production)
//! * **[`directory`]**: Migrations loaded from filesystem (good for development)  
//! * **[`code`]**: Migrations defined programmatically in Rust code
//!
//! ## Choosing a Discovery Method
//!
//! ### Embedded Migrations (`feature = "embedded"`)
//!
//! **Best for**: Production deployments, distributed applications
//!
//! * ✅ No runtime filesystem dependencies
//! * ✅ Guaranteed availability of migrations
//! * ✅ Smaller deployment artifacts
//! * ❌ Requires recompilation to change migrations
//!
//! ### Directory Migrations (`feature = "directory"`)
//!
//! **Best for**: Development, dynamic environments
//!
//! * ✅ Easy to modify migrations without rebuilding
//! * ✅ Good for development and testing
//! * ✅ Human-readable SQL files
//! * ❌ Runtime filesystem dependency
//! * ❌ Files can be missing or modified
//!
//! ### Code Migrations (`feature = "code"`)
//!
//! **Best for**: Generated migrations, complex logic
//!
//! * ✅ Type-safe migration definitions
//! * ✅ Can use Rust logic and query builders
//! * ✅ Programmatic migration generation
//! * ❌ More complex to write and maintain
//! * ❌ Harder to review changes

/// The line that keeps a migration's `up.sql` and `down.sql` from being run in a
/// transaction, anywhere in either of them
pub const NO_TRANSACTION: &str = "-- no-transaction";

/// Whether an `up.sql` or `down.sql` can be run in a transaction
///
/// A migration is only transactional if both can.
///
/// Not if it has the line [`NO_TRANSACTION`] or the word `CONCURRENTLY`, nor if a
/// statement or a line starts with `PRAGMA`, `COMMIT`, `VACUUM`, `START TRANSACTION` or
/// `BEGIN` with `;`, `TRANSACTION`, `IMMEDIATE`, `EXCLUSIVE` or `DEFERRED`. `SQLite` ignores some pragmas in a transaction without a
/// word, and the others can't be done in one. A bare `BEGIN` also starts a block of a
/// function or a trigger, so it doesn't count.
#[must_use]
pub fn is_transactional_sql(sql: &str) -> bool {
    !sql.lines().map(str::trim).any(|line| {
        let code = line.split("--").next().unwrap_or_default();
        let code = code.to_ascii_uppercase().replace(';', " ;\n");
        line == NO_TRANSACTION
            || code.lines().any(|statement| {
                let words = statement.split_whitespace().collect::<Vec<_>>();
                words.contains(&"CONCURRENTLY")
                    || matches!(
                        words[..],
                        ["PRAGMA" | "COMMIT" | "VACUUM", ..]
                            | [
                                "BEGIN",
                                ";" | "TRANSACTION" | "IMMEDIATE" | "EXCLUSIVE" | "DEFERRED",
                                ..
                            ]
                            | ["START", "TRANSACTION", ..]
                    )
            })
    })
}

#[cfg(test)]
mod tests {
    use super::is_transactional_sql;

    #[test]
    fn sql_that_needs_no_transaction_around_it_is_recognized() {
        for sql in [
            "SELECT 1;\n  -- no-transaction",
            "pragma foreign_keys=OFF;",
            "PRAGMA journal_mode = WAL",
            "COMMIT;",
            "VACUUM",
            "BEGIN TRANSACTION;",
            "begin;",
            "BEGIN ;",
            "START TRANSACTION;",
            "BEGIN IMMEDIATE;",
            "begin exclusive transaction;",
            "BEGIN DEFERRED;",
            "DROP TABLE t; PRAGMA foreign_keys=OFF;",
            "SELECT 1;BEGIN;SELECT 2;COMMIT;",
            "CREATE INDEX CONCURRENTLY i ON t (id);",
            "CREATE INDEX\n    concurrently i ON t (id);",
        ] {
            assert!(!is_transactional_sql(sql), "{sql}");
        }
        for sql in [
            "",
            "CREATE TABLE t (id INTEGER);",
            "-- PRAGMA and CONCURRENTLY in a comment",
            "DO $$\nBEGIN\n    PERFORM 1;\nEND;\n$$;",
            "CREATE TRIGGER x AFTER INSERT ON t BEGIN DELETE FROM u; END;",
            "CREATE TRIGGER x AFTER INSERT ON t BEGIN\n    DELETE FROM u;\nEND;",
        ] {
            assert!(is_transactional_sql(sql), "{sql}");
        }
    }
}

#[cfg(feature = "embedded")]
pub mod embedded;

#[cfg(feature = "directory")]
pub mod directory;

#[cfg(feature = "code")]
pub mod code;
