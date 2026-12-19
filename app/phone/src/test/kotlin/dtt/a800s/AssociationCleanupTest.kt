package dtt.a800s

import dtt.a800s.connection.CdmAssociations
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
import dtt.a800s.ui.pair.PendingAssociationUi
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
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertNull
import kotlin.test.assertTrue

/**
 * A31: pairing reuses the CDM association it already holds for the camera, a failed or abandoned
 * attempt removes the one it made, and a pairing ends with exactly one association. The
 * simulated link behaves like CDM: a new id on every association, duplicates allowed.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class AssociationCleanupTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    private fun TestScope.pairing(rig: TestRig): PairingViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return PairingViewModel(rig.fake, rig.link, rig.store, rig.manager, "Test phone")
    }

    /** Answers every simulated CDM sheet with Allow; returns how many were shown. */
    private fun TestScope.allowing(ui: PendingAssociationUi): () -> Int {
        var asked = 0
        backgroundScope.launch {
            while (true) {
                if (ui.simulatedAsk != null) { ui.answer(true); asked++ }
                delay(10)
            }
        }
        return { asked }
    }

    private fun TestRig.ids() = link.associations().map { it.id }

    private suspend fun TestScope.pairByQr(rig: TestRig, vm: PairingViewModel) {
        vm.scan()
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!))
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(vm.step.value)
    }

    @Test
    fun deniedAttemptLeavesNoAssociation() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        allowing(vm.associationUi)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        assertEquals(listOf(1), rig.ids(), "made at the start of pairing")
        assertTrue(rig.fake.pressDeny())
        advanceTimeBy(1_100)
        assertIs<PairStep.Failed>(vm.step.value)
        assertEquals(emptyList(), rig.ids())
    }

    @Test
    fun timedOutAttemptLeavesNoAssociation() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        allowing(vm.associationUi)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(62_000)
        assertIs<PairStep.Failed>(vm.step.value)
        assertEquals(emptyList(), rig.ids())
    }

    @Test
    fun cancelledOrLeftAttemptLeavesNoAssociation() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        allowing(vm.associationUi)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        vm.cancel()
        runCurrent()
        assertEquals(emptyList(), rig.ids(), "Cancel while the camera waits for Approve")
    }

    @Test
    fun wrongPassphraseRetriesLeaveOneAssociation() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        val asked = allowing(vm.associationUi)
        vm.enterCodeInstead()
        repeat(3) {
            vm.submitCode(rig.fake.display.value.code!!, "not-the-passphrase")
            advanceTimeBy(200)
            assertIs<PairStep.EnterCode>(vm.step.value)
        }
        assertEquals(emptyList(), rig.ids(), "each failed join removed its association")
        vm.submitCode(rig.fake.display.value.code!!, rig.fake.passphrase)
        advanceTimeBy(200)
        rig.fake.pressApprove()
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(vm.step.value)
        assertEquals(4, asked())
        assertEquals(listOf(4), rig.ids())
        assertEquals(4, rig.store.load()!!.associationId)
    }

    @Test
    fun aNewQrCodeForTheSameCameraReusesTheAssociation() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        val asked = allowing(vm.associationUi)
        val old = rig.fake.display.value.qr!!
        // Someone typed a wrong code meanwhile: the camera shows a new QR code.
        rig.fake.bind(dtt.a800s.camera.LinkBinding(7))
        val code = rig.fake.display.value.code!!
        runCatching { rig.fake.pairFinish(rig.fake.pairStart("Other", dtt.a800s.camera.PairingPassword.Code(if (code == "000000") "111111" else "000000"))) }
        rig.fake.bind(null)
        advanceTimeBy(1_100)
        vm.scan()
        vm.onScanned(old)
        advanceTimeBy(200)
        assertIs<PairStep.Scan>(vm.step.value)
        advanceTimeBy(1_100)
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!))
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        assertEquals(1, asked(), "no second sheet")
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(vm.step.value)
        assertEquals(listOf(1), rig.ids())
    }

    @Test
    fun pairingAgainEndsWithOneAssociation() = runTest {
        val rig = TestRig(this)
        val first = pairing(rig)
        allowing(first.associationUi)
        pairByQr(rig, first)
        assertEquals(listOf(1), rig.ids())

        // Pair the same camera again by typed code: CDM makes a second association.
        rig.fake.openPairingWindow()
        val second = pairing(rig)
        allowing(second.associationUi)
        second.enterCodeInstead()
        second.submitCode(rig.fake.display.value.code!!, rig.fake.passphrase)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(second.step.value)
        assertEquals(listOf(1, 2), rig.ids())
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(second.step.value)
        assertEquals(listOf(2), rig.ids(), "the old pairing's association is stale")
        assertEquals(2, rig.store.load()!!.associationId)
    }

    @Test
    fun aFailedRepairKeepsThePairingsAssociation() = runTest {
        val rig = TestRig(this)
        val first = pairing(rig)
        allowing(first.associationUi)
        pairByQr(rig, first)

        rig.fake.openPairingWindow()
        val second = pairing(rig)
        allowing(second.associationUi)
        second.enterCodeInstead()
        second.submitCode(rig.fake.display.value.code!!, rig.fake.passphrase)
        advanceTimeBy(200)
        assertTrue(rig.fake.pressDeny())
        advanceTimeBy(1_100)
        assertIs<PairStep.Failed>(second.step.value)
        assertEquals(listOf(1), rig.ids())
        assertEquals(1, rig.store.load()!!.associationId)
    }

    @Test
    fun associationsLeftByOlderBuildsCollapseToOne() = runTest {
        // Like the owner's phone: several associations for this camera, one for another network.
        val rig = TestRig(this, associated = listOf("02:3c:7a:91:7f:2c", "02:00:00:00:00:09", "02:3c:7a:91:7f:2c", "02:3c:7a:91:7f:2c"))
        val vm = pairing(rig)
        val asked = allowing(vm.associationUi)
        pairByQr(rig, vm)
        assertEquals(0, asked(), "the newest held association is reused")
        assertEquals(listOf(4), rig.ids())
        assertEquals(4, assertNotNull(rig.store.load()).associationId)
    }

    @Test
    fun settingsCarStartLeavesOnlyTheNewAssociation() = runTest {
        val rig = TestRig(this, associated = listOf("02:00:00:00:00:09"))
        rig.pairDirectly()
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        val vm = SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link)
        runCurrent()
        allowing(vm.associationUi)
        vm.allowCarStart()
        advanceTimeBy(100)
        assertEquals(listOf(2), rig.ids())
        assertEquals(2, rig.store.load()!!.associationId)
    }

    @Test
    fun startupTidyKeepsThePairingsAssociationAndOtherCameras() = runTest {
        val cam = "02:3c:7a:91:7f:2c"
        // ids 1–5: the camera, another network, the camera three more times.
        val rig = TestRig(this, associated = listOf(cam, "02:00:00:00:00:09", cam, cam, cam))
        rig.pairDirectly() // stores association id 1
        val paired = rig.store.load()!!
        assertNull(CdmAssociations.tidy(rig.link, paired), "the stored id is held: nothing to correct")
        assertEquals(listOf(1, 2), rig.ids(), "the pairing's association and the other network stay")
        assertNull(CdmAssociations.tidy(rig.link, paired), "a second start changes nothing")
        assertEquals(listOf(1, 2), rig.ids())
    }

    @Test
    fun startupTidyCorrectsAStoredIdThatIsGone() = runTest {
        val cam = "02:3c:7a:91:7f:2c"
        val rig = TestRig(this, associated = listOf(cam, cam, cam))
        rig.pairDirectly()
        val paired = rig.store.load()!!.withAssociation(9) // removed in Android's settings
        val fixed = assertNotNull(CdmAssociations.tidy(rig.link, paired))
        assertEquals(3, fixed.associationId, "the newest stays and becomes the pairing's")
        assertEquals(listOf(3), rig.ids())
    }

    @Test
    fun startupTidyWithoutAssociationsDoesNothing() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        assertNull(CdmAssociations.tidy(rig.link, rig.store.load()!!))
        assertEquals(emptyList(), rig.ids())
    }

    @Test
    fun startupTidyRemovesTheCamerasMacLessDuplicate() = runTest {
        // The simulated CDM names every association after the camera's SSID; "" is no MAC.
        val rig = TestRig(this, associated = listOf("02:3c:7a:91:7f:2c", ""))
        rig.pairDirectly() // stores id 1, the BSSID entry
        assertNull(CdmAssociations.tidy(rig.link, rig.store.load()!!))
        assertEquals(listOf(1), rig.ids())
    }

    @Test
    fun startupTidyLeavesMacLessEntriesWithoutAnInUseEntry() = runTest {
        val rig = TestRig(this, associated = listOf("", ""))
        rig.pairDirectly() // its stored id 1 is a MAC-less entry: nothing provably in use
        assertNull(CdmAssociations.tidy(rig.link, rig.store.load()!!))
        assertEquals(listOf(1, 2), rig.ids())
    }
}
