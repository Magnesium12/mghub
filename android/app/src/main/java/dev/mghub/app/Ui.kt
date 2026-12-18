package dev.mghub.app

import android.net.Uri
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.selection.SelectionContainer
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.mghub_ffi.DeviceInfo
import uniffi.mghub_ffi.HubState
import uniffi.mghub_ffi.PairingState
import uniffi.mghub_ffi.qrMatrix

// ---------------------------------------------------------------------------
// Devices
// ---------------------------------------------------------------------------

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun DevicesScreen(
    state: HubState?,
    banner: String?,
    onPair: () -> Unit,
    onOpenClipboard: () -> Unit,
    onSetClipboardEnabled: (String, Boolean) -> Unit,
    onForget: (String) -> Unit,
    onRespondTransfer: (String, Boolean) -> Unit,
    onCancelTransfer: (String) -> Unit,
) {
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("mghub") },
                actions = {
                    TextButton(onClick = onOpenClipboard) { Text("Clipboard") }
                    TextButton(onClick = onPair) { Text("Pair device") }
                },
            )
        },
    ) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding)) {
            if (banner != null) ErrorBanner(banner)

            if (state == null) {
                Box(modifier = Modifier.fillMaxSize(), contentAlignment = Alignment.Center) {
                    Column(horizontalAlignment = Alignment.CenterHorizontally) {
                        CircularProgressIndicator()
                        Spacer(Modifier.height(16.dp))
                        Text("Starting hub…", style = MaterialTheme.typography.bodyMedium)
                    }
                }
                return@Column
            }

            LazyColumn(modifier = Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = 24.dp)) {
                item { SectionHeader("Paired devices") }
                if (state.devices.isEmpty()) {
                    item { EmptyHint("No paired devices yet. Tap “Pair device” to connect one on your network.") }
                }
                items(state.devices, key = { it.id }) { device ->
                    DeviceRow(
                        device = device,
                        paired = true,
                        onForget = { onForget(device.id) },
                        onClipboardToggle = { enabled ->
                            onSetClipboardEnabled(device.id, enabled)
                        },
                    )
                    HorizontalDivider()
                }

                if (state.transfers.isNotEmpty()) {
                    item { SectionHeader("Transfers") }
                    items(
                        state.transfers.asReversed(),
                        key = { "transfer-${it.id}" },
                    ) { transfer ->
                        TransferRow(
                            transfer = transfer,
                            onAccept = { onRespondTransfer(transfer.id, true) },
                            onDecline = { onRespondTransfer(transfer.id, false) },
                            onCancel = { onCancelTransfer(transfer.id) },
                        )
                        HorizontalDivider()
                    }
                }

                item { SectionHeader("Nearby devices") }
                if (state.nearby.isEmpty()) {
                    item { EmptyHint("Looking for other mghub devices on this network…") }
                }
                items(state.nearby, key = { "nearby-${it.id}" }) { device ->
                    DeviceRow(
                        device = device,
                        paired = false,
                        onForget = null,
                        onClipboardToggle = null,
                    )
                    HorizontalDivider()
                }

                item {
                    Text(
                        text = "This device: ${state.selfName} · listening on port ${state.listenPort.toInt()}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.Center,
                        modifier = Modifier.fillMaxWidth().padding(horizontal = 24.dp, vertical = 20.dp),
                    )
                }
            }
        }
    }
}

@Composable
private fun DeviceRow(
    device: DeviceInfo,
    paired: Boolean,
    onForget: (() -> Unit)?,
    onClipboardToggle: ((Boolean) -> Unit)?,
) {
    val status = when {
        device.online && device.address != null -> "Online · ${device.address}"
        device.online -> "Online"
        paired && device.address != null -> "Offline · ${device.address}"
        paired -> "Offline"
        else -> "Nearby · ${device.address ?: "?"}:${device.port.toInt()}"
    }
    ListItem(
        headlineContent = { Text(device.name) },
        supportingContent = { Text(status) },
        leadingContent = {
            Box(
                modifier = Modifier
                    .size(10.dp)
                    .clip(CircleShape)
                    .background(
                        when {
                            device.online -> Color(0xFF2E9D4F)
                            paired -> MaterialTheme.colorScheme.outline
                            else -> MaterialTheme.colorScheme.tertiary
                        },
                    ),
            )
        },
        trailingContent = {
            if (paired && onForget != null) {
                Column(horizontalAlignment = Alignment.End) {
                    if (onClipboardToggle != null) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(6.dp),
                        ) {
                            Text(
                                text = "Clipboard",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Switch(
                                checked = (device.permissions and PERM_CLIPBOARD) != 0u,
                                onCheckedChange = onClipboardToggle,
                            )
                        }
                    }
                    TextButton(onClick = onForget) { Text("Forget") }
                }
            } else {
                Text(
                    text = "Not paired",
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
    )
}

// ---------------------------------------------------------------------------
// Pairing
// ---------------------------------------------------------------------------

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun PairScreen(
    state: HubState?,
    banner: String?,
    onBack: () -> Unit,
    onShowCode: () -> Unit,
    onScan: () -> Unit,
    onJoinText: (String) -> Unit,
    onConfirm: (Boolean) -> Unit,
    onCancel: () -> Unit,
) {
    BackHandler(onBack = onBack)
    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("Pair device") },
                navigationIcon = {
                    TextButton(onClick = onBack) { Text("Back") }
                },
            )
        },
    ) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding)) {
            if (banner != null) ErrorBanner(banner)
            when (val pairing = state?.pairing) {
                null -> PairChooser(
                    onShowCode = onShowCode,
                    onScan = onScan,
                    onJoinText = onJoinText,
                )

                is PairingState.Offer -> OfferContent(pairing, onCancel)
                is PairingState.Incoming -> IncomingContent(pairing, onConfirm)
                is PairingState.Joining -> JoiningContent(pairing, onConfirm)
            }
        }
    }
}

@Composable
private fun PairChooser(
    onShowCode: () -> Unit,
    onScan: () -> Unit,
    onJoinText: (String) -> Unit,
) {
    var text by remember { mutableStateOf("") }
    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text("Pair a device", style = MaterialTheme.typography.headlineSmall)
        Spacer(Modifier.height(20.dp))
        Button(
            onClick = onShowCode,
            modifier = Modifier.fillMaxWidth().height(52.dp),
        ) {
            Text("Show pairing code")
        }
        Spacer(Modifier.height(22.dp))
        Text("or join another device", color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.height(12.dp))
        OutlinedTextField(
            value = text,
            onValueChange = { text = it },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            label = { Text("Pairing link or host:port") },
            placeholder = { Text("mghub://pair?… or 192.168.1.20:41234") },
        )
        Spacer(Modifier.height(12.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            OutlinedButton(
                onClick = onScan,
                modifier = Modifier.weight(1f).height(48.dp),
            ) {
                Text("Scan QR code")
            }
            Button(
                onClick = { onJoinText(text.trim()) },
                enabled = text.isNotBlank(),
                modifier = Modifier.weight(1f).height(48.dp),
            ) {
                Text("Join")
            }
        }
        Spacer(Modifier.height(18.dp))
        Text(
            text = "Show the QR code on one device and scan it with the other, or enter the " +
                "address shown while the other device is offering pairing. Both devices always " +
                "display the same 6-digit code to confirm.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
private fun OfferContent(offer: PairingState.Offer, onCancel: () -> Unit) {
    val context = LocalContext.current
    val clipboard = LocalClipboardManager.current
    val payload = offer.payload
    val uri = remember(payload) { runCatching { Uri.parse(payload) }.getOrNull() }
    val host = uri?.getQueryParameter("host")
    val port = uri?.getQueryParameter("port")

    Column(
        modifier = Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = 24.dp, vertical = 16.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text("Pairing code", style = MaterialTheme.typography.titleLarge)
        Spacer(Modifier.height(14.dp))
        Surface(
            shape = RoundedCornerShape(20.dp),
            color = Color.White,
            shadowElevation = 2.dp,
        ) {
            QrCodeView(
                payload = payload,
                modifier = Modifier.size(260.dp).padding(14.dp),
            )
        }
        Spacer(Modifier.height(10.dp))
        Text(
            text = "Expires in ${offer.expiresIn.toInt()} s",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (host != null && port != null) {
            Spacer(Modifier.height(4.dp))
            Text(
                text = "Manual join address: $host:$port",
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Medium,
            )
        }
        Spacer(Modifier.height(12.dp))
        SelectionContainer {
            Text(
                text = payload,
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
        Spacer(Modifier.height(16.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = {
                clipboard.setText(AnnotatedString(payload))
                Toast.makeText(context, "Pairing link copied", Toast.LENGTH_SHORT).show()
            }) {
                Text("Copy link")
            }
            Button(onClick = onCancel) {
                Text("Cancel")
            }
        }
        Spacer(Modifier.height(12.dp))
        Text(
            text = "Scan this code with the other device. Accept the request there and here " +
                "after checking the matching 6-digit code.",
            style = MaterialTheme.typography.bodySmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
private fun IncomingContent(incoming: PairingState.Incoming, onConfirm: (Boolean) -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = "${incoming.peerName} wants to pair",
            style = MaterialTheme.typography.headlineSmall,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(10.dp))
        Text(
            text = "Make sure the other device shows the same code before accepting.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(24.dp))
        PairingCode(incoming.code)
        Spacer(Modifier.height(28.dp))
        Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            OutlinedButton(onClick = { onConfirm(false) }) { Text("Reject") }
            Button(onClick = { onConfirm(true) }) { Text("Accept") }
        }
    }
}

@Composable
private fun JoiningContent(joining: PairingState.Joining, onConfirm: (Boolean) -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize().padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = "Pairing with ${joining.peerName}",
            style = MaterialTheme.typography.headlineSmall,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(10.dp))
        Text(
            text = "Check that the other device shows this code.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(24.dp))
        PairingCode(joining.code)
        Spacer(Modifier.height(28.dp))
        if (joining.canConfirm) {
            Row(horizontalArrangement = Arrangement.spacedBy(12.dp)) {
                OutlinedButton(onClick = { onConfirm(false) }) { Text("Cancel") }
                Button(onClick = { onConfirm(true) }) { Text("Confirm code") }
            }
        } else {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                CircularProgressIndicator(modifier = Modifier.size(22.dp), strokeWidth = 2.5.dp)
                Text("Waiting for the other device to accept…")
            }
        }
    }
}

/** Large, grouped 6-digit code (e.g. "401 364"). */
@Composable
private fun PairingCode(code: String) {
    val pretty = if (code.length == 6) "${code.substring(0, 3)} ${code.substring(3)}" else code
    Text(
        text = pretty,
        fontSize = 42.sp,
        fontWeight = FontWeight.ExtraBold,
        fontFamily = FontFamily.Monospace,
        letterSpacing = 4.sp,
        textAlign = TextAlign.Center,
    )
}

/**
 * Draws the FFI-produced QR matrix on a Canvas. The matrix is generated in
 * Rust (`mghub-core`), so no QR generation logic lives in Kotlin.
 */
@Composable
fun QrCodeView(payload: String, modifier: Modifier = Modifier) {
    val qr = remember(payload) { runCatching { qrMatrix(payload) }.getOrNull() }
    Canvas(modifier = modifier) {
        drawRect(Color.White, size = size)
        if (qr == null) return@Canvas
        val count = qr.size.toInt()
        val quiet = 4
        val total = count + quiet * 2
        val side = size.minDimension
        val cell = side / total
        val origin = (side - cell * total) / 2f
        val modules = qr.modules
        // Slight overlap avoids hairline seams between adjacent modules.
        val paint = cell + 0.4f
        for (y in 0 until count) {
            for (x in 0 until count) {
                if (modules[y * count + x].toInt() != 0) {
                    drawRect(
                        color = Color.Black,
                        topLeft = Offset(origin + (x + quiet) * cell, origin + (y + quiet) * cell),
                        size = Size(paint, paint),
                    )
                }
            }
        }
    }
}
