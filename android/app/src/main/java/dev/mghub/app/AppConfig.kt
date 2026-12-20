package dev.mghub.app

/**
 * Shared audio-stream and lifecycle defaults for the Android adapters.
 * Values mirror the codec constants in `mghub-core` (Opus 48 kHz, 20 ms).
 */
internal object AppConfig {
    const val AUDIO_SAMPLE_RATE = 48_000
    const val AUDIO_CHANNELS = 2
    const val AUDIO_FRAME_MS = 20
    const val AUDIO_SAMPLES_PER_FRAME = AUDIO_SAMPLE_RATE / 1000 * AUDIO_FRAME_MS
    const val AUDIO_BYTES_PER_SAMPLE = 2
    const val AUDIO_FRAME_BYTES = AUDIO_SAMPLES_PER_FRAME * AUDIO_CHANNELS * AUDIO_BYTES_PER_SAMPLE
    const val CAPTURE_BUFFER_FRAMES = 4
    const val PLAYBACK_QUEUE_FRAMES = 16
    const val NODE_START_TIMEOUT_MS = 5_000L
    const val NODE_START_POLL_MS = 50L
    const val STATUS_INTERVAL_MS = 30_000L
    const val SHUTDOWN_TIMEOUT_MS = 1_500L
    const val AUDIO_PLAYBACK_POLL_MS = 100L
    const val NOTIFICATION_APP_NAME_MAX = 128
    const val NOTIFICATION_TITLE_MAX = 1024
    const val NOTIFICATION_BODY_MAX = 4096
    const val FILE_NAME_MAX_BYTES = 200
    const val FIND_VIBRATION_WAIT_MS = 0L
    const val FIND_VIBRATION_RING_MS = 800L
    const val FIND_VIBRATION_PAUSE_MS = 400L
    val FIND_VIBRATION_PATTERN = longArrayOf(
        FIND_VIBRATION_WAIT_MS,
        FIND_VIBRATION_RING_MS,
        FIND_VIBRATION_PAUSE_MS,
        FIND_VIBRATION_RING_MS,
    )
}
