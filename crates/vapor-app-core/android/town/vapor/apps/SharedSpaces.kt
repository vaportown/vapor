// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Handler
import android.os.Looper
import java.util.concurrent.Executors
import org.json.JSONObject
import town.vapor.apps.NativeAppsActivity.Style

// spec[impl shared-space.separate+2]
// Server records live only on the active screen. A navigation invalidates every
// in-flight read. Refresh only browsing screens, never a draft or confirmation.
internal class SharedSpaces(private val ui: NativeAppsActivity, private val api: SpacesApi) {
    private val worker = Executors.newSingleThreadExecutor()
    private val main = Handler(Looper.getMainLooper())
    private var page = 0L
    private var active = false
    private var refresh: Runnable? = null
    private var inFlight = false
    private val personal by lazy { ui.getSharedPreferences("space-choices", Context.MODE_PRIVATE) }

    fun screenChanged() {
        page++
        refresh?.let { main.removeCallbacks(it) }
        refresh = null
        inFlight = false
    }

    fun pause() {
        active = false
        refresh?.let { main.removeCallbacks(it) }
    }

    fun resume() {
        active = true
        refresh?.let { if (!inFlight) main.post(it) }
    }

    fun close() {
        screenChanged()
        worker.shutdown()
    }

    private fun later(delay: Long = 15_000, action: () -> Unit) {
        refresh?.let { main.removeCallbacks(it) }
        val task = Runnable(action)
        refresh = task
        if (active) main.postDelayed(task, delay)
    }

    private fun <T> run(
        work: () -> T, failure: (Int) -> Unit = { problem(it) }, done: (T) -> Unit
    ) {
        if (inFlight) return
        inFlight = true
        val origin = page
        worker.execute {
            val result = runCatching(work)
            main.post {
                if (page != origin || ui.isFinishing || ui.isDestroyed) return@post
                inFlight = false
                val error = result.exceptionOrNull()
                if (error != null) {
                    failure((error as? SpaceFailure)?.status ?: 0)
                } else {
                    // Treat incomplete service responses as unavailable.
                    try {
                        done(result.getOrThrow())
                    } catch (_: org.json.JSONException) {
                        problem(404)
                    }
                }
            }
        }
    }

    private fun problem(status: Int, retry: (() -> Unit)? = null): Unit = with(ui) {
        if (status == 401) return signIn()
        screen("Shared spaces", ::home)
        text(when (status) {
            400 -> "Check the details and try again."
            404 -> "This space or post is unavailable."
            409 -> "The review expired or the space changed. Open it again to review the latest version."
            410 -> "This sign-in code expired."
            429 -> "A limit was reached. Try again later."
            else -> if (retry == null) "Couldn’t reach Vapor. Your private apps work offline."
                else "Vapor didn’t confirm this change. Retry the same request or check the space first."
        })
        if (retry != null && (status == 0 || status >= 500)) button("Retry", Style.Primary, action = retry)
        button("Open spaces") { open() }
        button("Sign out") { signOut() }
    }

    fun open(): Unit = with(ui) {
        screen("Shared spaces", ::home)
        text("Opening spaces…")
        fetchIndex(null)
    }

    private fun signIn(): Unit = with(ui) {
        screen("Shared spaces", ::home)
        text("Sign in to invite people or join a space. Your private apps and items stay on this device.")
        button("Sign in", Style.Primary) {
            screen("Sign in", ::home)
            text("Getting a code…")
            run(api::start) { login ->
                screen("Sign in", ::home)
                text("Approve Vapor Apps for Android on vapor.town, then return here.")
                text(login.userCode, code = true)
                button("Open vapor.town", Style.Primary) {
                    try {
                        val url = Uri.parse("https://vapor.town/device?code=${login.userCode}")
                        startActivity(Intent(Intent.ACTION_VIEW, url).addCategory(Intent.CATEGORY_BROWSABLE))
                    } catch (_: ActivityNotFoundException) {
                        notifyUser("Enter this code at vapor.town/device.")
                    }
                }
                schedulePoll(login)
            }
        }
    }

    private fun schedulePoll(login: SignIn) {
        later(login.interval) {
            if (System.currentTimeMillis() >= login.expiresAt) problem(410)
            else run({ api.poll(login) }) { approved ->
                if (approved) open() else schedulePoll(login)
            }
        }
    }

    private fun signOut(): Unit = with(ui) {
        screen("Sign out?", ::open)
        text("Your private apps will stay on this device.")
        button("Sign out", Style.Delete) {
            screen("Signing out…", ::home)
            run(api::signOut) { revoked ->
                signIn()
                if (!revoked) text("Signed out here. Remove this device at vapor.town to finish revoking access.")
            }
        }
    }

    private fun fetchIndex(previous: String?) {
        run(api::index) { data ->
            val reader = data.getString("code")
            if (!spaceCode.matches(reader)) return@run problem(404)
            data.remove("nowMs")
            val content = data.toString()
            if (previous != content) index(reader, data)
            later { fetchIndex(content) }
        }
    }

    private fun index(reader: String, data: JSONObject): Unit = with(ui) {
        screen("Shared spaces", ::home)
        val pair = actionPair()
        button("New space", Style.Primary, pair) { create(reader) }
        button("My code", parent = pair) {
            screen("My code", ::open)
            text("Send this code to someone who wants to invite you. Come back to Shared spaces to accept.")
            text(reader, code = true)
            button("Share code") {
                val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, reader)
                startActivity(Intent.createChooser(send, "Share code"))
            }
        }
        val invitations = data.rows("invites")
        val spaces = data.rows("spaces")
        collection("spaces/$reader") { list ->
            if (invitations.isNotEmpty()) list.heading("invitations", "Invitations")
            invitations.forEach { invite ->
                list.entry("invite/" + invite.getString("id"), invite.getString("name")) { invitation(reader, invite) }
            }
            if (spaces.isNotEmpty()) list.heading("spaces", "Your spaces")
            spaces.forEach { space ->
                val id = space.getString("id")
                val name = space.getString("name") + if (space.getBoolean("archived")) " · Archived" else ""
                list.entry(id, name) { load(reader, id) }
            }
        }
        if (spaces.isEmpty()) text("Create a space or share your code to get an invitation.")
        button("Open post") {
            screen("Open post", ::open)
            val link = input("Post address")
            button("Open", Style.Primary) {
                val ids = itemAddress.matchEntire(link.text.toString().trim())?.groupValues
                if (ids == null) notifyUser("Paste a Vapor post address.")
                else load(reader, ids[1], ids[2])
            }
        }
        button("Refresh") { open() }
        button("Sign out") { signOut() }
    }

    // spec[impl shared-space.copy.empty]
    private fun create(reader: String, source: String = "", design: JSONObject? = null): Unit = with(ui) {
        screen("New space", ::open)
        val name = input("Space name", source)
        val author = input("Your name")
        text("You’ll start with an empty list. Members will see both names.")
        if (design != null) {
            val app = design.getJSONObject("view").getString("name")
            text("Keep the $app layout for yourself. Members, invitations, and posts stay in the other space.")
        }
        button("Create space", Style.Primary) {
            val title = name.text.toString().trim()
            val label = author.text.toString().trim()
            if (!title.validText(64) || !label.validText(32)) {
                notifyUser("Enter a space name up to 64 characters and your name up to 32.")
            } else {
                val fields = JSONObject().put("name", title).put("label", label)
                send(reader, "create", fields, design = design?.getString("id"))
            }
        }
    }

    private fun invitation(reader: String, invitation: JSONObject): Unit = with(ui) {
        screen(invitation.getString("name"), ::open)
        text("Members will see your name. Joining gives you access to posts in this space.")
        val author = input("Your name")
        val invite = JSONObject().put("spaceId", invitation.getString("spaceId")).put("inviteId", invitation.getString("id"))
        button("Join space", Style.Primary) {
            val label = author.text.toString().trim()
            if (label.validText(32)) send(reader, "accept", invite.put("label", label))
            else notifyUser("Enter a name up to 32 characters.")
        }
        button("Decline", Style.Delete) { send(reader, "decline", invite) }
    }

    private fun send(
        reader: String, action: String, fields: JSONObject, space: JSONObject? = null, design: String? = null
    ) {
        val body = spaceRequest(reader, action, fields, space)
        fun submit() {
            ui.screen("Saving…", ui::home)
            run({ api.submit(body) }, { status -> problem(status, ::submit) }) { id ->
                if (action in listOf("leave", "decline", "archive")) open() else load(reader, id, design = design)
            }
        }
        submit()
    }

    private fun load(reader: String, id: String, post: String? = null, design: String? = null) {
        ui.screen("Opening space…", ::open)
        fetch(reader, id, post, null, design)
    }

    // spec[impl shared-space.access]
    private fun fetch(reader: String, id: String, post: String?, previous: Room?, design: String? = null) {
        run({ api.detail(reader, id) }) { detail ->
            if (detail.getString("id") != id || !spaceId.matches(detail.getString("generation")) ||
                detail.rows("members").none { it.getString("id") == detail.getString("me") }) {
                return@run problem(404)
            }
            val room = Room(reader, detail)
            val content = room.content
            if (previous?.content == content) {
                // No redraw or scroll reset. Freshen the review time only for
                // screens that have not started composing or reviewing.
                previous.data.put("nowMs", detail.getLong("nowMs"))
                previous.watch(post)
            } else if (post == null) room.list(design)
            else room.read(post, previous)
        }
    }

    private inner class Room(val reader: String, val data: JSONObject) {
        val content = JSONObject(data.toString()).apply { remove("nowMs") }.toString()
        private val id = data.getString("id")
        private val name = data.getString("name")
        private val owner = data.getString("role") == "owner"
        private val archived = data.getBoolean("archived")
        private val me = data.getString("me")
        private val members = data.rows("members")
        private val nameCounts by lazy { members.groupingBy { it.getString("label") }.eachCount() }
        private val posts = data.rows("items")
        private val offers = data.rows("offers")
        private val key = "$reader/$id/" + data.getString("generation") + "/"

        fun watch(post: String? = null) = later { fetch(reader, id, post, this) }
        private fun refreshList() = load(reader, id)
        private fun change(action: String, fields: JSONObject = JSONObject()) = send(reader, action, fields, data)

        // spec[impl shared-space.private.choices]
        private fun favorite(post: JSONObject) = personal.getBoolean(key + post.getString("id"), false)
        private fun app() = ui.snapshot.rows("apps").find { it.getString("id") == personal.getString(key + "app", null) }

        // spec[impl shared-space.reader]
        fun list(design: String? = null): Unit = with(ui) {
            if (design != null) personal.edit().putString(key + "app", design).apply()
            screen(name, ::open)
            if (archived) text("Archived · Read only")
            else button("New post", Style.Primary) { compose(null) }
            val view = app()?.getJSONObject("view")
            val pair = actionPair()
            button(view?.getString("name") ?: "List", parent = pair) { layouts() }
            button("Members", parent = pair) { people() }
            if (offers.isNotEmpty()) entry("Shared apps · ${offers.size}") { designs() }
            val order = view?.getString("layout") ?: "list"
            val fields = view?.names("fields") ?: listOf("author")
            if (posts.isEmpty()) text("No posts yet.")
            val groups = posts.sortedByDescending(::favorite).groupBy {
                when (order) {
                    "tag", "date" -> it.getString(order).ifBlank { "No $order" }
                    "author" -> it.getString("authorLabel")
                    else -> ""
                }
            }
            collection(key + "posts") { list ->
                for ((group, rows) in groups.toSortedMap()) {
                    if (group.isNotEmpty()) list.heading("group/" + rows.first().getString("id"), group)
                    rows.forEach { item ->
                        val post = item.getString("id")
                        list.entry(post, {
                            val values = fields.filter { it != order }.map {
                                item.getString(if (it == "author") "authorLabel" else it)
                            }
                            val label = listOf((if (favorite(item)) "★ " else "") + item.getString("title")) + values
                            label.filter(String::isNotBlank).joinToString(if (order == "cards") "\n" else " · ")
                        }, card = order == "cards") { load(reader, id, post) }
                    }
                }
            }
            button("Refresh") { refreshList() }
            watch()
        }

        fun read(post: String, previous: Room? = null): Unit = with(ui) {
            val item = posts.find { it.getString("id") == post } ?: return problem(404)
            // Refresh the controls and their review data. Carry only the scroll
            // offset across an unrelated update in the same membership.
            val samePost = previous != null && previous.key == key && previous.me == me &&
                previous.name == name && previous.archived == archived &&
                previous.data.getString("role") == data.getString("role") &&
                previous.data.getLong("audience") == data.getLong("audience") &&
                previous.posts.find { it.getString("id") == post }?.toString() == item.toString()
            screen(item.getString("title"), ::refreshList, keepOffset = samePost)
            text(name + " · " + item.getString("authorLabel"))
            contribution(item, includeTitle = false)
            val saved = favorite(item)
            button(if (saved) "Remove favorite" else "Favorite") {
                personal.edit().putBoolean(key + post, !saved).apply()
                read(post, this@Room)
            }
            button("Post address") {
                screen("Post address", { load(reader, id, post) })
                text("Only members can open this post.")
                text("vapor://spaces/$id/items/$post", code = true)
            }
            val mine = item.getString("author") == me
            if (mine && !archived) button("Edit post") { compose(item) }
            if ((mine || owner) && !archived) button("Delete post", Style.Delete) {
                screen("Delete post?", { load(reader, id, post) })
                text("Members of $name will lose access to this post.")
                contribution(item)
                button("Delete", Style.Delete) { change("delete", revision(item)) }
            }
            watch(post)
        }

        private fun revision(item: JSONObject) =
            JSONObject().put("itemId", item.getString("id")).put("revision", item.getLong("revision"))

        private fun contribution(item: JSONObject, includeTitle: Boolean = true) {
            for (field in postFields) {
                val value = item.getString(field)
                if (value.isNotEmpty() && (includeTitle || field != "title")) {
                    ui.text(describe(field), bold = true)
                    ui.text(value, code = field == "url")
                }
            }
        }

        private fun displayName(member: JSONObject): String {
            val label = member.getString("label")
            val duplicate = nameCounts.getValue(label) > 1
            return if (duplicate) label + " · " + member.getString("id").take(8) else label
        }

        // spec[impl shared-space.post.preview]
        private fun audience() {
            ui.text(name, bold = true)
            val writer = displayName(members.first { it.getString("id") == me })
            ui.text("Posting as $writer. Current and future members can read this.")
            ui.text(members.joinToString(" · ", transform = ::displayName))
        }

        private fun compose(item: JSONObject?, draft: JSONObject? = item): Unit = with(ui) {
            screen(if (item == null) "New post" else "Edit post", ::refreshList)
            text(name)
            val fields = postFields.associateWith {
                val hint = if (it == "date") "Date (YYYY-MM-DD)" else describe(it)
                input(hint, draft?.optString(it).orEmpty(), it == "note")
            }
            if (item == null) {
                val apps = snapshot.rows("apps").filter { it.rows("items").isNotEmpty() }
                if (apps.isNotEmpty()) button("Use a private item") {
                    val draftValues = JSONObject()
                    fields.forEach { (key, field) -> draftValues.put(key, field.text.toString()) }
                    screen("Choose an app", { compose(null, draftValues) })
                    text("Choose a copy to review. Editing the post leaves the original item on this device.")
                    collection(key + "private-apps") { list ->
                        apps.forEach { local ->
                            val appId = local.getString("id")
                            val appName = local.getJSONObject("view").getString("name")
                            list.entry(appId, appName) {
                                screen(appName, { compose(null, draftValues) })
                                collection(key + "private-items/$appId") { items ->
                                    local.rows("items").forEach { row ->
                                        val values = row.getJSONObject("values")
                                        items.entry(row.getString("id"), values.getString("title")) { compose(null, values) }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            button("Review post", Style.Primary) {
                val values = JSONObject()
                fields.forEach { (key, field) -> values.put(key, field.text.toString().trim()) }
                val issue = values.postProblem()
                if (issue != null) return@button notifyUser(issue)
                screen("Review post", { compose(item, values) })
                audience()
                contribution(values)
                val params = (item?.let(::revision) ?: JSONObject()).put("fields", values)
                button(if (item == null) "Post" else "Save changes", Style.Primary) {
                    change(if (item == null) "add" else "edit", params)
                }
            }
        }

        // spec[impl app.install.binding]
        private fun layouts(): Unit = with(ui) {
            screen("Choose an app", ::refreshList)
            text("Only you see this choice. Your private items stay separate.")
            button("List") {
                personal.edit().remove(key + "app").apply()
                refreshList()
            }
            collection(key + "layouts") { list ->
                snapshot.rows("apps").forEach { local ->
                    list.entry(local.getString("id"), local.getJSONObject("view").getString("name")) {
                        personal.edit().putString(key + "app", local.getString("id")).apply()
                        refreshList()
                    }
                }
            }
            if (!archived && snapshot.rows("apps").isNotEmpty()) button("Share an app") { shareDesign() }
            if (offers.isNotEmpty()) button("Shared apps") { designs() }
        }

        private fun designDetails(review: JSONObject): Unit = with(ui) {
            val view = review.getJSONObject("definition")
            text(view.getString("name"), bold = true)
            text("Members can reuse and share the design. Your items stay on this device.")
            text(view.toString(2), code = true)
            text("Publisher", bold = true)
            text(review.getString("publisher"), code = true)
            text("SHA-256", bold = true)
            text(review.getString("digest"), code = true)
        }

        // spec[impl app.share.definition]
        private fun shareDesign(): Unit = with(ui) {
            screen("Share an app", ::layouts)
            collection(key + "share-design") { list ->
                snapshot.rows("apps").forEach { local ->
                    val appId = local.getString("id")
                    list.entry(appId, local.getJSONObject("view").getString("name")) {
                        update(command("preview_share", appId)) {
                            screen("Review app", ::shareDesign)
                            audience()
                            designDetails(snapshot.getJSONObject("review"))
                            button("Share app", Style.Primary) {
                                update(command("share", appId)) {
                                    change("offer", JSONObject().put("package", snapshot.getString("file")))
                                }
                            }
                        }
                    }
                }
            }
        }

        // Verify the exact offered file in Rust before displaying its definition.
        // Installation leaves the choice of app for this space untouched.
        private fun designs(): Unit = with(ui) {
            screen("Shared apps", ::refreshList)
            collection(key + "designs") { list ->
                offers.forEachIndexed { index, offer ->
                    list.entry("offer/$index", "App ${index + 1} · " + offer.getString("authorLabel")) {
                        val file = offer.getString("package")
                        update(command("preview_open").put("file", file)) {
                            val review = snapshot.getJSONObject("review")
                            screen("Review app", ::designs)
                            val install = when (review.getString("kind")) {
                                "add" -> "Add app"
                                "update" -> "Update app"
                                else -> return@update problem(404)
                            }
                            designDetails(review)
                            val conflicts = review.names("conflicts")
                            if (conflicts.isNotEmpty()) text("Keeping yours · " + conflicts.joinToString { describe(it) })
                            text("Choose this app separately to use it in $name.")
                            button(install, Style.Primary) {
                                update(command("open").put("file", file)) { layouts() }
                            }
                        }
                    }
                }
            }
        }

        private fun confirm(
            title: String, detail: String, label: String, action: String, fields: JSONObject = JSONObject()
        ): Unit = with(ui) {
            screen(title, ::refreshList)
            text(name, bold = true)
            text(detail)
            button(label, if (action in listOf("remove", "leave", "archive")) Style.Delete else Style.Primary) {
                change(action, fields)
            }
        }

        private fun invite(): Unit = with(ui) {
            screen("Invite someone", ::people)
            text("Ask for their code from Shared spaces.")
            val input = input("Their code")
            button("Review invitation", Style.Primary) {
                val recipient = input.text.toString().trim()
                if (!spaceCode.matches(recipient) || recipient == reader) {
                    notifyUser("Enter someone else’s code.")
                } else {
                    screen("Invite to $name?", ::invite)
                    text("They can read all posts and contribute after they accept. This invitation expires in seven days.")
                    text(recipient, code = true)
                    button("Invite", Style.Primary) { change("invite", JSONObject().put("recipient", recipient)) }
                }
            }
        }

        private fun people(): Unit = with(ui) {
            screen("Members", ::refreshList)
            text(name)
            if (!archived) button("Copy setup") { create(reader, name, app()) }
            val target = if (data.isNull("transferTo")) null else data.getString("transferTo")
            if (owner && !archived) button("Invite someone", Style.Primary) { invite() }
            collection(key + "members") { list ->
                members.forEach { member ->
                    val memberId = member.getString("id")
                    val label = displayName(member)
                    val summary = label + (if (memberId == me) " · You" else "") +
                        (if (member.getString("role") == "owner") " · Owner" else "") +
                        (if (memberId == target) " · Ownership offered" else "")
                    if (owner && memberId != me && !archived) {
                        list.entry(memberId, summary) {
                            screen(label, ::people)
                            text(name)
                            text(memberId, code = true)
                            val fields = JSONObject().put("memberId", memberId)
                            if (target == null) button("Offer ownership") {
                                confirm("Offer ownership?", "$label can manage members and archive the space once they accept.",
                                    "Offer ownership", "transfer", fields)
                            }
                            button("Remove member", Style.Delete) {
                                confirm("Remove member?", "$label will lose access to this space.", "Remove", "remove", fields)
                            }
                        }
                    } else list.heading(memberId, summary)
                }
                if (!archived && target != null && (target == me || owner)) {
                    if (target == me) list.action("accept", "Accept ownership") {
                        confirm("Accept ownership?", "You’ll manage members and invitations.", "Accept", "acceptTransfer")
                    }
                    list.action("cancel", if (owner) "Cancel transfer" else "Decline ownership") { change("cancelTransfer") }
                }
                if (owner && !archived) {
                    val invites = data.rows("invites")
                    if (invites.isNotEmpty()) list.heading("invites", "Invitations")
                    invites.forEach { invite ->
                        val hint = invite.getString("code")
                        list.action("invite/" + invite.getString("id"), "Revoke $hint") {
                            confirm("Revoke invitation?", "$hint won’t be able to join using this invitation.",
                                "Revoke", "revoke", JSONObject().put("inviteId", invite.getString("id")))
                        }
                    }
                }
            }
            if (owner && !archived) {
                button("Archive space", Style.Delete) {
                    confirm("Archive space?", "Members can read posts. Nobody can join or make changes. This is permanent.",
                        "Archive", "archive")
                }
            } else {
                button("Leave space", Style.Delete) {
                    if (archived && members.size == 1) {
                        confirm("Leave and delete this space?",
                            "You’re the last member. Leaving permanently deletes this space, its posts, and its shared app designs.",
                            "Leave and delete space", "leave")
                    } else {
                        confirm("Leave space?", "You’ll lose access. Your posts will stay in the space.", "Leave", "leave")
                    }
                }
            }
        }
    }
}
