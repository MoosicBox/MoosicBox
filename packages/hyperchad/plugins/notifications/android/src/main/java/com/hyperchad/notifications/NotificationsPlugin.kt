package com.hyperchad.notifications

import android.Manifest
import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.Log
import com.hyperchad.platform.HyperChadPlugin
import com.hyperchad.platform.HyperChadPlugins
import org.json.JSONObject

/**
 * Notifications for a HyperChad app (`hyperchad_notifications`): channels,
 * notifications whose taps open the app's pages, the permission to show them,
 * and the [PushProvider]s that bring the app's server's messages.
 *
 * Events go to the app's Rust once it listens (the tap that started the app
 * waits for it): `permission`, `registered`, `registrationFailed`, `message`
 * and `opened`.
 *
 * Showing a page clears the notifications that open it, and a pushed message
 * whose data has `clear` clears the notification with that id instead of
 * showing anything.
 */
class NotificationsPlugin : HyperChadPlugin {
    override val name = NAME

    override fun onAttach(context: Context) {
        Companion.context = context.applicationContext
    }

    override fun onMessage(method: String, payload: String) {
        val context = context ?: return
        try {
            when (method) {
                "listen" -> listen()
                "defineChannel" -> defineChannel(context, JSONObject(payload))
                "show" -> show(context, JSONObject(payload).toNotification())
                "cancel" -> manager(context).cancel(JSONObject("{\"id\":$payload}").getString("id"), 0)
                "cancelAll" -> manager(context).cancelAll()
                "requestPermission" -> requestPermission(context)
                "showWhileOpen" -> showWhileOpen = payload.trim() == "true"
                "clearOnPageShown" -> clearOnPageShown = payload.trim() == "true"
                "registerPush" -> providers.values.forEach { it.register(context) }
                "unregisterPush" -> providers.values.forEach { it.unregister(context) }
                else -> Log.w(NAME, "unknown message $method")
            }
        } catch (e: Exception) {
            Log.e(NAME, "$method: $e")
        }
    }

    override fun onPageShown(page: String) {
        val context = context ?: return
        if (clearOnPageShown) clearPage(context, page)
    }

    override fun onActivityCreated(activity: Activity) = opened(activity.intent)

    override fun onNewIntent(activity: Activity, intent: Intent) = opened(intent)

    override fun onActivityStarted(activity: Activity) {
        started++
        // The user may have changed the permission in the system's settings.
        context?.let { reportPermission(it, onlyChanges = true) }
    }

    override fun onActivityStopped(activity: Activity) {
        started--
    }

    /** A notification's fields, as `hyperchad_notifications::Notification` sends them or a pushed message's data has them. */
    data class Shown(
        val id: String,
        val title: String,
        val body: String? = null,
        val page: String? = null,
        val channel: String? = null,
        val group: String? = null,
        val data: Map<String, String> = mapOf(),
    )

    companion object {
        const val NAME = "notifications"
        private const val DEFAULT_CHANNEL = "default"
        private const val EXTRA_ID = "com.hyperchad.notifications.id"
        private const val EXTRA_DATA = "com.hyperchad.notifications.data"
        private const val EXTRA_PAGE = "com.hyperchad.notifications.page"

        /** The data key of a pushed message that clears a notification: its id. */
        const val CLEAR = "clear"

        private val main = Handler(Looper.getMainLooper())
        private var context: Context? = null
        private val providers = linkedMapOf<String, PushProvider>()
        private var listening = false
        private val waiting = mutableListOf<Pair<String, String>>()
        private var showWhileOpen = true
        private var clearOnPageShown = true
        private var started = 0
        private var granted: Boolean? = null

        /** Adds a push provider; provider plugins call it when they attach. */
        fun addProvider(provider: PushProvider) {
            providers[provider.name] = provider
        }

        /** A provider registered the device with [token]. */
        fun registered(provider: String, token: String) =
            emit("registered", JSONObject().put("provider", provider).put("token", token).toString())

        /** A provider couldn't register the device. */
        fun registrationFailed(provider: String, error: String) =
            emit("registrationFailed", JSONObject().put("provider", provider).put("error", error).toString())

        /**
         * A message [provider] received, on any thread, perhaps in a process
         * Android started just for it. A message whose data has [CLEAR]
         * clears the notification with that id; one with a `title` shows as a
         * notification (unless the app is open and doesn't want that). The
         * app gets it as a `message` event if it runs.
         */
        fun deliver(context: Context, provider: String, data: Map<String, String>) {
            main.post {
                val title = data["title"]
                val clear = data[CLEAR]
                if (clear != null) {
                    manager(context).cancel(clear, 0)
                } else if (title != null && (started == 0 || showWhileOpen)) {
                    show(
                        context.applicationContext,
                        Shown(
                            id = data["id"] ?: data.hashCode().toString(),
                            title = title,
                            body = data["body"],
                            page = data["page"],
                            channel = data["channel"],
                            group = data["group"],
                            data = data,
                        ),
                    )
                }
                val json = JSONObject()
                data.forEach { (key, value) -> json.put(key, value) }
                emit("message", JSONObject().put("provider", provider).put("data", json).toString())
            }
        }

        internal fun permissionAnswered(context: Context) = reportPermission(context, onlyChanges = false)

        private fun listen() {
            listening = true
            waiting.forEach { (event, payload) -> HyperChadPlugins.emit(NAME, event, payload) }
            waiting.clear()
        }

        private fun emit(event: String, payload: String) {
            main.post {
                when {
                    // A process started for a pushed message has no app to tell.
                    !HyperChadPlugins.isAttached -> {}
                    listening -> HyperChadPlugins.emit(NAME, event, payload)
                    else -> waiting += event to payload
                }
            }
        }

        private fun manager(context: Context) =
            context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager

        private fun importance(name: String?) = when (name) {
            "min" -> NotificationManager.IMPORTANCE_MIN
            "low" -> NotificationManager.IMPORTANCE_LOW
            "high" -> NotificationManager.IMPORTANCE_HIGH
            else -> NotificationManager.IMPORTANCE_DEFAULT
        }

        private fun defineChannel(context: Context, json: JSONObject) {
            val channel = NotificationChannel(
                json.getString("id"),
                json.getString("name"),
                importance(json.optString("importance")),
            )
            json.stringOrNull("description")?.let { channel.description = it }
            manager(context).createNotificationChannel(channel)
        }

        private fun show(context: Context, shown: Shown) {
            val manager = manager(context)
            val channel = shown.channel?.takeIf { manager.getNotificationChannel(it) != null } ?: run {
                if (manager.getNotificationChannel(DEFAULT_CHANNEL) == null) {
                    manager.createNotificationChannel(
                        NotificationChannel(DEFAULT_CHANNEL, "Notifications", NotificationManager.IMPORTANCE_DEFAULT),
                    )
                }
                DEFAULT_CHANNEL
            }
            val data = JSONObject()
            shown.data.forEach { (key, value) -> data.put(key, value) }
            val intent = (
                shown.page?.let { HyperChadPlugins.pageIntent(context, it) }
                    ?: context.packageManager.getLaunchIntentForPackage(context.packageName)
                    ?: Intent()
                )
                .putExtra(EXTRA_ID, shown.id)
                .putExtra(EXTRA_DATA, data.toString())
            // A request code per notification keeps each tap's extras its own.
            val tap = PendingIntent.getActivity(
                context,
                shown.id.hashCode(),
                intent,
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
            val builder = Notification.Builder(context, channel)
                .setSmallIcon(smallIcon(context))
                .setContentTitle(shown.title)
                .setContentIntent(tap)
                .setAutoCancel(true)
            shown.body?.let {
                builder.setContentText(it)
                builder.setStyle(Notification.BigTextStyle().bigText(it))
            }
            shown.group?.let { builder.setGroup(it) }
            shown.page?.let { builder.addExtras(Bundle().apply { putString(EXTRA_PAGE, it) }) }
            try {
                manager.notify(shown.id, 0, builder.build())
            } catch (e: SecurityException) {
                Log.w(NAME, "not allowed to show notifications: $e")
            }
        }

        /** Clears the notifications that open [page], which the app now shows. */
        private fun clearPage(context: Context, page: String) {
            val manager = manager(context)
            val shown = path(page)
            manager.activeNotifications
                .filter { it.notification.extras.getString(EXTRA_PAGE)?.let(::path) == shown }
                .forEach { manager.cancel(it.tag, it.id) }
        }

        /** A page's path, for comparing pages: without its query, fragment or a trailing slash. */
        private fun path(page: String) =
            page.substringBefore('#').substringBefore('?').trimEnd('/').ifEmpty { "/" }

        /** The app's `ic_notification` drawable (white on transparent), or its launcher icon. */
        private fun smallIcon(context: Context): Int {
            val own = context.resources.getIdentifier("ic_notification", "drawable", context.packageName)
            return if (own != 0) own else context.applicationInfo.icon
        }

        private fun requestPermission(context: Context) {
            if (Build.VERSION.SDK_INT >= 33 &&
                context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
            ) {
                context.startActivity(
                    Intent(context, PermissionActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK),
                )
            } else {
                reportPermission(context, onlyChanges = false)
            }
        }

        private fun reportPermission(context: Context, onlyChanges: Boolean) {
            val now = manager(context).areNotificationsEnabled()
            if (onlyChanges && (granted == null || granted == now)) {
                granted = granted ?: now
                return
            }
            granted = now
            emit("permission", JSONObject().put("granted", now).toString())
        }

        /** Tells the app about a tap on one of its notifications, if [intent] is one. */
        private fun opened(intent: Intent?) {
            val id = intent?.getStringExtra(EXTRA_ID) ?: return
            val payload = JSONObject().put("id", id)
            HyperChadPlugins.page(intent)?.let { payload.put("page", it) }
            intent.getStringExtra(EXTRA_DATA)?.let { payload.put("data", JSONObject(it)) }
            // Only once, though the activity may be recreated with this intent.
            intent.removeExtra(EXTRA_ID)
            emit("opened", payload.toString())
        }

        private fun JSONObject.stringOrNull(name: String) = if (isNull(name)) null else optString(name)

        private fun JSONObject.toNotification(): Shown {
            val data = optJSONObject("data")
            return Shown(
                id = getString("id"),
                title = getString("title"),
                body = stringOrNull("body"),
                page = stringOrNull("page"),
                channel = stringOrNull("channel"),
                group = stringOrNull("group"),
                data = data?.keys()?.asSequence()?.associateWith { data.getString(it) } ?: mapOf(),
            )
        }
    }
}
