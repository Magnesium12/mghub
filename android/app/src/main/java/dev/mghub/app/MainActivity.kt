package dev.mghub.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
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

    /** A file shared into mghub (`ACTION_SEND`), consumed by the Compose tree. */
    private var sharedUri by mutableStateOf<Uri?>(null)

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        handleShareIntent(intent)

        // The foreground service owns the node and keeps it alive in the background.
        ContextCompat.startForegroundService(this, Intent(this, HubService::class.java))
        setContent {
            MghubTheme {
                MghubApp(sharedUri = sharedUri, onShareHandled = { sharedUri = null })
            }
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        // singleTask activity: a new share arrives while the app is already open.
        handleShareIntent(intent)
    }

    /** Extract the shared file URI from an `ACTION_SEND` intent, if present. */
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
        }
    }
}

/** Destinations of the single-activity compose UI. */
private sealed interface Screen {
    data object Devices : Screen
    data object Pair : Screen
    data object Scanner : Screen
    data class SendFile(val file: File) : Screen
}

@Composable
fun MghubTheme(content: @Composable () -> Unit) {
    val scheme = if (isSystemInDarkTheme()) {
        darkColorScheme(primary = Color(0xFF8CC8FF))
    } else {
        lightColorScheme(primary = Color(0xFF1B6FC4))
    }
    MaterialTheme(colorScheme = scheme, content = content)
}

@Composable
fun MghubApp(sharedUri: Uri?, onShareHandled: () -> Unit) {
    val state by HubService.state.collectAsState()
    val serviceError by HubService.error.collectAsState()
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

    // Local errors disappear on their own.
    LaunchedEffect(localError) {
        val message = localError ?: return@LaunchedEffect
        delay(8000)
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
        when (activeScreen) {
            Screen.Devices -> DevicesScreen(
                state = current,
                banner = banner,
                onPair = { screen = Screen.Pair },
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
    }
}
