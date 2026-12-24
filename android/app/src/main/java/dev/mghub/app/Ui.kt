package dev.mghub.app

import android.content.Intent
import android.net.Uri
import android.provider.Settings
import android.widget.Toast
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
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
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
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
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import uniffi.mghub_ffi.DeviceInfo
import uniffi.mghub_ffi.HubState
import uniffi.mghub_ffi.PairingState
import uniffi.mghub_ffi.StreamDirection
import uniffi.mghub_ffi.StreamInfo
import uniffi.mghub_ffi.StreamKind
import uniffi.mghub_ffi.StreamStatus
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
    onSetPermission: (String, UInt, Boolean) -> Unit,
    onLock: (String, String?) -> Unit,
    onFind: (String) -> Unit,
    onOpenUrl: (String, String) -> Unit,
    onSetNotificationAppBlocked: (String, Boolean) -> Unit,
    onSetLockPin: (String?) -> Unit,
    onSetLockRequiresConfirmation: (Boolean) -> Unit,
    onForget: (String) -> Unit,
    onRespondTransfer: (String, Boolean) -> Unit,
    onCancelTransfer: (String) -> Unit,
    onCastAudio: (String) -> Unit,
    onStopStream: (String) -> Unit,
) {
    var lockTarget by remember { mutableStateOf<DeviceInfo?>(null) }
    var lockPin by remember { mutableStateOf("") }
    var urlTarget by remember { mutableStateOf<DeviceInfo?>(null) }
    var urlText by remember { mutableStateOf("") }
    var showSettings by remember { mutableStateOf(false) }
    var settingsPin by remember { mutableStateOf("") }
    var settingsApp by remember { mutableStateOf("") }
    val context = LocalContext.current

    Scaffold(
        topBar = {
            TopAppBar(
                title = { Text("mghub") },
                actions = {
                    TextButton(onClick = onOpenClipboard) { Text("Clipboard") }
                    IconButton(onClick = { showSettings = true }) {
                        Icon(
                            painter = painterResource(R.drawable.ic_settings),
                            contentDescription = "Settings",
                            tint = MaterialTheme.colorScheme.onBackground,
                        )
                    }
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
                        Spacer(Modifier.height(UiConfig.CONTENT_PADDING))
                        Text("Starting hub…", style = MaterialTheme.typography.bodyMedium)
                    }
                }
                return@Column
            }

            LazyColumn(modifier = Modifier.fillMaxSize(), contentPadding = PaddingValues(bottom = UiConfig.LIST_BOTTOM_PADDING)) {
                item { SectionHeader("Paired devices") }
                if (state.devices.isEmpty()) {
                    item { EmptyHint("No paired devices yet. Tap “Pair device” to connect one on your network.") }
                }
                items(state.devices, key = { it.id }) { device ->
                    DeviceRow(
                        device = device,
                        paired = true,
                        onForget = { onForget(device.id) },
                        onSetPermission = { permission, enabled ->
                            onSetPermission(device.id, permission, enabled)
                        },
                        onLock = {
                            lockPin = ""
                            lockTarget = device
                        },
                        onFind = { onFind(device.id) },
                        onOpenUrl = {
                            urlText = ""
                            urlTarget = device
                        },
                        onCastAudio = { onCastAudio(device.id) },
                    )
                    HorizontalDivider()
                }

                if (state.streams.isNotEmpty()) {
                    item { SectionHeader("Media streams") }
                    items(
                        state.streams.asReversed(),
                        key = { "stream-${it.id}" },
                    ) { stream ->
                        StreamRow(
                            stream = stream,
                            onStop = { onStopStream(stream.id) },
                        )
                        HorizontalDivider()
                    }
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
                        onSetPermission = null,
                        onLock = null,
                        onFind = null,
                        onOpenUrl = null,
                        onCastAudio = null,
                    )
                    HorizontalDivider()
                }

                item {
                    Text(
                        text = "This device: ${state.selfName} · listening on port ${state.listenPort.toInt()}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        textAlign = TextAlign.Center,
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(
                                horizontal = UiConfig.SCREEN_PADDING,
                                vertical = UiConfig.STREAM_FOOTER_VERTICAL_PADDING,
                            ),
                    )
                }
            }
        }
    }

    lockTarget?.let { target ->
        AlertDialog(
            onDismissRequest = {
                lockTarget = null
                lockPin = ""
            },
            title = { Text("Lock ${target.name}") },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(UiConfig.FIELD_SPACING)) {
                    Text("Enter the device PIN if one is set on the target device.")
                    OutlinedTextField(
                        value = lockPin,
                        onValueChange = { lockPin = it },
                        singleLine = true,
                        label = { Text("PIN (optional)") },
                    )
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    val id = target.id
                    val pin = lockPin.trim().ifEmpty { null }
                    lockTarget = null
                    lockPin = ""
                    onLock(id, pin)
                }) { Text("Lock") }
            },
            dismissButton = {
                TextButton(onClick = {
                    lockTarget = null
                    lockPin = ""
                }) { Text("Cancel") }
            },
        )
    }

    if (showSettings && state != null) {
        AlertDialog(
            onDismissRequest = { showSettings = false },
            title = { Text("Hub settings") },
            text = {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING),
                ) {
                    Text(
                        text = "Remote lock policy for this device",
                        style = MaterialTheme.typography.titleSmall,
                    )
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text(
                            text = "Ask before locking",
                            style = MaterialTheme.typography.bodyMedium,
                            modifier = Modifier.weight(1f),
                        )
                        Switch(
                            checked = state.lockRequiresConfirmation,
                            onCheckedChange = onSetLockRequiresConfirmation,
                        )
                    }
                    Text(
                        text = if (state.hasLockPin) {
                            "A lock PIN is set on this device."
                        } else {
                            "No lock PIN is set (any paired device with Lock permission can lock this device)."
                        },
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(UiConfig.FIELD_SPACING),
                    ) {
                        OutlinedTextField(
                            value = settingsPin,
                            onValueChange = { settingsPin = it },
                            singleLine = true,
                            label = { Text("Lock PIN") },
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = {
                                val pin = settingsPin.trim()
                                if (pin.isNotEmpty()) {
                                    onSetLockPin(pin)
                                    settingsPin = ""
                                }
                            },
                            enabled = settingsPin.isNotBlank(),
                        ) { Text("Set") }
                        if (state.hasLockPin) {
                            TextButton(onClick = { onSetLockPin(null) }) { Text("Clear") }
                        }
                    }

                    HorizontalDivider()

                    Text(
                        text = "Blocked notification apps (sender-side filter)",
                        style = MaterialTheme.typography.titleSmall,
                    )
                    if (state.blockedNotificationApps.isEmpty()) {
                        Text(
                            text = "No apps blocked.",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    state.blockedNotificationApps.forEach { app ->
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.SpaceBetween,
                            modifier = Modifier.fillMaxWidth(),
                        ) {
                            Text(
                                text = app,
                                style = MaterialTheme.typography.bodySmall,
                                modifier = Modifier.weight(1f),
                            )
                            TextButton(onClick = { onSetNotificationAppBlocked(app, false) }) {
                                Text("Unblock")
                            }
                        }
                    }
                    Row(
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(UiConfig.FIELD_SPACING),
                    ) {
                        OutlinedTextField(
                            value = settingsApp,
                            onValueChange = { settingsApp = it },
                            singleLine = true,
                            label = { Text("App package / id") },
                            modifier = Modifier.weight(1f),
                        )
                        TextButton(
                            onClick = {
                                val app = settingsApp.trim()
                                if (app.isNotEmpty()) {
                                    onSetNotificationAppBlocked(app, true)
                                    settingsApp = ""
                                }
                            },
                            enabled = settingsApp.isNotBlank(),
                        ) { Text("Block") }
                    }

                    HorizontalDivider()

                    Row(horizontalArrangement = Arrangement.spacedBy(UiConfig.FIELD_SPACING)) {
                        OutlinedButton(
                            onClick = {
                                runCatching {
                                    context.startActivity(
                                        Intent(Settings.ACTION_NOTIFICATION_LISTENER_SETTINGS),
                                    )
                                }
                            },
                        ) { Text("Notification access") }
                        OutlinedButton(
                            onClick = { LockAdapters.openAccessibilitySettings(context) },
                        ) { Text("Lock access") }
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = { showSettings = false }) { Text("Done") }
            },
        )
    }

    urlTarget?.let { target ->
        AlertDialog(
            onDismissRequest = {
                urlTarget = null
                urlText = ""
            },
            title = { Text("Open URL on ${target.name}") },
            text = {
                OutlinedTextField(
                    value = urlText,
                    onValueChange = { urlText = it },
                    singleLine = true,
                    label = { Text("URL") },
                    placeholder = { Text("https://example.com") },
                )
            },
            confirmButton = {
                TextButton(
                    onClick = {
                        val id = target.id
                        val url = urlText.trim()
                        urlTarget = null
                        urlText = ""
                        if (url.isNotEmpty()) onOpenUrl(id, url)
                    },
                    enabled = urlText.isNotBlank(),
                ) { Text("Open") }
            },
            dismissButton = {
                TextButton(onClick = {
                    urlTarget = null
                    urlText = ""
                }) { Text("Cancel") }
            },
        )
    }
}

@Composable
private fun DeviceRow(
    device: DeviceInfo,
    paired: Boolean,
    onForget: (() -> Unit)?,
    onSetPermission: ((UInt, Boolean) -> Unit)?,
    onLock: (() -> Unit)?,
    onFind: (() -> Unit)?,
    onOpenUrl: (() -> Unit)?,
    onCastAudio: (() -> Unit)?,
) {
    val status = buildString {
        append(
            when {
                device.online && device.address != null -> "Online · ${device.address}"
                device.online -> "Online"
                paired && device.address != null -> "Offline · ${device.address}"
                paired -> "Offline"
                else -> "Nearby · ${device.address ?: "?"}:${device.port.toInt()}"
            },
        )
        val presence = device.status
        if (presence != null) {
            val parts = buildList {
                presence.batteryPercent?.let { percent ->
                    add(
                        if (presence.charging) "${percent.toInt()}% charging"
                        else "${percent.toInt()}%",
                    )
                }
                if (presence.batteryPercent == null && presence.charging) add("charging")
                presence.network?.let { add(it) }
            }
            if (parts.isNotEmpty()) append(" · ").append(parts.joinToString(" · "))
        }
    }
    Column {
        ListItem(
            headlineContent = { Text(device.name) },
            supportingContent = { Text(status) },
            leadingContent = {
                Box(
                    modifier = Modifier
                        .size(UiConfig.ONLINE_DOT_SIZE)
                        .clip(CircleShape)
                        .background(
                            when {
                                device.online -> UiConfig.ONLINE_DOT_COLOR
                                paired -> MaterialTheme.colorScheme.outline
                                else -> MaterialTheme.colorScheme.tertiary
                            },
                        ),
                )
            },
            trailingContent = {
                if (paired && onForget != null) {
                    TextButton(onClick = onForget) { Text("Forget") }
                } else {
                    Text(
                        text = "Not paired",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }
            },
        )
        if (
            paired && onSetPermission != null && onLock != null && onFind != null &&
            onOpenUrl != null && onCastAudio != null
        ) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(horizontal = UiConfig.CONTENT_PADDING),
                horizontalArrangement = Arrangement.spacedBy(UiConfig.SMALL_SPACING),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TextButton(onClick = onLock) { Text("Lock") }
                TextButton(onClick = onFind) { Text("Ring") }
                TextButton(onClick = onOpenUrl) { Text("Open URL") }
                TextButton(onClick = onCastAudio) { Text("Cast audio") }
            }
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .horizontalScroll(rememberScrollState())
                    .padding(
                        start = UiConfig.CONTENT_PADDING,
                        end = UiConfig.CONTENT_PADDING,
                        bottom = UiConfig.PERMISSION_ROW_BOTTOM_PADDING,
                    ),
                horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                PermissionSwitch("Clipboard", PERM_CLIPBOARD, device.permissions, onSetPermission)
                PermissionSwitch("Notifications", PERM_NOTIFY, device.permissions, onSetPermission)
                PermissionSwitch("Lock", PERM_LOCK, device.permissions, onSetPermission)
                PermissionSwitch("Audio", PERM_AUDIO, device.permissions, onSetPermission)
                PermissionSwitch("Screen", PERM_SCREEN, device.permissions, onSetPermission)
                PermissionSwitch("Find", PERM_FIND, device.permissions, onSetPermission)
                PermissionSwitch("Links", PERM_URL, device.permissions, onSetPermission)
                PermissionSwitch("Status", PERM_STATUS, device.permissions, onSetPermission)
            }
        }
    }
}

@Composable
private fun StreamRow(
    stream: StreamInfo,
    onStop: () -> Unit,
) {
    val kindLabel = when (stream.kind) {
        StreamKind.AUDIO -> "Audio cast"
        StreamKind.VIDEO -> "Screen cast"
    }
    val directionLabel = when (stream.direction) {
        StreamDirection.SEND -> "to"
        StreamDirection.RECEIVE -> "from"
    }
    val statusLabel = when (stream.status) {
        StreamStatus.PENDING -> "Pending"
        StreamStatus.ACTIVE -> "Active"
        StreamStatus.ENDED -> "Ended"
        StreamStatus.FAILED -> "Failed"
    }
    val details = buildList {
        add("$directionLabel ${stream.peerName}")
        add(statusLabel)
        when (stream.kind) {
            StreamKind.AUDIO -> {
                stream.sampleRate?.let { add("${it.toInt() / 1000} kHz") }
                stream.channels?.let { add(if (it.toInt() == 1) "mono" else "${it.toInt()} ch") }
            }
            StreamKind.VIDEO -> {
                val width = stream.width
                val height = stream.height
                if (width != null && height != null) {
                    add("${width.toInt()}×${height.toInt()}")
                }
            }
        }
        stream.error?.let { add(it.take(UiConfig.TV_STREAM_DETAIL_MAX)) }
    }
    ListItem(
        headlineContent = { Text(kindLabel) },
        supportingContent = { Text(details.joinToString(" · ")) },
        trailingContent = {
            if (stream.status == StreamStatus.PENDING || stream.status == StreamStatus.ACTIVE) {
                TextButton(onClick = onStop) { Text("Stop") }
            }
        },
    )
}

@Composable
private fun PermissionSwitch(
    label: String,
    permission: UInt,
    permissions: UInt,
    onChange: (UInt, Boolean) -> Unit,
) {
    Row(
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(UiConfig.SMALL_SPACING),
    ) {
        Text(
            text = label,
            style = MaterialTheme.typography.labelSmall,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Switch(
            checked = (permissions and permission) != 0u,
            onCheckedChange = { enabled -> onChange(permission, enabled) },
        )
    }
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
            .padding(UiConfig.SCREEN_PADDING),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text("Pair a device", style = MaterialTheme.typography.headlineSmall)
        Spacer(Modifier.height(UiConfig.DIALOG_TITLE_SPACING))
        Button(
            onClick = onShowCode,
            modifier = Modifier.fillMaxWidth().height(UiConfig.PRIMARY_BUTTON_HEIGHT),
        ) {
            Text("Show pairing code")
        }
        Spacer(Modifier.height(UiConfig.PAIR_CHOOSER_SPACING))
        Text("or join another device", color = MaterialTheme.colorScheme.onSurfaceVariant)
        Spacer(Modifier.height(UiConfig.BUTTON_SPACING))
        OutlinedTextField(
            value = text,
            onValueChange = { text = it },
            modifier = Modifier.fillMaxWidth(),
            singleLine = true,
            label = { Text("Pairing link or host:port") },
            placeholder = { Text("mghub://pair?… or 192.168.1.20:41234") },
        )
        Spacer(Modifier.height(UiConfig.BUTTON_SPACING))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING),
        ) {
            OutlinedButton(
                onClick = onScan,
                modifier = Modifier.weight(1f).height(UiConfig.BUTTON_HEIGHT),
            ) {
                Text("Scan QR code")
            }
            Button(
                onClick = { onJoinText(text.trim()) },
                enabled = text.isNotBlank(),
                modifier = Modifier.weight(1f).height(UiConfig.BUTTON_HEIGHT),
            ) {
                Text("Join")
            }
        }
        Spacer(Modifier.height(UiConfig.HELP_TEXT_TOP_SPACING))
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
            .padding(horizontal = UiConfig.SCREEN_PADDING, vertical = UiConfig.CONTENT_PADDING),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Text("Pairing code", style = MaterialTheme.typography.titleLarge)
        Spacer(Modifier.height(UiConfig.OFFER_TITLE_SPACING))
        Surface(
            shape = RoundedCornerShape(UiConfig.QR_CORNER_RADIUS),
            color = Color.White,
            shadowElevation = UiConfig.QR_ELEVATION,
        ) {
            QrCodeView(
                payload = payload,
                modifier = Modifier
                    .size(UiConfig.QR_SIZE)
                    .padding(UiConfig.QR_INNER_PADDING),
            )
        }
        Spacer(Modifier.height(UiConfig.OFFER_DETAIL_SPACING))
        Text(
            text = "Expires in ${offer.expiresIn.toInt()} s",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (host != null && port != null) {
            Spacer(Modifier.height(UiConfig.SMALL_SPACING))
            Text(
                text = "Manual join address: $host:$port",
                style = MaterialTheme.typography.bodyMedium,
                fontWeight = FontWeight.Medium,
            )
        }
        Spacer(Modifier.height(UiConfig.BUTTON_SPACING))
        SelectionContainer {
            Text(
                text = payload,
                style = MaterialTheme.typography.bodySmall,
                fontFamily = FontFamily.Monospace,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                textAlign = TextAlign.Center,
            )
        }
        Spacer(Modifier.height(UiConfig.CONTENT_PADDING))
        Row(horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING)) {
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
        Spacer(Modifier.height(UiConfig.BUTTON_SPACING))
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
        modifier = Modifier.fillMaxSize().padding(UiConfig.SCREEN_PADDING),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = "${incoming.peerName} wants to pair",
            style = MaterialTheme.typography.headlineSmall,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(UiConfig.OFFER_DETAIL_SPACING))
        Text(
            text = "Make sure the other device shows the same code before accepting.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(UiConfig.SCREEN_PADDING))
        PairingCode(incoming.code)
        Spacer(Modifier.height(UiConfig.PAIR_ACTION_SPACING))
        Row(horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING)) {
            OutlinedButton(onClick = { onConfirm(false) }) { Text("Reject") }
            Button(onClick = { onConfirm(true) }) { Text("Accept") }
        }
    }
}

@Composable
private fun JoiningContent(joining: PairingState.Joining, onConfirm: (Boolean) -> Unit) {
    Column(
        modifier = Modifier.fillMaxSize().padding(UiConfig.SCREEN_PADDING),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.Center,
    ) {
        Text(
            text = "Pairing with ${joining.peerName}",
            style = MaterialTheme.typography.headlineSmall,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(UiConfig.OFFER_DETAIL_SPACING))
        Text(
            text = "Check that the other device shows this code.",
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
        Spacer(Modifier.height(UiConfig.SCREEN_PADDING))
        PairingCode(joining.code)
        Spacer(Modifier.height(UiConfig.PAIR_ACTION_SPACING))
        if (joining.canConfirm) {
            Row(horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING)) {
                OutlinedButton(onClick = { onConfirm(false) }) { Text("Cancel") }
                Button(onClick = { onConfirm(true) }) { Text("Confirm code") }
            }
        } else {
            Row(
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(UiConfig.BUTTON_SPACING),
            ) {
                CircularProgressIndicator(
                    modifier = Modifier.size(UiConfig.SPINNER_SIZE),
                    strokeWidth = UiConfig.SPINNER_STROKE,
                )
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
        fontSize = UiConfig.PAIR_CODE_FONT_SIZE,
        fontWeight = FontWeight.ExtraBold,
        fontFamily = FontFamily.Monospace,
        letterSpacing = UiConfig.PAIR_CODE_LETTER_SPACING,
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
        val quiet = UiConfig.QR_QUIET_ZONE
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
