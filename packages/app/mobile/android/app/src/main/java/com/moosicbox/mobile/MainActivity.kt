package com.moosicbox.mobile

import android.app.Activity
import android.os.Bundle
import com.hyperchad.android.HyperChadView

/** MoosicBox, shown with HyperChad's Android Views toolkit. */
class MainActivity : Activity() {
    private lateinit var view: HyperChadView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        System.loadLibrary("moosicbox_app_mobile")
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
        view.stop()
        super.onDestroy()
    }
}
