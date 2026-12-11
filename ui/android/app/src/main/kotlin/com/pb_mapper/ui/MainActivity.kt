package com.pb_mapper.ui

import android.content.Intent
import android.os.Bundle
import android.view.WindowManager
import io.flutter.embedding.android.FlutterActivity
import io.flutter.embedding.engine.FlutterEngine

class MainActivity : FlutterActivity() {
    private var updates: UpdateInstaller? = null
    private var desktopVideo: DesktopVideo? = null
    private var phone: PhoneChannel? = null

    /** The app's window holds the screen on while the phone's screen is shared. */
    private val awake = ScreenAwake.Holder { on ->
        if (on) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        ScreenAwake.attach(awake)
    }

    override fun onDestroy() {
        ScreenAwake.detach(awake)
        super.onDestroy()
    }

    override fun configureFlutterEngine(flutterEngine: FlutterEngine) {
        super.configureFlutterEngine(flutterEngine)
        updates = UpdateInstaller(this, flutterEngine.dartExecutor.binaryMessenger)
        desktopVideo = DesktopVideo(flutterEngine.dartExecutor.binaryMessenger, flutterEngine.renderer, DisplayRefresh(this))
        ComputerKeystore.register(flutterEngine.dartExecutor.binaryMessenger)
        phone = PhoneChannel(this, flutterEngine.dartExecutor.binaryMessenger)
    }

    override fun cleanUpFlutterEngine(flutterEngine: FlutterEngine) {
        updates?.dispose()
        updates = null
        desktopVideo?.dispose()
        desktopVideo = null
        phone?.dispose()
        phone = null
        super.cleanUpFlutterEngine(flutterEngine)
    }

    // Back at the root leaves the app running, as Home does. FlutterActivity
    // would finish instead, destroying the engine but not the native handle,
    // whose tunnels and paused viewer would outlive it unseen.
    override fun popSystemNavigator(): Boolean {
        moveTaskToBack(true)
        return true
    }

    override fun onActivityResult(requestCode: Int, resultCode: Int, data: Intent?) {
        super.onActivityResult(requestCode, resultCode, data)
        if (phone?.onActivityResult(requestCode, resultCode, data) == true) return
        updates?.onActivityResult(requestCode)
    }

    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<out String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        phone?.onRequestPermissionsResult(requestCode, grantResults)
    }
}
