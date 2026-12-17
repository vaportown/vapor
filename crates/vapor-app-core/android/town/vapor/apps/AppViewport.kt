// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.view.View
import android.view.ViewGroup
import android.widget.AbsListView
import android.widget.BaseAdapter
import android.widget.LinearLayout
import android.widget.ListView
import android.widget.ScrollView
import android.widget.TextView

// Wait for measured content. A listener on the window would keep a replaced
// reader alive if Back detached it before its first layout.
internal fun ScrollView.restoreAfterLayout(offset: () -> Int) {
    addOnLayoutChangeListener(object : View.OnLayoutChangeListener {
        override fun onLayoutChange(
            view: View, left: Int, top: Int, right: Int, bottom: Int,
            oldLeft: Int, oldTop: Int, oldRight: Int, oldBottom: Int
        ) {
            view.removeOnLayoutChangeListener(this)
            scrollTo(0, offset())
        }
    })
}

/** Lightweight descriptions of an already loaded snapshot. Binding a row never opens it. */
internal class AppRows {
    enum class Kind { Entry, Card, Heading, Code, Action }

    class Row(val id: String, val kind: Kind, val label: () -> CharSequence, val action: (() -> Unit)?)

    val items = mutableListOf<Row>()

    fun entry(id: String, label: CharSequence, card: Boolean = false, action: () -> Unit) =
        entry(id, { label }, card, action)

    fun entry(id: String, label: () -> CharSequence, card: Boolean = false, action: () -> Unit) {
        items.add(Row(id, if (card) Kind.Card else Kind.Entry, label, action))
    }

    fun heading(id: String, label: String) {
        items.add(Row(id, Kind.Heading, { label }, null))
    }

    fun code(id: String, label: () -> String) {
        items.add(Row(id, Kind.Code, label, null))
    }

    fun action(id: String, label: String, action: () -> Unit) {
        items.add(Row(id, Kind.Action, { label }, action))
    }
}

/** Long collections replace the vertical scroller, so Android measures and
 * recycles only the visible rows. The form above and actions below stay in
 * the same scrolling surface. Screen positions live only in this activity. */
internal class AppViewport(private val ui: NativeAppsActivity) {
    // Index zero denotes the controls above the collection in either scroller.
    private data class Position(val id: String?, val index: Int, val offset: Int) {
        fun resolve(rows: List<AppRows.Row>): Int {
            val found = id?.let { id -> rows.indexOfFirst { it.id == id } } ?: -1
            return if (found >= 0) found + 1 else index.coerceAtMost(rows.size)
        }
    }
    private val positions = linkedMapOf<String, Position>()
    private var save: (() -> Unit)? = null

    fun leave() {
        save?.invoke()
        save = null
    }

    private fun remember(key: String, position: Position) {
        positions.remove(key)
        positions[key] = position
        if (positions.size > 32) positions.remove(positions.keys.first())
    }

    fun display(key: String, header: LinearLayout, rows: List<AppRows.Row>): LinearLayout {
        val scroller = header.parent as ScrollView
        val previous = positions[key]
        // Short menus stay part of their existing form, including any input focus.
        if (rows.size <= 8) {
            val cells = rows.map { row -> ui.cell(header, row.kind).also { ui.bindCell(it, row) } }
            fun top(index: Int): Int {
                val cell = cells.getOrNull(index - 1) ?: return 0
                return cell.top - (cell.layoutParams as LinearLayout.LayoutParams).topMargin
            }
            save = {
                if (scroller.isLaidOut) {
                    val index = (cells.size downTo 1).firstOrNull { top(it) <= scroller.scrollY } ?: 0
                    remember(key, Position(rows.getOrNull(index - 1)?.id, index, top(index) - scroller.scrollY))
                }
            }
            if (previous != null) {
                scroller.restoreAfterLayout { top(previous.resolve(rows)) - previous.offset }
            }
            return header
        }

        val margin = header.paddingLeft
        val footer = LinearLayout(ui).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(margin, 0, margin, header.paddingBottom)
        }
        scroller.removeView(header)
        // ListView also inspects the header when restoring far below it, before
        // the header has ever been measured or attached in this list.
        header.layoutParams = AbsListView.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT
        )
        header.setPadding(margin, header.paddingTop, margin, 0)
        val list = object : ListView(ui) {
            private var restore = previous

            override fun onLayout(changed: Boolean, left: Int, top: Int, right: Int, bottom: Int) {
                // setSelectionFromTop uses the measured list padding. Restoring before
                // measurement would hide part of the first row behind the system bars.
                restore?.let { position ->
                    restore = null
                    setSelectionFromTop(position.resolve(rows), position.offset)
                }
                super.onLayout(changed, left, top, right, bottom)
            }
        }.apply {
            divider = null
            itemsCanFocus = true
            isFastScrollEnabled = true
            addHeaderView(header)
            addFooterView(footer)
            adapter = Cells(ui, rows, margin)
        }
        save = {
            val index = list.firstVisiblePosition
            list.getChildAt(0)?.let {
                remember(key, Position(rows.getOrNull(index - 1)?.id, index, it.top - list.paddingTop))
            }
        }
        ui.showScrollable(list)
        return footer
    }

    private class Cells(
        val ui: NativeAppsActivity,
        val rows: List<AppRows.Row>,
        val margin: Int
    ) : BaseAdapter() {
        override fun getCount() = rows.size
        override fun getItem(position: Int) = rows[position]
        override fun getItemId(position: Int) = position.toLong()
        override fun getViewTypeCount() = AppRows.Kind.entries.size
        override fun getItemViewType(position: Int) = rows[position].kind.ordinal

        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
            val row = getItem(position)
            val view = convertView as? LinearLayout ?: LinearLayout(ui).apply {
                orientation = LinearLayout.VERTICAL
                setPadding(margin, 0, margin, 0)
                ui.cell(this, row.kind)
            }
            ui.bindCell(view.getChildAt(0) as TextView, row)
            return view
        }
    }
}
