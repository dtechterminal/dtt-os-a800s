package dtt.a800s

import dtt.a800s.camera.logic.PairingQr
import dtt.a800s.connection.ConnectionState
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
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
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotEquals
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Scan (or type the code) → PairAllow → Approve on the camera → PairDone, against the simulated camera and link. */
@OptIn(ExperimentalCoroutinesApi::class)
class PairingViewModelTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun TestScope.setUp(rig: TestRig, allow: Boolean = true): PairingViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = PairingViewModel(rig.fake, rig.link, rig.store, rig.manager, "Test phone")
        // The simulated CDM sheet: answer it as soon as it is up.
        backgroundScope.launchAnswering(vm, allow)
        return vm
    }

    private fun CoroutineScope.launchAnswering(vm: PairingViewModel, allow: Boolean) = launch {
        while (true) {
            if (vm.associationUi.simulatedAsk != null) vm.associationUi.answer(allow)
            delay(10)
        }
    }

    private fun wrong(code: String) = if (code == "000000") "111111" else "000000"

    @Test
    fun qrHappyPathWaitsForApproveThenStores() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.scan()
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!))
        advanceTimeBy(200)
        val asking = assertIs<PairStep.Approval>(vm.step.value)
        assertEquals(rig.fake.display.value.approval!!.checkCode, asking.checkCode, "the phone shows the camera's check code")
        assertNull(rig.store.load(), "nothing saved before the camera's button")
        advanceTimeBy(3_000)
        assertIs<PairStep.Approval>(vm.step.value, "still waiting")
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_100)
        val done = assertIs<PairStep.Done>(vm.step.value)
        assertEquals("DTT-A800S-7F2C", done.cameraName)
        val saved = assertNotNull(rig.store.load())
        assertEquals(rig.fake.bssid, saved.bssid)
        assertEquals(rig.fake.passphrase, saved.passphrase)
        assertIs<ConnectionState.Disconnected>(rig.manager.connection.value, "paired, not yet wanted")
        assertFalse(rig.fake.display.value.pairingOpen, "the camera closes pairing after confirm")
    }

    @Test
    fun deniedOnTheCameraSavesNothing() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        assertTrue(rig.fake.pressDeny())
        advanceTimeBy(1_100)
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertTrue("Deny" in f.message)
        assertNull(rig.store.load())
    }

    @Test
    fun nobodyPressingApproveTimesOut() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(62_000)
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertEquals("Nobody approved", f.title)
        assertNull(rig.store.load())
    }

    @Test
    fun otherQrCodesKeepTheScannerRunning() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.scan()
        assertFalse(vm.onScanned("https://example.com/"))
        assertNotNull(assertIs<PairStep.Scan>(vm.step.value).error)
        assertFalse(vm.onScanned("DTT1:not base45!"))
        assertNotNull(assertIs<PairStep.Scan>(vm.step.value).error)
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!), "the real code still works afterwards")
    }

    @Test
    fun qrForAnotherCameraIsNotFound() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        val real = PairingQr.parse(rig.fake.display.value.qr!!)
        val other = PairingQr(real.cameraId, real.secret, "02:00:00:00:00:09", real.security, real.ssid, real.passphrase).encode()
        vm.scan()
        assertTrue(vm.onScanned(other))
        advanceTimeBy(200)
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertEquals("Camera not found", f.title)
    }

    @Test
    fun staleQrAsksToScanTheNewOne() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        val old = rig.fake.display.value.qr!!
        // Someone typed a wrong code meanwhile: the camera shows a new QR code.
        rig.fake.bind(dtt.a800s.camera.LinkBinding(7))
        runCatching { rig.fake.pairFinish(rig.fake.pairStart("Other", dtt.a800s.camera.PairingPassword.Code(wrong(rig.fake.display.value.code!!)))) }
        rig.fake.bind(null)
        advanceTimeBy(1_100)
        vm.scan()
        vm.onScanned(old)
        advanceTimeBy(200)
        val s = assertIs<PairStep.Scan>(vm.step.value)
        assertTrue("new QR code" in s.error!!)
        advanceTimeBy(1_100)
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!))
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
    }

    @Test
    fun typedCodeAndPassphraseWork() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        val form = assertIs<PairStep.EnterCode>(vm.step.value)
        assertTrue(form.needsPassphrase)
        vm.submitCode(rig.fake.display.value.code!!, rig.fake.passphrase)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        rig.fake.pressApprove()
        advanceTimeBy(1_100)
        assertIs<PairStep.Done>(vm.step.value)
        assertNotNull(rig.store.load())
    }

    @Test
    fun wrongPassphraseUsesNoAttempt() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        vm.submitCode(rig.fake.display.value.code!!, "not-the-passphrase")
        advanceTimeBy(200)
        val s = assertIs<PairStep.EnterCode>(vm.step.value)
        assertTrue("passphrase" in s.error!!)
        assertTrue(s.needsPassphrase)
        assertEquals(5, rig.fake.display.value.attemptsLeft, "the camera never saw a code")
    }

    @Test
    fun incompleteInputIsRejectedLocally() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        vm.submitCode("12 3", rig.fake.passphrase)
        assertNotNull(assertIs<PairStep.EnterCode>(vm.step.value).error)
        vm.submitCode(rig.fake.display.value.code!!, "short")
        val s = assertIs<PairStep.EnterCode>(vm.step.value)
        assertNotNull(s.error)
        assertEquals(5, s.attemptsLeft, "no attempt used")
    }

    @Test
    fun wrongCodeCountsAnAttemptAndTheNewCodeWorks() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        val first = rig.fake.display.value.code!!
        vm.submitCode(wrong(first), rig.fake.passphrase)
        advanceTimeBy(200)
        val s = assertIs<PairStep.EnterCode>(vm.step.value)
        assertEquals(4, s.attemptsLeft)
        assertNotNull(s.error)
        assertFalse(s.needsPassphrase, "already on the camera's Wi-Fi")
        assertNotEquals(first, rig.fake.display.value.code)
        advanceTimeBy(1_100) // pair/start is limited to one per second
        vm.submitCode(rig.fake.display.value.code!!)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
    }

    @Test
    fun fiveWrongCodesClosePairing() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        repeat(5) {
            vm.submitCode(wrong(rig.fake.display.value.code!!), rig.fake.passphrase)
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
        vm.enterCodeInstead()
        vm.submitCode(rig.fake.display.value.code!!, rig.fake.passphrase)
        advanceTimeBy(200)
        assertIs<PairStep.Failed>(vm.step.value)
        assertNull(rig.store.load(), "nothing saved when the BSSID doesn't match the CDM association")
    }

    @Test
    fun declinedChooserReturnsToTheScanner() = runTest {
        val rig = TestRig(this)
        val vm = setUp(rig, allow = false)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        assertNotNull(assertIs<PairStep.Intro>(vm.step.value).note)
    }

    @Test
    fun closedWindowSaysHowToOpenIt() = runTest {
        val rig = TestRig(this, pairingMode = false)
        val vm = setUp(rig)
        vm.enterCodeInstead()
        vm.submitCode("123456", rig.fake.passphrase)
        advanceTimeBy(200)
        val f = assertIs<PairStep.Failed>(vm.step.value)
        assertTrue("Pair a phone" in f.message)
    }
}
