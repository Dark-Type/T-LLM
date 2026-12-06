package com.burmalda.course

import android.accessibilityservice.AccessibilityService
import android.content.pm.PackageManager
import android.graphics.Rect
import android.os.Bundle
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityWindowInfo
import org.json.JSONArray
import org.json.JSONObject

internal const val FIXTURE = "com.burmalda.androidfixture"
internal const val WINDOW_LABEL = "Adlamrub Practice Form"

internal data class PracticeWindow(val root: AccessibilityNodeInfo, val bounds: Rect)

internal data class PracticeControl(
    val node: AccessibilityNodeInfo,
    val resource: String,
    val label: String,
    val role: String,
    val kind: String?,
    val value: String?,
    val bounds: Rect
) {
    fun wire(id: String) = JSONObject()
        .put("id", id).put("label", label).put("role", role)
        .put("value", value ?: JSONObject.NULL)
        .put("supported_inputs", JSONArray().apply { if (kind != null) put(kind) })

    fun sameControl(other: PracticeControl): Boolean =
        node == other.node && resource == other.resource && label == other.label &&
            role == other.role && kind == other.kind && value == other.value && bounds == other.bounds

    fun apply(text: String?): Boolean = when (kind) {
        "type_text" -> node.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, Bundle().apply {
            putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text)
        })
        "click" -> node.performAction(AccessibilityNodeInfo.ACTION_CLICK)
        else -> false
    }
}

class PracticeAccess : AccessibilityService() {
    override fun onServiceConnected() {
        CourseControl.access = this
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) = Unit

    override fun onInterrupt() {
        CourseControl.revokeRun()
    }

    override fun onUnbind(intent: android.content.Intent?): Boolean {
        if (CourseControl.access === this) {
            CourseControl.access = null
            CourseControl.revokeRun()
        }
        return super.onUnbind(intent)
    }

    internal fun practiceWindow(): PracticeWindow? {
        val root = rootInActiveWindow ?: return null
        if (root.packageName?.toString() != FIXTURE || !root.refresh() ||
            packageManager.checkSignatures(packageName, FIXTURE) != PackageManager.SIGNATURE_MATCH) return null
        val window = root.window ?: return null
        if (!window.isActive || window.type != AccessibilityWindowInfo.TYPE_APPLICATION ||
            window.displayId != Display.DEFAULT_DISPLAY ||
            window.id != root.windowId) return null
        val bounds = Rect()
        window.getBoundsInScreen(bounds)
        return if (bounds.isEmpty) null else PracticeWindow(root, bounds)
    }

    internal fun controls(window: PracticeWindow): List<PracticeControl> = listOfNotNull(
        inspect(window, "practice_note", "Practice note", "text_field", "type_text"),
        inspect(window, "practice_save", "Save practice note", "button", "click"),
        inspect(window, "practice_status", "Save status", "label", null)
    )

    private fun inspect(
        window: PracticeWindow, id: String, label: String, role: String, kind: String?
    ): PracticeControl? {
        val resource = "$FIXTURE:id/$id"
        val node = window.root.findAccessibilityNodeInfosByViewId(resource).singleOrNull() ?: return null
        if (!node.refresh() || node.packageName?.toString() != FIXTURE || node.windowId != window.root.windowId ||
            node.viewIdResourceName != resource || node.isPassword || !node.isVisibleToUser || !node.isEnabled) return null
        val bounds = Rect()
        node.getBoundsInScreen(bounds)
        if (bounds.isEmpty || !window.bounds.contains(bounds)) return null
        val actions = node.actionList
        val value = when (kind) {
            "type_text" -> {
                if (!node.isEditable || AccessibilityNodeInfo.AccessibilityAction.ACTION_SET_TEXT !in actions) return null
                if (node.isShowingHintText) "" else node.text?.toString() ?: ""
            }
            "click" -> {
                if (!node.isClickable || AccessibilityNodeInfo.AccessibilityAction.ACTION_CLICK !in actions ||
                    node.text?.toString() != label) return null
                null
            }
            else -> node.text?.toString()?.takeIf { it in setOf("No note saved", "No note to save", "Practice note saved") }
                ?: return null
        }
        if (value != null && value.toByteArray(Charsets.UTF_8).size > 512) return null
        return PracticeControl(node, resource, label, role, kind, value, bounds)
    }
}
