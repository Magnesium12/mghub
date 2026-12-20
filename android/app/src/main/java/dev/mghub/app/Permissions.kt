package dev.mghub.app

/**
 * Permission bits mirrored from `mghub-core/src/trust.rs`. Each bit controls
 * what a paired device may do on this device; the core owns the live values.
 */
internal val PERM_FILES: UInt = 1u shl 0
internal val PERM_CLIPBOARD: UInt = 1u shl 1
internal val PERM_NOTIFY: UInt = 1u shl 2
internal val PERM_LOCK: UInt = 1u shl 3
internal val PERM_AUDIO: UInt = 1u shl 4
internal val PERM_FIND: UInt = 1u shl 5
internal val PERM_URL: UInt = 1u shl 6
internal val PERM_STATUS: UInt = 1u shl 7
internal val PERM_SCREEN: UInt = 1u shl 8
