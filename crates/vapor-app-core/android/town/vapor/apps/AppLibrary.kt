// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import java.io.File
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import org.json.JSONArray
import org.json.JSONObject
import uniffi.vapor_app_core.nativeApps

// spec[impl app.native.local+3]
// The host supplies its no-backup directory. Only this adapter calls into Rust.
// Run request() and document I/O on a worker, pass the displayed revision back.
internal class AppLibrary(parent: File) {
    private val directory = File(parent, "apps").absolutePath

    fun request(revision: Long?, command: JSONObject): JSONObject {
        val input = JSONObject().put("revision", revision).put("command", command)
        return JSONObject(nativeApps(directory, input.toString()))
    }

    companion object {
        // Don't parse and re-encode the file in Kotlin. The signature covers exact UTF-8.
        fun read(input: InputStream): String = input.use { stream ->
            val buffer = ByteArray(8193)
            var count = 0
            while (count < buffer.size) {
                val n = stream.read(buffer, count, buffer.size - count)
                if (n == -1) break
                require(n > 0)
                count += n
            }
            require(count in 1..8192)
            Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(buffer, 0, count)).toString()
        }

        fun write(output: OutputStream, file: String) {
            output.use { it.write(file.toByteArray(Charsets.UTF_8)) }
        }
    }
}

internal fun command(action: String, app: String? = null) =
    JSONObject().put("action", action).put("app", app)

internal fun JSONObject.rows(key: String): List<JSONObject> = getJSONArray(key).let { rows ->
    List(rows.length()) { rows.getJSONObject(it) }
}

internal fun JSONObject.names(key: String): List<String> = getJSONArray(key).let { names ->
    List(names.length()) { names.getString(it) }
}

internal val properties = listOf("name", "itemLabel", "layout", "fields")

internal fun JSONObject.edits(): List<String> {
    val base = optJSONObject("base") ?: return emptyList()
    val view = getJSONObject("view")
    return properties.filter { view[it].toString() != base[it].toString() }
}

internal fun describe(key: String): String = when (key) {
    "itemLabel" -> "Item name"
    "url" -> "Link"
    "date" -> "Date"
    "author" -> "Author"
    else -> key.replaceFirstChar { it.uppercaseChar() }
}

internal fun JSONObject.describeChange(key: String) =
    if (key == "fields") names(key).joinToString { describe(it) }.ifEmpty { "Title only" }
    else if (key == "layout") layout(getString(key)) else getString(key)

internal fun layout(value: String) = when (value) {
    "date", "author", "tag" -> "Group by $value"
    else -> describe(value)
}

internal fun JSONObject.withSelection(selection: List<String>?) =
    apply { if (selection != null) put("selection", JSONArray(selection)) }
