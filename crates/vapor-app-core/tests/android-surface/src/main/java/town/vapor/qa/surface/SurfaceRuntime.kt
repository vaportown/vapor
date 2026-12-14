// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.qa.surface

import android.app.Activity
import android.app.Instrumentation
import android.database.sqlite.SQLiteDatabase
import android.os.Bundle
import android.os.Process
import java.io.File
import java.util.UUID
import org.json.JSONObject
import uniffi.vapor_app_core.SurfaceCore
import uniffi.vapor_app_core.SurfaceException
import uniffi.vapor_app_core.SurfaceReplica

class SurfaceRuntime : Instrumentation() {
    override fun onCreate(arguments: Bundle?) {
        super.onCreate(arguments)
        start()
    }

    override fun onStart() {
        try {
            check(Process.myUid() == targetContext.applicationInfo.uid)
            verifySession()
            verifyReplica()
            verifyApps()
            finish(Activity.RESULT_OK, Bundle().apply {
                putString("vapor_checks", "session,typed-error,unpaired-forum,sqlite-reopen,apps,spaces")
            })
        } catch (failure: Throwable) {
            finish(Activity.RESULT_CANCELED, Bundle().apply {
                putString("vapor_failure", failure.stackTraceToString())
            })
        }
    }

    private fun verifySession() {
        val record = """[{"id":"fixture-id","title":"Synthetic session","prompt":"Count the cards",
            "provider":"codex","cwd":"/fixture","project":"fixture","rex_session":"fixture-pane",
            "state":"working","headline":"Reading","created_at_secs":1,"updated_at_secs":2}]"""
        SurfaceCore.open("android-fixture", null).use { core ->
            core.updateTasks(record)
            core.select("fixture-id")
            val projection = JSONObject(core.sessions(360f))
            check(projection.getString("viewport") == "compact")
            check(projection.getInt("total_matching") == 1)
            check(projection.getString("selected_task_id") == "fixture-id")
            val rows = projection.getJSONArray("sections").getJSONObject(0).getJSONArray("rows")
            check(rows.getJSONObject(0).getJSONObject("task").getString("prompt") == "Count the cards")
            try {
                core.updateTasks("invalid fixture")
                error("Expected typed invalid-input failure")
            } catch (invalid: SurfaceException.Invalid) {
                check(invalid.detail.isNotBlank())
            }
        }
    }

    private fun verifyReplica() {
        val directory = File(targetContext.filesDir, UUID.randomUUID().toString())
        check(directory.mkdir())
        try {
            val db = File(directory, "replica.sqlite")
            SurfaceReplica.open("android-fixture", db.absolutePath).use { replica ->
                check(replica.status().pending == 0uL)
                replica.suspendAccess()
                try {
                    replica.forum("fixture")
                    error("Expected the unpaired Forum guard")
                } catch (invalid: SurfaceException.Invalid) {
                    check(invalid.detail == "Connect once to open the paired workspace.")
                }
            }
            val header = ByteArray(16)
            db.inputStream().use { java.io.DataInputStream(it).readFully(header) }
            check(header.contentEquals("SQLite format 3\u0000".toByteArray()))
            SurfaceReplica.open("android-fixture", db.absolutePath).use { replica ->
                check(replica.status().lastSyncSecs == 0uL)
                replica.suspendAccess()
            }
            // Each public suspension increments the stored generation. A recreated file reports one.
            SQLiteDatabase.openDatabase(db.absolutePath, null, SQLiteDatabase.OPEN_READONLY).use { reader ->
                reader.rawQuery("SELECT value FROM _vapor_meta WHERE key = ?", arrayOf("paired_generation")).use {
                    check(it.moveToFirst() && it.getLong(0) == 2L && !it.moveToNext())
                }
            }
        } finally {
            check(directory.deleteRecursively())
        }
    }
}
