package dtt.a800s

import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.haptics.HapticEvent
import dtt.a800s.ui.settings.SettingsViewModel
import dtt.a800s.ui.settings.UnpairStep
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Settings → Unpair: the camera is told first; forgetting on the phone only is a separate, explicit step. */
@OptIn(ExperimentalCoroutinesApi::class)
class UnpairTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun TestScope.settings(rig: TestRig): SettingsViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link)
    }

    @Test
    fun connectedUnpairRevokesOnTheCameraThenForgetsHere() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val kid = rig.store.load()!!.credentials.kid
        val vm = settings(rig)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        val felt = mutableListOf<HapticEvent>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { vm.outcomes.toList(felt) }
        vm.unpair()
        advanceTimeBy(100)
        assertEquals(listOf(HapticEvent.Success), felt)
        assertFalse(rig.fake.knowsClient(kid), "the camera revoked the key")
        assertNull(rig.store.load(), "the phone forgot the camera")
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
        assertEquals(UnpairStep.Idle, vm.ui.value.unpair)
    }

    @Test
    fun unreachableCameraKeepsThePairingAndOffersForgetHereOnly() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly() // paired, but nobody wants the link: not connected
        val kid = rig.store.load()!!.credentials.kid
        val vm = settings(rig)
        val felt = mutableListOf<HapticEvent>()
        backgroundScope.launch(UnconfinedTestDispatcher(testScheduler)) { vm.outcomes.toList(felt) }
        vm.unpair()
        runCurrent()
        assertEquals(listOf(HapticEvent.Error), felt)
        assertIs<UnpairStep.Failed>(vm.ui.value.unpair)
        assertNotNull(rig.store.load(), "the key stays when the camera was not told")
        assertTrue(rig.fake.knowsClient(kid))
        vm.forgetOnThisPhoneOnly()
        runCurrent()
        assertNull(rig.store.load())
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
        assertTrue(rig.fake.knowsClient(kid), "forgetting here only does not touch the camera")
    }

    @Test
    fun cameraRefusalIsShownAndCanBeDismissed() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val vm = settings(rig)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        rig.fake.openPairingWindow() // the camera answers signed calls with 503 pairing_mode
        vm.unpair()
        advanceTimeBy(100)
        val failed = assertIs<UnpairStep.Failed>(vm.ui.value.unpair)
        assertTrue("pairing another phone" in failed.reason, failed.reason)
        assertNotNull(rig.store.load())
        vm.dismissUnpair()
        assertEquals(UnpairStep.Idle, vm.ui.value.unpair)
        assertNotNull(rig.store.load())
    }
}
