// Copyright 2026 XTE Industries LLC
// SPDX-License-Identifier: FSL-1.1-MIT
package town.vapor.apps

import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.AtomicFile
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

private const val keyName = "town.vapor.apps.spaces"
private val deviceToken = Regex("vpt_[a-f0-9]{64}")

// spec[impl shared-space.access]
// Keep the bearer out of preferences, saved activity state, and backups. The
// non-exportable AES key belongs to this Android application installation.
internal class DeviceCredential(directory: File) {
    private val file = AtomicFile(File(directory, "spaces.bin"))

    private fun keys() = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }

    fun save(token: String) {
        require(deviceToken.matches(token))
        val spec = KeyGenParameterSpec.Builder(keyName, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
            .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
            .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
            .setKeySize(256)
            .build()
        val key = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            .apply { init(spec) }.generateKey()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        require(cipher.iv.size == 12)
        val encrypted = cipher.iv + cipher.doFinal(token.toByteArray())
        val out = file.startWrite()
        try {
            out.write(encrypted)
            file.finishWrite(out)
        } catch (error: Exception) {
            file.failWrite(out)
            throw error
        }
    }

    fun read(): String {
        if (!file.baseFile.exists()) throw SpaceFailure(401)
        try {
            val key = keys().getKey(keyName, null) as SecretKey
            val encrypted = file.readFully()
            require(encrypted.size == 12 + 68 + 16)
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, encrypted, 0, 12))
            val token = cipher.doFinal(encrypted, 12, encrypted.size - 12).toString(Charsets.UTF_8)
            require(deviceToken.matches(token))
            return token
        } catch (_: Exception) {
            throw SpaceFailure(401)
        }
    }

    fun clear() {
        file.delete()
        keys().deleteEntry(keyName)
    }
}
