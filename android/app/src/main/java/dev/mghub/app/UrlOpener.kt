package dev.mghub.app

import android.content.Context
import android.content.Intent
import android.net.Uri

/** Platform adapter for validated peer open-URL requests. */
object UrlOpener {
    fun openOrNotify(context: Context, url: String, peerName: String) {
        val app = context.applicationContext
        try {
            val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
            }
            app.startActivity(intent)
        } catch (t: Throwable) {
            // Background activity starts can be blocked; let the user tap.
            LocalNotifications.notifyUrlFallback(app, url, peerName)
        }
    }
}
