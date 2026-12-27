package com.syncdeck.control

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Context
import android.graphics.Path
import android.hardware.display.DisplayManager
import android.os.Handler
import android.os.Looper
import android.util.DisplayMetrics
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import org.json.JSONObject
import java.util.concurrent.ConcurrentHashMap

/**
 * Injects normalized multi-touch gestures and system key actions dispatched from Desktop Receiver over LAN.
 * Requires the user to enable SyncDeck Control Bridge in Android Accessibility Settings.
 */
class ControlAccessibilityService : AccessibilityService() {

    companion object {
        @Volatile
        private var instance: ControlAccessibilityService? = null

        fun isServiceConnected(): Boolean = instance != null

        fun dispatchControlEvent(eventJson: JSONObject) {
            instance?.enqueueEvent(eventJson)
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private val activeStrokes = ConcurrentHashMap<Int, GestureDescription.StrokeDescription>()
    private val lastPoints = ConcurrentHashMap<Int, Pair<Float, Float>>()

    override fun onServiceConnected() {
        super.onServiceConnected()
        instance = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() = Unit

    override fun onDestroy() {
        instance = null
        activeStrokes.clear()
        lastPoints.clear()
        super.onDestroy()
    }

    private fun enqueueEvent(event: JSONObject) {
        mainHandler.post { handleEvent(event) }
    }

    private fun currentDisplayBounds(): Pair<Float, Float> {
        val dm = DisplayMetrics()
        val displayManager = getSystemService(Context.DISPLAY_SERVICE) as? DisplayManager
        val display = displayManager?.getDisplay(Display.DEFAULT_DISPLAY)
        if (display != null) {
            @Suppress("DEPRECATION")
            display.getRealMetrics(dm)
        } else {
            dm.setTo(resources.displayMetrics)
        }
        val maxX = (dm.widthPixels - 1).coerceAtLeast(1).toFloat()
        val maxY = (dm.heightPixels - 1).coerceAtLeast(1).toFloat()
        return maxX to maxY
    }

    private fun handleEvent(event: JSONObject) {
        when (event.optString("kind")) {
            "key" -> {
                if (event.optBoolean("pressed", false)) {
                    when (event.optInt("keycode", -1)) {
                        4 -> performGlobalAction(GLOBAL_ACTION_BACK)
                        3 -> performGlobalAction(GLOBAL_ACTION_HOME)
                        187 -> performGlobalAction(GLOBAL_ACTION_RECENTS)
                    }
                }
                return
            }
            "touch" -> Unit
            else -> return
        }

        val pointerId = event.optInt("pointer_id", 0).coerceIn(0, 9)
        val xNorm = event.optDouble("x_norm", 0.5).toFloat().coerceIn(0f, 1f)
        val yNorm = event.optDouble("y_norm", 0.5).toFloat().coerceIn(0f, 1f)
        val action = event.optString("action", "down")

        val (maxX, maxY) = currentDisplayBounds()
        val px = (xNorm * maxX).coerceIn(0f, maxX)
        val py = (yNorm * maxY).coerceIn(0f, maxY)

        when (action) {
            "down" -> {
                val path = Path().apply { moveTo(px, py) }
                val stroke = GestureDescription.StrokeDescription(path, 0L, 8L, true)
                activeStrokes[pointerId] = stroke
                lastPoints[pointerId] = px to py
                dispatchSingleStroke(stroke)
            }
            "move" -> {
                val prev = activeStrokes[pointerId]
                val prevPt = lastPoints[pointerId] ?: (px to py)
                val path = Path().apply {
                    moveTo(prevPt.first, prevPt.second)
                    lineTo(px, py)
                }
                val stroke = if (prev != null) {
                    runCatching { prev.continueStroke(path, 0L, 8L, true) }
                        .getOrElse { GestureDescription.StrokeDescription(path, 0L, 8L, true) }
                } else {
                    GestureDescription.StrokeDescription(path, 0L, 8L, true)
                }
                activeStrokes[pointerId] = stroke
                lastPoints[pointerId] = px to py
                dispatchSingleStroke(stroke)
            }
            "up", "cancel" -> {
                val prev = activeStrokes.remove(pointerId)
                val prevPt = lastPoints.remove(pointerId) ?: (px to py)
                val path = Path().apply {
                    moveTo(prevPt.first, prevPt.second)
                    lineTo(px, py)
                }
                val stroke = if (prev != null) {
                    runCatching { prev.continueStroke(path, 0L, 4L, false) }
                        .getOrElse { GestureDescription.StrokeDescription(path, 0L, 4L, false) }
                } else {
                    GestureDescription.StrokeDescription(path, 0L, 4L, false)
                }
                dispatchSingleStroke(stroke)
            }
        }
    }

    private fun dispatchSingleStroke(stroke: GestureDescription.StrokeDescription) {
        runCatching {
            val gesture = GestureDescription.Builder().addStroke(stroke).build()
            dispatchGesture(gesture, null, null)
        }
    }
}
