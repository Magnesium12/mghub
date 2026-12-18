package dev.mghub.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.mghub_ffi.ClipboardInfo
import uniffi.mghub_ffi.HubState
import uniffi.mghub_ffi.MghubNode
import uniffi.mghub_ffi.StateListener
import uniffi.mghub_ffi.TransferDirection
import uniffi.mghub_ffi.TransferStatus
import java.io.File
import java.util.concurrent.ConcurrentHashMap

/**
 * Foreground service that owns the mghub node for the lifetime of the app.
 * Keeping the node here means pairing and connections survive activity
 * recreation and continue while the screen is off.
 */
class HubService : Service() {
    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var multicastLock: WifiManager.MulticastLock? = null
    /** Transfer ids already copied into MediaStore Downloads. */
    private val importedTransfers = ConcurrentHashMap.newKeySet<String>()
    /** Outgoing transfer ids whose staged share file has been cleaned up. */
    private val cleanedSends = ConcurrentHashMap.newKeySet<String>()
    /** Last clipboard revision saved/notified so repeated snapshots stay quiet. */
    private var lastClipboardRevision: ULong = 0UL
    /** Revision watermarks for one-shot remote events. */
    private var lastNotificationRevision: ULong = 0UL
    private var lastLockRevision: ULong = 0UL
    private var lastFindRevision: ULong = 0UL
    private var lastOpenUrlRevision: ULong = 0UL

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        ClipboardNotifications.ensureChannel(this)
        LocalNotifications.ensureChannels(this)
        FindAlerts.ensureChannel(this)
        ServiceCompat.startForeground(
            this,
            NOTIFICATION_ID,
            buildNotification(),
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE,
        )
        acquireMulticastLock()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent?.action == ACTION_STOP) {
            stopHub()
            stopSelf()
            return START_NOT_STICKY
        }
        ensureNode()
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        stopHub()
        scope.cancel()
        runCatching { multicastLock?.release() }
        multicastLock = null
        super.onDestroy()
    }

    private fun ensureNode() {
        if (HubService.node != null) return
        val dir = File(filesDir, "hub").apply { mkdirs() }
        val name = deviceName()
        scope.launch {
            try {
                val created = MghubNode(dir.absolutePath, name, true)
                created.setListener(object : StateListener {
                    override fun onState(state: HubState) {
                        _state.value = state
                        handleClipboardState(state)
                        handleFeatureState(state)
                        importCompletedReceives(state)
                        cleanupStagedSends(state)
                    }
                })
                HubService.node = created
                _state.value = created.state()
                _error.value = null
                StatusReporter.start(applicationContext, scope, created)
            } catch (t: Throwable) {
                _error.value = t.message ?: "Could not start the hub"
            }
        }
    }

    /**
     * Store newly received clipboard text and post a tap-to-paste notification.
     * Copying into the system clipboard happens in the foreground activity
     * because Android 10+ blocks background clipboard writes.
     */
    private fun handleClipboardState(state: HubState) {
        val info: ClipboardInfo = state.clipboard ?: return
        if (info.revision <= lastClipboardRevision) return
        lastClipboardRevision = info.revision
        ClipboardStore.save(applicationContext, info)
        ClipboardNotifications.notifyReceived(applicationContext, info)
    }

    /**
     * React once per revision to forwarded notifications, lock/find/URL
     * events. Running platform adapters on the service scope keeps the state
     * callback non-blocking.
     */
    private fun handleFeatureState(state: HubState) {
        state.notification?.let { info ->
            if (info.revision > lastNotificationRevision) {
                lastNotificationRevision = info.revision
                scope.launch {
                    runCatching { LocalNotifications.notifyForwarded(applicationContext, info) }
                }
            }
        }
        state.lockRequest?.let { lock ->
            if (lock.revision > lastLockRevision) {
                lastLockRevision = lock.revision
                // Global lock action should be posted from the main thread.
                Handler(Looper.getMainLooper()).post {
                    if (!LockAdapters.performLock(applicationContext)) {
                        LocalNotifications.notifyLockUnavailable(applicationContext)
                    }
                }
            }
        }
        state.findRequest?.let { find ->
            if (find.revision > lastFindRevision) {
                lastFindRevision = find.revision
                scope.launch {
                    runCatching { FindAlerts.notifyIncoming(applicationContext, find.peerName) }
                }
            }
        }
        state.openUrl?.let { request ->
            if (request.revision > lastOpenUrlRevision) {
                lastOpenUrlRevision = request.revision
                scope.launch {
                    runCatching {
                        UrlOpener.openOrNotify(applicationContext, request.url, request.peerName)
                    }
                }
            }
        }
    }

    /** Stop the node and close all connections (blocking briefly only at shutdown). */
    private fun stopHub() {
        val current = HubService.node ?: return
        HubService.node = null
        _state.value = null
        runBlocking {
            withTimeoutOrNull(1500) { runCatching { current.shutdown() } }
        }
        runCatching { current.close() }
    }

    /**
     * When the core finishes receiving a file into the app staging folder,
     * copy it into MediaStore Downloads and delete the staging copy. Runs on
     * the service scope (IO) so the state callback returns immediately.
     */
    private fun importCompletedReceives(state: HubState) {
        for (transfer in state.transfers) {
            if (transfer.direction != TransferDirection.RECEIVE) continue
            if (transfer.status != TransferStatus.COMPLETED) continue
            val path = transfer.path ?: continue
            if (!importedTransfers.add(transfer.id)) continue
            scope.launch {
                val source = File(path)
                val imported = if (!source.isFile) {
                    false
                } else {
                    runCatching {
                        importToDownloads(applicationContext, source, transfer.fileName)
                    }.getOrNull() != null
                }
                if (imported) {
                    runCatching { source.delete() }
                    Handler(Looper.getMainLooper()).post {
                        Toast.makeText(
                            applicationContext,
                            "${transfer.fileName} saved to Downloads",
                            Toast.LENGTH_SHORT,
                        ).show()
                    }
                }
            }
        }
    }

    /**
     * Delete the cache copy of a shared file once its outgoing transfer is no
     * longer pending/active. Only paths under `cacheDir/shared` are touched.
     */
    private fun cleanupStagedSends(state: HubState) {
        val sharedRoot = File(cacheDir, "shared").absolutePath + File.separator
        for (transfer in state.transfers) {
            if (transfer.direction != TransferDirection.SEND) continue
            if (transfer.status == TransferStatus.PENDING || transfer.status == TransferStatus.ACTIVE) continue
            val path = transfer.path ?: continue
            if (!path.startsWith(sharedRoot)) continue
            if (!cleanedSends.add(transfer.id)) continue
            scope.launch {
                val source = File(path)
                runCatching { source.delete() }
                // Each share gets its own UUID folder; remove it if now empty.
                runCatching {
                    source.parentFile
                        ?.takeIf { it.absolutePath.startsWith(sharedRoot) }
                        ?.delete()
                }
            }
        }
    }

    /** Android needs a multicast lock for mDNS traffic to reach user space. */
    private fun acquireMulticastLock() {
        runCatching {
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager
            val lock = wifi?.createMulticastLock("mghub")?.apply {
                setReferenceCounted(false)
                acquire()
            }
            multicastLock = lock
        }
    }

    private fun deviceName(): String {
        val model = Build.MODEL?.trim().orEmpty()
        return model.ifEmpty { "Android device" }
    }

    private fun createNotificationChannel() {
        val manager = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "Hub running",
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = "Keeps mghub available on your local network"
            setShowBadge(false)
        }
        manager.createNotificationChannel(channel)
    }

    private fun buildNotification(): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val stopIntent = PendingIntent.getService(
            this,
            1,
            Intent(this, HubService::class.java).setAction(ACTION_STOP),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_notify_sync)
            .setContentTitle("mghub is running")
            .setContentText("Ready on your local network")
            .setContentIntent(openIntent)
            .setOngoing(true)
            .setSilent(true)
            .setCategory(NotificationCompat.CATEGORY_SERVICE)
            .addAction(0, "Stop", stopIntent)
            .build()
    }

    companion object {
        private const val CHANNEL_ID = "hub"
        private const val NOTIFICATION_ID = 1
        private const val ACTION_STOP = "dev.mghub.app.action.STOP"

        /** Running node handle; null until the service has finished starting it. */
        @Volatile
        var node: MghubNode? = null
            private set

        private val _state = MutableStateFlow<HubState?>(null)
        val state: StateFlow<HubState?> = _state

        private val _error = MutableStateFlow<String?>(null)
        val error: StateFlow<String?> = _error
    }
}
