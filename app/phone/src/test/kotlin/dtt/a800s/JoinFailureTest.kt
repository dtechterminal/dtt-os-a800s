package dtt.a800s

import android.net.wifi.WifiManager
import dtt.a800s.connection.ConnectionState
import dtt.a800s.connection.JoinFailure
import dtt.a800s.connection.JoinFailureWords
import dtt.a800s.connection.JoinRetry
import dtt.a800s.connection.Offline
import dtt.a800s.connection.OfflineNote
import dtt.a800s.connection.Want
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.testng.annotations.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertIs
import kotlin.test.assertNotNull
import kotlin.test.assertTrue

/**
 * A53: Android 14+ says why joining the camera's hotspot failed
 * (`LocalOnlyConnectionFailureListener`); the app says so and stops retrying where retries can't help.
 */
class JoinFailureTest {

    @Test
    fun statusCodesMapToReasons() {
        assertEquals(JoinFailure.UNKNOWN, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_UNKNOWN))
        assertEquals(JoinFailure.ASSOCIATION, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_ASSOCIATION))
        assertEquals(JoinFailure.AUTHENTICATION, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_AUTHENTICATION))
        assertEquals(JoinFailure.IP_PROVISIONING, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_IP_PROVISIONING))
        assertEquals(JoinFailure.NOT_FOUND, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NOT_FOUND))
        assertEquals(JoinFailure.NO_RESPONSE, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NO_RESPONSE))
        assertEquals(JoinFailure.USER_REJECT, JoinFailure.fromStatus(WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_USER_REJECT))
        assertEquals(JoinFailure.UNKNOWN, JoinFailure.fromStatus(9_999), "a code from a later Android")
        // Every reason is distinct: the mapping loses nothing.
        val codes = listOf(
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_UNKNOWN, WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_ASSOCIATION,
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_AUTHENTICATION, WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_IP_PROVISIONING,
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NOT_FOUND, WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_NO_RESPONSE,
            WifiManager.STATUS_LOCAL_ONLY_CONNECTION_FAILURE_USER_REJECT,
        )
        assertEquals(JoinFailure.entries.toSet(), codes.map(JoinFailure::fromStatus).toSet())
    }

    @Test
    fun retryPolicy() {
        assertEquals(JoinRetry.Next.RETRY, JoinRetry.next(null, 0), "no reason (Android 10–13): as before")
        assertEquals(JoinRetry.Next.RETRY, JoinRetry.next(JoinFailure.NOT_FOUND, 0), "camera off: keep looking")
        for (f in listOf(JoinFailure.UNKNOWN, JoinFailure.ASSOCIATION, JoinFailure.IP_PROVISIONING, JoinFailure.NO_RESPONSE)) {
            assertEquals(JoinRetry.Next.RETRY, JoinRetry.next(f, 0), "$f")
        }
        assertEquals(JoinRetry.Next.RETRY, JoinRetry.next(JoinFailure.AUTHENTICATION, 0), "one refusal can be a dropped handshake")
        assertEquals(JoinRetry.Next.RETRY, JoinRetry.next(JoinFailure.AUTHENTICATION, JoinRetry.WRONG_AFTER_S - 1), "the camera may still be starting")
        assertEquals(JoinRetry.Next.WAIT_FOR_PAIRING, JoinRetry.next(JoinFailure.AUTHENTICATION, JoinRetry.WRONG_AFTER_S))
        assertEquals(JoinRetry.Next.WAIT_FOR_USER, JoinRetry.next(JoinFailure.USER_REJECT, 0))

        assertTrue(JoinRetry.resumes(JoinFailure.AUTHENTICATION, byUser = true), "the user's own Connect tries anyway")
        assertFalse(JoinRetry.resumes(JoinFailure.AUTHENTICATION, byUser = false), "a car trigger can't fix a passphrase")
        assertTrue(JoinRetry.resumes(JoinFailure.USER_REJECT, byUser = false), "a new drive may ask again")
    }

    @Test
    fun wrongPasswordStopsAfterAMinuteAndAsksToPairAgain() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = JoinFailure.AUTHENTICATION
        rig.manager.want(Want.UI)
        advanceTimeBy(10 * 60_000L)
        val tries = rig.link.joins
        assertTrue(tries in 4..10, "refused for a minute, then no more tries: $tries")
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertEquals(JoinFailure.AUTHENTICATION, c.joinFailure)
        assertFalse(c.retrying)
        assertTrue(c.wrongPassword && c.pairAgain)
        assertFalse(c.needsPairing, "not \"removed from the camera\"")
        val note = assertNotNull(Offline.note(c))
        assertEquals("Wrong camera Wi-Fi password", note.title)
        assertEquals(OfflineNote.Action.PAIR_AGAIN, note.action)
        assertEquals("Wrong camera Wi-Fi password — pair again", JoinFailureWords.short(JoinFailure.AUTHENTICATION, retrying = false))

        // Screens and the car wanting the link don't start the loop again.
        rig.manager.release(Want.UI)
        rig.manager.want(Want.UI)
        rig.manager.want(Want.SERVICE)
        rig.manager.resume(byUser = false)
        advanceTimeBy(60_000)
        assertEquals(tries, rig.link.joins)
        assertTrue(assertIs<ConnectionState.Disconnected>(rig.manager.connection.value).wrongPassword)

        // Pairing again (a new passphrase) connects.
        rig.link.failJoinsWith = null
        rig.manager.reloadPairing()
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    @Test
    fun theUsersConnectTriesAgainAfterAWrongPassword() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = JoinFailure.AUTHENTICATION
        rig.manager.want(Want.UI)
        advanceTimeBy(5 * 60_000L)
        val tries = rig.link.joins
        rig.manager.reconnect()
        advanceTimeBy(5 * 60_000L)
        assertEquals(2 * tries, rig.link.joins, "another minute of tries, then stopped again")
        rig.link.failJoinsWith = null
        rig.manager.resume(byUser = true)
        advanceTimeBy(100)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    @Test
    fun refusalsOfAStartingCameraAreNoStop() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = JoinFailure.AUTHENTICATION
        rig.manager.want(Want.UI)
        runCurrent()
        assertEquals(1, rig.link.joins)
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertTrue(c.retrying && !c.wrongPassword, "first refusal: retrying")
        val note = assertNotNull(Offline.note(c))
        assertEquals("The camera's Wi-Fi isn't ready yet", note.title)
        assertEquals(OfflineNote.Action.RECONNECT, note.action)
        // The camera's own Wi-Fi refuses for its first 25 s or so.
        advanceTimeBy(25_000)
        assertTrue(rig.link.joins >= 4, "keeps trying: ${rig.link.joins}")
        rig.link.failJoinsWith = null
        advanceTimeBy(16_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    @Test
    fun cancelledDialogWaitsForTheUserOrANewDrive() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = JoinFailure.USER_REJECT
        rig.manager.want(Want.UI)
        advanceTimeBy(5 * 60_000L)
        assertEquals(1, rig.link.joins, "no silent retries after the user said no")
        val c = assertIs<ConnectionState.Disconnected>(rig.manager.connection.value)
        assertEquals(JoinFailure.USER_REJECT, c.joinFailure)
        assertFalse(c.retrying)
        assertFalse(c.pairAgain)
        assertEquals(OfflineNote.Action.RECONNECT, Offline.note(c)?.action)
        rig.manager.want(Want.SERVICE)
        advanceTimeBy(60_000)
        assertEquals(1, rig.link.joins)
        rig.manager.resume(byUser = false) // the car connected: a new drive asks again
        runCurrent()
        assertEquals(2, rig.link.joins)
    }

    @Test
    fun cameraNotFoundKeepsRetryingAndSaysWhy() = runTest {
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.link.failJoinsWith = JoinFailure.NOT_FOUND
        rig.manager.want(Want.UI)
        advanceTimeBy(60_000)
        assertTrue(rig.link.joins >= 5, "backs off as before: ${rig.link.joins}")
        val now = rig.manager.connection.value
        val f = when (now) {
            is ConnectionState.Disconnected -> now.joinFailure.also { assertTrue(now.retrying) }
            is ConnectionState.Connecting -> now.lastFailure
            else -> null
        }
        assertEquals(JoinFailure.NOT_FOUND, f)
        assertEquals(Offline.NOT_REACHED, Offline.note(now)?.detail)
        // The camera comes on: connects with the next try.
        rig.link.failJoinsWith = null
        advanceTimeBy(16_000)
        assertIs<ConnectionState.Connected>(rig.manager.connection.value)
    }

    @Test
    fun withoutAReasonNothingChanges() = runTest {
        // Android 10–13: a wrong passphrase is just "unavailable"; the loop keeps backing off.
        val rig = TestRig(this)
        rig.pairDirectly()
        rig.store.save(rig.store.load()!!.withPassphrase("not-the-passphrase"))
        rig.manager.reloadPairing()
        rig.manager.want(Want.UI)
        advanceTimeBy(60_000)
        assertTrue(rig.link.joins >= 5)
        val c = rig.manager.connection.value
        if (c is ConnectionState.Disconnected) {
            assertEquals(null, c.joinFailure)
            assertTrue(c.retrying)
        }
    }
}
