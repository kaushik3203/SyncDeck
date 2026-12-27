package com.syncdeck.ui

import android.Manifest
import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.projection.MediaProjectionManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.content.ContextCompat
import androidx.compose.runtime.DisposableEffect
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.syncdeck.control.ControlAccessibilityService
import com.syncdeck.discovery.DiscoveredReceiver
import com.syncdeck.discovery.MdnsDiscoveryClient
import com.syncdeck.session.ClientSessionPhase
import com.syncdeck.session.SyncDeckSessionService

class MainActivity : ComponentActivity() {

    private lateinit var discoveryClient: MdnsDiscoveryClient

    private val notifPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ -> }

    private val audioPermLauncher = registerForActivityResult(
        ActivityResultContracts.RequestPermission()
    ) { _ ->
        val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
        projectionLauncher.launch(mpm.createScreenCaptureIntent())
    }

    private val projectionLauncher = registerForActivityResult(
        ActivityResultContracts.StartActivityForResult()
    ) { result ->
        if (result.resultCode == Activity.RESULT_OK && result.data != null) {
            val intent = Intent(this, SyncDeckSessionService::class.java).apply {
                action = SyncDeckSessionService.ACTION_START_VIDEO_CAST
                putExtra(SyncDeckSessionService.EXTRA_PROJECTION_RESULT_CODE, result.resultCode)
                putExtra(SyncDeckSessionService.EXTRA_PROJECTION_DATA, result.data)
            }
            startForegroundService(intent)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
            ContextCompat.checkSelfPermission(this, Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED
        ) {
            notifPermLauncher.launch(Manifest.permission.POST_NOTIFICATIONS)
        }
        discoveryClient = MdnsDiscoveryClient(this)
        discoveryClient.start()

        setContent {
            MaterialTheme {
                Surface(modifier = Modifier.fillMaxSize()) {
                    val receivers by discoveryClient.receivers.collectAsState()
                    val sessionState by SyncDeckSessionService.state.collectAsState()
                    var accessibilityReady by remember {
                        mutableStateOf(ControlAccessibilityService.isServiceConnected())
                    }
                    val lifecycleOwner = LocalLifecycleOwner.current
                    DisposableEffect(lifecycleOwner) {
                        val observer = LifecycleEventObserver { _, event ->
                            if (event == Lifecycle.Event.ON_RESUME) {
                                accessibilityReady = ControlAccessibilityService.isServiceConnected()
                            }
                        }
                        lifecycleOwner.lifecycle.addObserver(observer)
                        onDispose { lifecycleOwner.lifecycle.removeObserver(observer) }
                    }

                    SyncDeckHomeScreen(
                        receivers = receivers,
                        phase = sessionState.phase,
                        sessionId = sessionState.sessionId,
                        statusDetail = sessionState.detail,
                        accessibilityReady = accessibilityReady,
                        onConnectConfirmed = { hostIp, port ->
                            val intent = Intent(this, SyncDeckSessionService::class.java).apply {
                                action = SyncDeckSessionService.ACTION_CONNECT
                                putExtra(SyncDeckSessionService.EXTRA_HOST_IP, hostIp)
                                putExtra(SyncDeckSessionService.EXTRA_PORT, port)
                            }
                            startForegroundService(intent)
                        },
                        onStartCast = {
                            val granted = ContextCompat.checkSelfPermission(
                                this,
                                Manifest.permission.RECORD_AUDIO
                            ) == PackageManager.PERMISSION_GRANTED
                            if (granted) {
                                val mpm = getSystemService(Context.MEDIA_PROJECTION_SERVICE) as MediaProjectionManager
                                projectionLauncher.launch(mpm.createScreenCaptureIntent())
                            } else {
                                audioPermLauncher.launch(Manifest.permission.RECORD_AUDIO)
                            }
                        },
                        onRescanLan = { discoveryClient.restart() },
                        onOpenAccessibility = {
                            runCatching { startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)) }
                        },
                        onOpenAppInfo = {
                            runCatching {
                                startActivity(
                                    Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS).apply {
                                        data = Uri.fromParts("package", packageName, null)
                                    }
                                )
                            }
                        },
                        onOpenBatterySettings = {
                            runCatching {
                                startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
                            }
                        },
                        onToggleMic = { enabled ->
                            val intent = Intent(this, SyncDeckSessionService::class.java).apply {
                                action = SyncDeckSessionService.ACTION_TOGGLE_MIC
                                putExtra(SyncDeckSessionService.EXTRA_MIC_ENABLED, enabled)
                            }
                            startService(intent)
                        },
                        onDisconnect = {
                            val intent = Intent(this, SyncDeckSessionService::class.java).apply {
                                action = SyncDeckSessionService.ACTION_DISCONNECT
                            }
                            startService(intent)
                        }
                    )
                }
            }
        }
    }

    override fun onDestroy() {
        discoveryClient.stop()
        super.onDestroy()
    }
}

@Composable
private fun SyncDeckHomeScreen(
    receivers: List<DiscoveredReceiver>,
    phase: ClientSessionPhase,
    sessionId: String?,
    statusDetail: String,
    accessibilityReady: Boolean,
    onConnectConfirmed: (String, Int) -> Unit,
    onStartCast: () -> Unit,
    onRescanLan: () -> Unit,
    onOpenAccessibility: () -> Unit,
    onOpenAppInfo: () -> Unit,
    onOpenBatterySettings: () -> Unit,
    onToggleMic: (Boolean) -> Unit,
    onDisconnect: () -> Unit
) {
    var manualHost by remember { mutableStateOf("192.168.137.1") }
    var manualPort by remember { mutableStateOf("55100") }
    var pendingTarget by remember { mutableStateOf<Pair<String, Int>?>(null) }
    var showRestrictedDialog by remember { mutableStateOf(false) }
    var micEnabled by remember { mutableStateOf(true) }

    Column(modifier = Modifier.fillMaxSize().safeDrawingPadding().padding(16.dp)) {
        Text("SyncDeck (LAN Cast Source)", style = MaterialTheme.typography.headlineSmall)
        Spacer(Modifier.height(8.dp))

        Card(modifier = Modifier.fillMaxWidth()) {
            Column(modifier = Modifier.padding(12.dp)) {
                Text("Status: ${phase.name}", style = MaterialTheme.typography.titleMedium)
                Text(statusDetail, style = MaterialTheme.typography.bodyMedium)
                sessionId?.let {
                    Text("Session ID: $it", style = MaterialTheme.typography.bodySmall)
                }
                if (phase == ClientSessionPhase.ACTIVE) {
                    Spacer(Modifier.height(8.dp))
                    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        Button(onClick = onStartCast) {
                            Text("Start 1080p60 Cast")
                        }
                        Button(onClick = {
                            micEnabled = !micEnabled
                            onToggleMic(micEnabled)
                        }) {
                            Text(if (micEnabled) "Mic: ON" else "Mic: Muted")
                        }
                    }
                }
                if (phase == ClientSessionPhase.ACTIVE || phase == ClientSessionPhase.RECONNECTING || phase == ClientSessionPhase.CONNECTING) {
                    Spacer(Modifier.height(8.dp))
                    Button(
                        onClick = onDisconnect,
                        colors = ButtonDefaults.buttonColors(containerColor = MaterialTheme.colorScheme.error)
                    ) {
                        Text("Disconnect Session")
                    }
                }
            }
        }

        Spacer(Modifier.height(16.dp))
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            Text("Discovered LAN Receivers", style = MaterialTheme.typography.titleMedium)
            TextButton(onClick = onRescanLan) {
                Text("Rescan")
            }
        }
        Spacer(Modifier.height(8.dp))

        LazyColumn(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            items(receivers, key = { it.serviceName }) { rx ->
                Card(modifier = Modifier.fillMaxWidth()) {
                    Row(
                        modifier = Modifier.fillMaxWidth().padding(12.dp),
                        horizontalArrangement = Arrangement.SpaceBetween
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(rx.serviceName, style = MaterialTheme.typography.titleSmall)
                            Text("${rx.hostIp}:${rx.port} (${rx.hostOs})", style = MaterialTheme.typography.bodySmall)
                            AssistChip(onClick = {}, label = { Text(rx.badge) })
                        }
                        Button(onClick = { pendingTarget = rx.hostIp to rx.port }) {
                            Text("Connect")
                        }
                    }
                }
            }
        }

        Spacer(Modifier.height(12.dp))
        Text("Manual LAN / Hotspot IP Fallback", style = MaterialTheme.typography.titleSmall)
        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
            OutlinedTextField(
                value = manualHost,
                onValueChange = { manualHost = it },
                label = { Text("PC IP") },
                modifier = Modifier.weight(2f),
                singleLine = true
            )
            OutlinedTextField(
                value = manualPort,
                onValueChange = { manualPort = it },
                label = { Text("Port") },
                modifier = Modifier.weight(1f),
                singleLine = true
            )
        }
        Spacer(Modifier.height(8.dp))
        Button(
            onClick = {
                val p = manualPort.toIntOrNull() ?: 55100
                pendingTarget = manualHost.trim() to p
            },
            modifier = Modifier.fillMaxWidth()
        ) {
            Text("Manual Connect (Cast + Control)")
        }
        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.SpaceBetween
        ) {
            TextButton(onClick = {
                if (accessibilityReady) {
                    onOpenAccessibility()
                } else {
                    showRestrictedDialog = true
                }
            }) {
                Text(
                    if (accessibilityReady) {
                        "Control Bridge: ON"
                    } else {
                        "Enable Control (Setup)"
                    }
                )
            }
            TextButton(onClick = onOpenBatterySettings) {
                Text("Battery Unrestricted")
            }
        }
    }

    if (showRestrictedDialog) {
        AlertDialog(
            onDismissRequest = { showRestrictedDialog = false },
            title = { Text("Enable PC -> Mobile Control") },
            text = {
                Text(
                    "If Android shows 'App was denied access' (Restricted Settings):\n" +
                        "1. Tap 'Open App Info'\n" +
                        "2. Tap top-right 3 dots (⋮) -> 'Allow restricted settings'\n" +
                        "3. Come back, tap 'Open Accessibility' -> Installed apps -> SyncDeck Control Bridge -> ON"
                )
            },
            confirmButton = {
                Button(onClick = {
                    showRestrictedDialog = false
                    onOpenAccessibility()
                }) {
                    Text("Open Accessibility")
                }
            },
            dismissButton = {
                TextButton(onClick = {
                    showRestrictedDialog = false
                    onOpenAppInfo()
                }) {
                    Text("Open App Info")
                }
            }
        )
    }

    pendingTarget?.let { (ip, port) ->
        AlertDialog(
            onDismissRequest = { pendingTarget = null },
            title = { Text("Cast + Control Anti-Cheat Warning") },
            text = {
                Text(
                    "Remote keyboard/mouse control injection can be blocked or trigger anti-cheat penalties in competitive mobile games. Use Cast-Only mode for competitive titles."
                )
            },
            confirmButton = {
                Button(onClick = {
                    pendingTarget = null
                    onConnectConfirmed(ip, port)
                }) {
                    Text("I Understand, Connect")
                }
            },
            dismissButton = {
                TextButton(onClick = { pendingTarget = null }) {
                    Text("Cancel")
                }
            }
        )
    }
}
