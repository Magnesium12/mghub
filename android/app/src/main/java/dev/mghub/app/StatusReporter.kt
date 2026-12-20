package dev.mghub.app

import android.content.Context
import android.net.ConnectivityManager
import android.net.NetworkCapabilities
import android.os.BatteryManager
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import uniffi.mghub_ffi.MghubNode

/**
 * Pushes this device's battery/charging/network status into the core, which
 * broadcasts changes to connected peers for the device list.
 */
object StatusReporter {
    private const val INTERVAL_MS = AppConfig.STATUS_INTERVAL_MS

    fun start(context: Context, scope: CoroutineScope, node: MghubNode) {
        val app = context.applicationContext
        scope.launch {
            while (isActive) {
                val (battery, charging, network) = readStatus(app)
                runCatching { node.setLocalStatus(battery, charging, network) }
                delay(INTERVAL_MS)
            }
        }
    }

    private fun readStatus(context: Context): Triple<UByte?, Boolean, String?> {
        val batteryManager = context.getSystemService(BatteryManager::class.java)
        var percent: UByte? = null
        if (batteryManager != null) {
            val capacity = batteryManager.getIntProperty(BatteryManager.BATTERY_PROPERTY_CAPACITY)
            if (capacity in 0..100) percent = capacity.toUByte()
        }
        var charging = false
        if (batteryManager != null) {
            val status = batteryManager.getIntProperty(BatteryManager.BATTERY_PROPERTY_STATUS)
            charging = status == BatteryManager.BATTERY_STATUS_CHARGING ||
                status == BatteryManager.BATTERY_STATUS_FULL
        }
        return Triple(percent, charging, networkClass(context))
    }

    private fun networkClass(context: Context): String {
        val manager = context.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
            ?: return "offline"
        val network = manager.activeNetwork ?: return "offline"
        val capabilities = manager.getNetworkCapabilities(network) ?: return "offline"
        return when {
            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) -> "wifi"
            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) -> "cellular"
            capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) -> "ethernet"
            else -> "other"
        }
    }
}
