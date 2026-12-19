package dtt.a800s.camera

import dtt.a800s.camera.logic.PictureRules
import dtt.a800s.camera.logic.PictureRules.Mode
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

/** UI-10 and API §6/§7 client rules. */
class PictureRulesTest {
    private val visible = PictureRules.Situation(foreground = true, pictureOnScreen = true, sheetRaised = false, connected = true, visibleSinceMs = 0)

    @Test fun stillWhileVisible() = assertEquals(Mode.STILL, PictureRules.mode(visible, 1_000))

    @Test fun offWhenSheetRaised() = assertEquals(Mode.OFF, PictureRules.mode(visible.copy(sheetRaised = true), 1_000))

    @Test fun offInBackground() = assertEquals(Mode.OFF, PictureRules.mode(visible.copy(foreground = false), 1_000))

    @Test fun offWhenAnotherScreenIsOnTop() = assertEquals(Mode.OFF, PictureRules.mode(visible.copy(pictureOnScreen = false), 1_000))

    @Test fun offWhenNotConnected() = assertEquals(Mode.OFF, PictureRules.mode(visible.copy(connected = false), 1_000))

    @Test fun liveOnTap() = assertEquals(Mode.LIVE, PictureRules.mode(visible.copy(liveTapped = true), 1))

    @Test
    fun liveAfterSustainedView() {
        assertEquals(Mode.STILL, PictureRules.mode(visible, PictureRules.DWELL_MS - 1))
        assertEquals(Mode.LIVE, PictureRules.mode(visible, PictureRules.DWELL_MS))
        assertEquals(PictureRules.DWELL_MS, PictureRules.nextChangeAtMs(visible, 0))
    }

    @Test
    fun raisingTheSheetStopsLive() {
        val live = visible.copy(liveTapped = true)
        assertEquals(Mode.LIVE, PictureRules.mode(live, 10_000))
        assertEquals(Mode.OFF, PictureRules.mode(live.copy(sheetRaised = true), 10_000))
        assertEquals(Mode.OFF, PictureRules.mode(live.copy(foreground = false), 10_000))
    }

    @Test
    fun heatBlocksLiveButKeepsStills() {
        val hot = visible.copy(liveBlocked = true, liveTapped = true)
        assertEquals(Mode.STILL, PictureRules.mode(hot, 60_000))
        assertNull(PictureRules.nextChangeAtMs(hot, 0))
        val t = Thermal(2, "hot", 80.0, 50.0, emptySet())
        assertEquals(true, PictureRules.liveBlockedByHeat(t))
        assertEquals(true, PictureRules.liveBlockedByHeat(t.copy(step = 1, actions = setOf("live_off"))))
        assertEquals(false, PictureRules.liveBlockedByHeat(t.copy(step = 1)))
    }

    @Test
    fun phaseOneCameraWithoutStills() {
        val noStill = visible.copy(stillSupported = false)
        assertEquals(Mode.OFF, PictureRules.mode(noStill, 1))
        assertEquals(Mode.LIVE, PictureRules.mode(noStill.copy(liveTapped = true), 1))
        // The dwell still applies: live after 8 s of view, though there is nothing to show before it.
        assertEquals(PictureRules.DWELL_MS, PictureRules.nextChangeAtMs(noStill, 1))
        assertEquals(Mode.LIVE, PictureRules.mode(noStill, PictureRules.DWELL_MS))
        assertNull(PictureRules.nextChangeAtMs(noStill.copy(sheetRaised = true), 1))
    }

    @Test
    fun refreshIsClampedToTwoToFiveSeconds() {
        assertEquals(3, PictureRules.refreshIntervalS(null))
        assertEquals(2, PictureRules.refreshIntervalS(1))
        assertEquals(5, PictureRules.refreshIntervalS(30))
        assertEquals(5, PictureRules.refreshIntervalS(5))
    }

    @Test
    fun liveEndActions() {
        assertEquals(PictureRules.EndAction.Reconnect, PictureRules.onLiveEnded("session_limit"))
        assertEquals(PictureRules.EndAction.StillsUntilCool, PictureRules.onLiveEnded("heat"))
        assertEquals(PictureRules.EndAction.StillsFor(5_000), PictureRules.onLiveEnded("too_many_viewers"))
    }
}
