package com.pb_mapper.ui

import android.annotation.SuppressLint
import android.app.Activity
import android.content.Intent
import android.os.Build
import android.os.Bundle
import android.service.quicksettings.Tile
import android.service.quicksettings.TileService
import android.view.Gravity
import android.widget.TextView
import android.widget.Toast

/** A user-added Quick Settings shortcut, available during clipboard sync. */
class ClipboardTile : TileService() {
    override fun onStartListening() {
        super.onStartListening()
        qsTile?.apply {
            val ready = AndroidClipboard.bound
            state = if (ready) Tile.STATE_ACTIVE else Tile.STATE_UNAVAILABLE
            // Leave the full name in the tile picker. Narrow system
            // tiles otherwise cut off the destination before its name.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                label = "pb-mapper"
                subtitle = if (ready) getString(R.string.clipboard_tile_action) else null
                contentDescription = getString(R.string.clipboard_tile)
            }
            updateTile()
        }
    }

    override fun onClick() {
        super.onClick()
        val intent = AndroidClipboard.shortcut(this) ?: return
        val open = Runnable {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
                startActivityAndCollapse(AndroidClipboard.pending(this, intent))
            } else {
                openBeforeAndroid14(intent)
            }
        }
        if (isLocked) unlockAndRun(open) else open.run()
    }

    // Android 7–13 have only this overload. The PendingIntent overload
    // is used on every version that provides it, starting at API 34.
    @SuppressLint("StartActivityAndCollapseDeprecated")
    @Suppress("DEPRECATION")
    private fun openBeforeAndroid14(intent: Intent) = startActivityAndCollapse(intent)
}

/**
 * The notification and tile both open this small, focused activity.
 * Return to the previous app as soon as the exchange acknowledges the
 * send. Never reopen the main UI or replace the user's keyboard.
 */
class ClipboardSendActivity : Activity() {
    private var started = false

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        if (savedInstanceState != null) {
            finish()
            return
        }
        setContentView(TextView(this).apply {
            val inset = (24 * resources.displayMetrics.density).toInt()
            setPadding(inset, inset, inset, inset)
            gravity = Gravity.CENTER
            setText(R.string.clipboard_sending)
            textSize = 16f
        })
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (!hasFocus || started || isFinishing) return
        started = true
        AndroidClipboard.send(this) { message ->
            if (!isFinishing && !isDestroyed) {
                Toast.makeText(this, message, Toast.LENGTH_SHORT).show()
                finish()
            }
        }
    }
}
