package dtt.a800s

import dtt.a800s.connection.CameraConnectionService
import dtt.a800s.connection.CarNearby
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.DRIVE_OVER_MS
import dtt.a800s.connection.TriggerFallback
import dtt.a800s.connection.TriggerFallback.Action
import dtt.a800s.connection.awaitDriveOver
import dtt.a800s.ui.pair.PairStep
import dtt.a800s.ui.pair.PairingViewModel
import dtt.a800s.ui.settings.SettingsViewModel
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.flowOf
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

    private val connected = ConnectionState.Connected(1, T0)
    private val away = ConnectionState.Disconnected(null)
    private val minute = 60_000L

    /** Runs [awaitDriveOver] beside the test; the result says when it returned (virtual ms), or -1. */
    private fun TestScope.driveOver(byUser: Flow<Boolean>, left: Flow<Boolean>, c: Flow<ConnectionState>, lastStart: Flow<Int> = flowOf(1)): () -> Long {
        var at = -1L
        backgroundScope.launch {
            awaitDriveOver(byUser, left, c, lastStart)
            at = testScheduler.currentTime
        }
        runCurrent()
        return { at }
    }

    @Test
    fun aServiceTheCarStartedEndsAfterTheDrive() = runTest {
        val car = CarNearby()
        car.projection(true)
        val c = MutableStateFlow<ConnectionState>(connected)
        val over = driveOver(flowOf(false), car.left, c)
        // Parked at home: the car is off, the camera stays in reach for an hour, then it is gone.
        car.projection(false)
        advanceTimeBy(60 * minute)
        assertEquals(-1, over(), "the phone still has the camera")
        c.value = away
        // The retries in between are not a connection.
        repeat(5) {
            advanceTimeBy(45_000)
            c.value = ConnectionState.Connecting(it + 1)
            runCurrent()
            c.value = away
        }
        assertEquals(-1, over())
        advanceTimeBy(DRIVE_OVER_MS)
        assertEquals(60 * minute + DRIVE_OVER_MS, over())
    }

    @Test
    fun aShortStopOrACameraThatComesBackKeepsTheService() = runTest {
        val car = CarNearby()
        car.projection(true)
        val c = MutableStateFlow<ConnectionState>(away)
        val over = driveOver(flowOf(false), car.left, c)
        car.projection(false)
        advanceTimeBy(DRIVE_OVER_MS - 1_000)
        car.projection(true)
        advanceTimeBy(30 * minute)
        car.projection(false)
        advanceTimeBy(DRIVE_OVER_MS - 1_000)
        c.value = connected
        advanceTimeBy(minute)
        c.value = away
        advanceTimeBy(DRIVE_OVER_MS - 1_000)
        assertEquals(-1, over())
        advanceTimeBy(2_000)
        assertTrue(over() > 0)
    }

    @Test
    fun theCarsBluetoothComingBackAfterTheDriveOnlyBeginsTheWaitAgain() = runTest {
        // No car chosen. Android Auto ended, then the head unit's Bluetooth reconnects for a
        // moment (car_bluetooth): nothing will ever say that this one is over.
        val car = CarNearby()
        car.projection(true)
        val starts = MutableStateFlow(1)
        val over = driveOver(flowOf(false), car.left, flowOf(away), starts)
        car.projection(false)
        advanceTimeBy(3 * minute)
        starts.value = 2
        advanceTimeBy(DRIVE_OVER_MS - 1_000)
        assertEquals(-1, over(), "a new drive gets its time to reach the camera")
        advanceTimeBy(60 * minute)
        assertEquals(3 * minute + DRIVE_OVER_MS, over())
    }

    @Test
    fun aServiceTheUserStartedTooIsNotEnded() = runTest {
        val byUser = MutableStateFlow(false)
        val over = driveOver(byUser, flowOf(true), flowOf(away))
        advanceTimeBy(minute)
        byUser.value = true
        advanceTimeBy(600 * minute)
        assertEquals(-1, over())
    }

    @Test
    fun onlyTheCarsOwnStartsLeaveTheServiceToTheCar() {
        fun user(action: String, trigger: String?, running: Boolean = false) = CameraConnectionService.startedByUser(action, trigger, running)
        val connect = CameraConnectionService.ACTION_CONNECT
        for (t in listOf("car_bluetooth", "car_presence", "android_auto", "android_auto_session")) assertFalse(user(connect, t), t)
        for (t in listOf("tile", "widget", "notification", null)) assertTrue(user(connect, t, running = true), "$t")
        // Marking a moment during a drive does not make the service the user's.
        assertFalse(user(CameraConnectionService.ACTION_MARK, null, running = true))
        assertTrue(user(CameraConnectionService.ACTION_MARK, null, running = false))
    }

    @Test
    fun theCarIsGoneWhenItsLastSignEnds() {
        val car = CarNearby()
        car.projection(false)
        assertFalse(car.left.value, "the first report of a process is not the end of a drive")
        // Android Auto unplugged with the car's Bluetooth still there, then the ignition off.
        car.presence(true)
        car.projection(true)
        car.projection(false)
        assertFalse(car.left.value)
        car.presence(false)
        assertTrue(car.left.value)
        // The next drive. Bluetooth goes first, Android Auto is still on.
        car.presence(true)
        assertFalse(car.left.value)
        car.projection(true)
        car.presence(false)
        assertFalse(car.left.value)
        car.projection(false)
        assertTrue(car.left.value)
        // The car removed in Settings while driving is no end, and Android Auto's end counts again.
        car.presence(true)
        car.unwatched()
        assertFalse(car.left.value)
        car.projection(true)
        car.projection(false)
        assertTrue(car.left.value)
    }
}
