package com.pb_mapper.ui

import android.app.Activity
import android.app.KeyguardManager
import android.app.Notification
import android.app.PendingIntent
import android.app.StatusBarManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.graphics.drawable.Icon
import android.os.Build
import android.widget.Toast
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.util.UUID

/**
 * One destination for Android's clipboard, owned by the active Flutter
 * engine. All changes, notification actions and platform calls run on
 * the main thread. Neither a session credential nor the copied text is
 * put into an intent. An action made before a rebind expires with it.
 */
internal class AndroidClipboard(private val activity: Activity, messenger: BinaryMessenger) {
    private val channel = MethodChannel(messenger, "pb_mapper/clipboard")

    init {
        channel.setMethodCallHandler { call, result ->
            try {
                when (call.method) {
                    "bind" -> {
                        val host = call.argument<Boolean>("host") == true
                        check(!host || ScreenShareService.sharing)
                        replace(Binding(channel, checkNotNull(call.argument<Int>("binding")), host))
                    }
                    "unbind" -> release(call.arguments as Int)
                    "write" -> {
                        val target = active
                        check(target != null && target.channel === channel &&
                            target.id == call.argument<Int>("binding"))
                        val text = checkNotNull(call.argument<String>("text"))
                        // A write needs no input focus. Never inspect the
                        // previous clipboard while another app has focus.
                        activity.getSystemService(ClipboardManager::class.java)
                            .setPrimaryClip(ClipData.newPlainText("pb-mapper", text))
                    }
                    "addTile" -> addTile()
                    else -> {
                        result.notImplemented()
                        return@setMethodCallHandler
                    }
                }
                result.success(null)
            } catch (_: Exception) {
                result.error("unavailable", activity.getString(R.string.clipboard_unavailable), null)
            }
        }
    }

    private fun release(id: Int? = null) {
        val target = active ?: return
        if (target.channel === channel && (id == null || id == target.id)) replace(null)
    }

    fun dispose() {
        release()
        channel.setMethodCallHandler(null)
    }

    private fun addTile() {
        val context = activity.applicationContext
        fun guide() = Toast.makeText(context, R.string.clipboard_tile_guide, Toast.LENGTH_LONG).show()
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            guide()
            return
        }
        try {
            activity.getSystemService(StatusBarManager::class.java).requestAddTileService(
                ComponentName(activity, ClipboardTile::class.java),
                activity.getString(R.string.clipboard_tile),
                Icon.createWithResource(activity, R.drawable.ic_clipboard_send),
                activity.mainExecutor,
            ) { result ->
                when (result) {
                    StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ADDED,
                    StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_ALREADY_ADDED ->
                        Toast.makeText(context, R.string.clipboard_tile_ready, Toast.LENGTH_SHORT).show()
                    StatusBarManager.TILE_ADD_REQUEST_RESULT_TILE_NOT_ADDED -> Unit
                    else -> guide()
                }
            }
        } catch (_: Exception) {
            guide()
        }
    }

    private class Binding(val channel: MethodChannel, val id: Int, val host: Boolean) {
        val action = "com.pb_mapper.ui.SEND_CLIPBOARD." + UUID.randomUUID()
    }

    companion object {
        private var active: Binding? = null
        val bound: Boolean get() = active != null

        private fun replace(next: Binding?) {
            val refresh = active?.host == true || next?.host == true
            active = next
            if (refresh) ScreenShareService.clipboardChanged()
        }

        fun screenStopped() {
            if (active?.host == true) replace(null)
        }

        fun shortcut(context: Context): Intent? {
            val target = active ?: return null
            return Intent(context, ClipboardSendActivity::class.java)
                .setAction(target.action)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
        }

        fun pending(context: Context, intent: Intent): PendingIntent =
            PendingIntent.getActivity(context, 0, intent, PendingIntent.FLAG_IMMUTABLE)

        fun notificationAction(context: Context): Notification.Action? {
            if (active?.host != true) return null
            val intent = shortcut(context) ?: return null
            val action = Notification.Action.Builder(
                Icon.createWithResource(context, R.drawable.ic_clipboard_send),
                context.getString(R.string.clipboard_send),
                pending(context, intent),
            )
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) action.setAuthenticationRequired(true)
            return action.build()
        }

        /** Only the visible activity opened by the owner's tap reads the clipboard. */
        fun send(activity: ClipboardSendActivity, done: (Int) -> Unit) {
            val target = active
            if (target == null || target.action != activity.intent.action ||
                !activity.hasWindowFocus() || activity.getSystemService(KeyguardManager::class.java).isDeviceLocked
            ) {
                done(R.string.clipboard_unavailable)
                return
            }
            val text = runCatching {
                val clip = activity.getSystemService(ClipboardManager::class.java).primaryClip
                clip?.getItemAt(0)?.text?.toString()
            }.getOrNull()
            if (text == null) {
                done(R.string.clipboard_no_text)
                return
            }
            target.channel.invokeMethod(
                "send", mapOf("binding" to target.id, "text" to text),
                object : MethodChannel.Result {
                    override fun success(result: Any?) {
                        done(if (result == true) R.string.clipboard_sent else R.string.clipboard_unavailable)
                    }
                    override fun error(code: String, message: String?, details: Any?) = done(R.string.clipboard_unavailable)
                    override fun notImplemented() = done(R.string.clipboard_unavailable)
                },
            )
        }
    }
}
