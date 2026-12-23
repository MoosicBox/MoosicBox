package com.hyperchad.notifications

import android.Manifest
import android.app.Activity
import android.content.pm.PackageManager
import android.os.Bundle

/**
 * Asks for the notification permission (Android 13+) and hands the answer to
 * [NotificationsPlugin]: an invisible activity, as only an activity hears
 * the answer.
 */
class PermissionActivity : Activity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null) {
            requestPermissions(arrayOf(Manifest.permission.POST_NOTIFICATIONS), REQUEST)
        }
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        if (requestCode == REQUEST) {
            NotificationsPlugin.permissionAnswered(this)
        }
        finish()
    }

    private companion object {
        const val REQUEST = 1
    }
}
