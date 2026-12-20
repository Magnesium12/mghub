package dev.mghub.app

/**
 * Truncate [text] to at most [maxBytes] UTF-8 bytes without splitting a
 * Unicode code point. The core validates wire payload sizes in bytes.
 */
internal fun truncateUtf8(text: String, maxBytes: Int): String {
    if (maxBytes <= 0) return ""
    if (text.toByteArray(Charsets.UTF_8).size <= maxBytes) return text
    var used = 0
    val out = StringBuilder(text.length)
    var index = 0
    while (index < text.length) {
        val codePoint = text.codePointAt(index)
        val bytes = when {
            codePoint <= 0x7F -> 1
            codePoint <= 0x7FF -> 2
            codePoint <= 0xFFFF -> 3
            else -> 4
        }
        if (used + bytes > maxBytes) break
        out.appendCodePoint(codePoint)
        used += bytes
        index += Character.charCount(codePoint)
    }
    return out.toString()
}
