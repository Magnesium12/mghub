package dev.mghub.app

import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ListItem
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import uniffi.mghub_ffi.TransferDirection
import uniffi.mghub_ffi.TransferInfo
import uniffi.mghub_ffi.TransferStatus

/**
 * Row for one file transfer in the devices list.
 *
 * Like the rest of the UI this is a pure view of [TransferInfo]: all state
 * changes go through the callbacks, which call the core node.
 */
@Composable
internal fun TransferRow(
    transfer: TransferInfo,
    onAccept: () -> Unit,
    onDecline: () -> Unit,
    onCancel: () -> Unit,
) {
    ListItem(
        headlineContent = { Text(transfer.fileName) },
        supportingContent = {
            Column {
                Text(
                    text = transferSummary(transfer),
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                // Progress is inline so an active transfer stays visible while
                // the user is on the device list.
                if (transfer.status == TransferStatus.ACTIVE) {
                    val fraction = progressFraction(transfer)
                    LinearProgressIndicator(
                        progress = { fraction },
                        modifier = Modifier.fillMaxWidth().padding(top = 6.dp),
                    )
                }
            }
        },
        trailingContent = {
            TransferActions(transfer, onAccept, onDecline, onCancel)
        },
    )
}

/** Contextual buttons: only incoming offers can be accepted or declined. */
@Composable
private fun TransferActions(
    transfer: TransferInfo,
    onAccept: () -> Unit,
    onDecline: () -> Unit,
    onCancel: () -> Unit,
) {
    when {
        transfer.direction == TransferDirection.RECEIVE &&
            transfer.status == TransferStatus.PENDING -> {
            // Stacked because two buttons do not fit beside the row text on
            // narrow phones.
            Column(horizontalAlignment = Alignment.End) {
                TextButton(onClick = onAccept) { Text("Accept") }
                TextButton(onClick = onDecline) { Text("Decline") }
            }
        }
        transfer.status == TransferStatus.PENDING ||
            transfer.status == TransferStatus.ACTIVE -> {
            TextButton(onClick = onCancel) { Text("Cancel") }
        }
    }
}

private fun progressFraction(transfer: TransferInfo): Float {
    if (transfer.fileSize == 0UL) return 1f
    return (transfer.bytesTransferred.toFloat() / transfer.fileSize.toFloat())
        .coerceIn(0f, 1f)
}

/** Human-readable status line shared by all transfer states. */
private fun transferSummary(transfer: TransferInfo): String {
    val size = formatBytes(transfer.fileSize)
    val peer = transfer.peerName
    return when (transfer.status) {
        TransferStatus.PENDING -> when (transfer.direction) {
            TransferDirection.RECEIVE -> "$peer wants to send this file · $size"
            TransferDirection.SEND -> "Waiting for $peer to accept · $size"
        }
        TransferStatus.ACTIVE -> {
            val verb = when (transfer.direction) {
                TransferDirection.SEND -> "Sending to"
                TransferDirection.RECEIVE -> "Receiving from"
            }
            val done = formatBytes(transfer.bytesTransferred)
            "$verb $peer · $done / $size"
        }
        TransferStatus.COMPLETED -> when (transfer.direction) {
            TransferDirection.SEND -> "Sent to $peer · $size · checksum verified"
            TransferDirection.RECEIVE -> "Saved from $peer · $size · checksum verified"
        }
        TransferStatus.FAILED -> "Failed · ${transfer.error ?: "unknown error"}"
        TransferStatus.CANCELLED -> "Cancelled · ${transfer.error ?: "cancelled"}"
    }
}

/** Compact binary size for labels (matches the Linux UI's format). */
internal fun formatBytes(bytes: ULong): String {
    val units = listOf("B", "KB", "MB", "GB")
    var value = bytes.toDouble()
    var unit = 0
    while (value >= 1024.0 && unit < units.lastIndex) {
        value /= 1024.0
        unit += 1
    }
    return if (unit == 0) "$bytes B" else "%.1f %s".format(value, units[unit])
}
