package dtt.a800s.diagnostics

import android.app.job.JobScheduler
import dtt.a800s.ZONE
import org.testng.annotations.Test
import java.time.Duration
import java.time.LocalDate
import java.time.LocalDateTime
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

/** The System screen's "why is the speed-camera check waiting" (JobScheduler pending reasons). */
class JobDiagnosticsTest {

    private val known = listOf(
        JobScheduler.PENDING_JOB_REASON_UNDEFINED, JobScheduler.PENDING_JOB_REASON_APP, JobScheduler.PENDING_JOB_REASON_APP_STANDBY,
        JobScheduler.PENDING_JOB_REASON_BACKGROUND_RESTRICTION, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CHARGING, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONTENT_TRIGGER, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEADLINE,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_DEVICE_IDLE, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY,
        JobScheduler.PENDING_JOB_REASON_CONSTRAINT_PREFETCH, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_STORAGE_NOT_LOW,
        JobScheduler.PENDING_JOB_REASON_DEVICE_STATE, JobScheduler.PENDING_JOB_REASON_EXECUTING,
        JobScheduler.PENDING_JOB_REASON_INVALID_JOB_ID, JobScheduler.PENDING_JOB_REASON_JOB_SCHEDULER_OPTIMIZATION,
        JobScheduler.PENDING_JOB_REASON_QUOTA, JobScheduler.PENDING_JOB_REASON_USER,
    )

    @Test
    fun everyReasonAndroidNamesHasItsOwnWords() {
        // The values Android 17 (API 37.2) defines; a renumbering would show here.
        assertEquals(listOf(0, 1, 2, 3, 4, 5, 6, 7, 16, 8, 9, 10, 11, 12, -1, -2, 13, 14, 15), known)
        val labels = known.map(PendingReasons::label)
        assertTrue(labels.none { it.startsWith("Other reason") })
        assertEquals(labels.size, labels.distinct().size, "no two reasons read the same")
        assertEquals("Waiting for internet", PendingReasons.label(JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY))
        assertEquals("Waiting for the battery to be above low", PendingReasons.label(JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW))
        assertEquals("The app's background quota is used up", PendingReasons.label(JobScheduler.PENDING_JOB_REASON_QUOTA))
        // A reason a later Android adds.
        assertEquals("Other reason (17)", PendingReasons.label(17))
    }

    @Test
    fun theMostTellingReasonComesFirst() {
        val r = PendingReasons.ranked(
            listOf(
                JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY, 42, JobScheduler.PENDING_JOB_REASON_QUOTA,
                JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY, JobScheduler.PENDING_JOB_REASON_QUOTA,
            ),
        )
        assertEquals(
            listOf(JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY, JobScheduler.PENDING_JOB_REASON_QUOTA, JobScheduler.PENDING_JOB_REASON_CONSTRAINT_MINIMUM_LATENCY, 42),
            r,
        )
    }

    @Test
    fun sinceIsTheStartOfTheNewestUnbrokenRun() {
        val net = JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY
        val bat = JobScheduler.PENDING_JOB_REASON_CONSTRAINT_BATTERY_NOT_LOW
        val history = listOf(
            PendingReasons.Snapshot(4_000, setOf(net, bat)),
            PendingReasons.Snapshot(1_000, setOf(net)),
            PendingReasons.Snapshot(2_000, setOf(bat)), // net was satisfied here
            PendingReasons.Snapshot(3_000, setOf(net)),
        )
        assertEquals(3_000, PendingReasons.since(history, net), "out-of-order input is sorted")
        assertEquals(4_000, PendingReasons.since(history, bat))
        assertNull(PendingReasons.since(history, JobScheduler.PENDING_JOB_REASON_QUOTA), "not in the newest entry")
        assertNull(PendingReasons.since(emptyList(), net))
    }

    @Test
    fun whatEachAndroidVersionCanTell() {
        assertEquals(ReasonApi.NONE, ReasonApi.of(29))
        assertEquals(ReasonApi.NONE, ReasonApi.of(33))
        assertEquals(ReasonApi.SINGLE, ReasonApi.of(34))
        assertEquals(ReasonApi.SINGLE, ReasonApi.of(35))
        assertEquals(ReasonApi.LIST_AND_HISTORY, ReasonApi.of(36))
        assertEquals(ReasonApi.STATS, ReasonApi.of(37))
    }

    @Test
    fun theLineSaysWhyAndSinceWhen() {
        val today = LocalDate.of(2026, 12, 20)
        val at = LocalDateTime.of(2026, 12, 20, 9, 5).atZone(ZONE).toInstant().toEpochMilli()
        val waiting = JobWait(
            "Speed camera list: daily check", "ENQUEUED", null,
            listOf(JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY), at,
            listOf(JobScheduler.PENDING_JOB_REASON_CONSTRAINT_CONNECTIVITY to Duration.ofMinutes(130), JobScheduler.PENDING_JOB_REASON_QUOTA to Duration.ofMinutes(5)),
            ReasonApi.STATS,
        )
        val line = JobWaitWords.describe(waiting, ZONE, today)
        assertTrue(line.startsWith("Waiting for internet · since Today"), line)
        assertTrue("waited in total: waiting for internet 2 h 10 m, the app's background quota is used up 0 h 5 m" in line, line)

        val old = waiting.copy(reasons = emptyList(), sinceMs = null, totals = emptyList(), nextRunMs = at, api = ReasonApi.NONE)
        val oldLine = JobWaitWords.describe(old, ZONE, today)
        assertTrue(oldLine.startsWith("Waiting · next run after Today"), oldLine)
        assertTrue(oldLine.endsWith("Android 14 or later says why"), oldLine)

        assertEquals("Not scheduled", JobWaitWords.describe(old.copy(workState = null, nextRunMs = null), ZONE, today))
        assertFalse("since" in JobWaitWords.describe(waiting.copy(sinceMs = null), ZONE, today))
    }
}
