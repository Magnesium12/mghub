package dev.mghub.app

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp

/** Full-screen find/ring alert shown over the app until the user taps Stop. */
@Composable
internal fun FindAlertOverlay(peerName: String, onStop: () -> Unit) {
    Surface(
        modifier = Modifier.fillMaxSize(),
        color = UiConfig.FIND_ALERT_BACKGROUND,
        contentColor = UiConfig.FIND_ALERT_FOREGROUND,
    ) {
        Column(
            modifier = Modifier.fillMaxSize().padding(UiConfig.FIND_ALERT_PADDING),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.Center,
        ) {
            Text(
                text = "Find my device",
                style = MaterialTheme.typography.headlineMedium,
                fontWeight = FontWeight.Bold,
            )
            Spacer(Modifier.height(UiConfig.CONTENT_PADDING))
            Text(
                text = "$peerName is looking for this device",
                style = MaterialTheme.typography.titleLarge,
                textAlign = TextAlign.Center,
            )
            Spacer(Modifier.height(UiConfig.PAIR_ACTION_SPACING))
            Button(onClick = onStop) {
                Text("Stop")
            }
        }
    }
}
