PRAGMA foreign_keys=OFF;
BEGIN TRANSACTION;
CREATE TABLE __moosicbox_schema_migrations(id TEXT NOT NULL,run_on TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),finished_on TEXT,up_checksum VARCHAR(64) NOT NULL,down_checksum VARCHAR(64) NOT NULL,status TEXT NOT NULL,failure_reason TEXT);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-06-193003_add_identity_table','2026-12-27T04:53:21.712','2026-12-27T04:53:21.721','0b7d7617848567c3465a1f25555e0dc52bc1d953ad624c9a453ff2f0d9cd51d3','d394f767fbac3d3e92b23b5f34539a65e9a27a14d8ea9759871d0bf56488dfbc','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-17-161652_add_profiles_table','2026-12-27T04:53:21.725','2026-12-27T04:53:21.732','191f871b6a2031b6bd93c45cd1dd6ec61f023e4b403273e9addbf763040d9806','5ab32d705003e59a1f5fac6f05ad31ebb3f373de3639a88993ac8b620c69c723','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-18-111852_create_connections','2026-12-27T04:53:21.735','2026-12-27T04:53:21.740','2905ea64f45ddaee04435bc7b116e82f7b9545d7dc415171e6fa9cb0ab6dda2d','33a7d24dc18c2a635d721d8021e183b99b19abd7e480215994e0308278f0882c','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-18-111853_create_players','2026-12-27T04:53:21.743','2026-12-27T04:53:21.748','ba8bdbbd36e7023b57b40ce3fdf12308a53c60f76a76f66840c5f561b324d1a6','9f303ee8f30fcac4ed779d0211737e3d082199c867761e6628f38bdc3ec94091','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-18-111854_add_audio_output_id_to_players','2026-12-27T04:53:21.752','2026-12-27T04:53:21.759','0b5df171328f1488d6b1d8405a91f370ef6dfcb66521391d6dc1f867336251c4','19b8e0643e0f9f5bf0eeae464e72b9985d5a917f21d1c9cc588825bd8cfdf1f6','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-18-111855_create_audio_zones','2026-12-27T04:53:21.762','2026-12-27T04:53:21.767','888cff4beca2cc1ddbe852ca2a0f90b225fd426b45dbd173f458cc33f8cc574b','a62c9735eeefc22ee834956476136f2cd937983d65a3c387d2cf5d87c369e1e5','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-18-111856_create_audio_zone_players','2026-12-27T04:53:21.770','2026-12-27T04:53:21.776','c881f6164ee1efee3b29889165300eea44a49492899bbfdfbb6ca91d30a9bdf5','2f71c1d34aee098a265b79cc79c27032a4943146f54740d14df8a2261d965a1f','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-21-130720_set_journal_mode_to_wal','2026-12-27T04:53:21.779','2026-12-27T04:53:21.784','03ae03f6181900a4b515a4f92437ecc1cd465fa110c08035b77e0bd77ceed610','5f590945053f99208def66633035b1d9d61b3ec49b95719044cafd0bb8bfd4dd','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-25-155500_add_client_access_tokens','2026-12-27T04:53:21.786','2026-12-27T04:53:21.788','867013a45715e3031de436b0afbf871d6934b9749613268d30b3fc8b133b7d54','a5e1cc0d0996b1e3566c4485b9cf4cfe1cc9a3c358208c2f8da84efa5c8cd4c9','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2024-09-25-155501_add_magic_tokens','2026-12-27T04:53:21.790','2026-12-27T04:53:21.792','d25eb52fa74f1a7b8ce37777b8c65550e33beca77213925fc629f3e42d9384c3','0bcddf21217c6edbd6b3785fca40eef75988f6630eb98e8e9bc5414d16fe565f','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-04-160000_add_available_to_players','2026-12-27T04:53:21.794','2026-12-27T04:53:21.796','1b650cd8f42e5e756c9415621de6bf26c5f5823f3c8c7632ae1143f079ac613b','02eb3213df964667647a7e875abda7f7f3d8951afc499b05452caa0e4827bd69','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-120000_create_tunnel_settings','2026-12-27T04:53:21.799','2026-12-27T04:53:21.802','2f9d44674d54a6af0b372b2ac89d77d5c2b28e3bbc86a52182a292e40afeacdf','9359b628226d5e6f5264800b75f27e4b9afde2219eb4d2d12c8164d708772c78','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-05-180000_create_device_auth','2026-12-27T04:53:21.804','2026-12-27T04:53:21.811','3289da81f131a241d8d112f8ea96e72d3d0ec18afea9e6e750e1361d8f982c18','c0eb948de98f0898b49f600638ded2149b43372d275d80ec3460f2d98614f876','completed',NULL);
INSERT INTO __moosicbox_schema_migrations VALUES('2026-12-25-120000_add_host_to_client_access_tokens','2026-12-27T04:53:21.815','2026-12-27T04:53:21.818','9ce566966b7637b811cfef28b8a1019635bed081407c6a97ac1dfcda818debc6','eacdaef83e2867bc3daebbcdc0b991778ad9656084cd7c5014ba0a3cac6cf816','completed',NULL);
CREATE TABLE identity (
    `id` VARCHAR(128) PRIMARY KEY NOT NULL
);
CREATE TABLE profiles (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `name` VARCHAR(128) NOT NULL
);
CREATE TABLE connections (
    id TEXT PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE players (
    id INTEGER PRIMARY KEY NOT NULL,
    connection_id TEXT NOT NULL,
    name TEXT NOT NULL,
    playing INTEGER NOT NULL DEFAULT 0,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')), audio_output_id VARCHAR(128) NOT NULL, available INTEGER NOT NULL DEFAULT 1,
    FOREIGN KEY (connection_id) REFERENCES connections(id)
);
CREATE TABLE audio_zones (
    id INTEGER PRIMARY KEY NOT NULL,
    name TEXT NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE audio_zone_players (
    audio_zone_id INTEGER NOT NULL,
    player_id INTEGER NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE client_access_tokens (
    token VARCHAR(64) PRIMARY KEY NOT NULL,
    client_id VARCHAR(64) NOT NULL,
    expires TEXT DEFAULT NULL,
    created TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
, host TEXT DEFAULT NULL);
CREATE TABLE magic_tokens (
    magic_token VARCHAR(64) PRIMARY KEY NOT NULL,
    client_id VARCHAR(64) NOT NULL,
    access_token VARCHAR(64) NOT NULL,
    expires TEXT DEFAULT NULL,
    created TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE tunnel_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `enabled` INTEGER DEFAULT NULL,
    `server_url` TEXT DEFAULT NULL,
    `updated` TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now'))
);
CREATE TABLE auth_signing_keys (
    `id` TEXT PRIMARY KEY NOT NULL,
    `secret_key` TEXT NOT NULL,
    `created` INTEGER NOT NULL
);
CREATE TABLE auth_devices (
    `id` TEXT PRIMARY KEY NOT NULL,
    `name` TEXT NOT NULL,
    `owner` INTEGER NOT NULL DEFAULT 0,
    `created` INTEGER NOT NULL,
    `last_used` INTEGER NOT NULL,
    `revoked` INTEGER DEFAULT NULL
);
CREATE TABLE auth_refresh_tokens (
    `token_hash` TEXT PRIMARY KEY NOT NULL,
    `device_id` TEXT NOT NULL,
    `created` INTEGER NOT NULL,
    `expires` INTEGER NOT NULL,
    `used` INTEGER DEFAULT NULL
);
CREATE TABLE auth_settings (
    `id` INTEGER PRIMARY KEY NOT NULL,
    `require_sign_in` INTEGER NOT NULL DEFAULT 0
);
CREATE UNIQUE INDEX ux_audio_zone_players_props ON audio_zone_players(
    audio_zone_id,
    player_id
);
CREATE INDEX auth_refresh_tokens_device_id ON auth_refresh_tokens (`device_id`);
COMMIT;
