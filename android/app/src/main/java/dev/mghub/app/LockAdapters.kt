package dev.mghub.app

import android.accessibilityservice.AccessibilityService
import android.app.admin.DeviceAdminReceiver
import android.app.admin.DevicePolicyManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.provider.Settings
import android.view.accessibility.AccessibilityEvent

/**
 * Remote lock adapters. The accessibility service can perform the global lock
 * screen action on Android 9+; if the user instead enrolled the device admin
 * receiver, `DevicePolicyManager.lockNow()` is the fallback.
 */
object LockAdapters {
    fun performLock(context: Context): Boolean {
        val service = LockAccessibilityService.instance
        if (service != null &&
            service.performGlobalAction(AccessibilityService.GLOBAL_ACTION_LOCK_SCREEN)
        ) {
            return true
        }
        val dpm = context.getSystemService(Context.DEVICE_POLICY_SERVICE) as? DevicePolicyManager
            ?: return false
        val admin = ComponentName(context, LockDeviceAdmin::class.java)
        if (dpm.isAdminActive(admin)) {
            return runCatching {
                dpm.lockNow()
                true
            }.getOrDefault(false)
        }
        return false
    }

    fun openAccessibilitySettings(context: Context) {
        val intent = Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS).apply {
            addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }
        runCatching { context.startActivity(intent) }
    }
}

/** Keeps a reference to the enabled accessibility service for remote lock. */
class LockAccessibilityService : AccessibilityService() {
    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onDestroy() {
        if (instance === this) instance = null
        super.onDestroy()
    }

    override fun onInterrupt() {}

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {}

    companion object {
        @Volatile
        var instance: LockAccessibilityService? = null
            private set
    }
}

/** Optional DeviceAdmin fallback granting force-lock only. */
class LockDeviceAdmin : DeviceAdminReceiver()
