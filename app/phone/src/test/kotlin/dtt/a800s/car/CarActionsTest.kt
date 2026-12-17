package dtt.a800s.car

import dtt.a800s.TestRig
import dtt.a800s.camera.CameraEvent
import dtt.a800s.camera.ClipCategory
import dtt.a800s.camera.Feature
import dtt.a800s.camera.FileQuery
import dtt.a800s.connection.Want
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertIs
import kotlin.test.assertTrue

/** The car's actions against the simulated camera, through the app's real ConnectionManager. */
class CarActionsTest {
    private suspend fun TestScope.connected(): Pair<TestRig, CarActions> {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(100)
        return rig to CarActions(rig.fake, rig.manager)
    }

    @Test
    fun markThisMomentLocksAClip() = runTest {
        val (rig, actions) = connected()
        val marked = async { rig.manager.events.first { it is CameraEvent.MomentMarked } }
        runCurrent()
        assertEquals("Marking: 30 s before and after are kept", actions.run(CarCommand.MARK))
        advanceTimeBy(1_100) // the fake's post-window
        assertIs<CameraEvent.MomentMarked>(marked.await())
    }

    @Test
    fun micTogglesTheAudioSetting() = runTest {
        val (rig, actions) = connected()
        val before = rig.manager.state.value!!.recording!!.audio
        actions.run(CarCommand.MIC)
        advanceTimeBy(100)
        assertEquals(!before, rig.manager.state.value!!.recording!!.audio)
    }

    @Test
    fun photo() = runTest {
        val (_, actions) = connected()
        assertEquals("Photo taken", actions.run(CarCommand.PHOTO))
    }

    @Test
    fun nothingRunsWithoutTheCamera() = runTest {
        val rig = TestRig(this)
        val actions = CarActions(rig.fake, rig.manager)
        assertEquals(CarModel.PAIR_ON_PHONE, actions.run(CarCommand.MARK), "no camera paired")
        assertEquals(CarModel.PAIR_ON_PHONE, actions.run(CarCommand.RECONNECT))
        rig.pairDirectly()
        assertEquals(CarModel.NOT_CONNECTED, actions.run(CarCommand.PHOTO), "paired, not reachable")
        assertEquals("Connecting…", actions.run(CarCommand.RECONNECT))
    }

    @Test
    fun aMissingFeatureIsSaidNotTried() = runTest {
        val rig = TestRig(this)
        rig.fake.features = Feature.entries.toSet() - Feature.ACTIONS
        rig.pairDirectly()
        rig.manager.want(Want.CAR)
        advanceTimeBy(100)
        assertEquals(CarModel.NOT_AVAILABLE, CarActions(rig.fake, rig.manager).run(CarCommand.PHOTO))
    }

    @Test
    fun notAnEventMovesTheImpactBackToTheLoop() = runTest {
        val (rig, actions) = connected()
        val clip = rig.fake.simulateImpact(0.9)
        runCurrent()
        val msg = actions.notAnEvent(LastImpact(rig.clock(), 0.9, listOf(clip.id), null))
        assertEquals("Clip unlocked: back in the loop", msg)
        val events = rig.fake.files(FileQuery(category = ClipCategory.EVENT, limit = 500)).items
        assertTrue(events.none { it.id == clip.id }, "no longer an Event clip")
    }
}
