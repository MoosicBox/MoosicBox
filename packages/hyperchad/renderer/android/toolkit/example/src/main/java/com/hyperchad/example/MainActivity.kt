package com.hyperchad.example

import android.app.Activity
import android.os.Bundle
import android.window.OnBackInvokedDispatcher
import com.hyperchad.android.HyperChadView

class MainActivity : Activity() {
    private lateinit var view: HyperChadView

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        System.loadLibrary("hyperchad_android_example")
        view = HyperChadView(this)
        view.onTitle = { title = it ?: "HyperChad" }
        setContentView(view)
        view.start()
        if (android.os.Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(OnBackInvokedDispatcher.PRIORITY_DEFAULT) {
                view.back()
            }
        }
    }

    @Deprecated("Superseded by the back invoked callback on Android 13+")
    override fun onBackPressed() {
        view.back()
    }

    override fun onDestroy() {
        view.stop()
        super.onDestroy()
    }
}
