package com.moosicbox.mobile

import android.Manifest
import android.app.Activity
import android.content.ComponentName
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import androidx.media3.session.MediaController
import androidx.media3.session.SessionToken
import com.google.common.util.concurrent.ListenableFuture
import com.hyperchad.android.HyperChadView

/** MoosicBox, shown with HyperChad's Android Views toolkit. */
class MainActivity : Activity() {
    private lateinit var view: HyperChadView
    private var controller: ListenableFuture<MediaController>? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        System.loadLibrary("moosicbox_app_mobile")
        // Playback reaches the media notification and the lock screen.
        MoosicBoxMedia.attach()
        // Connecting to the playback service starts its media session, which
        // stays while the app runs (playback goes on in the background).
        val token = SessionToken(this, ComponentName(this, PlaybackService::class.java))
        controller = MediaController.Builder(this, token).buildAsync()
        if (Build.VERSION.SDK_INT >= 33 &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), 0)
        }
        view = HyperChadView(this)
        view.onTitle = { title = it ?: "MoosicBox" }
        setContentView(view)
        view.start()
        // Back goes back a page; on the first page it leaves the app.
        view.handleBack(this)
    }

    @Deprecated("Superseded by the back invoked callback on Android 13+")
    override fun onBackPressed() {
        if (!view.back()) super.onBackPressed()
    }

    override fun onDestroy() {
        controller?.let { MediaController.releaseFuture(it) }
        controller = null
        view.stop()
        super.onDestroy()
    }
}
