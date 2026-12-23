package com.hyperchad.notifications.fcm

import android.content.Context
import com.google.firebase.FirebaseApp
import com.google.firebase.messaging.FirebaseMessaging
import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage
import com.hyperchad.notifications.NotificationsPlugin
import com.hyperchad.notifications.PushProvider
import com.hyperchad.platform.HyperChadPlugin

/**
 * Firebase Cloud Messaging as a [PushProvider] (`hyperchad_notifications_fcm`).
 * Firebase starts from the app's string resources (`google_app_id`, …),
 * as with `google-services.json`, so it works in a process Android starts
 * just to deliver a message.
 */
class FcmPlugin : HyperChadPlugin, PushProvider {
    override val name = PROVIDER

    override fun onAttach(context: Context) {
        NotificationsPlugin.addProvider(this)
    }

    override fun register(context: Context) {
        if (!configured(context)) return
        FirebaseMessaging.getInstance().token.addOnCompleteListener { task ->
            if (task.isSuccessful && task.result != null) {
                NotificationsPlugin.registered(PROVIDER, task.result)
            } else {
                NotificationsPlugin.registrationFailed(PROVIDER, task.exception?.toString() ?: "no token")
            }
        }
    }

    override fun unregister(context: Context) {
        if (FirebaseApp.getApps(context).isNotEmpty()) {
            FirebaseMessaging.getInstance().deleteToken()
        }
    }

    private fun configured(context: Context): Boolean {
        if (FirebaseApp.getApps(context).isNotEmpty() || FirebaseApp.initializeApp(context) != null) {
            return true
        }
        NotificationsPlugin.registrationFailed(
            PROVIDER,
            "Firebase isn't configured: set google_app_id and the rest in the app's android.strings",
        )
        return false
    }

    companion object {
        const val PROVIDER = "fcm"
    }
}

/** Firebase's messages and new tokens, handed to the notifications plugin. */
class FcmService : FirebaseMessagingService() {
    override fun onNewToken(token: String) {
        NotificationsPlugin.registered(FcmPlugin.PROVIDER, token)
    }

    override fun onMessageReceived(message: RemoteMessage) {
        val data = message.data.toMutableMap()
        // A notification message (rather than data only) arriving while the
        // app runs: its title and body are the notification's.
        message.notification?.let { notification ->
            notification.title?.let { data.putIfAbsent("title", it) }
            notification.body?.let { data.putIfAbsent("body", it) }
        }
        NotificationsPlugin.deliver(applicationContext, FcmPlugin.PROVIDER, data)
    }
}
