// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Intent
import android.content.res.ColorStateList
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.text.SpannableString
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.text.style.RelativeSizeSpan
import android.view.Gravity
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
import kotlin.math.roundToInt
import org.json.JSONArray
import org.json.JSONObject
import uniffi.vapor_app_core.SurfaceException

// Match the name in the reviewed design, including a proposal's selected edits.
internal fun appFilename(name: String, version: Long, proposal: Boolean): String {
    val words = name.replace(Regex("[^\\p{L}\\p{M}\\p{N}]+"), "-").trim('-')
    val stem = words.takeIf { it.isNotEmpty() && it.toByteArray().size <= 140 } ?: "App"
    val kind = if (proposal) "vapor-proposal" else "vapor-app"
    return "$stem-v$version.$kind.json"
}

/** Embed as a non-exported activity. Private apps work offline. Only Shared spaces signs in. */
class NativeAppsActivity : Activity() {
    private val worker = Executors.newSingleThreadExecutor()
    private val library by lazy { AppLibrary(noBackupFilesDir) }
    private val spaces by lazy { SharedSpaces(this, spacesApi(applicationContext)) }
    internal var snapshot = JSONObject()
        private set
    private val viewport = AppViewport(this)
    private lateinit var page: LinearLayout
    private lateinit var retry: Button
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

    override fun onResume() {
        super.onResume()
        spaces.resume()
    }

    override fun onPause() {
        spaces.pause()
        super.onPause()
    }

    override fun onDestroy() {
        spaces.close()
        worker.shutdown()
        super.onDestroy()
    }

    @Deprecated("Keep native back navigation on API 28.")
    override fun onBackPressed() = goBack()

    private fun goBack() {
        if (!busy) back?.invoke() ?: finish()
    }

    internal fun notifyUser(message: String) =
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
                        retry.visibility = View.VISIBLE
                        notifyUser(message)
                    }
                    val resultAction = pickerResult
                    pickerResult = null
                    resultAction?.invoke()
                }
            }
        }
    }

    internal fun update(input: JSONObject, then: () -> Unit = ::showFocus) {
        val revision = if (input.getString("action") == "list") null else snapshot.getLong("revision")
        perform({ library.request(revision, input) }) {
            snapshot = it
            then()
        }
    }

    private fun reload() {
        screen("Apps", null)
        update(command("list"), ::home)
    }

    internal fun home() {
        screen("Apps", null)
        text("Saved on this device.")
        val actions = actionPair()
        button("New app", Style.Primary, actions) {
            screen("New app", ::home)
            val name = input("App name")
            button("Create app", Style.Primary) {
                update(command("create").put("name", name.text.toString().trim()))
            }
            name.requestFocus()
        }
        button("Open app", parent = actions) { chooseFile() }
        button("Shared spaces") { spaces.open() }
        collection("apps") { rows ->
            snapshot.rows("apps").forEach { app ->
                rows.entry(app.getString("id"), app.getJSONObject("view").getString("name")) { showApp(app) }
            }
        }
    }

    private fun showFocus() {
        val app = snapshot.rows("apps").find { it.getString("id") == snapshot.optString("focus") }
        if (app == null) home() else showApp(app)
    }

    private fun showApp(app: JSONObject) {
        val view = app.getJSONObject("view")
        val id = app.getString("id")
        screen(view.getString("name"), ::home)
        button("Add " + view.getString("itemLabel").replaceFirstChar { it.lowercaseChar() }, Style.Primary) {
            editItem(app, null)
        }
        val actions = actionPair()
        button("Share", parent = actions) { share(id, null) }
        button("Edit app", parent = actions) { editApp(app) }
        if (!app.getBoolean("mine") && app.edits().isNotEmpty()) {
            button("Suggest edits") {
                screen("Suggest edits", { showApp(app) })
                val selected = choices(app.edits(), view, emptyList())
                button("Review", Style.Primary) { share(id, selected()) }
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
        collection("items/$id") { list ->
            for ((group, rows) in groups.toSortedMap()) {
                if (group.isNotEmpty()) list.heading("group/" + rows.first().getString("id"), group)
                rows.forEach { row ->
                    list.entry(row.getString("id"), {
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
                        val item = SpannableString(label.joinToString(separator))
                        if (row.getBoolean("favorite")) {
                            item.setSpan(ForegroundColorSpan(getColor(R.color.accent)), 0, 1, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                        }
                        if (label.size > 1) {
                            val start = label.first().length
                            item.setSpan(ForegroundColorSpan(getColor(R.color.muted)), start, item.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            item.setSpan(RelativeSizeSpan(0.9f), start, item.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                        }
                        item
                    }, card = order == "cards") { editItem(app, row) }
                }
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
        button("Save", Style.Primary) {
            inputs.forEach { (key, box) -> values.put(key, box.text.toString().trim()) }
            update(command("save_item", id).put("id", item?.getString("id")).put("values", values))
        }
        if (item != null) {
            val favorite = item.getBoolean("favorite")
            button(if (favorite) "Remove favorite" else "Favorite") {
                update(command("favorite", id).put("id", item.getString("id")).put("favorite", !favorite))
            }
            button("Delete item", Style.Delete) {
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
                minHeight = dp(48)
                textSize = 16f
                isChecked = value == view.getString("layout")
            }, ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT)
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
        button("Save", Style.Primary) { update(command("edit", id).put("source", design().toString())) }
        button("Edit source") {
            screen("Edit source", { editApp(app) })
            val source = input("Design", design().toString(2), true)
            source.typeface = Typeface.MONOSPACE
            button("Save", Style.Primary) { update(command("edit", id).put("source", source.text.toString())) }
        }
        val history = app.rows("history")
        if (history.isNotEmpty()) button("History") {
            screen("History", { editApp(app) })
            collection("history/$id") { rows ->
                history.forEachIndexed { index, version ->
                    rows.code("version/$index") { version.toString(2) }
                    rows.action("restore/$index", "Restore design") { update(command("restore", id).put("index", index)) }
                }
            }
        }
        button("Delete app", Style.Delete) {
            confirm("Delete this app and its items from this device?", { editApp(app) }) {
                update(command("delete_app", id), ::home)
            }
        }
    }

    private fun confirm(title: String, cancel: () -> Unit, remove: () -> Unit) {
        screen(title, cancel)
        button("Cancel", action = cancel)
        button("Delete", Style.Delete, action = remove)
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
        button(confirm, Style.Primary) {
            if (file != null) {
                update(command("open").put("file", file).withSelection(chosen?.invoke()))
            } else {
                update(command("share", info.getString("app")).withSelection(proposal)) {
                    outgoing = snapshot.getString("file")
                    val name = appFilename(view.getString("name"), view.getLong("version"), kind == "suggest")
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

    internal fun screen(title: String, previous: (() -> Unit)?) = screen(title, previous, keepOffset = false)

    internal fun screen(title: String, previous: (() -> Unit)?, keepOffset: Boolean) {
        val offset = if (keepOffset) (page.parent as? ScrollView)?.scrollY else null
        viewport.leave()
        spaces.screenChanged()
        back = previous
        page = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            val margin = dp(maxOf(22, (resources.configuration.screenWidthDp - 580) / 2))
            setPadding(margin, dp(if (previous == null) 30 else 8), margin, dp(32))
        }
        val scroller = ScrollView(this).apply { addView(page) }
        showScrollable(scroller)
        if (offset != null && offset > 0) scroller.restoreAfterLayout { offset }
        if (previous != null) {
            button("Back", Style.Back, action = previous).apply {
                setCompoundDrawablesRelativeWithIntrinsicBounds(R.drawable.back, 0, 0, 0)
                compoundDrawablePadding = dp(4)
            }
        }
        page.addView(TextView(this).apply {
            text = title
            textSize = 28f
            setTypeface(Typeface.MONOSPACE, Typeface.BOLD)
            setTextColor(getColor(R.color.paper))
            isAccessibilityHeading = true
            if (previous == null) {
                setCompoundDrawablesRelativeWithIntrinsicBounds(R.drawable.apps, 0, 0, 0)
                compoundDrawablePadding = dp(12)
            }
            setPadding(0, dp(4), 0, dp(10))
        })
        retry = button("Reload", action = ::reload).apply { visibility = View.GONE }
    }

    private fun dp(value: Int) = (value * resources.displayMetrics.density).roundToInt()

    internal fun showScrollable(surface: View) {
        if (Build.VERSION.SDK_INT >= 35) {
            surface.setOnApplyWindowInsetsListener { view, insets ->
                val bars = insets.getInsets(WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or WindowInsets.Type.ime())
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
                insets
            }
        }
        setContentView(surface)
    }

    internal fun collection(key: String, build: (AppRows) -> Unit) {
        val rows = AppRows()
        build(rows)
        page = viewport.display(key, page, rows.items)
    }

    internal fun cell(parent: LinearLayout, kind: AppRows.Kind): TextView = when (kind) {
        AppRows.Kind.Code -> text("", code = true, parent = parent)
        AppRows.Kind.Heading -> text("", bold = true, parent = parent)
        AppRows.Kind.Action -> button("", parent = parent) {}
        AppRows.Kind.Entry, AppRows.Kind.Card -> entry("", kind == AppRows.Kind.Card, parent) {}
    }

    internal fun bindCell(cell: TextView, row: AppRows.Row) {
        cell.text = row.label()
        row.action?.let { action -> cell.setOnClickListener { if (!busy) action() } }
    }

    internal fun text(content: String, bold: Boolean = false, code: Boolean = false, parent: LinearLayout = page): TextView =
        TextView(this).apply {
            text = content
            textSize = if (code) 14f else 16f
            setTextColor(getColor(if (bold || code) R.color.paper else R.color.muted))
            if (bold) setTypeface(typeface, Typeface.BOLD)
            if (code) {
                typeface = Typeface.MONOSPACE
                setTextIsSelectable(true)
            }
            isAccessibilityHeading = bold
            setLineSpacing(dp(3).toFloat(), 1f)
            setPadding(0, dp(if (bold) 20 else 4), 0, dp(8))
            parent.addView(this)
        }

    // Keep both short actions together when each one fits at the current text size.
    internal fun actionPair(): LinearLayout {
        val config = resources.configuration
        if (config.screenWidthDp < 320 * config.fontScale) return page
        return LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            page.addView(this)
        }
    }

    internal enum class Style { Primary, Secondary, Back, Delete, Row, Card }

    internal fun entry(label: CharSequence, card: Boolean = false, parent: LinearLayout = page, action: () -> Unit): Button {
        val button = button(label, if (card) Style.Card else Style.Row, parent, action).apply {
            setCompoundDrawablesRelativeWithIntrinsicBounds(0, 0, R.drawable.next, 0)
            compoundDrawablePadding = dp(14)
        }
        if (!card) parent.addView(View(this).apply { setBackgroundColor(getColor(R.color.hairline)) },
            ViewGroup.LayoutParams.MATCH_PARENT, dp(1))
        return button
    }

    internal fun button(
        label: CharSequence,
        style: Style = Style.Secondary,
        parent: LinearLayout = page,
        action: () -> Unit
    ) = Button(this).apply {
        val leading = style == Style.Row || style == Style.Card || style == Style.Back
        val fill = when (style) {
            Style.Primary -> R.color.paper
            Style.Secondary -> R.color.selection
            Style.Card -> R.color.field
            else -> R.color.panel
        }
        text = label
        isAllCaps = false
        setSingleLine(false)
        ellipsize = null
        textSize = if (style == Style.Back) 15f else 16f
        setTextColor(getColor(when (style) {
            Style.Primary -> R.color.panel
            Style.Delete -> R.color.accent
            else -> R.color.paper
        }))
        gravity = if (leading) Gravity.START or Gravity.CENTER_VERTICAL else Gravity.CENTER
        val surface = GradientDrawable().apply {
            cornerRadius = dp(10).toFloat()
            setColor(getColor(fill))
        }
        val ripple = if (style == Style.Primary) 0x30000000 else 0x24ffffff
        background = RippleDrawable(ColorStateList.valueOf(ripple), surface, null)
        stateListAnimator = null
        elevation = 0f
        minHeight = dp(if (style == Style.Row || style == Style.Card) 60 else 48)
        minWidth = dp(48)
        val horizontal = dp(if (style == Style.Row || style == Style.Back) 0 else 16)
        setPadding(horizontal, dp(12), horizontal, dp(12))
        setOnClickListener { if (!busy) action() }
        val width = when {
            style == Style.Back -> ViewGroup.LayoutParams.WRAP_CONTENT
            parent.orientation == LinearLayout.VERTICAL -> ViewGroup.LayoutParams.MATCH_PARENT
            else -> 0
        }
        parent.addView(this, LinearLayout.LayoutParams(width, ViewGroup.LayoutParams.WRAP_CONTENT).apply {
            topMargin = dp(if (style == Style.Back) 0 else 10)
            if (width == 0) {
                weight = 1f
                if (parent.childCount > 0) marginStart = dp(10)
            }
        })
    }

    private fun checkBox(label: String, checked: Boolean) =
        CheckBox(this).apply {
            text = label
            textSize = 16f
            minHeight = dp(48)
            isChecked = checked
            page.addView(this)
        }

    internal fun input(label: String, value: String = "", multiline: Boolean = false) =
        EditText(this).apply {
            hint = label
            contentDescription = label
            minHeight = dp(52)
            textSize = 16f
            setTextColor(getColor(R.color.paper))
            setHintTextColor(getColor(R.color.muted))
            setText(value)
            if (multiline) {
                inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_MULTI_LINE
                minLines = 3
            } else setSingleLine()
            if (value.isNotEmpty()) this@NativeAppsActivity.text(label)
            page.addView(this)
        }

    private companion object {
        const val OPEN = 1
        const val SAVE = 2
    }
}
