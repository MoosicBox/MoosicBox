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
- "Require sign-in" and the signed-in devices are part of the config database,
  so they're restored too. A backup from before new servers required sign-in
  turns it off from the next start on, also on a new server: the restored one
  counts as a server that ran before. The app's settings say so under Devices, where it can be turned
  on again.
- A backup is only started when there's enough free space for it. What an
  interrupted one left is deleted by the next one.
- Backups are files named for when they were made and why, in
  `config/` for the config database and `library/<profile>/` for each
  library database.
- Only scheduled backups are pruned to the number kept. Backups made on
  request or before a restore stay until they're deleted.
- Before an update merges duplicate tracks in a library, which can't be undone,
  the server backs it up as if on request, checks the backup, and names the file
  in the log. When that can't be done, the library stays as it is and the profile
  isn't loaded; the log says why, as does the answer to creating a profile.

Only databases kept in SQLite files can be backed up. A server using
PostgreSQL reports backups as unsupported: back it up with the database's
own tools, such as `pg_dump`. Do that before an update, as the server only warns
in its log when it merges duplicate tracks there.

## Settings

The server reads these from its environment:

| Variable                            | Meaning                                     | Default                            |
| ----------------------------------- | ------------------------------------------- | ---------------------------------- |
| `MOOSICBOX_BACKUPS`                 | Make backups on a schedule (`true`/`false`) | `false`                            |
| `MOOSICBOX_BACKUP_INTERVAL_MINUTES` | Minutes between scheduled backups           | `1440` (a day)                     |
| `MOOSICBOX_BACKUP_KEEP`             | Scheduled backups of each database to keep  | `7`                                |
| `MOOSICBOX_BACKUP_DIR`              | Where backups go                            | `~/.local/moosicbox/{app}/backups` |

Backups can be made, verified, restored and deleted on request whether or
not they're scheduled.

## Going back to an earlier version

An earlier version of the server can't use a library that a later one updated.
To go back, put the backup the server made before the update in its place. What
was added to the library since then is lost.

1. Stop the server, and install the earlier version.
2. Find the backup. The log of the first start after the update has "It's kept as
   it was in" with its path: `library/<profile>/<time>-manual.db` in the backups
   folder.
3. Replace the library with it, and delete the files SQLite keeps next to it:

   ```sh
   cd ~/.local/moosicbox/server/profiles/<profile>/db
   cp ~/.local/moosicbox/server/backups/library/<profile>/<time>-manual.db library.db
   rm -f library.db-wal library.db-shm
   ```

4. Start the earlier version.

There's only such a backup if the library had duplicates to merge. Without one,
use any other backup from before the update. Restoring over HTTP doesn't help
here, as it updates the library again.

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
