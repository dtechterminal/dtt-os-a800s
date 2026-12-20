package dtt.a800s.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import dtt.a800s.diag.AppLog
import java.io.File
import java.security.KeyStore
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/**
 * The pairing (API key, passphrase, device key) encrypted with an AES-256-GCM key that never
 * leaves Android Keystore (API §4.5). Platform APIs only. Backups are off for the whole app.
 */
class KeystorePairingStore(context: Context) : PairingStore {
    private val file = File(context.noBackupFilesDir, "pairing.bin")

    @Volatile private var cached: PairedCamera? = null
    @Volatile private var loaded = false

    private fun key(): SecretKey {
        val ks = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
        (ks.getEntry(ALIAS, null) as? KeyStore.SecretKeyEntry)?.let { return it.secretKey }
        val gen = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        gen.init(
            KeyGenParameterSpec.Builder(ALIAS, KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setKeySize(256)
                .build(),
        )
        return gen.generateKey()
    }

    @Synchronized
    override fun load(): PairedCamera? {
        if (loaded) return cached
        cached = runCatching {
            if (!file.isFile) return@runCatching null
            val all = file.readBytes()
            val c = Cipher.getInstance(TRANSFORM)
            c.init(Cipher.DECRYPT_MODE, key(), GCMParameterSpec(128, all.copyOfRange(0, 12)))
            PairedCamera.decode(c.doFinal(all, 12, all.size - 12))
        }.onFailure { AppLog.w(TAG, "pairing unreadable; treating as unpaired (${it.javaClass.simpleName})") }.getOrNull()
        loaded = true
        return cached
    }

    @Synchronized
    override fun save(camera: PairedCamera) {
        val c = Cipher.getInstance(TRANSFORM)
        c.init(Cipher.ENCRYPT_MODE, key())
        val out = c.iv + c.doFinal(camera.encode())
        val tmp = File(file.parentFile, "pairing.bin.tmp")
        tmp.writeBytes(out)
        check(tmp.renameTo(file)) { "could not store the pairing" }
        cached = camera
        loaded = true
    }

    @Synchronized
    override fun clear() {
        file.delete()
        cached = null
        loaded = true
    }

    private companion object {
        const val ALIAS = "dtt_pairing_v1"
        const val TRANSFORM = "AES/GCM/NoPadding"
        const val TAG = "DttPairing"
    }
}
