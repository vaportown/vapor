// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.qa.surface

import android.app.Activity
import android.app.Instrumentation
import android.content.Intent
import android.view.View
import android.view.ViewGroup
import android.view.ViewTreeObserver
import android.widget.Button
import android.widget.EditText
import android.widget.TextView
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import town.vapor.apps.AppLibrary
import town.vapor.apps.NativeAppsActivity
import town.vapor.apps.appFilename
import town.vapor.apps.command
import town.vapor.apps.rows
import uniffi.vapor_app_core.SurfaceException

// spec[verify app.native.local]
internal fun Instrumentation.verifyApps() {
    check(appFilename("Night trains", 2L, false) == "Night-trains-v2.vapor-app.json")
    check(appFilename("../Café: Notes", 3L, true) == "Café-Notes-v3.vapor-proposal.json")
    check(appFilename(".../", 4L, false) == "App-v4.vapor-app.json")
    check(appFilename("日".repeat(47), 5L, false) == "App-v5.vapor-app.json")
    val context = targetContext
    val intent = Intent(context, NativeAppsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    val activity = startActivitySync(intent)
    try {
        activity.await("New app")
        runOnMainSync {
            activity.press("New app")
            activity.enter("App name", "Books")
            activity.press("Create app")
        }
        activity.await("Add item")
        runOnMainSync {
            activity.press("Add item")
            activity.enter("Title", "Private note")
            activity.press("Save")
        }
        activity.await("Private note")
        runOnMainSync { activity.press("Share") }
        activity.await("Save app file")
        runOnMainSync {
            activity.press("Show details")
            check(activity.allText().none { it.text.contains("Private note") })
        }
    } finally {
        runOnMainSync { activity.finish() }
    }

    val library = AppLibrary(context.noBackupFilesDir)
    val list = library.request(null, command("list"))
    val app = list.rows("apps").single()
    check(app.rows("items").single().getJSONObject("values").getString("title") == "Private note")
    val signed = library.request(list.getLong("revision"), command("share", app.getString("id")))
    val output = ByteArrayOutputStream()
    AppLibrary.write(output, signed.getString("file"))
    val file = AppLibrary.read(output.toByteArray().inputStream())
    check(file == signed.getString("file") && "Private note" !in file)
    for (bytes in listOf(ByteArray(0), ByteArray(8193), byteArrayOf(-1))) {
        check(runCatching { AppLibrary.read(bytes.inputStream()) }.isFailure)
    }

    val other = File(context.noBackupFilesDir, UUID.randomUUID().toString())
    check(other.mkdir())
    try {
        val receiver = AppLibrary(other)
        val empty = receiver.request(null, command("list"))
        val revision = empty.getLong("revision")
        try {
            receiver.request(revision, command("preview_open").put("file", file.replace("Books", "Clubs")))
            error("A modified design passed review")
        } catch (invalid: SurfaceException.Invalid) {
            check(invalid.detail.isNotBlank())
        }
        val preview = receiver.request(revision, command("preview_open").put("file", file))
        check(preview.rows("apps").isEmpty() && preview.getJSONObject("review").getString("kind") == "add")
        receiver.request(revision, command("open").put("file", file))
        val copy = AppLibrary(other).request(null, command("list")).rows("apps").single()
        check(copy.getJSONObject("view").getString("name") == "Books")
        check(copy.rows("items").isEmpty() && !copy.getBoolean("mine"))
    } finally {
        check(other.deleteRecursively())
    }
}

private fun View.texts(): List<TextView> = when (this) {
    is TextView -> listOf(this)
    is ViewGroup -> (0 until childCount).flatMap { getChildAt(it).texts() }
    else -> emptyList()
}

private fun Activity.allText() = window.decorView.texts()

private fun Activity.press(label: String) {
    val button = allText().filterIsInstance<Button>().single { it.text.toString() == label }
    check(button.performClick())
}

private fun Activity.enter(hint: String, value: String) {
    allText().filterIsInstance<EditText>().single { it.hint.toString() == hint }.setText(value)
}

private fun Activity.await(label: String) {
    val ready = CountDownLatch(1)
    runOnUiThread {
        val observer = window.decorView.viewTreeObserver
        val listener = object : ViewTreeObserver.OnGlobalLayoutListener {
            override fun onGlobalLayout() {
                if (allText().filterIsInstance<Button>().any { it.text.toString() == label }) {
                    observer.removeOnGlobalLayoutListener(this)
                    ready.countDown()
                }
            }
        }
        observer.addOnGlobalLayoutListener(listener)
        listener.onGlobalLayout()
    }
    check(ready.await(15, TimeUnit.SECONDS)) { "Missing screen control $label" }
}
