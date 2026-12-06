# MoosicBox Backup Models

The types the server's backup API answers with, for clients that list,
make and restore database backups without depending on the backup service
itself.

## Types

- `BackupDatabase`: which database a backup is of: the server's config
  database, or one profile's library database
- `BackupKind`: why a backup was made: on the schedule, on request, or just
  before a restore
- `ApiBackup`: one backup on the server
- `ApiBackupSettings`: how the server makes backups
- `ApiBackups`: the server's backups and how it makes them
- `ApiRestore`: what a restore did
- `ApiVerify`: whether a backup is intact

## Installation

```toml
[dependencies]
moosicbox_backup_models = "0.5.0"
```

## Features

- `openapi`: OpenAPI schema support via utoipa (enabled by default, needs `std`)
- `std`: the standard library, also for `serde` (enabled by default). Without it, and without `openapi`, the
  crate is `no_std` and needs only `core` and `alloc`
