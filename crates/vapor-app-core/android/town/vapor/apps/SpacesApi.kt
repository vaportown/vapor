// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.util.JsonWriter
import java.io.StringWriter
import java.time.LocalDate
import java.util.UUID
import org.json.JSONObject

internal val spaceCode = Regex("vps_[0-9a-f]{32}")
private const val id = "[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}"
internal val spaceId = Regex(id)

// spec[impl shared-space.post.address]
internal val itemAddress = Regex("vapor://spaces/($id)/items/($id)")

internal class SignIn(val deviceCode: String, val userCode: String, val expiresAt: Long, val interval: Long)
internal class SpaceFailure(val status: Int) : Exception()

// All calls run on a single background worker. The fixture builds without the
// network implementation or a network permission.
internal interface SpacesApi {
    fun start(): SignIn
    fun poll(signIn: SignIn): Boolean
    fun signOut(): Boolean
    fun index(): JSONObject
    fun detail(reader: String, space: String): JSONObject
    fun submit(body: String): String
}

// The service accepts only JSON.stringify's compact spelling. Android's
// JSONObject also escapes '/' in URLs and in signed app files.
internal fun JSONObject.compact(): String {
    val output = StringWriter()
    JsonWriter(output).use { it.writeObject(this) }
    return output.toString()
}

private fun JsonWriter.writeObject(fields: JSONObject) {
    beginObject()
    for (key in fields.keys()) {
        name(key)
        when (val item = fields.get(key)) {
            is String -> value(item)
            is Long -> value(item)
            is JSONObject -> writeObject(item)
            else -> error("Unsupported field type")
        }
    }
    endObject()
}

// spec[impl shared-space.membership]
// A retry replays this exact string, including its request ID and the membership
// and audience the person reviewed. Never rebuild it on a newer snapshot.
internal fun spaceRequest(reader: String, action: String, extra: JSONObject, space: JSONObject?) =
    command(action).put("code", reader).put("requestId", UUID.randomUUID().toString()).apply {
        if (space != null) {
            put("spaceId", space.getString("id"))
            put("generation", space.getString("generation"))
            put("audience", space.getLong("audience"))
            put("reviewedAtMs", space.getLong("nowMs"))
        }
        for (key in extra.keys()) put(key, extra.get(key))
    }.compact()

internal val postFields = listOf("title", "note", "url", "date", "tag")
private val controls = Regex("[\\p{Cc}\\p{Cs}\\u061c\\u200e\\u200f\\u2028-\\u202e\\u2066-\\u206f]")

internal fun String.validText(limit: Int) = length in 1..limit && !controls.containsMatchIn(this)

internal fun JSONObject.postProblem(): String? {
    val note = getString("note")
    val tag = getString("tag")
    val date = getString("date")
    val link = getString("url")
    return when {
        !getString("title").validText(120) -> "Enter a title up to 120 characters."
        note.length > 1500 || controls.containsMatchIn(note.replace("\n", "")) -> "Use up to 1,500 characters for the note."
        tag.isNotEmpty() && !tag.validText(40) -> "Use up to 40 characters for the tag."
        date.isNotEmpty() && (date.length != 10 || runCatching { LocalDate.parse(date).year > 0 }.getOrNull() != true) ->
            "Use a date like 2026-12-31."
        link.isNotEmpty() && (!link.validText(1024) || !Regex("(?i)https://[^/@\\\\\\s]+(?:[/?#][^\\s\\\\]*)?").matches(link)) ->
            "Use an https link without credentials, up to 1,024 characters."
        else -> null
    }
}
