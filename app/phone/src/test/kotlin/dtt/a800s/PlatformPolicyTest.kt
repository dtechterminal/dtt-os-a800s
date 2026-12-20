package dtt.a800s

import dtt.a800s.diag.ExitReasons
import dtt.a800s.diag.LiveMemoryBudget
import dtt.a800s.diag.ProfileCap
import dtt.a800s.diag.ProfileStore
import dtt.a800s.live.JankTally
import dtt.a800s.live.OcclusionRule
import dtt.a800s.ui.Handoff
import dtt.a800s.ui.HandoffTarget
import dtt.a800s.ui.Routes
import dtt.a800s.ui.live.PipAction
import dtt.a800s.ui.live.PipActions
import dtt.a800s.ui.live.PipButton
import org.testng.annotations.Test
import java.nio.file.Files
import java.util.zip.GZIPInputStream
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** Version-dependent platform rules: PiP actions, exit reasons, profile cap, jank tally, occlusion, memory budget, Handoff. */
class PlatformPolicyTest {
    private val sdk36 = 3_600_000
    private val sdk37 = 3_700_000
    private val sdk37_1 = 3_700_001
    private val sdk37_2 = 3_700_002

    // ---- picture-in-picture ----

    @Test
    fun pipBefore37_2UsesPlainActionsOnly() {
        for (v in listOf(3_100_000, sdk36, sdk37, sdk37_1)) {
            val p = PipActions.plan(v, canLock = true, canSwitch = true, maxActions = 3, maxOverlay = 0)
            assertFalse(p.useNewApi, "sdk $v")
            assertEquals(listOf(PipButton(PipAction.LOCK_CLIP, true), PipButton(PipAction.SWITCH_CAMERA, true)), p.actions)
            assertNull(p.primary)
            assertTrue(p.overlay.isEmpty())
        }
    }

    @Test
    fun pipOn37_2HasAPrimaryActionAndOverlaysWithinTheLimit() {
        val p = PipActions.plan(sdk37_2, canLock = true, canSwitch = true, maxActions = 3, maxOverlay = 1)
        assertTrue(p.useNewApi)
        assertEquals(PipAction.LOCK_CLIP, p.primary)
        assertEquals(listOf(PipButton(PipAction.LOCK_CLIP, true)), p.overlay, "overlay list cut to the phone's maximum")
        assertEquals(PipAction.LOCK_CLIP, p.overlayPrimary)
        val none = PipActions.plan(sdk37_2, canLock = true, canSwitch = true, maxActions = 3, maxOverlay = 0)
        assertTrue(none.overlay.isEmpty())
        assertNull(none.overlayPrimary)
    }

    @Test
    fun pipWithoutMomentsOrRearCamera() {
        val noLock = PipActions.plan(sdk37_2, canLock = false, canSwitch = true, maxActions = 3, maxOverlay = 2)
        assertEquals(listOf(PipButton(PipAction.SWITCH_CAMERA, true)), noLock.actions, "Phase 1 has no moments (A44): no Lock clip")
        assertEquals(PipAction.SWITCH_CAMERA, noLock.primary)
        val noRear = PipActions.plan(sdk37_2, canLock = false, canSwitch = false, maxActions = 3, maxOverlay = 2)
        assertEquals(listOf(PipButton(PipAction.SWITCH_CAMERA, false)), noRear.actions, "switch shows, disabled")
        assertNull(noRear.primary, "a disabled action is never primary")
        assertTrue(noRear.overlay.isEmpty(), "nor an overlay")
        val one = PipActions.plan(sdk36, canLock = true, canSwitch = true, maxActions = 1, maxOverlay = 0)
        assertEquals(listOf(PipButton(PipAction.LOCK_CLIP, true)), one.actions)
    }

    @Test
    fun pipAspectRatioIsClampedToWhatAndroidAccepts() {
        assertEquals(1280 to 720, PipActions.aspect(1280, 720))
        assertEquals(16 to 9, PipActions.aspect(0, 0))
        assertEquals(239 to 100, PipActions.aspect(3840, 1000))
        assertEquals(100 to 239, PipActions.aspect(100, 1000))
    }

    // ---- exit reasons ----

    @Test
    fun memoryLimiterIsRecognisedOnEveryAndroid17Release() {
        assertTrue(ExitReasons.isMemoryLimiter(17, null, sdk37_2), "REASON_MEMORY_LIMITER on 37.2")
        assertFalse(ExitReasons.isMemoryLimiter(17, null, sdk37_1), "17 means nothing before 37.2")
        assertTrue(ExitReasons.isMemoryLimiter(13, "MemoryLimiter:AnonSwap", sdk37), "37.0: REASON_OTHER + description")
        assertTrue(ExitReasons.isMemoryLimiter(13, "MemoryLimiter:AnonSwap", sdk37_1))
        assertFalse(ExitReasons.isMemoryLimiter(13, "remove task", sdk37))
        assertEquals("Over Android's memory limit for the app", ExitReasons.label(13, "MemoryLimiter:AnonSwap", sdk37))
    }

    @Test
    fun exitReasonWords() {
        assertEquals("The phone ran low on memory", ExitReasons.label(3, null, sdk36))
        assertEquals("Crashed", ExitReasons.label(4, null, sdk37))
        assertEquals("Not responding (ANR)", ExitReasons.label(6, null, sdk37))
        assertEquals("The system saw unusual resource use", ExitReasons.label(18, null, sdk37_2), "REASON_ANOMALY")
        assertEquals("Reason 18", ExitReasons.label(18, null, sdk37_1))
        assertEquals("Ended by the system", ExitReasons.label(13, null, sdk37_2))
        assertEquals("Reason 99", ExitReasons.label(99, null, sdk37_2))
    }

    // ---- profiling results ----

    private fun e(name: String, mb: Long, t: Long) = ProfileCap.Entry(name, mb * 1024 * 1024, t)

    @Test
    fun profileCapKeepsTheNewestThreeWithin50MB() {
        val four = listOf(e("a", 1, 1), e("b", 1, 2), e("c", 1, 3), e("d", 1, 4))
        assertEquals(listOf("a"), ProfileCap.toDelete(four).map { it.name }, "count: the oldest goes")
        val big = listOf(e("old", 20, 1), e("mid", 20, 2), e("new", 20, 3))
        assertEquals(listOf("old"), ProfileCap.toDelete(big).map { it.name }, "60 MB: the oldest goes")
        val huge = listOf(e("heap", 80, 5), e("small", 2, 1))
        assertEquals(listOf("heap"), ProfileCap.toDelete(huge).map { it.name }, "one file over the cap is not kept")
        assertTrue(ProfileCap.toDelete(listOf(e("x", 50, 1))).isEmpty(), "exactly 50 MB fits")
    }

    @Test
    fun profileStoreGzipsMovesAndCaps() {
        val root = Files.createTempDirectory("profiles").toFile()
        try {
            val store = ProfileStore(java.io.File(root, "kept"))
            repeat(4) { i ->
                val src = java.io.File(root, "profile_trigger-type-7_$i.perfetto-java-heap-dump").apply { writeText("heap $i") }
                val kept = store.add(src, triggerType = 7, nowMs = 1_800_000_000_000L + i * 60_000L)!!
                assertFalse(src.exists(), "the system's file is removed once kept")
                assertEquals("heap $i", GZIPInputStream(kept.inputStream()).bufferedReader().readText())
                assertTrue("-oom-" in kept.name, kept.name)
            }
            assertEquals(3, store.files.value.size)
            assertTrue(store.files.value.none { "_0." in it.name }, "the oldest went")
            store.clear()
            assertTrue(store.files.value.isEmpty())
        } finally {
            root.deleteRecursively()
        }
    }

    // ---- jank data (Android 17 QPR2) ----

    @Test
    fun jankTallyCountsCausesDropsAndDelays() {
        val t = JankTally()
        val ms = 1_000_000L
        t.add(0, 100 * ms, 99 * ms)
        t.add(JankTally.JANK_APPLICATION, 140 * ms, 116 * ms)
        t.add(JankTally.JANK_COMPOSER or JankTally.JANK_OTHER, 160 * ms, JankTally.PRESENTATION_TIME_UNSET)
        t.add(JankTally.JANK_APPLICATION, JankTally.PRESENTATION_TIME_UNSET, 170 * ms)
        t.add(0, JankTally.PRESENTATION_TIME_UNKNOWN, 0)
        t.add(0, null, null)
        val s = t.summary()
        assertEquals(6, s.frames)
        assertEquals(3, s.janky)
        assertEquals(2, s.byApp)
        assertEquals(1, s.byComposer)
        assertEquals(1, s.byOther)
        assertEquals(1, s.dropped, "present time unset: never shown")
        assertEquals(24.0, s.lateMaxMs)
        assertEquals(40.0, s.longestGapMs)
        assertNull(JankTally().summary().lateP50Ms)
    }

    // ---- occlusion ----

    @Test
    fun occlusionByVersion() {
        assertNull(OcclusionRule.forSdk(3_400_000), "before Android 15: no listener")
        assertFalse(OcclusionRule.forSdk(3_500_000)!!.strict)
        assertFalse(OcclusionRule.forSdk(sdk37_1)!!.strict)
        assertTrue(OcclusionRule.forSdk(sdk37_2)!!.strict, "strict occlusion on 37.2")
        assertTrue(OcclusionRule.forSdk(sdk37_2)!!.minFractionRendered <= 0.01f, "only a fully covered window pauses")
    }

    // ---- memory budget ----

    @Test
    fun liveMemoryBudgetIsUsagePlusHeadroomPlusStream() {
        val usage = 300L * 1024 * 1024
        val b720 = LiveMemoryBudget.bytes(usage, 1280, 720)
        assertTrue(b720 > usage + LiveMemoryBudget.HEADROOM_BYTES)
        assertTrue(b720 < usage + LiveMemoryBudget.HEADROOM_BYTES + 16L * 1024 * 1024, "a 720p stream adds a few MB")
        assertTrue(LiveMemoryBudget.bytes(usage, 1920, 1080) > b720)
        assertTrue(LiveMemoryBudget.bytes(-1, 0, 0) > 0, "always positive (the API refuses 0)")
    }

    // ---- Handoff ----

    @Test
    fun handoffOffersLiveAndClipsOnly() {
        assertEquals(HandoffTarget.Live, Handoff.forRoute(Routes.Live))
        assertEquals(HandoffTarget.Clip("Event/EV20261217-101642-000201"), Handoff.forRoute(Routes.Viewer("Event/EV20261217-101642-000201")))
        assertNull(Handoff.forRoute(Routes.Home))
        assertNull(Handoff.forRoute(Routes.Settings))
        assertNull(Handoff.forRoute(null))
    }

    @Test
    fun handoffExtrasRoundTripAndRejectJunk() {
        for (t in listOf(HandoffTarget.Live, HandoffTarget.Clip("Normal/NO20261217-101500-000101"))) {
            val x = Handoff.extras(t)
            assertEquals(t, Handoff.parse(x[Handoff.KEY_ROUTE], x[Handoff.KEY_CLIP]))
        }
        assertNull(Handoff.parse("clip", "../../etc/passwd"))
        assertNull(Handoff.parse("clip", "Normal/.."))
        assertNull(Handoff.parse("clip", "Normal/" + "x".repeat(200)))
        assertNull(Handoff.parse("clip", null))
        assertNull(Handoff.parse("settings", null))
        assertNull(Handoff.parse(null, null))
    }

    @Test
    fun handoffOpensPairingWhenThisPhoneIsNotPaired() {
        assertEquals(Handoff.Screen.PAIR, Handoff.screen(HandoffTarget.Live, paired = false))
        assertEquals(Handoff.Screen.PAIR, Handoff.screen(HandoffTarget.Clip("Event/EV1"), paired = false))
        assertEquals(Handoff.Screen.LIVE, Handoff.screen(HandoffTarget.Live, paired = true))
        assertEquals(Handoff.Screen.VIEWER, Handoff.screen(HandoffTarget.Clip("Event/EV1"), paired = true))
    }
}
