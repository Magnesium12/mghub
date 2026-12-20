package dev.mghub.app

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

/** Section title used by the devices and send-file lists. */
@Composable
internal fun SectionHeader(title: String) {
    Text(
        text = title,
        style = MaterialTheme.typography.titleSmall,
        color = MaterialTheme.colorScheme.primary,
        modifier = Modifier.padding(
            start = UiConfig.SECTION_START_PADDING,
            end = UiConfig.SECTION_START_PADDING,
            top = UiConfig.SECTION_TOP_PADDING,
            bottom = UiConfig.SMALL_SPACING,
        ),
    )
}

/** Muted one-line hint shown when a list has no rows. */
@Composable
internal fun EmptyHint(text: String) {
    Text(
        text = text,
        style = MaterialTheme.typography.bodyMedium,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        modifier = Modifier.padding(
            horizontal = UiConfig.SECTION_START_PADDING,
            vertical = UiConfig.EMPTY_HINT_VERTICAL_PADDING,
        ),
    )
}

/** Red banner for core notices and UI-triggered action failures. */
@Composable
fun ErrorBanner(message: String) {
    Surface(
        color = MaterialTheme.colorScheme.errorContainer,
        contentColor = MaterialTheme.colorScheme.onErrorContainer,
        modifier = Modifier.fillMaxWidth(),
    ) {
        Text(
            text = message,
            style = MaterialTheme.typography.bodyMedium,
            modifier = Modifier.padding(
                horizontal = UiConfig.BANNER_PADDING_HORIZONTAL,
                vertical = UiConfig.BANNER_PADDING_VERTICAL,
            ),
        )
    }
}
