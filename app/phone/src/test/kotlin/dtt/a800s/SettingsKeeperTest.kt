package dtt.a800s

import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.SettingsDoc
import dtt.a800s.camera.logic.StartPictureFile
import dtt.a800s.connection.Want
import dtt.a800s.data.SettingsKeeper
import java.io.File
import java.nio.file.Files
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertContentEquals
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The camera's settings kept on the phone, and brought back only when the owner says so. */
@OptIn(ExperimentalCoroutinesApi::class)
class SettingsKeeperTest {
    private lateinit var dir: File
    private lateinit var shown: MutableStateFlow<SettingsDoc?>
    private val picture = StartPictureFile.encode(IntArray(StartPictureFile.WIDTH * StartPictureFile.HEIGHT) { it })

    private suspend fun TestScope.connected(): Pair<TestRig, SettingsKeeper> {
        dir = Files.createTempDirectory("keeper").toFile()
        shown = MutableStateFlow(null)
        val rig = TestRig(this)
        rig.pairDirectly()
        val keeper = SettingsKeeper(rig.fake, rig.manager, shown, dir, backgroundScope, rig.clock, StandardTestDispatcher(testScheduler))
        keeper.start()
        rig.manager.want(Want.UI)
        advanceTimeBy(5_000)
        return rig to keeper
    }

    /** What Settings does: the camera first, then its pages. */
    private suspend fun TestScope.set(rig: TestRig, vararg v: Pair<String, String>) {
        rig.fake.updateSettings(mapOf(*v))
        shown.value = rig.fake.settings()
        advanceTimeBy(5_000)
    }

    private suspend fun TestScope.resetAndPair(rig: TestRig) {
        rig.fake.action(CameraAction.FACTORY_RESET)
        rig.store.clear()
        rig.manager.reloadPairing()
        advanceTimeBy(1_000)
        rig.fake.openPairingWindow()
        rig.pairDirectly()
        advanceTimeBy(20_000)
    }

    @Test
    fun aFactoryResetIsOfferedBackAndOnlyThen() = runTest {
        val (rig, keeper) = connected()
        assertNull(keeper.offer.value)
        set(rig, "ClipLength" to "3", "card_event_percent" to "20", "card_parking_percent" to "10", "card_parking_full" to "keep")
        rig.fake.setStartPicture(picture)
        keeper.pictureChanged(picture)
        assertNull(keeper.offer.value, "the owner's own changes are only kept")

        resetAndPair(rig)
        assertEquals("1", rig.fake.settings().values["ClipLength"], "nothing comes back by itself")
        val offer = assertNotNull(keeper.offer.value)
        assertEquals(4 to true, offer.settings to offer.picture)

        val back = keeper.restore()
        assertEquals(SettingsKeeper.Restored(4, true, emptyList()), back)
        val now = rig.fake.settings().values
        assertEquals(listOf("3", "20", "keep"), listOf("ClipLength", "card_event_percent", "card_parking_full").map(now::get))
        assertEquals(StartPictureFile.id(picture), rig.fake.startPicture().id)
        assertNull(keeper.offer.value)
        assertContentEquals(picture, keeper.picture(StartPictureFile.id(picture)))
        rig.manager.release(Want.UI)
    }

    @Test
    fun startingFreshForgetsTheOldOnes() = runTest {
        val (rig, keeper) = connected()
        set(rig, "ClipLength" to "2")
        resetAndPair(rig)
        assertNotNull(keeper.offer.value)
        // The camera's settings change while the offer waits: the old copy stays until it is answered.
        set(rig, "ClipLength" to "3")
        assertNotNull(keeper.offer.value)
        keeper.startFresh()
        assertNull(keeper.offer.value)
        advanceTimeBy(5_000)
        keeper.look()
        assertNull(keeper.offer.value)
        assertEquals("3", rig.fake.settings().values["ClipLength"])
        rig.manager.release(Want.UI)
    }

    @Test
    fun theCopyHoldsNoSecret() = runTest {
        val (rig, _) = connected()
        val text = File(dir, "settings.json").readText()
        assertTrue("ClipLength" in text)
        val p = assertNotNull(rig.store.load())
        for (secret in listOf(p.passphrase, p.ssid, p.bssid, p.credentials.kid)) assertFalse(secret in text)
        rig.manager.release(Want.UI)
    }
}
