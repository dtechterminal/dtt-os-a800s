package dtt.a800s

import dtt.a800s.camera.ApplyMode
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.fake.FakeSettingIds
import dtt.a800s.connection.Want
import dtt.a800s.ui.settings.ActionQuestion
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import java.io.File
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * "Buttons while driving" (owner, 20 Dec 2026): the camera's `driving_keys` and `driving_view`
 * come in its schema (group "Camera screen", camweb forwards them to the camera's screen), so
 * Settings shows them with no code of its own for them.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class SettingsCameraScreenTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private suspend fun TestScope.connected(): Pair<TestRig, SettingsViewModel> {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        assertNotNull(vm.ui.value.doc, "settings read once connected")
        return rig to vm
    }

    @Test
    fun theGroupComesFromTheSchema() = runTest {
        val (_, vm) = connected()
        val group = vm.ui.value.groups.first { it.first == "Camera screen" }.second
        val keys = group.first { it.id == FakeSettingIds.DRIVING_KEYS }
        assertEquals("Buttons while driving", keys.label)
        assertEquals(SettingType.ENUM, keys.type)
        // Two short options: drawn as a segmented choice, Hidden · Shown.
        assertEquals(listOf("Hidden", "Shown"), keys.options.map { it.label })
        assertEquals("Screen while driving", group.first { it.id == FakeSettingIds.DRIVING_VIEW }.label)
        assertEquals("hidden", vm.ui.value.doc!!.values[FakeSettingIds.DRIVING_KEYS], "hidden by default")
        // After the camera's recording groups, before voice and speed cameras.
        val order = vm.ui.value.groups.map { it.first }
        assertTrue(order.indexOf("Camera screen") > order.indexOf("Recording"), order.toString())
        assertTrue(order.indexOf("Camera screen") < order.indexOf("Voice"), order.toString())
        assertNull(vm.ui.value.groups.firstOrNull { it.first == "Display" }, "no second screen group")
    }

    @Test
    fun showingTheButtonsAppliesLive() = runTest {
        val (rig, vm) = connected()
        vm.set(FakeSettingIds.DRIVING_KEYS, "shown")
        assertEquals("shown", vm.ui.value.doc!!.values[FakeSettingIds.DRIVING_KEYS], "shown at once")
        advanceTimeBy(100)
        assertEquals("shown", rig.fake.settings().values[FakeSettingIds.DRIVING_KEYS])
        assertNull(vm.ui.value.message, "live: no 'next camera start'")
        assertTrue(FakeSettingIds.DRIVING_KEYS !in vm.ui.value.pending)
        vm.set(FakeSettingIds.DRIVING_VIEW, "clock")
        advanceTimeBy(100)
        assertEquals("clock", rig.fake.settings().values[FakeSettingIds.DRIVING_VIEW])
    }

    @Test
    fun theCameraRefusesOtherValues() = runTest {
        val (rig, _) = connected()
        val e = assertFailsWith<CameraApiException> { rig.fake.updateSettings(mapOf(FakeSettingIds.DRIVING_KEYS to "sometimes")) }
        assertEquals(ErrorCodes.INVALID_VALUE, e.code)
        assertEquals("hidden", rig.fake.settings().values[FakeSettingIds.DRIVING_KEYS], "nothing applied")
    }

    /** B is saved while A is on its way; then A is refused: only A goes back. */
    @Test
    fun aRefusedChangeLeavesTheOthersAlone() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val slow = object : CameraRepository by rig.fake {
            override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
                if (FakeSettingIds.CLIP_LENGTH !in values) return rig.fake.updateSettings(values)
                delay(1_000)
                throw CameraApiException(ErrorCodes.INVALID_VALUE, "Not this one", 400)
            }
        }
        val vm = SettingsViewModel(slow, rig.manager, rig.prefs, rig.store, rig.link)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        val old = vm.ui.value.doc!!.values
        val other = listOf("1", "2", "3").first { it != old[FakeSettingIds.CLIP_LENGTH] }
        vm.set(FakeSettingIds.CLIP_LENGTH, other)
        vm.set(FakeSettingIds.DRIVING_KEYS, "shown")
        advanceTimeBy(500)
        // B's answer brought the camera's settings back; A's, still on its way, stays as the user set it.
        assertEquals(setOf(FakeSettingIds.CLIP_LENGTH), vm.ui.value.pending)
        assertEquals(other, vm.ui.value.doc!!.values[FakeSettingIds.CLIP_LENGTH])
        advanceTimeBy(1_000)
        assertEquals(old[FakeSettingIds.CLIP_LENGTH], vm.ui.value.doc!!.values[FakeSettingIds.CLIP_LENGTH])
        assertEquals("shown", vm.ui.value.doc!!.values[FakeSettingIds.DRIVING_KEYS], "saved on the camera, so still shown")
        assertTrue("Not this one" in vm.ui.value.message.orEmpty())
        assertTrue(vm.ui.value.pending.isEmpty())
    }

    /** A change that moves another setting on the camera (recorderd's picture preset) shows both. */
    @Test
    fun whatAChangeMovedOnTheCameraIsShown() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        var readable = true
        val camera = object : CameraRepository by rig.fake {
            override suspend fun settings() = if (readable) rig.fake.settings() else throw CameraApiException(ErrorCodes.NOT_CONNECTED, "gone")
            override suspend fun updateSettings(values: Map<String, String>): Map<String, ApplyMode> {
                rig.fake.updateSettings(mapOf(FakeSettingIds.DRIVING_VIEW to "clock"))
                return rig.fake.updateSettings(values)
            }
        }
        val vm = SettingsViewModel(camera, rig.manager, rig.prefs, rig.store, rig.link)
        rig.manager.want(Want.UI)
        advanceTimeBy(200)
        vm.set(FakeSettingIds.DRIVING_KEYS, "shown")
        advanceTimeBy(100)
        assertEquals("clock", vm.ui.value.doc!!.values[FakeSettingIds.DRIVING_VIEW])
        // The settings can't be read again: the change itself was saved, so no error shows.
        readable = false
        vm.set(FakeSettingIds.DRIVING_KEYS, "hidden")
        advanceTimeBy(100)
        assertNull(vm.ui.value.message)
        assertEquals("hidden", vm.ui.value.doc!!.values[FakeSettingIds.DRIVING_KEYS])
    }

    /** Every device action in Settings asks first; Format and Reset ask for the screen lock too (PLAN S9). */
    @Test
    fun deviceActionsAskFirst() {
        val restart = assertNotNull(ActionQuestion.of(CameraAction.REBOOT))
        assertEquals("Restart the camera?", restart.title)
        assertTrue("recording" in restart.text)
        assertNull(restart.gateReason)
        assertEquals("Format the card?" to "Format the camera's card", ActionQuestion.of(CameraAction.FORMAT_SD)?.let { it.title to it.gateReason })
        assertEquals("Reset the camera?" to "Reset the camera", ActionQuestion.of(CameraAction.FACTORY_RESET)?.let { it.title to it.gateReason })
        // In all of Settings' files: a page of its own must not send one past the dialog.
        val senders = assertNotNull(File("src/main/kotlin/dtt/a800s/ui/settings").listFiles()).associate { it.name to Regex("vm\\.action\\(").findAll(it.readText()).count() }
        assertEquals(mapOf("SettingsPageScreen.kt" to 2), senders.filterValues { it > 0 }, "only the dialog sends an action")
    }
}
