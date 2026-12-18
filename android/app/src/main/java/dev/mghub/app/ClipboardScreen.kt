package dev.mghub.app

import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.unit.dp
import uniffi.mghub_ffi.HubState

/** Permission bit in [uniffi.mghub_ffi.DeviceInfo.permissions]. */
internal val PERM_CLIPBOARD: UInt = 1u shl 1

/**
 * Clipboard hub: shows the latest text received from a peer, lets the user
 * copy it, and can send either a shared text or the foreground system
 * clipboard to paired devices.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ClipboardScreen(
    state: HubState?,
    sharedText: String?,
    banner: String?,
    onBack: () -> Unit,
    onSendText: (String) -> Unit,
) {
    BackHandler(onBack = onBack)
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val stored = remember { ClipboardStore.load(context) }

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Clipboard") },
                navigationIcon = {
                    TextButton(onClick = onBack) { Text("Back") }
                },
            )
        },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .verticalScroll(rememberScrollState())
                .padding(20.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            if (banner != null) ErrorBanner(banner)

            if (sharedText != null) {
                ClipboardCard(
                    title = "Shared text",
                    subtitle = "Send to your paired devices",
                    text = sharedText,
                    showCopy = false,
                    onCopy = {},
                )
                Button(
                    onClick = { onSendText(sharedText) },
                    modifier = Modifier.fillMaxWidth().height(48.dp),
                ) {
                    Text("Send shared text")
                }
            }

            if (state == null) {
                Row(
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    CircularProgressIndicator()
                    Text("Starting hub…")
                }
            }

            OutlinedButton(
                onClick = {
                    val text = clipboard.getText()?.text
                    if (text.isNullOrBlank()) {
                        Toast.makeText(context, "Clipboard is empty", Toast.LENGTH_SHORT).show()
                    } else {
                        onSendText(text)
                    }
                },
                modifier = Modifier.fillMaxWidth().height(48.dp),
                enabled = state != null,
            ) {
                Text("Send this device's clipboard")
            }

            val latest = state?.clipboard
            val latestText = latest?.text ?: stored?.text
            val latestPeer = latest?.peerName ?: stored?.peerName
            if (latestText != null) {
                ClipboardCard(
                    title = "From $latestPeer",
                    subtitle = "Latest received clipboard",
                    text = latestText,
                    showCopy = true,
                    onCopy = {
                        clipboard.setText(AnnotatedString(latestText))
                        Toast.makeText(context, "Copied to clipboard", Toast.LENGTH_SHORT).show()
                    },
                )
            } else {
                EmptyHint(
                    "No clipboard received yet. Enable “Clipboard” on a paired device " +
                        "and copy text there to sync it here.",
                )
            }

            Text(
                text = "Clipboard sync is opt-in per device. Tap the Clipboard switch on a " +
                    "paired device to allow it to send text to this device; sending goes to " +
                    "all paired devices currently online.",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Spacer(Modifier.height(8.dp))
        }
    }
}

@Composable
private fun ClipboardCard(
    title: String,
    subtitle: String,
    text: String,
    showCopy: Boolean,
    onCopy: () -> Unit,
) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceVariant,
        shape = RoundedCornerShape(12.dp),
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(modifier = Modifier.padding(16.dp)) {
            Text(
                text = subtitle,
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Text(text = title, style = MaterialTheme.typography.titleMedium)
            Spacer(Modifier.height(8.dp))
            SelectionContainer {
                Text(
                    text = text,
                    style = MaterialTheme.typography.bodyMedium,
                    fontFamily = FontFamily.Monospace,
                )
            }
            if (showCopy) {
                Spacer(Modifier.height(8.dp))
                TextButton(onClick = onCopy) { Text("Copy") }
            }
        }
    }
}
