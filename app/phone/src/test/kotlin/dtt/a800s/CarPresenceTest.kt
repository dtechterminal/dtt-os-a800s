package dtt.a800s

import android.bluetooth.BluetoothClass
import android.companion.DevicePresenceEvent
import dtt.a800s.connection.Association
import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.CarAssociations
import dtt.a800s.connection.CarTriggerRules
import dtt.a800s.connection.CarTriggerRules.Presence
import dtt.a800s.connection.CdmAssociations
import dtt.a800s.connection.SimulatedCarPresence
import dtt.a800s.data.CarDevice
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * UI-6 "Choose your car's Bluetooth": which trigger starts the link, and that the car's CDM
 * association stays apart from the camera's.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class CarPresenceTest {
    private val car = CarDevice(associationId = 42, address = "00:1A:7D:DA:71:13", name = "My car")
    private val carAudio = BluetoothClass.Device.AUDIO_VIDEO_CAR_AUDIO
    private val handsFree = BluetoothClass.Device.AUDIO_VIDEO_HANDSFREE
    private val headphones = BluetoothClass.Device.AUDIO_VIDEO_HEADPHONES

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    @Test
    fun withoutAChosenCarAnyCarKitStartsTheLink() {
        assertTrue(CarTriggerRules.startsOnAcl(true, true, null, "aa:bb:cc:dd:ee:ff", carAudio))
        assertTrue(CarTriggerRules.startsOnAcl(true, true, null, "aa:bb:cc:dd:ee:ff", handsFree))
        assertFalse(CarTriggerRules.startsOnAcl(true, true, null, "aa:bb:cc:dd:ee:ff", headphones))
        assertFalse(CarTriggerRules.startsOnAcl(true, true, null, "aa:bb:cc:dd:ee:ff", null), "class unreadable")
        assertFalse(CarTriggerRules.startsOnAcl(false, true, null, "aa:bb:cc:dd:ee:ff", carAudio), "trigger off")
        assertFalse(CarTriggerRules.startsOnAcl(true, false, null, "aa:bb:cc:dd:ee:ff", carAudio), "not paired")
    }

    @Test
    fun withAChosenCarOnlyThatCarCounts() {
        assertTrue(CarTriggerRules.startsOnAcl(true, true, car, "00:1a:7d:da:71:13", null), "the car, any case, class not read")
        assertFalse(CarTriggerRules.startsOnAcl(true, true, car, "aa:bb:cc:dd:ee:ff", carAudio), "another car kit")
        assertFalse(CarTriggerRules.startsOnAcl(true, true, car, null, carAudio))

        assertTrue(CarTriggerRules.startsOnPresence(true, true, car, 42, Presence.CONNECTED))
        assertFalse(CarTriggerRules.startsOnPresence(true, true, car, 42, Presence.DISCONNECTED))
        assertFalse(CarTriggerRules.startsOnPresence(true, true, car, 42, Presence.OTHER))
        assertFalse(CarTriggerRules.startsOnPresence(true, true, car, 7, Presence.CONNECTED), "another association (the camera's)")
        assertFalse(CarTriggerRules.startsOnPresence(true, true, null, 42, Presence.CONNECTED), "no car chosen")
        assertFalse(CarTriggerRules.startsOnPresence(false, true, car, 42, Presence.CONNECTED), "trigger off")
        assertFalse(CarTriggerRules.startsOnPresence(true, false, car, 42, Presence.CONNECTED), "not paired")
    }

    @Test
    fun presenceEventsMap() {
        assertEquals(Presence.CONNECTED, CarTriggerRules.presence(DevicePresenceEvent.EVENT_BT_CONNECTED))
        assertEquals(Presence.DISCONNECTED, CarTriggerRules.presence(DevicePresenceEvent.EVENT_BT_DISCONNECTED))
        assertEquals(Presence.OTHER, CarTriggerRules.presence(DevicePresenceEvent.EVENT_BLE_APPEARED))
        assertEquals(Presence.OTHER, CarTriggerRules.presence(DevicePresenceEvent.EVENT_SELF_MANAGED_APPEARED))
    }

    @Test
    fun carTriggersAreNotTheUsersOwnTap() {
        assertTrue("car_presence" in CameraConnectionService.CAR_TRIGGERS)
        assertTrue("car_bluetooth" in CameraConnectionService.CAR_TRIGGERS)
        assertTrue("android_auto" in CameraConnectionService.CAR_TRIGGERS)
        for (t in listOf("tile", "widget", "notification", "settings")) assertFalse(t in CameraConnectionService.CAR_TRIGGERS, t)
    }

    @Test
    fun theCameraLinkNeverSeesOrRemovesTheCarAssociation() {
        val camera = Association(10, "DTT-A800S-7F2C", "02:11:22:33:44:55")
        val carA = Association(42, "My car", "00:1a:7d:da:71:13")
        val older = Association(9, "DTT-A800S-7F2C", "02:11:22:33:44:55")
        val all = listOf(older, camera, carA)
        val seen = CarAssociations.withoutCar(all, car)
        assertEquals(listOf(older, camera), seen)
        // A31's "one camera at a time": every other association is stale, but never the car's.
        assertEquals(listOf(older), CdmAssociations.stale(seen, 10, camera.bssid))
        // Without the filter the car's would have been removed: the reason it exists.
        assertTrue(carA in CdmAssociations.stale(all, 10, camera.bssid))
        // API 29–32 entries have no id: matched by address.
        assertEquals(listOf(Association(null, "", camera.bssid)), CarAssociations.withoutCar(listOf(Association(null, "", camera.bssid), Association(null, "", "00:1A:7D:DA:71:13")), car))
        assertEquals(all, CarAssociations.withoutCar(all, null))
    }

    private fun TestScope.settings(rig: TestRig, presence: SimulatedCarPresence): SettingsViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link, presence)
    }

    private fun TestScope.answering(ui: dtt.a800s.ui.pair.PendingAssociationUi, allow: Boolean) {
        backgroundScope.launch {
            while (true) {
                if (ui.simulatedAsk != null) ui.answer(allow)
                delay(10)
            }
        }
    }

    @Test
    fun choosingAndRemovingTheCarLeavesTheCameraAssociation() = runTest {
        val rig = TestRig(this, associated = emptyList())
        rig.pairDirectly()
        val presence = SimulatedCarPresence(rig.prefs, delayMs = 0)
        val vm = settings(rig, presence)
        runCurrent()
        assertTrue(vm.ui.value.carChoiceSupported)
        answering(vm.associationUi, true)
        vm.allowCarStart() // the camera's association, as Settings offers it
        advanceTimeBy(100)
        assertTrue(rig.link.hasAssociation(rig.fake.bssid))

        vm.chooseCar()
        advanceTimeBy(100)
        val chosen = assertNotNull(vm.ui.value.car)
        assertEquals("My car", chosen.name)
        assertEquals(chosen, rig.prefs.carDevice.value)
        assertEquals(chosen.associationId, presence.observing, "presence watched")
        assertEquals("Done. The connection starts when My car connects.", vm.ui.value.message)
        assertTrue(rig.link.hasAssociation(rig.fake.bssid), "the camera's association is untouched")

        vm.removeCar()
        runCurrent()
        assertNull(vm.ui.value.car)
        assertNull(rig.prefs.carDevice.value)
        assertNull(presence.observing)
        assertTrue(presence.held.isEmpty(), "the car's association removed")
        assertTrue(rig.link.hasAssociation(rig.fake.bssid), "the camera's still there")
    }

    @Test
    fun cancelledChooserKeepsTheFallback() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val presence = SimulatedCarPresence(rig.prefs, delayMs = 0)
        val vm = settings(rig, presence)
        answering(vm.associationUi, false)
        vm.chooseCar()
        advanceTimeBy(100)
        assertNull(vm.ui.value.car)
        assertFalse(vm.ui.value.carChoosing)
        assertEquals("No car chosen.", vm.ui.value.message)
    }

    @Test
    fun carRemovedInAndroidSettingsIsForgottenOnResume() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val presence = SimulatedCarPresence(rig.prefs, delayMs = 0)
        val vm = settings(rig, presence)
        answering(vm.associationUi, true)
        vm.chooseCar()
        advanceTimeBy(100)
        assertNotNull(vm.ui.value.car)
        presence.dropFromSettings()
        vm.refreshCarStart()
        runCurrent()
        assertNull(vm.ui.value.car, "back to any car kit")
    }

    @Test
    fun noCarChoiceBelowAndroid13() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link) // NoCarPresence
        runCurrent()
        assertFalse(vm.ui.value.carChoiceSupported)
        vm.chooseCar()
        runCurrent()
        assertNull(vm.ui.value.car)
    }
}
