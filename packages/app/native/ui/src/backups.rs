//! The settings section for the server's database backups: what's backed
//! up and how often, each backup, and making, restoring and deleting them.

use hyperchad::template::{Containers, container};
use moosicbox_backup_models::{
    ApiBackup, ApiBackupSettings, ApiBackups, BackupDatabase, BackupKind,
};
use moosicbox_date_utils::chrono::{DateTime, Local};

use crate::{
    DialogChoice, albums::encode_query_value, confirm_delete_url, confirm_dialog_with_details,
    formatting::format_size,
};

/// DOM element ID of the backups section.
pub const BACKUPS_ID: &str = "settings-backups-section";
/// Where the backups section is loaded (`GET`) and a backup of everything is
/// made (`POST`).
pub const BACKUPS_ROUTE: &str = "/settings/backups";
/// Where a backup is restored: posting its `id` asks first, and posting it
/// `confirmed` restores it.
pub const RESTORE_ROUTE: &str = "/settings/backups/restore";
/// Where a backup is deleted, by its `id`.
pub const BACKUP_ROUTE: &str = "/settings/backups/backup";

/// The URL that restores the backup `id`, asking first unless `confirmed`.
#[must_use]
pub fn restore_url(id: &str, confirmed: bool) -> String {
    let id = encode_query_value(id);
    if confirmed {
        format!("{RESTORE_ROUTE}?id={id}&confirmed=true")
    } else {
        format!("{RESTORE_ROUTE}?id={id}")
    }
}

/// The URL that deletes the backup `id`.
#[must_use]
pub fn delete_url(id: &str) -> String {
    format!("{BACKUP_ROUTE}?id={}", encode_query_value(id))
}

/// Renders the empty backups section, which loads itself from the server.
#[must_use]
pub fn backups_section_loader() -> Containers {
    container! {
        div id=(BACKUPS_ID) hx-get=(BACKUPS_ROUTE) hx-trigger="load" {}
    }
}

/// Renders the backups section: how the server backs up, a button to back
/// up now, and each backup grouped by database, newest first.
#[must_use]
pub fn backups_content(backups: &ApiBackups) -> Containers {
    let settings = &backups.settings;

    container! {
        div id=(BACKUPS_ID) gap=10 {
            h2 { "Backups" }
            @if settings.supported {
                div color=#aaa { (schedule_summary(settings)) }
                div direction=row {
                    (crate::settings::settings_button("Back up now", Some(BACKUPS_ROUTE)))
                }
                @if backups.backups.is_empty() {
                    div { "No backups yet" }
                } @else {
                    @for (database, list) in by_database(&backups.backups) {
                        (database_backups(database, &list))
                    }
                }
            } @else {
                div color=#aaa {
                    "This server's databases can't be backed up from here. Only databases kept in files on the server can be: back up a PostgreSQL database with its own tools, such as pg_dump."
                }
            }
        }
    }
}

/// Says how often the server backs up, how many it keeps, and where.
fn schedule_summary(settings: &ApiBackupSettings) -> String {
    if settings.scheduled {
        format!(
            "Backed up {}, keeping the last {} scheduled backups of each database, in {}",
            interval_text(settings.interval_minutes),
            settings.keep,
            settings.directory
        )
    } else {
        format!(
            "Not backed up on a schedule. Backups are kept in {}",
            settings.directory
        )
    }
}

/// Says how often an interval of `minutes` is.
fn interval_text(minutes: u64) -> String {
    match minutes {
        1 => "every minute".to_string(),
        60 => "every hour".to_string(),
        1440 => "every day".to_string(),
        10_080 => "every week".to_string(),
        _ if minutes.is_multiple_of(1440) => format!("every {} days", minutes / 1440),
        _ if minutes.is_multiple_of(60) => format!("every {} hours", minutes / 60),
        _ => format!("every {minutes} minutes"),
    }
}

/// Groups `backups` by database, the config database first, keeping each
/// group's order.
fn by_database(backups: &[ApiBackup]) -> Vec<(&BackupDatabase, Vec<&ApiBackup>)> {
    let mut groups = std::collections::BTreeMap::<&BackupDatabase, Vec<&ApiBackup>>::new();
    for backup in backups {
        groups.entry(&backup.database).or_default().push(backup);
    }
    groups.into_iter().collect()
}

/// What a database is called.
fn database_name(database: &BackupDatabase) -> String {
    match database {
        BackupDatabase::Config => "Server settings".to_string(),
        BackupDatabase::Library { profile } => format!("Library of the {profile} profile"),
    }
}

/// Why a backup was made.
const fn kind_text(kind: BackupKind) -> &'static str {
    match kind {
        BackupKind::Scheduled => "Scheduled",
        BackupKind::Manual => "Made on request",
        BackupKind::PreRestore => "Made before a restore",
    }
}

/// When a backup was made, in local time.
fn created_text(created: u64) -> String {
    i64::try_from(created)
        .ok()
        .and_then(DateTime::from_timestamp_millis)
        .map_or_else(
            || "Unknown time".to_string(),
            |x| {
                x.with_timezone(&Local)
                    .format("%B %-d, %Y %-I:%M %p")
                    .to_string()
            },
        )
}

/// Renders a database's backups.
fn database_backups(database: &BackupDatabase, backups: &[&ApiBackup]) -> Containers {
    container! {
        div gap=5 {
            h3 { (database_name(database)) }
            @for backup in backups {
                (backup_row(backup))
            }
        }
    }
}

/// Renders one backup: when and why it was made, its size, and buttons to
/// restore or delete it, which ask first.
fn backup_row(backup: &ApiBackup) -> Containers {
    let created = created_text(backup.created);
    let confirm_delete = confirm_delete_url(
        &format!("Delete the backup from {created}?"),
        &delete_url(&backup.id),
    );

    container! {
        div direction=row gap=10 align-items=center {
            div flex=1 { (created) }
            div color=#aaa { (kind_text(backup.kind)) }
            div color=#aaa { (format_size(backup.size)) }
            (crate::settings::settings_button("Restore…", Some(&restore_url(&backup.id, false))))
            (crate::settings::settings_danger_button("Delete…", &confirm_delete))
        }
    }
}

/// Renders the dialog that asks whether to restore `backup`, saying what
/// it replaces and that it can be undone.
#[must_use]
pub fn confirm_restore(backup: &ApiBackup) -> Containers {
    let created = created_text(backup.created);
    let (question, replaced) = match &backup.database {
        BackupDatabase::Config => (
            format!("Restore the server's settings from {created}?"),
            "The server's profiles and settings".to_string(),
        ),
        BackupDatabase::Library { profile } => (
            format!("Restore the {profile} profile's library from {created}?"),
            format!("The {profile} profile's music library, playlists and settings"),
        ),
    };

    confirm_dialog_with_details(
        &question,
        &format!(
            "{replaced} go back to how they were then, and anything changed since is replaced. The server backs up how they are now first, so you can undo this by restoring that backup. Anyone using the server may notice a brief pause."
        ),
        vec![
            DialogChoice::Dismiss("Cancel"),
            DialogChoice::Post("Restore", restore_url(&backup.id, true)),
        ],
    )
}

#[cfg(test)]
mod tests {
    use hyperchad::transformer::Container;

    use super::*;

    fn markup(children: Containers) -> String {
        format!(
            "{:?}",
            Container {
                children,
                ..Container::default()
            }
        )
    }

    fn backup(id: &str, database: BackupDatabase, kind: BackupKind) -> ApiBackup {
        ApiBackup {
            id: id.to_string(),
            database,
            kind,
            created: 1_700_000_000_000,
            size: 2048,
        }
    }

    fn settings(supported: bool, scheduled: bool) -> ApiBackupSettings {
        ApiBackupSettings {
            supported,
            scheduled,
            interval_minutes: 1440,
            keep: 7,
            directory: "/srv/backups".to_string(),
        }
    }

    #[test]
    fn lists_each_database_s_backups_with_ways_to_restore_and_delete_them() {
        let page = markup(backups_content(&ApiBackups {
            settings: settings(true, true),
            backups: vec![
                backup(
                    "library/master/2-manual.db",
                    BackupDatabase::Library {
                        profile: "master".to_string(),
                    },
                    BackupKind::Manual,
                ),
                backup(
                    "config/1-scheduled.db",
                    BackupDatabase::Config,
                    BackupKind::Scheduled,
                ),
            ],
        }));

        assert!(
            page.contains("Backed up every day, keeping the last 7"),
            "{page}"
        );
        assert!(page.contains("Server settings"), "{page}");
        assert!(page.contains("Library of the master profile"), "{page}");
        assert!(page.contains("Back up now"), "{page}");
        assert!(
            page.contains("/settings/backups/restore?id=config%2F1-scheduled.db"),
            "{page}"
        );
        assert!(!page.contains("confirmed=true"), "{page}");
        assert!(page.contains("/confirm-delete?"), "{page}");
        assert!(
            page.find("Server settings").unwrap() < page.find("Library of the master").unwrap(),
            "{page}"
        );
    }

    #[test]
    fn says_when_nothing_is_backed_up_or_backups_cant_be_made() {
        let empty = markup(backups_content(&ApiBackups {
            settings: settings(true, false),
            backups: vec![],
        }));
        assert!(empty.contains("Not backed up on a schedule"), "{empty}");
        assert!(empty.contains("No backups yet"), "{empty}");

        let unsupported = markup(backups_content(&ApiBackups {
            settings: settings(false, false),
            backups: vec![],
        }));
        assert!(unsupported.contains("pg_dump"), "{unsupported}");
        assert!(!unsupported.contains("Back up now"), "{unsupported}");
    }

    #[test]
    fn restoring_asks_first_and_says_it_can_be_undone() {
        let dialog = markup(confirm_restore(&backup(
            "library/master/2-manual.db",
            BackupDatabase::Library {
                profile: "master".to_string(),
            },
            BackupKind::Manual,
        )));
        assert!(
            dialog.contains("Restore the master profile's library"),
            "{dialog}"
        );
        assert!(dialog.contains("undo"), "{dialog}");
        assert!(dialog.contains("Cancel"), "{dialog}");
        assert!(
            dialog.contains(
                "/settings/backups/restore?id=library%2Fmaster%2F2-manual.db&confirmed=true"
            ),
            "{dialog}"
        );
    }

    #[test]
    fn intervals_read_naturally() {
        assert_eq!(interval_text(1440), "every day");
        assert_eq!(interval_text(2880), "every 2 days");
        assert_eq!(interval_text(360), "every 6 hours");
        assert_eq!(interval_text(90), "every 90 minutes");
    }
}
