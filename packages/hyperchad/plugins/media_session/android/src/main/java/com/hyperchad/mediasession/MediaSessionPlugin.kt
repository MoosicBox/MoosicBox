package com.hyperchad.mediasession

import android.Manifest
import android.app.Activity
import android.content.ComponentName
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import com.hyperchad.platform.HyperChadPlugin
import com.hyperchad.platform.HyperChadPlugins
import org.json.JSONObject

/** An item in the queue, as `hyperchad_media_session::Item` sends it. */
data class Track(
    val id: String = "",
    val number: Int = 0,
    val title: String = "",
    val album: String = "",
    val artist: String = "",
    val artworkUrl: String? = null,
    val duration: Double = 0.0,
)

data class Playlist(val tracks: List<Track> = listOf())

/** What the app plays, as `hyperchad_media_session::Update` sends it: each field set only when it changed. */
data class State(
    val playing: Boolean? = null,
    val position: Long? = null,
    val seek: Double? = null,
    val volume: Double? = null,
    val playlist: Playlist? = null,
)

/**
 * The phone's media controls for a HyperChad app (`hyperchad_media_session`):
 * the media notification and the lock screen's, through a Media3 session in
 * [PlaybackService] whose player follows what the app plays. The controls'
 * commands go back to the app as events: `play`, `pause`, `next`, `previous`
 * and `seek` (seconds).
 */
class MediaSessionPlugin : HyperChadPlugin {
    override val name = NAME

    private var controller: ListenableFuture<MediaController>? = null

    override fun onMessage(method: String, payload: String) {
        if (method != "update") {
            Log.w(NAME, "unknown message $method")
            return
        }
        val state = try {
            parse(JSONObject(payload))
        } catch (e: Exception) {
            Log.e(NAME, "bad state: $e")
            return
        }
        current = State(
            playing = state.playing ?: current.playing,
            position = state.position ?: current.position,
            seek = state.seek ?: current.seek,
            volume = state.volume ?: current.volume,
            playlist = state.playlist ?: current.playlist,
        )
        onState(state)
    }

    override fun onActivityCreated(activity: Activity) {
        if (Build.VERSION.SDK_INT >= 33 &&
            activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            activity.requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        }
        // Connecting to the playback service starts its media session, which
        // stays while the app runs (playback goes on in the background).
        if (controller == null) {
            val token = SessionToken(activity, ComponentName(activity, PlaybackService::class.java))
            controller = MediaController.Builder(activity, token).buildAsync()
        }
    }

    override fun onActivityDestroyed(activity: Activity) {
        if (activity.isFinishing) {
            controller?.let { MediaController.releaseFuture(it) }
            controller = null
        }
    }

    companion object {
        const val NAME = "media_session"

        /** Everything the app has sent so far: each update merged over the last. */
        private var current = State()

        /**
         * Called with each state the app sends; the player sets it. A new
         * player (the playback service restarted) first gets everything sent so far.
         */
        var onState: (State) -> Unit = {}
            set(value) {
                field = value
                if (current.playlist != null) value(current)
            }

        /** Sends the app a command from the media controls. */
        fun command(event: String, payload: String = "null") {
            HyperChadPlugins.emit(NAME, event, payload)
        }

        private fun parse(json: JSONObject): State {
            fun JSONObject.longOrNull(name: String) = if (isNull(name)) null else getLong(name)
            fun JSONObject.doubleOrNull(name: String) = if (isNull(name)) null else getDouble(name)
            fun JSONObject.stringOrNull(name: String) = if (isNull(name)) null else getString(name)
            val playlist = if (json.isNull("queue")) null else {
                val tracks = json.getJSONArray("queue")
                Playlist(
                    (0 until tracks.length()).map { i ->
                        val track = tracks.getJSONObject(i)
                        Track(
                            id = track.getString("id"),
                            number = track.optInt("number"),
                            title = track.optString("title"),
                            album = track.optString("album"),
                            artist = track.optString("artist"),
                            artworkUrl = track.stringOrNull("artworkUrl"),
                            duration = track.optDouble("duration", 0.0),
                        )
                    },
                )
            }
            return State(
                playing = if (json.isNull("playing")) null else json.getBoolean("playing"),
                position = json.longOrNull("position"),
                seek = json.doubleOrNull("seek"),
                volume = json.doubleOrNull("volume"),
                playlist = playlist,
            )
        }
    }
}
