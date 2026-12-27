package com.syncdeck.session

import android.app.Activity
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.media.projection.MediaProjectionManager
import android.os.Build
import android.os.IBinder
import android.os.PowerManager
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import com.syncdeck.capture.AudioCastCapture
import com.syncdeck.capture.VideoCastEncoder
import com.syncdeck.control.ControlAccessibilityService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.BufferedWriter
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.InetSocketAddress
import java.net.Socket
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.min

enum class ClientSessionPhase {
    IDLE,
    CONNECTING,
    ACTIVE,
    RECONNECTING,
    DISCONNECTED
}

data class SessionUiState(
    val phase: ClientSessionPhase = ClientSessionPhase.IDLE,
    val sessionId: String? = null,
    val badge: String = "Cast + Control",
    val detail: String = "Not connected"
)

/**
 * Foreground service holding `PARTIAL_WAKE_LOCK` and maintaining persistent LAN session +
 * 2.5s heartbeats across screen lock and transient Wi-Fi drops.
 * Tears down `session_id` ONLY on explicit `ACTION_DISCONNECT`.
 */
class SyncDeckSessionService : Service() {

    companion object {
        const val ACTION_CONNECT = "com.syncdeck.action.CONNECT"
        const val ACTION_START_VIDEO_CAST = "com.syncdeck.action.START_VIDEO_CAST"
        const val ACTION_TOGGLE_MIC = "com.syncdeck.action.TOGGLE_MIC"
        const val ACTION_DISCONNECT = "com.syncdeck.action.DISCONNECT"
        const val EXTRA_HOST_IP = "host_ip"
        const val EXTRA_PORT = "port"
        const val EXTRA_MIC_ENABLED = "mic_enabled"
        const val EXTRA_PROJECTION_RESULT_CODE = "projection_result_code"
        const val EXTRA_PROJECTION_DATA = "projection_data"

        private const val CHANNEL_ID = "syncdeck_session"
        private const val NOTIFICATION_ID = 1001

        private val _state = MutableStateFlow(SessionUiState())
        val state: StateFlow<SessionUiState> = _state.asStateFlow()
    }

    private val scope = CoroutineScope(SupervisorJob() + Dispatchers.IO)
    private var sessionJob: Job? = null
    private var wakeLock: PowerManager.WakeLock? = null

    private val explicitDisconnectRequested = AtomicBoolean(false)
    private val seqCounter = AtomicLong(1L)

    private var activeSessionId: String? = null
    private var activeLeaseToken: String? = null
    private var activeHostIp: String? = null
    private var activePort: Int = 55100
    private var mediaUdpPort: Int = 55101
    private var heartbeatMs: Long = 2_500L
    private var videoEncoder: VideoCastEncoder? = null
    private var audioCapture: AudioCastCapture? = null

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        when (intent?.action) {
            ACTION_CONNECT -> {
                val hostIp = intent.getStringExtra(EXTRA_HOST_IP) ?: return START_NOT_STICKY
                val port = intent.getIntExtra(EXTRA_PORT, 55100)
                activeHostIp = hostIp
                activePort = port
                explicitDisconnectRequested.set(false)
                ensureForeground("Connecting to $hostIp:$port", includeMediaProjection = false)
                acquireWakeLock()
                startPersistentLoop(hostIp, port)
            }
            ACTION_START_VIDEO_CAST -> {
                val resultCode = intent.getIntExtra(EXTRA_PROJECTION_RESULT_CODE, Activity.RESULT_CANCELED)
                @Suppress("DEPRECATION")
                val data: Intent? = intent.getParcelableExtra(EXTRA_PROJECTION_DATA)
                val hostIp = activeHostIp
                if (resultCode == Activity.RESULT_OK && data != null && hostIp != null) {
                    runCatching {
                        ensureForeground("Casting 1080p60 screen", includeMediaProjection = true)
                        val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                        val projection = mpm.getMediaProjection(resultCode, data)
                        videoEncoder?.stop()
                        audioCapture?.stop()
                        videoEncoder = VideoCastEncoder(
                            context = applicationContext,
                            mediaProjection = projection,
                            hostIp = hostIp,
                            mediaUdpPort = mediaUdpPort,
                            signalingPort = activePort
                        ).also { it.start() }
                        audioCapture = AudioCastCapture(
                            mediaProjection = projection,
                            hostIp = hostIp,
                            mediaUdpPort = mediaUdpPort
                        ).also { it.start() }
                    }.onFailure { err ->
                        _state.value = _state.value.copy(detail = "Cast start error: ${err.message}")
                    }
                }
            }
            ACTION_TOGGLE_MIC -> {
                val enabled = intent.getBooleanExtra(EXTRA_MIC_ENABLED, true)
                audioCapture?.setMicEnabled(enabled)
            }
            ACTION_DISCONNECT -> {
                explicitDisconnectRequested.set(true)
                scope.launch {
                    sendExplicitDisconnectBestEffort()
                    teardownService()
                }
            }
        }
        return START_STICKY
    }

    private var currentSocket: Socket? = null

    private fun startPersistentLoop(hostIp: String, port: Int) {
        sessionJob?.cancel()
        sessionJob = scope.launch {
            var backoffMs = 500L

            while (isActive && !explicitDisconnectRequested.get()) {
                try {
                    _state.value = _state.value.copy(
                        phase = if (activeSessionId == null) {
                            ClientSessionPhase.CONNECTING
                        } else {
                            ClientSessionPhase.RECONNECTING
                        },
                        detail = if (activeSessionId == null) {
                            "Handshaking with $hostIp:$port"
                        } else {
                            "Reattaching session $activeSessionId"
                        }
                    )

                    val socket = Socket()
                    socket.tcpNoDelay = true
                    socket.soTimeout = (heartbeatMs * 3).toInt()
                    socket.connect(InetSocketAddress(hostIp, port), 5_000)
                    currentSocket = socket

                    val writer = BufferedWriter(OutputStreamWriter(socket.getOutputStream(), Charsets.UTF_8))
                    val reader = BufferedReader(InputStreamReader(socket.getInputStream(), Charsets.UTF_8))

                    if (activeSessionId == null || activeLeaseToken == null) {
                        performHandshake(writer, reader)
                    } else {
                        performSilentReattach(writer, reader)
                    }

                    backoffMs = 500L
                    _state.value = SessionUiState(
                        phase = ClientSessionPhase.ACTIVE,
                        sessionId = activeSessionId,
                        badge = "Cast + Control",
                        detail = "Active ($hostIp:$port)"
                    )
                    updateNotification("Active session: ${activeSessionId ?: "-"}")

                    // Async reader consumes Pong, instant Control events, and desktop-initiated Disconnect
                    // without uncaught exceptions cancelling the parent reconnect loop.
                    val readerFailed = AtomicBoolean(false)
                    val readerJob = launch {
                        runCatching {
                            while (isActive && !explicitDisconnectRequested.get()) {
                                val line = reader.readLine()
                                    ?: throw IllegalStateException("Receiver closed socket")
                                val msg = JSONObject(line)
                                when (msg.optString("message_type")) {
                                    "pong" -> Unit
                                    "reconnect_ack" -> {
                                        if (msg.optBoolean("idr_requested", false)) {
                                            videoEncoder?.requestSyncFrame()
                                        }
                                    }
                                    "control" -> {
                                        msg.optJSONObject("event")?.let { evt ->
                                            ControlAccessibilityService.dispatchControlEvent(evt)
                                        }
                                    }
                                    "disconnect" -> {
                                        explicitDisconnectRequested.set(true)
                                        teardownService()
                                        break
                                    }
                                }
                            }
                        }.onFailure {
                            readerFailed.set(true)
                            runCatching { socket.close() }
                        }
                    }

                    try {
                        while (isActive && !readerFailed.get() && !explicitDisconnectRequested.get()) {
                            val ping = JSONObject().apply {
                                put("message_type", "ping")
                                put("session_id", activeSessionId)
                                put("seq", seqCounter.getAndIncrement())
                                put("timestamp_ms", System.currentTimeMillis())
                            }
                            writer.write(ping.toString())
                            writer.write("\n")
                            writer.flush()
                            delay(heartbeatMs)
                        }
                        if (readerFailed.get() && !explicitDisconnectRequested.get()) {
                            throw IllegalStateException("Signaling reader dropped")
                        }
                    } finally {
                        readerJob.cancel()
                    }
                } catch (_: Exception) {
                    runCatching { currentSocket?.close() }
                    currentSocket = null

                    if (explicitDisconnectRequested.get()) break

                    _state.value = _state.value.copy(
                        phase = ClientSessionPhase.RECONNECTING,
                        sessionId = activeSessionId,
                        detail = "Connection lost; retrying in ${backoffMs}ms (session held)"
                    )
                    updateNotification("Reconnecting (session held)...")
                    delay(backoffMs)
                    backoffMs = min(backoffMs * 2, 8_000L)
                }
            }
        }
    }

    private fun performHandshake(writer: BufferedWriter, reader: BufferedReader) {
        val req = JSONObject().apply {
            put("protocol_version", "1.0")
            put("client", JSONObject().apply {
                put("os", "android")
                put("app_version", "0.1.0")
                put("device_name", Build.MODEL)
            })
            put("capabilities", JSONObject().apply {
                put("video_codecs", JSONArray(listOf("h264", "hevc")))
                put("audio_tracks", JSONArray(listOf("game", "mic")))
                put("control", true)
                put("keymap", true)
                put("max_fps", 60)
            })
            put("persistence", JSONObject().apply {
                put("heartbeat_ms", 2500)
                put("lease_ttl_ms", 60000)
                put("auto_reconnect", true)
            })
        }
        writer.write(req.toString())
        writer.write("\n")
        writer.flush()

        val respLine = reader.readLine() ?: throw IllegalStateException("Empty handshake reply")
        val resp = JSONObject(respLine)
        activeSessionId = resp.getString("session_id")
        activeLeaseToken = resp.getString("lease_token")
        mediaUdpPort = resp.optInt("media_udp_port", 55101)
        heartbeatMs = resp.optJSONObject("persistence")?.optLong("heartbeat_ms", 2500L) ?: 2500L
    }

    private fun performSilentReattach(writer: BufferedWriter, reader: BufferedReader) {
        val req = JSONObject().apply {
            put("message_type", "reconnect_request")
            put("session_id", activeSessionId)
            put("lease_token", activeLeaseToken)
            put("seq", seqCounter.getAndIncrement())
            put("last_acked_media_seq", 0)
            put("timestamp_ms", System.currentTimeMillis())
        }
        writer.write(req.toString())
        writer.write("\n")
        writer.flush()

        val ackLine = reader.readLine() ?: throw IllegalStateException("Empty reconnect ack")
        val ack = JSONObject(ackLine)
        if (ack.optString("message_type") != "reconnect_ack") {
            throw IllegalStateException("Reattach rejected: $ackLine")
        }
        if (ack.optBoolean("idr_requested", false)) {
            videoEncoder?.requestSyncFrame()
        }
    }

    private fun sendExplicitDisconnectBestEffort() {
        val sid = activeSessionId ?: return
        val token = activeLeaseToken ?: return
        val socket = currentSocket ?: return
        runCatching {
            val writer = BufferedWriter(OutputStreamWriter(socket.getOutputStream(), Charsets.UTF_8))
            val msg = JSONObject().apply {
                put("message_type", "disconnect")
                put("session_id", sid)
                put("lease_token", token)
                put("seq", seqCounter.getAndIncrement())
                put("timestamp_ms", System.currentTimeMillis())
                put("disconnect_reason", "user_initiated")
            }
            writer.write(msg.toString())
            writer.write("\n")
            writer.flush()
            socket.close()
        }
    }

    private fun teardownService() {
        videoEncoder?.stop()
        videoEncoder = null
        audioCapture?.stop()
        audioCapture = null
        sessionJob?.cancel()
        runCatching { currentSocket?.close() }
        currentSocket = null
        activeSessionId = null
        activeLeaseToken = null
        releaseWakeLock()
        _state.value = SessionUiState(
            phase = ClientSessionPhase.DISCONNECTED,
            sessionId = null,
            detail = "Disconnected by user"
        )
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    private fun acquireWakeLock() {
        if (wakeLock?.isHeld == true) return
        val pm = getSystemService(Context.POWER_SERVICE) as PowerManager
        wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "SyncDeck::LanSessionLock").apply {
            setReferenceCounted(false)
            acquire(12 * 60 * 60 * 1000L)
        }
    }

    private fun releaseWakeLock() {
        wakeLock?.let { lock ->
            if (lock.isHeld) lock.release()
        }
        wakeLock = null
    }

    private fun ensureForeground(statusText: String, includeMediaProjection: Boolean) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            "SyncDeck LAN Session",
            NotificationManager.IMPORTANCE_LOW
        )
        nm.createNotificationChannel(channel)
        val fgsType = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            if (includeMediaProjection) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC or
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION
            } else {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            }
        } else {
            0
        }
        ServiceCompat.startForeground(this, NOTIFICATION_ID, buildNotification(statusText), fgsType)
    }

    private fun updateNotification(statusText: String) {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.notify(NOTIFICATION_ID, buildNotification(statusText))
    }

    private fun buildNotification(statusText: String): Notification {
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setContentTitle("SyncDeck Cast Bridge")
            .setContentText(statusText)
            .setSmallIcon(android.R.drawable.stat_sys_data_bluetooth)
            .setOngoing(true)
            .build()
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15/16/17+ safety hook if a dataSync FGS hits the OS time limit.
        if (!explicitDisconnectRequested.get()) {
            updateNotification("Session paused by OS FGS timeout; tap Cast to resume")
        }
        stopSelf()
    }

    override fun onDestroy() {
        releaseWakeLock()
        scope.cancel()
        super.onDestroy()
    }
}
