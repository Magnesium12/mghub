package dev.mghub.app

import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/** Centralized visual tokens and UI timing for the Compose screens. */
internal object UiConfig {
    const val ERROR_BANNER_TIMEOUT_MS = 8_000L
    const val CLIPBOARD_PREVIEW_LENGTH = 140
    const val TV_STREAM_DETAIL_MAX = 80
    const val QR_QUIET_ZONE = 4
    const val SCANNER_LOCK_MS = 2_500L

    val ONLINE_DOT_SIZE = 10.dp
    val ONLINE_DOT_COLOR = Color(0xFF3FB950)
    val DARK_PRIMARY = Color(0xFF58A6FF)
    val LIGHT_PRIMARY = Color(0xFF1B6FC4)

    // Console-inspired dark palette shared by every screen.
    val BACKGROUND = Color(0xFF0D1117)
    val SURFACE = Color(0xFF161B22)
    val SURFACE_RAISED = Color(0xFF21262D)
    val TEXT_PRIMARY = Color(0xFFE6EDF3)
    val TEXT_SECONDARY = Color(0xFF8B949E)
    val ACCENT = Color(0xFF58A6FF)
    val BORDER = Color(0xFF30363D)
    val SUCCESS = Color(0xFF3FB950)
    val WARNING = Color(0xFFD29922)
    val ERROR = Color(0xFFF85149)

    val FIND_ALERT_BACKGROUND = BACKGROUND
    val FIND_ALERT_FOREGROUND = TEXT_PRIMARY
    val FIND_ALERT_PADDING = 32.dp

    val SCREEN_PADDING = 24.dp
    val CONTENT_PADDING = 16.dp
    val SECTION_START_PADDING = 20.dp
    val SECTION_TOP_PADDING = 18.dp
    val EMPTY_HINT_VERTICAL_PADDING = 14.dp
    val STREAM_FOOTER_VERTICAL_PADDING = 20.dp
    val PERMISSION_ROW_BOTTOM_PADDING = 6.dp
    val BANNER_PADDING_HORIZONTAL = 16.dp
    val BANNER_PADDING_VERTICAL = 12.dp
    val SMALL_SPACING = 4.dp
    val FIELD_SPACING = 8.dp
    val BUTTON_SPACING = 12.dp
    val PRIMARY_BUTTON_HEIGHT = 52.dp
    val BUTTON_HEIGHT = 48.dp
    val QR_SIZE = 260.dp
    val QR_INNER_PADDING = 14.dp
    val QR_CORNER_RADIUS = 20.dp
    val QR_ELEVATION = 2.dp
    val PAIR_CODE_FONT_SIZE = 42.sp
    val PAIR_CODE_LETTER_SPACING = 4.sp
    val SPINNER_SIZE = 22.dp
    val SPINNER_STROKE = 2.5.dp

    val LIST_BOTTOM_PADDING = 24.dp
    val SECTION_SPACING = 14.dp
    val CARD_PADDING = 16.dp
    val CARD_CORNER_RADIUS = 12.dp
    val CARD_VERTICAL_PADDING = 12.dp
    val PROGRESS_TOP_PADDING = 6.dp
    val SCANNER_ERROR_PADDING = 32.dp
    val SCANNER_HINT_SPACING = 6.dp
    val SCANNER_BAR_PADDING = 8.dp
    val SCANNER_HINT_PADDING = 24.dp
    val DIALOG_TITLE_SPACING = 20.dp
    val PAIR_CHOOSER_SPACING = 22.dp
    val HELP_TEXT_TOP_SPACING = 18.dp
    val OFFER_TITLE_SPACING = 14.dp
    val OFFER_DETAIL_SPACING = 10.dp
    val PAIR_ACTION_SPACING = 28.dp
}
