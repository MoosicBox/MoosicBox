-- `players` is only in the config database now. With a foreign key to a table that doesn't exist,
-- SQLite refuses to change `active_players`, so no session could be deleted.
-- transactional
CREATE TABLE active_players_new (
    id INTEGER PRIMARY KEY NOT NULL,
    session_id INTEGER NOT NULL,
    player_id INTEGER NOT NULL,
    created TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    updated TEXT DEFAULT (strftime('%Y-%m-%dT%H:%M:%f', 'now')),
    FOREIGN KEY (session_id) REFERENCES sessions(id)
);
-- A row can have outlived its session, if that was deleted with foreign keys off
INSERT INTO active_players_new (id, session_id, player_id, created, updated)
SELECT id, session_id, player_id, created, updated FROM active_players
WHERE session_id IN (SELECT id FROM sessions);
DROP TABLE active_players;
ALTER TABLE active_players_new RENAME TO active_players;
