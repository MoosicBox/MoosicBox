# MoosicBox Backup

Backups of the MoosicBox server's databases, and restoring them.

The server keeps copies of its config database and of each profile's
library database in a backups folder. Backups are made on a schedule, when
asked for, and of a database just before a backup is restored over it, so
every restore can be undone.

## How it works

- A backup is made with SQLite's `VACUUM INTO` through the server's own
  connection, which copies a consistent snapshot while the server keeps
  running.
- A restore first checks the backup with SQLite's integrity check, backs up
  the database it's about to replace, then copies the backup into the live
  database file in one transaction with SQLite's backup API. The server's
  connections stay open and see the restored database from their next
  query. The server then migrates the restored database up to date; if that
  fails, the database is put back as it was.
- Backups are files named for when they were made and why, in
  `config/` for the config database and `library/<profile>/` for each
  library database.
- Only scheduled backups are pruned to the number kept. Backups made on
  request or before a restore stay until they're deleted.

Only databases kept in SQLite files can be backed up. A server using
PostgreSQL reports backups as unsupported: back it up with the database's
own tools, such as `pg_dump`.

## Settings

The server reads these from its environment:

| Variable                            | Meaning                                       | Default                                   |
| ----------------------------------- | --------------------------------------------- | ----------------------------------------- |
| `MOOSICBOX_BACKUPS`                 | Make backups on a schedule (`true`/`false`)   | `false`                                   |
| `MOOSICBOX_BACKUP_INTERVAL_MINUTES` | Minutes between scheduled backups             | `1440` (a day)                            |
| `MOOSICBOX_BACKUP_KEEP`             | Scheduled backups of each database to keep    | `7`                                       |
| `MOOSICBOX_BACKUP_DIR`              | Where backups go                              | `~/.local/moosicbox/{app}/backups`        |

Backups can be made, verified, restored and deleted on request whether or
not they're scheduled.

## HTTP API

With the `api` feature, the server serves these under `/backup`:

- `GET /backup/backups`: every backup, newest first, and the settings
- `POST /backup/backups`: back up every database now
- `DELETE /backup/backups?id=<id>`: delete a backup
- `GET /backup/verify?id=<id>`: check that a backup is intact
- `POST /backup/restore?id=<id>`: restore a backup

## Installation

```toml
[dependencies]
moosicbox_backup = "0.5.0"
```

## Features

- `sqlite`: back up and restore SQLite databases (default)
- `api`: the HTTP endpoints (default)
- `openapi`: OpenAPI documentation for the endpoints (default)
