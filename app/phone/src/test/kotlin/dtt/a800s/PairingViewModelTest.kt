package dtt.a800s

import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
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
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Pair → PairAllow → PairCode → PairDone against the simulated camera and link. */
@OptIn(ExperimentalCoroutinesApi::class)
class PairingViewModelTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun TestScope.setUp(rig: TestRig): PairingViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return PairingViewModel(rig.fake, rig.link, rig.store, rig.manager, "Test phone")
    }

    private fun wrong(code: String) = if (code == "000000") "111111" else "000000"

    @Test
    fun happyPathStoresThePairingAndConnects() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.start(AnswerUi(allow = true))
        runCurrent()
        val code = assertIs<PairStep.EnterCode>(vm.step.value)
        assertEquals(5, code.attemptsLeft)
        vm.submitCode(rig.fake.display.value.code!!)
        runCurrent()
        val done = assertIs<PairStep.Done>(vm.step.value)
        assertEquals("DTT-A800S-7F2C", done.cameraName)
        val saved = assertNotNull(rig.store.load())
        assertEquals(rig.fake.bssid, saved.bssid)
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value, "paired, not yet wanted")
        assertTrue(!rig.fake.display.value.pairingOpen, "the camera closes pairing after confirm")
    }

    @Test
    fun incompleteCodeIsRejectedLocally() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.start(AnswerUi(true))
        runCurrent()
        vm.submitCode("12 3")
        val s = assertIs<PairStep.EnterCode>(vm.step.value)
        assertNotNull(s.error)
        assertEquals(5, s.attemptsLeft, "no attempt used")
    }

    @Test
    fun wrongCodeCountsAnAttemptAndTheNewCodeWorks() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.start(AnswerUi(true))
        runCurrent()
        val first = rig.fake.display.value.code!!
        vm.submitCode(wrong(first))
        runCurrent()
        val s = assertIs<PairStep.EnterCode>(vm.step.value)
        assertEquals(4, s.attemptsLeft)
        assertNotNull(s.error)
        assertNotEquals(first, rig.fake.display.value.code)
        advanceTimeBy(1_100) // pair/start is limited to one per second
        vm.submitCode(rig.fake.display.value.code!!)
        runCurrent()
        assertIs<PairStep.Done>(vm.step.value)
    }

    @Test
    fun fiveWrongCodesClosePairing() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.start(AnswerUi(true))
        runCurrent()
        repeat(5) {
            vm.submitCode(wrong(rig.fake.display.value.code!!))
            runCurrent()
            advanceTimeBy(1_100)
        }
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertTrue("Too many" in f.title)
        assertNull(rig.store.load())
    }

    @Test
    fun bundleForAnotherNetworkIsRefused() = runTest {
        val rig = TestRig(this, bssid = { "02:00:00:00:00:01" })
        val vm = setUp(rig)
        vm.start(AnswerUi(true))
        runCurrent()
        vm.submitCode(rig.fake.display.value.code!!)
        runCurrent()
        assertIs<PairStep.Failed>(vm.step.value)
        assertNull(rig.store.load(), "nothing saved when the BSSID doesn't match the CDM association")
    }

    @Test
    fun declinedChooserReturnsToIntro() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.start(AnswerUi(allow = false))
        runCurrent()
        val s = assertIs<PairStep.Intro>(vm.step.value)
        assertNotNull(s.note)
    }

    @Test
    fun closedWindowSaysHowToOpenIt() = runTest {
        val rig = TestRig(this, pairingMode = false)
        val vm = setUp(rig)
        vm.start(AnswerUi(true))
        runCurrent()
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertTrue("Wi-Fi button" in f.message)
    }
}
