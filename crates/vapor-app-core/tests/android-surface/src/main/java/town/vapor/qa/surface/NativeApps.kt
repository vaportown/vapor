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
import android.widget.ListView
import android.widget.ScrollView
import android.widget.TextView
import java.io.ByteArrayOutputStream
import java.io.File
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import town.vapor.apps.AppLibrary
import town.vapor.apps.DeviceCredential
import town.vapor.apps.NativeAppsActivity
import town.vapor.apps.FixtureSpaces
import town.vapor.apps.appFilename
import town.vapor.apps.command
import town.vapor.apps.compact
import town.vapor.apps.restoreAfterLayout
import org.json.JSONObject
import town.vapor.apps.rows
import uniffi.vapor_app_core.SurfaceException

// spec[verify app.native.local+3]
internal fun Instrumentation.verifyApps() {
    check(appFilename("Night trains", 2L, false) == "Night-trains-v2.vapor-app.json")
    check(appFilename("../Café: Notes", 3L, true) == "Café-Notes-v3.vapor-proposal.json")
    check(appFilename(".../", 4L, false) == "App-v4.vapor-app.json")
    check(appFilename("日".repeat(47), 5L, false) == "App-v5.vapor-app.json")
    val context = targetContext
    verifyCredential(context.noBackupFilesDir)
    val intent = Intent(context, NativeAppsActivity::class.java).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    val activity = startActivitySync(intent) as NativeAppsActivity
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
            activity.press("Back")
            activity.press("Back")
        }
        verifySpaces(activity)
        verifyScrolling(activity)
    } finally {
        runOnMainSync { activity.finish() }
    }

    val library = AppLibrary(context.noBackupFilesDir)
    val list = library.request(null, command("list"))
    val app = list.rows("apps").single()
    check(app.rows("items").single().getJSONObject("values").getString("title") == "Private note")
    library.request(list.getLong("revision"), command("preview_share", app.getString("id")))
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

private fun verifyCredential(folder: File) {
    val vault = DeviceCredential(folder)
    val sample = "vpt_" + "a".repeat(64)
    vault.save(sample)
    try {
        check(DeviceCredential(folder).read() == sample)
        val file = File(folder, "spaces.bin")
        val stored = file.readBytes()
        check(!String(stored).contains(sample))
        stored[0] = (stored[0].toInt() xor 1).toByte()
        file.writeBytes(stored)
        check(runCatching { vault.read() }.isFailure)
    } finally {
        vault.clear()
    }
    check(runCatching { vault.read() }.isFailure)
}

private fun View.texts(): List<TextView> = when (this) {
    is TextView -> listOf(this)
    is ViewGroup -> (0 until childCount).flatMap { getChildAt(it).texts() }
    else -> emptyList()
}

private fun Activity.allText() = window.decorView.texts()

private fun Activity.reader() = findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as ScrollView

private fun Activity.press(label: String) {
    val button = allText().filterIsInstance<Button>().single { it.text.toString() == label }
    check(button.performClick())
}

private fun Activity.enter(hint: String, value: String) {
    allText().filterIsInstance<EditText>().single { it.hint.toString() == hint }.setText(value)
}

private fun Instrumentation.main(action: () -> Unit) {
    var result: Result<Unit>? = null
    runOnMainSync { result = runCatching(action) }
    checkNotNull(result).getOrThrow()
}

// Render real rows in the offline activity. A changed snapshot can insert a new
// item before the reader's position while the detail screen is open.
internal fun Instrumentation.verifyScrolling(activity: NativeAppsActivity) {
    val displayed = mutableSetOf<Int>()
    var opened = -1
    var count = 0
    fun show(insert: Boolean) {
        activity.screen("Routes", activity::home)
        activity.collection("routes") { rows ->
            if (insert) rows.entry("new", "New route") {}
            repeat(1000) { index ->
                rows.entry("route-$index", {
                    displayed.add(index)
                    "Route $index" + if (index % 3 == 0) "\nVia the coast" else ""
                }) {
                    opened = index
                    count++
                    activity.screen("Route details") { show(true) }
                }
            }
        }
    }
    fun list() = activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as ListView
    fun frame(action: () -> Unit) {
        val drawn = CountDownLatch(1)
        main {
            action()
            val view = activity.window.decorView
            view.viewTreeObserver.addOnPreDrawListener(object : ViewTreeObserver.OnPreDrawListener {
                override fun onPreDraw(): Boolean {
                    view.viewTreeObserver.removeOnPreDrawListener(this)
                    drawn.countDown()
                    return true
                }
            })
            view.requestLayout()
        }
        check(drawn.await(10, TimeUnit.SECONDS)) { "The Android list did not draw" }
    }

    // Back can replace a refreshed reader before its first layout. Only the
    // mounted reader may restore, and its next layout must respect user input.
    var stale = 0
    var restored = 0
    frame {
        activity.screen("Leaving", activity::home)
        val leaving = activity.reader()
        check(leaving.isAttachedToWindow && !leaving.isLaidOut)
        leaving.restoreAfterLayout { stale++; 80 }
        activity.screen("Reading", activity::home)
        check(!leaving.isAttachedToWindow)
        activity.text("Page notes\n".repeat(100))
        activity.reader().restoreAfterLayout { restored++; 680 }
    }
    frame {
        check(activity.reader().scrollY == 680)
        activity.reader().scrollTo(0, 270)
        activity.text("End of notes")
    }
    main {
        check(stale == 0) { "Detached reader ran $stale restores" }
        check(restored == 1 && activity.reader().scrollY == 270)
    }
    frame { show(false) }
    frame {
        check(displayed.size in 1..100 && 999 !in displayed)
        list().scrollListBy(list().height)
    }
    frame {
        check(list().firstVisiblePosition > 0)
        list().setSelectionFromTop(502, -8)
    }
    var top = 0
    frame {
        val list = list()
        check(count == 0 && list.firstVisiblePosition == 502) { "First row at ${list.firstVisiblePosition}" }
        top = list.getChildAt(0).top - list.paddingTop
        activity.press("Route 502")
        check(count == 1 && opened == 502)
    }
    frame { activity.press("Back") }
    frame {
        val list = list()
        val offset = list.getChildAt(0).top - list.paddingTop
        check(list.firstVisiblePosition == 503 && offset == top) {
            "Restored row ${list.firstVisiblePosition} with offset $offset, expected 503 and $top"
        }
        list.setSelection(list.count - 1)
    }
    frame {
        check(999 in displayed && displayed.size < 300 && count == 1)
        list().setSelectionFromTop(0, 0)
    }
    // A refresh can also cross between a small form and a recycled list.
    fun refresh(extra: Boolean) {
        activity.screen("Stops", activity::home)
        activity.collection("stops") { rows ->
            if (extra) rows.entry("new", "New stop") { error("Refresh opened the first row") }
            repeat(8) { index ->
                rows.entry("stop-$index", "Stop $index" + "\nTransfer".repeat(12)) {
                    error("Refresh opened a stop")
                }
            }
        }
    }
    frame {
        check(list().firstVisiblePosition == 0)
        refresh(true)
    }
    frame { list().setSelectionFromTop(3, -8) }
    frame { refresh(false) }
    frame {
        val scroller = activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as ScrollView
        val row = activity.allText().single { it.text.startsWith("Stop 1\n") }
        val margin = (row.layoutParams as ViewGroup.MarginLayoutParams).topMargin
        check(row.top - margin - scroller.scrollY == -8)
        refresh(true)
    }
    frame {
        val list = list()
        check(list.firstVisiblePosition == 3 && list.getChildAt(0).top - list.paddingTop == -8)
        list.setSelectionFromTop(0, 0)
    }
    main { activity.press("Back") }
}

private fun Activity.await(label: String, replacing: View? = null) {
    val ready = CountDownLatch(1)
    runOnUiThread {
        val observer = window.decorView.viewTreeObserver
        val listener = object : ViewTreeObserver.OnGlobalLayoutListener {
            override fun onGlobalLayout() {
                if (replacing?.isAttachedToWindow != true &&
                    allText().filterIsInstance<Button>().any { it.isLaidOut && it.text.toString() == label }) {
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

// spec[verify shared-space.reader] spec[verify shared-space.access]
// Returning to the foreground runs the same read as the periodic refresh.
internal fun Instrumentation.verifyPostRefresh(activity: Activity) = with(activity) {
    val fake = FixtureSpaces
    val note = "Page notes\n".repeat(100)
    fun detail(change: (JSONObject) -> Unit = {}) {
        fake.changeDetail = { space ->
            space.getJSONArray("items").getJSONObject(0).put("note", note)
            change(space)
        }
    }
    fun refresh(label: String = "Favorite", change: (JSONObject) -> Unit) {
        lateinit var old: ScrollView
        main {
            old = reader()
            old.scrollTo(0, 680)
            check(old.scrollY == 680)
            callActivityOnPause(activity)
            detail(change)
            callActivityOnResume(activity)
        }
        await(label, replacing = old)
    }
    try {
        await("Next read · Alex")
        detail()
        main { press("Next read · Alex") }
        await("Favorite")
        refresh { space ->
            val posts = space.getJSONArray("items")
            posts.put(JSONObject(posts.getJSONObject(0).toString()).put("id", fake.missing).put("title", "Another book"))
        }
        main { check(reader().scrollY == 680) { "The open post moved to ${reader().scrollY}" } }
        for ((button, next) in listOf("Favorite" to "Remove favorite", "Remove favorite" to "Favorite")) {
            main { press(button) }
            await(next)
            main { check(reader().scrollY == 680) { "$button moved the open post to ${reader().scrollY}" } }
        }
        refresh { it.getJSONArray("items").getJSONObject(0).put("note", "Revised\n$note") }
        main { check(reader().scrollY == 0 && allText().any { it.text.startsWith("Revised") }) }
        refresh { space ->
            space.put("generation", fake.missing)
            space.getJSONArray("items").getJSONObject(0).put("note", "Revised\n$note")
        }
        main { check(reader().scrollY == 0) }
        refresh("Open spaces") { it.getJSONArray("members").remove(0) }
        main { check(allText().none { it.text.contains("Page notes") }) }
    } finally {
        fake.changeDetail = null
    }
    main { press("Open spaces") }
    await("Book club")
    main { press("Book club") }
}

// spec[verify shared-space.copy.empty]
// spec[verify shared-space.post.preview]
// spec[verify shared-space.private.choices]
// spec[verify shared-space.post.address]
// spec[verify shared-space.reader]
// spec[verify shared-space.separate+2]
private fun Instrumentation.verifySpaces(activity: Activity) = with(activity) {
    // Match JSON.stringify exactly, including literal slashes next to a backslash.
    val values = JSONObject().put("url", "https://example.com/a/b").put("note", "a/b \"book\" \\ and \\/\nTwo")
    check(values.compact() == """{"url":"https://example.com/a/b","note":"a/b \"book\" \\ and \\/\nTwo"}""")
    val fake = FixtureSpaces
    fun arrive(button: String, action: () -> Unit) {
        await(button)
        runOnMainSync(action)
    }
    arrive("Shared spaces") { press("Shared spaces") }
    arrive("Sign in") { press("Sign in") }
    arrive("New space") {
        press("My code")
        check(allText().any { it.text.toString() == fake.code })
        press("Back")
    }
    arrive("New space") {
        press("New space")
        enter("Space name", "Book club")
        enter("Your name", "Alex")
        press("Create space")
    }
    arrive("New post") {
        press("Members")
        press("Invite someone")
        enter("Their code", fake.recipient)
        press("Review invitation")
        check(allText().any { it.text.toString() == fake.recipient })
        press("Invite")
    }
    arrive("New post") {
        press("Members")
        check(allText().any { it.text.toString().startsWith("Revoke") })
        press("Back")
    }
    arrive("New post") {
        press("New post")
        press("Use a private item")
        press("Books")
        press("Private note")
        press("Review post")
        check(allText().any { it.text.toString() == "Private note" })
        check(fake.actions == listOf("create", "invite"))
        press("Back")
        enter("Title", "Next read")
        enter("Note", "One\nTwo")
        enter("Link", "https://example.com/a")
        enter("Date (YYYY-MM-DD)", "2028-02-29")
        enter("Tag", "Book")
        press("Review post")
        val visible = allText().map { it.text.toString() }
        check(visible.containsAll(listOf("Next read", "One\nTwo", "https://example.com/a", "Book",
            "2028-02-29", "Book club", "Alex · Taylor")))
        check(visible.any { it.contains("future members") })
        check(visible.none { it.contains("Private note") })
        check(fake.actions == listOf("create", "invite"))
        press("Post")
    }
    arrive("Retry") { press("Retry") }
    verifyPostRefresh(activity)
    arrive("Next read · Alex") { press("Next read · Alex") }
    val address = "vapor://spaces/${fake.room}/items/${fake.item}"
    arrive("Favorite") {
        press("Favorite")
        press("Post address")
        check(allText().any { it.text.toString() == address })
        press("Back")
    }
    arrive("Remove favorite") {
        press("Edit post")
        enter("Title", "Later")
        press("Review post")
        press("Save changes")
    }
    arrive("Open spaces") {
        check(allText().any { it.text.contains("review expired") })
        press("Open spaces")
    }
    arrive("Open post") {
        press("Open post")
        enter("Post address", address.replace(fake.room, fake.missing))
        press("Open")
    }
    arrive("Open spaces") {
        check(fake.reads.last() == fake.missing)
        check(allText().none { it.text.contains("Next read") })
        press("Open spaces")
    }
    arrive("Open post") {
        press("Open post")
        enter("Post address", address)
        press("Open")
    }
    arrive("Remove favorite") { press("Back") }
    arrive("★ Next read · Alex") {
        press("List")
        press("Books")
    }
    arrive("Books") {
        check(allText().none { it.text.contains("Private note") })
        press("Books")
        press("Share an app")
        press("Books")
    }
    arrive("Share app") {
        check(allText().none { it.text.contains("Private note") || it.text.contains("Next read") })
        press("Share app")
    }
    arrive("Shared apps · 1") {
        press("Members")
        press("Copy setup")
        enter("Space name", "Reading group")
        enter("Your name", "Alex")
        press("Create space")
    }
    arrive("New post") {
        check(allText().any { it.text.toString() == "Books" })
        check(allText().none { it.text.contains("Next read") || it.text.contains("Shared apps") })
        press("Back")
    }
    arrive("Art club") {
        press("Art club")
        enter("Your name", "Alex")
        press("Join space")
    }
    arrive("New post") {
        check(allText().none { it.text.contains("Next read") || it.text.contains("Books") })
        press("Members")
        press("Leave space")
        check(allText().any { it.text.contains("Your posts will stay") })
        press("Back")
    }
    arrive("New post") { press("Back") }
    arrive("Book club · Archived") { press("Book club · Archived") }
    arrive("Members") {
        press("Members")
        press("Leave space")
        check(allText().any { it.text.contains("permanently deletes this space, its posts, and its shared app designs") })
        check(allText().none { it.text.contains("Your posts will stay") })
        check(allText().any { it.text.toString() == "Leave and delete space" })
        check(fake.actions == listOf("create", "invite", "add", "retry", "edit", "offer", "create", "accept"))
        press("Back")
    }
    arrive("Members") {
        press("Back")
    }
    arrive("Sign out") {
        press("Sign out")
        press("Sign out")
    }
    arrive("Sign in") { press("Back") }
}
