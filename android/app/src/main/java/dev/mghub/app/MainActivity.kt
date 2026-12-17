package dev.mghub.app

import android.Manifest
import android.content.Intent
import android.content.pm.PackageManager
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
import androidx.core.content.ContextCompat
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import uniffi.mghub_ffi.MghubNode
import uniffi.mghub_ffi.PairingState

class MainActivity : ComponentActivity() {
    private val notificationPermission =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { /* optional */ }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notificationPermission.launch(Manifest.permission.POST_NOTIFICATIONS)
        }

        // The foreground service owns the node and keeps it alive in the background.
        ContextCompat.startForegroundService(this, Intent(this, HubService::class.java))
        setContent { MghubTheme { MghubApp() } }
    }
}

/** Destinations of the single-activity compose UI. */
private sealed interface Screen {
    data object Devices : Screen
    data object Pair : Screen
    data object Scanner : Screen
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
fun MghubApp() {
    val state by HubService.state.collectAsState()
    val serviceError by HubService.error.collectAsState()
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

    Surface(modifier = Modifier.fillMaxSize(), color = MaterialTheme.colorScheme.background) {
        when (screen) {
            Screen.Devices -> DevicesScreen(
                state = current,
                banner = banner,
                onPair = { screen = Screen.Pair },
                onForget = { id -> HubService.node?.forgetDevice(id) },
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
        }
    }
}
