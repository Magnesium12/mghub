package dev.mghub.app

import android.content.ContentValues
import android.content.Context
import android.net.Uri
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import java.io.File
import java.util.UUID

/**
 * Android file adapters around the platform-independent Rust transfer engine.
 *
 * The core only reads/writes ordinary filesystem paths. On Android:
 * - outgoing shares arrive as `content://` URIs, so we copy them into an app
 *   cache folder with a plain path the core can stream;
 * - incoming files are streamed by the core into an app staging folder and
 *   then copied into MediaStore Downloads (SAF-compatible, no storage
 *   permission needed on API 29+).
 */

/**
 * Directory where the core streams incoming files before HubService imports
 * them into MediaStore. Keeping this here avoids repeating the path policy.
 */
fun incomingStagingDir(context: Context): String =
    File(context.cacheDir, "incoming").apply { mkdirs() }.absolutePath

/** Copy a shared `content://` URI into the cache and return the staged file. */
fun stageSharedUri(context: Context, uri: Uri): File {
    val resolver = context.contentResolver
    val displayName = queryDisplayName(context, uri) ?: "shared-file"
    val safeName = sanitizeFileName(displayName)
    // A fresh folder per share keeps same-named concurrent shares apart and
    // avoids overwriting a file still queued for sending.
    val dir = File(context.cacheDir, "shared/${UUID.randomUUID()}").apply { mkdirs() }
    val target = File(dir, safeName)
    val input = resolver.openInputStream(uri)
        ?: throw IllegalStateException("Cannot open the shared file")
    input.use { source ->
        target.outputStream().use { destination ->
            source.copyTo(destination)
        }
    }
    return target
}

/** Copy a completed received file into the shared Downloads collection. */
fun importToDownloads(context: Context, source: File, displayName: String): Uri? {
    val resolver = context.contentResolver
    val values = ContentValues().apply {
        put(MediaStore.Downloads.DISPLAY_NAME, sanitizeFileName(displayName))
        put(MediaStore.Downloads.MIME_TYPE, mimeTypeFor(displayName))
        put(MediaStore.Downloads.IS_PENDING, 1)
    }
    val collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI
    val uri = resolver.insert(collection, values) ?: return null
    try {
        val output = resolver.openOutputStream(uri)
            ?: throw IllegalStateException("Cannot open Downloads destination")
        output.use { destination ->
            source.inputStream().use { input -> input.copyTo(destination) }
        }
        val done = ContentValues().apply { put(MediaStore.Downloads.IS_PENDING, 0) }
        resolver.update(uri, done, null, null)
        return uri
    } catch (t: Throwable) {
        // Do not leave a pending/partial entry visible in Downloads.
        runCatching { resolver.delete(uri, null, null) }
        throw t
    }
}

/** Best-effort display name from a content URI (falls back to its last segment). */
private fun queryDisplayName(context: Context, uri: Uri): String? {
    val projection = arrayOf(OpenableColumns.DISPLAY_NAME)
    context.contentResolver.query(uri, projection, null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) {
            val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
            if (index >= 0) {
                val value = cursor.getString(index)
                if (!value.isNullOrBlank()) return value
            }
        }
    }
    return uri.lastPathSegment?.substringAfterLast('/')
}

/** Strip path separators/control characters and bound the name length. */
fun sanitizeFileName(name: String): String {
    val cleaned = buildString {
        for (ch in name) {
            if (ch == '/' || ch == '\\' || ch.code < 0x20 || ch == '\u007f') continue
            append(ch)
        }
    }.trim().let { if (it == "." || it == "..") "" else it }
    val bounded = if (cleaned.length > 200) cleaned.take(200) else cleaned
    return bounded.ifEmpty { "file" }
}

private fun mimeTypeFor(name: String): String {
    val extension = name.substringAfterLast('.', "").lowercase()
    if (extension.isEmpty()) return "application/octet-stream"
    return MimeTypeMap.getSingleton().getMimeTypeFromExtension(extension)
        ?: "application/octet-stream"
}
