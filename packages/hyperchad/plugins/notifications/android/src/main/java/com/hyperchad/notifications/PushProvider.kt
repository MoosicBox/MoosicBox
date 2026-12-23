package com.hyperchad.notifications

import android.content.Context

/**
 * A push service the app's server can reach the device through, such as
 * Firebase Cloud Messaging (`hyperchad_notifications_fcm`). A provider plugin
 * adds itself with [NotificationsPlugin.addProvider] when it attaches, answers
 * [register] with [NotificationsPlugin.registered] (or
 * [NotificationsPlugin.registrationFailed]), and hands the messages it
 * receives to [NotificationsPlugin.deliver].
 */
interface PushProvider {
    /** The provider's name, as the server's backends know it (`fcm`, …). */
    val name: String

    /** Gets the device's registration, now and whenever it changes. */
    fun register(context: Context)

    /** Forgets the device's registration. */
    fun unregister(context: Context) {}
}
