package dtt.a800s

import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.camera.SettingType
import dtt.a800s.camera.fake.FakeSettingIds
import dtt.a800s.connection.Want
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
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
}
