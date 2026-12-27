-- A session's zone is kept with the session. This table was only written when a session was
-- created, so it counts only for a session that doesn't say itself where it plays.
-- transactional
UPDATE sessions SET audio_zone_id = (
    SELECT audio_zone_sessions.audio_zone_id FROM audio_zone_sessions
    WHERE audio_zone_sessions.session_id = sessions.id
    ORDER BY audio_zone_sessions.created DESC
    LIMIT 1
)
WHERE audio_zone_id IS NULL AND (playback_target IS NULL OR playback_target = 'AUDIO_ZONE');
UPDATE sessions SET playback_target = 'AUDIO_ZONE'
WHERE playback_target IS NULL AND audio_zone_id IS NOT NULL;
-- One that plays to a connection's output kept the zone it was in before
UPDATE sessions SET audio_zone_id = NULL WHERE playback_target = 'CONNECTION_OUTPUT';

DROP INDEX IF EXISTS ux_audio_zone_sessions_props;
DROP TABLE IF EXISTS audio_zone_sessions;
