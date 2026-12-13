// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.graphics.Typeface
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.window.OnBackInvokedDispatcher
import android.widget.Button
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.RadioGroup
import android.widget.ScrollView
import android.widget.TextView
import android.widget.Toast
import java.util.concurrent.Executors
import org.json.JSONArray
import org.json.JSONObject
import uniffi.vapor_app_core.SurfaceException

/** Embed as a non-exported activity. No login, network, or device storage permission. */
class NativeAppsActivity : Activity() {
    private val worker = Executors.newSingleThreadExecutor()
    private val library by lazy { AppLibrary(noBackupFilesDir) }
    private var snapshot = JSONObject()
    private lateinit var page: LinearLayout
    private var busy = false
    private var back: (() -> Unit)? = null
    private var outgoing: String? = null
    private var pickerResult: (() -> Unit)? = null

    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        if (Build.VERSION.SDK_INT >= 33) {
            onBackInvokedDispatcher.registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT, ::goBack
            )
        }
        outgoing = state?.getString("outgoing")
        reload()
    }

    override fun onSaveInstanceState(state: Bundle) {
        super.onSaveInstanceState(state)
        // A picker can outlive this activity. Only the approved file may leave the library.
        outgoing?.let { state.putString("outgoing", it) }
    }

    override fun onDestroy() {
        worker.shutdown()
        super.onDestroy()
    }

    @Deprecated("Keep native back navigation on API 28.")
    override fun onBackPressed() = goBack()

    private fun goBack() {
        if (!busy) back?.invoke() ?: finish()
    }

    private fun notifyUser(message: String) =
        Toast.makeText(this, message, Toast.LENGTH_LONG).show()

    private fun <T> perform(work: () -> T, then: (T) -> Unit) {
        if (busy) return
        busy = true
        worker.execute {
            val result = runCatching { work() }
            runOnUiThread {
                if (!isDestroyed && !isFinishing) {
                    busy = false
                    result.fold(then) { error ->
                        val message = when (error) {
                            is SurfaceException.Invalid -> error.detail
                            is SurfaceException.Unavailable -> error.detail
                            else -> "Could not read or save the app. Try another file."
                        }
                        notifyUser(message)
                    }
                    val resultAction = pickerResult
                    pickerResult = null
                    resultAction?.invoke()
                }
            }
        }
    }

    private fun update(input: JSONObject, then: () -> Unit = ::showFocus) {
        val revision = if (input.getString("action") == "list") null else snapshot.getLong("revision")
        perform({ library.request(revision, input) }) {
            snapshot = it
            then()
        }
    }

    private fun reload() {
        screen("Apps", null)
        button("Reload", ::reload)
        update(command("list"), ::home)
    }

    private fun home() {
        screen("Apps", null)
        button("New app") {
            screen("New app", ::home)
            val name = input("App name")
            button("Create app") { update(command("create").put("name", name.text.toString().trim())) }
            name.requestFocus()
        }
        button("Open app") { chooseFile() }
        snapshot.rows("apps").forEach { app ->
            button(app.getJSONObject("view").getString("name")) { showApp(app) }
        }
        text("Saved on this device.")
        button("Reload", ::reload)
    }

    private fun showFocus() {
        val app = snapshot.rows("apps").find { it.getString("id") == snapshot.optString("focus") }
        if (app == null) home() else showApp(app)
    }

    private fun showApp(app: JSONObject) {
        val view = app.getJSONObject("view")
        val id = app.getString("id")
        screen(view.getString("name"), ::home)
        button("Add " + view.getString("itemLabel").replaceFirstChar { it.lowercaseChar() }) {
            editItem(app, null)
        }
        button("Share") { share(id, null) }
        button("Edit app") { editApp(app) }
        if (!app.getBoolean("mine") && app.edits().isNotEmpty()) {
            button("Suggest edits") {
                screen("Suggest edits", { showApp(app) })
                val selected = choices(app.edits(), view, emptyList())
                button("Review") { share(id, selected()) }
            }
        }
        val fields = view.names("fields")
        val order = view.getString("layout")
        val items = app.rows("items").sortedByDescending { it.getBoolean("favorite") }
        val groups = items.groupBy {
            val values = it.getJSONObject("values")
            when (order) {
                "date", "tag" -> values.getString(order).ifBlank { "No $order" }
                "author" -> "You"
                else -> ""
            }
        }
        for ((group, rows) in groups.toSortedMap()) {
            if (group.isNotEmpty()) text(group, bold = true)
            rows.forEach { row ->
                val values = row.getJSONObject("values")
                val label = buildList {
                    add((if (row.getBoolean("favorite")) "★ " else "") + values.getString("title"))
                    for (field in fields) {
                        if (field == order) continue
                        val value = if (field == "author") "You" else values.getString(field)
                        if (value.isNotBlank()) add(value)
                    }
                }
                val separator = if (order == "cards") "\n" else " · "
                button(label.joinToString(separator)) { editItem(app, row) }
            }
        }
    }

    private fun editItem(app: JSONObject, item: JSONObject?) {
        val view = app.getJSONObject("view")
        val id = app.getString("id")
        screen(view.getString("itemLabel"), { showApp(app) })
        val values = item?.getJSONObject("values")?.let { JSONObject(it.toString()) } ?: JSONObject()
        val fields = (listOf("title") + view.names("fields") + view.getString("layout"))
            .distinct().filter { it in listOf("title", "note", "url", "date", "tag") }
        val inputs = fields.associateWith { key ->
            val hint = if (key == "date") "Date (YYYY-MM-DD)" else describe(key)
            input(hint, values.optString(key), key == "note")
        }
        button("Save") {
            inputs.forEach { (key, box) -> values.put(key, box.text.toString().trim()) }
            update(command("save_item", id).put("id", item?.getString("id")).put("values", values))
        }
        if (item != null) {
            val favorite = item.getBoolean("favorite")
            button(if (favorite) "Remove favorite" else "Favorite") {
                update(command("favorite", id).put("id", item.getString("id")).put("favorite", !favorite))
            }
            button("Delete item") {
                confirm("Delete this item?", { editItem(app, item) }) {
                    update(command("delete_item", id).put("id", item.getString("id")))
                }
            }
        }
    }

    private fun editApp(app: JSONObject) {
        val view = app.getJSONObject("view")
        val id = app.getString("id")
        screen("Edit app", { showApp(app) })
        val name = input("App name", view.getString("name"))
        val item = input("Item name", view.getString("itemLabel"))
        val layouts = listOf("list", "cards", "date", "tag", "author")
        val options = RadioGroup(this)
        text("Layout", bold = true)
        layouts.forEach { value ->
            options.addView(RadioButton(this).apply {
                this.id = View.generateViewId()
                text = layout(value)
                isChecked = value == view.getString("layout")
            })
        }
        page.addView(options)
        text("Show", bold = true)
        val fields = view.names("fields")
        val controls = (fields + listOf("note", "url", "date", "tag", "author")).distinct()
            .associateWith { checkBox(describe(it), it in fields) }
        fun design() = JSONObject(view.toString())
            .put("name", name.text.toString().trim())
            .put("itemLabel", item.text.toString().trim())
            .put("fields", JSONArray(controls.filterValues { it.isChecked }.keys.toList()))
            .put("layout", layouts[options.indexOfChild(options.findViewById<RadioButton>(options.checkedRadioButtonId))])
        button("Save") { update(command("edit", id).put("source", design().toString())) }
        button("Edit source") {
            screen("Edit source", { editApp(app) })
            val source = input("Design", design().toString(2), true)
            source.typeface = Typeface.MONOSPACE
            button("Save") { update(command("edit", id).put("source", source.text.toString())) }
        }
        val history = app.rows("history")
        if (history.isNotEmpty()) button("History") {
            screen("History", { editApp(app) })
            history.forEachIndexed { index, version ->
                text(version.toString(2), code = true)
                button("Restore design") { update(command("restore", id).put("index", index)) }
            }
        }
        button("Delete app") {
            confirm("Delete this app and its items from this device?", { editApp(app) }) {
                update(command("delete_app", id), ::home)
            }
        }
    }

    private fun confirm(title: String, cancel: () -> Unit, remove: () -> Unit) {
        screen(title, cancel)
        button("Cancel", cancel)
        button("Delete", remove)
    }

    private fun share(id: String, selection: List<String>?) {
        update(command("preview_share", id).withSelection(selection)) {
            review(null, selection)
        }
    }

    private fun choices(keys: List<String>, view: JSONObject, conflicts: List<String>): () -> List<String> {
        val options = keys.associateWith { key ->
            val box = checkBox(describe(key) + " · " + view.describeChange(key), key !in conflicts)
            box.isEnabled = key !in conflicts
            box
        }
        return { options.filterValues { it.isChecked }.keys.toList() }
    }

    // spec[impl app.share.definition]
    private fun review(file: String?, proposal: List<String>?) {
        val info = snapshot.getJSONObject("review")
        val view = info.getJSONObject("definition")
        val kind = info.getString("kind")
        val confirm = when (kind) {
            "add" -> "Add app"
            "update" -> "Update app"
            "proposal" -> "Apply selected edits"
            "suggest" -> "Save suggestion"
            else -> "Save app file"
        }
        screen(view.getString("name"), if (file == null) ::showFocus else ::home)
        text(layout(view.getString("layout")) + " · " + view.describeChange("fields"))
        text(when (kind) {
            "suggest" -> "Only the selected edits go to the publisher."
            "proposal" -> "Choose the edits to keep in your draft."
            "add" -> "This app starts empty on this device. You can reuse and share the design."
            "update" -> "Your items and personal edits stay on this device."
            else -> "People can reuse and share this design. Your items stay here. Only the publisher can share a new version."
        })
        val conflicts = info.names("conflicts")
        if (conflicts.isNotEmpty()) text("Keeping yours · " + conflicts.joinToString { describe(it) })
        val changes = info.names("changes")
        val chosen = if (kind == "proposal") choices(changes, view, conflicts) else null
        if (chosen == null) changes.forEach { text(describe(it) + " · " + view.describeChange(it)) }
        button(confirm) {
            if (file != null) {
                update(command("open").put("file", file).withSelection(chosen?.invoke()))
            } else {
                update(command("share", info.getString("app")).withSelection(proposal)) {
                    outgoing = snapshot.getString("file")
                    val name = view.getString("id") + if (proposal == null) ".vapor-app.json" else ".vapor-proposal.json"
                    showFocus()
                    saveFile(name)
                }
            }
        }
        button("Show details") {
            if (page.findViewWithTag<View>("details") != null) return@button
            val first = page.childCount
            text(view.toString(2), code = true)
            page.getChildAt(first).tag = "details"
            text(if (kind in listOf("suggest", "proposal")) "Contributor" else "Publisher", bold = true)
            text(info.getString("publisher"), code = true)
            text("SHA-256", bold = true)
            text(info.getString("digest"), code = true)
        }
    }

    private fun chooseFile() {
        val open = Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
        open.type = "*/*"
        pick(open, OPEN)
    }

    private fun saveFile(name: String) {
        val save = Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE)
        save.type = "application/json"
        save.putExtra(Intent.EXTRA_TITLE, name)
        pick(save, SAVE)
    }

    private fun pick(intent: Intent, code: Int) {
        try {
            startActivityForResult(intent, code)
        } catch (_: ActivityNotFoundException) {
            outgoing = null
            notifyUser("Open the system file picker to use app files.")
        }
    }

    @Deprecated("Use system document results on API 28.")
    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        // A recreated activity may be loading the library when the picker returns.
        if (busy) {
            pickerResult = { completePicker(request, result, data) }
        } else completePicker(request, result, data)
    }

    private fun completePicker(request: Int, result: Int, data: Intent?) {
        val uri = data?.data
        val file = outgoing
        outgoing = null
        if (result != RESULT_OK || uri == null || uri.scheme != "content") return
        if (request == OPEN) {
            val revision = snapshot.optLong("revision", -1L)
            perform({
                val contents = AppLibrary.read(requireNotNull(contentResolver.openInputStream(uri)))
                val latest = if (revision < 0) library.request(null, command("list")).getLong("revision") else revision
                library.request(latest, command("preview_open").put("file", contents)) to contents
            }) { (reply, contents) ->
                snapshot = reply
                review(contents, null)
            }
        } else if (request == SAVE && file != null) {
            perform({ AppLibrary.write(requireNotNull(contentResolver.openOutputStream(uri, "wt")), file) }) {
                notifyUser("File saved.")
            }
        }
    }

    private fun screen(title: String, previous: (() -> Unit)?) {
        back = previous
        val margin = (20 * resources.displayMetrics.density).toInt()
        page = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(margin, margin, margin, margin)
        }
        setContentView(ScrollView(this).apply {
            addView(page)
            if (Build.VERSION.SDK_INT >= 35) {
                setOnApplyWindowInsetsListener { view, insets ->
                    val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime())
                    view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                    insets
                }
            }
        })
        if (previous != null) button("Back", previous)
        text(title, bold = true, heading = true)
    }

    private fun text(content: String, bold: Boolean = false, heading: Boolean = false, code: Boolean = false) {
        page.addView(TextView(this).apply {
            text = content
            textSize = if (heading) 26f else if (code) 13f else 16f
            if (bold) setTypeface(typeface, Typeface.BOLD)
            if (code) {
                typeface = Typeface.MONOSPACE
                setTextIsSelectable(true)
            }
            isAccessibilityHeading = heading
            setPadding(0, 12, 0, 12)
        })
    }

    private fun button(label: String, action: () -> Unit) {
        page.addView(Button(this).apply {
            text = label
            isAllCaps = false
            setOnClickListener { if (!busy) action() }
        }, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
    }

    private fun checkBox(label: String, checked: Boolean) =
        CheckBox(this).apply {
            text = label
            isChecked = checked
            page.addView(this)
        }

    private fun input(label: String, value: String = "", multiline: Boolean = false) =
        EditText(this).apply {
            hint = label
            contentDescription = label
            setText(value)
            if (multiline) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
                minLines = 3
            } else setSingleLine()
            page.addView(this)
        }

    private companion object {
        const val OPEN = 1
        const val SAVE = 2
    }
}
