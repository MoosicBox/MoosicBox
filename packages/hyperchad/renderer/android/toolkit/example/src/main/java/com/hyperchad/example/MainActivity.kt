package com.hyperchad.example

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import com.hyperchad.android.HyperChadSession
import com.hyperchad.android.HyperChadView
import com.hyperchad.compose.HyperChad

/**
 * The HyperChad mobile example with the toolkit the launch picks: the Views
 * toolkit, or with `--es toolkit compose` the Compose toolkit. The app, its
 * Rust library, is the same.
 */
class MainActivity : ComponentActivity() {
    private var view: HyperChadView? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        System.loadLibrary("hyperchad_mobile_example")
        if (intent.getStringExtra("toolkit") == "compose") {
            val session = HyperChadSession(this)
            setContent {
                HyperChad(session, onTitle = { title = it ?: "HyperChad" })
            }
        } else {
            val view = HyperChadView(this)
            this.view = view
            view.onTitle = { title = it ?: "HyperChad" }
            setContentView(view)
            view.start()
            // Back goes back a page; on the first page it leaves the app.
            view.handleBack(this)
        }
    }

    override fun onDestroy() {
        view?.stop()
        super.onDestroy()
    }
}
