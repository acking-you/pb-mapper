package com.pb_mapper.ui

import android.app.Activity
import android.content.ContentResolver
import android.content.Intent
import android.net.Uri
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import io.flutter.plugin.common.BinaryMessenger
import io.flutter.plugin.common.MethodChannel
import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.util.concurrent.Executors

/**
 * The system picker grants access to just the selected documents. Keep
 * those URIs here. The exchange gets a private temporary path and the
 * provider's display name separately, never a MIME-derived extension.
 */
internal class AndroidDocuments(private val activity: Activity, messenger: BinaryMessenger) {
    private val channel = MethodChannel(messenger, "pb_mapper/documents")
    private val io = Executors.newSingleThreadExecutor()
    private val resolver = activity.contentResolver
    private var pending: MethodChannel.Result? = null
    private var saving: File? = null
    private var selection = emptyList<Uri>()
    @Volatile private var disposed = false

    init {
        channel.setMethodCallHandler { call, result ->
            try {
                when (call.method) {
                    "pick" -> {
                        check(pending == null && selection.isEmpty())
                        val intent = Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
                            addCategory(Intent.CATEGORY_OPENABLE)
                            type = "*/*"
                            putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                        }
                        activity.startActivityForResult(intent, OPEN)
                        pending = result
                    }
                    "read" -> {
                        val uri = selection[call.arguments as Int]
                        read(uri, result)
                    }
                    "release" -> {
                        selection = emptyList()
                        result.success(null)
                    }
                    "save" -> {
                        check(pending == null)
                        val source = File(call.arguments as String).canonicalFile
                        val directory = checkNotNull(source.parentFile)
                        check(directory.parentFile == activity.cacheDir.canonicalFile &&
                            directory.name.startsWith("pb-receive-") && source.isFile)
                        val intent = Intent(Intent.ACTION_CREATE_DOCUMENT).apply {
                            addCategory(Intent.CATEGORY_OPENABLE)
                            type = MimeTypeMap.getSingleton().getMimeTypeFromExtension(source.extension.lowercase())
                                ?: "application/octet-stream"
                            putExtra(Intent.EXTRA_TITLE, source.name)
                        }
                        activity.startActivityForResult(intent, SAVE)
                        pending = result
                        saving = source
                    }
                    else -> result.notImplemented()
                }
            } catch (_: Exception) {
                fail(result)
            }
        }
    }

    fun onActivityResult(code: Int, status: Int, data: Intent?): Boolean {
        if (code != OPEN && code != SAVE) return false
        val result = pending ?: return true
        val source = saving
        pending = null
        saving = null
        try {
            if (status != Activity.RESULT_OK || data == null) {
                result.success(null)
            } else if (code == OPEN && source == null) {
                val clip = data.clipData
                val count = clip?.itemCount ?: 1
                if (count > MAX_FILES) {
                    fail(result, R.string.document_limits)
                    return true
                }
                selection = List(count) { index ->
                    document(if (clip == null) data.data else clip.getItemAt(index).uri)
                }
                result.success(selection.size)
            } else {
                check(code == SAVE && source != null)
                val uri = document(data.data)
                io.execute {
                    try {
                        source.inputStream().use { input ->
                            checkNotNull(resolver.openOutputStream(uri)).use { output -> copy(input, output) }
                        }
                        if (!disposed) result.success(null)
                    } catch (_: Exception) {
                        fail(result)
                    }
                }
            }
        } catch (_: Exception) {
            fail(result)
        }
        return true
    }

    private fun document(uri: Uri?): Uri {
        require(uri != null && uri.scheme == ContentResolver.SCHEME_CONTENT)
        return uri
    }

    private fun read(uri: Uri, result: MethodChannel.Result) {
        io.execute {
            var temporary: File? = null
            try {
                val name = resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                    ?.use { if (it.moveToFirst()) it.getString(0) else null }
                    ?: "document"
                val file = File.createTempFile("pb-send-", ".tmp", activity.cacheDir)
                temporary = file
                checkNotNull(resolver.openInputStream(uri)).use { input ->
                    file.outputStream().use { output -> copy(input, output) }
                }
                if (disposed) return@execute
                result.success(mapOf("path" to file.path, "name" to name))
                temporary = null // Dart removes it as soon as this upload finishes.
            } catch (_: TooLarge) {
                fail(result, R.string.document_limits)
            } catch (_: Exception) {
                fail(result)
            } finally {
                temporary?.delete()
            }
        }
    }

    private class TooLarge : Exception()

    private fun copy(input: InputStream, output: OutputStream) {
        val buffer = ByteArray(64 * 1024)
        var total = 0L
        while (true) {
            check(!disposed)
            val size = input.read(buffer)
            if (size < 0) return
            total += size
            if (total > MAX_TOTAL) throw TooLarge()
            output.write(buffer, 0, size)
        }
    }

    private fun fail(result: MethodChannel.Result, message: Int = R.string.document_error) {
        if (!disposed) result.error("document", activity.getString(message), null)
    }

    fun dispose() {
        disposed = true
        channel.setMethodCallHandler(null)
        pending?.success(null)
        pending = null
        saving = null
        selection = emptyList()
        io.shutdownNow()
    }

    private companion object {
        const val OPEN = 7669
        const val SAVE = 7670
        // Bound staging before handing each item to the exchange, which
        // enforces the combined quota in pb-mapper-exchange-proto.
        const val MAX_FILES = 32
        const val MAX_TOTAL = 8L * 1024 * 1024 * 1024
    }
}
