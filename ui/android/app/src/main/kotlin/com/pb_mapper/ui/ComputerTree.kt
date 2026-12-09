package com.pb_mapper.ui

import android.accessibilityservice.AccessibilityService
import android.annotation.TargetApi
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.view.accessibility.AccessibilityNodeInfo
import android.view.accessibility.AccessibilityNodeInfo.AccessibilityAction
import android.view.accessibility.AccessibilityWindowInfo
import org.json.JSONArray
import org.json.JSONObject

/**
 * A window's nodes in depth-first order, each naming its parent's position,
 * kept as the snapshot Rust numbered: an element id names the node the
 * model saw until four newer snapshots evict it. Rust flattens them for the
 * model and keeps what each can do; this only reads and acts.
 */
@TargetApi(Build.VERSION_CODES.R)
internal class ComputerTree(
    private val service: AccessibilityService,
    private val windowJson: (AccessibilityWindowInfo) -> JSONObject,
    private val requireUnlocked: () -> Unit,
) {
    private val kept = object : LinkedHashMap<Long, List<AccessibilityNodeInfo>>() {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<Long, List<AccessibilityNodeInfo>>) =
            size > KEPT
    }

    fun read(request: JSONObject): JSONObject {
        val snapshot = request.getLong("snapshot")
        val windowId = if (request.isNull("window")) null else request.getInt("window")
        val maxVisited = request.getInt("max_visited")
        val maxDepth = request.getInt("max_depth")
        val deadline = SystemClock.uptimeMillis() + request.getLong("deadline_ms")
        val windows = service.windows
        val window = if (windowId != null) {
            windows.firstOrNull { it.id == windowId }
                ?: throw CallFailure("not_found", "no window $windowId on screen")
        } else {
            windows.firstOrNull { it.isActive }
        }
        val root = (if (windowId != null) window?.root else service.rootInActiveWindow)
            ?: throw CallFailure("not_found", "the window shows nothing to read")
        val nodes = ArrayList<AccessibilityNodeInfo>()
        val described = JSONArray()
        var truncated = false
        val stack = ArrayDeque<Visit>()
        stack.addLast(Visit(root, -1, 0))
        while (stack.isNotEmpty()) {
            if (nodes.size >= maxVisited || SystemClock.uptimeMillis() > deadline) {
                truncated = true
                break
            }
            val (node, parent, depth) = stack.removeLast()
            val index = nodes.size
            nodes.add(node)
            described.put(describe(node, parent))
            if (depth >= maxDepth) {
                if (node.childCount > 0) truncated = true
                continue
            }
            // Pushed last to first, so they are visited in order.
            for (child in node.childCount - 1 downTo 0) {
                node.getChild(child)?.let { stack.addLast(Visit(it, index, depth + 1)) }
            }
        }
        kept[snapshot] = nodes
        return JSONObject()
            .put("window", window?.let(windowJson) ?: JSONObject.NULL)
            .put("nodes", described)
            .put("truncated", truncated)
    }

    private data class Visit(val node: AccessibilityNodeInfo, val parent: Int, val depth: Int)

    private fun describe(node: AccessibilityNodeInfo, parent: Int): JSONObject {
        val bounds = Rect()
        node.getBoundsInScreen(bounds)
        val json = JSONObject()
            .put("parent", parent)
            .put("class", node.className?.toString().orEmpty())
            .put("bounds", JSONArray(listOf(bounds.left, bounds.top, bounds.right, bounds.bottom)))
        fun text(name: String, value: CharSequence?) {
            if (value != null) json.put(name, value.toString())
        }
        fun flag(name: String, set: Boolean) {
            if (set) json.put(name, true)
        }
        if (!node.isShowingHintText) text("text", node.text)
        text("desc", node.contentDescription)
        text("hint", node.hintText)
        text("state", node.stateDescription)
        text("view_id", node.viewIdResourceName)
        node.rangeInfo?.let {
            json.put("range", JSONArray(listOf(it.min.toDouble(), it.max.toDouble(), it.current.toDouble())))
        }
        val actions = JSONArray()
        for (action in node.actionList) NAMES[action.id]?.let(actions::put)
        if (actions.length() > 0) json.put("actions", actions)
        flag("clickable", node.isClickable)
        flag("long_clickable", node.isLongClickable)
        flag("editable", node.isEditable)
        flag("checkable", node.isCheckable)
        // Android 16 adds a third, partly checked state; on or off is enough here.
        @Suppress("DEPRECATION")
        flag("checked", node.isChecked)
        flag("disabled", !node.isEnabled)
        flag("focused", node.isFocused)
        flag("scrollable", node.isScrollable)
        flag("selected", node.isSelected)
        flag("hidden", !node.isVisibleToUser)
        flag("password", node.isPassword)
        return json
    }

    fun act(request: JSONObject): JSONObject {
        val node = kept[request.getLong("snapshot")]?.getOrNull(request.getInt("index"))
            ?: throw CallFailure("stale", "that tree is gone; read the tree again")
        if (!node.refresh()) throw CallFailure("stale", "the element is gone; read the tree again")
        if (!node.isEnabled) throw CallFailure("invalid_request", "the element is disabled")
        requireUnlocked()
        val name = request.getString("action")
        val id = IDS[name] ?: throw CallFailure("unsupported", "this app does not know $name")
        val value = if (request.isNull("value")) null else request.getString("value")
        val arguments = when (name) {
            "set_text" -> Bundle().apply {
                putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, value.orEmpty())
            }
            "set_progress" -> Bundle().apply {
                val number = value?.toFloatOrNull()
                    ?: throw CallFailure("invalid_request", "$value is not a number")
                putFloat(AccessibilityNodeInfo.ACTION_ARGUMENT_PROGRESS_VALUE, number)
            }
            else -> null
        }
        if (!node.performAction(id, arguments)) {
            throw CallFailure("failed", "Android did not do $name on the element")
        }
        val after = when (name) {
            "set_text" -> node.takeIf { it.refresh() }?.text?.toString()
            "set_progress" -> node.takeIf { it.refresh() }?.rangeInfo?.current?.toString()
            else -> null
        }
        return JSONObject().put("value", after ?: JSONObject.NULL)
    }

    companion object {
        const val KEPT = 4

        /** The actions Rust knows, by Android's id. */
        private val NAMES: Map<Int, String> = mapOf(
            AccessibilityAction.ACTION_CLICK.id to "click",
            AccessibilityAction.ACTION_LONG_CLICK.id to "long_click",
            AccessibilityAction.ACTION_CONTEXT_CLICK.id to "context_click",
            AccessibilityAction.ACTION_FOCUS.id to "focus",
            AccessibilityAction.ACTION_SELECT.id to "select",
            AccessibilityAction.ACTION_SET_TEXT.id to "set_text",
            AccessibilityAction.ACTION_SET_PROGRESS.id to "set_progress",
            AccessibilityAction.ACTION_EXPAND.id to "expand",
            AccessibilityAction.ACTION_COLLAPSE.id to "collapse",
            AccessibilityAction.ACTION_DISMISS.id to "dismiss",
            AccessibilityAction.ACTION_SCROLL_FORWARD.id to "scroll_forward",
            AccessibilityAction.ACTION_SCROLL_BACKWARD.id to "scroll_backward",
            AccessibilityAction.ACTION_SHOW_ON_SCREEN.id to "show_on_screen",
            AccessibilityAction.ACTION_IME_ENTER.id to "ime_enter",
        )
        private val IDS: Map<String, Int> = NAMES.entries.associate { (id, name) -> name to id }
    }
}
