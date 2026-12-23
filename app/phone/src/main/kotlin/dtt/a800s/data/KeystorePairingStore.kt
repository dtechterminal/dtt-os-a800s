package dtt.a800s.data

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import dtt.a800s.diag.AppLog
import java.io.File
import java.security.KeyStore
import javax.crypto.AEADBadTagException
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec

/** Where [KeystorePairingStore] gets its key: Android Keystore ([AndroidPairingKeys]), or a fake in tests. */
internal interface PairingKeys {
    /** The key, null when there is none. Throws when that could not be found out. */
    fun find(): SecretKey?

    /** Makes the key, replacing any that has its name. */
    fun create(): SecretKey
}

/**
 * The pairing (API key, passphrase, device key) encrypted with an AES-256-GCM key that never
 * leaves Android Keystore (API §4.5). Platform APIs only. Backups are off for the whole app.
 *
 * The Keystore is another process and can fail for a moment, often just when the car starts this
 * app in the background. [load] then says "no pairing" for now only: it is asked again
 * ([dtt.a800s.connection.ConnectionManager.pairedNow]), never makes a key (a new one under the
 * same name would make the pairing unreadable for good), and never deletes the file. [save] comes
 * after the camera has already changed something (a new client, a new passphrase), so it waits a
 * moment and tries again itself.
 */
class KeystorePairingStore internal constructor(
    private val file: File,
    private val keys: PairingKeys,
    private val pause: (ms: Long) -> Unit = Thread::sleep,
) : PairingStore {
    constructor(context: Context) : this(File(context.noBackupFilesDir, "pairing.bin"), AndroidPairingKeys)

    @Volatile private var cached: PairedCamera? = null

    /** [cached] is the answer: read, or nothing is stored, or what is stored can never be read. */
    @Volatile private var loaded = false

    @Synchronized
    override fun load(): PairedCamera? {
        if (loaded) return cached
        cached = try {
            read()
        } catch (e: Exception) {
            val forGood = e is AEADBadTagException || e is KeyPermanentlyInvalidatedException
            AppLog.w(TAG, "pairing unreadable${if (forGood) "" else " for now"}; treating as unpaired (${e.javaClass.simpleName})")
            if (!forGood) return null
            null
        }
        loaded = true
        return cached
    }

    /** The stored pairing; null when there is none or it can never be read. Throws when it may work later. */
    private fun read(): PairedCamera? {
        if (!file.isFile) return null
        val all = file.readBytes()
        val key = keys.find()
        if (key == null || all.size <= IV_BYTES) {
            AppLog.w(TAG, "pairing unreadable; treating as unpaired (${if (key == null) "its key is gone" else "cut file"})")
            return null
        }
        val c = Cipher.getInstance(TRANSFORM)
        c.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(128, all, 0, IV_BYTES))
        return PairedCamera.decode(c.doFinal(all, IV_BYTES, all.size - IV_BYTES))
    }

    /** Throws when the Keystore still fails after [SAVE_TRIES] tries; what was stored stays. */
    @Synchronized
    override fun save(camera: PairedCamera) {
        val out = encrypted(camera.encode())
        val tmp = File(file.parentFile, "pairing.bin.tmp")
        tmp.writeBytes(out)
        check(tmp.renameTo(file)) { "could not store the pairing" }
        cached = camera
        loaded = true
    }

    private fun encrypted(plain: ByteArray): ByteArray {
        var tries = 0
        while (true) {
            try {
                val c = Cipher.getInstance(TRANSFORM)
                c.init(Cipher.ENCRYPT_MODE, keys.find() ?: keys.create())
                return c.iv + c.doFinal(plain)
            } catch (e: Exception) {
                if (++tries >= SAVE_TRIES) throw e
                AppLog.w(TAG, "the Keystore failed (${e.javaClass.simpleName}); trying to save the pairing again")
                pause(SAVE_PAUSE_MS)
            }
        }
    }

    @Synchronized
    override fun clear() {
        file.delete()
        cached = null
        loaded = true
    }

    private companion object {
        const val TRANSFORM = "AES/GCM/NoPadding"
        const val IV_BYTES = 12

        /** Half a second in all: some callers save on the main thread. */
        const val SAVE_TRIES = 3
        const val SAVE_PAUSE_MS = 250L
        const val TAG = "DttPairing"
    }
}

private object AndroidPairingKeys : PairingKeys {
    private const val ALIAS = "dtt_pairing_v1"

    /**
     * `getKey`, not `getEntry` or `containsAlias`: since Android 12 those catch an error of the
     * Keystore service and report it as "no such key". `getKey` returns null only when the key
     * does not exist and throws `UnrecoverableKeyException` for anything else.
     */
    override fun find(): SecretKey? =
        KeyStore.getInstance("AndroidKeyStore").apply { load(null) }.getKey(ALIAS, null) as SecretKey?

    override fun create(): SecretKey {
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
}
