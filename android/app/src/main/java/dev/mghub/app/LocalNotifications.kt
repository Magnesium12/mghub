package dev.mghub.app

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Build
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import uniffi.mghub_ffi.NotificationInfo

/**
 * Local receiver-side notifications: forwarded app notifications and action
 * fallbacks (URL / remote lock unavailable). Clipboard and find alerts have
 * their own channels/files; each receiver path stays independent.
 */
object LocalNotifications {
    private const val CHANNEL_FORWARD = "notifications"
    private const val CHANNEL_ACTIONS = "actions"
    private const val ID_FORWARD = 3
    private const val ID_URL = 4
    private const val ID_LOCK = 5

    fun ensureChannels(context: Context) {
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_FORWARD,
                "Forwarded notifications",
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply { description = "Notifications forwarded from paired devices" },
        )
        manager.createNotificationChannel(
            NotificationChannel(
                CHANNEL_ACTIONS,
                "Remote actions",
                NotificationManager.IMPORTANCE_DEFAULT,
            ).apply { description = "URL and lock requests needing attention" },
        )
    }

    /** Post a notification forwarded by a paired device. */
    fun notifyForwarded(context: Context, info: NotificationInfo) {
        if (!canPost(context)) return
        val preview = previewText(
            if (info.body.isBlank()) info.title else info.body,
        )
        val title = if (info.title.isBlank()) info.appName else "${info.appName}: ${info.title}"
        val notification = NotificationCompat.Builder(context, CHANNEL_FORWARD)
            .setSmallIcon(android.R.drawable.ic_dialog_info)
            .setContentTitle(title)
            .setContentText(preview)
            .setStyle(NotificationCompat.BigTextStyle().bigText(preview))
            .setSubText("From ${info.peerName}")
            .setAutoCancel(true)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .build()
        NotificationManagerCompat.from(context).notify(ID_FORWARD, notification)
    }

    /** Tell the user remote lock needs the accessibility service enabled. */
    fun notifyLockUnavailable(context: Context) {
        if (!canPost(context)) return
        val intent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(MainActivity.EXTRA_OPEN_ACCESSIBILITY, true)
        }
        val pending = PendingIntent.getActivity(
            context,
            ID_LOCK,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, CHANNEL_ACTIONS)
            .setSmallIcon(android.R.drawable.stat_sys_warning)
            .setContentTitle("Remote lock unavailable")
            .setContentText("Enable the mghub accessibility service to allow remote locking")
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .build()
        NotificationManagerCompat.from(context).notify(ID_LOCK, notification)
    }

    /** Fallback when Android blocks a background `ACTION_VIEW` launch. */
    fun notifyUrlFallback(context: Context, url: String, peerName: String) {
        if (!canPost(context)) return
        val intent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(MainActivity.EXTRA_OPEN_URL, url)
        }
        val pending = PendingIntent.getActivity(
            context,
            ID_URL,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, CHANNEL_ACTIONS)
            .setSmallIcon(android.R.drawable.ic_menu_view)
            .setContentTitle("Open link from $peerName")
            .setContentText(previewText(url))
            .setStyle(NotificationCompat.BigTextStyle().bigText(url))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .build()
        NotificationManagerCompat.from(context).notify(ID_URL, notification)
    }

    private fun canPost(context: Context): Boolean =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED

    private fun previewText(text: String): String {
        val collapsed = text.replace(Regex("\\s+"), " ").trim()
        return if (collapsed.length > UiConfig.CLIPBOARD_PREVIEW_LENGTH) {
            collapsed.take(UiConfig.CLIPBOARD_PREVIEW_LENGTH - 1) + "…"
        } else {
            collapsed
        }
    }
}
