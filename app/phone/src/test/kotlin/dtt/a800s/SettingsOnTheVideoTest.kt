package dtt.a800s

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
import kotlin.test.assertNotNull
import kotlin.test.assertNull

/** H2/H3: Settings shows "On the video" and says when a change applies at the next camera start. */
@OptIn(ExperimentalCoroutinesApi::class)
class SettingsOnTheVideoTest {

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
    fun theGroupMatchesTheCameraScreen() = runTest {
        val (_, vm) = connected()
        val video = vm.ui.value.groups.first { it.first == "On the video" }.second
        assertEquals(listOf("Logo", "Speed", "Place"), video.map { it.label })
        assertNull(vm.ui.value.groups.firstOrNull { it.first == "Watermark" }, "no second, stock-named group")
    }

    @Test
    fun logoSpeedAndPlaceSayNextStart() = runTest {
        val (rig, vm) = connected()
        for ((id, value) in listOf(FakeSettingIds.WATERMARK to "OFF", FakeSettingIds.SPEED_STAMP to "OFF", FakeSettingIds.GPS_STAMP to "ON")) {
            vm.messageShown()
            vm.set(id, value)
            advanceTimeBy(100)
            assertEquals("Applies at next camera start", vm.ui.value.message, id)
            assertEquals(value, rig.fake.settings().values[id])
        }
    }

    @Test
    fun aRestartSettingSaysNextStartAndALiveOneNothing() = runTest {
        val (_, vm) = connected()
        vm.set(FakeSettingIds.FRONT_VIDEO, "1920x1080P30")
        advanceTimeBy(100)
        assertEquals("Applies at next camera start", vm.ui.value.message)
        vm.messageShown()
        vm.set(FakeSettingIds.CLIP_LENGTH, "2")
        advanceTimeBy(100)
        assertNull(vm.ui.value.message)
    }
}
