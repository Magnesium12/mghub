package dev.mghub.app

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjection
import android.media.projection.MediaProjectionManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.widget.Toast
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeoutOrNull
import uniffi.mghub_ffi.ClipboardInfo
import uniffi.mghub_ffi.HubState
import uniffi.mghub_ffi.MghubNode
import uniffi.mghub_ffi.StateListener
import uniffi.mghub_ffi.StreamStatus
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
    /** Active outgoing audio cast, if any. Main-thread owned. */
    @Volatile
    private var activeAudioCast: AudioCastSession? = null
    /** MediaProjection acquired for the current audio cast. Main-thread owned. */
    @Volatile
    private var mediaProjection: MediaProjection? = null
    /** Guards asynchronous cast startup against a concurrent stop. */
    @Volatile
    private var audioCastToken: Long = 0L
    /** Serializes node startup/teardown so concurrent callers create one node. */
    private val nodeLock = Any()
    private var nodeStarting = false
    /** Incremented on teardown so an in-flight startup cannot install a node. */
    @Volatile
    private var nodeGeneration = 0L

    override fun onCreate() {
        super.onCreate()
        createNotificationChannel()
        ClipboardNotifications.ensureChannel(this)
        LocalNotifications.ensureChannels(this)
        FindAlerts.ensureChannel(this)
        setForeground(includeProjection = false)
        acquireMulticastLock()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_STOP -> {
                stopHub()
                stopSelf()
                return START_NOT_STICKY
            }
            ACTION_START_AUDIO_CAST -> {
                val deviceId = intent.getStringExtra(EXTRA_CAST_DEVICE_ID)
                val resultCode = intent.getIntExtra(EXTRA_PROJECTION_RESULT_CODE, 0)
                val resultData = projectionResultData(intent)
                if (deviceId != null && resultData != null) {
                    Handler(Looper.getMainLooper()).post {
                        startAudioCast(deviceId, resultCode, resultData)
                    }
                }
            }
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
        val generation: Long
        val dir: File
        val name: String
        synchronized(nodeLock) {
            if (HubService.node != null || nodeStarting) return
            nodeStarting = true
            generation = nodeGeneration
            _error.value = null
            dir = File(filesDir, "hub").apply { mkdirs() }
            name = deviceName()
        }
        scope.launch {
            var candidate: MghubNode? = null
            var installed = false
            try {
                val created = MghubNode(dir.absolutePath, name, true)
                candidate = created
                created.setMediaListener(AudioPlayback)
                created.setListener(object : StateListener {
                    override fun onState(state: HubState) {
                        if (generation != nodeGeneration) return
                        _state.value = state
                        AudioPlayback.retain(
                            state.streams
                                .filter {
                                    it.status == StreamStatus.PENDING ||
                                        it.status == StreamStatus.ACTIVE
                                }
                                .map { it.id }
                                .toSet(),
                        )
                        handleAudioCastState(state)
                        handleClipboardState(state)
                        handleFeatureState(state)
                        importCompletedReceives(state)
                        cleanupStagedSends(state)
                    }
                })
                val accepted = synchronized(nodeLock) {
                    if (generation != nodeGeneration) {
                        false
                    } else {
                        nodeStarting = false
                        HubService.node = created
                        true
                    }
                }
                if (!accepted) {
                    runCatching { created.shutdown() }
                    runCatching { created.close() }
                    return@launch
                }
                installed = true
                _state.value = created.state()
                _error.value = null
                StatusReporter.start(applicationContext, scope, created)
            } catch (t: Throwable) {
                val cleanup = synchronized(nodeLock) {
                    if (generation == nodeGeneration) {
                        nodeStarting = false
                        if (installed && HubService.node === candidate) {
                            HubService.node = null
                        }
                        true
                    } else {
                        !installed
                    }
                }
                if (cleanup) {
                    candidate?.let {
                        runCatching { it.shutdown() }
                        runCatching { it.close() }
                    }
                    if (generation == nodeGeneration) {
                        _error.value = t.message ?: "Could not start the hub"
                    }
                }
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

    /** Wait briefly for the asynchronous node startup to finish. */
    private suspend fun awaitNode(): MghubNode? {
        HubService.node?.let { return it }
        ensureNode()
        return withTimeoutOrNull(AppConfig.NODE_START_TIMEOUT_MS) {
            while (HubService.node == null && _error.value == null) {
                delay(AppConfig.NODE_START_POLL_MS)
            }
            HubService.node
        }
    }

    /**
     * Begin an audio cast after the activity has collected MediaProjection
     * consent. Runs on the main thread so foreground-service promotion and
     * MediaProjection callback registration stay ordered.
     */
    private fun startAudioCast(deviceId: String, resultCode: Int, resultData: Intent) {
        stopAudioCastInternal(restoreForeground = true)
        val token = ++audioCastToken
        setForeground(includeProjection = true)
        val manager = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        if (manager == null) {
            failAudioCast(token, "Media projection is unavailable on this device")
            return
        }
        val projection = runCatching { manager.getMediaProjection(resultCode, resultData) }.getOrNull()
        if (projection == null) {
            failAudioCast(token, "Screen capture consent was not granted")
            return
        }
        mediaProjection = projection
        projection.registerCallback(object : MediaProjection.Callback() {
            override fun onStop() {
                if (mediaProjection === projection) {
                    // The system already stopped this projection; clear it
                    // before cleanup so we do not call stop() re-entrantly.
                    mediaProjection = null
                    stopAudioCastInternal(restoreForeground = true)
                }
            }
        }, Handler(Looper.getMainLooper()))

        scope.launch {
            val node = awaitNode()
            if (token != audioCastToken) return@launch
            if (node == null) {
                val reason = HubService.error.value
                    ?: "The hub is still starting, try again in a moment"
                Handler(Looper.getMainLooper()).post {
                    failAudioCast(token, reason)
                }
                return@launch
            }
            val session = AudioCastSession(node, deviceId, projection) { message ->
                Handler(Looper.getMainLooper()).post { failAudioCast(token, message) }
            }
            Handler(Looper.getMainLooper()).post {
                if (token != audioCastToken) {
                    session.stop()
                    return@post
                }
                activeAudioCast = session
                scope.launch {
                    try {
                        session.start()
                        Handler(Looper.getMainLooper()).post {
                            if (token == audioCastToken) {
                                handleAudioCastState(node.state())
                            }
                        }
                    } catch (t: Throwable) {
                        Handler(Looper.getMainLooper()).post {
                            failAudioCast(token, t.message ?: "Could not start audio cast")
                        }
                    }
                }
            }
        }
    }

    private fun failAudioCast(token: Long, message: String) {
        if (token != audioCastToken) return
        stopAudioCastInternal(restoreForeground = true)
        Toast.makeText(applicationContext, message, Toast.LENGTH_SHORT).show()
    }

    private fun stopAudioCastInternal(restoreForeground: Boolean) {
        audioCastToken += 1
        activeAudioCast?.stop()
        activeAudioCast = null
        val projection = mediaProjection
        mediaProjection = null
        if (projection != null) runCatching { projection.stop() }
        if (restoreForeground) setForeground(includeProjection = false)
    }

    /** End the cast when its core stream finishes or fails. */
    private fun handleAudioCastState(state: HubState) {
        val session = activeAudioCast ?: return
        val streamId = session.streamId ?: return
        val stream = state.streams.firstOrNull { it.id == streamId } ?: return
        if (stream.status != StreamStatus.ENDED && stream.status != StreamStatus.FAILED) return
        val message = if (stream.status == StreamStatus.FAILED) {
            stream.error ?: "Audio cast failed"
        } else {
            null
        }
        Handler(Looper.getMainLooper()).post {
            if (activeAudioCast !== session) return@post
            stopAudioCastInternal(restoreForeground = true)
            if (message != null) {
                Toast.makeText(applicationContext, message, Toast.LENGTH_SHORT).show()
            }
        }
    }

    private fun projectionResultData(intent: Intent): Intent? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(EXTRA_PROJECTION_DATA, Intent::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(EXTRA_PROJECTION_DATA)
        }

    private fun setForeground(includeProjection: Boolean) {
        val types = if (includeProjection) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE or
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
        } else {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_CONNECTED_DEVICE
        }
        runCatching {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, buildNotification(), types)
        }
    }

    /** Stop the node and close all connections (blocking briefly only at shutdown). */
    private fun stopHub() {
        val current = synchronized(nodeLock) {
            nodeGeneration += 1
            nodeStarting = false
            val running = HubService.node
            HubService.node = null
            running
        }
        stopAudioCastInternal(restoreForeground = false)
        AudioPlayback.stopAll()
        _state.value = null
        if (current != null) {
            runBlocking {
                withTimeoutOrNull(AppConfig.SHUTDOWN_TIMEOUT_MS) { runCatching { current.shutdown() } }
            }
            runCatching { current.close() }
        }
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
        private const val ACTION_START_AUDIO_CAST = "dev.mghub.app.action.START_AUDIO_CAST"
        private const val EXTRA_CAST_DEVICE_ID = "dev.mghub.app.extra.CAST_DEVICE_ID"
        private const val EXTRA_PROJECTION_RESULT_CODE = "dev.mghub.app.extra.PROJECTION_RESULT_CODE"
        private const val EXTRA_PROJECTION_DATA = "dev.mghub.app.extra.PROJECTION_DATA"

        /** Ask the service to start an audio cast with MediaProjection consent. */
        fun startAudioCast(context: Context, deviceId: String, resultCode: Int, resultData: Intent) {
            val intent = Intent(context, HubService::class.java).apply {
                action = ACTION_START_AUDIO_CAST
                putExtra(EXTRA_CAST_DEVICE_ID, deviceId)
                putExtra(EXTRA_PROJECTION_RESULT_CODE, resultCode)
                putExtra(EXTRA_PROJECTION_DATA, resultData)
            }
            ContextCompat.startForegroundService(context, intent)
        }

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
