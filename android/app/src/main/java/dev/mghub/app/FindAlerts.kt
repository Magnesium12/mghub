package dev.mghub.app

import android.Manifest
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.Ringtone
import android.media.RingtoneManager
import android.os.Build
import android.os.VibrationEffect
import android.os.Vibrator
import android.os.VibratorManager
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow

/**
 * Find/ring adapter: a full-screen notification launches the alert activity,
 * which loops the alarm ringtone and vibration until the user taps Stop.
 */
object FindAlerts {
    private const val CHANNEL_FIND = "find"
    private const val NOTIFICATION_ID = 6

    private val _activePeer = MutableStateFlow<String?>(null)
    /** Peer name currently ringing, or null when idle; observed by Compose. */
    val activePeer: StateFlow<String?> = _activePeer

    private var ringtone: Ringtone? = null
    private var vibrator: Vibrator? = null
    private var contextRef: Context? = null

    fun ensureChannel(context: Context) {
        val manager = context.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_FIND,
            "Find my device",
            NotificationManager.IMPORTANCE_HIGH,
        ).apply {
            description = "Full-screen alerts when a paired device rings this one"
            setShowBadge(true)
        }
        manager.createNotificationChannel(channel)
    }

    /** Post a high-priority full-screen alert notification for the find request. */
    fun notifyIncoming(context: Context, peerName: String) {
        val app = context.applicationContext
        ensureChannel(app)
        if (!canPost(app)) return
        val intent = Intent(app, MainActivity::class.java).apply {
            flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            putExtra(MainActivity.EXTRA_FIND_PEER, peerName)
        }
        val pending = PendingIntent.getActivity(
            app,
            NOTIFICATION_ID,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val notification = NotificationCompat.Builder(app, CHANNEL_FIND)
            .setSmallIcon(android.R.drawable.ic_lock_idle_alarm)
            .setContentTitle("$peerName is looking for this device")
            .setContentText("Tap to stop ringing")
            .setPriority(NotificationCompat.PRIORITY_MAX)
            .setCategory(NotificationCompat.CATEGORY_ALARM)
            .setFullScreenIntent(pending, true)
            .setContentIntent(pending)
            .setOngoing(true)
            .setAutoCancel(false)
            .build()
        NotificationManagerCompat.from(app).notify(NOTIFICATION_ID, notification)
    }

    /** Start (or refresh) the ringtone + vibration and show the alert screen. */
    fun trigger(context: Context, peerName: String) {
        val app = context.applicationContext
        contextRef = app
        _activePeer.value = peerName
        val manager = app.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        manager.cancel(NOTIFICATION_ID)
        if (ringtone == null) {
            val uri = RingtoneManager.getDefaultUri(RingtoneManager.TYPE_ALARM)
                ?: RingtoneManager.getDefaultUri(RingtoneManager.TYPE_RINGTONE)
            val alarm = RingtoneManager.getRingtone(app, uri)
            alarm.isLooping = true
            alarm.play()
            ringtone = alarm
        }
        if (vibrator == null) {
            val deviceVibrator = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                val vm = app.getSystemService(Context.VIBRATOR_MANAGER_SERVICE) as? VibratorManager
                vm?.defaultVibrator
            } else {
                @Suppress("DEPRECATION")
                app.getSystemService(Context.VIBRATOR_SERVICE) as? Vibrator
            }
            if (deviceVibrator != null && app.checkSelfPermission(Manifest.permission.VIBRATE) == PackageManager.PERMISSION_GRANTED) {
                val pattern = longArrayOf(0, 800, 400, 800)
                deviceVibrator.vibrate(VibrationEffect.createWaveform(pattern, 0))
                vibrator = deviceVibrator
            }
        }
    }

    /** Stop the alarm and clear the alert screen. Safe to call repeatedly. */
    fun stop() {
        _activePeer.value = null
        ringtone?.stop()
        ringtone = null
        vibrator?.cancel()
        vibrator = null
        contextRef?.let { app ->
            val manager = app.getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            manager.cancel(NOTIFICATION_ID)
        }
        contextRef = null
    }

    private fun canPost(context: Context): Boolean =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
            ContextCompat.checkSelfPermission(
                context,
                Manifest.permission.POST_NOTIFICATIONS,
            ) == PackageManager.PERMISSION_GRANTED
}
