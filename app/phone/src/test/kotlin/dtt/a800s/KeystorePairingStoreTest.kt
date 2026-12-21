package dtt.a800s

import dtt.a800s.camera.ClientCredentials
import dtt.a800s.camera.HotspotSecurity
import dtt.a800s.data.KeystorePairingStore
import dtt.a800s.data.PairedCamera
import dtt.a800s.data.PairingKeys
import org.testng.annotations.AfterMethod
import org.testng.annotations.BeforeMethod
import org.testng.annotations.Test
import java.io.File
import java.nio.file.Files
import java.security.UnrecoverableKeyException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull

/** The stored pairing when Android Keystore fails: a passing error must not unpair the phone. */
class KeystorePairingStoreTest {
    /** A key in memory; [failures] is how many of the next lookups throw. */
    private class Keys : PairingKeys {
        var key: SecretKey? = null
        var failures = 0
        var finds = 0
        var created = 0

        override fun find(): SecretKey? {
            finds++
            if (failures > 0) {
                failures--
                throw UnrecoverableKeyException("the Keystore service did not answer")
            }
            return key
        }

        override fun create(): SecretKey {
            created++
            return KeyGenerator.getInstance("AES").apply { init(256) }.generateKey().also { key = it }
        }
    }

    private lateinit var dir: File
    private lateinit var file: File
    private var keys = Keys()
    private val pauses = mutableListOf<Long>()

    @BeforeMethod
    fun setUp() {
        dir = Files.createTempDirectory("pairing").toFile()
        file = File(dir, "pairing.bin")
        keys = Keys()
        pauses.clear()
    }

    @AfterMethod
    fun tearDown() {
        dir.deleteRecursively()
    }

    private val camera = PairedCamera(
        "cam-1", "Test camera", "DTT-TEST", "02:00:00:00:00:01", "not a real passphrase", HotspotSecurity.entries.first(), "192.0.2.1", 443,
        byteArrayOf(1, 2, 3), "dk-1", ClientCredentials("kid-1", byteArrayOf(4, 5, 6)), 7,
    )

    /** What the next process sees: the same file and key, nothing remembered. */
    private fun nextProcess() = KeystorePairingStore(file, keys, pause = { pauses += it })

    @Test
    fun aSavedPairingIsReadByTheNextProcess() {
        nextProcess().save(camera)
        assertEquals(camera.cameraId, assertNotNull(nextProcess().load()).cameraId)
        assertEquals(1, keys.created)
        // A second save keeps the key.
        nextProcess().save(camera)
        assertEquals(1, keys.created)
    }

    @Test
    fun aPassingKeystoreErrorIsTriedAgainInTheSameProcess() {
        nextProcess().save(camera)
        val store = nextProcess()
        keys.failures = 1
        assertNull(store.load())
        assertEquals(camera.cameraId, assertNotNull(store.load(), "the error is not kept").cameraId)
        val finds = keys.finds
        store.load()
        assertEquals(finds, keys.finds, "a good answer is kept")
    }

    @Test
    fun loadingNeverMakesAKeyOrTouchesTheFile() {
        nextProcess().save(camera)
        val stored = file.readBytes()
        keys.key = null
        val store = nextProcess()
        assertNull(store.load())
        assertNull(store.load())
        assertEquals(1, keys.created, "a new key would make the pairing unreadable for good")
        assertContentEquals(stored, file.readBytes())
    }

    @Test
    fun aPairingThatCanNeverBeReadIsAskedForOnce() {
        nextProcess().save(camera)
        file.writeBytes(file.readBytes().also { it[it.size - 1] = (it[it.size - 1] + 1).toByte() })
        val store = nextProcess()
        val finds = keys.finds
        assertNull(store.load())
        assertNull(store.load())
        assertEquals(finds + 1, keys.finds)
        assertEquals(true, file.isFile, "the file stays")
    }

    @Test
    fun aPassingKeystoreErrorDoesNotLoseWhatIsSaved() {
        // Forget all: the camera has its new passphrase already, only this phone can still learn it.
        nextProcess().save(camera)
        keys.failures = 2
        nextProcess().save(camera.withPassphrase("not a real one either"))
        assertEquals(1, keys.created, "the same key")
        assertEquals("not a real one either", assertNotNull(nextProcess().load()).passphrase)
        assertEquals(500, pauses.sum(), "it may be the main thread that waits")
    }

    @Test
    fun savingDoesNotReplaceAKeyThatCouldNotBeLookedUp() {
        nextProcess().save(camera)
        keys.failures = 3
        assertFailsWith<UnrecoverableKeyException> { nextProcess().save(camera) }
        assertEquals(1, keys.created)
        assertEquals(camera.cameraId, assertNotNull(nextProcess().load(), "the old pairing still opens").cameraId)
    }

    @Test
    fun nothingStoredIsNotPairedAndNeedsNoKey() {
        assertNull(nextProcess().load())
        assertEquals(0, keys.finds)
    }
}
