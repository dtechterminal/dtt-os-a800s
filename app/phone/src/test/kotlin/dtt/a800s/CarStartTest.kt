package dtt.a800s

import dtt.a800s.connection.TriggerFallback
import dtt.a800s.connection.TriggerFallback.Action
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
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
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

/**
 * UI-6: the car triggers need the CDM association to start the link from the background. Pairing
 * keeps it, Settings offers it when missing, unpairing removes it, and a refused start asks the
 * user to tap.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class CarStartTest {

    @AfterMethod
    fun tearDown() = Dispatchers.resetMain()

    @Test
    fun refusedStartAsksTheUserToTap() {
        assertEquals(Action.ASK, TriggerFallback.decide(started = false, linkUp = false, canNotify = true))
        assertEquals(Action.LOG_ONLY, TriggerFallback.decide(started = false, linkUp = false, canNotify = false))
        assertEquals(Action.NOTHING, TriggerFallback.decide(started = false, linkUp = true, canNotify = true), "the link is already held")
        assertEquals(Action.CLEAR, TriggerFallback.decide(started = true, linkUp = false, canNotify = true))
        assertEquals(Action.CLEAR, TriggerFallback.decide(started = true, linkUp = true, canNotify = false))
    }

    /** Answers the simulated CDM sheet: [answers] in order, then allow. Returns how many were asked. */
    private fun TestScope.answering(ui: dtt.a800s.ui.pair.PendingAssociationUi, vararg answers: Boolean): () -> Int {
        var asked = 0
        backgroundScope.launch {
            while (true) {
                if (ui.simulatedAsk != null) {
                    ui.answer(answers.getOrElse(asked) { true })
                    asked++
                }
                delay(10)
            }
        }
        return { asked }
    }

    private fun TestScope.pairing(rig: TestRig): PairingViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return PairingViewModel(rig.fake, rig.link, rig.store, rig.manager, "Test phone")
    }

    @Test
    fun pairingKeepsTheAssociationWithOneDialog() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        val asked = answering(vm.associationUi)
        vm.scan()
        assertTrue(vm.onScanned(rig.fake.display.value.qr!!))
        advanceTimeBy(200)
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_100)
        assertIs<PairStep.Done>(vm.step.value)
        assertTrue(rig.link.hasAssociation(rig.fake.bssid), "the association from the start of pairing stays")
        assertEquals(1, asked(), "no second dialog when the association is there")
    }

    @Test
    fun pairingAsksAgainWhenTheAssociationIsGone() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        val asked = answering(vm.associationUi)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        assertIs<PairStep.Approval>(vm.step.value)
        rig.link.dropAssociations() // e.g. removed in Android's settings meanwhile
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(vm.step.value)
        assertEquals(2, asked())
        assertTrue(rig.link.hasAssociation(rig.fake.bssid))
        assertNotNull(rig.store.load())
    }

    @Test
    fun declinedSecondAskStillPairs() = runTest {
        val rig = TestRig(this)
        val vm = pairing(rig)
        answering(vm.associationUi, true, false)
        vm.scan()
        vm.onScanned(rig.fake.display.value.qr!!)
        advanceTimeBy(200)
        rig.link.dropAssociations()
        assertTrue(rig.fake.pressApprove())
        advanceTimeBy(1_200)
        assertIs<PairStep.Done>(vm.step.value, "the camera approved: paired all the same")
        assertNotNull(rig.store.load())
        assertFalse(rig.link.hasAssociation(rig.fake.bssid), "Settings will offer it")
    }

    private fun TestScope.settings(rig: TestRig): SettingsViewModel {
        Dispatchers.setMain(StandardTestDispatcher(testScheduler))
        return SettingsViewModel(rig.fake, rig.manager, rig.prefs, rig.store, rig.link)
    }

    @Test
    fun settingsOffersTheMissingAssociationAndUnpairRemovesIt() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly() // paired without any association (an older install)
        val vm = settings(rig)
        runCurrent()
        assertTrue(vm.ui.value.carStartMissing)
        val asked = answering(vm.associationUi)
        vm.allowCarStart()
        advanceTimeBy(100)
        assertEquals(1, asked())
        assertFalse(vm.ui.value.carStartMissing)
        assertFalse(vm.ui.value.carStartAsking)
        assertTrue(rig.link.hasAssociation(rig.fake.bssid))
        assertEquals("Done. The car can now start the connection.", vm.ui.value.message)
        assertEquals(1, rig.store.load()!!.associationId, "kept for unpairing")

        vm.forgetOnThisPhoneOnly()
        runCurrent()
        assertFalse(rig.link.hasAssociation(rig.fake.bssid), "forgetting the camera removes the association")
        assertFalse(vm.ui.value.carStartMissing, "not paired: nothing to offer")
    }

    @Test
    fun settingsKeepsTheRowWhenDeclined() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val vm = settings(rig)
        runCurrent()
        answering(vm.associationUi, false)
        vm.allowCarStart()
        advanceTimeBy(100)
        assertTrue(vm.ui.value.carStartMissing)
        assertFalse(vm.ui.value.carStartAsking)
        assertEquals("Not allowed. Try again when you're ready.", vm.ui.value.message)
    }

    @Test
    fun associationRemovedElsewhereShowsTheRowOnResume() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        val vm = settings(rig)
        answering(vm.associationUi)
        vm.allowCarStart()
        advanceTimeBy(100)
        assertFalse(vm.ui.value.carStartMissing)
        rig.link.dropAssociations()
        vm.refreshCarStart()
        assertTrue(vm.ui.value.carStartMissing)
    }
}
