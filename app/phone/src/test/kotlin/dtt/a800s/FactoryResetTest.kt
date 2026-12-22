package dtt.a800s

import dtt.a800s.camera.ActionResult
import dtt.a800s.camera.CameraAction
import dtt.a800s.camera.CameraApiException
import dtt.a800s.camera.CameraRepository
import dtt.a800s.camera.ErrorCodes
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.Want
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
import dtt.a800s.ui.settings.ActionQuestion
import dtt.a800s.ui.settings.ResetStep
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.testng.annotations.AfterMethod
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Settings → Reset camera: the camera forgets every phone, so this one ends on the pairing screen. */
@OptIn(ExperimentalCoroutinesApi::class)
class FactoryResetTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private val note = MutableStateFlow<String?>(null)

    private suspend fun TestScope.connected(repo: (TestRig) -> CameraRepository = { it.fake }): Pair<TestRig, SettingsViewModel> {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        note.value = null
        val rig = TestRig(this)
        rig.pairDirectly()
        val vm = SettingsViewModel(repo(rig), rig.manager, rig.prefs, rig.store, rig.link, pairNote = note)
        rig.manager.want(Want.UI)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
        return rig to vm
    }

    private fun TestScope.endsAtPairing(rig: TestRig, vm: SettingsViewModel) {
        assertNull(rig.store.load(), "the pairing is void, so the phone forgets it")
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value)
        advanceTimeBy(60_000)
        assertEquals(ConnectionState.NotPaired, rig.manager.connection.value, "no reconnecting")
        assertEquals(ResetStep.Idle, vm.ui.value.reset)
    }

    @Test
    fun aResetEndsAtPairingAndSaysThatThePasswordChanged() = runTest {
        val (rig, vm) = connected()
        val before = rig.fake.passphrase
        vm.action(CameraAction.FACTORY_RESET)
        advanceTimeBy(100)
        assertNotEquals(before, rig.fake.passphrase)
        endsAtPairing(rig, vm)
        assertTrue("Wi-Fi password changed." in note.value!! && "Phone, then Pair" in note.value!!, note.value)
        // The pairing screen starts with it.
        val pair = PairingViewModel(rig.fake, rig.link, rig.store, rig.manager, "Phone", startNote = note.value)
        assertEquals(note.value, assertIs<PairStep.Intro>(pair.step.value).reset)
    }

    @Test
    fun aPasswordThatDidNotChangeIsSaid() = runTest {
        val (rig, vm) = connected()
        rig.fake.resetRotates = false
        vm.action(CameraAction.FACTORY_RESET)
        advanceTimeBy(100)
        endsAtPairing(rig, vm)
        assertTrue("password did not change" in note.value!! && "Forget all" in note.value!!, note.value)
        assertFalse("password changed." in note.value!!, note.value)
        assertTrue("home Wi-Fi may still be saved" in note.value!!, note.value)
    }

    /** The answer is lost, but the camera closes the connection: it no longer knows this phone. */
    @Test
    fun aLostAnswerWithTheKeyRevokedIsAReset() = runTest {
        val (rig, vm) = connected { rig ->
            object : CameraRepository by rig.fake {
                override suspend fun action(action: CameraAction): ActionResult {
                    rig.fake.action(action)
                    throw CameraApiException(ErrorCodes.NOT_CONNECTED, "The camera did not answer in time")
                }
            }
        }
        vm.action(CameraAction.FACTORY_RESET)
        advanceTimeBy(200)
        endsAtPairing(rig, vm)
        assertTrue("didn't say whether" in note.value!!, note.value)
    }

    /** No answer and no sign: the user chooses, and the pairing stays until then. */
    @Test
    fun anUnconfirmedResetOffersPairing() = runTest {
        val (rig, vm) = connected { rig ->
            object : CameraRepository by rig.fake {
                override suspend fun action(action: CameraAction): ActionResult =
                    throw CameraApiException(ErrorCodes.NOT_CONNECTED, "The camera did not answer in time")
            }
        }
        vm.action(CameraAction.FACTORY_RESET)
        advanceTimeBy(100)
        assertEquals(ResetStep.Working, vm.ui.value.reset)
        advanceTimeBy(SettingsViewModel.REVOKED_WAIT_MS)
        assertEquals(ResetStep.Unconfirmed, vm.ui.value.reset)
        assertNotNull(rig.store.load())
        vm.pairAfterReset()
        endsAtPairing(rig, vm)
    }

    @Test
    fun aRefusedResetKeepsThePairing() = runTest {
        val (rig, vm) = connected()
        rig.fake.openPairingWindow() // the camera answers signed calls with 503 pairing_mode
        vm.action(CameraAction.FACTORY_RESET)
        advanceTimeBy(100)
        assertEquals(ResetStep.Idle, vm.ui.value.reset)
        assertTrue("wasn't reset" in vm.ui.value.message!! && "pairing a phone" in vm.ui.value.message!!, vm.ui.value.message)
        assertNotNull(rig.store.load())
        assertNull(note.value)
    }

    @Test
    fun theQuestionSaysThatThePasswordChangesAndPhonesPairAgain() {
        val q = assertNotNull(ActionQuestion.of(CameraAction.FACTORY_RESET))
        assertTrue("Wi-Fi password changes" in q.text && "pair again" in q.text, q.text)
    }
}
