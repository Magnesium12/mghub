package dev.mghub.app

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import uniffi.mghub_ffi.HubState
import java.io.File

/**
 * Device picker shown after a file was shared into mghub.
 *
 * The file is already staged in the app cache (see [stageSharedUri]); only
 * paired devices that are currently online can receive an offer.
 */
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SendFileScreen(
    state: HubState?,
    file: File,
    banner: String?,
    onBack: () -> Unit,
    onSend: (String) -> Unit,
) {
    BackHandler(onBack = onBack)
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Send file") },
                navigationIcon = {
                    TextButton(onClick = onBack) { Text("Back") }
                },
            )
        },
    ) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding)) {
            if (banner != null) ErrorBanner(banner)
            SharedFileSummary(file)
            if (state == null) {
                StartingHubHint()
                return@Column
            }
            val onlineDevices = state.devices.filter { it.online }
            if (onlineDevices.isEmpty()) {
                EmptyHint(
                    "No paired devices are online right now. Make sure the other device " +
                        "is running mghub on this network.",
                )
            } else {
                SendDeviceList(onlineDevices, onSend)
            }
        }
    }
}

/** Card-like header reminding the user which shared file is being sent. */
@Composable
private fun SharedFileSummary(file: File) {
    Surface(
        color = MaterialTheme.colorScheme.surfaceVariant,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Column(modifier = Modifier.padding(horizontal = UiConfig.SECTION_START_PADDING, vertical = UiConfig.CARD_VERTICAL_PADDING)) {
            Text(
                text = "Selected file",
                style = MaterialTheme.typography.labelMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Text(
                text = file.name,
                style = MaterialTheme.typography.titleMedium,
            )
            Text(
                text = formatBytes(file.length().toULong()),
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}

@Composable
private fun StartingHubHint() {
    Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
        Column(horizontalAlignment = Alignment.CenterHorizontally) {
            CircularProgressIndicator()
            Spacer(Modifier.height(UiConfig.CONTENT_PADDING))
            Text("Starting hub…", style = MaterialTheme.typography.bodyMedium)
        }
    }
}

@Composable
private fun SendDeviceList(devices: List<uniffi.mghub_ffi.DeviceInfo>, onSend: (String) -> Unit) {
    LazyColumn(modifier = Modifier.fillMaxSize()) {
        item { SectionHeader("Send to") }
        items(devices, key = { "send-${it.id}" }) { device ->
            ListItem(
                headlineContent = { Text(device.name) },
                supportingContent = {
                    Text(device.address?.let { "Online · $it" } ?: "Online")
                },
                trailingContent = {
                    Button(onClick = { onSend(device.id) }) { Text("Send") }
                },
            )
            HorizontalDivider()
        }
    }
}
