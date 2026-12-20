package dev.mghub.app

import android.app.Notification
import android.service.notification.NotificationListenerService
import android.service.notification.StatusBarNotification
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.launch

/**
 * User-enabled notification listener that forwards posted notifications into
 * the core. The core applies the persisted per-app filter and per-peer
 * permissions; this service only extracts display fields.
 */
class NotificationForwarder : NotificationListenerService() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)

    override fun onNotificationPosted(sbn: StatusBarNotification?) {
        val posted = sbn ?: return
        val packageId = posted.packageName ?: return
        if (packageId == packageName) return
        val notification = posted.notification ?: return
        val flags = notification.flags
        // Ongoing/group-summary rows are noisy and usually duplicate other events.
        if (flags and Notification.FLAG_ONGOING_EVENT != 0) return
        if (flags and Notification.FLAG_GROUP_SUMMARY != 0) return

        val extras = notification.extras ?: return
        val title = extras.getCharSequence(Notification.EXTRA_TITLE)?.toString().orEmpty()
        val body = extras.getCharSequence(Notification.EXTRA_BIG_TEXT)?.toString()
            ?: extras.getCharSequence(Notification.EXTRA_TEXT)?.toString().orEmpty()
        if (title.isBlank() && body.isBlank()) return

        val node = HubService.node ?: return
        val appName = truncateUtf8(appLabel(packageId), AppConfig.NOTIFICATION_APP_NAME_MAX)
        val boundedTitle = truncateUtf8(title, AppConfig.NOTIFICATION_TITLE_MAX)
        val boundedBody = truncateUtf8(body, AppConfig.NOTIFICATION_BODY_MAX)
        scope.launch {
            runCatching {
                node.sendNotification(
                    packageId,
                    appName,
                    boundedTitle,
                    boundedBody,
                )
            }
        }
    }

    private fun appLabel(packageId: String): String =
        runCatching {
            val info = packageManager.getApplicationInfo(packageId, 0)
            packageManager.getApplicationLabel(info).toString()
        }.getOrDefault(packageId)

    override fun onDestroy() {
        scope.cancel()
        super.onDestroy()
    }
}
