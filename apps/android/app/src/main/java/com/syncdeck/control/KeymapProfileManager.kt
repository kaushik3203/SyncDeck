package com.syncdeck.control

import android.content.Context
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import org.json.JSONArray
import org.json.JSONObject

data class KeymapProfileSummary(
    val profileId: String,
    val name: String,
    val rawJson: String
)

/**
 * Manages per-game keymap profiles locally on Android and tracks debug touch-preview state.
 */
class KeymapProfileManager(context: Context) {

    companion object {
        private const val PREFS_NAME = "syncdeck_keymaps"
        private const val KEY_ACTIVE_ID = "active_profile_id"
        private const val KEY_PROFILES = "profiles_json"
    }

    private val prefs = context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)

    private val _debugTouchPreview = MutableStateFlow(false)
    val debugTouchPreview: StateFlow<Boolean> = _debugTouchPreview.asStateFlow()

    private val _activeProfile = MutableStateFlow(loadInitialProfile())
    val activeProfile: StateFlow<KeymapProfileSummary> = _activeProfile.asStateFlow()

    fun setDebugTouchPreview(enabled: Boolean) {
        _debugTouchPreview.value = enabled
    }

    fun saveAndSelectProfile(profileId: String, name: String, rawJson: String) {
        val all = loadAllMap().toMutableMap()
        all[profileId] = JSONObject().apply {
            put("profile_id", profileId)
            put("name", name)
            put("raw_json", rawJson)
        }
        val arr = JSONArray()
        all.values.forEach { arr.put(it) }
        prefs.edit()
            .putString(KEY_PROFILES, arr.toString())
            .putString(KEY_ACTIVE_ID, profileId)
            .apply()
        _activeProfile.value = KeymapProfileSummary(profileId, name, rawJson)
    }

    private fun loadInitialProfile(): KeymapProfileSummary {
        val activeId = prefs.getString(KEY_ACTIVE_ID, null)
        val map = loadAllMap()
        val chosen = activeId?.let { map[it] } ?: map.values.firstOrNull()
        return if (chosen != null) {
            KeymapProfileSummary(
                profileId = chosen.getString("profile_id"),
                name = chosen.getString("name"),
                rawJson = chosen.getString("raw_json")
            )
        } else {
            defaultPreset()
        }
    }

    private fun loadAllMap(): Map<String, JSONObject> {
        val raw = prefs.getString(KEY_PROFILES, null) ?: return emptyMap()
        return runCatching {
            val arr = JSONArray(raw)
            buildMap {
                for (i in 0 until arr.length()) {
                    val obj = arr.getJSONObject(i)
                    put(obj.getString("profile_id"), obj)
                }
            }
        }.getOrDefault(emptyMap())
    }

    private fun defaultPreset(): KeymapProfileSummary {
        val json = """
            {
              "schema_version": "1.0",
              "profile_id": "default-mobile-fps",
              "name": "Standard Mobile FPS (WASD + Aim)",
              "reference_width": 1920,
              "reference_height": 1080,
              "bindings": []
            }
        """.trimIndent()
        return KeymapProfileSummary(
            profileId = "default-mobile-fps",
            name = "Standard Mobile FPS (WASD + Aim)",
            rawJson = json
        )
    }
}
