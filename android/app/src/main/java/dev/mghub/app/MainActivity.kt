package dev.mghub.app

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.widget.Toast
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontFamily
import androidx.core.content.ContextCompat
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import uniffi.mghub_ffi.MghubNode
import uniffi.mghub_ffi.PairingState
import java.io.File

class MainActivity : ComponentActivity() {
    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { /* optional */ }

    /** Device awaiting the audio-cast consent flow. */
    private var pendingCastDeviceId: String? = null

    /** Android requires microphone permission for playback capture. */
    private val recordAudioPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                launchProjectionConsent()
            } else {
                pendingCastDeviceId = null
                Toast.makeText(
                    this,
                    "Microphone permission is required to capture audio playback",
                    Toast.LENGTH_SHORT,
                ).show()
            }
        }

    /** Each audio cast asks the user for screen/audio capture consent. */
    private val projectionConsent =
        registerForActivityResult(ActivityResultContracts.StartActivityForResult()) { result ->
            val deviceId = pendingCastDeviceId
            pendingCastDeviceId = null
            val data = result.data
            if (deviceId != null && result.resultCode == RESULT_OK && data != null) {
                HubService.startAudioCast(this, deviceId, result.resultCode, data)
            } else if (deviceId != null) {
                Toast.makeText(this, "Audio cast cancelled", Toast.LENGTH_SHORT).show()
            }
        }

    /** A file shared into mghub (`ACTION_SEND`), consumed by the Compose tree. */
    private var sharedUri by mutableStateOf<Uri?>(null)
    /** Text shared into mghub (`ACTION_SEND` `text/plain`). */
    private var sharedText by mutableStateOf<String?>(null)
    /** Clipboard text from a tapped notification, applied once we have focus. */
    private var pendingClipboardCopy by mutableStateOf<String?>(null)
    private var pendingClipboardPeer by mutableStateOf<String?>(null)
    /** Incremented whenever a notification asks us to open the Clipboard screen. */
    private var openClipboardRequest by mutableStateOf(0)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        pendingCastDeviceId = savedInstanceState?.getString(STATE_PENDING_CAST_DEVICE_ID)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        handleShareIntent(intent)
        handleClipboardIntent(intent)
        handleFeatureIntent(intent)

        // The foreground service owns the node and keeps it alive in the background.
        ContextCompat.startForegroundService(this, Intent(this, HubService::class.java))
        setContent {
            MghubTheme {
                MghubApp(
                    sharedUri = sharedUri,
                    onShareHandled = { sharedUri = null },
                    sharedText = sharedText,
                    onTextShareHandled = { sharedText = null },
                    openClipboardRequest = openClipboardRequest,
                    onCastAudio = { deviceId -> requestAudioCast(deviceId) },
                )
            }
        }
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        pendingCastDeviceId?.let { outState.putString(STATE_PENDING_CAST_DEVICE_ID, it) }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        // singleTask activity: a new share or notification tap arrives while open.
        handleShareIntent(intent)
        handleClipboardIntent(intent)
        handleFeatureIntent(intent)
        if (hasWindowFocus()) applyPendingClipboardCopy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) applyPendingClipboardCopy()
    }

    /** Extract a shared file URI or plain text from an `ACTION_SEND` intent. */
    private fun handleShareIntent(intent: Intent?) {
        if (intent?.action != Intent.ACTION_SEND) return
        val uri = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            intent.getParcelableExtra(Intent.EXTRA_STREAM, Uri::class.java)
        } else {
            @Suppress("DEPRECATION")
            intent.getParcelableExtra(Intent.EXTRA_STREAM)
        }
        if (uri != null) {
            sharedUri = uri
            return
        }
        val text = intent.getCharSequenceExtra(Intent.EXTRA_TEXT)?.toString()
        if (!text.isNullOrBlank()) {
            sharedText = text
        }
    }

    /** Handle notification taps for lock-accessibility setup, find alerts and URLs. */
    private fun handleFeatureIntent(intent: Intent?) {
        if (intent == null) return
        if (intent.getBooleanExtra(EXTRA_OPEN_ACCESSIBILITY, false)) {
            intent.removeExtra(EXTRA_OPEN_ACCESSIBILITY)
            LockAdapters.openAccessibilitySettings(this)
        }
        intent.getStringExtra(EXTRA_FIND_PEER)?.let { peer ->
            intent.removeExtra(EXTRA_FIND_PEER)
            FindAlerts.trigger(this, peer)
        }
        intent.getStringExtra(EXTRA_OPEN_URL)?.let { url ->
            intent.removeExtra(EXTRA_OPEN_URL)
            UrlOpener.openOrNotify(this, url, "")
        }
    }

    /** Capture the clipboard payload attached to a received-clipboard notification. */
    private fun handleClipboardIntent(intent: Intent?) {
        val text = intent?.getStringExtra(EXTRA_CLIPBOARD_TEXT) ?: return
        pendingClipboardCopy = text
        pendingClipboardPeer = intent.getStringExtra(EXTRA_CLIPBOARD_PEER)
        openClipboardRequest += 1
        // Consume the extra so configuration changes do not copy it again.
        intent.removeExtra(EXTRA_CLIPBOARD_TEXT)
        intent.removeExtra(EXTRA_CLIPBOARD_PEER)
        if (hasWindowFocus()) applyPendingClipboardCopy()
    }

    /**
     * Tapping the clipboard notification brings the activity to the foreground;
     * only then may Android 10+ write the system clipboard.
     */
    private fun applyPendingClipboardCopy() {
        val text = pendingClipboardCopy ?: return
        val peer = pendingClipboardPeer
        val clipboard = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
        clipboard.setPrimaryClip(ClipData.newPlainText("mghub", text))
        val message = if (peer.isNullOrBlank()) {
            "Clipboard copied — paste anywhere"
        } else {
            "Clipboard from $peer copied — paste anywhere"
        }
        Toast.makeText(this, message, Toast.LENGTH_SHORT).show()
        pendingClipboardCopy = null
        pendingClipboardPeer = null
    }

    /** Begin the consent flow for casting this device's audio to `deviceId`. */
    private fun requestAudioCast(deviceId: String) {
        pendingCastDeviceId = deviceId
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            recordAudioPermission.launch(Manifest.permission.RECORD_AUDIO)
            return
        }
        launchProjectionConsent()
    }

    private fun launchProjectionConsent() {
        val manager = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as? MediaProjectionManager
        if (manager == null) {
            pendingCastDeviceId = null
            Toast.makeText(this, "Audio capture is unavailable on this device", Toast.LENGTH_SHORT).show()
            return
        }
        try {
            projectionConsent.launch(manager.createScreenCaptureIntent())
        } catch (t: Throwable) {
            pendingCastDeviceId = null
            Toast.makeText(
                this,
                t.message ?: "Could not request audio capture consent",
                Toast.LENGTH_SHORT,
            ).show()
        }
    }

    companion object {
        const val EXTRA_CLIPBOARD_TEXT = "dev.mghub.app.extra.CLIPBOARD_TEXT"
        const val EXTRA_CLIPBOARD_PEER = "dev.mghub.app.extra.CLIPBOARD_PEER"
        const val EXTRA_FIND_PEER = "dev.mghub.app.extra.FIND_PEER"
        const val EXTRA_OPEN_URL = "dev.mghub.app.extra.OPEN_URL"
        const val EXTRA_OPEN_ACCESSIBILITY = "dev.mghub.app.extra.OPEN_ACCESSIBILITY"
        private const val STATE_PENDING_CAST_DEVICE_ID =
            "dev.mghub.app.state.PENDING_CAST_DEVICE_ID"
    }
}

/** Destinations of the single-activity compose UI. */
private sealed interface Screen {
    data object Devices : Screen
    data object Pair : Screen
    data object Scanner : Screen
    data class Clipboard(val sharedText: String? = null) : Screen
    data class SendFile(val file: File) : Screen
}

private fun TextStyle.console(): TextStyle = copy(fontFamily = FontFamily.Monospace)

private val BaseTypography = Typography()

private val MghubTypography = Typography(
    displayLarge = BaseTypography.displayLarge.console(),
    displayMedium = BaseTypography.displayMedium.console(),
    displaySmall = BaseTypography.displaySmall.console(),
    headlineLarge = BaseTypography.headlineLarge.console(),
    headlineMedium = BaseTypography.headlineMedium.console(),
    headlineSmall = BaseTypography.headlineSmall.console(),
    titleLarge = BaseTypography.titleLarge.console(),
    titleMedium = BaseTypography.titleMedium.console(),
    titleSmall = BaseTypography.titleSmall.console(),
    bodyLarge = BaseTypography.bodyLarge.console(),
    bodyMedium = BaseTypography.bodyMedium.console(),
    bodySmall = BaseTypography.bodySmall.console(),
    labelLarge = BaseTypography.labelLarge.console(),
    labelMedium = BaseTypography.labelMedium.console(),
    labelSmall = BaseTypography.labelSmall.console(),
)

private val MghubDarkColors = darkColorScheme(
    primary = UiConfig.ACCENT,
    onPrimary = UiConfig.BACKGROUND,
    primaryContainer = Color(0xFF1F3A5F),
    onPrimaryContainer = Color(0xFFD6E8FF),
    secondary = UiConfig.SUCCESS,
    onSecondary = UiConfig.BACKGROUND,
    secondaryContainer = Color(0xFF1B3A26),
    onSecondaryContainer = Color(0xFFC6F6D5),
    tertiary = UiConfig.WARNING,
    onTertiary = UiConfig.BACKGROUND,
    background = UiConfig.BACKGROUND,
    onBackground = UiConfig.TEXT_PRIMARY,
    surface = UiConfig.BACKGROUND,
    onSurface = UiConfig.TEXT_PRIMARY,
    surfaceVariant = UiConfig.SURFACE,
    onSurfaceVariant = UiConfig.TEXT_SECONDARY,
    surfaceContainerLowest = UiConfig.BACKGROUND,
    surfaceContainerLow = UiConfig.SURFACE,
    surfaceContainer = UiConfig.SURFACE,
    surfaceContainerHigh = UiConfig.SURFACE,
    surfaceContainerHighest = UiConfig.SURFACE_RAISED,
    outline = UiConfig.BORDER,
    outlineVariant = UiConfig.SURFACE_RAISED,
    error = UiConfig.ERROR,
    onError = UiConfig.BACKGROUND,
    errorContainer = Color(0xFF3B1219),
    onErrorContainer = Color(0xFFFFB4AB),
)

@Composable
fun MghubTheme(content: @Composable () -> Unit) {
    MaterialTheme(
        colorScheme = MghubDarkColors,
        typography = MghubTypography,
        content = content,
    )
}

@Composable
fun MghubApp(
    sharedUri: Uri?,
    onShareHandled: () -> Unit,
    sharedText: String? = null,
    onTextShareHandled: () -> Unit = {},
    openClipboardRequest: Int = 0,
    onCastAudio: (String) -> Unit = {},
) {
    val state by HubService.state.collectAsState()
    val serviceError by HubService.error.collectAsState()
    val findPeer by FindAlerts.activePeer.collectAsState()
    val context = LocalContext.current
    var screen by remember { mutableStateOf<Screen>(Screen.Devices) }
    var localError by remember { mutableStateOf<String?>(null) }
    var previousPairing by remember { mutableStateOf<PairingState?>(null) }
    val scope = rememberCoroutineScope()

    // Run a node action and surface failures in the banner.
    val runAction: (suspend (MghubNode) -> Unit) -> Unit = { block ->
        val node = HubService.node
        if (node == null) {
            localError = "The hub is still starting, try again in a moment."
        } else {
            scope.launch {
                try {
                    block(node)
                } catch (t: Throwable) {
                    localError = t.message ?: "Something went wrong"
                }
            }
        }
    }

    // Stage a shared content URI into the app cache, then route to the device
    // picker. Copying happens on IO; the core only needs an ordinary path.
    LaunchedEffect(sharedUri) {
        val uri = sharedUri ?: return@LaunchedEffect
        onShareHandled()
        try {
            val staged = withContext(Dispatchers.IO) {
                stageSharedUri(context.applicationContext, uri)
            }
            screen = Screen.SendFile(staged)
        } catch (t: Throwable) {
            localError = t.message ?: "Could not read the shared file"
        }
    }

    // Text shares open the clipboard screen with the text ready to send.
    LaunchedEffect(sharedText) {
        val text = sharedText ?: return@LaunchedEffect
        onTextShareHandled()
        screen = Screen.Clipboard(text)
    }

    // Tapping a received-clipboard notification opens the clipboard screen.
    LaunchedEffect(openClipboardRequest) {
        if (openClipboardRequest > 0) {
            screen = Screen.Clipboard()
        }
    }

    // Local errors disappear on their own.
    LaunchedEffect(localError) {
        val message = localError ?: return@LaunchedEffect
        delay(UiConfig.ERROR_BANNER_TIMEOUT_MS)
        if (localError == message) localError = null
    }

    // Follow pairing state: entering any pairing interaction opens the pairing
    // screen; returning to no pairing leaves an idle pairing screen.
    LaunchedEffect(state?.pairing) {
        val pairing = state?.pairing
        if (pairing != null) {
            screen = Screen.Pair
        } else if (previousPairing != null && screen == Screen.Pair) {
            screen = Screen.Devices
        }
        previousPairing = pairing
    }

    val banner = localError ?: serviceError ?: state?.notice
    val current = state
    val activeScreen = screen

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        Box(modifier = Modifier.fillMaxSize()) {
        when (activeScreen) {
            Screen.Devices -> DevicesScreen(
                state = current,
                banner = banner,
                onPair = { screen = Screen.Pair },
                onOpenClipboard = { screen = Screen.Clipboard() },
                onSetPermission = { id, permission, enabled ->
                    runAction { it.setPermission(id, permission, enabled) }
                },
                onLock = { id, pin ->
                    runAction { it.sendLock(id, pin?.takeIf { value -> value.isNotBlank() }) }
                },
                onFind = { id -> runAction { it.sendFind(id) } },
                onOpenUrl = { id, url -> runAction { it.sendUrl(id, url) } },
                onSetNotificationAppBlocked = { app, blocked ->
                    runAction { it.setNotificationAppBlocked(app, blocked) }
                },
                onSetLockPin = { pin -> runAction { it.setLockPin(pin) } },
                onSetLockRequiresConfirmation = { enabled ->
                    runAction { it.setLockRequiresConfirmation(enabled) }
                },
                onForget = { id -> HubService.node?.forgetDevice(id) },
                onRespondTransfer = { id, accept ->
                    runAction {
                        // Receive into app-private staging first; HubService
                        // moves completed files into Downloads.
                        val saveDir = if (accept) incomingStagingDir(context) else null
                        it.respondTransfer(id, accept, saveDir)
                    }
                },
                onCancelTransfer = { id -> HubService.node?.cancelTransfer(id) },
                onCastAudio = onCastAudio,
                onStopStream = { id -> runAction { it.stopStream(id) } },
            )

            Screen.Pair -> PairScreen(
                state = current,
                banner = banner,
                onBack = {
                    if (current?.pairing != null) {
                        HubService.node?.cancelPairing()
                    } else {
                        screen = Screen.Devices
                    }
                },
                onShowCode = { runAction { it.beginPairing() } },
                onScan = { screen = Screen.Scanner },
                onJoinText = { text ->
                    if (text.startsWith("mghub://")) {
                        runAction { it.pairWithPayload(text) }
                    } else {
                        runAction { it.pairManual(text) }
                    }
                },
                onConfirm = { accept -> HubService.node?.confirmPairing(accept) },
                onCancel = { HubService.node?.cancelPairing() },
            )

            Screen.Scanner -> ScannerScreen(
                banner = banner,
                onBack = { screen = Screen.Pair },
                onScanned = { text -> runAction { it.pairWithPayload(text) } },
            )

            is Screen.Clipboard -> {
                ClipboardScreen(
                    state = current,
                    sharedText = activeScreen.sharedText,
                    banner = banner,
                    onBack = { screen = Screen.Devices },
                    onSendText = { text ->
                        runAction {
                            val sent = it.sendClipboard(text).toInt()
                            if (sent == 0) {
                                localError = "No paired devices are online right now."
                            } else {
                                Toast.makeText(
                                    context,
                                    if (sent == 1) "Clipboard sent to 1 device" else "Clipboard sent to $sent devices",
                                    Toast.LENGTH_SHORT,
                                ).show()
                                if (activeScreen.sharedText != null) {
                                    screen = Screen.Devices
                                }
                            }
                        }
                    },
                )
            }

            is Screen.SendFile -> {
                val file = activeScreen.file
                SendFileScreen(
                    state = current,
                    file = file,
                    banner = banner,
                    onBack = { screen = Screen.Devices },
                    onSend = { deviceId ->
                        runAction {
                            it.sendFile(deviceId, file.path)
                            screen = Screen.Devices
                        }
                    },
                )
            }
        }

        // Incoming remote-lock confirmation prompt.
        current?.lockPrompt?.let { prompt ->
            AlertDialog(
                onDismissRequest = { HubService.node?.respondLockRequest(false) },
                title = { Text("Remote lock request") },
                text = { Text("${prompt.peerName} wants to lock this device.") },
                confirmButton = {
                    TextButton(onClick = { HubService.node?.respondLockRequest(true) }) {
                        Text("Lock")
                    }
                },
                dismissButton = {
                    TextButton(onClick = { HubService.node?.respondLockRequest(false) }) {
                        Text("Decline")
                    }
                },
            )
        }

        // Full-screen find alert overlay above the normal UI.
        if (findPeer != null) {
            FindAlertOverlay(peerName = findPeer!!, onStop = { FindAlerts.stop() })
        }
        }
    }
}
