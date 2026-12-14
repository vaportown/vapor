// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.content.Context
import java.io.ByteArrayOutputStream
import java.net.URL
import java.nio.ByteBuffer
import javax.net.ssl.HttpsURLConnection
import org.json.JSONObject

internal fun spacesApi(context: Context): SpacesApi =
    LiveSpaces(DeviceCredential(context.noBackupFilesDir))

private const val spaces = "/api/native/spaces"

private class LiveSpaces(private val credential: DeviceCredential) : SpacesApi {
    override fun start(): SignIn {
        val body = JSONObject().put("deviceName", "Vapor Apps for Android").put("kind", "android")
        val reply = request("/api/device/start", "POST", body.compact())
        val code = reply.getString("userCode")
        val secret = reply.getString("deviceCode")
        require(Regex("[A-Z0-9]{4}-[A-Z0-9]{4}").matches(code))
        require(Regex("[a-f0-9]{64}").matches(secret))
        return SignIn(secret, code, reply.getLong("expiresAtMs"), reply.getLong("intervalSecs").coerceIn(3, 60) * 1000)
    }

    override fun poll(signIn: SignIn): Boolean {
        val body = JSONObject().put("deviceCode", signIn.deviceCode)
        val reply = request("/api/device/poll", "POST", body.compact())
        if (reply.getString("status") == "pending") return false
        val device = reply.getJSONObject("device")
        require(reply.getString("status") == "approved" && device.getString("kind") == "android")
        require(device.has("hostId") && device.isNull("hostId"))
        credential.save(reply.getString("token"))
        return true
    }

    override fun signOut(): Boolean {
        val revoked = runCatching {
            request("/api/device/current", "DELETE", token = credential.read()).getBoolean("ok")
        }.getOrDefault(false)
        credential.clear()
        return revoked
    }

    override fun index() = request(spaces, "GET", token = credential.read())

    override fun detail(reader: String, space: String): JSONObject {
        require(spaceCode.matches(reader) && spaceId.matches(space))
        return request(spaces, "GET", token = credential.read(), reader = reader, space = space)
    }

    override fun submit(body: String): String {
        val receipt = request(spaces, "POST", body, credential.read())
        require(receipt.getBoolean("ok"))
        return receipt.getString("spaceId").also { require(spaceId.matches(it)) }
    }

    private fun request(
        path: String, method: String, body: String? = null, token: String? = null,
        reader: String? = null, space: String? = null
    ): JSONObject {
        val connection = URL("https://vapor.town$path").openConnection() as HttpsURLConnection
        try {
            connection.instanceFollowRedirects = false
            connection.useCaches = false
            connection.connectTimeout = 10_000
            connection.readTimeout = 15_000
            connection.requestMethod = method
            connection.setRequestProperty("Accept", "application/json")
            if (token != null) connection.setRequestProperty("Authorization", "Bearer $token")
            if (reader != null && space != null) {
                connection.setRequestProperty("X-Vapor-Space", space)
                connection.setRequestProperty("X-Vapor-Space-Reader", reader)
            }
            if (body != null) {
                val bytes = body.toByteArray()
                if (bytes.size > 32 * 1024) throw SpaceFailure(400)
                connection.doOutput = true
                connection.setFixedLengthStreamingMode(bytes.size)
                connection.setRequestProperty("Content-Type", "application/json")
                connection.outputStream.use { it.write(bytes) }
            }
            val status = connection.responseCode
            if (status == 401 && token != null) credential.clear()
            if (status != 200) throw SpaceFailure(status)
            val data = ByteArrayOutputStream()
            connection.inputStream.use { input ->
                val buffer = ByteArray(8192)
                while (true) {
                    val size = input.read(buffer)
                    if (size < 0) break
                    require(data.size() + size <= 2 * 1024 * 1024)
                    data.write(buffer, 0, size)
                }
            }
            val decoded = Charsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(data.toByteArray()))
            return JSONObject(decoded.toString())
        } finally {
            connection.disconnect()
        }
    }
}
