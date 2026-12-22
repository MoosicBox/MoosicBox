package com.moosicbox.mobile

import android.util.Log
import org.json.JSONObject

data class Track(
    val id: String = "",
    val number: Int = 0,
    val title: String = "",
    val album: String = "",
    val albumCover: String? = null,
    val artist: String = "",
    val duration: Double = 0.0,
)

data class Playlist(val tracks: List<Track> = listOf())

data class State(
    val playing: Boolean? = null,
    val position: Long? = null,
    val seek: Double? = null,
    val volume: Double? = null,
    val playlist: Playlist? = null,
)

data class MediaEvent(
    val play: Boolean? = null,
    val nextTrack: Boolean? = null,
    val prevTrack: Boolean? = null,
    val seek: Double? = null,
)

/**
 * The bridge between the app's player (in Rust) and the phone's media
 * controls (the playback service's media session: the notification and the
 * lock screen).
 */
object MoosicBoxMedia {
    /** Everything the app has sent so far: each update merged over the last. */
    private var current = State()

    /**
     * Called with each playback state the app sends; the player sets it. A new
     * player (the playback service restarted) first gets everything sent so far.
     */
    var onState: (State) -> Unit = {}
        set(value) {
            field = value
            if (current.playlist != null) value(current)
        }

    /** Lets the app send its playback state here. Call once its library is loaded. */
    @JvmStatic external fun attach()

    /** A command from the media controls; see [sendMediaEvent]. */
    @JvmStatic private external fun mediaEvent(play: Int, nextTrack: Boolean, prevTrack: Boolean, seek: Double)

    /** Sends the app a command from the media controls. */
    fun sendMediaEvent(event: MediaEvent) {
        mediaEvent(
            when (event.play) { true -> 1; false -> 0; null -> -1 },
            event.nextTrack == true,
            event.prevTrack == true,
            event.seek ?: Double.NaN,
        )
    }

    /** The app's playback state, as JSON; from its player, on any thread. */
    @JvmStatic
    fun updateState(json: String) {
        val state = try {
            parse(JSONObject(json))
        } catch (e: Exception) {
            Log.e("MoosicBoxMedia", "bad state: $e")
            return
        }
        android.os.Handler(android.os.Looper.getMainLooper()).post {
            current = State(
                playing = state.playing ?: current.playing,
                position = state.position ?: current.position,
                seek = state.seek ?: current.seek,
                volume = state.volume ?: current.volume,
                playlist = state.playlist ?: current.playlist,
            )
            onState(state)
        }
    }

    private fun parse(json: JSONObject): State {
        fun JSONObject.optLongOrNull(name: String) = if (isNull(name)) null else getLong(name)
        fun JSONObject.optDoubleOrNull(name: String) = if (isNull(name)) null else getDouble(name)
        fun JSONObject.optStringOrNull(name: String) = if (isNull(name)) null else getString(name)
        val playlist = if (json.isNull("playlist")) null else {
            val tracks = json.getJSONObject("playlist").getJSONArray("tracks")
            Playlist(
                (0 until tracks.length()).map { i ->
                    val track = tracks.getJSONObject(i)
                    Track(
                        id = track.getString("id"),
                        number = track.optInt("number"),
                        title = track.optString("title"),
                        album = track.optString("album"),
                        albumCover = track.optStringOrNull("albumCover"),
                        artist = track.optString("artist"),
                        duration = track.optDouble("duration", 0.0),
                    )
                },
            )
        }
        return State(
            playing = if (json.isNull("playing")) null else json.getBoolean("playing"),
            position = json.optLongOrNull("position"),
            seek = json.optDoubleOrNull("seek"),
            volume = json.optDoubleOrNull("volume"),
            playlist = playlist,
        )
    }
}
