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
import uniffi.mghub_ffi.ClipboardInfo

/**
 * Local notification for received clipboard text. Android 10+ blocks
 * background clipboard writes, so tapping the notification opens the activity
 * in the foreground, which can paste into the system clipboard safely.
 */
object ClipboardNotifications {
    private const val CHANNEL_ID = "clipboard"
    private const val NOTIFICATION_ID = 2

    fun ensureChannel(context: Context) {
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Clipboard sync",
            NotificationManager.IMPORTANCE_DEFAULT,
        ).apply {
            description = "Clipboard text received from paired devices"
        }
        manager.createNotificationChannel(channel)
    }

    fun notifyReceived(context: Context, info: ClipboardInfo) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.POST_NOTIFICATIONS,
            ) != PackageManager.PERMISSION_GRANTED
        ) {
            return
        }

        val preview = previewText(info.text)
        val intent = Intent(context, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(MainActivity.EXTRA_CLIPBOARD_TEXT, info.text)
            putExtra(MainActivity.EXTRA_CLIPBOARD_PEER, info.peerName)
        }
        val pending = PendingIntent.getActivity(
            context,
            NOTIFICATION_ID,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(context, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.ic_menu_edit)
            .setContentTitle("Clipboard from ${info.peerName}")
            .setContentText(preview)
            .setStyle(NotificationCompat.BigTextStyle().bigText(preview))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setPriority(NotificationCompat.PRIORITY_DEFAULT)
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .build()
        NotificationManagerCompat.from(context).notify(NOTIFICATION_ID, notification)
    }

    private fun previewText(text: String): String {
        val collapsed = text.replace(Regex("\\s+"), " ").trim()
        return if (collapsed.length > UiConfig.CLIPBOARD_PREVIEW_LENGTH) {
            collapsed.take(UiConfig.CLIPBOARD_PREVIEW_LENGTH - 1) + "…"
        } else {
            collapsed
        }
    }
}
