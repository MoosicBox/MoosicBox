-- Whether the player's device currently has this output. Outputs that
-- disappear stay registered, so zones and choices that use them survive.
ALTER TABLE players ADD COLUMN available INTEGER NOT NULL DEFAULT 1;
