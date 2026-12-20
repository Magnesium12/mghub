//! Centralized UI layout, timing and adapter defaults for the Linux app.

pub mod ui {
    /// Main window dimensions.
    pub const WINDOW_WIDTH: i32 = 480;
    pub const WINDOW_HEIGHT: i32 = 760;
    /// Shared spacing scale (logical pixels).
    pub const SPACING_TINY: i32 = 2;
    pub const SPACING_SMALL: i32 = 4;
    pub const SPACING_INLINE: i32 = 6;
    pub const SPACING_ROW: i32 = 8;
    pub const SPACING_BUTTONS: i32 = 10;
    pub const SPACING: i32 = 12;
    pub const SPACING_LARGE: i32 = 18;
    pub const SPACING_XLARGE: i32 = 24;
    /// Width of the centered pairing/transfer page column.
    pub const PAGE_WIDTH: i32 = 360;
    /// Spacing/margins shared by device and pairing views.
    pub const CONTENT_MARGIN: i32 = 18;
    pub const PAGE_MARGIN: i32 = 24;
    /// Dialog widths/heights.
    pub const URL_DIALOG_WIDTH: i32 = 360;
    pub const PIN_DIALOG_WIDTH: i32 = 340;
    pub const SETTINGS_DIALOG_WIDTH: i32 = 400;
    pub const SETTINGS_DIALOG_HEIGHT: i32 = 460;
    /// Find/ring alert window geometry and repeat cadence.
    pub const FIND_ALERT_WIDTH: i32 = 420;
    pub const FIND_ALERT_HEIGHT: i32 = 320;
    pub const FIND_ALERT_MARGIN: i32 = 32;
    pub const FIND_ALERT_INTERVAL_SECS: u32 = 2;
    pub const FIND_ALERT_SPACING: i32 = 20;
    /// Local action-error banner visibility.
    pub const ERROR_BANNER_TIMEOUT_SECS: u32 = 6;
    /// QR code rendering constants.
    pub const QR_SIZE: i32 = 280;
    pub const QR_QUIET_ZONE: usize = 4;
    pub const QR_CORNER_RADIUS: f64 = 18.0;
    /// Paired device permission grid: two columns.
    pub const PERMISSION_COLUMNS: i32 = 2;
    pub const PERMISSION_GRID_COLUMN_SPACING: u32 = 10;
    /// Overflow menu vertical item spacing and outer margin.
    pub const MENU_MARGIN: i32 = 6;
    /// Maximum characters shown per line for the pairing payload label.
    pub const OFFER_PAYLOAD_MAX_CHARS: i32 = 44;
    /// Width of the inline progress bar in transfer rows.
    pub const TRANSFER_PROGRESS_WIDTH: i32 = 110;
    /// Typography for the large pairing code.
    pub const PAIR_CODE_FONT_PX: u32 = 42;
    pub const PAIR_CODE_FONT_WEIGHT: u32 = 800;
    pub const PAIR_CODE_LETTER_SPACING_PX: u32 = 10;
    pub const PAIR_CODE_PADDING_LEFT_PX: u32 = 10;
    /// Colors used by CSS for pairing codes and find alerts.
    pub const FIND_ALERT_BACKGROUND: &str = "#1b1b1f";
    pub const FIND_ALERT_FOREGROUND: &str = "#ffffff";
    /// Poll cadence while a source refresh is in flight in the cast dialog.
    pub const SOURCE_REFRESH_POLL_MS: u64 = 100;
}

pub mod adapters {
    use std::time::Duration;

    /// Clipboard poll cadence on X11.
    pub const CLIPBOARD_X11_POLL_INTERVAL: Duration = Duration::from_millis(500);
    /// Presence publishing cadence.
    pub const STATUS_REPORT_INTERVAL: Duration = Duration::from_secs(30);
    /// Desktop notification preview limits (in characters).
    pub const NOTIFICATION_TITLE_PREVIEW: usize = 80;
    pub const NOTIFICATION_BODY_PREVIEW: usize = 240;
    /// PulseAudio connection/operation timeout for monitor discovery.
    pub const PULSE_DISCOVERY_TIMEOUT: Duration = Duration::from_secs(2);
    /// Maximum queued 20 ms audio frames handed to the playback callback.
    pub const PLAYBACK_QUEUE_FRAMES: usize = 16;
    /// Grace period for the Tokio runtime to finish tasks during app exit.
    pub const RUNTIME_SHUTDOWN_TIMEOUT_MS: u64 = 500;
}
