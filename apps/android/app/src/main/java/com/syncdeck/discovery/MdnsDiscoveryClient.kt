package com.syncdeck.discovery

import android.content.Context
import android.net.nsd.NsdManager
import android.net.nsd.NsdServiceInfo
import android.net.wifi.WifiManager
import android.os.Build
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import java.net.Inet4Address
import java.nio.charset.StandardCharsets
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Executors
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

data class DiscoveredReceiver(
    val serviceName: String,
    val hostIp: String,
    val port: Int,
    val hostOs: String,
    val badge: String = "Cast + Control"
)

/**
 * Discovers `_lanbridge._tcp` receivers over local LAN / PC Hotspot across Android 10–17+.
 * Uses IPv4 preference on dual-stack Android 14–17+ and strict sequential resolve locking on API 29–33.
 */
class MdnsDiscoveryClient(context: Context) {

    companion object {
        const val SERVICE_TYPE = "_lanbridge._tcp"
    }

    private val nsdManager = context.getSystemService(Context.NSD_SERVICE) as NsdManager
    private val wifiManager = context.applicationContext.getSystemService(Context.WIFI_SERVICE) as WifiManager
    private val resolveExecutor = Executors.newSingleThreadExecutor()
    private val legacyResolveLock = Semaphore(1)

    private var multicastLock: WifiManager.MulticastLock? = null
    private var discoveryListener: NsdManager.DiscoveryListener? = null
    private val activeCallbacks = CopyOnWriteArrayList<NsdManager.ServiceInfoCallback>()

    private val _receivers = MutableStateFlow<List<DiscoveredReceiver>>(emptyList())
    val receivers: StateFlow<List<DiscoveredReceiver>> = _receivers.asStateFlow()

    fun start() {
        if (discoveryListener != null) return

        runCatching {
            multicastLock = wifiManager.createMulticastLock("syncdeck-mdns").apply {
                setReferenceCounted(false)
                acquire()
            }
        }

        val listener = object : NsdManager.DiscoveryListener {
            override fun onDiscoveryStarted(regType: String) = Unit

            override fun onServiceFound(serviceInfo: NsdServiceInfo) {
                resolveService(serviceInfo)
            }

            override fun onServiceLost(serviceInfo: NsdServiceInfo) {
                _receivers.value = _receivers.value.filterNot {
                    it.serviceName == serviceInfo.serviceName
                }
            }

            override fun onDiscoveryStopped(serviceType: String) = Unit
            override fun onStartDiscoveryFailed(serviceType: String, errorCode: Int) = stop()
            override fun onStopDiscoveryFailed(serviceType: String, errorCode: Int) = stop()
        }

        discoveryListener = listener
        runCatching {
            nsdManager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, listener)
        }
    }

    fun restart() {
        stop()
        _receivers.value = emptyList()
        start()
    }

    fun stop() {
        discoveryListener?.let { listener ->
            runCatching { nsdManager.stopServiceDiscovery(listener) }
        }
        discoveryListener = null

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            for (cb in activeCallbacks) {
                runCatching { nsdManager.unregisterServiceInfoCallback(cb) }
            }
            activeCallbacks.clear()
        }

        multicastLock?.let { lock ->
            if (lock.isHeld) runCatching { lock.release() }
        }
        multicastLock = null
    }

    @Suppress("DEPRECATION")
    private fun resolveService(serviceInfo: NsdServiceInfo) {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val cb = object : NsdManager.ServiceInfoCallback {
                override fun onServiceInfoCallbackRegistrationFailed(errorCode: Int) = Unit
                override fun onServiceUpdated(updated: NsdServiceInfo) {
                    val preferred = updated.hostAddresses.firstOrNull { it is Inet4Address }
                        ?: updated.hostAddresses.firstOrNull()
                        ?: return
                    val ip = preferred.hostAddress?.substringBefore('%') ?: return
                    upsertReceiver(updated, ip)
                }
                override fun onServiceLost() = Unit
                override fun onServiceInfoCallbackUnregistered() = Unit
            }
            activeCallbacks.add(cb)
            runCatching {
                nsdManager.registerServiceInfoCallback(serviceInfo, resolveExecutor, cb)
            }
        } else {
            resolveExecutor.execute {
                val acquired = runCatching { legacyResolveLock.tryAcquire(2, TimeUnit.SECONDS) }
                    .getOrDefault(false)
                if (!acquired) return@execute
                runCatching {
                    nsdManager.resolveService(serviceInfo, object : NsdManager.ResolveListener {
                        override fun onResolveFailed(info: NsdServiceInfo, errorCode: Int) {
                            legacyResolveLock.release()
                        }

                        override fun onServiceResolved(resolved: NsdServiceInfo) {
                            val host = resolved.host?.hostAddress?.substringBefore('%')
                            if (host != null) {
                                upsertReceiver(resolved, host)
                            }
                            legacyResolveLock.release()
                        }
                    })
                }.onFailure {
                    legacyResolveLock.release()
                }
            }
        }
    }

    private fun upsertReceiver(info: NsdServiceInfo, hostIp: String) {
        val osBytes = info.attributes["os"]
        val hostOs = osBytes?.let { String(it, StandardCharsets.UTF_8) } ?: "desktop"
        val item = DiscoveredReceiver(
            serviceName = info.serviceName,
            hostIp = hostIp,
            port = info.port,
            hostOs = hostOs,
            badge = "Cast + Control"
        )
        val filtered = _receivers.value.filterNot { it.serviceName == item.serviceName }
        _receivers.value = filtered + item
    }
}
