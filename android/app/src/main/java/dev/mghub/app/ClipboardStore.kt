package dev.mghub.app

import android.content.Context
import uniffi.mghub_ffi.ClipboardInfo

/** Most recent received clipboard, persisted so it survives process restarts. */
data class StoredClipboard(
    val text: String,
    val peerName: String,
    val receivedAt: ULong,
)

/**
 * Tiny SharedPreferences wrapper for the latest clipboard update. Core state
 * owns the live value; this only keeps the last received text available to
 * the UI after the foreground service is recreated.
 */
object ClipboardStore {
    private const val PREFS = "mghub_clipboard"
    private const val KEY_TEXT = "text"
    private const val KEY_PEER = "peer_name"
    private const val KEY_TIME = "received_at"

    fun save(context: Context, info: ClipboardInfo) {
        context.applicationContext
            .getSharedPreferences(PREFS, Context.MODE_PRIVATE)
            .edit()
            .putString(KEY_TEXT, info.text)
            .putString(KEY_PEER, info.peerName)
            .putLong(KEY_TIME, info.receivedAt.toLong())
            .apply()
    }

    fun load(context: Context): StoredClipboard? {
        val prefs = context.applicationContext.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
        val text = prefs.getString(KEY_TEXT, null) ?: return null
        return StoredClipboard(
            text = text,
            peerName = prefs.getString(KEY_PEER, null).orEmpty(),
            receivedAt = prefs.getLong(KEY_TIME, 0L).toULong(),
        )
    }
}
