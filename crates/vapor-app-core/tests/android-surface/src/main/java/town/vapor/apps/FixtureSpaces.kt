// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.content.Context
import org.json.JSONArray
import org.json.JSONObject

internal fun spacesApi(context: Context): SpacesApi = FixtureSpaces

// spec[verify shared-space.membership]
// spec[verify shared-space.access]
// No network permission or actual device credential. Exercise the same
// activity, request encoder, retry path, and native app store as the preview.
internal object FixtureSpaces : SpacesApi {
    const val code = "vps_0123456789abcdef0123456789abcdef"
    const val recipient = "vps_123456789abcdef0123456789abcdef0"
    const val room = "132edd65-d93a-4fbc-9a50-8ad7e2033051"
    const val item = "132edd65-d93a-4fbc-9a50-8ad7e2033052"
    const val missing = "132edd65-d93a-4fbc-9a50-8ad7e2033053"
    private const val clone = "132edd65-d93a-4fbc-9a50-8ad7e2033056"
    private const val generation = "132edd65-d93a-4fbc-9a50-8ad7e2033054"
    private const val inviteId = "132edd65-d93a-4fbc-9a50-8ad7e2033055"
    private var signedIn = false
    private var created = false
    private var joined = false
    private var copied = false
    private var invitation = JSONArray()
    private val records = JSONArray()
    private var pending: String? = null
    private var offered = JSONArray()
    val actions = mutableListOf<String>()
    val reads = mutableListOf<String>()
    @Volatile var changeDetail: ((JSONObject) -> Unit)? = null

    override fun start() = SignIn("test", "AAAA-BBBB", Long.MAX_VALUE, 1L)

    override fun poll(signIn: SignIn): Boolean {
        check(signIn.deviceCode == "test")
        signedIn = true
        return true
    }

    override fun signOut(): Boolean {
        signedIn = false
        return true
    }

    private fun summary() = JSONObject().put("id", room).put("name", "Book club")
        .put("role", "owner").put("archived", false)

    override fun index(): JSONObject {
        if (!signedIn) throw SpaceFailure(401)
        val spaces = JSONArray()
        if (created) spaces.put(summary().put("archived", joined))
        if (copied) spaces.put(summary().put("id", clone).put("name", "Reading group"))
        val invites = JSONArray()
        if (created && !joined) invites.put(JSONObject().put("name", "Art club").put("spaceId", missing).put("id", inviteId))
        return JSONObject().put("code", code).put("spaces", spaces).put("invites", invites).put("nowMs", 502L)
    }

    override fun detail(reader: String, space: String): JSONObject {
        check(signedIn && reader == code)
        reads.add(space)
        if (!created || space != room && !(joined && space == missing) && !(copied && space == clone)) throw SpaceFailure(404)
        val users = JSONArray().put(JSONObject().put("id", "me").put("label", "Alex").put("role", "owner"))
            .put(JSONObject().put("id", "them").put("label", "Taylor").put("role", "member"))
        val detail = summary().put("me", "me").put("members", users).put("audience", 7L)
            .put("generation", generation).put("nowMs", 503L)
            .put("items", records).put("invites", invitation).put("offers", offered)
        // While Alex joins Art club, everyone else leaves the archived Book club.
        if (space == room && joined) {
            users.remove(1)
            detail.put("archived", true).put("audience", 9L).put("invites", JSONArray())
        }
        if (space == missing || space == clone) {
            detail.put("id", space).put("name", if (space == missing) "Art club" else "Reading group")
                .put("role", if (space == missing) "member" else "owner")
                .put("items", JSONArray()).put("offers", JSONArray()).put("invites", JSONArray())
        }
        return JSONObject(detail.toString()).also { changeDetail?.invoke(it) }
    }

    override fun submit(body: String): String {
        val change = JSONObject(body)
        val action = change.getString("action")
        check("Private note" !in body && signedIn && change.getString("code") == code)
        check(spaceId.matches(change.getString("requestId")))
        if (pending != null) {
            check(body == pending)
            pending = null
            actions.add("retry")
            return room
        }
        actions.add(action)
        if (action == "create") {
            check(change.length() == 5 && change.getString("label") == "Alex")
            if (created) {
                check(change.getString("name") == "Reading group")
                copied = true
                return clone
            }
            check(change.getString("name") == "Book club")
            created = true
            return room
        }
        if (action == "accept") {
            check(change.length() == 6 && change.getString("spaceId") == missing && change.getString("inviteId") == inviteId)
            joined = true
            return missing
        }
        check(change.getString("spaceId") == room && change.getString("generation") == generation)
        check(change.getLong("audience") == 7L && change.getLong("reviewedAtMs") == 503L)
        when (action) {
            "invite" -> {
                check(change.getString("recipient") == recipient)
                invitation = JSONArray().put(JSONObject().put("code", "••••bcdef0").put("id", inviteId))
            }
            "add" -> {
                check(change.length() == 8 && "https://example.com/a" in body && "\\/" !in body)
                val fields = change.getJSONObject("fields")
                check(fields.length() == 5 && fields.getString("title") == "Next read")
                check(fields.getString("note") == "One\nTwo" && fields.getString("url") == "https://example.com/a")
                check(fields.getString("tag") == "Book" && fields.getString("date") == "2028-02-29")
                records.put(fields.put("id", item).put("revision", 8L).put("author", "me").put("authorLabel", "Alex"))
                pending = body
                throw SpaceFailure(503)
            }
            "edit" -> {
                check(change.getString("itemId") == item && change.getLong("revision") == 8L)
                throw SpaceFailure(409)
            }
            "offer" -> {
                val file = change.getString("package")
                check("Books" in file && "Next read" !in file)
                offered = JSONArray().put(JSONObject().put("authorLabel", "Alex").put("package", file))
            }
            else -> error("Unexpected mutation")
        }
        return room
    }
}
